// ABOUTME: End to end, Home against a scripted session reader speaking the service's contract: only a list the service vouched for is a sync
// ABOUTME: Pins the 2026-09-29 incident, shed/refused/lost sessions, a restarted service, route reads' bounds and turns, and no_gps

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Home sync-truth suite (carnet#656).
//!
//! Drives the real Home router — `GET /api/me/activities/recent` and the
//! activity route read — and the chat's `get_activities` tool for an athlete
//! whose Strava is read through the session-read mirror, the server's
//! session-read service pointed at a scripted stand-in for it. The stand-in speaks the
//! service's REST contract (`/auth/import-session`, `/api/activities`,
//! `/api/activities/{id}`): it holds sessions in memory as the service does (a
//! read naming one it does not hold is `401 session_not_found`, a restart
//! forgets them all), builds every body with the service's own types and
//! serializer (`dravr_sciotte`), and answers errors in the service's shapes
//! (`503` with [`SERVICE_BUSY`] and `Retry-After`, `401 session_expired`,
//! `500 {"error": <message>}`).
//! It can play a list it vouches for, an empty list, a failed list, a capture
//! missing its head, a list that never answers, the 2026-09-29 list walk
//! killed by a detail read on the same session, a detail with a route,
//! without one, with one that holds no coordinates, a slow one or one that
//! never answers — and it can go down and come back. Every assertion is on
//! what Home or the chat answers and what the service was asked, so a
//! platform that took a failed session read for a sync, or a failed route read for
//! "no GPS", fails on content.
//
// This `//!` must precede the crate-level `#![cfg]`: when a feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so
// without a surviving crate doc the command-line `-D warnings` trips
// `missing_docs`.
#![cfg(all(feature = "provider-sciotte", feature = "protocol-rest"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use pierre_config::environment::{ServerConfig, ServerTimeouts};
use std::collections::HashSet;
use std::future::pending;
use std::iter::once;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use axum::body::{to_bytes, Body};
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_sciotte::models::{Activity as SessionActivity, RouteTrack as SessionRoute};
use dravr_sciotte::wire::{ActivitiesResponse, SESSION_EXPIRED, SESSION_NOT_FOUND};
use dravr_tronc::dates::{Elapsed, Timestamp};
use dravr_tronc::mcp::tool::{McpTool, ToolContext};
use futures_util::future::join_all;
use pierre_core::models::{
    Activity, ActivityBuilder, ConnectionStatus, ConnectionType, SportType, TenantId,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    ActivityFetchFailure, ActivityFetchFailureRecord, StoredRouteTrack,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::athlete_home::athlete_home_routes;
use pierre_mcp_server::services::activity_route::{
    ROUTE_PROVIDER_READ_TIMEOUT_SECS, ROUTE_TURN_GATHER_MS, UNREAD_ROUTE_RECHECK_MINUTES,
};
use pierre_providers::core::ActivityQueryParams;
use pierre_providers::sciotte_names::{SessionReadError, SERVICE_BUSY};
use pierre_tool_runtime::activity_fetch::{fetch_provider_activities, fetch_provider_head};
use pierre_tool_runtime::capture_sweep::{
    refresh_captures, RefreshOutcome, SweepBudget, SweepSelection,
};
use pierre_tool_runtime::implementations::data::GetActivitiesTool;
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::{json, Value};
use serial_test::serial;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tower::ServiceExt;
use uuid::Uuid;

use crate::helpers::sciotte_mock::seed_sciotte_session;

/// Parc La Fontaine, Montréal — where the scripted route starts.
const HOME: (f64, f64) = (45.5259, -73.5697);

// ---------------------------------------------------------------------------
// The scripted session reader
// ---------------------------------------------------------------------------

/// What a list read whose page died under it answered.
#[derive(Clone, Copy)]
enum DeadPage {
    /// `200` with `count: 0` and `head_complete: true`: what the service
    /// v0.19.0 answered on 2026-09-29, when a detail read closed the browser
    /// the list was walking.
    AnsweredEmpty,
    /// The service's error answer for a list walk that read nothing, as a
    /// service that treats a failed walk as an error sends it.
    AnsweredError,
}

/// What the stand-in answers `GET /api/activities` with.
#[derive(Clone)]
enum ListScript {
    /// `count` and `activities` agree, `head_complete: true`.
    Rows(Vec<SessionActivity>),
    /// The rows, with `head_complete: false`: the fresh-head fetch failed.
    Incomplete(Vec<SessionActivity>),
    /// A `500`, as a session read whose browser was closed under it.
    Fails,
    /// `count` announces more rows than the body carries.
    Truncated(Vec<SessionActivity>),
    /// No answer at all: a session read stuck on a browser that never launches.
    Hangs,
    /// The service shed the read: `503` with [`SERVICE_BUSY`] and its wait.
    Busy,
    /// The provider refused the session's cookies: `401 session_expired`.
    SessionExpired,
    /// The incident: the list walk waits until a detail read on the same
    /// session finishes — that read closes the browser the walk shares — and
    /// the dead page then answers as `DeadPage` says.
    DiesUnderADetail(DeadPage),
}

/// What the stand-in answers `GET /api/activities/{id}` with.
#[derive(Clone, Copy)]
enum DetailScript {
    /// A detail carrying a GPS route.
    Route,
    /// A detail with no `route` at all: the service read no route.
    NoRoute,
    /// A detail whose `route` holds no coordinates: the service read the
    /// page and the activity recorded no GPS.
    EmptyRoute,
    /// A detail carrying a GPS route, answered after this many milliseconds.
    SlowRoute(u64),
    /// A `500`.
    Fails,
    /// No answer at all.
    Hangs,
}

/// One running instance of the stand-in: how to stop it.
struct Instance {
    shutdown: oneshot::Sender<()>,
    serving: JoinHandle<()>,
}

/// The stand-in's script and what it was asked.
struct SessionReader {
    list: Mutex<ListScript>,
    detail: Mutex<DetailScript>,
    list_reads: AtomicUsize,
    detail_reads: AtomicUsize,
    /// The query string of every list read, in order.
    list_queries: Mutex<Vec<String>>,
    /// The sessions this instance holds. An import adds one; a restart
    /// forgets them all, as the service's in-memory store does.
    held: Mutex<HashSet<String>>,
    imports: AtomicUsize,
    /// Answer the next import and forget its session at once: the instance
    /// that took the import went down, and the read reaches its replacement.
    forget_next_import: AtomicBool,
    /// Reads on the session in flight now, and the most there ever were.
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    /// Detail reads in flight now, and the most there ever were.
    details_in_flight: AtomicUsize,
    max_details_in_flight: AtomicUsize,
    /// Detail reads that have answered.
    details_answered: AtomicUsize,
    /// The activity id of every detail read, in the order they reached it.
    detail_order: Mutex<Vec<String>>,
    /// Where the stand-in listens, kept across a restart.
    addr: SocketAddr,
    running: Mutex<Option<Instance>>,
}

/// A read in flight, counted while it lives.
struct InFlight<'a> {
    count: &'a AtomicUsize,
}

impl<'a> InFlight<'a> {
    fn enter(count: &'a AtomicUsize, most: &AtomicUsize) -> Self {
        let now = count.fetch_add(1, Ordering::SeqCst) + 1;
        most.fetch_max(now, Ordering::SeqCst);
        Self { count }
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SessionReader {
    fn play_list(&self, script: ListScript) {
        *self.list.lock().unwrap() = script;
    }

    fn play_detail(&self, script: DetailScript) {
        *self.detail.lock().unwrap() = script;
    }

    fn list_reads(&self) -> usize {
        self.list_reads.load(Ordering::SeqCst)
    }

    fn detail_reads(&self) -> usize {
        self.detail_reads.load(Ordering::SeqCst)
    }

    fn imports(&self) -> usize {
        self.imports.load(Ordering::SeqCst)
    }

    fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }

    fn max_details_in_flight(&self) -> usize {
        self.max_details_in_flight.load(Ordering::SeqCst)
    }

    fn list_queries(&self) -> Vec<String> {
        self.list_queries.lock().unwrap().clone()
    }

    fn detail_order(&self) -> Vec<String> {
        self.detail_order.lock().unwrap().clone()
    }

    /// Whether the read names a session this instance holds.
    fn holds(&self, headers: &HeaderMap) -> bool {
        headers
            .get("x-session-id")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|id| self.held.lock().unwrap().contains(id))
    }

    /// Wait until the service has been asked for its list `reads` times.
    async fn await_list_reads(&self, reads: usize) {
        let deadline = Instant::now() + StdDuration::from_secs(10);
        while self.list_reads() < reads {
            assert!(Instant::now() < deadline, "the list was never read");
            sleep(StdDuration::from_millis(10)).await;
        }
    }

    /// Stop the instance: connections close and new ones are refused, as a
    /// service that went down refuses them.
    async fn stop(&self) {
        let instance = self.running.lock().unwrap().take();
        if let Some(Instance { shutdown, serving }) = instance {
            shutdown.send(()).ok();
            serving.await.unwrap();
        }
    }

    /// Start a fresh instance on the same address, holding no session: a
    /// restarted service has lost every session it held.
    async fn restart(self: &Arc<Self>) {
        self.held.lock().unwrap().clear();
        let listener = TcpListener::bind(self.addr).await.unwrap();
        self.serve(listener);
    }

    fn serve(self: &Arc<Self>, listener: TcpListener) {
        let app = Router::new()
            .route("/auth/import-session", post(import_session))
            .route("/api/activities", get(list_activities))
            .route("/api/activities/{id}", get(activity_detail))
            .with_state(Arc::clone(self));
        let (shutdown, stopped) = oneshot::channel::<()>();
        let serving = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    stopped.await.ok();
                })
                .await
                .unwrap();
        });
        *self.running.lock().unwrap() = Some(Instance { shutdown, serving });
    }
}

/// One session-read ride, as the service's own type holds it.
fn read_ride(id: &str, started: Timestamp) -> SessionActivity {
    serde_json::from_value(json!({
        "id": id,
        "name": format!("Sortie {id}"),
        "sport_type": "ride",
        "start_date": started.to_rfc3339(),
        "duration_seconds": 5_400,
        "provider": "strava",
        "distance_meters": 42_000.0,
        "elevation_gain": 310.0
    }))
    .unwrap()
}

/// A route of `coordinates`, as the service's own type holds it.
const fn read_route(coordinates: Vec<(f64, f64)>) -> SessionRoute {
    SessionRoute {
        coordinates,
        altitudes_meters: None,
        distances_meters: None,
        bounds: None,
    }
}

