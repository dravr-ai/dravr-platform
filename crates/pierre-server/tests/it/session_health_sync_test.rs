// ABOUTME: carnet#513 — health sync reaches session-connected Garmin and COROS athletes through their mirror sessions
// ABOUTME: Roster, credentials, tenant, stored rows, dead sessions, the session-read cadence and the session-read service reader

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The health sync knows a provider by its own name (`garmin`, `coros`),
//! while a session-connected athlete's session lives on the mirror backend's
//! token row (`sciotte_garmin`, `sciotte_coros`). Before this bridge the sync
//! looked the athlete up under the provider name, found nobody, and wrote
//! nothing — silently. These tests seed the rows exactly as the session sign-in
//! writes them and assert the values read back from storage.
//
// This `//!` must precede the crate-level `#![cfg]`: when a feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so
// without a surviving crate doc the command-line `-D warnings` trips
// `missing_docs`.
#![cfg(feature = "health-sync")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common::REFUSED_WELLNESS;
use crate::db_fixtures;
use pierre_providers::sciotte_provider::startup_reads;
use secrecy::SecretString;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use db_fixtures::seed_user;
use dravr_enforme::error::EnformeError;
use dravr_enforme::models::connection::ConnectedUser;
use dravr_enforme::providers::sciotte_reader::{AuthSession, DailySummary, DailySummaryReader};
use dravr_enforme::traits::connection_store::UserConnectionStore;
use dravr_enforme::traits::credential_store::CredentialStore;
use dravr_enforme::traits::cursor_store::SyncCursorStore;
use dravr_enforme::traits::recovery_store::RecoveryStore;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_core::models::{
    ConnectionType, RefreshConfig, StoredRecoveryMetrics, SyncStatus, TenantId, UserOAuthToken,
};
use pierre_database::backends::factory::Database;
use pierre_database::RepositoryRegistry;
use pierre_providers::sciotte_names::{SessionReadError, SessionReadResult, SERVICE_BUSY};
use pierre_services::health_sync::{
    history_walk_scope, sync_error_is_push_stand_down, wellness_pull_stands_down, PierreSyncStorage,
};
use pierre_services::provider_refresh::{sync_not_due, RefreshService};
use pierre_services::sciotte_health_reader::{SciotteServiceReader, SessionRows};
use pierre_test_support::db::create_test_db_with_key;
use pierre_test_support::garmin::{connect_garmin_session, grant_garmin_push};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

/// The session JSON the session sign-in stores as the token row's access token.
fn session() -> AuthSession {
    serde_json::from_str(
        r#"{"session_id":"sess-513","cookies":[{"name":"CPL-coros-token","value":"t",
            "domain":".coros.com","path":"/","secure":true,"http_only":false}],
            "created_at":"2026-09-20T00:00:00Z"}"#,
    )
    .unwrap()
}

async fn create_test_db() -> Database {
    create_test_db_with_key(b"session-health-sync-key-32bytes!".to_vec())
        .await
        .unwrap()
}

/// A token row exactly as `store_sciotte_session` writes it.
async fn connect_signed_in(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant: TenantId,
    backend: &str,
) {
    let now = Timestamp::now();
    repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id,
            tenant_id: tenant.to_string(),
            provider: backend.to_owned(),
            access_token: SecretString::from(serde_json::to_string(&session()).unwrap()),
            refresh_token: None,
            token_type: "session".to_owned(),
            expires_at: None,
            scope: None,
            provider_user_id: None,
            oauth_app_client_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
}

/// An OAuth token row for an API provider.
async fn connect_oauth(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant: TenantId,
    provider: &str,
) {
    let now = Timestamp::now();
    repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id,
            tenant_id: tenant.to_string(),
            provider: provider.to_owned(),
            access_token: SecretString::from(format!("{provider}-access-do-not-log")),
            refresh_token: None,
            token_type: "Bearer".to_owned(),
            expires_at: Some(now + Elapsed::hours(1)),
            scope: Some("read".to_owned()),
            provider_user_id: None,
            oauth_app_client_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
}

fn yesterday() -> CivilDate {
    Timestamp::now().utc_date() - Elapsed::days(1)
}

fn window() -> (Timestamp, Timestamp) {
    (
        Timestamp::now() - Elapsed::days(30),
        Timestamp::now() + Elapsed::days(1),
    )
}

/// Test double for the service: the summary the service's `provider` config
/// returns for a day, as the service would serialize it. Records every
/// (provider, day) it is asked for. The real reader is exercised against a
/// stub service in `the_service_reader_*` below.
type Answer = Box<dyn Fn(&str, CivilDate) -> SessionReadResult<DailySummary> + Send + Sync>;

struct FakeSessionReader {
    answer: Answer,
    asked: Mutex<Vec<(String, CivilDate)>>,
}

impl FakeSessionReader {
    fn reader(
        answer: impl Fn(&str, CivilDate) -> SessionReadResult<DailySummary> + Send + Sync + 'static,
    ) -> (Arc<Self>, Arc<dyn DailySummaryReader>) {
        let fake = Arc::new(Self {
            answer: Box::new(answer),
            asked: Mutex::new(Vec::new()),
        });
        let reader: Arc<dyn DailySummaryReader> = Arc::<Self>::clone(&fake);
        (fake, reader)
    }
}

#[async_trait]
impl DailySummaryReader for FakeSessionReader {
    async fn daily_summary(
        &self,
        provider: &str,
        _session: &AuthSession,
        date: CivilDate,
    ) -> SessionReadResult<DailySummary> {
        self.asked.lock().unwrap().push((provider.to_owned(), date));
        (self.answer)(provider, date)
    }
}

fn summary(date: CivilDate, provider: &str, fields: &str) -> DailySummary {
    let sep = if fields.is_empty() { "" } else { "," };
    serde_json::from_str(&format!(
        r#"{{"date":"{date}","provider":"{provider}"{sep}{fields}}}"#
    ))
    .unwrap()
}

