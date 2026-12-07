// ABOUTME: Key rotation end to end — fresh boot, legacy adoption, sweep, drain, disable, index rotation, the guards
// ABOUTME: Drives the controller's tick with a moved clock; runs on SQLite and, on the PG lane, on Postgres

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Integration tests for the keyset (ADR-017 Phase 4, carnet#1347).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::key_management::{DatabaseEncryptionKey, KekProvider, KeyManager};
use pierre_auth::keyset::secrets::{insert_key_if_absent, ACTIVE_VERSION_SECRET};
use pierre_auth::keyset::{
    read_keyset, CiphertextHolder, KeyState, KeysetController, SweepState, KEYSET_SECRET,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    LlmCredentialRecord, SessionRefreshToken, TenantId, TenantOAuthCredentials, UserOAuthToken,
};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::backends::shared::encryption::create_rsa_key_aad_context;
use pierre_database::backends::shared::key_material::StoredSecretKind;
use pierre_database::backends::shared::keyring::{KeyFamily, SealDomain};
use pierre_database::backends::{SecurityRepository, UpsertChannelConfigParams};
use pierre_database::repositories::{AccountDeletionPlan, DeletionActor, QueuedAppleRevocations};
use pierre_database::repositories::{CalendarCredentials, CalendarSourceKind, NewCalendarSource};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db_with_key;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use serial_test::serial;
use uuid::Uuid;

use crate::common::{self, bootstrap_keys};

const TEST_MEK: [u8; 32] = [b'r'; 32];
const POOL_APP: &str = "keyset-pool-app";
const POOL_SECRET: &str = "pool-client-secret";
const CHANNEL_CONFIG: &str = "keyset-channel-config";
/// A Telegram bot token: its own `:` must not read as a version tag.
const CHANNEL_BOT_TOKEN: &str = "1600:raw-bot-token";
const CHANNEL_API_KEY: &str = "channel-api-key";

/// A booted database and the manager that loaded its keyset.
struct Booted {
    database: Database,
    key_manager: KeyManager,
}

impl Booted {
    fn security(&self) -> &dyn SecurityRepository {
        self.database.as_security_repository()
    }

    fn controller(&self, holders: Vec<Arc<dyn CiphertextHolder>>) -> KeysetController {
        KeysetController::new(
            self.key_manager.keyset_loader().unwrap(),
            self.key_manager.kek(),
            holders,
            0,
        )
    }

    async fn state(&self, family: KeyFamily, version: u32) -> KeyState {
        let (_, doc) = read_keyset(self.security()).await.unwrap().unwrap();
        doc.versions(family)[&version].state
    }
}

async fn boot() -> Booted {
    let (mut key_manager, database_key) = bootstrap_keys(TEST_MEK);
    let database = create_test_db_with_key(database_key.to_vec())
        .await
        .unwrap();
    key_manager
        .complete_initialization(&database)
        .await
        .unwrap();
    Booted {
        database,
        key_manager,
    }
}

/// Boot again over the same database, as a restarted instance does.
async fn reboot(booted: Booted) -> Booted {
    let (mut key_manager, _) = bootstrap_keys(TEST_MEK);
    key_manager
        .complete_initialization(&booted.database)
        .await
        .unwrap();
    Booted {
        database: booted.database,
        key_manager,
    }
}

/// Turn a fresh database into the legacy layout at `active` versions: no
/// keyset document, `active - 1` extra data keys, the active-version secret.
async fn make_legacy(booted: &Booted, active: u32) {
    let security = booted.security();
    security.delete_system_secret(KEYSET_SECRET).await.unwrap();
    let kek: Arc<dyn KekProvider> = booted.key_manager.kek();
    for version in 2..=active {
        let key = DatabaseEncryptionKey::generate();
        let wrapped = kek.wrap(key.as_bytes()).await.unwrap();
        assert!(
            insert_key_if_absent(security, KeyFamily::Data, version, &wrapped)
                .await
                .unwrap(),
            "test setup: legacy data v{version} was not stored"
        );
    }
    security
        .update_system_secret(ACTIVE_VERSION_SECRET, &active.to_string())
        .await
        .unwrap();
}

async fn stored_pool_secret(database: &Database) -> String {
    sql_text(
        database,
        "SELECT client_secret_encrypted AS v FROM strava_oauth_app_pool WHERE client_id = $1",
        POOL_APP,
    )
    .await
}

async fn stored_channel_secret(database: &Database, column: &str) -> String {
    sql_text(
        database,
        &format!("SELECT {column} AS v FROM messaging_channel_configs WHERE id = $1"),
        CHANNEL_CONFIG,
    )
    .await
}

async fn stored_private_key(database: &Database, kid: &str) -> String {
    sql_text(
        database,
        "SELECT private_key_pem AS v FROM rsa_keypairs WHERE kid = $1",
        kid,
    )
    .await
}

/// One text column of one row, by a key, on whichever backend is open.
pub(crate) async fn sql_text(database: &Database, sql: &str, key: &str) -> String {
    use sqlx::Row;
    match database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(key)
            .fetch_one(db.pool())
            .await
            .unwrap()
            .get("v"),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(key)
            .fetch_one(db.pool())
            .await
            .unwrap()
            .get("v"),
    }
}