/// A 900-point track leaving `HOME` north-east with a sideways weave, so
/// the privacy trim leaves a long middle to draw.
fn weaving_track() -> Vec<(f64, f64)> {
    (0..900)
        .map(|i| {
            let step = f64::from(i);
            (
                step.mul_add(0.000_12, HOME.0),
                (step / 40.0)
                    .sin()
                    .mul_add(0.000_5, step.mul_add(0.000_12, HOME.1)),
            )
        })
        .collect()
}

/// A list body, serialized the way the service serializes one.
fn list_body(rows: Vec<SessionActivity>, count: usize, head_complete: bool) -> Response {
    Json(
        serde_json::to_value(ActivitiesResponse {
            count,
            activities: rows,
            head_complete,
        })
        .unwrap(),
    )
    .into_response()
}

/// The answer the service gives a session-read error, as the `error_response`
/// module of `dravr-sciotte-server` builds it: `503` with [`SERVICE_BUSY`] and `Retry-After`, `401 session_expired` for a
/// session the provider refused, and a `500 {"error": <message>}` otherwise.
fn session_read_error_response(error: &SessionReadError) -> Response {
    match error {
        SessionReadError::Busy {
            reason,
            retry_after_secs,
        } => {
            let mut response = (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": SERVICE_BUSY,
                    "reason": reason,
                    "retry_after_secs": retry_after_secs,
                })),
            )
                .into_response();
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(*retry_after_secs));
            response
        }
        SessionReadError::Auth { .. } | SessionReadError::SessionExpired { .. } => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": SESSION_EXPIRED, "message": error.to_string() })),
        )
            .into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// The service's `401` for a read naming a session it does not hold.
fn session_not_found() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": SESSION_NOT_FOUND,
            "message": "Name a session this service holds in the X-Session-Id header (import it or log in first).",
        })),
    )
        .into_response()
}

fn browser_closed() -> SessionReadError {
    SessionReadError::Browser {
        reason: "browser closed during the session read".to_owned(),
    }
}

async fn import_session(
    State(reader): State<Arc<SessionReader>>,
    Json(request): Json<Value>,
) -> Response {
    reader.imports.fetch_add(1, Ordering::SeqCst);
    let session_id = request["session"]["session_id"]
        .as_str()
        .expect("an import carries the session")
        .to_owned();
    let provider = request["provider"].clone();
    let mut held = reader.held.lock().unwrap();
    if reader.forget_next_import.swap(false, Ordering::SeqCst) {
        // The replacement instance the read reaches holds nothing.
        held.remove(&session_id);
    } else {
        held.insert(session_id.clone());
    }
    drop(held);
    Json(json!({ "status": "imported", "session_id": session_id, "provider": provider }))
        .into_response()
}

async fn list_activities(
    State(reader): State<Arc<SessionReader>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    reader.list_reads.fetch_add(1, Ordering::SeqCst);
    reader
        .list_queries
        .lock()
        .unwrap()
        .push(query.unwrap_or_default());
    if !reader.holds(&headers) {
        return session_not_found();
    }
    let _in_flight = InFlight::enter(&reader.in_flight, &reader.max_in_flight);
    let script = reader.list.lock().unwrap().clone();
    match script {
        ListScript::Rows(rows) => {
            let count = rows.len();
            list_body(rows, count, true)
        }
        ListScript::Incomplete(rows) => {
            let count = rows.len();
            list_body(rows, count, false)
        }
        ListScript::Truncated(rows) => {
            let count = rows.len() + 3;
            list_body(rows, count, true)
        }
        ListScript::Fails => session_read_error_response(&browser_closed()),
        ListScript::Hangs => pending().await,
        ListScript::Busy => session_read_error_response(&SessionReadError::Busy {
            reason: "session-read queue full".to_owned(),
            retry_after_secs: 1,
        }),
        ListScript::SessionExpired => {
            session_read_error_response(&SessionReadError::SessionExpired {
                reason: "Strava redirected the session to its login page".to_owned(),
            })
        }
        ListScript::DiesUnderADetail(dead) => {
            let answered = reader.details_answered.load(Ordering::SeqCst);
            let deadline = Instant::now() + StdDuration::from_secs(10);
            while reader.details_answered.load(Ordering::SeqCst) == answered {
                if Instant::now() >= deadline {
                    // No detail read overlapped the walk: the scenario never
                    // happened, and the answer says so loudly.
                    return session_read_error_response(&SessionReadError::Internal {
                        reason: "no detail read overlapped the list walk".to_owned(),
                    });
                }
                sleep(StdDuration::from_millis(10)).await;
            }
            match dead {
                DeadPage::AnsweredEmpty => list_body(Vec::new(), 0, true),
                DeadPage::AnsweredError => session_read_error_response(&browser_closed()),
            }
        }
    }
}

async fn activity_detail(
    State(reader): State<Arc<SessionReader>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    reader.detail_reads.fetch_add(1, Ordering::SeqCst);
    if !reader.holds(&headers) {
        return session_not_found();
    }
    reader.detail_order.lock().unwrap().push(id.clone());
    let answer = {
        let _in_flight = InFlight::enter(&reader.in_flight, &reader.max_in_flight);
        let _detail = InFlight::enter(&reader.details_in_flight, &reader.max_details_in_flight);
        detail_answer(&reader, &id).await
    };
    reader.details_answered.fetch_add(1, Ordering::SeqCst);
    answer
}

async fn detail_answer(reader: &SessionReader, id: &str) -> Response {
    let script = *reader.detail.lock().unwrap();
    let mut detail = read_ride(id, Timestamp::now() - Elapsed::days(1));
    match script {
        DetailScript::Route => detail.route = Some(read_route(weaving_track())),
        DetailScript::SlowRoute(millis) => {
            sleep(StdDuration::from_millis(millis)).await;
            detail.route = Some(read_route(weaving_track()));
        }
        DetailScript::EmptyRoute => detail.route = Some(read_route(Vec::new())),
        DetailScript::NoRoute => {}
        DetailScript::Fails => {
            return session_read_error_response(&SessionReadError::Browser {
                reason: "detail page timed out".to_owned(),
            });
        }
        DetailScript::Hangs => pending().await,
    }
    Json(serde_json::to_value(&detail).unwrap()).into_response()
}

/// Start the scripted session reader. Returns its base URL and its script handle.
async fn spawn_session_reader(list: ListScript) -> (String, Arc<SessionReader>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let reader = Arc::new(SessionReader {
        list: Mutex::new(list),
        detail: Mutex::new(DetailScript::Route),
        list_reads: AtomicUsize::new(0),
        detail_reads: AtomicUsize::new(0),
        list_queries: Mutex::new(Vec::new()),
        held: Mutex::new(HashSet::new()),
        imports: AtomicUsize::new(0),
        forget_next_import: AtomicBool::new(false),
        in_flight: AtomicUsize::new(0),
        max_in_flight: AtomicUsize::new(0),
        details_in_flight: AtomicUsize::new(0),
        max_details_in_flight: AtomicUsize::new(0),
        details_answered: AtomicUsize::new(0),
        detail_order: Mutex::new(Vec::new()),
        addr,
        running: Mutex::new(None),
    });
    reader.serve(listener);
    (format!("http://{addr}"), reader)
}

/// The config of a server reading through the service at `url`, under
/// `timeouts`: any bound a test shortens so a read that never answers is given
/// up in seconds.
fn config_at(url: &str, timeouts: ServerTimeouts) -> ServerConfig {
    ServerConfig {
        timeouts,
        ..common::test_server_config_with_sciotte(url)
    }
}

