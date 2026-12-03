// ABOUTME: A signed-in session flagged needs_reauth is retried by the capture sweep and Athlete Home, once per interval
// ABOUTME: A served retry re-arms it, a refused one waits out the throttle, and a flagged OAuth grant is never retried
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! On 2026-09-25 one `401` from a service instance that had not seen a session
//! import flagged an athlete's Strava mirror, and the flag then stood for days:
//! the sweep and Home refreshed `active` connections only, and only a chat
//! turn's live read could clear it. These tests drive the sweep and the Home
//! endpoint against a session-reader stand-in that counts the reads it answers, and
//! assert the reads that reach it and the status the row is left in.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use axum::body::{to_bytes, Body};
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{ConnectionStatus, ConnectionType, TenantId, UserOAuthToken};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::athlete_home::athlete_home_routes;
#[cfg(feature = "client-messaging")]
use pierre_mcp_server::services::backfill_notifier::ServerBackfillNotifier;
use pierre_tool_runtime::capture_sweep::{refresh_captures, SweepBudget, SweepSelection};
#[cfg(feature = "client-messaging")]
use pierre_tool_runtime::protocol::reauth_notice::notify_needs_reauth;
use pierre_tool_runtime::reauth_retry::FLAGGED_SESSION_RETRY_INTERVAL_HOURS;
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::time::sleep;
use tower::ServiceExt;
use uuid::Uuid;

use crate::helpers::sciotte_mock::seed_sciotte_session;
#[cfg(feature = "client-messaging")]
use crate::messaging_fixtures::{seed_channel_link, strings, CapturingChannel, FakeResolver};

/// The id of the one ride the session-reader stand-in serves.
const RIDE_ID: &str = "15559990077";

/// A session-reader stand-in that counts the activity reads it answers.
struct SessionReader {
    /// Whether the provider still honours the session; `false` answers the
    /// list `401 session_expired`.
    session_alive: AtomicBool,
    /// Activity-list reads answered, served or refused.
    reads: AtomicUsize,
}

impl SessionReader {
    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

/// Spawn the stand-in, returning it with the URL the server context is built
/// to reach it at.
async fn spawn_session_reader() -> (Arc<SessionReader>, String) {
    let reader = Arc::new(SessionReader {
        session_alive: AtomicBool::new(true),
        reads: AtomicUsize::new(0),
    });
    let app = Router::new()
        .route(
            "/auth/import-session",
            post(|| async { Json(json!({ "session_id": "cap-verified-session" })) }),
        )
        .route(
            "/api/activities",
            get(|State(reader): State<Arc<SessionReader>>| async move {
                reader.reads.fetch_add(1, Ordering::SeqCst);
                if !reader.session_alive.load(Ordering::SeqCst) {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({ "error": "session_expired" })),
                    );
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "count": 1,
                        "activities": [{
                            "id": RIDE_ID,
                            "name": "Sortie du matin",
                            "sport_type": "ride",
                            "start_date": (Timestamp::now() - Elapsed::days(1)).to_rfc3339(),
                            "duration_seconds": 3600,
                            "provider": "strava",
                            "distance_meters": 30000.0
                        }],
                        "head_complete": true
                    })),
                )
            }),
        )
        .with_state(Arc::clone(&reader));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (reader, format!("http://{addr}"))
}

/// One athlete whose Strava is served by the session-read mirror, flagged as the
/// incident left it, plus a bearer for their Home page.
struct Fixture {
    resources: Arc<ServerContext>,
    reader: Arc<SessionReader>,
    user_id: Uuid,
    tenant: TenantId,
    token: String,
}