/// Run a two-bind statement on whichever backend is open.
async fn exec(database: &Database, sql: &str, value: &str, key: &str) {
    match database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(value)
                .bind(key)
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(value)
                .bind(key)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
}

/// Tick the controller at `now`.
async fn tick(booted: &Booted, controller: &KeysetController, now: Timestamp) {
    controller.tick(booted.security(), now).await.unwrap();
}

#[tokio::test]
#[serial]
async fn a_fresh_database_writes_its_keyset_at_boot_and_reboots_from_it() {
    let booted = boot().await;
    let (_, doc) = read_keyset(booted.security()).await.unwrap().unwrap();
    assert_eq!(
        doc.primary(KeyFamily::Data).unwrap(),
        1,
        "bug: a fresh keyset's data primary is not v1"
    );
    assert_eq!(
        doc.primary(KeyFamily::Index).unwrap(),
        1,
        "bug: a fresh keyset's index primary is not v1"
    );
    assert!(
        booted.database.keyring().current().adopted(),
        "bug: a fresh database boots on the legacy layout"
    );

    let sealed = booted
        .security()
        .encrypt_data_with_aad(
            SealDomain::Stored(StoredSecretKind::StravaPoolClientSecret),
            "secret",
            "aad",
        )
        .unwrap();
    let rebooted = reboot(booted).await;
    assert_eq!(
        rebooted
            .security()
            .decrypt_data_with_aad(
                SealDomain::Stored(StoredSecretKind::StravaPoolClientSecret),
                &sealed,
                "aad"
            )
            .unwrap(),
        "secret",
        "bug: a value sealed before a reboot does not open after it"
    );
}

#[tokio::test]
#[serial]
async fn a_legacy_database_runs_as_before_until_adopted() {
    let booted = boot().await;
    make_legacy(&booted, 2).await;
    let legacy = reboot(booted).await;
    let ring = legacy.database.keyring().current();
    assert!(!ring.adopted(), "no document means the legacy layout");
    assert_eq!(
        ring.data_primary(),
        2,
        "bug: the legacy active version is not the data primary"
    );
    assert_eq!(
        ring.versions(KeyFamily::Data),
        vec![1, 2],
        "bug: a legacy version is not loaded"
    );

    // The controller does nothing before adoption.
    let controller = legacy.controller(Vec::new());
    let report = controller
        .tick(legacy.security(), Timestamp::now() + Elapsed::days(400))
        .await
        .unwrap();
    assert_eq!(
        report.transitions,
        Vec::new(),
        "bug: the controller moved a key before adoption"
    );
    assert_eq!(
        report.resealed, 0,
        "bug: the controller re-sealed a row before adoption"
    );
    assert!(
        read_keyset(legacy.security()).await.unwrap().is_none(),
        "bug: the controller adopted the legacy layout"
    );

    // Adoption is the admin's, and happens once.
    let doc = legacy
        .key_manager
        .adopt(&legacy.database)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        doc.primary(KeyFamily::Data).unwrap(),
        2,
        "bug: adoption did not keep the legacy active version primary"
    );
    assert_eq!(
        legacy.state(KeyFamily::Data, 1).await,
        KeyState::DecryptOnly,
        "bug: adoption did not keep the older version decrypt_only"
    );
    assert!(
        legacy
            .key_manager
            .adopt(&legacy.database)
            .await
            .unwrap()
            .is_none(),
        "bug: a second adoption wrote a document"
    );
    let gone = legacy
        .security()
        .get_system_secret(ACTIVE_VERSION_SECRET)
        .await;
    assert!(
        gone.is_err(),
        "adoption deletes the legacy active-version secret"
    );
    assert!(
        legacy.database.keyring().current().adopted(),
        "bug: adoption did not reload this process's keyring"
    );
}