/// COROS measured yesterday only; every other day of the window is empty,
/// as the Training Hub answers a day it holds nothing for.
fn coros_yesterday(provider: &str, date: CivilDate) -> DailySummary {
    if date == yesterday() {
        summary(
            date,
            provider,
            r#""resting_heart_rate":51,"hrv_value":41,"vo2_max":49.0,"training_load":512,
               "fitness_score":88,"fatigue_score":84"#,
        )
    } else {
        summary(date, provider, "")
    }
}

/// Garmin measured yesterday's night and morning.
fn garmin_yesterday(provider: &str, date: CivilDate) -> DailySummary {
    if date == yesterday() {
        summary(
            date,
            provider,
            r#""sleep_duration_seconds":27000,"sleep_deep_seconds":5400,"sleep_score":82,
               "hrv_value":62,"resting_heart_rate":47,"body_battery":71,"weight_kg":70.5,
               "vo2_max":53.0"#,
        )
    } else {
        summary(date, provider, "")
    }
}

fn dead_session(_: &str, _: CivilDate) -> SessionReadResult<DailySummary> {
    Err(SessionReadError::SessionExpired {
        reason: "access token is invalid".to_owned(),
    })
}

#[tokio::test]
async fn a_coros_athlete_is_on_the_roster_under_coros_with_its_session() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_signed_in(&repos, user_id, tenant, "sciotte_coros").await;
    let storage = PierreSyncStorage::new(&repos);

    let roster = storage.list_connected_users("coros").await.unwrap();
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0].user_id, user_id.to_string());
    assert_eq!(roster[0].provider, "coros");
    // Nobody is connected to Garmin.
    assert!(storage
        .list_connected_users("garmin")
        .await
        .unwrap()
        .is_empty());

    let creds = storage
        .get_credentials(&user_id.to_string(), "coros")
        .await
        .unwrap()
        .expect("the sciotte_coros session serves coros");
    let restored: AuthSession = serde_json::from_str(&creds.access_token).unwrap();
    assert_eq!(restored.session_id, "sess-513");
}

#[tokio::test]
async fn a_coros_sync_stores_resting_hr_sleep_hrv_and_vo2max_as_coros() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_signed_in(&repos, user_id, tenant, "sciotte_coros").await;
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (fake, reader) = FakeSessionReader::reader(|p, d| Ok(coros_yesterday(p, d)));
    let orchestrator = storage
        .build_orchestrator_with_reader(&reader, REFUSED_WELLNESS, None)
        .unwrap();

    let result = orchestrator
        .sync_user(&user_id.to_string(), "coros")
        .await
        .unwrap();

    assert_eq!(result.status, SyncStatus::Completed);
    // One recovery row and one health row: the empty days write nothing.
    assert_eq!(result.records_created, 2);

    let (start, end) = window();
    let recovery = repos
        .recovery
        .get_recovery_metrics(user_id, &tenant, start, end)
        .await
        .unwrap();
    assert_eq!(recovery.len(), 1);
    let day = &recovery[0];
    assert_eq!(day.source_name, "coros");
    assert_eq!(day.date, yesterday());
    assert_eq!(day.resting_heart_rate, Some(51));
    assert_eq!(day.hrv_rmssd, Some(41.0));
    assert_eq!(day.hrv_ms, Some(41.0));
    // COROS's 7-day load, CTI and ATI are its load model, not readings.
    assert_eq!(day.recovery_score, None);
    assert_eq!(day.stress_score, None);
    assert_eq!(day.daily_strain, None);

    let health = repos
        .health_snapshots
        .get_health_snapshots(user_id, &tenant, start, end)
        .await
        .unwrap();
    assert_eq!(health.len(), 1);
    assert_eq!(health[0].source_name, "coros");
    assert_eq!(health[0].vo2_max, Some(49.0));
    assert_eq!(health[0].weight_kg, None);

    // Every page was asked of the service's `coros` config, over two weeks.
    let asked = fake.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|(p, _)| p == "coros"));
    assert!(asked.iter().any(|(_, d)| *d == yesterday()));

    // The cursor is stored under the sync's name and stops at today.
    let cursor = storage
        .get_cursor(&user_id.to_string(), "coros", "recovery")
        .await
        .unwrap()
        .expect("a recovery cursor is stored");
    assert_eq!(cursor.value, Timestamp::now().utc_date().to_string());
}

#[tokio::test]
async fn a_garmin_sync_stores_the_night_the_morning_and_the_body_as_garmin() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_signed_in(&repos, user_id, tenant, "sciotte_garmin").await;
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (_fake, reader) = FakeSessionReader::reader(|p, d| Ok(garmin_yesterday(p, d)));
    let orchestrator = storage
        .build_orchestrator_with_reader(&reader, REFUSED_WELLNESS, None)
        .unwrap();

    let result = orchestrator
        .sync_user(&user_id.to_string(), "garmin")
        .await
        .unwrap();
    assert_eq!(result.status, SyncStatus::Completed);
    assert_eq!(result.records_created, 3);

    let (start, end) = window();
    let nights = repos
        .sleep
        .get_sleep_sessions(user_id, &tenant, start, end)
        .await
        .unwrap();
    assert_eq!(nights.len(), 1);
    assert_eq!(nights[0].source_name, "garmin");
    assert_eq!(nights[0].total_sleep_seconds, Some(27_000));
    assert_eq!(nights[0].deep_sleep_seconds, Some(5_400));

    let mornings = repos
        .recovery
        .get_recovery_metrics(user_id, &tenant, start, end)
        .await
        .unwrap();
    assert_eq!(mornings.len(), 1);
    assert_eq!(mornings[0].hrv_rmssd, Some(62.0));
    assert_eq!(mornings[0].resting_heart_rate, Some(47));
    assert_eq!(mornings[0].body_battery, Some(71), "Body Battery is kept");
    assert_eq!(
        (mornings[0].recovery_score, mornings[0].readiness_score),
        (None, None),
        "Body Battery fills no recovery or readiness score (DECISION 2, enforme 0.15.2)"
    );

    let body = repos
        .health_snapshots
        .get_health_snapshots(user_id, &tenant, start, end)
        .await
        .unwrap();
    assert_eq!(body.len(), 1);
    assert_eq!(body[0].vo2_max, Some(53.0));
    assert!((body[0].weight_kg.unwrap() - 70.5).abs() < 0.01);
}

