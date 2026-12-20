// ABOUTME: Pins that a session carries one TSS in its analysis, the activity list, the training load and the stored history
// ABOUTME: A saved FTP scores a ride over its provider's TSS in all four; a run keeps the provider's in all four

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! An athlete asks about a ride and then about their week, and the same ride
//! must not be 85 TSS in one answer and 49 in the other (carnet#2117). Each
//! surface is read through the tool that serves it, on the sessions an
//! athlete uploaded: their provider scored them against its own FTP of 330 W.

use std::sync::Arc;

use anyhow::Result;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::constants::oauth_providers::UPLOAD;
use pierre_core::models::{Activity, ActivityBuilder, SportType, TenantId, TimeSeriesData};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_fitness_compute::read_power;
use pierre_tool_runtime::activity_detail_store::{keep_asked_read, store_detail};
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalToolExecutor};
use pierre_tool_runtime::training_history_compute::{
    compute_and_persist_history, default_window, fetch_history_rows,
};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common;

/// The id of the latest session, the one the analysis is asked about.
const LATEST: &str = "session-1";

struct Athlete {
    executor: UniversalToolExecutor,
    user_id: Uuid,
    tenant: TenantId,
}

/// What a test adds to a run beside its distance and its power.
type Recorded = fn(ActivityBuilder) -> ActivityBuilder;

/// One session as recorded at its start, named by its id.
type Session = fn(&str, Timestamp) -> Activity;

/// What one week's training is: the activities recorded `at` its day, the
/// first named `id`.
type Week<'a> = &'a (dyn Fn(&str, Timestamp) -> Vec<Activity> + Sync);

/// An hour of `sport` at a normalized power of 231 W, which the provider
/// scored at an intensity factor of 0.70 and 49 TSS (231 / 330 W).
fn scored_hour(sport: SportType) -> impl Fn(&str, Timestamp) -> Vec<Activity> {
    move |id, at| {
        vec![
            ActivityBuilder::new(id, "Session", sport.clone(), at, 3_600, UPLOAD)
                .normalized_power(231)
                .intensity_factor(0.70)
                .training_stress_score(49.0)
                .build(),
        ]
    }
}

/// An athlete who uploaded `week` once a week for 30 weeks, deep enough to
/// warm the default 90-day history, with the history computed from it and no
/// threshold saved.
async fn athlete(week: Week<'_>) -> Result<Athlete> {
    common::init_server_config();
    common::init_test_http_clients();
    let executor = UniversalToolExecutor::new(common::create_test_server_resources().await?)
        .with_scopes(OAuthScope::self_grant())
        .with_transport(Transport::WebApp);
    let email = format!("saved_ftp_load_{}@example.com", Uuid::new_v4());
    let (user_id, _, tenant) =
        common::create_test_user_with_plan(executor.resources.database(), &email, "starter")
            .await?;
    let now = Timestamp::now();
    let uploads: Vec<Activity> = (0..30)
        .flat_map(|weeks_ago| {
            week(
                &format!("session-{}", weeks_ago + 1),
                now - Elapsed::days(weeks_ago * 7 + 2),
            )
        })
        .collect();
    executor
        .resources
        .repos()
        .activity_cache
        .upsert_activities(user_id, &tenant, UPLOAD, &uploads)
        .await?;
    let resources = Arc::clone(&executor.resources);
    let (from, to) = default_window(&resources, user_id).await?;
    compute_and_persist_history(&resources, tenant, user_id, from, to).await?;
    Ok(Athlete {
        executor,
        user_id,
        tenant,
    })
}

impl Athlete {
    async fn call(&self, tool: &str, parameters: Value) -> Result<Value> {
        let response = self
            .executor
            .execute_tool(UniversalRequest {
                tool_name: tool.to_owned(),
                parameters,
                user_id: self.user_id.to_string(),
                protocol: "test".to_owned(),
                tenant_id: Some(self.tenant.to_string()),
            })
            .await?;
        assert!(response.success, "{tool}: {:?}", response.error);
        Ok(response.result.expect("a payload"))
    }