#[tokio::test]
#[serial]
async fn adoption_sweeps_every_row_to_the_primary_then_disables_the_old_key() {
    let booted = boot().await;
    // Rows written under v1: a pool secret, a sealed RSA key, a plaintext one.
    let repos = Arc::clone(booted.database.repositories());
    repos
        .oauth_tokens
        .upsert_strava_pool_app(POOL_APP, POOL_SECRET, 10, Some("keyset"))
        .await
        .unwrap();
    let security = booted.security();
    security
        .save_rsa_keypair(
            "kid-sealed",
            "-----BEGIN PRIVATE KEY-----\nAAAA",
            "pub",
            Timestamp::now(),
            false,
            2048,
        )
        .await
        .unwrap();
    security
        .save_rsa_keypair(
            "kid-plain",
            "placeholder",
            "pub",
            Timestamp::now(),
            false,
            2048,
        )
        .await
        .unwrap();
    exec(
        &booted.database,
        "UPDATE rsa_keypairs SET private_key_pem = $1 WHERE kid = $2",
        "-----BEGIN PRIVATE KEY-----\nBBBB",
        "kid-plain",
    )
    .await;
    // A channel config written before its secrets were sealed (carnet#1371):
    // its Telegram bot token is still the raw token.
    let channel_tenant = TenantId::generate();
    repos
        .messaging
        .upsert_channel_config(&UpsertChannelConfigParams {
            id: CHANNEL_CONFIG,
            tenant_id: channel_tenant,
            channel_type: "telegram",
            api_key: Some(CHANNEL_API_KEY),
            api_secret: None,
            webhook_secret: None,
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: Some(CHANNEL_BOT_TOKEN),
            is_active: true,
        })
        .await
        .unwrap();
    exec(
        &booted.database,
        "UPDATE messaging_channel_configs SET bot_token = $1 WHERE id = $2",
        CHANNEL_BOT_TOKEN,
        CHANNEL_CONFIG,
    )
    .await;
    // A calendar source's tokens, sealed under an AAD bound to its tenant,
    // athlete and row, which the sweep rebuilds from the row (carnet#2035).
    let (calendar_user, _, calendar_tenant) = common::create_test_user_with_plan(
        &booted.database,
        "keyset-calendar@example.com",
        "starter",
    )
    .await
    .unwrap();
    let calendar_tokens = CalendarCredentials {
        access_token: Some(SecretString::from("calendar-access")),
        refresh_token: Some(SecretString::from("calendar-refresh")),
        ..CalendarCredentials::default()
    };
    let calendar_source = repos
        .calendar_sources
        .connect_calendar_source(
            calendar_tenant,
            calendar_user,
            &NewCalendarSource {
                kind: CalendarSourceKind::Google,
                account_id: "keyset-google-sub",
                account_hint: "keyset-calendar@example.com",
                credentials: &calendar_tokens,
                selected_calendars: &[],
            },
            Timestamp::now(),
        )
        .await
        .unwrap();
    assert!(
        stored_pool_secret(&booted.database)
            .await
            .starts_with("v1:"),
        "test setup: the pool secret is not sealed under v1"
    );

    make_legacy(&booted, 2).await;
    let legacy = reboot(booted).await;
    legacy
        .key_manager
        .adopt(&legacy.database)
        .await
        .unwrap()
        .unwrap();
    let controller = legacy.controller(Vec::new());
    let now = Timestamp::now();

    tick(&legacy, &controller, now).await;
    assert!(
        stored_pool_secret(&legacy.database)
            .await
            .starts_with("v2:"),
        "bug: the sweep did not re-seal the pool secret under v2"
    );
    assert!(
        stored_private_key(&legacy.database, "kid-sealed")
            .await
            .starts_with("v2:"),
        "bug: the sweep did not re-seal the private key under v2"
    );
    assert!(
        stored_private_key(&legacy.database, "kid-plain")
            .await
            .starts_with("v2:"),
        "a legacy plaintext key is sealed by the sweep"
    );
    assert_eq!(
        legacy
            .security()
            .count_sealed_under(StoredSecretKind::RsaPrivateKey, 1)
            .await
            .unwrap(),
        0,
        "bug: a private key is still under v1 after a complete sweep"
    );
    for column in ["bot_token", "api_key"] {
        assert!(
            stored_channel_secret(&legacy.database, column)
                .await
                .starts_with("v2:"),
            "bug: the sweep did not seal the channel's {column} under v2"
        );
    }
    let channel = repos_of(&legacy)
        .messaging
        .get_channel_config(channel_tenant, "telegram")
        .await
        .unwrap()
        .expect("the channel config is stored");
    assert_eq!(
        (&channel["bot_token"], &channel["api_key"]),
        (
            &Value::from(CHANNEL_BOT_TOKEN),
            &Value::from(CHANNEL_API_KEY)
        ),
        "bug: the swept channel secrets do not open to what was stored"
    );
    for (column, sql) in [
        (
            "access_token",
            "SELECT access_token AS v FROM calendar_sources WHERE id = $1",
        ),
        (
            "refresh_token",
            "SELECT refresh_token AS v FROM calendar_sources WHERE id = $1",
        ),
    ] {
        assert!(
            sql_text(&legacy.database, sql, &calendar_source)
                .await
                .starts_with("v2:"),
            "bug: the sweep did not re-seal the calendar source's {column} under v2"
        );
    }
    let swept = repos_of(&legacy)
        .calendar_sources
        .get_calendar_source(calendar_tenant, calendar_user, &calendar_source)
        .await
        .unwrap()
        .expect("the calendar source is stored");
    assert_eq!(
        (
            swept
                .credentials
                .access_token
                .as_ref()
                .map(ExposeSecret::expose_secret),
            swept
                .credentials
                .refresh_token
                .as_ref()
                .map(ExposeSecret::expose_secret),
        ),
        (Some("calendar-access"), Some("calendar-refresh")),
        "bug: the swept calendar tokens do not open under their row's AAD"
    );
    let pem = legacy
        .security()
        .decrypt_data_with_aad(
            SealDomain::Stored(StoredSecretKind::RsaPrivateKey),
            &stored_private_key(&legacy.database, "kid-plain").await,
            &create_rsa_key_aad_context("kid-plain"),
        )
        .unwrap();
    assert_eq!(
        pem, "-----BEGIN PRIVATE KEY-----\nBBBB",
        "bug: the sealed plaintext key does not open to its PEM"
    );

    // Disabling waits L + the sign-in cookie's TTL, then two zero counts.
    tick(&legacy, &controller, now + Elapsed::minutes(20)).await;
    assert_eq!(
        legacy.state(KeyFamily::Data, 1).await,
        KeyState::DecryptOnly,
        "bug: v1 was disabled inside the disable wait"
    );
    tick(&legacy, &controller, now + Elapsed::minutes(26)).await;
    assert_eq!(
        legacy.state(KeyFamily::Data, 1).await,
        KeyState::DecryptOnly,
        "one zero is not enough"
    );
    tick(&legacy, &controller, now + Elapsed::minutes(31)).await;
    assert_eq!(
        legacy.state(KeyFamily::Data, 1).await,
        KeyState::Disabled,
        "bug: a drained v1 was not disabled on the second zero"
    );
    assert_eq!(
        legacy
            .database
            .keyring()
            .current()
            .versions(KeyFamily::Data),
        vec![2],
        "bug: the disabled v1 is still loaded"
    );

    // Everything still opens, and index v1 (the same row) still hashes.
    assert_eq!(
        repos_of(&legacy)
            .oauth_tokens
            .get_strava_pool_app_secret(POOL_APP)
            .await
            .unwrap()
            .as_deref(),
        Some(POOL_SECRET),
        "bug: the re-sealed pool secret does not open after v1 is disabled"
    );
    assert_eq!(
        legacy.state(KeyFamily::Index, 1).await,
        KeyState::Primary,
        "bug: disabling data v1 moved index v1, which shares its row"
    );

    // Destroy is refused before 14 days; enable undoes the disable.
    assert!(
        legacy
            .key_manager
            .destroy(&legacy.database, KeyFamily::Data, 1)
            .await
            .is_err(),
        "bug: data v1 was destroyed"
    );
    legacy
        .key_manager
        .enable(&legacy.database, KeyFamily::Data, 1)
        .await
        .unwrap();
    assert_eq!(
        legacy.state(KeyFamily::Data, 1).await,
        KeyState::DecryptOnly,
        "bug: enable did not bring v1 back to decrypt_only"
    );

    let history = legacy
        .key_manager
        .history(&legacy.database, 50)
        .await
        .unwrap();
    let messages: Vec<&str> = history.iter().map(|e| e.message.as_str()).collect();
    assert!(messages.contains(&"data v1 disabled"), "{messages:?}");
    assert!(messages.contains(&"data v1 enabled"), "{messages:?}");
    assert!(
        messages.contains(&"data v2 adopted as primary"),
        "{messages:?}"
    );
}