/// A server built over [`config_at`].
async fn server_at(url: &str, timeouts: ServerTimeouts) -> Arc<ServerContext> {
    common::create_test_server_resources_with_config(config_at(url, timeouts))
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------
// The athlete, the Home router and the chat tool
// ---------------------------------------------------------------------------

struct Athlete {
    user_id: Uuid,
    tenant: TenantId,
    token: String,
}

/// A fresh athlete whose Strava is connected through the session-read mirror with
/// a live signed-in session.
async fn athlete_on_the_mirror(resources: &Arc<ServerContext>, label: &str) -> Athlete {
    let email = format!("{label}-{}@example.com", Uuid::new_v4());
    let (user_id, user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let token = common::generate_test_token(resources, &user).await;
    resources
        .common
        .repos
        .provider_connections
        .register_connection(user_id, tenant, "sciotte", &ConnectionType::Manual, None)
        .await
        .unwrap();
    seed_sciotte_session(resources, user_id, tenant).await;
    Athlete {
        user_id,
        tenant,
        token,
    }
}

async fn get_json(resources: &Arc<ServerContext>, token: &str, uri: &str) -> (StatusCode, Value) {
    let response = athlete_home_routes()
        .with_state(Arc::clone(resources))
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// One Home load of the recent list.
async fn home(resources: &Arc<ServerContext>, athlete: &Athlete) -> Value {
    home_at(resources, athlete, "/api/me/activities/recent").await
}

/// One Home load the athlete's retry makes.
async fn home_retry(resources: &Arc<ServerContext>, athlete: &Athlete) -> Value {
    home_at(resources, athlete, "/api/me/activities/recent?retry=true").await
}

async fn home_at(resources: &Arc<ServerContext>, athlete: &Athlete, uri: &str) -> Value {
    let (status, body) = get_json(resources, &athlete.token, uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// One route read, through the provider the athlete knows the ride from.
async fn route(resources: &Arc<ServerContext>, athlete: &Athlete, id: &str) -> Value {
    route_at(
        resources,
        athlete,
        &format!("/api/me/activities/strava/{id}/route"),
    )
    .await
}

/// One route read a Home list makes as part of its page's burst.
async fn route_in_burst(resources: &Arc<ServerContext>, athlete: &Athlete, id: &str) -> Value {
    route_at(
        resources,
        athlete,
        &format!("/api/me/activities/strava/{id}/route?burst=true"),
    )
    .await
}

/// A `pending` answer whose read can still take `secs` by the server's
/// bounds.
fn pending_within(secs: u64) -> Value {
    json!({ "route": null, "reason": "pending", "settles_within_secs": secs })
}

/// One route read the athlete's retry makes.
async fn route_retry(resources: &Arc<ServerContext>, athlete: &Athlete, id: &str) -> Value {
    route_at(
        resources,
        athlete,
        &format!("/api/me/activities/strava/{id}/route?retry=true"),
    )
    .await
}

async fn route_at(resources: &Arc<ServerContext>, athlete: &Athlete, uri: &str) -> Value {
    let (status, body) = get_json(resources, &athlete.token, uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// One `get_activities` call the athlete's coach makes for a window.
async fn chat_activities(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    after: Timestamp,
) -> Value {
    let runtime: Arc<dyn ToolRuntime> = resources.clone();
    let ctx = ToolContext::new()
        .with_user(athlete.user_id.to_string())
        .with_tenant(athlete.tenant.to_string())
        .with_auth_method("jwt_bearer");
    let response = GetActivitiesTool
        .execute(
            &runtime,
            &ctx,
            json!({
                "limit": 10,
                "mode": "summary",
                "after": after.epoch_seconds(),
                "before": Timestamp::now().epoch_seconds()
            }),
        )
        .await;
    response
        .structured_content
        .expect("get_activities answers with structured content")
}

fn ids(body: &Value) -> Vec<String> {
    body["activities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
}

fn has_gps(body: &Value, id: &str) -> bool {
    body["activities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("{id} is not on Home: {body}"))["has_gps"]
        .as_bool()
        .unwrap()
}

fn instant(value: &Value) -> Timestamp {
    Timestamp::parse_from_rfc3339(
        value
            .as_str()
            .unwrap_or_else(|| panic!("not an instant: {value}")),
    )
    .unwrap()
}

/// When Home says the sync failed, or a panic naming the body.
fn failed_at(body: &Value) -> Timestamp {
    instant(&body["sync_failure"]["failed_at"])
}

/// Whether two instants are the same to within the storage round trip.
fn same_instant(a: Timestamp, b: Timestamp) -> bool {
    (a - b).num_seconds().abs() < 2
}

/// Wait for every task the route spawned on the drain tracker to finish.
async fn await_background(resources: &ServerContext) {
    let deadline = Instant::now() + StdDuration::from_secs(20);
    while !resources.common.turns.is_empty() {
        assert!(
            Instant::now() < deadline,
            "the background refresh did not finish within 20s"
        );
        sleep(StdDuration::from_millis(25)).await;
    }
}

/// Run one SQL statement binding `at` and the athlete's user id, on
/// whichever engine the suite runs on.
async fn exec_at(resources: &ServerContext, sql: &'static str, at: Timestamp, athlete: &Athlete) {
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query(sql)
                .bind(at)
                .bind(athlete.user_id.to_string())
                .execute(sqlite.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(postgres) => {
            sqlx::query(sql)
                .bind(at)
                .bind(athlete.user_id.to_string())
                .execute(postgres.pool())
                .await
                .unwrap();
        }
    }
}

/// Age the athlete's last good sync to `at`: every cached row's `synced_at`
/// and the provider's fetch mark, as if both were written then. No repository
/// writes an old `synced_at`, so the fixture writes it in SQL.
async fn age_last_sync(resources: &ServerContext, athlete: &Athlete, at: Timestamp) {
    exec_at(
        resources,
        "UPDATE cached_activities SET synced_at = $1 WHERE user_id = $2",
        at,
        athlete,
    )
    .await;
    resources
        .common
        .repos
        .activity_cache
        .record_activity_fetch(athlete.user_id, &athlete.tenant, "sciotte", at)
        .await
        .unwrap();
}

/// Move the athlete's recorded sync failure back to `at`, as if its pause had
/// been running since then. A streak that began after `at` now begins there,
/// so the first failure is never later than the last.
async fn age_failure(resources: &ServerContext, athlete: &Athlete, at: Timestamp) {
    exec_at(
        resources,
        "UPDATE activity_fetch_failures SET failed_at = $1, \
         streak_started_at = CASE WHEN streak_started_at > $1 THEN $1 \
         ELSE streak_started_at END \
         WHERE CAST(user_id AS TEXT) = $2",
        at,
        athlete,
    )
    .await;
}

/// Move every stored route read of the athlete's that carries an expiry to a
/// minute ago, as if its recheck period had passed.
async fn expire_route_reads(resources: &ServerContext, athlete: &Athlete) {
    exec_at(
        resources,
        "UPDATE activity_route_tracks SET expires_at = $1 \
         WHERE user_id = $2 AND expires_at IS NOT NULL",
        Timestamp::now() - Elapsed::minutes(1),
        athlete,
    )
    .await;
}

async fn stored_route(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    id: &str,
) -> Option<StoredRouteTrack> {
    resources
        .common
        .repos
        .activity_route_tracks
        .get_route_track(&athlete.tenant, athlete.user_id, "sciotte", id)
        .await
        .unwrap()
}

async fn connection_status(resources: &ServerContext, athlete: &Athlete) -> ConnectionStatus {
    resources
        .common
        .repos
        .provider_connections
        .get_for_user(athlete.user_id, Some(athlete.tenant))
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.provider == "sciotte")
        .expect("the session-read connection exists")
        .status
}

/// First sync: two rides the service vouches for land on Home, and the
/// athlete's last good sync is then aged past the freshness bands.
async fn synced_then_stale(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    reader: &SessionReader,
) -> Timestamp {
    let body = home(resources, athlete).await;
    assert_eq!(body["stale"], true, "never synced: {body}");
    await_background(resources).await;
    assert_eq!(ids(&home(resources, athlete).await), ["r2", "r1"]);
    let reads = reader.list_reads();
    let last_good = Timestamp::now() - Elapsed::hours(5);
    age_last_sync(resources, athlete, last_good).await;
    assert_eq!(reader.list_reads(), reads);
    last_good
}

/// A synced athlete, stale again, whose next refresh the service fails with
/// `failing`: Home has recorded the failure and says so. Returns the last
/// good sync.
async fn synced_then_failed(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    reader: &SessionReader,
    failing: ListScript,
) -> Timestamp {
    let last_good = synced_then_stale(resources, athlete, reader).await;
    reader.play_list(failing);
    let reads = reader.list_reads();
    assert_eq!(home(resources, athlete).await["stale"], true);
    await_background(resources).await;
    assert_eq!(reader.list_reads(), reads + 1);
    last_good
}

fn two_rides() -> Vec<SessionActivity> {
    vec![
        read_ride("r2", Timestamp::now() - Elapsed::days(1)),
        read_ride("r1", Timestamp::now() - Elapsed::days(3)),
    ]
}

/// Two rides and the day's new one on top.
fn three_rides() -> Vec<SessionActivity> {
    let mut rides = two_rides();
    rides.insert(0, read_ride("r3", Timestamp::now() - Elapsed::hours(2)));
    rides
}

// ---------------------------------------------------------------------------
// The list: only an answer the service vouched for is a sync
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn a_list_the_service_vouches_for_lands_on_home_and_is_fresh() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-ok").await;

    let first = home(&resources, &athlete).await;
    assert_eq!(first["stale"], true, "{first}");
    assert!(first["sync_failure"].is_null(), "{first}");
    assert_eq!(first["activities"], json!([]));
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), 1);

    let body = home(&resources, &athlete).await;
    assert_eq!(body["stale"], false, "a vouched-for list is a sync: {body}");
    assert!(body["sync_failure"].is_null(), "{body}");
    assert_eq!(ids(&body), ["r2", "r1"]);
    assert_eq!(body["activities"][0]["provider"], "strava");
    assert!(instant(&body["as_of"]) > Timestamp::now() - Elapsed::minutes(1));
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), 1, "a fresh head reaches no service");
}

/// Home's refresh reads the recent head — a window from thirty days back to
/// now — and nothing else: no per-row detail pass inside the list read,
/// which multiplies the browser time a read holds on the session, and no
/// closing `before` that would leave the head unread.
#[tokio::test]
#[serial]
async fn homes_refresh_reads_the_recent_head_without_a_detail_pass() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-query").await;

    let asked_at = Timestamp::now();
    home(&resources, &athlete).await;
    await_background(&resources).await;

    let queries = reader.list_queries();
    assert_eq!(queries.len(), 1, "{queries:?}");
    let params: Vec<(String, String)> = serde_urlencoded::from_str(&queries[0]).unwrap();
    let param = |key: &str| {
        params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.clone())
    };
    let after = Timestamp::from_epoch_seconds(param("after").unwrap().parse().unwrap()).unwrap();
    assert!(
        (after - (asked_at - Elapsed::days(30))).num_minutes().abs() <= 2,
        "the head window opens thirty days back: {queries:?}"
    );
    assert!(
        param("before").is_none(),
        "the head window stays open: {queries:?}"
    );
    assert!(param("detail").is_none(), "no detail pass: {queries:?}");
}

#[tokio::test]
#[serial]
async fn an_empty_list_over_cached_rides_is_not_a_sync_and_is_paused_until_the_retry() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-empty").await;
    // The session read fails and answers `count: 0` as a success.
    let last_good =
        synced_then_failed(&resources, &athlete, &reader, ListScript::Rows(Vec::new())).await;

    let body = home(&resources, &athlete).await;
    assert!(failed_at(&body) > last_good, "{body}");
    assert_eq!(body["sync_failure"]["provider"], "strava", "{body}");
    assert!(
        same_instant(instant(&body["sync_failure"]["last_synced_at"]), last_good),
        "the failure names the last good sync: {body}"
    );
    assert!(
        same_instant(instant(&body["as_of"]), last_good),
        "as_of stays the last good sync: {body}"
    );
    assert_eq!(ids(&body), ["r2", "r1"], "the cached rides stay on Home");
    assert_eq!(
        body["stale"], false,
        "a service that just failed is left alone for its pause: {body}"
    );
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), 2, "the next load reaches no service");

    // The athlete retries once the service has recovered with the day's ride.
    reader.play_list(ListScript::Rows(three_rides()));
    let retried = home_retry(&resources, &athlete).await;
    assert_eq!(
        retried["stale"], true,
        "a retry refreshes at once: {retried}"
    );
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), 3);
    let body = home(&resources, &athlete).await;
    assert_eq!(body["stale"], false, "{body}");
    assert!(
        body["sync_failure"].is_null(),
        "a good sync supersedes the failure: {body}"
    );
    assert_eq!(ids(&body), ["r3", "r2", "r1"]);
}

#[tokio::test]
#[serial]
async fn an_empty_list_over_an_empty_window_is_an_honest_zero() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(Vec::new())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-zero").await;

    home(&resources, &athlete).await;
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), 1);
    let body = home(&resources, &athlete).await;
    assert_eq!(
        body["stale"], false,
        "nothing cached, nothing to contradict: {body}"
    );
    assert!(body["sync_failure"].is_null(), "{body}");
    assert_eq!(body["activities"], json!([]));
}

