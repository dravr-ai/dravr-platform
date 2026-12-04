// ABOUTME: Covers the provider connection repository against whichever backend DATABASE_URL names
// ABOUTME: The server-level app's live-grant count that sizes an Intervals.icu app's request pool
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `count_server_level_grants` reads the stored tokens with their
//! connections, the tenants' own apps and the users' BYO apps, so it is the
//! one statement here whose casts differ between the backends (`uuid` tenant
//! and user ids on Postgres, text on `SQLite`). These run on `SQLite` and on
//! `PostgreSQL`: `create_test_db` opens whichever `DATABASE_URL` names.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{
    ConnectionType, Tenant, TenantId, TenantOAuthCredentials, User, UserOAuthToken,
    API_KEY_TOKEN_TYPE,
};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use secrecy::SecretString;
use uuid::Uuid;

/// A distinct user per call; the token table references `users` on Postgres.
async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("provider-connection-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Provider Connection Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

/// Store `user_id`'s link to `provider` in `tenant` for provider athlete
/// `athlete`, with a token of `token_type` and the connection that link
/// registers.
async fn link(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant_id: &TenantId,
    provider: &str,
    athlete: Option<&str>,
    token_type: &str,
) {
    let now = Timestamp::now();
    repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id,
            tenant_id: tenant_id.to_string(),
            provider: provider.to_owned(),
            access_token: SecretString::from(format!("access-{provider}-{user_id}")),
            refresh_token: None,
            token_type: token_type.to_owned(),
            expires_at: None,
            scope: None,
            provider_user_id: athlete.map(str::to_owned),
            oauth_app_client_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    let connection = if token_type == API_KEY_TOKEN_TYPE {
        ConnectionType::Manual
    } else {
        ConnectionType::OAuth
    };
    repos
        .provider_connections
        .register_connection(user_id, *tenant_id, provider, &connection, None)
        .await
        .unwrap();
}

/// The server-level app signs every live OAuth grant, and each provider
/// athlete counts once: one athlete granted from two tenants is one grant, a
/// pasted API key is none, a grant the provider refused is none while one
/// flagged over our own client credentials still stands, a grant whose
/// athlete id was never read counts for none, and another provider's grant
/// is that provider's.
#[tokio::test]
async fn the_server_level_app_counts_each_live_grant_athlete_once() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let tenant = TenantId::generate();
    let other_tenant = TenantId::generate();
    let provider = "intervals_icu";
    let bearer = "Bearer";

    let granted = fresh_user(repos).await;
    link(repos, granted, &tenant, provider, Some("i1"), bearer).await;
    let same_athlete = fresh_user(repos).await;
    link(
        repos,
        same_athlete,
        &other_tenant,
        provider,
        Some("i1"),
        bearer,
    )
    .await;
    let pasted_key = fresh_user(repos).await;
    link(
        repos,
        pasted_key,
        &tenant,
        provider,
        Some("i3"),
        API_KEY_TOKEN_TYPE,
    )
    .await;
    let refused = fresh_user(repos).await;
    link(repos, refused, &tenant, provider, Some("i4"), bearer).await;
    repos
        .provider_connections
        .mark_needs_reauth(
            refused,
            tenant,
            provider,
            Some("invalid_grant"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let our_client = fresh_user(repos).await;
    link(repos, our_client, &tenant, provider, Some("i5"), bearer).await;
    repos
        .provider_connections
        .mark_needs_reauth(
            our_client,
            tenant,
            provider,
            Some("invalid_client"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let unread = fresh_user(repos).await;
    link(repos, unread, &tenant, provider, None, bearer).await;
    let elsewhere = fresh_user(repos).await;
    link(repos, elsewhere, &tenant, "strava", Some("i7"), bearer).await;

    assert_eq!(
        repos
            .provider_connections
            .count_server_level_grants(provider)
            .await
            .unwrap(),
        2,
        "i1 once, and i5, whose grant our own client credentials cannot spoil"
    );
}

/// A tenant with an active app of its own signs its athletes' grants with
/// it, and a user with a BYO app signs theirs: neither is the server-level
/// app's. WHOOP, because both backends admit a tenant's and a user's own app
/// for it; the count asks the same question of any provider.
#[tokio::test]
async fn grants_an_own_app_signs_are_not_the_server_level_apps() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = "whoop";
    let owner = fresh_user(repos).await;
    let own_app_tenant = Tenant::new(
        "Own App Tenant".to_owned(),
        format!("own-app-{}", Uuid::new_v4()),
        None,
        "starter".to_owned(),
        owner,
    );
    repos.tenants.create(&own_app_tenant).await.unwrap();
    repos
        .tenants
        .store_oauth_credentials(&TenantOAuthCredentials {
            tenant_id: own_app_tenant.id,
            provider: provider.to_owned(),
            client_id: "tenant-whoop-client".to_owned(),
            client_secret: SecretString::from("tenant-whoop-secret"),
            redirect_uri: "https://tenant.example/callback".to_owned(),
            scopes: vec!["read:recovery".to_owned()],
            rate_limit_per_day: 1_000,
        })
        .await
        .unwrap();
    let shared_tenant = TenantId::generate();

    let in_own_app_tenant = fresh_user(repos).await;
    link(
        repos,
        in_own_app_tenant,
        &own_app_tenant.id,
        provider,
        Some("w1"),
        "Bearer",
    )
    .await;
    let byo = fresh_user(repos).await;
    link(repos, byo, &shared_tenant, provider, Some("w2"), "Bearer").await;
    repos
        .oauth_tokens
        .store_user_oauth_app(
            byo,
            provider,
            "byo-whoop-client",
            "byo-whoop-secret",
            "https://byo.example/callback",
        )
        .await
        .unwrap();
    let on_server_app = fresh_user(repos).await;
    link(
        repos,
        on_server_app,
        &shared_tenant,
        provider,
        Some("w3"),
        "Bearer",
    )
    .await;

    assert_eq!(
        repos
            .provider_connections
            .count_server_level_grants(provider)
            .await
            .unwrap(),
        1,
        "only w3's grant is signed by the server-level app"
    );
}

/// A flagged `sciotte_garmin` connection.
async fn flagged_session(repos: &RepositoryRegistry) -> (Uuid, TenantId) {
    let user = fresh_user(repos).await;
    let tenant = TenantId::generate();
    link(repos, user, &tenant, "sciotte_garmin", None, "session").await;
    repos
        .provider_connections
        .mark_needs_reauth(
            user,
            tenant,
            "sciotte_garmin",
            Some("session_expired"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    (user, tenant)
}

/// Write the flag and retry stamps of `user`'s connection: no repository
/// writes an old one.
async fn stamp(db: &Database, user: Uuid, flagged: Timestamp, retried: Option<Timestamp>) {
    const SQL: &str = "UPDATE provider_connections \
         SET status_changed_at = $1, reauth_retry_at = $2 WHERE user_id = $3";
    let affected = match db.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query(SQL)
            .bind(flagged)
            .bind(retried)
            .bind(user.to_string())
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query(SQL)
            .bind(flagged)
            .bind(retried)
            .bind(user.to_string())
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
    };
    assert_eq!(affected, 1, "the connection is stamped");
}

/// A notice is claimed over the stamp the caller read: of two callers that
/// read the same one, the second claims nothing, and neither does a caller
/// holding a stamp the connection no longer carries.
#[tokio::test]
async fn a_reauth_notice_is_claimed_once_over_the_stamp_that_was_read() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let connections = &repos.provider_connections;
    let (user, tenant) = flagged_session(repos).await;
    let provider = "sciotte_garmin";

    let state = connections
        .reauth_notice_state(user, tenant, provider)
        .await
        .unwrap()
        .expect("a flagged connection has a notice state");
    assert!(state.flagged_at.is_some(), "bug: the flag is unstamped");
    assert_eq!(state.notified_at, None);

    let first = Timestamp::now();
    let claim =
        |replaces, at| connections.claim_reauth_notice(user, tenant, provider, replaces, at);
    assert!(claim(None, first).await.unwrap(), "the first claim wins");
    assert!(
        !claim(None, Timestamp::now()).await.unwrap(),
        "bug: two callers that read the same stamp both claimed"
    );
    let told = connections
        .reauth_notice_state(user, tenant, provider)
        .await
        .unwrap()
        .and_then(|state| state.notified_at);
    let second = Timestamp::now();
    assert!(
        claim(told, second).await.unwrap(),
        "bug: a reminder could not be claimed over the stamp read"
    );
    assert!(
        !claim(told, Timestamp::now()).await.unwrap(),
        "bug: a stale stamp was claimed over"
    );

    connections
        .mark_active(user, tenant, provider)
        .await
        .unwrap();
    assert_eq!(
        connections
            .reauth_notice_state(user, tenant, provider)
            .await
            .unwrap(),
        None,
        "bug: an active connection is owed a reconnect notice"
    );
    assert!(
        !claim(None, Timestamp::now()).await.unwrap(),
        "bug: an active connection's notice was claimed"
    );
}

/// A claim that reached nobody is given back to the stamp it replaced, and
/// only its own: a queued copy's restamp and a reconnect's re-arm both stand.
#[tokio::test]
async fn a_reauth_notice_claim_is_given_back_only_while_it_is_its_own() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let connections = &repos.provider_connections;
    let (user, tenant) = flagged_session(repos).await;
    let provider = "sciotte_garmin";
    let claim =
        |replaces, at| connections.claim_reauth_notice(user, tenant, provider, replaces, at);
    let release =
        |restores, at| connections.release_reauth_notice(user, tenant, provider, restores, at);
    let restamp = || connections.restamp_reauth_notice(user, tenant, provider);

    // Nothing to keep before anyone claimed.
    restamp().await.unwrap();
    let at = Timestamp::now();
    assert!(
        claim(None, at).await.unwrap(),
        "bug: a restamp with no claim spent the notice"
    );
    assert!(release(None, at).await.unwrap(), "the claim is given back");
    assert!(!release(None, at).await.unwrap(), "it is given back once");

    let queued = Timestamp::now();
    assert!(
        claim(None, queued).await.unwrap(),
        "bug: a notice given back cannot be claimed again"
    );
    restamp().await.unwrap();
    assert!(
        !release(None, queued).await.unwrap(),
        "bug: a claim whose copy is queued was given back"
    );

    // A reconnect and a new flag: the old claim is not theirs to clear.
    connections
        .mark_active(user, tenant, provider)
        .await
        .unwrap();
    assert!(!release(None, queued).await.unwrap());
    connections
        .mark_needs_reauth(user, tenant, provider, None, Timestamp::now())
        .await
        .unwrap();
    let next = Timestamp::now();
    assert!(claim(None, next).await.unwrap());
    assert!(
        !release(None, queued).await.unwrap(),
        "bug: an earlier episode's claim cleared the new one's"
    );
}

/// A flagged session is retried at the caller's interval for its first day,
/// once a day after that. Two weeks on the sweep lists it no more, and only its
/// own athlete's page still claims the one retry a day.
#[tokio::test]
async fn a_flagged_sessions_retries_slow_to_one_a_day_and_the_sweep_drops_it_after_two_weeks() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let connections = &repos.provider_connections;
    let (user, tenant) = flagged_session(repos).await;
    let ago = |hours: i64| Timestamp::now() - Elapsed::hours(hours);
    let cases = [
        ("first day, past the interval", 14, Some(7), true, true),
        ("first day, within the interval", 14, Some(5), false, false),
        ("second day, retried 7 hours ago", 30, Some(7), false, false),
        ("second day, retried 25 hours ago", 55, Some(25), true, true),
        ("never retried", 30, None, true, true),
        ("two weeks on", 24 * 14 + 1, Some(48), false, true),
        (
            "two weeks on, retried 7 hours ago",
            24 * 14 + 1,
            Some(7),
            false,
            false,
        ),
    ];
    for (case, flagged, retried, swept, due) in cases {
        stamp(&db, user, ago(flagged), retried.map(ago)).await;
        let listed = connections
            .list_reauth_retry_due(ago(6), 5_000)
            .await
            .unwrap()
            .iter()
            .any(|connection| connection.user_id == user);
        assert_eq!(listed, swept, "bug: listed wrongly: {case}");
        let claimed = connections
            .claim_reauth_retry(user, tenant, "sciotte_garmin", ago(6))
            .await
            .unwrap();
        assert_eq!(claimed, due, "bug: claimed wrongly: {case}");
    }
}
