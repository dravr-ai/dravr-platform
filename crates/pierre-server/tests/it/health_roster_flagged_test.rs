// ABOUTME: carnet#2130: which connections flagged for a reconnect the scheduled health sync still visits
// ABOUTME: An OAuth grant or API key once a day across instances, a revoked one or a session never, a re-armed one again

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A WHOOP grant flagged `needs_reauth` stayed on the scheduled sync's roster
//! on every poll, so each poll posted a refresh WHOOP refused. These tests read
//! the roster as the cycle does, through `list_connected_users`, with the flag
//! and the last visit stamped at the age each case needs.
#![cfg(feature = "health-sync")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use async_trait::async_trait;
use dravr_enforme::error::{EnformeError, EnformeResult};
use dravr_enforme::models::connection::ProviderCredentials;
use dravr_enforme::traits::connection_store::UserConnectionStore;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{ConnectionType, TenantId, UserOAuthToken, API_KEY_TOKEN_TYPE};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_providers::request_budget::{
    budget_counter_key, budget_period, ProviderRateLimiter, RequestBudget, ONE_DAY, PLATFORM_SCOPE,
};
use pierre_services::delegated_wellness::DelegatedWellness;
use pierre_services::health_sync::{PierreSyncStorage, SyncCredentialRefresher};
use pierre_test_support::db::create_test_db;
use secrecy::SecretString;
use uuid::Uuid;

use crate::db_fixtures::seed_user;

/// The OAuth app the held-budget case counts WHOOP requests for.
const APP: &str = "whoop-roster-app";

/// One athlete's connection to `backend`.
struct Connected {
    user_id: Uuid,
    tenant: TenantId,
    backend: &'static str,
}

/// An athlete connected to `backend` with a credential of kind `token_type`:
/// the token row and the connection row a connect writes.
async fn connect(db: &Database, backend: &'static str, token_type: &str) -> Connected {
    let (user_id, tenant) = seed_user(db).await;
    let now = Timestamp::now();
    let repos = db.repositories();
    repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id,
            tenant_id: tenant.to_string(),
            provider: backend.to_owned(),
            access_token: SecretString::from("stored-credential".to_owned()),
            refresh_token: None,
            token_type: token_type.to_owned(),
            expires_at: None,
            scope: None,
            provider_user_id: None,
            oauth_app_client_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    repos
        .provider_connections
        .register_connection(user_id, tenant, backend, &ConnectionType::OAuth, None)
        .await
        .unwrap();
    Connected {
        user_id,
        tenant,
        backend,
    }
}

/// Write `status` on the connection, flagged `flagged_hours` ago and last
/// retried `retried_hours` ago. No repository writes an old stamp, nor
/// `revoked`, so the test sets the columns itself.
async fn stamp(
    db: &Database,
    held: &Connected,
    status: &str,
    flagged_hours: i64,
    retried_hours: Option<i64>,
) {
    const SQL: &str = "UPDATE provider_connections \
         SET status = $1, status_changed_at = $2, reauth_retry_at = $3 \
         WHERE user_id = $4 AND tenant_id = $5 AND provider = $6";
    let ago = |hours: i64| Timestamp::now() - Elapsed::hours(hours);
    let (flagged, retried) = (ago(flagged_hours), retried_hours.map(ago));
    let (user, tenant) = (held.user_id.to_string(), held.tenant.to_string());
    let affected = match db.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query(SQL)
            .bind(status)
            .bind(flagged)
            .bind(retried)
            .bind(&user)
            .bind(&tenant)
            .bind(held.backend)
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query(SQL)
            .bind(status)
            .bind(flagged)
            .bind(retried)
            .bind(&user)
            .bind(&tenant)
            .bind(held.backend)
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
    };
    assert_eq!(affected, 1, "test setup: the connection is stamped");
}

/// Whether `storage`'s roster for `provider` lists the athlete.
async fn lists(storage: &PierreSyncStorage, provider: &str, athlete: &Connected) -> bool {
    let id = athlete.user_id.to_string();
    storage
        .list_connected_users(provider)
        .await
        .unwrap()
        .iter()
        .any(|user| user.user_id == id)
}

/// A grant flagged within the day is left out from the first poll, its flag
/// being that day's attempt; the healthy athlete beside it keeps syncing, and
/// a reconnect puts it back at the next poll.
#[tokio::test]
async fn a_grant_flagged_within_the_day_is_left_out_until_it_is_reconnected() {
    let db = create_test_db().await.unwrap();
    let storage = PierreSyncStorage::new(db.repositories());
    let healthy = connect(&db, "whoop", "Bearer").await;
    let flagged = connect(&db, "whoop", "Bearer").await;
    stamp(&db, &flagged, "needs_reauth", 23, None).await;

    assert!(
        !lists(&storage, "whoop", &flagged).await,
        "bug: a grant flagged 23 hours ago is visited"
    );
    assert!(
        lists(&storage, "whoop", &healthy).await,
        "bug: a healthy athlete left the roster with the flagged one"
    );
    db.repositories()
        .provider_connections
        .mark_active(flagged.user_id, flagged.tenant, "whoop")
        .await
        .unwrap();
    for poll in 1..=2 {
        assert!(
            lists(&storage, "whoop", &flagged).await,
            "bug: the reconnected athlete is off the roster at poll {poll}"
        );
    }
}