/// The athlete's only ride of the month, synced, then stale: a Home load and
/// a retry are what the next three tests drive the service's answers through.
async fn synced_one_ride_then_stale(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    reader: &SessionReader,
) {
    home(resources, athlete).await;
    await_background(resources).await;
    assert_eq!(ids(&home(resources, athlete).await), ["solo"]);
    age_last_sync(resources, athlete, Timestamp::now() - Elapsed::hours(5)).await;
    reader.play_list(ListScript::Rows(Vec::new()));
}

/// One list read the athlete's retry asks for, and what Home says
/// after it.
async fn after_a_retry(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    reader: &SessionReader,
) -> Value {
    let reads = reader.list_reads();
    home_retry(resources, athlete).await;
    await_background(resources).await;
    assert_eq!(reader.list_reads(), reads + 1, "the retry read the list");
    home(resources, athlete).await
}

/// How many records the activity store holds of the mirror for `athlete`.
async fn store_held(resources: &ServerContext, athlete: &Athlete) -> u64 {
    resources
        .common
        .live_activities
        .held(athlete.user_id, athlete.tenant, "sciotte")
        .await
        .unwrap()
}

async fn cached_solo_ride(resources: &ServerContext, athlete: &Athlete) -> Option<Activity> {
    resources
        .common
        .repos
        .activity_cache
        .get_cached_activity(athlete.user_id, &athlete.tenant, "sciotte", "solo")
        .await
        .unwrap()
}

/// An athlete who deleted the only ride of the month on Strava has no delete
/// signal on the mirror: the service just answers an empty list, which the
/// cache contradicts. Answered the same way three times across more than an
/// hour, the empty list is believed — the ride is evicted and Home stops
/// saying the sync failed — instead of failing for up to thirty days.
#[tokio::test]
#[serial]
async fn an_empty_list_answered_three_times_across_an_hour_is_believed_and_evicts_the_ride() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(vec![read_ride(
        "solo",
        Timestamp::now() - Elapsed::days(3),
    )]))
    .await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-deleted").await;
    synced_one_ride_then_stale(&resources, &athlete, &reader).await;

    let first = after_a_retry(&resources, &athlete, &reader).await;
    assert_eq!(first["sync_failure"]["provider"], "strava", "{first}");
    assert_eq!(ids(&first), ["solo"], "one empty answer is not believed");
    // The first empty answer was two hours ago.
    age_failure(&resources, &athlete, Timestamp::now() - Elapsed::hours(2)).await;

    let second = after_a_retry(&resources, &athlete, &reader).await;
    assert!(second["sync_failure"].is_object(), "{second}");
    assert_eq!(ids(&second), ["solo"], "two empty answers are not believed");
    assert!(cached_solo_ride(&resources, &athlete).await.is_some());
    assert_eq!(
        store_held(&resources, &athlete).await,
        1,
        "the store keeps the ride"
    );

    let third = after_a_retry(&resources, &athlete, &reader).await;
    assert!(
        third["sync_failure"].is_null(),
        "the third empty answer, an hour after the first, is a sync: {third}"
    );
    assert_eq!(third["activities"], json!([]), "{third}");
    assert_eq!(third["stale"], false, "{third}");
    assert!(instant(&third["as_of"]) > Timestamp::now() - Elapsed::minutes(1));
    assert!(
        cached_solo_ride(&resources, &athlete).await.is_none(),
        "the deleted ride is evicted from the cache"
    );
    assert_eq!(
        store_held(&resources, &athlete).await,
        0,
        "the activity store's record of the ride goes with its cached row"
    );
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), 4, "a believed empty list is fresh");
}

/// Three empty answers inside the hour are the burst a failing service
/// produces, not a deletion: the ride stays and Home keeps saying the sync
/// failed.
#[tokio::test]
#[serial]
async fn three_empty_answers_inside_the_hour_stay_a_failed_sync() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(vec![read_ride(
        "solo",
        Timestamp::now() - Elapsed::days(3),
    )]))
    .await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-burst").await;
    synced_one_ride_then_stale(&resources, &athlete, &reader).await;

    for _ in 0..3 {
        after_a_retry(&resources, &athlete, &reader).await;
    }
    let body = home(&resources, &athlete).await;
    assert!(body["sync_failure"].is_object(), "{body}");
    assert_eq!(ids(&body), ["solo"], "{body}");
    assert!(cached_solo_ride(&resources, &athlete).await.is_some());
}

/// An empty answer after a different failure starts its own run: two failed
/// reads and one empty answer across two hours are not three empty answers.
#[tokio::test]
#[serial]
async fn an_empty_answer_after_failed_reads_starts_its_own_run() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(vec![read_ride(
        "solo",
        Timestamp::now() - Elapsed::days(3),
    )]))
    .await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-mixed").await;
    synced_one_ride_then_stale(&resources, &athlete, &reader).await;

    reader.play_list(ListScript::Fails);
    after_a_retry(&resources, &athlete, &reader).await;
    age_failure(&resources, &athlete, Timestamp::now() - Elapsed::hours(2)).await;
    after_a_retry(&resources, &athlete, &reader).await;
    reader.play_list(ListScript::Rows(Vec::new()));
    let body = after_a_retry(&resources, &athlete, &reader).await;
    assert!(body["sync_failure"].is_object(), "{body}");
    assert_eq!(ids(&body), ["solo"], "{body}");
    assert!(cached_solo_ride(&resources, &athlete).await.is_some());
}

#[tokio::test]
#[serial]
async fn a_failed_list_is_not_a_sync_and_home_says_when_it_failed() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-fails").await;
    let before = Timestamp::now();
    let last_good = synced_then_failed(&resources, &athlete, &reader, ListScript::Fails).await;

    let body = home(&resources, &athlete).await;
    let failed = failed_at(&body);
    assert!(before <= failed && failed <= Timestamp::now(), "{body}");
    assert!(same_instant(instant(&body["as_of"]), last_good));
    assert_eq!(ids(&body), ["r2", "r1"]);
}

#[tokio::test]
#[serial]
async fn a_list_missing_its_head_is_not_a_sync() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-headless").await;
    let last_good = synced_then_failed(
        &resources,
        &athlete,
        &reader,
        ListScript::Incomplete(three_rides()),
    )
    .await;

    let body = home(&resources, &athlete).await;
    assert!(failed_at(&body) > last_good, "{body}");
    assert_eq!(
        ids(&body),
        ["r2", "r1"],
        "a capture missing its head is not written through"
    );
}

#[tokio::test]
#[serial]
async fn a_list_whose_count_disagrees_with_its_rows_is_not_a_sync() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-truncated").await;
    let last_good = synced_then_failed(
        &resources,
        &athlete,
        &reader,
        ListScript::Truncated(vec![read_ride("r3", Timestamp::now() - Elapsed::hours(2))]),
    )
    .await;

    let body = home(&resources, &athlete).await;
    assert!(failed_at(&body) > last_good, "{body}");
    assert_eq!(ids(&body), ["r2", "r1"]);
}

// ---------------------------------------------------------------------------
// A failing service: paused, a longer pause each time, and the retry
// ---------------------------------------------------------------------------

/// Every Home load, each of its follow-ups and every stale-head turn used to
/// read a failing service again. The pause after a failure grows with the
/// failures in a row, and a load inside it reads nothing.
#[tokio::test]
#[serial]
async fn a_failing_service_is_paused_longer_after_each_failure() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-backoff").await;
    synced_then_failed(&resources, &athlete, &reader, ListScript::Fails).await;
    let reads = reader.list_reads();

    // First failure: two minutes.
    age_failure(
        &resources,
        &athlete,
        Timestamp::now() - Elapsed::seconds(90),
    )
    .await;
    assert_eq!(home(&resources, &athlete).await["stale"], false);
    age_failure(&resources, &athlete, Timestamp::now() - Elapsed::minutes(3)).await;
    assert_eq!(home(&resources, &athlete).await["stale"], true);
    await_background(&resources).await;
    assert_eq!(
        reader.list_reads(),
        reads + 1,
        "read again once the pause is over"
    );

    // Second failure in a row: five minutes.
    age_failure(&resources, &athlete, Timestamp::now() - Elapsed::minutes(3)).await;
    let body = home(&resources, &athlete).await;
    assert_eq!(body["stale"], false, "the second pause is longer: {body}");
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), reads + 1);
    age_failure(&resources, &athlete, Timestamp::now() - Elapsed::minutes(6)).await;
    assert_eq!(home(&resources, &athlete).await["stale"], true);
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), reads + 2);
}

/// A chat turn — or the webhook, or a coach's group read — that fails to read
/// the head while Home's last sync is still fresh leaves Home saying the sync
/// failed. That provider is refreshed once the pause is over, and the
/// athlete's retry refreshes it at once, instead of the retry doing nothing
/// until the four-hour freshness band runs out.
#[tokio::test]
#[serial]
async fn a_failure_while_the_head_is_fresh_is_refreshed_and_the_retry_works() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-fresh-fail").await;
    home(&resources, &athlete).await;
    await_background(&resources).await;
    // Synced ten minutes ago: well inside the freshness bands.
    age_last_sync(
        &resources,
        &athlete,
        Timestamp::now() - Elapsed::minutes(10),
    )
    .await;

    reader.play_list(ListScript::Fails);
    let turn = chat_activities(&resources, &athlete, Timestamp::now() - Elapsed::days(7)).await;
    assert_eq!(
        ids(&turn),
        ["r2", "r1"],
        "the coach is served the cached rides: {turn}"
    );
    let reads = reader.list_reads();

    let body = home(&resources, &athlete).await;
    assert!(
        body["sync_failure"].is_object(),
        "Home says the chat's sync failed: {body}"
    );
    assert_eq!(body["stale"], false, "paused: {body}");
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), reads);

    // Once the pause is over the fresh head is refreshed all the same.
    age_failure(&resources, &athlete, Timestamp::now() - Elapsed::minutes(3)).await;
    assert_eq!(home(&resources, &athlete).await["stale"], true);
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), reads + 1);

    // Inside the new pause, the athlete's retry reaches the recovered service.
    reader.play_list(ListScript::Rows(three_rides()));
    assert_eq!(home(&resources, &athlete).await["stale"], false);
    assert_eq!(home_retry(&resources, &athlete).await["stale"], true);
    await_background(&resources).await;
    let body = home(&resources, &athlete).await;
    assert!(body["sync_failure"].is_null(), "{body}");
    assert_eq!(ids(&body), ["r3", "r2", "r1"]);
}

// ---------------------------------------------------------------------------
// Who failed, and reads that do not cover the head
// ---------------------------------------------------------------------------

