// ABOUTME: Covers which of the athlete's workouts the agent reacts to, against whichever backend DATABASE_URL names
// ABOUTME: No row reads as key sessions, every choice persists and can be changed, one user never reads another's
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `user_reaction_preferences` holds which of the athlete's workouts the agent
//! reacts to when one syncs (carnet#2022). The statements are written once
//! and emitted for both backends, differing only in how the uuid reaches
//! `user_id`; `create_test_db` opens whichever `DATABASE_URL` names, so the
//! same assertions cover `SQLite` and `PostgreSQL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pierre_core::models::{ReactionChoice, User};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

/// A distinct user per call; the table's foreign key needs the row to exist.
async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("reaction-prefs-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Reaction Preferences Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

async fn read(repos: &RepositoryRegistry, user_id: Uuid) -> ReactionChoice {
    repos
        .reaction_preferences
        .get_reactions(user_id)
        .await
        .unwrap()
}

async fn write(repos: &RepositoryRegistry, user_id: Uuid, reactions: ReactionChoice) {
    repos
        .reaction_preferences
        .set_reactions(user_id, reactions)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_user_with_no_choice_gets_key_sessions() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;

    assert_eq!(
        read(repos, user_id).await,
        ReactionChoice::Key,
        "bug: a user with no row reads something other than key sessions"
    );
}

#[tokio::test]
async fn every_choice_is_stored_and_read_back() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;

    // From the default to each choice in turn, and back: every write after
    // the first replaces the stored row.
    for choice in [
        ReactionChoice::Every,
        ReactionChoice::Off,
        ReactionChoice::Key,
        ReactionChoice::Every,
    ] {
        write(repos, user_id, choice).await;
        assert_eq!(
            read(repos, user_id).await,
            choice,
            "bug: choosing {} was not stored",
            choice.as_str()
        );
    }
}

#[tokio::test]
async fn one_athletes_choice_never_reaches_another() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let other = fresh_user(repos).await;

    write(repos, user_id, ReactionChoice::Off).await;
    write(repos, other, ReactionChoice::Every).await;

    assert_eq!(
        read(repos, user_id).await,
        ReactionChoice::Off,
        "bug: another athlete's write replaced this athlete's choice"
    );
    assert_eq!(
        read(repos, other).await,
        ReactionChoice::Every,
        "bug: one athlete's choice reached another's row"
    );
}