#[tokio::test]
#[serial]
async fn a_reseal_reaches_a_row_only_under_its_own_tenant() {
    let booted = boot().await;
    let (user_id, _, tenant_id) =
        common::create_test_user_with_plan(&booted.database, "keyset@example.com", "starter")
            .await
            .unwrap();
    let repos = repos_of(&booted);
    repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken::new(
            user_id,
            tenant_id.to_string(),
            "strava".to_owned(),
            "access".to_owned(),
            Some("refresh".to_owned()),
            None,
            None,
        ))
        .await
        .unwrap();
    repos
        .tenants
        .store_oauth_credentials(&TenantOAuthCredentials {
            tenant_id,
            provider: "strava".to_owned(),
            client_id: "client".to_owned(),
            client_secret: SecretString::from("client-secret"),
            redirect_uri: "https://tenant.example.com/callback".to_owned(),
            scopes: vec!["read".to_owned()],
            rate_limit_per_day: 100,
        })
        .await
        .unwrap();
    let now = Timestamp::now().to_rfc3339();
    repos
        .llm_credentials
        .store_credentials(&LlmCredentialRecord {
            id: Uuid::new_v4(),
            tenant_id,
            user_id: Some(user_id),
            provider: "gemini".to_owned(),
            api_key_encrypted: "v1:sealed".to_owned(),
            base_url: None,
            default_model: None,
            is_active: true,
            created_at: now.clone(),
            updated_at: now,
            created_by: user_id,
        })
        .await
        .unwrap();
    repos
        .messaging
        .upsert_channel_config(&UpsertChannelConfigParams {
            id: CHANNEL_CONFIG,
            tenant_id,
            channel_type: "telegram",
            api_key: None,
            api_secret: None,
            webhook_secret: None,
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: Some(CHANNEL_BOT_TOKEN),
            is_active: true,
        })
        .await
        .unwrap();
    // A Google account (access and refresh token) and a subscription link
    // (its URL): one row of each calendar kind (carnet#2035).
    let google_tokens = CalendarCredentials {
        access_token: Some(SecretString::from("calendar-access")),
        refresh_token: Some(SecretString::from("calendar-refresh")),
        ..CalendarCredentials::default()
    };
    let link = CalendarCredentials {
        link_url: Some(SecretString::from("https://calendar.example.com/club.ics")),
        ..CalendarCredentials::default()
    };
    for (kind, account_id, credentials) in [
        (
            CalendarSourceKind::Google,
            "keyset-google-sub",
            &google_tokens,
        ),
        (CalendarSourceKind::Link, "keyset-link-digest", &link),
    ] {
        repos
            .calendar_sources
            .connect_calendar_source(
                tenant_id,
                user_id,
                &NewCalendarSource {
                    kind,
                    account_id,
                    account_hint: "keyset@example.com",
                    credentials,
                    selected_calendars: &[],
                },
                Timestamp::now(),
            )
            .await
            .unwrap();
    }
    let security = booted.security();

    for kind in [
        StoredSecretKind::OAuthAccessToken,
        StoredSecretKind::OAuthRefreshToken,
        StoredSecretKind::TenantOAuthClientSecret,
        StoredSecretKind::LlmApiKey,
        StoredSecretKind::MessagingBotToken,
        StoredSecretKind::CalendarAccessToken,
        StoredSecretKind::CalendarRefreshToken,
        StoredSecretKind::CalendarLinkUrl,
    ] {
        let rows = security
            .sealed_rows_not_under(kind, 2, "", 10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "test setup: one {} row", kind.as_str());
        let mut row = rows.into_iter().next().unwrap();
        let tenant = row.parts[0].replace(Uuid::new_v4().to_string());
        assert!(
            !security.reseal_row(kind, &row, "v2:forged").await.unwrap(),
            "bug: a {} row was re-sealed under another tenant",
            kind.as_str()
        );
        row.parts[0] = tenant;
        assert!(
            security
                .reseal_row(kind, &row, "v2:resealed")
                .await
                .unwrap(),
            "bug: a {} row was not re-sealed under its own tenant",
            kind.as_str()
        );
        assert_eq!(
            security.count_sealed_under(kind, 2).await.unwrap(),
            1,
            "bug: the re-seal did not reach the {} row",
            kind.as_str()
        );
        assert!(
            security
                .sealed_rows_not_under(kind, 2, "", 10)
                .await
                .unwrap()
                .is_empty(),
            "bug: the sweep still finds the re-sealed {} row",
            kind.as_str()
        );
    }
}

