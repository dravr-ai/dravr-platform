// ABOUTME: Integration tests for UserOnboardingRepository — durable per-user onboarding step state
// ABOUTME: Runs on whichever backend the shared test factory opens; SQLite-vs-PG parity lives in database_parity_test
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Repository-level tests for `user_onboarding`: upsert-in-place on the
//! `(user_id, step_id)` key, nullable `chosen_channel` round-trip, and per-user
//! scoping.

use crate::common;

use dravr_tronc::dates::Timestamp;
use pierre_database::repositories::{OnboardingResetScope, STEP_PLAN};
use uuid::Uuid;

#[tokio::test]
async fn user_onboarding_step_roundtrip_and_upsert() {
    common::init_server_config();
    let database = common::create_test_database().await.expect("test db");
    let repos = database.repositories();
    let (user_id, _user) = common::create_test_user(&database)
        .await
        .expect("test user");
    let uid = user_id.to_string();

    // A plain step, plus the messaging-channel step carrying a chosen_channel.
    repos
        .user_onboarding
        .set_onboarding_step(&uid, "profile_type", "complete", None, Some("t1"))
        .await
        .expect("set profile_type");
    repos
        .user_onboarding
        .set_onboarding_step(
            &uid,
            "messaging_channel",
            "complete",
            Some("telegram"),
            Some("t1"),
        )
        .await
        .expect("set messaging_channel");

    // Re-mark profile_type: the upsert must overwrite in place, not duplicate.
    repos
        .user_onboarding
        .set_onboarding_step(&uid, "profile_type", "skipped", None, None)
        .await
        .expect("re-set profile_type");

    let mut steps = repos
        .user_onboarding
        .get_onboarding_steps(&uid)
        .await
        .expect("get steps");
    steps.sort_by(|a, b| a.step_id.cmp(&b.step_id));

    assert_eq!(
        steps.len(),
        2,
        "upsert overwrote profile_type rather than inserting"
    );

    let messaging = steps
        .iter()
        .find(|s| s.step_id == "messaging_channel")
        .expect("messaging_channel row");
    assert_eq!(messaging.status, "complete");
    assert_eq!(messaging.chosen_channel.as_deref(), Some("telegram"));

    let profile = steps
        .iter()
        .find(|s| s.step_id == "profile_type")
        .expect("profile_type row");
    assert_eq!(profile.status, "skipped", "upsert overwrote the status");
    assert_eq!(
        profile.chosen_channel, None,
        "NULL chosen_channel reads back as None"
    );
    let written = profile.updated_at.expect("updated_at reads as an instant");
    assert!(
        (Timestamp::now() - written).num_minutes().abs() < 5,
        "updated_at is the engine clock at the write, in UTC: {written}"
    );
}

/// A step is cleared only while it holds the status named, for the user
/// named: an answer written over it, another step and another user stay.
#[tokio::test]
async fn clearing_a_step_deletes_it_only_while_it_holds_that_status() {
    common::init_server_config();
    let database = common::create_test_database().await.expect("test db");
    let onboarding = &database.repositories().user_onboarding;
    let (user_id, _user) = common::create_test_user(&database)
        .await
        .expect("test user");
    let uid = user_id.to_string();
    let other = Uuid::new_v4().to_string();
    for (user, step, status) in [
        (&uid, "about_you", "not_applicable"),
        (&uid, "parq", "complete"),
        (&other, "about_you", "not_applicable"),
    ] {
        onboarding
            .set_onboarding_step(user, step, status, None, None)
            .await
            .expect("seed a step");
    }

    for step in ["about_you", "parq", "profile_type"] {
        onboarding
            .clear_onboarding_step(&uid, step, "not_applicable")
            .await
            .expect("a step with no such row is no error");
    }

    let left = onboarding.get_onboarding_steps(&uid).await.expect("steps");
    let left: Vec<_> = left
        .iter()
        .map(|step| (step.step_id.as_str(), step.status.as_str()))
        .collect();
    assert_eq!(
        left,
        [("parq", "complete")],
        "bug: the waiver stayed, or the answered step went with it"
    );
    assert_eq!(
        onboarding
            .get_onboarding_steps(&other)
            .await
            .expect("the other user's steps")
            .len(),
        1,
        "bug: another user's step was cleared"
    );
}

#[tokio::test]
async fn user_onboarding_steps_are_scoped_per_user() {
    common::init_server_config();
    let database = common::create_test_database().await.expect("test db");
    let repos = database.repositories();
    let (user_id, _u1) = common::create_test_user(&database).await.expect("user a");

    repos
        .user_onboarding
        .set_onboarding_step(&user_id.to_string(), "profile_type", "complete", None, None)
        .await
        .expect("set for user a");

    // A different user_id (never inserted — no FK, so it need not exist) sees none
    // of user a's rows: reads are scoped by user_id.
    let other_id = Uuid::new_v4().to_string();
    let other = repos
        .user_onboarding
        .get_onboarding_steps(&other_id)
        .await
        .expect("get for a different user");
    assert!(
        other.is_empty(),
        "a different user must not see user a's steps"
    );
}

/// An admin's onboarding reset returns the wizard to its start and keeps the
/// plan the account chose: a reset is not a new choice of plan (carnet#1062).
#[tokio::test]
async fn an_onboarding_reset_keeps_the_plan_choice() {
    common::init_server_config();
    let database = common::create_test_database().await.expect("test db");
    let onboarding = &database.repositories().user_onboarding;
    let (user_id, _user) = common::create_test_user(&database)
        .await
        .expect("test user");
    let uid = user_id.to_string();
    for (step, status) in [("profile_type", "complete"), (STEP_PLAN, "complete")] {
        onboarding
            .set_onboarding_step(&uid, step, status, None, None)
            .await
            .expect("seed a step");
    }

    for scope in [
        OnboardingResetScope::OnboardingOnly,
        OnboardingResetScope::WithMemory,
    ] {
        onboarding
            .reset_onboarding(&uid, scope)
            .await
            .expect("the reset runs");
        let left = onboarding.get_onboarding_steps(&uid).await.expect("steps");
        let left: Vec<_> = left
            .iter()
            .map(|step| (step.step_id.as_str(), step.status.as_str()))
            .collect();
        assert_eq!(
            left,
            [(STEP_PLAN, "complete")],
            "bug: the {scope:?} reset cleared the plan choice or kept a wizard step"
        );
    }
}