/// A healthy Garmin that synced a minute ago does not stand in for the
/// Strava refresh that failed: the failure names Strava and Strava's own last
/// good sync, while `as_of` is Garmin's.
#[tokio::test]
#[serial]
async fn the_failure_names_its_provider_and_that_providers_last_good_sync() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-two").await;
    let last_good = synced_then_failed(&resources, &athlete, &reader, ListScript::Fails).await;

    let repos = &resources.common.repos;
    repos
        .provider_connections
        .register_connection(
            athlete.user_id,
            athlete.tenant,
            "sciotte_garmin",
            &ConnectionType::Manual,
            None,
        )
        .await
        .unwrap();
    let swim = ActivityBuilder::new(
        "g1",
        "Natation",
        SportType::Swim,
        Timestamp::now() - Elapsed::hours(3),
        1_800,
        "garmin",
    )
    .build();
    repos
        .activity_cache
        .upsert_activities(athlete.user_id, &athlete.tenant, "sciotte_garmin", &[swim])
        .await
        .unwrap();
    let garmin_synced = Timestamp::now();
    repos
        .activity_cache
        .record_activity_fetch(
            athlete.user_id,
            &athlete.tenant,
            "sciotte_garmin",
            garmin_synced,
        )
        .await
        .unwrap();

    let body = home(&resources, &athlete).await;
    assert!(
        same_instant(instant(&body["as_of"]), garmin_synced),
        "{body}"
    );
    assert_eq!(body["sync_failure"]["provider"], "strava", "{body}");
    assert_eq!(body["sync_failure"]["provider_name"], "Strava", "{body}");
    assert!(
        same_instant(instant(&body["sync_failure"]["last_synced_at"]), last_good),
        "Strava's rows are as old as Strava's last good sync: {body}"
    );
}

/// A failed TrainingPeaks refresh is named by the brand the athlete reads,
/// never by its slug: the only descriptor naming it is its mirror backend's,
/// and the slug `trainingpeaks` reached the page as "trainingpeaks · …".
#[tokio::test]
#[serial]
async fn a_failed_trainingpeaks_refresh_is_named_by_its_brand() {
    let (url, _reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let email = format!("sync-tp-{}@example.com", Uuid::new_v4());
    let (user_id, user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let athlete = Athlete {
        user_id,
        tenant,
        token: common::generate_test_token(&resources, &user).await,
    };
    let repos = &resources.common.repos;
    repos
        .provider_connections
        .register_connection(
            user_id,
            tenant,
            "sciotte_trainingpeaks",
            &ConnectionType::Manual,
            None,
        )
        .await
        .unwrap();
    let failed = Timestamp::now() - Elapsed::minutes(5);
    repos
        .activity_cache
        .record_activity_fetch_failure(
            user_id,
            &tenant,
            "sciotte_trainingpeaks",
            &ActivityFetchFailureRecord {
                failed_at: failed,
                failure: ActivityFetchFailure::FetchError,
                consecutive: 1,
                streak: 1,
                streak_started_at: failed,
            },
        )
        .await
        .unwrap();

    let body = home(&resources, &athlete).await;
    await_background(&resources).await;
    assert_eq!(body["sync_failure"]["provider"], "trainingpeaks", "{body}");
    assert_eq!(
        body["sync_failure"]["provider_name"], "TrainingPeaks",
        "{body}"
    );
}

/// A read of a closed window — a backfill of past weeks — lands its rows
/// without moving the head's freshness: Home still says the last refresh
/// failed, still dates the rows from the last good sync, and the head stays
/// due, instead of reading as synced for four hours while today's ride is
/// missing.
#[tokio::test]
#[serial]
async fn a_closed_window_read_moves_no_freshness_and_leaves_the_failure_standing() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-season").await;
    let last_good = synced_then_failed(&resources, &athlete, &reader, ListScript::Fails).await;
    let failed = failed_at(&home(&resources, &athlete).await);

    // A closed window inside the cache's retention, so the rows it lands are
    // kept: the weeks from sixty to forty days back.
    let season_start = Timestamp::now() - Elapsed::days(60);
    let season_end = Timestamp::now() - Elapsed::days(40);
    reader.play_list(ListScript::Rows(vec![
        read_ride("s2", Timestamp::now() - Elapsed::days(45)),
        read_ride("s1", Timestamp::now() - Elapsed::days(55)),
    ]));
    let runtime: Arc<dyn ToolRuntime> = resources.clone();
    let season = fetch_provider_head(
        &runtime,
        "sciotte",
        athlete.user_id,
        &athlete.tenant.to_string(),
        &ActivityQueryParams {
            after: Some(season_start.epoch_seconds()),
            before: Some(season_end.epoch_seconds()),
            limit: Some(200),
            offset: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(season.len(), 2);
    let cached = resources
        .common
        .repos
        .activity_cache
        .get_cached_activities(
            athlete.user_id,
            &athlete.tenant,
            Some("sciotte"),
            season_start,
            season_end,
            10,
        )
        .await
        .unwrap();
    assert_eq!(cached.len(), 2, "the season's rides are stored");

    let body = home(&resources, &athlete).await;
    assert!(same_instant(failed_at(&body), failed), "{body}");
    assert!(
        same_instant(instant(&body["as_of"]), last_good),
        "the season's rows are not a sync of today: {body}"
    );
}

/// An empty later page is the end of the list, not a failed sync: it is
/// neither recorded against the provider nor answered with the first page
/// again, and a later page served from the cache after a failed read is that
/// page.
#[tokio::test]
#[serial]
async fn an_empty_later_page_is_the_end_of_the_list_and_a_cached_page_is_that_page() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-page").await;
    home(&resources, &athlete).await;
    await_background(&resources).await;
    let runtime: Arc<dyn ToolRuntime> = resources.clone();
    let tenant = athlete.tenant.to_string();
    let second_page = ActivityQueryParams {
        after: Some((Timestamp::now() - Elapsed::days(30)).epoch_seconds()),
        before: None,
        limit: Some(1),
        offset: Some(1),
    };

    reader.play_list(ListScript::Rows(Vec::new()));
    let page = fetch_provider_head(&runtime, "sciotte", athlete.user_id, &tenant, &second_page)
        .await
        .unwrap();
    assert!(page.is_empty());
    assert!(home(&resources, &athlete).await["sync_failure"].is_null());

    reader.play_list(ListScript::Fails);
    let served =
        fetch_provider_activities(&runtime, "sciotte", athlete.user_id, &tenant, &second_page)
            .await
            .unwrap();
    let served: Vec<&str> = served.iter().map(Activity::id).collect();
    assert_eq!(
        served,
        ["r1"],
        "the cached second page, never the first again"
    );
    assert!(
        home(&resources, &athlete).await["sync_failure"].is_null(),
        "a later page says nothing about the head"
    );
}

// ---------------------------------------------------------------------------
// The chat's own read of the list
// ---------------------------------------------------------------------------

/// The coach asks "what did I do this week" while the service's page dies and
/// it answers `count: 0` as a success. The coach is served the week's cached
/// rides with a caveat, never "no activities"; the failure is recorded for
/// Home; and the false empty is never kept for the next ask.
#[tokio::test]
#[serial]
async fn a_chat_read_answered_empty_over_cached_rides_serves_them_and_records_the_failure() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-chat").await;
    home(&resources, &athlete).await;
    await_background(&resources).await;

    reader.play_list(ListScript::Rows(Vec::new()));
    let week = Timestamp::now() - Elapsed::days(7);
    let turn = chat_activities(&resources, &athlete, week).await;
    assert_eq!(ids(&turn), ["r2", "r1"], "{turn}");
    let caveat = turn["provider_unavailable"]["note"]
        .as_str()
        .unwrap_or_default();
    assert!(
        caveat.contains("may be missing"),
        "the coach is told the newest sessions may be missing: {turn}"
    );
    assert!(home(&resources, &athlete).await["sync_failure"].is_object());

    let reads = reader.list_reads();
    let again = chat_activities(&resources, &athlete, week).await;
    assert_eq!(
        reader.list_reads(),
        reads + 1,
        "the empty answer was not cached"
    );
    assert_eq!(ids(&again), ["r2", "r1"]);
}

// ---------------------------------------------------------------------------
// Reads that never answer: every bound gives up and says so
// ---------------------------------------------------------------------------

/// A refresh stuck on a service that never answers is given up at its bound,
/// recorded as a failed sync — Home says so — and frees its slot, so the
/// athlete's retry starts another read.
#[tokio::test]
#[serial]
async fn a_list_refresh_that_never_answers_is_recorded_failed_when_it_times_out() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(
        &url,
        ServerTimeouts {
            revalidation_timeout_secs: Some(1),
            ..ServerTimeouts::default()
        },
    )
    .await;
    let athlete = athlete_on_the_mirror(&resources, "sync-hang").await;
    let last_good = synced_then_stale(&resources, &athlete, &reader).await;

    reader.play_list(ListScript::Hangs);
    assert_eq!(home(&resources, &athlete).await["stale"], true);
    await_background(&resources).await;
    let body = home(&resources, &athlete).await;
    assert!(failed_at(&body) > last_good, "{body}");
    assert_eq!(body["stale"], false, "{body}");

    let reads = reader.list_reads();
    assert_eq!(home_retry(&resources, &athlete).await["stale"], true);
    await_background(&resources).await;
    assert_eq!(reader.list_reads(), reads + 1, "the slot was released");
}

/// A refresh cut off after its sync had already landed — the read wrote its
/// rows and its mark, and the bound fired before it returned — reports the
/// sync that worked, never a failure recorded after it.
#[tokio::test]
#[serial]
async fn a_refresh_that_timed_out_after_its_sync_landed_is_not_recorded_failed() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(
        &url,
        ServerTimeouts {
            revalidation_timeout_secs: Some(1),
            ..ServerTimeouts::default()
        },
    )
    .await;
    let athlete = athlete_on_the_mirror(&resources, "sync-late").await;
    synced_then_stale(&resources, &athlete, &reader).await;

    reader.play_list(ListScript::Hangs);
    let reads = reader.list_reads();
    home(&resources, &athlete).await;
    reader.await_list_reads(reads + 1).await;
    resources
        .common
        .repos
        .activity_cache
        .record_activity_fetch(
            athlete.user_id,
            &athlete.tenant,
            "sciotte",
            Timestamp::now(),
        )
        .await
        .unwrap();
    await_background(&resources).await;

    let body = home(&resources, &athlete).await;
    assert!(body["sync_failure"].is_null(), "{body}");
    assert_eq!(body["stale"], false, "{body}");
}