#[tokio::test]
async fn a_dead_coros_session_writes_nothing_and_keeps_no_cursor() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_signed_in(&repos, user_id, tenant, "sciotte_coros").await;
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (fake, reader) = FakeSessionReader::reader(dead_session);
    let orchestrator = storage
        .build_orchestrator_with_reader(&reader, REFUSED_WELLNESS, None)
        .unwrap();

    let result = orchestrator
        .sync_user(&user_id.to_string(), "coros")
        .await
        .unwrap();

    assert_eq!(result.status, SyncStatus::Failed);
    assert_eq!(result.records_created, 0);
    assert_eq!(result.records_errored, 2);
    let (start, end) = window();
    assert!(repos
        .recovery
        .get_recovery_metrics(user_id, &tenant, start, end)
        .await
        .unwrap()
        .is_empty());
    assert!(storage
        .get_cursor(&user_id.to_string(), "coros", "recovery")
        .await
        .unwrap()
        .is_none());
    // Recovery stops at its first refused page. A session has no refresh
    // grant, so nothing is retried, and the health pass does not ask the
    // refused session again: one page, not one per data type and refresh.
    assert_eq!(
        fake.asked.lock().unwrap().len(),
        1,
        "bug: a refused session must not be read again in the same sync"
    );

    // The next sync hands the row out again and reads it afresh, once.
    orchestrator
        .sync_user(&user_id.to_string(), "coros")
        .await
        .unwrap();
    assert_eq!(
        fake.asked.lock().unwrap().len(),
        2,
        "bug: the next sync must read the session afresh, once"
    );
}

/// A session flagged for a reconnect is not read by a sync: it is read again
/// only by a reconnect or by the throttled retry, never by every sync.
#[tokio::test]
async fn a_flagged_coros_session_is_not_read_by_a_sync() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_signed_in(&repos, user_id, tenant, "sciotte_coros").await;
    repos
        .provider_connections
        .register_connection(
            user_id,
            tenant,
            "sciotte_coros",
            &ConnectionType::Manual,
            None,
        )
        .await
        .unwrap();
    repos
        .provider_connections
        .mark_needs_reauth(
            user_id,
            tenant,
            "sciotte_coros",
            Some("session_expired"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (fake, reader) = FakeSessionReader::reader(dead_session);

    assert!(
        storage
            .list_connected_users("coros")
            .await
            .unwrap()
            .is_empty(),
        "bug: the scheduled cycle visits a flagged session on every poll"
    );
    assert!(
        storage
            .get_credentials(&user_id.to_string(), "coros")
            .await
            .unwrap()
            .is_none(),
        "bug: a flagged session hands out no credentials"
    );
    let orchestrator = storage
        .build_orchestrator_with_reader(&reader, REFUSED_WELLNESS, None)
        .unwrap();
    drop(orchestrator.sync_user(&user_id.to_string(), "coros").await);
    assert!(
        fake.asked.lock().unwrap().is_empty(),
        "bug: a sync must not sign in to a flagged session"
    );

    // The throttled retry re-arms a session flagged by mistake; the next
    // cycle syncs it again.
    assert!(repos
        .provider_connections
        .mark_active_if_needs_reauth(user_id, tenant, "sciotte_coros")
        .await
        .unwrap());
    assert_eq!(
        storage.list_connected_users("coros").await.unwrap().len(),
        1,
        "bug: a re-armed session stays off the roster"
    );
}

#[tokio::test]
async fn no_row_is_written_under_another_providers_tenant() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    // The athlete holds a WHOOP grant and no COROS connection.
    connect_oauth(&repos, user_id, tenant, "whoop").await;
    let storage = Arc::new(PierreSyncStorage::new(&repos));

    let stray = StoredRecoveryMetrics {
        id: format!("coros-recovery-{user_id}-{}", yesterday()),
        user_id: user_id.to_string(),
        data_source_id: "coros-default".to_owned(),
        date: yesterday(),
        recovery_score: None,
        readiness_score: None,
        hrv_ms: Some(41.0),
        hrv_rmssd: Some(41.0),
        resting_heart_rate: Some(51),
        stress_score: None,
        body_battery: None,
        spo2: None,
        respiratory_rate: None,
        skin_temp_deviation: None,
        daily_strain: None,
        athlete_note: None,
        source_name: "coros".to_owned(),
        recorded_at: Timestamp::now(),
    };
    let err = storage.store_recovery_metrics(&[stray]).await.unwrap_err();
    assert!(
        err.to_string().contains("No token serves provider 'coros'"),
        "{err}"
    );
    assert!(
        !sync_error_is_push_stand_down(&repos, &user_id.to_string(), "coros", &err).await,
        "bug: holding no row is never a push stand-down"
    );

    let (start, end) = window();
    assert!(repos
        .recovery
        .get_recovery_metrics(user_id, &tenant, start, end)
        .await
        .unwrap()
        .is_empty());
    // And the sync has no credentials for it.
    assert!(storage
        .get_credentials(&user_id.to_string(), "coros")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_session_sync_waits_six_hours_and_an_api_sync_waits_an_hour() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_signed_in(&repos, user_id, tenant, "sciotte_coros").await;
    connect_oauth(&repos, user_id, tenant, "whoop").await;
    let auth = repos.auth_repos();
    let coros = ConnectedUser::new(user_id.to_string(), "coros");
    let whoop = ConnectedUser::new(user_id.to_string(), "whoop");

    // Never synced: due.
    assert!(
        !sync_not_due(&auth, &coros, "coros").await,
        "bug: a never-synced session read was held back"
    );

    repos
        .oauth_tokens
        .update_provider_last_sync(user_id, tenant, "sciotte_coros", Timestamp::now())
        .await
        .unwrap();
    assert!(
        sync_not_due(&auth, &coros, "coros").await,
        "bug: a session read synced just now was due again"
    );

    repos
        .oauth_tokens
        .update_provider_last_sync(
            user_id,
            tenant,
            "sciotte_coros",
            Timestamp::now() - Elapsed::hours(7),
        )
        .await
        .unwrap();
    assert!(
        !sync_not_due(&auth, &coros, "coros").await,
        "bug: a session read synced seven hours ago was held back"
    );

    // An API provider is due when never synced, waits an hour after a
    // landed sync on any instance (carnet#2139), and is due again after it.
    assert!(
        !sync_not_due(&auth, &whoop, "whoop").await,
        "bug: a never-synced API provider was held back"
    );
    repos
        .oauth_tokens
        .update_provider_last_sync(user_id, tenant, "whoop", Timestamp::now())
        .await
        .unwrap();
    assert!(
        sync_not_due(&auth, &whoop, "whoop").await,
        "bug: an API provider synced just now was due again (carnet#2139)"
    );
    repos
        .oauth_tokens
        .update_provider_last_sync(
            user_id,
            tenant,
            "whoop",
            Timestamp::now() - Elapsed::minutes(61),
        )
        .await
        .unwrap();
    assert!(
        !sync_not_due(&auth, &whoop, "whoop").await,
        "bug: an API provider synced 61 minutes ago was held back"
    );
}

#[tokio::test]
async fn a_chat_turn_never_reads_a_garmin_session_or_a_leftover_garmin_row() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_signed_in(&repos, user_id, tenant, "sciotte_garmin").await;
    // A Garmin API row, which the Garmin sync does not read (Garmin pushes
    // its data) and whose last_sync nothing stamps.
    connect_oauth(&repos, user_id, tenant, "garmin").await;
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (fake, reader) = FakeSessionReader::reader(|p, d| Ok(garmin_yesterday(p, d)));
    let service = RefreshService::new(
        &repos.auth_repos(),
        repos.activity_cache.clone(),
        Arc::clone(&repos),
        Some(
            storage
                .build_orchestrator_with_reader(&reader, REFUSED_WELLNESS, None)
                .unwrap(),
        ),
    );

    let status = service
        .check_and_refresh(user_id, tenant, &RefreshConfig::default())
        .await;

    // Both rows are judged by the activity cache, which is cold: stale,
    // reported for get_activities to re-fetch, and nothing read in the turn.
    assert!(
        status.refreshing.iter().any(|p| p == "garmin"),
        "{status:?}"
    );
    assert!(
        status.refreshing.iter().any(|p| p == "sciotte_garmin"),
        "{status:?}"
    );
    assert!(fake.asked.lock().unwrap().is_empty());
}