/// A grant flagged for over a day is visited once, whichever instance polls
/// first, and again a day after that visit.
#[tokio::test]
async fn a_flagged_grant_is_visited_once_a_day_across_instances() {
    let db = create_test_db().await.unwrap();
    let here = PierreSyncStorage::new(db.repositories());
    let there = PierreSyncStorage::new(db.repositories());
    let grant = connect(&db, "whoop", "Bearer").await;
    stamp(&db, &grant, "needs_reauth", 25, None).await;

    assert!(
        lists(&here, "whoop", &grant).await,
        "bug: the daily visit that sends the reminders is gone"
    );
    assert!(
        !lists(&there, "whoop", &grant).await,
        "bug: a second instance visited the grant the same day"
    );
    assert!(
        !lists(&here, "whoop", &grant).await,
        "bug: the next poll visited the grant again"
    );

    stamp(&db, &grant, "needs_reauth", 72, Some(23)).await;
    assert!(
        !lists(&here, "whoop", &grant).await,
        "bug: the grant is visited 23 hours after its last visit"
    );
    stamp(&db, &grant, "needs_reauth", 72, Some(25)).await;
    assert!(
        lists(&there, "whoop", &grant).await,
        "bug: the grant is not visited a day after its last visit"
    );
}

/// A flagged API key is visited once a day like a grant, while a flagged
/// session is never visited, and its own retry's claim is left untouched.
#[tokio::test]
async fn a_flagged_api_key_is_visited_daily_and_a_flagged_session_never() {
    let db = create_test_db().await.unwrap();
    let storage = PierreSyncStorage::new(db.repositories());
    let key = connect(&db, "intervals_icu", API_KEY_TOKEN_TYPE).await;
    let session = connect(&db, "sciotte_coros", "session").await;
    for athlete in [&key, &session] {
        stamp(&db, athlete, "needs_reauth", 25, None).await;
    }

    assert!(
        lists(&storage, "intervals_icu", &key).await,
        "bug: a flagged API key lost its daily visit"
    );
    assert!(
        !lists(&storage, "intervals_icu", &key).await,
        "bug: a flagged API key is visited on every poll"
    );
    assert!(
        !lists(&storage, "coros", &session).await,
        "bug: a flagged session is visited"
    );
    let retry_left = db
        .repositories()
        .provider_connections
        .claim_reauth_retry(
            session.user_id,
            session.tenant,
            "sciotte_coros",
            Timestamp::now() - Elapsed::hours(6),
        )
        .await
        .unwrap();
    assert!(retry_left, "bug: the roster spent the session's own retry");
}

/// A revoked grant is never visited, however long ago it was revoked.
#[tokio::test]
async fn a_revoked_grant_is_never_visited() {
    let db = create_test_db().await.unwrap();
    let storage = PierreSyncStorage::new(db.repositories());
    let grant = connect(&db, "whoop", "Bearer").await;
    for (revoked_hours, retried_hours) in [(1, None), (25, None), (240, Some(48))] {
        stamp(&db, &grant, "revoked", revoked_hours, retried_hours).await;
        assert!(
            !lists(&storage, "whoop", &grant).await,
            "bug: a grant revoked {revoked_hours} hours ago is visited"
        );
    }
}

/// The refresher of a server whose every token is counted in one budget.
struct CountedIn(RequestBudget);

#[async_trait]
impl SyncCredentialRefresher for CountedIn {
    async fn valid_credentials(
        &self,
        _user_id: Uuid,
        _tenant_id: &str,
        _provider: &str,
    ) -> EnformeResult<Option<ProviderCredentials>> {
        Err(EnformeError::store("the roster reads no credentials"))
    }

    async fn force_refresh(
        &self,
        _user_id: Uuid,
        _tenant_id: &str,
        _provider: &str,
    ) -> EnformeResult<Option<ProviderCredentials>> {
        Err(EnformeError::store("the roster refreshes nothing"))
    }

    async fn session_refused(&self, _token: &UserOAuthToken) {}

    async fn request_budget(
        &self,
        _user_id: Uuid,
        _tenant_id: TenantId,
        _provider: &str,
    ) -> Option<RequestBudget> {
        Some(self.0.clone())
    }

    async fn delegated_credentials(
        &self,
        _member: Uuid,
        _provider: &str,
    ) -> EnformeResult<Option<DelegatedWellness>> {
        Ok(None)
    }
}

/// The cycle skips an athlete whose budget is held, so a flagged grant is not
/// listed then and keeps its visit: the next poll with room makes it.
#[tokio::test]
async fn a_held_budget_does_not_spend_the_daily_visit() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let grant = connect(&db, "whoop", "Bearer").await;
    stamp(&db, &grant, "needs_reauth", 25, None).await;
    let limiter = Arc::new(ProviderRateLimiter::new(
        Arc::clone(&repos.usage_counters),
        Arc::clone(&repos.provider_connections),
    ));
    let budget = RequestBudget::new(limiter, APP.to_owned(), None);
    repos
        .usage_counters
        .increment_counter(
            PLATFORM_SCOPE,
            PLATFORM_SCOPE,
            &budget_counter_key("whoop", APP),
            &budget_period(Timestamp::now(), ONE_DAY),
            1_000_000,
        )
        .await
        .unwrap();
    let held = PierreSyncStorage::new(repos);
    held.set_credential_refresher(Arc::new(CountedIn(budget)));

    assert!(
        !lists(&held, "whoop", &grant).await,
        "bug: a held athlete's flagged grant is listed for a visit the cycle skips"
    );
    let with_room = PierreSyncStorage::new(repos);
    assert!(
        lists(&with_room, "whoop", &grant).await,
        "bug: the held poll spent the grant's visit of the day"
    );
}
