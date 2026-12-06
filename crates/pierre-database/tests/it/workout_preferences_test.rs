// ABOUTME: Covers the per-user workout preferences against whichever backend DATABASE_URL names
// ABOUTME: No row reads as the credit on, turning it off persists and can be undone, an empty write keeps it, one user never reads another's
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `user_workout_preferences` holds what an athlete chose about the workouts
//! Dravr writes to their provider calendar (carnet#2019). The statements are
//! written once and emitted for both backends, differing only in how the uuid
//! reaches `user_id`; `create_test_db` opens whichever `DATABASE_URL` names,
//! so the same assertions cover `SQLite` and `PostgreSQL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pierre_core::models::User;
use pierre_database::repositories::{WorkoutPreferences, WorkoutPreferencesUpdate};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

/// A distinct user per call; the table's foreign key needs the row to exist.
async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("workout-prefs-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Workout Preferences Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

async fn read(repos: &RepositoryRegistry, user_id: Uuid) -> WorkoutPreferences {
    repos
        .workout_preferences
        .get_workout_preferences(user_id)
        .await
        .unwrap()
}

async fn write(repos: &RepositoryRegistry, user_id: Uuid, credit_dravr: Option<bool>) {
    repos
        .workout_preferences
        .set_workout_preferences(user_id, WorkoutPreferencesUpdate { credit_dravr })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_user_with_no_choice_credits_dravr() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;

    let prefs = read(repos, user_id).await;
    assert_eq!(
        prefs,
        WorkoutPreferences::default(),
        "bug: a user with no row reads something other than the defaults"
    );
    assert!(
        prefs.credit_dravr,
        "bug: a user who chose nothing does not credit Dravr"
    );
}

#[tokio::test]
async fn turning_the_credit_off_persists_and_can_be_undone() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let other = fresh_user(repos).await;

    write(repos, user_id, Some(false)).await;
    assert_eq!(
        read(repos, user_id).await,
        WorkoutPreferences {
            credit_dravr: false
        },
        "bug: turning the credit off was not stored"
    );
    // Scoped by user: the other athlete still credits Dravr.
    assert!(
        read(repos, other).await.credit_dravr,
        "bug: one athlete's choice reached another's row"
    );

    write(repos, user_id, Some(true)).await;
    assert!(
        read(repos, user_id).await.credit_dravr,
        "bug: turning the credit back on was not stored"
    );
}

#[tokio::test]
async fn a_write_without_the_field_keeps_what_is_stored() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let fresh = fresh_user(repos).await;

    // A first write naming nothing creates the row at the default: on, never
    // the off a FALSE fallback would store.
    write(repos, fresh, None).await;
    assert!(
        read(repos, fresh).await.credit_dravr,
        "bug: a first write naming nothing stored the credit off"
    );

    // Once off, a write naming nothing leaves it off.
    write(repos, user_id, Some(false)).await;
    write(repos, user_id, None).await;
    assert!(
        !read(repos, user_id).await.credit_dravr,
        "bug: a write naming nothing reset a stored choice"
    );
}
