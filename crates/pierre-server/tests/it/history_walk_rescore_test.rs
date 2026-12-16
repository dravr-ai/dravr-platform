// ABOUTME: A history walk's end scores again every stored training day older than the ninety a step rewarms
// ABOUTME: A ride that gained its normalized power counts at it, and a rescore that failed is run again before the walk ends

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The training load a re-walk leaves behind it (carnet#2118, carnet#2105).
//
// This `//!` precedes the module-level `#![cfg]` so the docs survive a build
// without the features.
//
// A day of the daily rollup is scored when it is stored. A walk that gives a
// five-month-old ride its normalized power changes what that day should
// read, and a step rewarms the last ninety days alone, so the walk's end
// scores the older days again.
//
// The service and Strava are the loopback stand-ins of the hand-off suite
// (test doubles, per the repo's mock rule).
#![cfg(all(
    feature = "provider-strava",
    feature = "provider-garmin",
    feature = "health-sync"
))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::history_walk_handoff_test::Fixture;
use crate::history_walk_recapture_test::{ask, athlete_with_stale_grant_rows, walk_out, Rides};

use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_core::constants::oauth_providers::STRAVA;
use pierre_core::models::{
    ActivityBuilder, DailyTrainingState, SportType, UserPhysiologicalProfile,
};
use pierre_database::repositories::BackfillJobState;
use pierre_tool_runtime::training_history_compute::{compute_and_persist_history, default_window};
use tokio::time::sleep;

/// The athlete's FTP, saved before any day was scored.
const FTP: u32 = 250;

/// An hour at the metered ride's 201 W average, and at its 226 W normalized
/// power, against [`FTP`]: (201/250)² and (226/250)² of 100 TSS.
const AT_AVERAGE: f64 = 65.0;
const AT_NP: f64 = 82.0;

/// How far back the stored days reach: past the recent metered ride, 150 days
/// ago, and well past the ninety days a step rewarms.
const STORED_DAYS: i64 = 200;

/// The days before the stored ones a read of them warms up on, 72 of them: the
/// athlete rode around their start, so every stored day stands.
const WARMUP_RIDES: RangeInclusive<i64> = STORED_DAYS + 68..=STORED_DAYS + 76;

/// Long past what a step whose read was answered takes to settle its row.
const STEP_SETTLE: Duration = Duration::from_secs(1);

/// While renamed, no stored day can be read or written.
const BREAK_STORED_DAYS: &str =
    "ALTER TABLE training_history RENAME COLUMN daily_load TO daily_load_unread";

/// Undoes [`BREAK_STORED_DAYS`].
const MEND_STORED_DAYS: &str =
    "ALTER TABLE training_history RENAME COLUMN daily_load_unread TO daily_load";

/// The stored days' span, ending on the athlete's today.
async fn span(fx: &Fixture) -> (CivilDate, CivilDate) {
    let (_, to) = default_window(&fx.runtime(), fx.user_id).await.unwrap();
    (to - Elapsed::days(STORED_DAYS), to)
}

/// The stored days, oldest first.
async fn stored(fx: &Fixture) -> Vec<DailyTrainingState> {
    let (from, to) = span(fx).await;
    fx.resources
        .common
        .repos
        .training_history
        .get_training_history(fx.tenant, fx.user_id, from, to)
        .await
        .unwrap()
}

/// The load of the recent metered ride's day, the only one older than
/// ninety days with any.
async fn load_of_the_metered_ride(fx: &Fixture) -> f64 {
    let ninety_days_ago = span(fx).await.1 - Elapsed::days(90);
    let loads: Vec<f64> = stored(fx)
        .await
        .iter()
        .filter(|day| day.date < ninety_days_ago && day.daily_load > 0.0)
        .map(|day| day.daily_load)
        .collect();
    assert_eq!(
        loads.len(),
        1,
        "one older stored day holds a ride: {loads:?}"
    );
    loads[0]
}

/// The athlete of the recapture suite with an FTP saved and [`STORED_DAYS`]
/// of daily load stored, scored while the grant's rides had no NP.
async fn athlete_scored_on_average_power(rides: &Rides) -> Fixture {
    let fx = athlete_with_stale_grant_rows(rides, true).await;
    let mut profile = UserPhysiologicalProfile::new(fx.user_id, SportType::Ride);
    profile.ftp_watts = Some(FTP);
    fx.resources
        .common
        .repos
        .user_physiological_profile
        .upsert_user_physiological_profile(fx.tenant, fx.user_id, &profile)
        .await
        .unwrap();
    let warmup: Vec<_> = WARMUP_RIDES
        .map(|days_ago| {
            ActivityBuilder::new(
                format!("warmup-{days_ago}"),
                "Ride",
                SportType::Ride,
                Timestamp::now() - Elapsed::days(days_ago),
                3_600,
                STRAVA,
            )
            .build()
        })
        .collect();
    fx.resources
        .common
        .repos
        .activity_cache
        .upsert_activities(fx.user_id, &fx.tenant, STRAVA, &warmup)
        .await
        .unwrap();
    let (from, to) = span(&fx).await;
    let computed = compute_and_persist_history(&fx.runtime(), fx.tenant, fx.user_id, from, to)
        .await
        .unwrap();
    assert!(
        computed.is_complete() && !computed.capture_requested,
        "the stored rides reach deep enough to score every day, so nothing is asked"
    );
    assert!(
        (load_of_the_metered_ride(&fx).await - AT_AVERAGE).abs() < 1e-9,
        "the ride's day is scored on its average power"
    );
    fx
}

/// The walk gives a five-month-old ride its normalized power. Its end scores
/// the ride's day on it, and the stored days are the same days as before.
#[tokio::test]
async fn a_walks_end_scores_its_older_days_again() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_scored_on_average_power(&rides).await;
    let days = stored(&fx).await.len();

    assert!(ask(&fx).await, "the history is walked again");
    walk_out(&fx, 1).await;
    let load = load_of_the_metered_ride(&fx).await;
    assert!(
        (load - AT_NP).abs() < 1e-9,
        "bug: a ride the walk gave its NP still counts {load}, scored on its average power"
    );
    assert_eq!(
        stored(&fx).await.len(),
        days,
        "bug: the rescore stored days nobody asked for, or dropped some"
    );
}

/// A rescore that fails, or whose instance dies under it, keeps the walk
/// owed: the sweep runs the last step again, and the walk ends only once the
/// older days are scored.
#[tokio::test]
async fn a_walk_whose_rescore_failed_is_not_ended() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_scored_on_average_power(&rides).await;
    assert!(ask(&fx).await, "the history is walked again");
    fx.reach_the_api_phase().await;
    fx.execute(BREAK_STORED_DAYS).await;
    // Four years of the grant's list, the last of them empty: the walk's end.
    let deadline = Instant::now() + Duration::from_secs(20);
    while fx.strava.listing_count() < 4 {
        assert!(Instant::now() < deadline, "the last page was never read");
        fx.sweep(true).await;
    }
    sleep(STEP_SETTLE).await;
    let state = fx.state().await;
    fx.execute(MEND_STORED_DAYS).await;
    assert_eq!(
        state,
        Some(BackfillJobState::Owed),
        "bug: the walk ended with its older days still scored on average power"
    );

    fx.lapse_leases().await;
    walk_out(&fx, 1).await;
    let load = load_of_the_metered_ride(&fx).await;
    assert!(
        (load - AT_NP).abs() < 1e-9,
        "bug: the step the sweep ran again did not score the older days: {load}"
    );
}
