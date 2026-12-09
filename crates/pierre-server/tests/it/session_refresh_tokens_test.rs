// ABOUTME: Repository tests for first-party refresh tokens on SQLite — store, exchange once atomically, revoke a family or a user
// ABOUTME: Pins the single-use exchange, the replay-revokes-the-family rule, and that revocation touches only live rows
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::SessionRefreshToken;
use pierre_database::backends::factory::Database;
use pierre_database::RepositoryRegistry;
use std::sync::Arc;
use uuid::Uuid;

use crate::common;

/// A record in a fresh family for `user_id`, expiring 30 days out.
fn record(user_id: Uuid, family_id: &str) -> SessionRefreshToken {
    let now = Timestamp::now();
    SessionRefreshToken {
        family_id: family_id.to_owned(),
        user_id,
        tenant_id: Some("tenant-a".to_owned()),
        client_id: Some("dravr-mobile".to_owned()),
        created_at: now,
        expires_at: now + Elapsed::days(30),
    }
}

async fn seeded() -> (Database, Arc<RepositoryRegistry>, Uuid) {
    let database = common::create_test_database().await.unwrap();
    let (user_id, _) = common::create_test_user(&database).await.unwrap();
    let repos = Arc::clone(database.repositories());
    ((*database).clone(), repos, user_id)
}

