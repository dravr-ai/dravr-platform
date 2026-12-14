// ABOUTME: Covers that a Strava ride cached with Strava's estimated watts is read back without them, on every read
// ABOUTME: A metered ride keeps its watts, and the stored copy itself is left as it was written

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Rows cached before carnet#2092 keep the watts Strava estimated for a ride
//! recorded without a power meter (carnet#2105). Every read of the cache
//! withholds them: the window read, the read of one activity and the rows
//! read. The copy into the activity store reads the row as stored.
//! `create_test_db` opens whichever `DATABASE_URL` names, so the same
//! assertions cover `SQLite` and `PostgreSQL`.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{
    Activity, ActivityBuilder, Lap, SegmentEffort, SportType, TenantId, User,
};
use pierre_database::repositories::{ActivityDetail, CachedRowsQuery};
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

const STRAVA: &str = "strava";

fn started() -> Timestamp {
    Timestamp::parse_from_rfc3339("2026-11-20T15:00:00Z").unwrap()
}

/// A Strava ride as the mapper cached it, with `(average, max, NP)` watts.
fn ride(id: &str, (average, max, np): (Option<u32>, Option<u32>, Option<u32>)) -> Activity {
    ActivityBuilder::new(id, "Sortie", SportType::Ride, started(), 3_600, STRAVA)
        .distance_meters(30_000.0)
        .average_heart_rate(142)
        .average_power_opt(average)
        .max_power_opt(max)
        .normalized_power_opt(np)
        .build()
}

/// What a detail read before carnet#2092 stored for an estimated ride: a lap
/// and an effort carrying Strava's estimate.
fn estimated_detail() -> ActivityDetail {
    ActivityDetail {
        laps: Some(vec![Lap {
            id: Some("1".to_owned()),
            index: 1,
            distance_meters: 30_000.0,
            elapsed_time_seconds: 3_600,
            moving_time_seconds: None,
            elevation_gain_meters: None,
            average_speed_mps: None,
            max_speed_mps: None,
            average_heart_rate: Some(142),
            max_heart_rate: None,
            average_cadence: None,
            average_power: Some(181),
        }]),
        segment_efforts: Some(vec![SegmentEffort {
            id: "9001".to_owned(),
            segment_id: Some("229781".to_owned()),
            name: "Camillien-Houde".to_owned(),
            elapsed_time: 412,
            moving_time: Some(412),
            start_date: started() + Elapsed::minutes(10),
            distance: 1_820.5,
            average_heart_rate: Some(161),
            max_heart_rate: None,
            average_cadence: None,
            average_watts: Some(240),
            kom_rank: None,
            pr_rank: None,
            climb_category: None,
            average_grade: None,
            elevation_gain: None,
        }]),
        ..ActivityDetail::default()
    }
}

/// Every watt figure `activity` serves: average, max, NP, the first lap's and
/// the first effort's.
fn watts(activity: &Activity) -> [Option<u32>; 5] {
    [
        activity.average_power(),
        activity.max_power(),
        activity.normalized_power(),
        activity
            .laps()
            .and_then(|laps| laps.first())
            .and_then(|lap| lap.average_power),
        activity
            .segment_efforts()
            .and_then(|efforts| efforts.first())
            .and_then(|effort| effort.average_watts),
    ]
}

#[tokio::test]
async fn every_read_withholds_a_cached_strava_estimate_and_keeps_measured_watts() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user = User::new(
        format!("estimate-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Estimate Tester".to_owned()),
    );
    let user_id = repos.users.create(&user).await.unwrap();
    let tenant_id = TenantId::generate();
    let cache = &repos.activity_cache;

    // Cached before carnet#2092: an estimated ride (an average alone), a
    // metered ride cached before NP was read (an average and a max), a
    // metered ride since (all three), and an estimated ride whose list copy
    // was read again since carnet#2092 beside its older detail read.
    let rows = [
        ride("estimated", (Some(180), None, None)),
        ride("metered-before-np", (Some(201), Some(612), None)),
        ride("metered", (Some(201), Some(612), Some(226))),
        ride("relisted", (None, None, None)),
    ];
    cache
        .upsert_activities(user_id, &tenant_id, STRAVA, &rows)
        .await
        .unwrap();
    for id in ["estimated", "relisted"] {
        assert!(
            cache
                .store_activity_detail(user_id, &tenant_id, STRAVA, id, &estimated_detail(), None)
                .await
                .unwrap(),
            "the detail of {id} is stored"
        );
    }

    let expected = |id: &str| match id {
        "metered-before-np" => [Some(201), Some(612), None, None, None],
        "metered" => [Some(201), Some(612), Some(226), None, None],
        _ => [None; 5],
    };

    let window = cache
        .get_cached_activities(
            user_id,
            &tenant_id,
            Some(STRAVA),
            started() - Elapsed::days(1),
            started() + Elapsed::days(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(window.len(), 4, "every row is read");
    for activity in &window {
        assert_eq!(
            watts(activity),
            expected(activity.id()),
            "bug: the window read serves {} with the wrong watts",
            activity.id()
        );
    }

    let read_rows = cache
        .get_cached_activity_rows(
            user_id,
            &tenant_id,
            &CachedRowsQuery::window(
                started() - Elapsed::days(1),
                started() + Elapsed::days(1),
                10,
            ),
        )
        .await
        .unwrap();
    assert_eq!(read_rows.len(), 4, "every row is read");
    for row in &read_rows {
        assert_eq!(
            watts(&row.activity),
            expected(row.activity.id()),
            "bug: the rows read serves {} with the wrong watts",
            row.activity.id()
        );
    }

    for id in ["estimated", "metered-before-np", "metered", "relisted"] {
        let one = cache
            .get_cached_activity(user_id, &tenant_id, STRAVA, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            watts(&one),
            expected(id),
            "bug: the read of {id} serves the wrong watts"
        );
        assert_eq!(
            one.average_heart_rate(),
            Some(142),
            "bug: the read of {id} lost more than watts"
        );
    }

    let stored = cache
        .get_stored_activity_rows(user_id, &tenant_id, STRAVA)
        .await
        .unwrap();
    let estimated = stored
        .iter()
        .find(|row| row.activity.id() == "estimated")
        .expect("the estimated ride's row is stored");
    assert_eq!(
        estimated.activity.average_power(),
        Some(180),
        "the stored copy stays as written: no read rewrites it"
    );
}