/// Every request the stub service received, in order.
type Seen = Arc<Mutex<Vec<String>>>;

/// A service stand-in that imports any session and answers the daily summary
/// with `status` and `body`.
fn spawn_session_reader_stub(
    listener: TcpListener,
    seen: Seen,
    status: &'static str,
    body: &'static str,
) {
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0_u8; 16384];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            seen.lock().unwrap().push(request.clone());
            let (status, body) = if request.contains("/auth/import-session") {
                ("200 OK", r#"{"session_id":"sess-513"}"#)
            } else {
                (status, body)
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            // The client may hang up first; the test checks what it received.
            drop(stream.write_all(response.as_bytes()).await);
        }
    });
}

/// A reader whose client calls the stand-in at `addr`, built as the server
/// builds its one client and never read from the environment.
///
/// No row is handed out to it, so a rotation it noted would write nothing.
async fn reader_for(addr: SocketAddr) -> SciotteServiceReader {
    let client = startup_reads(&[String::from(&format!("http://{addr}"))], None)
        .expect("a loopback client needs no audience");
    let db = create_test_db().await;
    let rows = SessionRows::new(Arc::clone(&db.repositories().oauth_tokens));
    SciotteServiceReader::new(Some(client), rows)
}

async fn stub_service(status: &'static str, body: &'static str) -> (Seen, SciotteServiceReader) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    spawn_session_reader_stub(listener, Arc::clone(&seen), status, body);
    (seen, reader_for(addr).await)
}

/// A service stand-in of several instances: it imports any session, and
/// answers the first `misses` daily-summary reads `401 session_not_found`, as
/// an instance the import never reached does, and every later one with
/// `body`.
async fn stub_service_missing_the_session(
    misses: usize,
    body: &'static str,
) -> (Seen, SciotteServiceReader) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut reads = 0_usize;
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0_u8; 16384];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            recorded.lock().unwrap().push(request.clone());
            let (status, body) = if request.contains("/auth/import-session") {
                ("200 OK", r#"{"session_id":"sess-513"}"#)
            } else {
                reads += 1;
                if reads <= misses {
                    (
                        "401 Unauthorized",
                        r#"{"error":"session_not_found","message":"no such session"}"#,
                    )
                } else {
                    ("200 OK", body)
                }
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            // The client may hang up first; the test checks what it received.
            drop(stream.write_all(response.as_bytes()).await);
        }
    });
    (seen, reader_for(addr).await)
}