    /// What `get_activity_intelligence` answers about the latest session.
    async fn analysis(&self) -> Result<Value> {
        self.call(
            "get_activity_intelligence",
            json!({ "provider": UPLOAD, "activity_id": LATEST }),
        )
        .await
    }

    /// The weekly totals of `analyze_training_load`, one session each.
    async fn weekly(&self) -> Result<Vec<f64>> {
        let body = self
            .call("analyze_training_load", json!({ "provider": UPLOAD }))
            .await?;
        let weeks = body["load_metrics"]["weekly_tss"]
            .as_array()
            .unwrap_or_else(|| panic!("no weekly totals in {body}"));
        Ok(weeks
            .iter()
            .filter_map(|week| week["total_tss"].as_f64())
            .collect())
    }

    /// The loads of the stored days that hold a session.
    async fn stored(&self) -> Result<Vec<f64>> {
        let resources = &self.executor.resources;
        let (from, to) = default_window(resources, self.user_id).await?;
        Ok(
            fetch_history_rows(&resources.data(), self.tenant, self.user_id, from, to)
                .await?
                .into_iter()
                .map(|day| day.daily_load)
                .filter(|load| *load > 0.0)
                .collect(),
        )
    }

    /// The rows of the activity list, newest first. The limit counts
    /// recordings, two a week for a ride in pieces.
    async fn listed(&self) -> Result<Vec<Value>> {
        let body = self.call("get_activities", json!({ "limit": 12 })).await?;
        let rows = body["activities"]
            .as_array()
            .unwrap_or_else(|| panic!("no rows in {body}"));
        Ok(rows.clone())
    }

    /// The TSS each row of the activity list carries.
    async fn listed_tss(&self) -> Result<Vec<f64>> {
        Ok(self
            .listed()
            .await?
            .iter()
            .filter_map(|row| row["training_stress_score"].as_f64())
            .collect())
    }

    /// Assert the activity list and the two load surfaces give every week's
    /// training `tss`, to the whole point the weekly totals are rounded to.
    async fn assert_the_load_reads(&self, tss: f64, what: &str) -> Result<()> {
        for (surface, loads) in [
            ("the activity list", self.listed_tss().await?),
            ("analyze_training_load", self.weekly().await?),
            ("the stored history", self.stored().await?),
        ] {
            assert!(
                loads.len() >= 4 && loads.iter().all(|load| (load - tss).abs() < 0.5),
                "{what}: {surface} reads {loads:?}, not {tss} a week"
            );
        }
        Ok(())
    }

    /// Assert the analysis, the activity list and the two load surfaces give
    /// every week's training `tss`.
    async fn assert_every_surface_reads(&self, tss: f64, what: &str) -> Result<()> {
        let analysis = self.analysis().await?;
        assert_eq!(
            analysis["performance_metrics"]["training_stress_score"],
            json!(tss),
            "{what}: the analysis: {analysis}"
        );
        self.assert_the_load_reads(tss, what).await
    }
}

#[tokio::test]
async fn a_saved_ftp_gives_a_ride_one_tss_in_its_analysis_and_in_the_load() -> Result<()> {
    let athlete = athlete(&scored_hour(SportType::Ride)).await?;
    athlete
        .assert_every_surface_reads(49.0, "no FTP saved: the provider's TSS stands")
        .await?;
    assert_eq!(
        athlete.listed().await?[0]["intensity_factor"],
        json!(0.7),
        "the provider's factor stands beside the provider's TSS"
    );

    let saved = athlete
        .call("set_physiology", json!({ "ftp_watts": 250 }))
        .await?;
    assert_eq!(saved["training_history"]["status"], json!("recomputed"));
    // One hour at 231 W over 250 W: 0.924² x 100 = 85.4, 85.
    athlete
        .assert_every_surface_reads(85.0, "an FTP of 250 W saved")
        .await?;
    assert_eq!(
        athlete.listed().await?[0]["intensity_factor"],
        json!(0.924),
        "the list kept the provider's factor beside the load's TSS"
    );
    Ok(())
}