fn repos_of(booted: &Booted) -> Arc<RepositoryRegistry> {
    Arc::clone(booted.database.repositories())
}

#[tokio::test]
#[serial]
async fn a_row_that_does_not_open_is_reported_and_holds_its_key() {
    let booted = boot().await;
    repos_of(&booted)
        .oauth_tokens
        .upsert_strava_pool_app(POOL_APP, POOL_SECRET, 10, None)
        .await
        .unwrap();
    // Tampered under v1: it no longer authenticates.
    exec(
        &booted.database,
        "UPDATE strava_oauth_app_pool SET client_secret_encrypted = $1 WHERE client_id = $2",
        "v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        POOL_APP,
    )
    .await;
    booted
        .key_manager
        .rotate(&booted.database, KeyFamily::Data)
        .await
        .unwrap();
    let controller = booted.controller(Vec::new());
    let now = Timestamp::now() + Elapsed::minutes(16);
    tick(&booted, &controller, now).await;
    assert_eq!(
        booted.state(KeyFamily::Data, 2).await,
        KeyState::Primary,
        "bug: v2 was not promoted after the fleet window"
    );
    let state = SweepState::read(booted.security()).await.unwrap();
    assert_eq!(
        state.unreadable_under(1),
        1,
        "bug: the tampered row is not kept in the unreadable set"
    );

    for minutes in [30, 40, 50] {
        tick(&booted, &controller, now + Elapsed::minutes(minutes)).await;
    }
    assert_eq!(
        booted.state(KeyFamily::Data, 1).await,
        KeyState::DecryptOnly,
        "bug: v1 was disabled while an unreadable row names it"
    );

    // The admin deletes the row; the next complete pass clears it.
    exec(
        &booted.database,
        "DELETE FROM strava_oauth_app_pool WHERE client_secret_encrypted = $1 AND client_id = $2",
        "v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        POOL_APP,
    )
    .await;
    for minutes in [60, 65] {
        tick(&booted, &controller, now + Elapsed::minutes(minutes)).await;
    }
    assert_eq!(
        booted.state(KeyFamily::Data, 1).await,
        KeyState::Disabled,
        "bug: v1 was not disabled once its unreadable row was gone"
    );
}