/// How many of `requests` are imports, and how many are daily-summary reads.
fn imports_and_reads(requests: &[String]) -> (usize, usize) {
    let imports = requests
        .iter()
        .filter(|r| r.contains("/auth/import-session"))
        .count();
    let reads = requests
        .iter()
        .filter(|r| r.contains("GET /api/daily-summary"))
        .count();
    (imports, reads)
}

/// The service keeps a session in the memory of the instance that imported
/// it, so a read sent straight after the import can reach an instance that
/// holds none. That answer says nothing about the athlete's session: reported
/// as expired credentials it stops the athlete's health sync until they log in
/// again, for a session that works.
async fn an_instance_that_never_saw_the_import_is_imported_once_more(day: CivilDate) {
    const MEASURED: &str = r#"{"date":"2026-09-22","provider":"coros","resting_heart_rate":47,"hrv_value":63,"vo2_max":52.5}"#;

    // One miss: the session is imported again and the day is read.
    let (seen, reader) = stub_service_missing_the_session(1, MEASURED).await;
    let summary = reader
        .daily_summary("coros", &session(), day)
        .await
        .expect("a session one instance did not hold is not a dead session");
    assert_eq!(summary.date, day);
    assert_eq!(summary.resting_heart_rate, Some(47));
    assert_eq!(summary.hrv_value, Some(63));
    assert_eq!(summary.vo2_max, Some(52.5));
    let requests = seen.lock().unwrap().clone();
    assert_eq!(
        imports_and_reads(&requests),
        (2, 2),
        "the import and exactly one re-import, each followed by its read: {requests:?}"
    );
    assert!(requests[2].contains("/auth/import-session"), "{requests:?}");
    assert!(
        requests[3].contains("GET /api/daily-summary?date=2026-09-22")
            && requests[3].contains("sess-513"),
        "the re-sent read names the same day and session: {}",
        requests[3]
    );

    // Two misses: the second answer stands, and nothing is sent a third time.
    let (seen, reader) = stub_service_missing_the_session(2, MEASURED).await;
    let dead = reader
        .daily_summary("coros", &session(), day)
        .await
        .unwrap_err();
    assert!(
        matches!(dead, SessionReadError::SessionExpired { .. }),
        "{dead:?}"
    );
    let requests = seen.lock().unwrap().clone();
    assert_eq!(imports_and_reads(&requests), (2, 2), "{requests:?}");
}