/// The nightly sweep's fetch that never answers is dropped at the sweep's
/// bound and recorded, so the athlete's Home opens on "sync failed" rather
/// than on rows that silently missed their sync.
#[tokio::test]
#[serial]
async fn a_sweep_fetch_dropped_at_its_bound_is_recorded_failed() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-sweep").await;
    let last_good = synced_then_stale(&resources, &athlete, &reader).await;

    reader.play_list(ListScript::Hangs);
    let runtime: Arc<dyn ToolRuntime> = resources.clone();
    let report = refresh_captures(
        &runtime,
        SweepBudget {
            per_connection: StdDuration::from_secs(1),
            ..SweepBudget::default()
        },
        SweepSelection::default(),
    )
    .await
    .unwrap();
    assert!(
        report
            .connections
            .iter()
            .any(|c| matches!(c.outcome, RefreshOutcome::Failed { .. })),
        "{report:?}"
    );

    let body = home(&resources, &athlete).await;
    assert!(failed_at(&body) > last_good, "{body}");
}

/// A flagged signed-in session whose retried read answers nothing over cached
/// rides stays flagged: the page that should have held the list died, which
/// says nothing about whether the session is alive. A retry the service
/// vouches for re-arms it.
#[tokio::test]
#[serial]
async fn an_empty_answer_over_cached_rides_does_not_rearm_a_flagged_session() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-flagged").await;
    synced_then_stale(&resources, &athlete, &reader).await;
    let flag = || async {
        resources
            .common
            .repos
            .provider_connections
            .mark_needs_reauth(
                athlete.user_id,
                athlete.tenant,
                "sciotte",
                Some("session_expired"),
                Timestamp::now(),
            )
            .await
            .unwrap();
        exec_at(
            &resources,
            "UPDATE provider_connections SET status_changed_at = $1, reauth_retry_at = NULL \
             WHERE user_id = $2",
            Timestamp::now() - Elapsed::days(1),
            &athlete,
        )
        .await;
    };

    flag().await;
    reader.play_list(ListScript::Rows(Vec::new()));
    let reads = reader.list_reads();
    home(&resources, &athlete).await;
    await_background(&resources).await;
    assert_eq!(
        reader.list_reads(),
        reads + 1,
        "the flagged session was retried"
    );
    assert_eq!(
        connection_status(&resources, &athlete).await,
        ConnectionStatus::NeedsReauth
    );

    flag().await;
    reader.play_list(ListScript::Rows(three_rides()));
    home_retry(&resources, &athlete).await;
    await_background(&resources).await;
    assert_eq!(
        connection_status(&resources, &athlete).await,
        ConnectionStatus::Active
    );
}

// ---------------------------------------------------------------------------
// The route: only a route without coordinates is no GPS
// ---------------------------------------------------------------------------

/// An athlete with the two rides synced, and the service scripted to answer
/// their detail reads with `detail`.
async fn synced_for_routes(
    label: &str,
    detail: DetailScript,
    timeouts: ServerTimeouts,
) -> (Arc<ServerContext>, Athlete, Arc<SessionReader>) {
    synced_rides_for_routes(label, two_rides(), detail, timeouts).await
}

/// [`synced_for_routes`] over `rides`.
async fn synced_rides_for_routes(
    label: &str,
    rides: Vec<SessionActivity>,
    detail: DetailScript,
    timeouts: ServerTimeouts,
) -> (Arc<ServerContext>, Athlete, Arc<SessionReader>) {
    let (url, reader) = spawn_session_reader(ListScript::Rows(rides)).await;
    let resources = server_at(&url, timeouts).await;
    let athlete = athlete_on_the_mirror(&resources, label).await;
    home(&resources, &athlete).await;
    await_background(&resources).await;
    reader.play_detail(detail);
    (resources, athlete, reader)
}

#[tokio::test]
#[serial]
async fn a_detail_with_a_route_draws_the_map_and_is_stored() {
    let (resources, athlete, reader) = synced_for_routes(
        "route-drawn",
        DetailScript::Route,
        ServerTimeouts::default(),
    )
    .await;

    let body = route(&resources, &athlete, "r2").await;
    assert!(body["reason"].is_null(), "{body}");
    let points = body["route"]["coordinates"].as_array().unwrap();
    assert!(points.len() > 2, "{body}");
    assert_eq!(body["route"]["source_tool"], "strava");
    assert_eq!(reader.detail_reads(), 1);
    assert!(matches!(
        stored_route(&resources, &athlete, "r2").await,
        Some(StoredRouteTrack::Drawn { ref source, .. }) if source == "streams"
    ));

    assert_eq!(route(&resources, &athlete, "r2").await, body);
    assert_eq!(reader.detail_reads(), 1, "a drawn route is read once");
    assert!(has_gps(&home(&resources, &athlete).await, "r2"));
}

/// The service leaves `route` out when no read settled the page's route; the
/// platform answers that `unavailable` and reads it again, never `no_gps`.
#[tokio::test]
#[serial]
async fn a_detail_without_a_route_is_unavailable_never_no_gps_and_is_read_again() {
    let (resources, athlete, reader) = synced_for_routes(
        "route-missing",
        DetailScript::NoRoute,
        ServerTimeouts::default(),
    )
    .await;

    let before = Timestamp::now();
    let body = route(&resources, &athlete, "r2").await;
    assert_eq!(body, json!({ "route": null, "reason": "unavailable" }));
    assert_eq!(reader.detail_reads(), 1);
    let Some(StoredRouteTrack::Unavailable {
        reason,
        expires_at: Some(expires_at),
        ..
    }) = stored_route(&resources, &athlete, "r2").await
    else {
        panic!("an unread route is stored with an expiry");
    };
    assert_eq!(reason, "unavailable");
    let recheck = Elapsed::minutes(UNREAD_ROUTE_RECHECK_MINUTES);
    assert!(before + recheck <= expires_at && expires_at <= Timestamp::now() + recheck);
    assert!(
        has_gps(&home(&resources, &athlete).await, "r2"),
        "a read that settled nothing never says the ride has no GPS"
    );

    // Asked again at once without a retry: the stored answer, no service.
    assert_eq!(route(&resources, &athlete, "r2").await, body);
    assert_eq!(reader.detail_reads(), 1);

    // Once it expires the route is read again, and this time it draws.
    reader.play_detail(DetailScript::Route);
    expire_route_reads(&resources, &athlete).await;
    let body = route(&resources, &athlete, "r2").await;
    assert_eq!(reader.detail_reads(), 2);
    assert!(
        body["route"]["coordinates"].as_array().unwrap().len() > 2,
        "{body}"
    );
}

/// The map's retry reaches the service at once, past the stored
/// `unavailable`, and draws the route the recovered service reads.
#[tokio::test]
#[serial]
async fn a_retry_of_an_unavailable_route_reaches_the_service_again() {
    let (resources, athlete, reader) = synced_for_routes(
        "route-retry",
        DetailScript::Fails,
        ServerTimeouts::default(),
    )
    .await;

    let body = route(&resources, &athlete, "r2").await;
    assert_eq!(body, json!({ "route": null, "reason": "unavailable" }));
    let reads = reader.detail_reads();

    reader.play_detail(DetailScript::Route);
    let retried = route_retry(&resources, &athlete, "r2").await;
    assert_eq!(
        reader.detail_reads(),
        reads + 1,
        "the retry reached the service"
    );
    assert!(
        retried["route"]["coordinates"].as_array().unwrap().len() > 2,
        "{retried}"
    );
    assert!(matches!(
        stored_route(&resources, &athlete, "r2").await,
        Some(StoredRouteTrack::Drawn { .. })
    ));
}

#[tokio::test]
#[serial]
async fn a_failed_detail_read_is_unavailable_not_an_error() {
    let (resources, athlete, reader) = synced_for_routes(
        "route-fails",
        DetailScript::Fails,
        ServerTimeouts::default(),
    )
    .await;

    let body = route(&resources, &athlete, "r2").await;
    assert_eq!(body, json!({ "route": null, "reason": "unavailable" }));
    assert!(reader.detail_reads() >= 1);
    assert!(has_gps(&home(&resources, &athlete).await, "r2"));
    assert!(matches!(
        stored_route(&resources, &athlete, "r2").await,
        Some(StoredRouteTrack::Unavailable { ref reason, expires_at: Some(_), .. })
            if reason == "unavailable"
    ));
}

/// The contract with the service for "read the page, the ride recorded no
/// GPS": a `route` holding no coordinates, exactly as the service's own
/// serializer writes an empty `RouteTrack`. It settles `no_gps` for good.
#[tokio::test]
#[serial]
async fn an_indoor_ride_as_sciotte_serializes_it_settles_no_gps_and_is_never_read_again() {
    let wire = serde_json::to_value(read_route(Vec::new())).unwrap();
    assert_eq!(
        wire,
        json!({ "coordinates": [] }),
        "the service's no-GPS answer"
    );
    let (resources, athlete, reader) = synced_for_routes(
        "route-no-gps",
        DetailScript::EmptyRoute,
        ServerTimeouts::default(),
    )
    .await;

    let body = route(&resources, &athlete, "r2").await;
    assert_eq!(body, json!({ "route": null, "reason": "no_gps" }));
    assert_eq!(reader.detail_reads(), 1);
    assert!(matches!(
        stored_route(&resources, &athlete, "r2").await,
        Some(StoredRouteTrack::Unavailable { ref reason, expires_at: None, .. })
            if reason == "no_gps"
    ));
    assert!(
        !has_gps(&home(&resources, &athlete).await, "r2"),
        "a route read that found no coordinates settles has_gps"
    );
    expire_route_reads(&resources, &athlete).await;
    assert_eq!(route(&resources, &athlete, "r2").await, body);
    assert_eq!(route_retry(&resources, &athlete, "r2").await, body);
    assert_eq!(
        reader.detail_reads(),
        1,
        "a settled no_gps is never read again, not even on a retry"
    );
}

// ---------------------------------------------------------------------------
// The route read's bounds
// ---------------------------------------------------------------------------

/// A detail read slower than the request's bound answers `pending` — not
/// `unavailable`, which only a finished read says — and stores nothing then;
/// the read keeps going, stores what the service says, and the next request
/// draws it without reading again.
#[tokio::test]
#[serial]
async fn a_route_read_past_its_answer_bound_stores_what_the_service_says_later() {
    let (resources, athlete, reader) = synced_for_routes(
        "route-slow",
        DetailScript::SlowRoute(2_000),
        ServerTimeouts {
            home_route_answer_secs: Some(1),
            ..ServerTimeouts::default()
        },
    )
    .await;

    let started = Instant::now();
    let body = route(&resources, &athlete, "r2").await;
    assert!(
        started.elapsed() < StdDuration::from_millis(1_900),
        "answered at its bound"
    );
    assert_eq!(
        body,
        pending_within(ROUTE_PROVIDER_READ_TIMEOUT_SECS),
        "its own read is running, nothing ahead of it"
    );
    assert!(
        stored_route(&resources, &athlete, "r2").await.is_none(),
        "a read still running is not a failed one"
    );

    await_background(&resources).await;
    assert!(matches!(
        stored_route(&resources, &athlete, "r2").await,
        Some(StoredRouteTrack::Drawn { .. })
    ));
    let body = route(&resources, &athlete, "r2").await;
    assert!(body["route"].is_object(), "{body}");
    assert_eq!(reader.detail_reads(), 1, "one read between them");
}