struct FailingHolder;

#[async_trait]
impl CiphertextHolder for FailingHolder {
    fn name(&self) -> &'static str {
        "failing"
    }
    async fn count_sealed_before(&self, _before: Timestamp) -> AppResult<u64> {
        Err(AppError::internal("store unreachable"))
    }
}

#[tokio::test]
#[serial]
async fn an_external_holder_whose_count_fails_holds_the_key() {
    let booted = boot().await;
    booted
        .key_manager
        .rotate(&booted.database, KeyFamily::Data)
        .await
        .unwrap();
    let controller = booted.controller(vec![Arc::new(FailingHolder)]);
    let now = Timestamp::now() + Elapsed::minutes(16);
    for minutes in [0, 30, 40, 50] {
        tick(&booted, &controller, now + Elapsed::minutes(minutes)).await;
    }
    assert_eq!(
        booted.state(KeyFamily::Data, 1).await,
        KeyState::DecryptOnly,
        "bug: v1 was disabled while a holder's count failed"
    );
    let state = SweepState::read(booted.security()).await.unwrap();
    assert_eq!(
        state.holders.get("failing"),
        Some(&None),
        "bug: the failed holder count is not recorded as failed"
    );
}

#[tokio::test]
#[serial]
async fn an_index_rotation_signs_no_one_out() {
    let booted = boot().await;
    let shared = Arc::new(booted.database.clone());
    let (user_id, _) = common::create_test_user(&shared).await.unwrap();
    let repos = repos_of(&booted);
    let record = |family: &str| SessionRefreshToken {
        family_id: family.to_owned(),
        user_id,
        tenant_id: None,
        client_id: None,
        created_at: Timestamp::now(),
        expires_at: Timestamp::now() + Elapsed::days(30),
    };
    repos
        .session_refresh_tokens
        .store_token("before-staging", &record("f1"))
        .await
        .unwrap();
    repos
        .session_refresh_tokens
        .store_token("before-promotion", &record("f2"))
        .await
        .unwrap();

    booted
        .key_manager
        .rotate(&booted.database, KeyFamily::Index)
        .await
        .unwrap();
    assert!(
        booted
            .key_manager
            .rotate(&booted.database, KeyFamily::Index)
            .await
            .is_err(),
        "one rotation per family at a time"
    );
    // Staged: writes stay on k1, lookups try both.
    assert!(
        repos
            .session_refresh_tokens
            .rotate_token(
                "before-staging",
                "after-staging",
                &record("f1"),
                Timestamp::now()
            )
            .await
            .unwrap()
            .is_some(),
        "bug: a k1 token does not exchange while k2 is staged"
    );

    let controller = booted.controller(Vec::new());
    tick(
        &booted,
        &controller,
        Timestamp::now() + Elapsed::minutes(16),
    )
    .await;
    assert_eq!(
        booted.state(KeyFamily::Index, 2).await,
        KeyState::Primary,
        "bug: index k2 was not promoted after the fleet window"
    );

    // A token minted under k1 still exchanges after k2 is primary, and its
    // successor is hashed under k2.
    assert!(
        repos
            .session_refresh_tokens
            .rotate_token(
                "before-promotion",
                "after-promotion",
                &record("f2"),
                Timestamp::now()
            )
            .await
            .unwrap()
            .is_some(),
        "bug: a k1 token does not exchange after k2 is primary"
    );
    repos
        .session_refresh_tokens
        .store_token("after", &record("f3"))
        .await
        .unwrap();
    let hash = booted.database.keyring().hash_for_storage("after").unwrap();
    assert!(
        hash.starts_with("k2:"),
        "bug: a new hash is not written under k2: {hash}"
    );
    assert!(
        repos
            .session_refresh_tokens
            .rotate_token("after", "after-next", &record("f3"), Timestamp::now())
            .await
            .unwrap()
            .is_some(),
        "bug: a token minted under k2 does not exchange"
    );

    // A used index key is never retired: k1 stays loaded long after every
    // refresh token under it has expired, and the family does not rotate again.
    for days in [1, 31, 400] {
        tick(&booted, &controller, Timestamp::now() + Elapsed::days(days)).await;
    }
    assert_eq!(
        booted.state(KeyFamily::Index, 1).await,
        KeyState::DecryptOnly,
        "bug: a used index key was retired"
    );
    assert!(
        booted
            .key_manager
            .rotate(&booted.database, KeyFamily::Index)
            .await
            .is_err(),
        "the index family rotates once: a third key would leave a lookup unable to bind both older ones"
    );
    assert!(
        booted
            .key_manager
            .destroy(&booted.database, KeyFamily::Index, 1)
            .await
            .is_err(),
        "an index key is never destroyed"
    );
}