/// One test drives every service answer in turn, each against its own
/// stand-in reached through the reader's injected client (carnet#982).
#[tokio::test]
async fn the_service_reader_imports_the_session_and_maps_every_answer() {
    let day = CivilDate::from_ymd(2026, 9, 22).unwrap();

    // A measured day, read twice through the one client the reader holds.
    let (seen, reader) = stub_service(
        "200 OK",
        r#"{"date":"2026-09-22","provider":"coros","resting_heart_rate":51,"hrv_value":41,"vo2_max":49.0}"#,
    )
    .await;
    for _ in 0..2 {
        let summary = reader
            .daily_summary("coros", &session(), day)
            .await
            .unwrap();
        assert_eq!(summary.date, day);
        assert_eq!(summary.resting_heart_rate, Some(51));
        assert_eq!(summary.hrv_value, Some(41));
        assert_eq!(summary.vo2_max, Some(49.0));
    }
    let requests = seen.lock().unwrap().clone();
    assert_eq!(
        imports_and_reads(&requests),
        (2, 2),
        "each read imports its session and reads the day: {requests:?}"
    );
    assert!(requests[0].contains("/auth/import-session"));
    assert!(
        requests[0].contains(r#""provider":"coros""#),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].contains("GET /api/daily-summary?date=2026-09-22"),
        "{}",
        requests[1]
    );
    assert!(
        requests[1].contains("sess-513"),
        "the session read names the imported session"
    );

    // A dead session is expired, not an empty day, and is not read twice.
    let (seen, reader) = stub_service(
        "401 Unauthorized",
        r#"{"error":"session_expired","message":"access token is invalid"}"#,
    )
    .await;
    let dead = reader
        .daily_summary("coros", &session(), day)
        .await
        .unwrap_err();
    assert!(
        matches!(dead, SessionReadError::SessionExpired { .. }),
        "{dead:?}"
    );
    assert_eq!(
        imports_and_reads(&seen.lock().unwrap()),
        (1, 1),
        "a session the provider refused is not imported again"
    );

    // A load-shed carries the service's own wait.
    let (_, reader) = stub_service(
        "503 Service Unavailable",
        format!(r#"{{"error":"{SERVICE_BUSY}","reason":"queue full","retry_after_secs":9}}"#)
            .leak(),
    )
    .await;
    match reader
        .daily_summary("coros", &session(), day)
        .await
        .unwrap_err()
    {
        SessionReadError::Busy {
            retry_after_secs, ..
        } => assert_eq!(retry_after_secs, 9),
        other => panic!("expected Busy, got {other:?}"),
    }

    an_instance_that_never_saw_the_import_is_imported_once_more(day).await;
}

// ── carnet#1386: a push grant feeds Garmin wellness, whatever usr/pwd session stands beside it ──

/// The refresh service over `storage`'s sync, reading through `reader`.
fn refresh_service(
    repos: &Arc<RepositoryRegistry>,
    storage: &Arc<PierreSyncStorage>,
    reader: &Arc<dyn DailySummaryReader>,
) -> RefreshService {
    RefreshService::new(
        &repos.auth_repos(),
        repos.activity_cache.clone(),
        Arc::clone(repos),
        Some(
            storage
                .build_orchestrator_with_reader(reader, REFUSED_WELLNESS, None)
                .unwrap(),
        ),
    )
}

/// Whether any of the user's connections asks for a reconnect.
async fn any_reconnect(repos: &RepositoryRegistry, user_id: Uuid, tenant: TenantId) -> bool {
    repos
        .provider_connections
        .get_for_user(user_id, Some(tenant))
        .await
        .unwrap()
        .iter()
        .any(|c| c.status.requires_reauth())
}

/// The dev athlete of 2026-11-02: a Garmin API grant pushing wellness and a
/// live usr/pwd session beside it. The grant is Garmin's one ongoing source
/// (carnet#1386), so the pushes feed the wellness: the athlete leaves the
/// roster, a refresh stands down quietly, and the live session is never read.
#[tokio::test]
async fn a_live_garmin_session_beside_a_push_grant_leaves_the_wellness_to_the_pushes() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_garmin_session(&repos, user_id, tenant)
        .await
        .unwrap();
    grant_garmin_push(&repos, user_id, tenant).await.unwrap();
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (fake, reader) = FakeSessionReader::reader(|p, d| Ok(garmin_yesterday(p, d)));

    let roster = storage.list_connected_users("garmin").await.unwrap();
    assert!(
        !roster.iter().any(|u| u.user_id == user_id.to_string()),
        "bug: the grant serves Garmin, so the pushes feed the athlete's days: {roster:?}"
    );
    let err = storage
        .get_credentials(&user_id.to_string(), "garmin")
        .await
        .expect_err("bug: a session beside the grant serves no wellness pull");
    assert!(
        sync_error_is_push_stand_down(&repos, &user_id.to_string(), "garmin", &err).await,
        "bug: the pull stands down for the pushes, not as expired credentials: {err}"
    );
    assert!(
        wellness_pull_stands_down(&repos, &user_id.to_string(), "garmin").await,
        "bug: the pull stands down for the pushes, whatever session is live"
    );

    let refreshed = refresh_service(&repos, &storage, &reader)
        .refresh_provider(user_id, tenant, "garmin", true)
        .await;
    assert!(
        refreshed.success,
        "bug: standing down for the pushes is not a failure: {refreshed:?}"
    );
    assert_eq!(
        refreshed.records_synced, 0,
        "bug: standing down pulls nothing"
    );
    assert!(
        fake.asked.lock().unwrap().is_empty(),
        "bug: the session beside the grant is never read"
    );
    assert!(
        !any_reconnect(&repos, user_id, tenant).await,
        "bug: standing down for the pushes flags no reconnect"
    );
}

/// An athlete on the Garmin API alone, pushing wellness: there is nothing to
/// pull, and a refresh says so rather than failing on expired credentials,
/// reads no session and asks for no reconnect.
#[tokio::test]
async fn a_push_only_garmin_athlete_stands_down_quietly() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    grant_garmin_push(&repos, user_id, tenant).await.unwrap();
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (fake, reader) = FakeSessionReader::reader(|p, d| Ok(garmin_yesterday(p, d)));

    assert!(
        wellness_pull_stands_down(&repos, &user_id.to_string(), "garmin").await,
        "bug: wellness the API pushes has nothing to pull"
    );
    let refreshed = refresh_service(&repos, &storage, &reader)
        .refresh_provider(user_id, tenant, "garmin", true)
        .await;
    assert!(
        refreshed.success,
        "bug: standing down for the pushes is not a failure: {refreshed:?}"
    );
    assert!(!refreshed.message.contains("expired"), "bug: {refreshed:?}");
    assert_eq!(
        refreshed.records_synced, 0,
        "bug: standing down pulls nothing"
    );
    assert!(
        fake.asked.lock().unwrap().is_empty(),
        "bug: standing down reads no session"
    );
    assert!(
        !any_reconnect(&repos, user_id, tenant).await,
        "bug: standing down for the pushes flags no reconnect"
    );
}

/// carnet#1590: the session sign-in's backfill starts on the session, then the
/// Garmin OAuth callback stores the push grant while it runs. The sync's
/// next cursor read still fails, so no day the push holds is written twice,
/// but it says the wellness arrives by push, and that error — only that one —
/// reads as the stand-down it is.
#[tokio::test]
async fn a_push_grant_stored_mid_sync_ends_the_pull_as_a_stand_down() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_garmin_session(&repos, user_id, tenant)
        .await
        .unwrap();
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let user = user_id.to_string();
    storage
        .get_cursor(&user, "garmin", "recovery")
        .await
        .expect("test setup: before the grant the session serves the pull");

    grant_garmin_push(&repos, user_id, tenant).await.unwrap();
    let err = storage
        .get_cursor(&user, "garmin", "sleep")
        .await
        .expect_err("bug: the grant feeds the wellness now, so the pull must not go on");
    assert!(
        matches!(&err, EnformeError::PushFed { provider, .. } if provider == "garmin"),
        "bug: the pull says why it stopped, not that no token serves it: {err}"
    );
    assert!(
        !err.to_string().contains("No token serves provider"),
        "bug: the athlete holds the session row: {err}"
    );
    assert!(
        sync_error_is_push_stand_down(&repos, &user, "garmin", &err).await,
        "bug: a grant stored mid-sync is the stand-down, reached late"
    );
    let store_down = EnformeError::store("Failed to look up user tokens: pool timed out");
    assert!(
        !sync_error_is_push_stand_down(&repos, &user, "garmin", &store_down).await,
        "bug: a store failure coinciding with the grant is still a failure"
    );
}