/// Two route requests at once for one athlete take turns at the service. The
/// one queued behind a slow read answers `pending` at its bound without
/// reading or storing anything, and the slow read is never cut short: it
/// lands, and the service is only ever asked one read at a time.
#[tokio::test]
#[serial]
async fn a_route_read_queued_behind_a_slow_one_answers_pending_and_stores_nothing() {
    let (resources, athlete, reader) = synced_for_routes(
        "route-queued",
        DetailScript::SlowRoute(2_000),
        ServerTimeouts {
            home_route_answer_secs: Some(1),
            ..ServerTimeouts::default()
        },
    )
    .await;

    let mut answers = join_all([
        route(&resources, &athlete, "r2"),
        route(&resources, &athlete, "r1"),
    ])
    .await;
    // One read runs; the other waits behind it, so it can take the running
    // read's bound and its own.
    answers.sort_by_key(|body| body["settles_within_secs"].as_u64());
    assert_eq!(
        answers,
        vec![
            pending_within(ROUTE_PROVIDER_READ_TIMEOUT_SECS),
            pending_within(2 * ROUTE_PROVIDER_READ_TIMEOUT_SECS),
        ]
    );
    await_background(&resources).await;
    assert_eq!(reader.detail_reads(), 1, "the queued request never read");
    let stored = [
        stored_route(&resources, &athlete, "r2").await,
        stored_route(&resources, &athlete, "r1").await,
    ];
    assert_eq!(
        stored.iter().flatten().count(),
        1,
        "the read that ran is stored, the one that never ran is not"
    );
    assert!(
        stored
            .iter()
            .flatten()
            .all(|s| matches!(s, StoredRouteTrack::Drawn { .. })),
        "the slow read landed a route, not a failure"
    );
}

/// A detail read that never answers is given up at the provider bound and
/// stored `unavailable`; the request itself answered `pending` at its own
/// bound, and the next one is answered `unavailable` from the store.
#[tokio::test]
#[serial]
async fn a_detail_read_that_never_answers_is_given_up_and_stored_unavailable() {
    let (resources, athlete, _reader) = synced_for_routes(
        "route-hang",
        DetailScript::Hangs,
        ServerTimeouts {
            home_route_answer_secs: Some(1),
            home_route_provider_read_secs: Some(2),
            ..ServerTimeouts::default()
        },
    )
    .await;

    let started = Instant::now();
    let body = route(&resources, &athlete, "r2").await;
    assert!(started.elapsed() < StdDuration::from_millis(1_900));
    assert_eq!(
        body,
        pending_within(2),
        "bounded by the provider read bound"
    );
    assert!(stored_route(&resources, &athlete, "r2").await.is_none());

    await_background(&resources).await;
    assert!(matches!(
        stored_route(&resources, &athlete, "r2").await,
        Some(StoredRouteTrack::Unavailable { ref reason, expires_at: Some(_), .. })
            if reason == "unavailable"
    ));
    assert_eq!(
        route(&resources, &athlete, "r2").await,
        json!({ "route": null, "reason": "unavailable" }),
        "the read that gave up has finished: now it is unavailable"
    );
    assert!(has_gps(&home(&resources, &athlete).await, "r2"));
}

// ---------------------------------------------------------------------------
// A first Home visit: five route reads at once (carnet#673)
// ---------------------------------------------------------------------------

/// The route reads a first Home visit over [`five_rides`] makes, the oldest
/// ride's (`f1`) reaching the server first and the newest's last, each a tenth
/// of [`ROUTE_TURN_GATHER_MS`] after the one before — the worst order the
/// network can deliver a page's burst in, every read still inside the window
/// the burst is gathered over. A fixed 35 ms step put the newest read 60 ms
/// from the window's end, which a loaded CI runner overshot and handed the
/// turn to `f4` (canot 0.8.1 bump, 2026-10-15). Answers are returned newest
/// first.
async fn a_first_visits_route_reads(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
) -> Vec<(String, Value)> {
    let reads = (1..=5).map(|n| async move {
        sleep(StdDuration::from_millis(
            ROUTE_TURN_GATHER_MS / 10 * (n - 1),
        ))
        .await;
        let id = format!("f{n}");
        let body = route_in_burst(resources, athlete, &id).await;
        (id, body)
    });
    let mut answers = join_all(reads).await;
    answers.reverse();
    answers
}

/// On 2026-09-30 the newest ride's map was read third of five. The turn now
/// goes to the newest ride waiting, and a request that finds it free lets its
/// page's burst queue first, so the big map is read first even when its
/// request arrived last — and still one read at a time.
#[tokio::test]
#[serial]
async fn the_newest_rides_route_is_read_first_whatever_order_the_page_asked_in() {
    let (resources, athlete, reader) = synced_rides_for_routes(
        "route-order",
        five_rides(),
        DetailScript::SlowRoute(150),
        ServerTimeouts::default(),
    )
    .await;
    assert_eq!(
        ids(&home(&resources, &athlete).await),
        ["f5", "f4", "f3", "f2", "f1"],
        "the page lists the five rides newest first"
    );

    let answers = a_first_visits_route_reads(&resources, &athlete).await;
    for (id, body) in &answers {
        assert!(body["reason"].is_null(), "{id}: {body}");
        assert!(
            body["route"]["coordinates"].as_array().unwrap().len() > 2,
            "{id}: {body}"
        );
    }
    assert_eq!(
        reader.detail_order(),
        ["f5", "f4", "f3", "f2", "f1"],
        "the newest ride first, then newest to oldest"
    );
    assert_eq!(
        reader.max_details_in_flight(),
        1,
        "the athlete's reads still take one turn at a time"
    );
}

/// A read that is not one of a Home page's burst — an activity view's own
/// map — takes a free turn at once instead of waiting
/// [`ROUTE_TURN_GATHER_MS`] for a burst that is not coming: the oldest ride's
/// read, arriving first and alone, is read before a newer ride's burst read
/// that arrives inside the gather window, which a gathering read would have
/// handed the turn to.
#[tokio::test]
#[serial]
async fn a_lone_route_read_takes_a_free_turn_without_the_gather_wait() {
    let (resources, athlete, reader) = synced_rides_for_routes(
        "route-lone",
        five_rides(),
        DetailScript::SlowRoute(150),
        ServerTimeouts::default(),
    )
    .await;

    let lone = route(&resources, &athlete, "f1");
    let burst = async {
        sleep(StdDuration::from_millis(ROUTE_TURN_GATHER_MS / 4)).await;
        route_in_burst(&resources, &athlete, "f5").await
    };
    let (lone, burst) = tokio::join!(lone, burst);
    assert!(lone["route"].is_object(), "{lone}");
    assert!(burst["route"].is_object(), "{burst}");
    assert_eq!(
        reader.detail_order(),
        ["f1", "f5"],
        "the lone read took the free turn at once"
    );
    assert_eq!(reader.max_details_in_flight(), 1);
}

/// On 2026-09-30 three of a first visit's five maps said "couldn't be
/// loaded": their reads were queued behind the others past the request's
/// bound, and a read that was only waiting answered `unavailable`. A request
/// that runs out of time before its read finishes answers `pending`, stores
/// nothing, and the page's next request is answered by the read once it
/// lands — every route draws, and no ride is read twice.
#[tokio::test]
#[serial]
async fn a_route_read_queued_past_its_bound_is_pending_never_unavailable() {
    let (resources, athlete, reader) = synced_rides_for_routes(
        "route-queued-burst",
        five_rides(),
        DetailScript::SlowRoute(1_200),
        ServerTimeouts {
            home_route_answer_secs: Some(2),
            ..ServerTimeouts::default()
        },
    )
    .await;

    let answers = a_first_visits_route_reads(&resources, &athlete).await;
    assert!(
        answers[0].1["route"].is_object(),
        "the newest ride's read finished inside the bound: {:?}",
        answers[0]
    );
    let waiting: Vec<&str> = answers
        .iter()
        .filter(|(_, body)| body["reason"] == "pending")
        .map(|(id, _)| id.as_str())
        .collect();
    for (id, body) in answers
        .iter()
        .filter(|(_, body)| body["reason"] == "pending")
    {
        let within = body["settles_within_secs"].as_u64().unwrap_or(0);
        assert!(
            within >= ROUTE_PROVIDER_READ_TIMEOUT_SECS
                && within % ROUTE_PROVIDER_READ_TIMEOUT_SECS == 0,
            "{id}: a pending answer carries the reads ahead of it and its own: {body}"
        );
    }
    assert_eq!(
        waiting,
        ["f4", "f3", "f2", "f1"],
        "every read the bound cut off is pending, never unavailable: {answers:?}"
    );
    for id in ["f4", "f3", "f2", "f1"] {
        assert!(
            !matches!(
                stored_route(&resources, &athlete, id).await,
                Some(StoredRouteTrack::Unavailable { .. })
            ),
            "{id}: a read that was only waiting is never stored as a failure"
        );
    }

    // The page asks again after `pending`, as both clients do.
    let mut drawn = HashSet::from(["f5".to_owned()]);
    for _ in 0..20 {
        if drawn.len() == 5 {
            break;
        }
        for id in ["f4", "f3", "f2", "f1"] {
            if drawn.contains(id) {
                continue;
            }
            let body = route(&resources, &athlete, id).await;
            assert_ne!(body["reason"], "unavailable", "{id}: {body}");
            if body["route"].is_object() {
                drawn.insert(id.to_owned());
            }
        }
    }
    assert_eq!(drawn.len(), 5, "every route drew: {drawn:?}");
    await_background(&resources).await;
    assert_eq!(reader.detail_reads(), 5, "each ride read once");
    assert_eq!(reader.max_details_in_flight(), 1);
}

// ---------------------------------------------------------------------------
// The 2026-09-29 incident: a list and a route read at once on one session
// ---------------------------------------------------------------------------