/// A Sign in with Apple refresh token (carnet#1882) is swept like every
/// other sealed column, and still opens after it: an account whose token
/// no longer opens would be deleted without its authorization being revoked
/// at Apple.
#[tokio::test]
#[serial]
async fn the_sweep_reseals_a_sign_in_refresh_token_and_it_still_opens() {
    const SUBJECT: &str = "001234.keyset.0001";
    const TOKEN: &str = "r.apple-keyset-refresh-token";
    let booted = boot().await;
    let (user_id, _) = common::create_test_user(&booted.database).await.unwrap();
    let repos = repos_of(&booted);
    assert!(repos
        .federated_identities
        .link_subject(user_id, "apple.com", SUBJECT)
        .await
        .unwrap());
    assert!(
        repos
            .federated_identities
            .set_refresh_token(user_id, "apple.com", SUBJECT, &SecretString::from(TOKEN))
            .await
            .unwrap(),
        "test setup: the refresh token was not stored"
    );
    let stored = sql_text(
        &booted.database,
        "SELECT refresh_token AS v FROM user_federated_identities WHERE subject = $1",
        SUBJECT,
    )
    .await;
    assert!(
        stored.starts_with("v1:"),
        "test setup: the refresh token is not sealed under v1"
    );

    make_legacy(&booted, 2).await;
    let legacy = reboot(booted).await;
    legacy
        .key_manager
        .adopt(&legacy.database)
        .await
        .unwrap()
        .unwrap();
    let controller = legacy.controller(Vec::new());
    tick(&legacy, &controller, Timestamp::now()).await;

    let resealed = sql_text(
        &legacy.database,
        "SELECT refresh_token AS v FROM user_federated_identities WHERE subject = $1",
        SUBJECT,
    )
    .await;
    assert!(
        resealed.starts_with("v2:"),
        "bug: the sweep did not re-seal the sign-in refresh token under v2"
    );
    assert_eq!(
        legacy
            .security()
            .count_sealed_under(StoredSecretKind::FederatedRefreshToken, 1)
            .await
            .unwrap(),
        0,
        "bug: a sign-in refresh token is still under v1 after a complete sweep"
    );
    let held = repos_of(&legacy)
        .federated_identities
        .refresh_tokens_for_user(user_id)
        .await
        .unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(
        (
            held[0].provider.as_str(),
            held[0].subject.as_str(),
            held[0].token.expose_secret()
        ),
        ("apple.com", SUBJECT, TOKEN),
        "bug: the re-sealed refresh token no longer opens to what was stored"
    );
}