/// carnet#1590: the grant can also land after a caller's stand-down check
/// and before the sync's first credential read. That read ends the sync on
/// the same stand-down, not on expired credentials: enforme's
/// `stored_credentials` hands a credential store's error back unchanged
/// (`?`), where `Ok(None)` would read as a dead credential.
#[tokio::test]
async fn a_push_grant_stored_before_the_credential_read_ends_the_sync_as_a_stand_down() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_garmin_session(&repos, user_id, tenant)
        .await
        .unwrap();
    grant_garmin_push(&repos, user_id, tenant).await.unwrap();
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (fake, reader) = FakeSessionReader::reader(|p, d| Ok(garmin_yesterday(p, d)));
    let user = user_id.to_string();

    let err = storage
        .get_credentials(&user, "garmin")
        .await
        .expect_err("bug: the grant feeds the wellness, so the session hands out no credential");
    assert!(
        sync_error_is_push_stand_down(&repos, &user, "garmin", &err).await,
        "bug: the credential read says the pull stands down: {err}"
    );
    let err = storage
        .build_orchestrator_with_reader(&reader, REFUSED_WELLNESS, None)
        .unwrap()
        .sync_user(&user, "garmin")
        .await
        .expect_err("bug: the sync must not read the session the grant overtook");
    assert!(
        !matches!(err, EnformeError::CredentialsExpired { .. }),
        "bug: a grant is not a dead credential: {err}"
    );
    assert!(
        sync_error_is_push_stand_down(&repos, &user, "garmin", &err).await,
        "bug: the sync ends on the stand-down, as enforme handed it back: {err}"
    );
    assert!(
        fake.asked.lock().unwrap().is_empty(),
        "bug: the session is never read"
    );
}

/// What a session's reader does to the athlete's rows on its first read,
/// while the sync runs.
#[derive(Clone, Copy, Debug)]
enum MidSync {
    /// The Garmin OAuth callback stores the push grant.
    GrantPush,
    /// The session's token row goes away.
    DropSession,
}

/// A Garmin session's reader that does `action` on its first read and
/// answers every day as empty.
struct ActsMidSync {
    repos: Arc<RepositoryRegistry>,
    user_id: Uuid,
    tenant: TenantId,
    action: MidSync,
    acted: AtomicBool,
}

#[async_trait]
impl DailySummaryReader for ActsMidSync {
    async fn daily_summary(
        &self,
        provider: &str,
        _session: &AuthSession,
        date: CivilDate,
    ) -> SessionReadResult<DailySummary> {
        if !self.acted.swap(true, Ordering::SeqCst) {
            match self.action {
                MidSync::GrantPush => {
                    grant_garmin_push(&self.repos, self.user_id, self.tenant)
                        .await
                        .unwrap();
                }
                MidSync::DropSession => self
                    .repos
                    .oauth_tokens
                    .delete_token(self.user_id, self.tenant, "sciotte_garmin")
                    .await
                    .unwrap(),
            }
        }
        Ok(summary(date, provider, ""))
    }
}

/// carnet#1590: the Garmin grant lands while a refresh the athlete waits on
/// pulls their session. The sync ends on the push-fed error, and the refresh
/// answers as the stand-down it is — a success that pulled nothing — while a
/// session dropped mid-sync, ending it on another store error, still fails.
#[tokio::test]
async fn a_push_grant_landing_mid_refresh_answers_as_the_stand_down() {
    for action in [MidSync::GrantPush, MidSync::DropSession] {
        let db = create_test_db().await;
        let (user_id, tenant) = seed_user(&db).await;
        let repos = Arc::clone(db.repositories());
        connect_garmin_session(&repos, user_id, tenant)
            .await
            .unwrap();
        let storage = Arc::new(PierreSyncStorage::new(&repos));
        let acting = Arc::new(ActsMidSync {
            repos: Arc::clone(&repos),
            user_id,
            tenant,
            action,
            acted: AtomicBool::new(false),
        });
        let reader: Arc<dyn DailySummaryReader> = Arc::<ActsMidSync>::clone(&acting);

        let refreshed = refresh_service(&repos, &storage, &reader)
            .refresh_provider(user_id, tenant, "garmin", true)
            .await;
        assert!(
            acting.acted.load(Ordering::SeqCst),
            "test setup: {action:?} happened while the sync read the session"
        );
        match action {
            MidSync::GrantPush => {
                assert!(
                    refreshed.success,
                    "bug: a grant landing mid-sync is the stand-down, not a failure: {refreshed:?}"
                );
                assert_eq!(
                    refreshed.message,
                    "nothing to pull: the provider pushes this data as it is recorded",
                    "bug: the refresh says the pushes carry the data: {refreshed:?}"
                );
                assert_eq!(
                    refreshed.records_synced, 0,
                    "bug: a stand-down pulls nothing: {refreshed:?}"
                );
            }
            MidSync::DropSession => assert!(
                !refreshed.success,
                "bug: a store error is still a failed refresh: {refreshed:?}"
            ),
        }
    }
}

