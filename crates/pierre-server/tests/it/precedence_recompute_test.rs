// ABOUTME: The precedence recompute recomputes every stored rollup once per precedence generation, then stands down
// ABOUTME: A stored day computed under an earlier generation is rewritten; a pass under the current one does nothing

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Athlete Data Consolidation S3: which copy of a workout stands for its
//! session changed, so every athlete's persisted training history — scored
//! when computed — is recomputed once under the new rule, and the generation
//! recorded so later passes stand down.

use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::constants::oauth_providers::{STRAVA, UPLOAD};
use pierre_core::models::{
    ActivityBuilder, ConnectionType, DailyTrainingState, SportType, UserPhysiologicalProfile,
};
use pierre_mcp_server::services::precedence_recompute::{
    run_precedence_recompute_pass, PrecedenceRecomputeReport, GENERATION_SETTING_KEY,
    PRECEDENCE_GENERATION,
};
use pierre_mcp_server::tools::runtime_adapter::into_runtime;
use pierre_tool_runtime::training_history_compute::{compute_and_persist_history, default_window};

use crate::common;

#[tokio::test]
async fn a_stale_rollup_is_recomputed_once_then_the_pass_stands_down() {
    let resources = common::create_test_server_resources().await.unwrap();
    let email = format!("precedence-{}@example.com", uuid::Uuid::new_v4());
    let (user_id, _user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let repos = &resources.common.repos;
    let today = Timestamp::now().utc_date();
    let runs: Vec<_> = (1..=10)
        .map(|day| {
            ActivityBuilder::new(
                format!("upload-run-{day}"),
                "Run",
                SportType::Run,
                Timestamp::now() - Elapsed::days(day),
                3_600,
                UPLOAD,
            )
            .distance_meters(10_000.0)
            .average_heart_rate(150)
            .build()
        })
        .collect();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant, UPLOAD, &runs)
        .await
        .unwrap();
    // A day computed under the previous rule, its load a figure the stored
    // workouts do not give.
    let mut stale = DailyTrainingState::zero(today - Elapsed::days(1));
    stale.daily_load = 999.0;
    repos
        .training_history
        .upsert_training_history_batch(tenant, user_id, &[stale])
        .await
        .unwrap();
    let database = Arc::clone(&resources.agent.database);
    let runtime = into_runtime(&resources);

    let report = run_precedence_recompute_pass(&database, &runtime)
        .await
        .unwrap();

    assert!(report.recorded, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    assert!(report.recomputed >= 1, "{report:?}");
    let stored = database
        .get_system_setting(GENERATION_SETTING_KEY)
        .await
        .unwrap()
        .expect("generation recorded");
    assert_eq!(
        stored.value,
        PRECEDENCE_GENERATION.to_string(),
        "bug: the recorded generation is not this build's"
    );
    let day = repos
        .training_history
        .get_training_history(
            tenant,
            user_id,
            today - Elapsed::days(1),
            today - Elapsed::days(1),
        )
        .await
        .unwrap();
    assert!(
        day.iter()
            .all(|state| (state.daily_load - 999.0).abs() > f64::EPSILON),
        "the stale day was recomputed: {day:?}"
    );

    let again = run_precedence_recompute_pass(&database, &runtime)
        .await
        .unwrap();
    assert_eq!(
        again,
        PrecedenceRecomputeReport::default(),
        "the current generation stands down"
    );
}

/// An athlete holding stored days but nothing to recompute them from — every
/// connection gone, nothing of their own uploaded — owes no recompute: one
/// such athlete must not keep the generation unrecorded, or every pass would
/// recompute every athlete's history again (review of carnet#1303).
#[tokio::test]
async fn an_athlete_with_nothing_to_recompute_from_lets_the_generation_record() {
    let resources = common::create_test_server_resources().await.unwrap();
    let email = format!("precedence-gone-{}@example.com", uuid::Uuid::new_v4());
    let (user_id, _user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let today = Timestamp::now().utc_date();
    let mut kept = DailyTrainingState::zero(today - Elapsed::days(3));
    kept.daily_load = 120.0;
    resources
        .common
        .repos
        .training_history
        .upsert_training_history_batch(tenant, user_id, &[kept])
        .await
        .unwrap();
    let database = Arc::clone(&resources.agent.database);
    let runtime = into_runtime(&resources);

    let report = run_precedence_recompute_pass(&database, &runtime)
        .await
        .unwrap();

    assert_eq!(report.failed, 0, "{report:?}");
    assert!(report.recorded, "{report:?}");
    assert_eq!(
        database
            .get_system_setting(GENERATION_SETTING_KEY)
            .await
            .unwrap()
            .map(|setting| setting.value),
        Some(PRECEDENCE_GENERATION.to_string())
    );
}

/// An athlete whose only connection needs reconnecting and whose cache holds
/// no workout has nothing the rule could re-rank: their recompute fails on
/// the reconnect prompt, and that must not keep the generation unrecorded
/// (seen on dev after group B deployed: the pass recomputed every athlete
/// again each half hour).
#[tokio::test]
async fn an_athlete_whose_connection_needs_reconnecting_lets_the_generation_record() {
    let resources = common::create_test_server_resources().await.unwrap();
    let email = format!("precedence-lapsed-{}@example.com", uuid::Uuid::new_v4());
    let (user_id, _user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let repos = &resources.common.repos;
    repos
        .provider_connections
        .register_connection(user_id, tenant, STRAVA, &ConnectionType::OAuth, None)
        .await
        .unwrap();
    repos
        .provider_connections
        .mark_needs_reauth(user_id, tenant, STRAVA, None, Timestamp::now())
        .await
        .unwrap();
    let today = Timestamp::now().utc_date();
    let mut kept = DailyTrainingState::zero(today - Elapsed::days(3));
    kept.daily_load = 120.0;
    repos
        .training_history
        .upsert_training_history_batch(tenant, user_id, &[kept])
        .await
        .unwrap();
    let database = Arc::clone(&resources.agent.database);
    let runtime = into_runtime(&resources);

    let report = run_precedence_recompute_pass(&database, &runtime)
        .await
        .unwrap();

    assert_eq!(
        report.failed, 0,
        "bug: a lapsed connection counted as a failed recompute: {report:?}"
    );
    assert!(
        report.recorded,
        "bug: the generation was held back: {report:?}"
    );
}

/// A rollout runs two revisions at once: the old one must not take a newer
/// generation for a stale one and recompute every history back under its
/// older rule (review of carnet#1315). A generation this build's or later
/// stands down, untouched.
#[tokio::test]
async fn a_later_generation_stored_by_a_newer_revision_stands() {
    let resources = common::create_test_server_resources().await.unwrap();
    let email = format!("precedence-newer-{}@example.com", uuid::Uuid::new_v4());
    let (user_id, _user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let today = Timestamp::now().utc_date();
    let mut kept = DailyTrainingState::zero(today - Elapsed::days(1));
    kept.daily_load = 999.0;
    resources
        .common
        .repos
        .training_history
        .upsert_training_history_batch(tenant, user_id, &[kept])
        .await
        .unwrap();
    let database = Arc::clone(&resources.agent.database);
    let newer = (PRECEDENCE_GENERATION + 1).to_string();
    database
        .set_system_setting(GENERATION_SETTING_KEY, &newer)
        .await
        .unwrap();
    let runtime = into_runtime(&resources);

    let report = run_precedence_recompute_pass(&database, &runtime)
        .await
        .unwrap();

    assert_eq!(
        report,
        PrecedenceRecomputeReport::default(),
        "bug: an older revision recomputed under a newer generation"
    );
    let stored = database
        .get_system_setting(GENERATION_SETTING_KEY)
        .await
        .unwrap()
        .expect("generation kept");
    assert_eq!(stored.value, newer, "bug: the generation was written down");
}

/// The generation stored by a build that still took a provider's TSS over a
/// ride's power against the saved FTP (carnet#2117).
const PROVIDER_TSS_FIRST_GENERATION: &str = "4";

/// A history computed while the provider's TSS stood over a ride's power
/// against the saved FTP is rescored whole, once: every stored day reads the
/// saved FTP after one pass, and the next pass does nothing (carnet#2117).
#[tokio::test]
async fn a_history_scored_on_the_providers_tss_is_rescored_on_the_saved_ftp_once() {
    let resources = common::create_test_server_resources().await.unwrap();
    let email = format!("precedence-ftp-{}@example.com", uuid::Uuid::new_v4());
    let (user_id, _user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let repos = &resources.common.repos;
    let mut profile = UserPhysiologicalProfile::new(user_id, SportType::Ride);
    profile.ftp_watts = Some(250);
    repos
        .user_physiological_profile
        .upsert_user_physiological_profile(tenant, user_id, &profile)
        .await
        .unwrap();
    // An hour at 231 W every third day for 200 days, deep enough to warm the
    // default window: 85 TSS against the saved 250 W, 49 by the provider.
    let rides: Vec<_> = (0..=66)
        .map(|ride| {
            ActivityBuilder::new(
                format!("upload-ride-{ride}"),
                "Ride",
                SportType::Ride,
                Timestamp::now() - Elapsed::days(ride * 3 + 1),
                3_600,
                UPLOAD,
            )
            .normalized_power(231)
            .training_stress_score(49.0)
            .build()
        })
        .collect();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant, UPLOAD, &rides)
        .await
        .unwrap();
    let database = Arc::clone(&resources.agent.database);
    let runtime = into_runtime(&resources);
    let (from, to) = default_window(&runtime, user_id).await.unwrap();
    compute_and_persist_history(&runtime, tenant, user_id, from, to)
        .await
        .unwrap();
    let stored = || async {
        repos
            .training_history
            .get_training_history(tenant, user_id, from, to)
            .await
            .unwrap()
    };
    let on_the_saved_ftp = stored().await;
    let loads = |days: &[DailyTrainingState]| -> Vec<f64> {
        days.iter()
            .map(|day| day.daily_load)
            .filter(|load| *load > 0.0)
            .collect()
    };
    assert!(
        loads(&on_the_saved_ftp).len() > 20
            && loads(&on_the_saved_ftp)
                .iter()
                .all(|load| (load - 85.0).abs() < 1e-9),
        "every ride scored on the saved FTP: {:?}",
        loads(&on_the_saved_ftp)
    );
    // The rows as the earlier build left them: every load 49/85 of these.
    let on_the_providers_tss: Vec<DailyTrainingState> = on_the_saved_ftp
        .iter()
        .cloned()
        .map(|mut day| {
            let share = 49.0 / 85.0;
            day.daily_load *= share;
            day.ctl *= share;
            day.atl *= share;
            day.tsb *= share;
            day.form_ctl *= share;
            day
        })
        .collect();
    repos
        .training_history
        .upsert_training_history_batch(tenant, user_id, &on_the_providers_tss)
        .await
        .unwrap();
    database
        .set_system_setting(GENERATION_SETTING_KEY, PROVIDER_TSS_FIRST_GENERATION)
        .await
        .unwrap();

    let report = run_precedence_recompute_pass(&database, &runtime)
        .await
        .unwrap();

    assert!(
        report.recorded && report.recomputed == 1 && report.failed == 0,
        "bug: the pass left the history as it was: {report:?}"
    );
    assert_eq!(
        stored().await,
        on_the_saved_ftp,
        "bug: a stored day still reads the provider's TSS"
    );

    let again = run_precedence_recompute_pass(&database, &runtime)
        .await
        .unwrap();
    assert_eq!(
        again,
        PrecedenceRecomputeReport::default(),
        "bug: the history was recomputed twice"
    );
}