/// A Sign in with Apple refresh token whose revocation a deletion queued
/// for retry (carnet#1882) is swept like every other sealed column and still
/// opens after it: a queued revocation whose token no longer opened could
/// never be retried.
#[tokio::test]
#[serial]
async fn the_sweep_reseals_a_queued_revocation_token_and_it_still_opens() {
    const SUBJECT: &str = "001234.keyset.0002";
    const TOKEN: &str = "r.apple-keyset-queued-token";
    let booted = boot().await;
    let (user_id, _) = common::create_test_user(&booted.database).await.unwrap();
    let repos = repos_of(&booted);
    assert!(repos
        .federated_identities
        .link_subject(user_id, "apple.com", SUBJECT)
        .await
        .unwrap());
    assert!(repos
        .federated_identities
        .set_refresh_token(user_id, "apple.com", SUBJECT, &SecretString::from(TOKEN))
        .await
        .unwrap());
    repos
        .account_deletion
        .delete_account(&AccountDeletionPlan {
            user_id,
            actor: DeletionActor::Admin,
            firebase_project: None,
            apple_revocations: Some(QueuedAppleRevocations {
                services_id: "ai.dravr.test.signin".to_owned(),
                subjects: vec![(SUBJECT.to_owned(), "unreachable".to_owned())],
                retry_at: Timestamp::now(),
            }),
            backends: Vec::new(),
            revocations: "[]".to_owned(),
            not_deleted: Vec::new(),
        })
        .await
        .unwrap();
    let queued_sql =
        "SELECT sealed_token AS v FROM firebase_identity_deletions WHERE firebase_uid = $1";
    let stored = sql_text(&booted.database, queued_sql, SUBJECT).await;
    assert!(
        stored.starts_with("v1:"),
        "test setup: the queued token is not sealed under v1"
    );

    make_legacy(&booted, 2).await;
    let legacy = reboot(booted).await;
    legacy
        .key_manager
        .adopt(&legacy.database)
        .await
        .unwrap()
        .unwrap();
    let controller = legacy.controller(Vec::new());
    tick(&legacy, &controller, Timestamp::now()).await;

    let resealed = sql_text(&legacy.database, queued_sql, SUBJECT).await;
    assert!(
        resealed.starts_with("v2:"),
        "bug: the sweep did not re-seal the queued revocation token under v2"
    );
    assert_eq!(
        legacy
            .security()
            .count_sealed_under(StoredSecretKind::PendingRevocationToken, 1)
            .await
            .unwrap(),
        0,
        "bug: a queued revocation token is still under v1 after a complete sweep"
    );
    let opened = repos_of(&legacy)
        .firebase_identity_deletions
        .apple_revocation_token(SUBJECT)
        .await
        .unwrap()
        .expect("the queued revocation is still there");
    assert_eq!(
        opened.expose_secret(),
        TOKEN,
        "bug: the re-sealed queued token no longer opens to what was stored"
    );
}