async fn fixture(label: &str) -> Fixture {
    let (reader, reader_url) = spawn_session_reader().await;
    let resources = common::create_test_server_resources_with_sciotte(&reader_url)
        .await
        .unwrap();
    let email = format!("{label}-{}@example.com", Uuid::new_v4());
    let (user_id, user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let token = common::generate_test_token(&resources, &user).await;
    let f = Fixture {
        resources,
        reader,
        user_id,
        tenant,
        token,
    };
    f.connect("sciotte").await;
    seed_sciotte_session(&f.resources, user_id, tenant).await;
    f.flag("sciotte").await;
    f
}

impl Fixture {
    fn runtime(&self) -> Arc<dyn ToolRuntime> {
        self.resources.clone()
    }

    async fn connect(&self, provider: &str) {
        self.resources
            .common
            .repos
            .provider_connections
            .register_connection(
                self.user_id,
                self.tenant,
                provider,
                &ConnectionType::OAuth,
                None,
            )
            .await
            .unwrap();
    }

    async fn flag(&self, provider: &str) {
        self.resources
            .common
            .repos
            .provider_connections
            .mark_needs_reauth(
                self.user_id,
                self.tenant,
                provider,
                Some("session_expired"),
                Timestamp::now(),
            )
            .await
            .unwrap();
    }

    /// Move `provider`'s flag, and any retry already stamped on it, back to
    /// `at` — as if both happened then. No repository writes an old stamp,
    /// so the fixture writes it in SQL.
    async fn age_flag(&self, provider: &str, at: Timestamp) {
        const SQL: &str = "UPDATE provider_connections \
             SET status_changed_at = $1, \
                 reauth_retry_at = CASE WHEN reauth_retry_at IS NULL THEN NULL ELSE $1 END \
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4";
        let (user, tenant) = (self.user_id.to_string(), self.tenant.to_string());
        let affected = match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query(SQL)
                .bind(at)
                .bind(&user)
                .bind(&tenant)
                .bind(provider)
                .execute(db.pool())
                .await
                .unwrap()
                .rows_affected(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query(SQL)
                .bind(at)
                .bind(&user)
                .bind(&tenant)
                .bind(provider)
                .execute(db.pool())
                .await
                .unwrap()
                .rows_affected(),
        };
        assert_eq!(affected, 1, "the {provider} connection's flag is aged");
    }

    /// Age `provider`'s flag past one retry interval.
    async fn age_past_interval(&self, provider: &str) {
        self.age_flag(
            provider,
            Timestamp::now() - Elapsed::hours(FLAGGED_SESSION_RETRY_INTERVAL_HOURS + 1),
        )
        .await;
    }

    async fn status(&self, provider: &str) -> ConnectionStatus {
        self.resources
            .common
            .repos
            .provider_connections
            .get_for_user(self.user_id, Some(self.tenant))
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.provider == provider)
            .expect("the connection exists")
            .status
    }

    /// `GET /api/me/activities/recent` as the athlete.
    async fn home(&self) -> Value {
        let response = athlete_home_routes()
            .with_state(Arc::clone(&self.resources))
            .oneshot(
                Request::builder()
                    .uri("/api/me/activities/recent")
                    .header("authorization", format!("Bearer {}", self.token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// Wait for every task the Home route spawned to finish.
    async fn await_background(&self) {
        let deadline = Instant::now() + StdDuration::from_secs(20);
        while !self.resources.common.turns.is_empty() {
            assert!(
                Instant::now() < deadline,
                "the background refresh did not finish within 20s"
            );
            sleep(StdDuration::from_millis(25)).await;
        }
    }
}

/// The sweep retries a flagged signed-in session once its interval has passed,
/// and not again within it however often it runs; the retry is the ordinary
/// read, so one the session serves puts the connection back among the live.
#[tokio::test]
async fn the_sweep_retries_a_flagged_signed_in_session_once_per_interval() {
    let f = fixture("sweep-retry").await;
    f.reader.session_alive.store(false, Ordering::SeqCst);

    let within = refresh_captures(
        &f.runtime(),
        SweepBudget::default(),
        SweepSelection::default(),
    )
    .await
    .unwrap();
    assert_eq!(within.retried, 0, "a flag younger than the interval waits");
    assert_eq!(f.reader.reads(), 0);

    f.age_past_interval("sciotte").await;
    let refused = refresh_captures(
        &f.runtime(),
        SweepBudget::default(),
        SweepSelection::default(),
    )
    .await
    .unwrap();
    assert_eq!((refused.retried, refused.attempted), (1, 1));
    assert_eq!(refused.flagged, 1, "the refused retry is reported flagged");
    assert_eq!(f.reader.reads(), 1);
    assert_eq!(f.status("sciotte").await, ConnectionStatus::NeedsReauth);

    let throttled = refresh_captures(
        &f.runtime(),
        SweepBudget::default(),
        SweepSelection::default(),
    )
    .await
    .unwrap();
    assert_eq!(throttled.retried, 0, "retried within the interval");
    assert_eq!(f.reader.reads(), 1, "the service is not asked again");

    f.reader.session_alive.store(true, Ordering::SeqCst);
    f.age_past_interval("sciotte").await;
    let served = refresh_captures(
        &f.runtime(),
        SweepBudget::default(),
        SweepSelection::default(),
    )
    .await
    .unwrap();
    assert_eq!((served.retried, served.refreshed), (1, 1));
    assert_eq!(f.reader.reads(), 2);
    assert_eq!(
        f.status("sciotte").await,
        ConnectionStatus::Active,
        "a retry the session served re-arms it"
    );
}

/// A flagged OAuth grant is dead until the athlete reconnects: the sweep never
/// walks it, however long it has been flagged.
#[tokio::test]
async fn the_sweep_never_retries_a_flagged_oauth_grant() {
    let f = fixture("sweep-oauth").await;
    f.connect("strava").await;
    f.flag("strava").await;
    f.age_past_interval("strava").await;

    let report = refresh_captures(
        &f.runtime(),
        SweepBudget::default(),
        SweepSelection::default(),
    )
    .await
    .unwrap();
    assert!(
        report
            .connections
            .iter()
            .all(|line| line.provider != "strava"),
        "the flagged OAuth connection is not walked: {:?}",
        report.connections
    );
    assert_eq!(f.status("strava").await, ConnectionStatus::NeedsReauth);
    let claimable = f
        .resources
        .common
        .repos
        .provider_connections
        .claim_reauth_retry(f.user_id, f.tenant, "strava", Timestamp::now())
        .await
        .unwrap();
    assert!(claimable, "the sweep never stamped a retry on it");
}

/// Home starts a refresh for a flagged signed-in session whose interval passed,
/// says the page is stale while it runs, and does not start another within
/// the interval: a second load reaches no service and reports nothing stale.
#[tokio::test]
async fn home_retries_a_flagged_signed_in_session_once_within_the_interval() {
    let f = fixture("home-retry").await;
    f.reader.session_alive.store(false, Ordering::SeqCst);
    f.age_past_interval("sciotte").await;

    let first = f.home().await;
    assert_eq!(first["stale"], true, "{first}");
    f.await_background().await;
    assert_eq!(f.reader.reads(), 1, "one retry reached the service");
    assert_eq!(f.status("sciotte").await, ConnectionStatus::NeedsReauth);

    let second = f.home().await;
    assert_eq!(second["stale"], false, "{second}");
    f.await_background().await;
    assert_eq!(f.reader.reads(), 1, "no second retry within the interval");
}

/// A Home retry the session serves re-arms the connection and writes the ride
/// through, so the next load shows it.
#[tokio::test]
async fn a_home_retry_the_session_serves_rearms_the_connection() {
    let f = fixture("home-rearm").await;
    f.age_past_interval("sciotte").await;

    assert_eq!(f.home().await["stale"], true);
    f.await_background().await;
    assert_eq!(f.reader.reads(), 1);
    assert_eq!(f.status("sciotte").await, ConnectionStatus::Active);

    let body = f.home().await;
    let ids: Vec<&str> = body["activities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [RIDE_ID], "the served retry wrote the ride through");
}

/// Home never retries a flagged OAuth grant: the page is not stale on its
/// account, and no retry is stamped on it.
#[tokio::test]
async fn home_never_retries_a_flagged_oauth_grant() {
    let f = fixture("home-oauth").await;
    // The signed-in session is flagged too recently to retry, leaving the OAuth
    // grant the only candidate.
    f.connect("strava").await;
    f.flag("strava").await;
    f.age_past_interval("strava").await;

    let body = f.home().await;
    assert_eq!(body["stale"], false, "{body}");
    assert!(
        f.resources.common.turns.is_empty(),
        "no background refresh was started"
    );
    assert_eq!(f.reader.reads(), 0);
    let claimable = f
        .resources
        .common
        .repos
        .provider_connections
        .claim_reauth_retry(f.user_id, f.tenant, "strava", Timestamp::now())
        .await
        .unwrap();
    assert!(claimable, "Home never stamped a retry on it");
}

/// A strava grant beside the athlete's session: its token, live, and its
/// connection, active.
async fn hold_live_grant(f: &Fixture) {
    let grant = UserOAuthToken::new(
        f.user_id,
        f.tenant.to_string(),
        "strava".to_owned(),
        "strava-access".to_owned(),
        Some("strava-refresh".to_owned()),
        Some(Timestamp::now() + Elapsed::hours(6)),
        None,
    );
    f.resources
        .common
        .repos
        .oauth_tokens
        .upsert_token(&grant)
        .await
        .unwrap();
    f.connect("strava").await;
}

/// A flagged usr/pwd session is its provider's primary source even with a
/// live grant beside it (carnet#1494), so the sweep retries it on the same
/// throttle as any flagged session: the service is asked once, a retry the
/// session serves re-arms it, and the grant beside it is never walked.
#[tokio::test]
async fn a_flagged_session_beside_a_live_grant_is_retried() {
    let f = fixture("beside-grant").await;
    hold_live_grant(&f).await;
    f.age_past_interval("sciotte").await;

    let report = refresh_captures(
        &f.runtime(),
        SweepBudget::default(),
        SweepSelection::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        (report.retried, report.refreshed),
        (1, 1),
        "bug: the sweep must retry a flagged session beside a grant: {:?}",
        report.connections
    );
    assert_eq!(f.reader.reads(), 1, "the retry is the session's own read");
    assert!(
        report
            .connections
            .iter()
            .all(|line| line.provider != "strava"),
        "bug: the grant beside the session is never walked: {:?}",
        report.connections
    );
    assert_eq!(
        f.status("sciotte").await,
        ConnectionStatus::Active,
        "a retry the session served re-arms it"
    );
}

/// Home refreshes a live usr/pwd session beside a grant, its provider's
/// primary (carnet#1494), and never the grant beside it: with both
/// connections active the service is read once, for the session alone.
#[tokio::test]
async fn home_refreshes_a_live_session_and_never_the_grant_beside_it() {
    let f = fixture("home-beside-grant").await;
    f.resources
        .common
        .repos
        .provider_connections
        .mark_active(f.user_id, f.tenant, "sciotte")
        .await
        .unwrap();
    hold_live_grant(&f).await;

    let body = f.home().await;
    f.await_background().await;
    assert_eq!(
        f.reader.reads(),
        1,
        "bug: Home must refresh the session once and pass over the grant: {body}"
    );
}

/// carnet#1934: the sweep's retry of a dead session is what observes it, so it
/// is what sends the reminder: a session told at its flag and still refused on
/// its fourth day is reminded on the linked chat by that day's one retry, and
/// two weeks on it is neither read nor told about again.
#[cfg(feature = "client-messaging")]
#[tokio::test]
async fn the_sweeps_retry_reminds_a_session_still_dead_and_stops_after_two_weeks() {
    let f = fixture("sweep-reminder").await;
    f.reader.session_alive.store(false, Ordering::SeqCst);
    let owner = f.user_id.to_string();
    seed_channel_link(
        &f.resources.agent.database,
        &owner,
        f.tenant,
        "telegram",
        "tg-sweep",
    )
    .await;
    let channel = Arc::new(CapturingChannel::default());
    let mut context: ServerContext = (*f.resources).clone();
    context.mcp.backfill_notifier = Some(Arc::new(ServerBackfillNotifier::with_resolver(
        Arc::clone(&context.common.repos),
        strings(),
        Arc::new(FakeResolver::new(channel.clone())),
        Arc::from("test-jwt-secret"),
        "https://app.test".to_owned(),
    )));
    let runtime: Arc<dyn ToolRuntime> = Arc::new(context);
    let sent = || channel.sent.lock().unwrap().len();
    let connections = &f.resources.common.repos.provider_connections;
    let sweep = || refresh_captures(&runtime, SweepBudget::default(), SweepSelection::default());

    // Told at the flag, four days ago, and retried since.
    let first = notify_needs_reauth(&runtime, f.user_id, f.tenant, "sciotte").await;
    assert_eq!((first.claimed, sent()), (true, 1), "the first notice");
    let told = connections
        .reauth_notice_state(f.user_id, f.tenant, "sciotte")
        .await
        .unwrap()
        .and_then(|state| state.notified_at);
    let four_days_ago = Timestamp::now() - Elapsed::days(4);
    assert!(connections
        .claim_reauth_notice(f.user_id, f.tenant, "sciotte", told, four_days_ago)
        .await
        .unwrap());
    f.age_flag("sciotte", four_days_ago - Elapsed::minutes(1))
        .await;

    let report = sweep().await.unwrap();
    assert_eq!((report.retried, report.flagged), (1, 1));
    assert_eq!(
        (f.reader.reads(), sent()),
        (1, 2),
        "bug: the refused retry of a session dead past day 3 sent no reminder"
    );
    let again = sweep().await.unwrap();
    assert_eq!((again.retried, sent()), (0, 2), "one retry, one reminder");

    f.age_flag("sciotte", Timestamp::now() - Elapsed::days(15))
        .await;
    let late = sweep().await.unwrap();
    assert_eq!(
        late.retried, 0,
        "bug: a session dead two weeks is still read"
    );
    assert_eq!((f.reader.reads(), sent()), (1, 2));
}