#[tokio::test]
async fn exchange_returns_the_record_once() {
    let (_db, repos, user_id) = seeded().await;
    let stored = record(user_id, "family-1");
    repos
        .session_refresh_tokens
        .store_token("token-1", &stored)
        .await
        .unwrap();

    let consumed = repos
        .session_refresh_tokens
        .rotate_token(
            "token-1",
            "token-2",
            &record(user_id, "family-1"),
            Timestamp::now(),
        )
        .await
        .unwrap()
        .expect("a live token exchanges");
    assert_eq!(consumed.family_id, "family-1");
    assert_eq!(consumed.user_id, user_id);
    assert_eq!(consumed.tenant_id.as_deref(), Some("tenant-a"));
    assert_eq!(consumed.client_id.as_deref(), Some("dravr-mobile"));

    // Consumed in the same transaction that stored its successor: a second
    // exchange sees a revoked row and stores nothing.
    let again = repos
        .session_refresh_tokens
        .rotate_token(
            "token-1",
            "token-3",
            &record(user_id, "family-1"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    assert!(again.is_none(), "a token exchanges exactly once");
    assert!(
        repos
            .session_refresh_tokens
            .live_token("token-3", Timestamp::now())
            .await
            .unwrap()
            .is_none(),
        "bug: a refused exchange stored a successor"
    );
    assert_eq!(
        repos
            .session_refresh_tokens
            .live_token("token-2", Timestamp::now())
            .await
            .unwrap()
            .map(|live| live.family_id),
        Some("family-1".to_owned()),
        "bug: the successor is not live in the presented token's family"
    );
}

/// A refresh never leaves its family without a live token: the presented
/// token is revoked only in the transaction that stores its successor, so a
/// successor that cannot be stored leaves the presented token live, and a
/// successor outside the family is refused (carnet#1857).
#[tokio::test]
async fn a_family_always_holds_a_live_token_across_a_refresh() {
    let (_db, repos, user_id) = seeded().await;
    let tokens = &repos.session_refresh_tokens;
    tokens
        .store_token("token-1", &record(user_id, "family-1"))
        .await
        .unwrap();
    tokens
        .store_token("taken", &record(user_id, "family-other"))
        .await
        .unwrap();
    let live = || async {
        tokens
            .family_live("family-1", user_id, Timestamp::now())
            .await
            .unwrap()
    };

    // The successor collides with a stored token: the store fails, and the
    // revoke of the presented token is rolled back with it.
    assert!(
        tokens
            .rotate_token(
                "token-1",
                "taken",
                &record(user_id, "family-1"),
                Timestamp::now()
            )
            .await
            .is_err(),
        "bug: a successor colliding with a stored token was stored"
    );
    assert!(live().await, "bug: a failed refresh left the family dead");
    assert!(
        tokens
            .live_token("token-1", Timestamp::now())
            .await
            .unwrap()
            .is_some(),
        "bug: a failed refresh consumed the presented token"
    );

    // A successor in another family is refused, the presented token kept.
    assert!(
        tokens
            .rotate_token(
                "token-1",
                "token-x",
                &record(user_id, "family-2"),
                Timestamp::now()
            )
            .await
            .is_err(),
        "bug: a successor outside the family was accepted"
    );
    assert!(
        live().await,
        "bug: a refused successor left the family dead"
    );

    // Ten refreshes in a row: the family is live after each one.
    let mut presented = "token-1".to_owned();
    for step in 2..12 {
        let successor = format!("token-{step}");
        tokens
            .rotate_token(
                &presented,
                &successor,
                &record(user_id, "family-1"),
                Timestamp::now(),
            )
            .await
            .unwrap()
            .expect("a live token exchanges");
        assert!(live().await, "bug: the family is dead after refresh {step}");
        presented = successor;
    }
}

#[tokio::test]
async fn an_unknown_or_expired_token_does_not_exchange() {
    let (_db, repos, user_id) = seeded().await;

    let unknown = repos
        .session_refresh_tokens
        .live_token("never-stored", Timestamp::now())
        .await
        .unwrap();
    assert!(unknown.is_none());

    let mut lapsed = record(user_id, "family-lapsed");
    lapsed.expires_at = Timestamp::now() - Elapsed::minutes(1);
    repos
        .session_refresh_tokens
        .store_token("token-lapsed", &lapsed)
        .await
        .unwrap();
    let expired = repos
        .session_refresh_tokens
        .live_token("token-lapsed", Timestamp::now())
        .await
        .unwrap();
    assert!(expired.is_none(), "an expired token is not live");
    let exchanged = repos
        .session_refresh_tokens
        .rotate_token(
            "token-lapsed",
            "token-after-lapse",
            &record(user_id, "family-lapsed"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    assert!(exchanged.is_none(), "an expired token does not exchange");
}

#[tokio::test]
async fn revoking_a_token_family_kills_its_live_successor_only() {
    let (_db, repos, user_id) = seeded().await;
    // Family A: token-a1 exchanged for token-a2, live. Family B: token-b1 live.
    repos
        .session_refresh_tokens
        .store_token("token-a1", &record(user_id, "family-a"))
        .await
        .unwrap();
    repos
        .session_refresh_tokens
        .rotate_token(
            "token-a1",
            "token-a2",
            &record(user_id, "family-a"),
            Timestamp::now(),
        )
        .await
        .unwrap()
        .expect("token-a1 exchanges");
    repos
        .session_refresh_tokens
        .store_token("token-b1", &record(user_id, "family-b"))
        .await
        .unwrap();

    // Presenting the rotated-out token-a1 again is a replay: it revokes the
    // one live member of its family, and reports that it did.
    let revoked = repos
        .session_refresh_tokens
        .revoke_token_family("token-a1", Timestamp::now())
        .await
        .unwrap();
    assert_eq!(revoked, 1, "only the live successor was left to revoke");

    let successor = repos
        .session_refresh_tokens
        .live_token("token-a2", Timestamp::now())
        .await
        .unwrap();
    assert!(
        successor.is_none(),
        "the replayed family's successor is dead"
    );

    // A second replay finds nothing live, which is how the service tells a
    // replay from a token it simply never issued.
    let again = repos
        .session_refresh_tokens
        .revoke_token_family("token-a1", Timestamp::now())
        .await
        .unwrap();
    assert_eq!(again, 0);

    // The other device's family was never touched.
    let other = repos
        .session_refresh_tokens
        .live_token("token-b1", Timestamp::now())
        .await
        .unwrap();
    assert!(other.is_some(), "an unrelated family is still live");

    // A token nobody issued revokes nothing.
    let unknown = repos
        .session_refresh_tokens
        .revoke_token_family("never-stored", Timestamp::now())
        .await
        .unwrap();
    assert_eq!(unknown, 0);
}

#[tokio::test]
async fn revoking_a_user_ends_every_device_session_and_nobody_elses() {
    let (db, repos, user_id) = seeded().await;
    let (other_user, _) = common::create_test_user_with_email(&db, "other@example.com")
        .await
        .unwrap();

    repos
        .session_refresh_tokens
        .store_token("phone", &record(user_id, "family-phone"))
        .await
        .unwrap();
    repos
        .session_refresh_tokens
        .store_token("tablet", &record(user_id, "family-tablet"))
        .await
        .unwrap();
    repos
        .session_refresh_tokens
        .store_token("someone-else", &record(other_user, "family-other"))
        .await
        .unwrap();

    let revoked = repos
        .session_refresh_tokens
        .revoke_user_tokens(user_id, Timestamp::now())
        .await
        .unwrap();
    assert_eq!(revoked, 2, "both of the user's devices, nobody else's");

    for token in ["phone", "tablet"] {
        let live = repos
            .session_refresh_tokens
            .live_token(token, Timestamp::now())
            .await
            .unwrap();
        assert!(live.is_none(), "{token} was revoked with its user");
    }
    let untouched = repos
        .session_refresh_tokens
        .live_token("someone-else", Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        untouched.map(|record| record.user_id),
        Some(other_user),
        "another user's session still exchanges"
    );
}