#[tokio::test]
async fn a_run_keeps_its_providers_tss_in_its_analysis_and_in_the_load() -> Result<()> {
    let athlete = athlete(&scored_hour(SportType::Run)).await?;
    athlete
        .call("set_physiology", json!({ "ftp_watts": 250 }))
        .await?;
    athlete
        .assert_every_surface_reads(49.0, "a run, the bike's FTP saved")
        .await
}

#[tokio::test]
async fn a_ride_is_scored_over_the_time_ridden_everywhere() -> Result<()> {
    // Out for 4 h, 45 min of it stopped, at 175 W on 250 W: 3.25 h x 49 =
    // 159, not the 196 the stop would make it.
    let athlete = athlete(&|id, at| {
        vec![
            ActivityBuilder::new(id, "Café ride", SportType::Ride, at, 14_400, UPLOAD)
                .moving_time_seconds(11_700)
                .normalized_power(175)
                .build(),
        ]
    })
    .await?;
    athlete
        .call("set_physiology", json!({ "ftp_watts": 250 }))
        .await?;
    athlete
        .assert_every_surface_reads(159.0, "4 h with a 45 min stop")
        .await
}

#[tokio::test]
async fn a_session_is_scored_over_the_time_its_sport_counts_everywhere() -> Result<()> {
    // The café ride with no power meter, at ((127 − 50) / 110)² = 0.49: 3.25 h
    // x 49 = 159.25. A 10 km run at 6:00/km with a ten-minute stop, against
    // 5:00/km: an hour at (300 / 360)² = 69.4, not 70 min at 7:00/km, 59.5.
    //
    // Off the road a device's moving time is no measure of the work, and the
    // total time counts: 3 h of hiking at ((110 − 50) / 110)² = 89.3, 20 km of
    // trail in 3 h at (300 / 540)² = 92.6, an hour in the pool at 0.65² = 42.3.
    let cases: [(&str, Session, Value, f64); 5] = [
        (
            "a 3 h hike its watch had moving for half of it",
            |id, at| {
                ActivityBuilder::new(id, "Hike", SportType::Hike, at, 10_800, UPLOAD)
                    .moving_time_seconds(5_400)
                    .average_heart_rate(110)
                    .build()
            },
            json!({ "resting_hr": 50, "threshold_hr": 160 }),
            89.3,
        ),
        (
            "a 3 h trail run with 30 min not moving",
            |id, at| {
                ActivityBuilder::new(id, "Trail", SportType::TrailRunning, at, 10_800, UPLOAD)
                    .distance_meters(20_000.0)
                    .moving_time_seconds(9_000)
                    .build()
            },
            json!({ "threshold_pace_sec_per_km": 300 }),
            92.6,
        ),
        (
            "an hour of pool intervals, 35 min of it swimming",
            |id, at| {
                ActivityBuilder::new(id, "Pool", SportType::Swim, at, 3_600, UPLOAD)
                    .moving_time_seconds(2_100)
                    .build()
            },
            json!({ "ftp_watts": 250 }),
            42.3,
        ),
        (
            "4 h on heart rate with a 45 min stop",
            |id, at| {
                ActivityBuilder::new(id, "Café ride", SportType::Ride, at, 14_400, UPLOAD)
                    .moving_time_seconds(11_700)
                    .average_heart_rate(127)
                    .build()
            },
            json!({ "resting_hr": 50, "threshold_hr": 160 }),
            159.25,
        ),
        (
            "10 km with a ten-minute stop",
            |id, at| {
                ActivityBuilder::new(id, "Run", SportType::Run, at, 4_200, UPLOAD)
                    .distance_meters(10_000.0)
                    .moving_time_seconds(3_600)
                    .build()
            },
            json!({ "threshold_pace_sec_per_km": 300 }),
            69.4,
        ),
    ];
    for (what, session, thresholds, tss) in cases {
        let athlete = athlete(&|id, at| vec![session(id, at)]).await?;
        athlete.call("set_physiology", thresholds).await?;
        athlete.assert_the_load_reads(tss, what).await?;
        assert!(
            athlete.listed().await?[0].get("intensity_factor").is_none(),
            "{what}: an intensity factor beside a TSS no power gave"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_ride_in_two_pieces_is_the_sum_of_both_everywhere() -> Result<()> {
    for (what, first, second, tss, factor) in [
        // 100 + 64
        (
            "an hour at 250 W, an hour at 200 W",
            (60, 250),
            (60, 200),
            164.0,
            // √((1 + 0.8²) / 2)
            0.906,
        ),
        // 65/60 x 1.12² x 100 = 136, and 0.6² x 100 = 36
        (
            "65 min at 280 W, 60 min at 150 W",
            (65, 280),
            (60, 150),
            172.0,
            // √((65 x 1.12² + 60 x 0.6²) / 125)
            0.908,
        ),
    ] {
        let athlete = athlete(&|id, at| {
            let piece = |id: String, at, (minutes, watts): (u64, u32)| {
                ActivityBuilder::new(id, "Ride", SportType::Ride, at, minutes * 60, UPLOAD)
                    .distance_meters(25_000.0)
                    .normalized_power(watts)
                    .build()
            };
            let resumed = at + Elapsed::minutes(i64::try_from(first.0).unwrap() + 1);
            vec![
                piece(id.to_owned(), at, first),
                piece(format!("{id}-resumed"), resumed, second),
            ]
        })
        .await?;
        athlete
            .call("set_physiology", json!({ "ftp_watts": 250 }))
            .await?;
        athlete.assert_every_surface_reads(tss, what).await?;

        // The analysis is the ride's, not its first piece's.
        let analysis = athlete.analysis().await?;
        assert_eq!(
            analysis["performance_metrics"]["distance_km"],
            json!(50.0),
            "{what}: {analysis}"
        );
        assert!(
            analysis["intelligence"]["insights"]
                .to_string()
                .contains("Recorded in 2 pieces"),
            "{what}: {analysis}"
        );

        // So is its row: the whole ride's distance, and no piece's power
        // beside it.
        let latest = athlete.listed().await?.remove(0);
        assert_eq!(latest["distance_meters"], json!(50_000.0), "{what}");
        assert!(
            latest.get("normalized_power").is_none(),
            "{what}: one piece's power passed for the ride's: {latest}"
        );
        assert_eq!(
            latest["intensity_factor"],
            json!(factor),
            "{what}: {latest}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn average_power_alone_keeps_the_providers_tss_everywhere() -> Result<()> {
    let average_only = |tss: Option<f32>| {
        move |id: &str, at: Timestamp| {
            vec![
                ActivityBuilder::new(id, "Ride", SportType::Ride, at, 3_600, UPLOAD)
                    .average_power(210)
                    .training_stress_score_opt(tss)
                    .build(),
            ]
        }
    };
    for (what, recorded, tss) in [
        ("a TSS recorded", Some(80.0), 80.0),
        // (210 / 250)² x 100 = 70.6
        ("none recorded", None, 71.0),
    ] {
        let athlete = athlete(&average_only(recorded)).await?;
        athlete
            .call("set_physiology", json!({ "ftp_watts": 250 }))
            .await?;
        athlete.assert_every_surface_reads(tss, what).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_run_with_a_power_meter_is_scored_as_one_without() -> Result<()> {
    // 11 km in an hour at 260 W. On the bike's 250 W it would read 108.
    let run = |build: Recorded| {
        move |id: &str, at: Timestamp| {
            let run = ActivityBuilder::new(id, "Run", SportType::Run, at, 3_600, UPLOAD)
                .distance_meters(11_000.0)
                .normalized_power(260);
            vec![build(run).build()]
        }
    };
    let cases: [(&str, Recorded, Value, f64); 3] = [
        (
            // ((138 − 50) / (160 − 50))² x 100
            "heart rate on the reserve",
            |run| run.average_heart_rate(138),
            json!({ "ftp_watts": 250, "resting_hr": 50, "threshold_hr": 160 }),
            64.0,
        ),
        (
            // 5:27/km against 4:15/km: (255 / 327.3)² x 100
            "threshold pace",
            |run| run,
            json!({ "ftp_watts": 250, "threshold_pace_sec_per_km": 255 }),
            60.7,
        ),
        (
            // An hour rated 5: 5 / 7 x 100
            "session RPE",
            |run| run.perceived_exertion(5.0),
            json!({ "ftp_watts": 250 }),
            71.4,
        ),
    ];
    for (what, build, thresholds, tss) in cases {
        let athlete = athlete(&run(build)).await?;
        athlete.call("set_physiology", thresholds).await?;
        athlete.assert_the_load_reads(tss, what).await?;

        // Its analysis names no TSS rather than one the load does not read,
        // and says the saved FTP is not the run's.
        let analysis = athlete.analysis().await?;
        let metrics = &analysis["performance_metrics"];
        for figure in ["training_stress_score", "intensity_factor", "ftp_watts"] {
            assert!(
                metrics.get(figure).is_none(),
                "{what}: {figure}: {analysis}"
            );
        }
        assert!(
            analysis["intelligence"]["ftp_unavailable"]
                .as_str()
                .is_some_and(|reason| reason.contains("the bike's")),
            "{what}: {analysis}"
        );
        // Nor does the snapshot read the run's power on the bike's FTP.
        let snapshot = athlete
            .call("export_latest_snapshot", json!({ "window": 7 }))
            .await?;
        assert_eq!(
            snapshot["activities"][0]["metrics"]["intensity_factor"],
            Value::Null,
            "{what}: {snapshot}"
        );
    }
    Ok(())
}

/// One sample a second of an hour's ride alternating five minutes at 120 W
/// and five at 280 W, 200 W on average, the recorder paused for ten minutes
/// halfway through: 50 minutes ridden.
fn uneven_samples() -> TimeSeriesData {
    let (timestamps, power): (Vec<u32>, Vec<Option<u32>>) = (0..3_000_u32)
        .map(|second| {
            let at = if second < 1_500 { second } else { second + 600 };
            let watts = if (second / 300) % 2 == 0 { 120 } else { 280 };
            (at, Some(watts))
        })
        .unzip();
    TimeSeriesData {
        timestamps,
        heart_rate: None,
        power: Some(power),
        cadence: None,
        speed: None,
        altitude: None,
        temperature: None,
        gps_coordinates: None,
        distance: None,
        grade_smooth: None,
        moving: None,
    }
}

#[tokio::test]
async fn a_ride_listed_with_its_average_takes_its_detail_reads_normalized_power_everywhere(
) -> Result<()> {
    // A session read lists a Strava ride with its average power alone, and
    // its detail read brings the power samples, which the row never stores
    // (carnet#2153).
    let athlete = athlete(&|id, at| {
        vec![
            ActivityBuilder::new(id, "Uneven ride", SportType::Ride, at, 3_600, UPLOAD)
                .average_power(200)
                .build(),
        ]
    })
    .await?;
    athlete
        .call("set_physiology", json!({ "ftp_watts": 250 }))
        .await?;
    // (200 / 250)² x 100 = 64 on the average over the whole hour.
    athlete
        .assert_the_load_reads(64.0, "before its detail read is kept")
        .await?;

    let resources = Arc::clone(&athlete.executor.resources);
    let repos = resources.repos();
    let algorithms = resources.cageux_config().algorithms.clone();
    let samples = uneven_samples();
    let mut analysed = None;
    for week in 1..=30 {
        let id = format!("session-{week}");
        let listed = repos
            .activity_cache
            .get_cached_activity(athlete.user_id, &athlete.tenant, UPLOAD, &id)
            .await?
            .expect("the listed ride");
        let mut detailed = serde_json::to_value(&listed)?;
        detailed["time_series_data"] = serde_json::to_value(&samples)?;
        let detailed: Activity = serde_json::from_value(detailed)?;
        // What the analysis of a session read scores: the detail read, its
        // samples in hand.
        analysed = read_power(&detailed, Some(250), &algorithms).training_stress_score;
        // Kept as every detail read is kept.
        assert!(
            store_detail(
                repos,
                resources.live_activities().as_ref(),
                athlete.tenant,
                athlete.user_id,
                UPLOAD,
                &detailed,
            )
            .await,
            "the detail of {id} is kept"
        );
    }
    let analysed = analysed.expect("the analysis scores the ride's power");
    assert!(
        analysed > 66.0,
        "the analysis scores the samples' normalized power over the 50 minutes ridden, \
         not the average: {analysed}"
    );

    // Warmed again, as the next capture warms it, the load scores what the
    // analysis does: over the hour, or on the average, it would read
    // otherwise.
    let (from, to) = default_window(&resources, athlete.user_id).await?;
    compute_and_persist_history(&resources, athlete.tenant, athlete.user_id, from, to).await?;
    athlete
        .assert_the_load_reads(analysed, "its detail read kept")
        .await?;
    let stored = athlete.analysis().await?["performance_metrics"]["training_stress_score"]
        .as_f64()
        .expect("the stored ride is scored");
    assert!(
        (stored - analysed).abs() < 0.5,
        "the analysis of the stored ride reads {stored}, the session read's {analysed}"
    );
    Ok(())
}

#[tokio::test]
async fn an_older_ride_asked_about_is_scored_again_on_its_samples() -> Result<()> {
    // A session ride whose detail was kept before details kept the samples'
    // figures: its stored day reads its average. Asking about it reads the
    // provider live, samples included (carnet#2153).
    let athlete = athlete(&|id, at| {
        vec![
            ActivityBuilder::new(id, "Uneven ride", SportType::Ride, at, 3_600, UPLOAD)
                .average_power(200)
                .build(),
        ]
    })
    .await?;
    athlete
        .call("set_physiology", json!({ "ftp_watts": 250 }))
        .await?;
    let resources = Arc::clone(&athlete.executor.resources);
    let repos = resources.repos();
    // Sixteen days back: past the activity list's fourteen-day detail window,
    // so no list read ever details it again.
    let asked = "session-3";
    let listed = repos
        .activity_cache
        .get_cached_activity(athlete.user_id, &athlete.tenant, UPLOAD, asked)
        .await?
        .expect("the listed ride");
    let mut read = serde_json::to_value(&listed)?;
    read["time_series_data"] = serde_json::to_value(uneven_samples())?;
    let read: Activity = serde_json::from_value(read)?;
    let analysed = read_power(&read, Some(250), &resources.cageux_config().algorithms)
        .training_stress_score
        .expect("the analysis scores the ride's power");

    keep_asked_read(&resources, athlete.tenant, athlete.user_id, UPLOAD, &read).await;

    let mut loads = athlete.stored().await?;
    loads.sort_by(f64::total_cmp);
    let (asked_day, others) = loads.split_last().expect("stored days");
    assert!(
        (asked_day - analysed).abs() < 0.5,
        "the day of the ride asked about reads its analysis, {analysed}: {loads:?}"
    );
    assert!(
        others.len() >= 4 && others.iter().all(|load| (load - 64.0).abs() < 0.5),
        "the rides nobody asked about keep their average: {loads:?}"
    );
    Ok(())
}