/// A synced athlete, stale again, loads Home: the refresh starts a list walk,
/// and the page reads the latest ride's route while the walk is still on the
/// same signed-in session. The detail read finishes and closes the browser
/// the walk shares; the walk's page dies and the service answers as `dead`
/// says.
///
/// Whatever that answer, Home keeps the rides, dates them from the last good
/// sync, says Strava's sync failed, and draws the map the detail read landed;
/// the athlete's retry, once the service is well again, lands the day's ride.
async fn the_incident(label: &str, dead: DeadPage) {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, label).await;
    let last_good = synced_then_stale(&resources, &athlete, &reader).await;
    assert_eq!(reader.detail_reads(), 0, "no route read yet");

    reader.play_list(ListScript::DiesUnderADetail(dead));
    let reads = reader.list_reads();
    let loaded = home(&resources, &athlete).await;
    assert_eq!(
        loaded["stale"], true,
        "the stale head is refreshed: {loaded}"
    );
    reader.await_list_reads(reads + 1).await;
    // The page reads the latest ride's map while the walk is in flight.
    let map = route(&resources, &athlete, "r2").await;
    await_background(&resources).await;
    assert_eq!(
        reader.max_in_flight(),
        2,
        "the list walk and the route read overlapped on the session"
    );

    assert!(
        map["route"]["coordinates"].as_array().unwrap().len() > 2,
        "the route read that finished first draws the map: {map}"
    );
    let body = home(&resources, &athlete).await;
    assert_failed_sync_kept_the_rides(&body, last_good);
    assert!(has_gps(&body, "r2"));
    assert_eq!(body["stale"], false, "paused after the failure: {body}");

    retry_lands_the_days_ride(&resources, &athlete, &reader).await;
}

/// Home says Strava's sync failed after `last_good`, dates the rides from
/// `last_good`, and keeps them.
fn assert_failed_sync_kept_the_rides(body: &Value, last_good: Timestamp) {
    assert_eq!(body["sync_failure"]["provider"], "strava", "{body}");
    assert!(failed_at(body) > last_good, "{body}");
    assert!(
        same_instant(instant(&body["sync_failure"]["last_synced_at"]), last_good),
        "{body}"
    );
    assert!(
        same_instant(instant(&body["as_of"]), last_good),
        "a failed read is not a sync: {body}"
    );
    assert_eq!(ids(body), ["r2", "r1"], "the rides stay on Home");
}

/// The service is well again with the day's ride: the athlete's retry reads
/// it at once and lands it on top, and the failure is gone.
async fn retry_lands_the_days_ride(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    reader: &SessionReader,
) {
    reader.play_list(ListScript::Rows(three_rides()));
    assert_eq!(home_retry(resources, athlete).await["stale"], true);
    await_background(resources).await;
    let body = home(resources, athlete).await;
    assert!(body["sync_failure"].is_null(), "{body}");
    assert_eq!(ids(&body), ["r3", "r2", "r1"]);
    assert!(instant(&body["as_of"]) > Timestamp::now() - Elapsed::minutes(1));
}

/// The incident as it happened: the dead walk answered `200` with
/// `count: 0` and `head_complete: true`, and the platform recorded a fresh
/// sync that left Home empty for four hours.
#[tokio::test]
#[serial]
async fn a_list_walk_killed_by_a_concurrent_route_read_answering_empty_is_a_failed_sync() {
    the_incident("incident-empty", DeadPage::AnsweredEmpty).await;
}

/// The same overlap against a service that answers a walk that read nothing
/// with its error status.
#[tokio::test]
#[serial]
async fn a_list_walk_killed_by_a_concurrent_route_read_answering_an_error_is_a_failed_sync() {
    the_incident("incident-error", DeadPage::AnsweredError).await;
}

// ---------------------------------------------------------------------------
// The service's error answers, as it sends them
// ---------------------------------------------------------------------------

/// A service that sheds the read (`503` with [`SERVICE_BUSY`] and its
/// `Retry-After`) read nothing: a failed sync, the rides kept, and no reconnect asked of the
/// athlete, whose session is fine.
#[tokio::test]
#[serial]
async fn a_service_shedding_the_read_is_a_failed_sync_not_a_reconnect() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-busy").await;
    let last_good = synced_then_failed(&resources, &athlete, &reader, ListScript::Busy).await;

    assert_failed_sync_kept_the_rides(&home(&resources, &athlete).await, last_good);
    assert_eq!(
        connection_status(&resources, &athlete).await,
        ConnectionStatus::Active,
        "a busy service says nothing about the session"
    );
    retry_lands_the_days_ride(&resources, &athlete, &reader).await;
}

/// A session the provider refused (`401 session_expired`) is a reconnect the
/// athlete has to make: the connection is flagged, the rides stay, and the
/// refusal is never recorded as a fresh sync.
#[tokio::test]
#[serial]
async fn a_session_the_provider_refused_flags_a_reconnect_and_is_never_a_sync() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-expired").await;
    let last_good =
        synced_then_failed(&resources, &athlete, &reader, ListScript::SessionExpired).await;

    assert_eq!(
        connection_status(&resources, &athlete).await,
        ConnectionStatus::NeedsReauth,
        "the athlete is asked to reconnect"
    );
    let reads = reader.list_reads();
    let body = home(&resources, &athlete).await;
    assert!(
        same_instant(instant(&body["as_of"]), last_good),
        "a refused session is not a sync: {body}"
    );
    assert_eq!(ids(&body), ["r2", "r1"]);
    assert!(
        body["sync_failure"].is_null(),
        "a dead session is a reconnect, not a failed sync: {body}"
    );
    await_background(&resources).await;
    assert_eq!(
        reader.list_reads(),
        reads,
        "a Home load does not read a session the provider refused"
    );
}

/// The service instance that took the session's import went down and the
/// read reached its replacement, which holds no session (`401
/// session_not_found`). The platform imports the session again and re-sends
/// the read: the rides land, and the athlete is never sent to reconnect.
#[tokio::test]
#[serial]
async fn a_session_the_service_lost_after_its_import_is_imported_again_not_a_reconnect() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-lost").await;
    let last_good = synced_then_stale(&resources, &athlete, &reader).await;

    reader.play_list(ListScript::Rows(three_rides()));
    reader.forget_next_import.store(true, Ordering::SeqCst);
    let imports = reader.imports();
    let reads = reader.list_reads();
    home(&resources, &athlete).await;
    await_background(&resources).await;
    assert_eq!(
        reader.imports(),
        imports + 2,
        "imported again after the 401"
    );
    assert_eq!(reader.list_reads(), reads + 2, "the read was re-sent once");

    let body = home(&resources, &athlete).await;
    assert!(body["sync_failure"].is_null(), "{body}");
    assert_eq!(ids(&body), ["r3", "r2", "r1"]);
    assert!(instant(&body["as_of"]) > last_good);
    assert_eq!(
        connection_status(&resources, &athlete).await,
        ConnectionStatus::Active
    );
}

/// The service goes down: while it refuses connections, Home's refresh is a
/// failed sync and a route read answers `unavailable`, never `no_gps`. It
/// comes back holding no session; the athlete's retries import the session
/// again, land the day's ride and draw the map.
#[tokio::test]
#[serial]
async fn a_restarted_service_is_a_failed_sync_while_down_and_the_retries_land_once_it_is_back() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(two_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "sync-restart").await;
    let last_good = synced_then_stale(&resources, &athlete, &reader).await;

    reader.stop().await;
    assert_eq!(home(&resources, &athlete).await["stale"], true);
    await_background(&resources).await;
    assert_failed_sync_kept_the_rides(&home(&resources, &athlete).await, last_good);
    let map = route(&resources, &athlete, "r2").await;
    assert_eq!(map, json!({ "route": null, "reason": "unavailable" }));
    assert!(has_gps(&home(&resources, &athlete).await, "r2"));
    assert_eq!(
        connection_status(&resources, &athlete).await,
        ConnectionStatus::Active,
        "a service that is down says nothing about the session"
    );

    reader.restart().await;
    let imports = reader.imports();
    retry_lands_the_days_ride(&resources, &athlete, &reader).await;
    assert!(reader.imports() > imports, "the session was imported again");

    let map = route_retry(&resources, &athlete, "r2").await;
    assert!(
        map["route"]["coordinates"].as_array().unwrap().len() > 2,
        "{map}"
    );
}

// ---------------------------------------------------------------------------
// Many route reads at once
// ---------------------------------------------------------------------------

/// Five rides, newest first.
fn five_rides() -> Vec<SessionActivity> {
    (1..=5)
        .rev()
        .map(|n| read_ride(&format!("f{n}"), Timestamp::now() - Elapsed::days(6 - n)))
        .collect()
}

/// Five route reads at once for one athlete — five different rides, then five
/// asks for one ride — take turns on the signed-in session: never two detail
/// reads in flight, every map drawn, and one ride read once however many
/// asked for it.
#[tokio::test]
#[serial]
async fn route_reads_at_once_take_turns_on_the_session_and_every_map_draws() {
    let (url, reader) = spawn_session_reader(ListScript::Rows(five_rides())).await;
    let resources = server_at(&url, ServerTimeouts::default()).await;
    let athlete = athlete_on_the_mirror(&resources, "route-many").await;
    home(&resources, &athlete).await;
    await_background(&resources).await;
    reader.play_detail(DetailScript::SlowRoute(300));

    let rides = ["f5", "f4", "f3", "f2", "f1"];
    let maps = join_all(rides.iter().map(|id| route(&resources, &athlete, id))).await;
    for (id, map) in rides.iter().zip(&maps) {
        assert!(
            map["route"]["coordinates"].as_array().unwrap().len() > 2,
            "{id}: {map}"
        );
    }
    assert_eq!(reader.detail_reads(), 5);
    assert_eq!(
        reader.max_details_in_flight(),
        1,
        "one detail read on the session at a time"
    );

    // A sixth ride lands on the next sync; five asks for its map at once.
    let before = reader.detail_reads();
    let sixth = read_ride("f6", Timestamp::now() - Elapsed::hours(1));
    reader.play_list(ListScript::Rows(once(sixth).chain(five_rides()).collect()));
    age_last_sync(&resources, &athlete, Timestamp::now() - Elapsed::hours(5)).await;
    assert_eq!(home(&resources, &athlete).await["stale"], true);
    await_background(&resources).await;
    let asks = join_all((0..5).map(|_| route(&resources, &athlete, "f6"))).await;
    assert!(
        asks.iter()
            .all(|map| *map == asks[0] && map["route"].is_object()),
        "{asks:?}"
    );
    assert_eq!(reader.detail_reads(), before + 1, "one ride, one read");
    assert_eq!(reader.max_details_in_flight(), 1);
}