/// A usr/pwd session flagged for a reconnect serves nothing, so beside a push
/// grant the pushes feed the wellness: the athlete leaves the roster and a
/// refresh stands down quietly, without reading the dead session.
#[tokio::test]
async fn a_dead_garmin_session_beside_a_push_grant_leaves_the_wellness_to_the_pushes() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_garmin_session(&repos, user_id, tenant)
        .await
        .unwrap();
    grant_garmin_push(&repos, user_id, tenant).await.unwrap();
    repos
        .provider_connections
        .mark_needs_reauth(
            user_id,
            tenant,
            "sciotte_garmin",
            Some("session_expired"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (fake, reader) = FakeSessionReader::reader(|p, d| Ok(garmin_yesterday(p, d)));

    let roster = storage.list_connected_users("garmin").await.unwrap();
    assert!(
        !roster.iter().any(|u| u.user_id == user_id.to_string()),
        "bug: a dead session serves nothing, so the pushes feed the days: {roster:?}"
    );
    let err = storage
        .get_credentials(&user_id.to_string(), "garmin")
        .await
        .expect_err("bug: a dead session beside the push grant has nothing of its own to pull");
    assert!(
        sync_error_is_push_stand_down(&repos, &user_id.to_string(), "garmin", &err).await,
        "bug: the pull stands down for the pushes, not as expired credentials: {err}"
    );
    assert!(
        wellness_pull_stands_down(&repos, &user_id.to_string(), "garmin").await,
        "bug: a dead session beside the push grant stands the pull down"
    );

    let refreshed = refresh_service(&repos, &storage, &reader)
        .refresh_provider(user_id, tenant, "garmin", true)
        .await;
    assert!(
        refreshed.success,
        "bug: standing down for the pushes is not a failure: {refreshed:?}"
    );
    assert!(
        fake.asked.lock().unwrap().is_empty(),
        "bug: standing down never reads the dead session"
    );
}

// ── carnet#1482: the history walk reads the session for the days before the grant ──

/// A live push grant is the wellness source beside the athlete's session
/// (carnet#1494), so no pull reads the session; the one sync that does is
/// the history walk's: within `history_walk_scope` the session's nights
/// before the grant land under `garmin`, no day the push holds is written,
/// and the session stays for the next walk (B1).
#[tokio::test]
async fn the_history_walk_reads_the_session_beside_a_push_grant_for_the_days_before_it() {
    let db = create_test_db().await;
    let (user_id, tenant) = seed_user(&db).await;
    let repos = Arc::clone(db.repositories());
    connect_garmin_session(&repos, user_id, tenant)
        .await
        .unwrap();
    grant_garmin_push(&repos, user_id, tenant).await.unwrap();
    let storage = Arc::new(PierreSyncStorage::new(&repos));
    let (fake, reader) = FakeSessionReader::reader(|p, d| Ok(garmin_yesterday(p, d)));
    let orchestrator = storage
        .build_orchestrator_with_reader(&reader, REFUSED_WELLNESS, None)
        .unwrap();

    let today = Timestamp::now().utc_date();
    let outside = orchestrator
        .backfill_between(
            &user_id.to_string(),
            "garmin",
            today - Elapsed::days(30),
            today,
        )
        .await;
    assert!(
        fake.asked.lock().unwrap().is_empty(),
        "bug: outside its walk the session beside the grant is never read: {outside:?}"
    );

    // A grant whose pushes began before the night the session holds: the
    // push owns that day, and a whole-day write would blank what only it
    // carries, so the walk writes nothing over it even when the read
    // reaches past the grant's first day.
    let pushed_long_ago = today - Elapsed::days(30);
    let over_the_push = history_walk_scope(
        user_id,
        pushed_long_ago,
        orchestrator.backfill_between(&user_id.to_string(), "garmin", pushed_long_ago, today),
    )
    .await
    .unwrap();
    let (start, end) = window();
    assert!(
        repos
            .sleep
            .get_sleep_sessions(user_id, &tenant, start, end)
            .await
            .unwrap()
            .is_empty(),
        "bug: the walk never writes a day the push holds: {over_the_push:?}"
    );

    // The grant was made today: yesterday's night came before it.
    let walked = history_walk_scope(
        user_id,
        today,
        orchestrator.backfill_between(
            &user_id.to_string(),
            "garmin",
            today - Elapsed::days(30),
            yesterday(),
        ),
    )
    .await
    .unwrap();
    assert!(
        walked.records_created > 0,
        "bug: the walk copies the session's nights: {walked:?}"
    );
    assert!(
        !fake.asked.lock().unwrap().is_empty(),
        "bug: the walk reads the session"
    );

    let nights = repos
        .sleep
        .get_sleep_sessions(user_id, &tenant, start, end)
        .await
        .unwrap();
    assert_eq!(
        nights.len(),
        1,
        "bug: the walk copies the night before the grant"
    );
    assert_eq!(
        nights[0].source_name, "garmin",
        "bug: the copied night is filed under the provider's name"
    );
    let mornings = repos
        .recovery
        .get_recovery_metrics(user_id, &tenant, start, end)
        .await
        .unwrap();
    assert_eq!(
        mornings.len(),
        1,
        "bug: the walk copies the morning before the grant"
    );
    assert!(
        repos
            .oauth_tokens
            .get_token(user_id, tenant, "sciotte_garmin")
            .await
            .unwrap()
            .is_some(),
        "bug: the walk keeps the session for the next walk (B1)"
    );
}

/// With two read services, every day a sync reads of one session goes to the
/// service its id names, where its rotated cookie lives (carnet#1504). The ids
/// are the ones `sciotte_provider::reads`'s unit tests pin to each service.
#[tokio::test]
async fn a_sessions_daily_reads_reach_the_read_service_its_id_names() {
    const MEASURED: &str = r#"{"date":"2026-09-22","provider":"coros","resting_heart_rate":47}"#;
    let mut bases = Vec::new();
    let mut seen = Vec::new();
    for _ in 0..2 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        bases.push(format!("http://{}", listener.local_addr().unwrap()));
        let requests: Seen = Arc::new(Mutex::new(Vec::new()));
        spawn_session_reader_stub(listener, Arc::clone(&requests), "200 OK", MEASURED);
        seen.push(requests);
    }
    let reads = startup_reads(&bases, None).expect("loopback services need no audience");
    let db = create_test_db().await;
    let reader = SciotteServiceReader::new(
        Some(reads),
        SessionRows::new(Arc::clone(&db.repositories().oauth_tokens)),
    );
    let day = CivilDate::from_ymd(2026, 9, 22).unwrap();

    for (session_id, own, other) in [("shard-session-f", 0, 1), ("shard-session-b", 1, 0)] {
        let mut session = session();
        session.session_id = session_id.to_owned();
        for _ in 0..2 {
            reader
                .daily_summary("coros", &session, day)
                .await
                .expect("the day is read");
        }
        let named = |requests: &Seen| {
            requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.contains(session_id))
                .count()
        };
        assert_eq!(
            named(&seen[own]),
            4,
            "{session_id}: two imports and two reads on its own service"
        );
        assert_eq!(
            named(&seen[other]),
            0,
            "{session_id}: nothing reached the other service"
        );
    }
}
