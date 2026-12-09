// ABOUTME: Calendar writes end-to-end — MCP tools → authed provider → a fake Intervals.icu on loopback
// ABOUTME: prescribe / replace / withdraw one workout, and push a plan then reconcile its adjustments; asserts ids, ledger rows, and the bytes on the wire
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "provider-intervals-icu")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! End-to-end tests for every path that writes to an athlete's training
//! calendar.
//!
//! Intervals.icu is stood in for by a small fake on loopback that keeps one
//! athlete's events collection and answers the five calls the provider makes
//! (`GET /events`, `POST /events`, `PUT /events/{id}`, `PUT
//! /events/bulk-delete`, plus any refusal a test asks for), recording every
//! request it served. That is what lets a plan push be tested as a cycle —
//! push, adjust the plan, push again — and lets each assertion be one a stub
//! that only wrote rows could not pass: a provider-issued event id, a ledger
//! row carrying it, and the request bytes the calendar actually received.

use crate::common;
use crate::common::{offline_provider_config, offline_provider_registry};
use secrecy::SecretString;

use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::Result;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp, Weekday};
use pierre_core::constants::oauth::INTERVALS_ICU;
use pierre_core::models::periodization::PhaseKind;
use pierre_core::models::{
    CalendarEventSource, CalendarKey, ConnectionType, FuelingProtocol, PrescribedWorkout,
    SportType, TenantId, UserId, UserOAuthToken, WorkoutStep,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::training_plans::PlanAuthor;
use pierre_database::repositories::{
    PlanChangeKind, PlanChangeQuery, PlanChangeSource, PlanOutlineInput, PlanWeekInput,
    SavePlanBundleParams, WorkoutPreferencesUpdate,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_memory::training_plans::{GoalRace, PlanPhase, PlanWeek, PlannedDay, RacePriority};
use pierre_providers::ai_scope;
use pierre_services::parq;
use pierre_services::plan_calendar_push::calendar_shows_session_titles;
use pierre_services::plan_fueling::FUELING_WITHHELD_CLAUSE;
use pierre_tool_runtime::context::{AuthMethod, ToolExecutionContext, TurnAsk, TURN_ASK};
use pierre_tool_runtime::guardian::{CallFate, TurnKey, TurnState};
use pierre_tool_runtime::implementations::endurance_workouts::PrescribeWorkoutTool;
use pierre_tool_runtime::implementations::training_plan_push::{review_own_send, send_own_plan};
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalResponse, UniversalToolExecutor};
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::task_cancellation::scoped_with_cancel_flag;
use pierre_tool_runtime::{McpTool, SecurityLabels};
use serde_json::{json, Value};
use sqlx::Row;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// The athlete id the stubbed account is linked under — it addresses the
/// athlete-scoped URL path, so the tests can assert on it.
const ATHLETE_ID: &str = "i123456";

/// One event in the fake calendar: the body the provider sent, the id the
/// fake assigned, and when it last changed.
#[derive(Clone, Debug)]
struct FakeEvent {
    id: i64,
    body: Value,
    updated: Timestamp,
}

/// How the fake answers.
#[derive(Clone, Copy)]
enum Mode {
    /// Keep an events collection and serve it.
    Live,
    /// Refuse every call with this status line.
    Refuse(&'static str),
}

/// A fake Intervals.icu on loopback: one athlete's events collection, plus a
/// record of every full request (head + body) it served.
pub(crate) struct Stub {
    pub(crate) base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    events: Arc<Mutex<Vec<FakeEvent>>>,
    handle: JoinHandle<()>,
}

impl Stub {
    /// Every request this fake has served so far, in order.
    async fn requests(&self) -> Vec<String> {
        self.requests.lock().await.clone()
    }

    /// The single request the fake served. Fails loudly on zero or many, so a
    /// test can never mistake "the provider was never called" for a pass.
    async fn only_request(&self) -> String {
        let requests = self.requests().await;
        assert_eq!(
            requests.len(),
            1,
            "expected exactly one call to Intervals.icu, got {}",
            requests.len()
        );
        requests[0].clone()
    }

    /// Request lines (`METHOD /path`) served so far, without bodies.
    async fn request_lines(&self) -> Vec<String> {
        self.requests()
            .await
            .iter()
            .map(|r| {
                let line = r.lines().next().unwrap_or_default();
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or_default();
                let target = parts.next().unwrap_or_default();
                format!("{method} {}", target.split('?').next().unwrap_or_default())
            })
            .collect()
    }

    /// The calendar as the fake holds it now.
    /// How many times a push read the calendar's window: once per push.
    pub(crate) async fn window_reads(&self) -> usize {
        let read = format!("GET /api/v1/athlete/{ATHLETE_ID}/events");
        self.requests()
            .await
            .iter()
            .filter(|request| request.starts_with(&read))
            .count()
    }

    /// How many events the fake calendar holds.
    pub(crate) async fn event_count(&self) -> usize {
        self.events.lock().await.len()
    }

    async fn events(&self) -> Vec<FakeEvent> {
        self.events.lock().await.clone()
    }

    /// The event carrying Dravr's `external_id`, if any.
    async fn event_by_key(&self, external_id: &str) -> Option<FakeEvent> {
        self.events()
            .await
            .into_iter()
            .find(|e| e.body["external_id"].as_str() == Some(external_id))
    }

    /// Pretend the athlete edited an event on Intervals.icu at `when`.
    async fn touch(&self, id: i64, when: Timestamp) {
        let mut events = self.events.lock().await;
        let event = events
            .iter_mut()
            .find(|e| e.id == id)
            .expect("touched event exists");
        event.updated = when;
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Read one complete HTTP request (head plus any `Content-Length` body) off
/// `socket`.
///
/// Reading only to the blank line would capture the head and drop the JSON the
/// provider posted — which is the half these tests are here to pin.
async fn read_request(socket: &mut TcpStream) -> String {
    let mut raw = Vec::new();
    let mut buf = [0_u8; 1024];
    let mut head_len = None;
    loop {
        let n = socket.read(&mut buf).await.expect("read request");
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if head_len.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                head_len = Some(pos + 4);
            }
        }
        if let Some(head_len) = head_len {
            let head = String::from_utf8_lossy(&raw[..head_len]).into_owned();
            let content_length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if raw.len() >= head_len + content_length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

/// Answer one request against the events collection.
fn respond(
    mode: Mode,
    next_id: &AtomicI64,
    events: &mut Vec<FakeEvent>,
    request: &str,
) -> (&'static str, String) {
    if let Mode::Refuse(status) = mode {
        return (status, "{}".to_owned());
    }
    let (head, body) = request.split_once("\r\n\r\n").unwrap_or((request, ""));
    let mut first = head.lines().next().unwrap_or_default().split_whitespace();
    let method = first.next().unwrap_or_default();
    let path = first
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();
    let collection = format!("/api/v1/athlete/{ATHLETE_ID}/events");
    let bulk_delete = format!("{collection}/bulk-delete");
    let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    match method {
        "GET" if path == collection => {
            let listed: Vec<Value> = events
                .iter()
                .map(|e| {
                    let mut v = e.body.clone();
                    v["id"] = json!(e.id);
                    v["updated"] = json!(e.updated.to_rfc3339());
                    v
                })
                .collect();
            ("HTTP/1.1 200 OK", serde_json::to_string(&listed).unwrap())
        }
        "POST" if path == collection => {
            let id = next_id.fetch_add(1, Ordering::SeqCst);
            events.push(FakeEvent {
                id,
                body: parsed,
                updated: Timestamp::now(),
            });
            ("HTTP/1.1 200 OK", json!({ "id": id }).to_string())
        }
        "PUT" if path == bulk_delete => {
            let doomed: HashSet<i64> = parsed
                .as_array()
                .map_or_default(|items| items.iter().filter_map(|d| d["id"].as_i64()).collect());
            let before = events.len();
            events.retain(|e| !doomed.contains(&e.id));
            (
                "HTTP/1.1 200 OK",
                json!({ "eventsDeleted": before - events.len() }).to_string(),
            )
        }
        "PUT" if path.starts_with(&format!("{collection}/")) => {
            let id: i64 = path
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .parse()
                .unwrap_or(-1);
            match events.iter_mut().find(|e| e.id == id) {
                Some(event) => {
                    event.body = parsed;
                    event.updated = Timestamp::now();
                    ("HTTP/1.1 200 OK", json!({ "id": id }).to_string())
                }
                None => ("HTTP/1.1 404 Not Found", "{}".to_owned()),
            }
        }
        _ => ("HTTP/1.1 404 Not Found", "{}".to_owned()),
    }
}

/// Stand up the fake. `first_id` is the id the first created event gets, so a
/// test can assert on the id the provider hands back.
async fn stub_with(mode: Mode, first_id: i64) -> Stub {
    stub_inner(mode, first_id, None).await
}

/// A live fake that raises `flag` once it has served `writes` write requests
/// (POST/PUT) — how the cancellation tests flip the cooperative cancel flag
/// deterministically between entries of one push.
async fn stub_cancelling_after_writes(first_id: i64, flag: Arc<AtomicBool>, writes: usize) -> Stub {
    stub_inner(Mode::Live, first_id, Some((flag, writes))).await
}

async fn stub_inner(
    mode: Mode,
    first_id: i64,
    cancel_after_writes: Option<(Arc<AtomicBool>, usize)>,
) -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let events = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let calendar = Arc::clone(&events);
    let next_id = AtomicI64::new(first_id);
    let writes_seen = AtomicUsize::new(0);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let request = read_request(&mut socket).await;
            recorded.lock().await.push(request.clone());
            if let Some((flag, after)) = &cancel_after_writes {
                if request.starts_with("POST ") || request.starts_with("PUT ") {
                    let served = writes_seen.fetch_add(1, Ordering::Relaxed) + 1;
                    if served >= *after {
                        flag.store(true, Ordering::Relaxed);
                    }
                }
            }
            let (status_line, body) = {
                let mut events = calendar.lock().await;
                respond(mode, &next_id, &mut events, &request)
            };
            let response = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            socket.flush().await.expect("flush response");
        }
    });
    Stub {
        base_url: format!("http://{addr}"),
        requests,
        events,
        handle,
    }
}

/// A live fake whose first created event gets `first_id`.
pub(crate) async fn stub_live(first_id: i64) -> Stub {
    stub_with(Mode::Live, first_id).await
}

/// A fake that refuses everything with `status_line`.
async fn stub_refusing(status_line: &'static str) -> Stub {
    stub_with(Mode::Refuse(status_line), 1).await
}

/// `resources` with Intervals.icu served by the fake at `base_url`.
pub(crate) fn serving_intervals_at(
    resources: &ServerContext,
    base_url: &str,
) -> Arc<ServerContext> {
    let mut config = offline_provider_config(INTERVALS_ICU).unwrap();
    base_url.clone_into(&mut config.api_base_url);
    let mut registry = offline_provider_registry();
    registry.set_default_config(INTERVALS_ICU, config);
    let mut context = resources.clone();
    context.fitness.provider_registry = Arc::new(registry);
    Arc::new(context)
}

/// Connect `user_id` to Intervals.icu with an API key, the calendar Dravr
/// writes for them.
pub(crate) async fn connect_intervals_icu(
    resources: &dyn ToolRuntime,
    user_id: Uuid,
    tenant: TenantId,
) -> Result<()> {
    let now = Timestamp::now();
    resources
        .repos()
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id,
            tenant_id: tenant.to_string(),
            provider: INTERVALS_ICU.to_owned(),
            access_token: SecretString::from("test-api-key"),
            refresh_token: None,
            token_type: "api_key".to_owned(),
            expires_at: None,
            scope: None,
            provider_user_id: Some(ATHLETE_ID.to_owned()),
            oauth_app_client_id: None,
            created_at: now,
            updated_at: now,
        })
        .await?;
    resources
        .repos()
        .provider_connections
        .register_connection(
            user_id,
            tenant,
            INTERVALS_ICU,
            &ConnectionType::Manual,
            None,
        )
        .await?;
    Ok(())
}

/// An athlete with a connected provider, and the executor that serves them.
struct Fixture {
    executor: Arc<UniversalToolExecutor>,
    user_id: Uuid,
    tenant: TenantId,
}

impl Fixture {
    fn tenant_str(&self) -> String {
        self.tenant.to_string()
    }

    /// Turn the athlete's « Credit Dravr on my workouts » off, so the names
    /// a test reads are the titles alone (carnet#2019: the credit is on by
    /// default).
    async fn keep_names_plain(&self) {
        self.executor
            .resources
            .repos()
            .workout_preferences
            .set_workout_preferences(
                self.user_id,
                WorkoutPreferencesUpdate {
                    credit_dravr: Some(false),
                },
            )
            .await
            .expect("turn the credit off");
    }

    /// Every ledger row recorded for this athlete, newest first, whatever
    /// its status. The repository reads a row by id or the live rows of one
    /// provider, never the whole ledger, so the ids come from the table and
    /// each row is read through `get_prescribed_workout`.
    async fn ledger(&self) -> Vec<PrescribedWorkout> {
        const SQL: &str = "SELECT id FROM prescribed_workouts \
                           WHERE tenant_id = $1 AND user_id = $2 ORDER BY created_at DESC";
        let ids: Vec<Uuid> = match self.executor.resources.database().backend() {
            DatabaseBackend::SQLite(db) => sqlx::query(SQL)
                .bind(self.tenant)
                .bind(UserId::from_uuid(self.user_id))
                .fetch_all(db.pool())
                .await
                .expect("list ledger ids")
                .iter()
                .map(|row| Uuid::parse_str(&row.get::<String, _>("id")).expect("uuid id"))
                .collect(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query(SQL)
                .bind(self.tenant)
                .bind(UserId::from_uuid(self.user_id))
                .fetch_all(db.pool())
                .await
                .expect("list ledger ids")
                .iter()
                .map(|row| row.get::<Uuid, _>("id"))
                .collect(),
        };
        let repo = &self.executor.resources.repos().prescribed_workouts;
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            rows.push(
                repo.get_prescribed_workout(self.tenant, self.user_id, id)
                    .await
                    .expect("read ledger row")
                    .expect("a listed row reads back"),
            );
        }
        rows
    }

    /// The `week_start` of each week of the athlete's live plan.
    async fn live_week_starts(&self) -> Vec<String> {
        let repos = self.executor.resources.repos();
        let (tenant, user) = (self.tenant.to_string(), self.user_id.to_string());
        let plan = repos
            .training_plans
            .get_active_plan(&tenant, &user)
            .await
            .expect("read the live plan")
            .expect("a live plan");
        repos
            .training_plans
            .list_plan_weeks(&tenant, &user, &plan.id, false)
            .await
            .expect("read the live weeks")
            .into_iter()
            .map(|week| week.week_start)
            .collect()
    }

    /// The rows whose entry is live on the calendar, in calendar order.
    async fn live(&self) -> Vec<PrescribedWorkout> {
        self.executor
            .resources
            .repos()
            .prescribed_workouts
            .list_live_calendar_events(self.tenant, self.user_id, INTERVALS_ICU, None)
            .await
            .expect("list live")
    }

    async fn execute(&self, tool_name: &str, params: Value) -> Result<UniversalResponse> {
        Ok(self
            .executor
            .execute_tool(UniversalRequest {
                tool_name: tool_name.to_owned(),
                parameters: params,
                user_id: self.user_id.to_string(),
                protocol: "test".to_owned(),
                tenant_id: Some(self.tenant_str()),
            })
            .await?)
    }

    /// Run a tool on an executor serving `transport`, over the same resources.
    async fn execute_over(
        &self,
        transport: Transport,
        tool_name: &str,
        params: Value,
    ) -> Result<UniversalResponse> {
        let executor = UniversalToolExecutor::new(Arc::clone(&self.executor.resources))
            .with_scopes(OAuthScope::self_grant())
            .with_transport(transport);
        Ok(executor
            .execute_tool(UniversalRequest {
                tool_name: tool_name.to_owned(),
                parameters: params,
                user_id: self.user_id.to_string(),
                protocol: "test".to_owned(),
                tenant_id: Some(self.tenant_str()),
            })
            .await?)
    }

    async fn prescribe(&self, params: Value) -> Result<UniversalResponse> {
        self.execute("prescribe_workout", params).await
    }

    /// Run a tool that must succeed and return its result payload.
    async fn ok(&self, tool_name: &str, params: Value) -> Result<Value> {
        let resp = self.execute(tool_name, params).await?;
        assert!(resp.success, "{tool_name} must succeed: {:?}", resp.error);
        Ok(resp.result.expect("result payload"))
    }

    /// Persist plan weeks the way `save_training_plan` does, with an outline
    /// on the first call so the athlete has an active plan to attach to.
    async fn save_weeks(&self, with_outline: bool, weeks: &[(CivilDate, &str, Vec<PlannedDay>)]) {
        self.save_weeks_by(PlanAuthor::none(), with_outline, weeks)
            .await;
    }

    /// [`Self::save_weeks`], written by `author`.
    async fn save_weeks_by(
        &self,
        author: PlanAuthor<'_>,
        with_outline: bool,
        weeks: &[(CivilDate, &str, Vec<PlannedDay>)],
    ) {
        self.save_weeks_stamped(author, with_outline, weeks, TransportPolicy::AnyTransport)
            .await;
    }

    /// [`Self::save_weeks_by`], stamped `transport_policy` the way a turn that
    /// read first-party-only data stamps the plan it saves.
    async fn save_weeks_stamped(
        &self,
        author: PlanAuthor<'_>,
        with_outline: bool,
        weeks: &[(CivilDate, &str, Vec<PlannedDay>)],
        transport_policy: TransportPolicy,
    ) {
        let goal = GoalRace {
            name: "Fall race".to_owned(),
            date: (weeks[0].0 + Elapsed::days(70)).to_string(),
            discipline: "gravel".to_owned(),
            priority: RacePriority::A,
        };
        let phases = vec![PlanPhase {
            kind: PhaseKind::Base,
            start: weeks[0].0.to_string(),
            weeks: 10,
            intent: "rebuild volume".to_owned(),
            target_hours: None,
            purpose: String::new(),
            volume_share_of_peak: None,
            tid_target: None,
            hard_sessions_max: None,
            session_mix: BTreeMap::new(),
            flavour_override: None,
            loading_pattern: None,
            skeleton_id: None,
        }];
        let outline = with_outline.then(|| PlanOutlineInput {
            goal_race: Some(&goal),
            races: Some(&[]),
            strategy: "steady base, then sharpen",
            phases: &phases,
            source_conversation_id: None,
            flavour: None,
            season_start: None,
            season_end: None,
        });
        let starts: Vec<String> = weeks
            .iter()
            .map(|(start, _, _)| start.to_string())
            .collect();
        let inputs: Vec<PlanWeekInput<'_>> = weeks
            .iter()
            .zip(starts.iter())
            .map(|((_, focus, days), start)| PlanWeekInput {
                week_start: start,
                focus,
                days,
                adjustment_reason: "",
                phase_index: None,
            })
            .collect();
        self.executor
            .resources
            .repos()
            .training_plans
            .save_plan_bundle(&SavePlanBundleParams {
                tenant_id: &self.tenant_str(),
                user_id: &self.user_id.to_string(),
                author,
                goal_fact_id: None,
                replace_season: false,
                outline,
                weeks: &inputs,
                transport_policy,
            })
            .await
            .expect("save plan bundle");
    }
}

/// Build an executor whose Intervals.icu provider points at `base_url`, with an
/// athlete linked to it exactly the way the link route links one: an API-key
/// token row carrying the athlete id, plus a `Manual` connection row.
///
/// `connect_intervals` off leaves the athlete on a Strava connection only —
/// enough to clear the dispatch chokepoint (which asks whether ANY data source
/// exists) so the tool's own "connect Intervals.icu" refusal is what gets
/// tested, rather than the pre-dispatch one.
async fn fixture(base_url: &str, connect_intervals: bool) -> Result<Fixture> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await?;

    let executor = Arc::new(
        UniversalToolExecutor::new(serving_intervals_at(&resources, base_url))
            .with_scopes(OAuthScope::self_grant()),
    );
    let resources = &executor.resources;

    let email = format!("prescribe_test_{}@example.com", Uuid::new_v4());
    let (user_id, _user) =
        common::create_test_user_with_email(resources.database(), &email).await?;
    let tenants = resources.repos().tenants.get_all().await?;
    let tenant = tenants
        .iter()
        .find(|t| t.owner_user_id == user_id)
        .map(|t| t.id)
        .expect("user owns a tenant");

    if connect_intervals {
        connect_intervals_icu(resources.as_ref(), user_id, tenant).await?;
    } else {
        resources
            .repos()
            .provider_connections
            .register_connection(user_id, tenant, "strava", &ConnectionType::OAuth, None)
            .await?;
    }

    Ok(Fixture {
        executor: Arc::clone(&executor),
        user_id,
        tenant,
    })
}

/// The structured session from the live conversation that surfaced carnet#100 —
/// a trail session no cornerstone slug can express.
fn trail_session() -> Value {
    json!({
        "name": "Trail technique — montées 55 min",
        "sport": "run",
        "intensity_distribution": "polarized",
        "structure": [
            {
                "label": "Trail continu",
                "duration_seconds": 3300,
                "target_zone": "Z2",
                "note": "montées/descentes continues, Z2 stable",
            }
        ],
    })
}

/// The Monday at least a week out, so every plan date is in the future on
/// whatever day the suite runs.
fn next_plan_monday() -> CivilDate {
    let mut day = Timestamp::now().utc_date() + Elapsed::days(7);
    while day.weekday() != Weekday::Mon {
        day += Elapsed::days(1);
    }
    day
}

fn planned(
    date: CivilDate,
    sport: &str,
    workout: &str,
    minutes: Option<u32>,
    intensity: &str,
) -> PlannedDay {
    PlannedDay {
        date: date.to_string(),
        sport: sport.to_owned(),
        workout: workout.to_owned(),
        title: None,
        duration_min: minutes,
        intensity: intensity.to_owned(),
        steps: Vec::new(),
        fueling: None,
        template_slug: None,
        template_params: None,
        template_source: None,
        template_preset: None,
        envelope: None,
        coach_original: None,
        coach_added: false,
        coach_call: None,
    }
}

fn rest_day(date: CivilDate) -> PlannedDay {
    planned(date, "rest", "", None, "")
}

/// The steps of a threshold session as an agent states them: 15 min warm-up,
/// 3 × (8 min on / 4 min off), 10 min cool-down — 61 minutes.
fn threshold_steps() -> Vec<WorkoutStep> {
    let step = |label: &str, seconds: u32, zone: &str, repeat: u32| WorkoutStep {
        label: label.to_owned(),
        duration_seconds: seconds,
        distance_meters: None,
        target_zone: zone.to_owned(),
        repeat,
        repeat_group: None,
        note: None,
    };
    vec![
        step("Warm-up", 900, "Z1", 1),
        step("Work", 480, "88-93% FTP", 3),
        step("Recovery", 240, "Z1", 3),
        step("Cool-down", 600, "Z1", 1),
    ]
}

fn iso(date: CivilDate) -> String {
    date.to_string()
}

// ── Single prescriptions ───────────────────────────────────────────────────

#[tokio::test]
async fn prescribing_a_cornerstone_creates_the_calendar_event_and_records_its_id() -> Result<()> {
    let stub = stub_live(987_654).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    let resp = fixture
        .prescribe(json!({ "template_slug": "long_run_z2", "date": "2026-09-15" }))
        .await?;
    assert!(resp.success, "prescribe must succeed: {:?}", resp.error);
    let result = resp.result.expect("result payload");

    // The event id is the provider's, not ours — a tool that only wrote a row
    // has nothing to put here.
    assert_eq!(result["provider_event_id"].as_str(), Some("987654"));
    assert_eq!(result["status"].as_str(), Some("pushed"));
    assert_eq!(result["template_slug"].as_str(), Some("long_run_z2"));
    assert_eq!(result["scheduled_for"].as_str(), Some("2026-09-15"));
    assert_eq!(result["duration_minutes"].as_u64(), Some(90));
    let prescription_id = result["prescription_id"].as_str().expect("prescription id");

    let rows = fixture.live().await;
    assert_eq!(rows.len(), 1, "one prescription live on the calendar");
    assert_eq!(fixture.ledger().await.len(), 1, "one prescription recorded");
    assert_eq!(rows[0].status, "pushed");
    assert_eq!(rows[0].provider_event_id.as_deref(), Some("987654"));
    assert_eq!(rows[0].provider, "intervals_icu");
    assert_eq!(rows[0].prescribed_for_date.to_string(), "2026-09-15");
    assert_eq!(rows[0].source, CalendarEventSource::Prescription);
    assert_eq!(
        rows[0].external_id.as_deref(),
        Some(format!("dravr:rx:{prescription_id}").as_str()),
        "the ledger and the calendar share Dravr's key"
    );
    assert!(rows[0].payload_hash.is_some());

    // And the athlete's actual calendar was addressed, on the date asked for,
    // keyed, timed, and with the steps in the DSL Intervals.icu parses.
    let request = stub.only_request().await;
    assert!(
        request.starts_with(&format!("POST /api/v1/athlete/{ATHLETE_ID}/events ")),
        "the push must POST to the athlete's events collection; got: {request}"
    );
    assert!(
        request.contains("2026-09-15T00:00:00"),
        "the event must carry the prescribed date; got: {request}"
    );
    // long_run_z2 is the long-endurance family's `long_steady` preset since
    // the families absorbed it: the event carries the family and preset name.
    assert!(
        request.contains("Long endurance — Long steady"),
        "the event must carry the workout name; got: {request}"
    );
    assert!(
        request.contains(&format!("\"external_id\":\"dravr:rx:{prescription_id}\"")),
        "the event must carry Dravr's key; got: {request}"
    );
    assert!(
        request.contains("\"moving_time\":5400"),
        "90 minutes as moving_time; got: {request}"
    );
    // The long_steady run form targets a share of the run's own max heart
    // rate, which Intervals.icu takes natively as `% HR`.
    assert!(
        request.contains("73-82% HR"),
        "a run's %HRmax step must go out as Intervals.icu's % HR; got: {request}"
    );
    Ok(())
}

/// A single prescription's ledger row names the agent it ran under, the way a
/// pushed plan day names its week's author: in a chat turn that is the turn's
/// agent, whatever `agent_id` the model passed; on a direct call with no turn
/// and no conversation it is the agent the argument names.
#[tokio::test]
async fn a_single_prescription_names_the_agent_it_ran_under() -> Result<()> {
    let stub = stub_live(4_100).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let turn_agent = Uuid::new_v4().to_string();
    let direct_agent = Uuid::new_v4().to_string();

    let turn = UniversalToolExecutor::new(Arc::clone(&fixture.executor.resources))
        .with_scopes(OAuthScope::self_grant())
        .with_turn_agent(Some(turn_agent.clone()));
    let in_turn = turn
        .execute_tool(UniversalRequest {
            tool_name: "prescribe_workout".to_owned(),
            parameters: json!({
                "template_slug": "long_run_z2",
                "date": "2026-09-15",
                "agent_id": Uuid::new_v4().to_string(),
            }),
            user_id: fixture.user_id.to_string(),
            protocol: "test".to_owned(),
            tenant_id: Some(fixture.tenant_str()),
        })
        .await?;
    assert!(
        in_turn.success,
        "prescribe must succeed: {:?}",
        in_turn.error
    );

    let direct = fixture
        .prescribe(json!({
            "template_slug": "long_run_z2",
            "date": "2026-09-16",
            "agent_id": direct_agent,
        }))
        .await?;
    assert!(direct.success, "prescribe must succeed: {:?}", direct.error);

    let named: Vec<(CivilDate, Option<String>)> = fixture
        .live()
        .await
        .into_iter()
        .map(|row| (row.prescribed_for_date, row.agent_id))
        .collect();
    assert_eq!(
        named,
        vec![
            (
                CivilDate::from_ymd(2026, 9, 15).expect("valid date"),
                Some(turn_agent)
            ),
            (
                CivilDate::from_ymd(2026, 9, 16).expect("valid date"),
                Some(direct_agent)
            ),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_push_records_a_failed_row_and_reports_the_failure() -> Result<()> {
    let stub = stub_refusing("HTTP/1.1 500 Internal Server Error").await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    let err = fixture
        .prescribe(json!({ "template_slug": "vo2_5x3", "date": "2026-09-16" }))
        .await
        .expect_err("a refused push must not report success");
    let rendered = format!("{err:?}");
    assert!(
        rendered.contains("500") || rendered.to_lowercase().contains("intervals"),
        "the error must name the provider failure; got: {rendered}"
    );

    // The attempt is still on the record — and it is honest about the outcome.
    let rows = fixture.ledger().await;
    assert_eq!(rows.len(), 1, "a refused attempt is still recorded");
    assert_eq!(rows[0].status, "failed");
    assert!(
        rows[0].provider_event_id.is_none(),
        "a failed push has no event id to record"
    );
    assert_eq!(rows[0].template_slug.as_deref(), Some("vo2_5x3"));
    assert!(
        fixture.live().await.is_empty(),
        "a failed row is not a live entry"
    );
    Ok(())
}

#[tokio::test]
async fn an_inline_session_is_stored_and_pushed_with_its_coaching_cue() -> Result<()> {
    let stub = stub_live(424_242).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    fixture.keep_names_plain().await;

    let resp = fixture
        .prescribe(json!({ "session": trail_session(), "date": "2026-09-17" }))
        .await?;
    assert!(resp.success, "session push must succeed: {:?}", resp.error);
    let result = resp.result.expect("result payload");
    assert_eq!(result["status"].as_str(), Some("pushed"));
    assert_eq!(result["provider_event_id"].as_str(), Some("424242"));
    // 3300s rounds up to 55 minutes, derived from the step — never supplied.
    assert_eq!(result["duration_minutes"].as_u64(), Some(55));

    // The session became a template this athlete can be prescribed again by slug.
    let slug = result["template_slug"]
        .as_str()
        .expect("template_slug")
        .to_owned();
    assert_eq!(slug, "trail_technique_montées_55_min");
    let stored = fixture
        .executor
        .resources
        .repos()
        .workout_templates
        .get_user_workout_template(fixture.tenant, fixture.user_id, &slug)
        .await?
        .expect("the inline session is persisted as a user template");
    assert_eq!(stored.duration_minutes, 55);
    assert_eq!(stored.structure.len(), 1);
    assert!(!stored.is_compiled_in);
    assert_eq!(stored.tenant_id, Some(fixture.tenant.as_uuid()));
    assert_eq!(
        stored.name, "Trail technique — montées 55 min",
        "bug: the saved session keeps the full name the agent gave it"
    );

    // The calendar title is the name cut to 30 characters between words:
    // Zwift copies the title, and Strava shows it after its own prefix.
    let names: Vec<String> = stub
        .events()
        .await
        .iter()
        .filter_map(|event| event.body["name"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        names,
        ["Trail technique — montées 55"],
        "bug: an authored session's calendar title is its name cut between words"
    );

    // The agent's cue reaches the athlete's calendar as prose, and the step
    // reaches it as structure: 3300 s is 55 m in the DSL.
    let request = stub.only_request().await;
    assert!(
        request.contains("Trail continu: montées/descentes continues"),
        "the step note must reach the calendar entry; got: {request}"
    );
    assert!(
        request.contains("- Trail continu 55m Z2 Pace"),
        "the step must go out in the DSL; got: {request}"
    );
    Ok(())
}

#[tokio::test]
async fn re_prescribing_the_same_session_reuses_one_template_row() -> Result<()> {
    let stub = stub_live(555).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    for date in ["2026-09-18", "2026-09-25"] {
        let resp = fixture
            .prescribe(json!({ "session": trail_session(), "date": date }))
            .await?;
        assert!(resp.success, "push must succeed: {:?}", resp.error);
    }

    // Two calendar entries (one per date), one library row — the slug is unique
    // per athlete, so a second mint would have violated that index outright.
    assert_eq!(stub.requests().await.len(), 2, "one push per prescription");
    assert_eq!(fixture.ledger().await.len(), 2);
    assert_eq!(
        fixture.live().await.len(),
        2,
        "both prescriptions are live on the calendar"
    );
    assert_eq!(stub.events().await.len(), 2, "two entries on the calendar");
    let templates = fixture
        .executor
        .resources
        .repos()
        .workout_templates
        .list_user_workout_templates(fixture.tenant, fixture.user_id)
        .await?;
    assert_eq!(
        templates.len(),
        1,
        "the same named session must converge on one stored template"
    );
    Ok(())
}

#[tokio::test]
async fn replacing_a_prescription_changes_the_same_calendar_event_in_place() -> Result<()> {
    let stub = stub_live(987_654).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    let first = fixture
        .ok(
            "prescribe_workout",
            json!({ "template_slug": "long_run_z2", "date": "2026-09-15" }),
        )
        .await?;
    let first_id = first["prescription_id"].as_str().expect("id").to_owned();

    // The agent changes their mind: same slot, different session.
    let second = fixture
        .ok(
            "prescribe_workout",
            json!({ "template_slug": "vo2_5x3", "date": "2026-09-15", "replaces": first_id }),
        )
        .await?;
    let second_id = second["prescription_id"].as_str().expect("id").to_owned();
    assert_ne!(second_id, first_id, "a replacement is a new prescription");
    assert_eq!(
        second["provider_event_id"].as_str(),
        Some("987654"),
        "the calendar entry keeps its provider id"
    );
    assert_eq!(
        second["replaced_prescription_id"].as_str(),
        Some(first_id.as_str())
    );
    assert_eq!(second["status"].as_str(), Some("pushed"));

    // On the wire: a PUT to the existing event, carrying the new key and name.
    let lines = stub.request_lines().await;
    assert_eq!(
        lines,
        vec![
            format!("POST /api/v1/athlete/{ATHLETE_ID}/events"),
            format!("PUT /api/v1/athlete/{ATHLETE_ID}/events/987654"),
        ]
    );
    let put = stub.requests().await[1].clone();
    assert!(
        put.contains(&format!("\"external_id\":\"dravr:rx:{second_id}\"")),
        "got: {put}"
    );
    let new_name = second["name"]
        .as_str()
        .expect("the reply names the session");
    assert!(
        put.contains(new_name),
        "the new session's name must reach the entry; got: {put}"
    );
    assert_eq!(
        stub.events().await.len(),
        1,
        "one entry on the calendar, not two"
    );

    // In the ledger: the first row is superseded, the second is live and points
    // back at it.
    let rows = fixture.ledger().await;
    assert_eq!(rows.len(), 2);
    let old = rows
        .iter()
        .find(|r| r.id.to_string() == first_id)
        .expect("first row");
    let new = rows
        .iter()
        .find(|r| r.id.to_string() == second_id)
        .expect("second row");
    assert_eq!(old.status, "replaced");
    assert_eq!(new.status, "pushed");
    assert_eq!(new.replaces_id, Some(old.id));
    assert_eq!(new.provider_event_id.as_deref(), Some("987654"));
    assert_eq!(fixture.live().await.len(), 1);

    // The superseded row can no longer be replaced or withdrawn.
    let err = fixture
        .execute(
            "prescribe_workout",
            json!({ "template_slug": "long_run_z2", "date": "2026-09-15", "replaces": first_id }),
        )
        .await
        .expect_err("a replaced prescription is not live");
    assert!(format!("{err:?}").contains("replaced"), "got: {err:?}");
    Ok(())
}

#[tokio::test]
async fn withdrawing_a_prescription_deletes_the_event_and_marks_the_row() -> Result<()> {
    let stub = stub_live(987_654).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    let first = fixture
        .ok(
            "prescribe_workout",
            json!({ "template_slug": "long_run_z2", "date": "2026-09-15" }),
        )
        .await?;
    let prescription_id = first["prescription_id"].as_str().expect("id").to_owned();

    let gone = fixture
        .ok(
            "withdraw_prescribed_workout",
            json!({ "prescription_id": prescription_id }),
        )
        .await?;
    assert_eq!(gone["status"].as_str(), Some("withdrawn"));
    assert_eq!(gone["provider_event_id"].as_str(), Some("987654"));

    // On the wire: a bulk delete by id — never by date range, never by key.
    let lines = stub.request_lines().await;
    assert_eq!(
        lines[1],
        format!("PUT /api/v1/athlete/{ATHLETE_ID}/events/bulk-delete")
    );
    let delete = stub.requests().await[1].clone();
    assert!(delete.contains(r#"[{"id":987654}]"#), "got: {delete}");
    assert!(
        stub.events().await.is_empty(),
        "the entry is gone from the calendar"
    );

    let rows = fixture.ledger().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "withdrawn");
    assert!(fixture.live().await.is_empty());

    // Withdrawing again is refused in words that say why.
    let err = fixture
        .execute(
            "withdraw_prescribed_workout",
            json!({ "prescription_id": prescription_id }),
        )
        .await
        .expect_err("a withdrawn prescription is not on the calendar");
    assert!(format!("{err:?}").contains("withdrawn"), "got: {err:?}");
    assert_eq!(
        stub.requests().await.len(),
        2,
        "no second delete reaches the provider"
    );
    Ok(())
}

#[tokio::test]
async fn a_slug_that_names_nothing_is_rejected_before_any_push() -> Result<()> {
    let stub = stub_live(1).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    let err = fixture
        .prescribe(json!({ "template_slug": "not_a_real_template", "date": "2026-09-19" }))
        .await
        .expect_err("unknown slug must be rejected");
    assert!(
        format!("{err:?}").contains("not_a_real_template"),
        "the rejection must name the slug: {err:?}"
    );
    assert!(
        stub.requests().await.is_empty(),
        "an unresolvable slug must never reach the provider"
    );
    assert!(fixture.ledger().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_workout_must_be_named_exactly_once() -> Result<()> {
    let stub = stub_live(1).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    let neither = fixture
        .prescribe(json!({ "date": "2026-09-20" }))
        .await
        .expect_err("a prescription with no workout must be rejected");
    assert!(
        format!("{neither:?}").contains("template_slug"),
        "the rejection must say what to send: {neither:?}"
    );

    let both = fixture
        .prescribe(json!({
            "template_slug": "long_run_z2",
            "session": trail_session(),
            "date": "2026-09-20",
        }))
        .await
        .expect_err("an ambiguous prescription must be rejected");
    assert!(format!("{both:?}").contains("not both"), "got: {both:?}");

    let found = stub.requests().await;
    assert!(found.is_empty(), "expected empty, got {found:?}");
    Ok(())
}

#[tokio::test]
async fn a_session_with_no_steps_is_rejected() -> Result<()> {
    let stub = stub_live(1).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    let err = fixture
        .prescribe(json!({
            "session": {
                "name": "Empty",
                "sport": "run",
                "intensity_distribution": "polarized",
                "structure": [],
            },
            "date": "2026-09-21",
        }))
        .await
        .expect_err("a session with no steps has no duration to prescribe");
    assert!(
        format!("{err:?}").contains("at least one step"),
        "got: {err:?}"
    );
    let found = stub.requests().await;
    assert!(found.is_empty(), "expected empty, got {found:?}");
    Ok(())
}

/// A prescribed session whose adjacent sets share a repeat count — 3 × (1 min
/// on, 1 min off) straight into 3 × (30 s on, 30 s off) — keeps them two sets
/// by their `repeat_group`, which the step schema declares so the model can
/// number them; a group number outside the session is refused by name.
#[tokio::test]
async fn a_prescribed_session_keeps_adjacent_sets_apart_by_their_group() -> Result<()> {
    let definition = serde_json::to_value(
        <PrescribeWorkoutTool as McpTool<dyn ToolRuntime>>::definition(&PrescribeWorkoutTool),
    )?;
    assert!(
        definition.to_string().contains("\"repeat_group\""),
        "the step schema declares repeat_group: {definition}"
    );

    let stub = stub_live(4242).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let step = |label: &str, seconds: u32, zone: &str, group: u32| {
        json!({
            "label": label,
            "duration_seconds": seconds,
            "target_zone": zone,
            "repeat": 3,
            "repeat_group": group,
        })
    };
    let session = |group_of_second_set: u32| {
        json!({
            "name": "Two sets",
            "sport": "ride",
            "intensity_distribution": "polarized",
            "structure": [
                step("On", 60, "Z5", 1),
                step("Off", 60, "Z1", 1),
                step("Sprint", 30, "Z6", group_of_second_set),
                step("Float", 30, "Z1", group_of_second_set),
            ],
        })
    };

    let result = fixture
        .ok(
            "prescribe_workout",
            json!({ "session": session(2), "date": "2026-09-24" }),
        )
        .await?;
    assert_eq!(result["status"].as_str(), Some("pushed"), "got: {result}");
    let request = stub.only_request().await;
    assert_eq!(
        request.matches("3x\\n").count(),
        2,
        "two repeat blocks, one per group; got: {request}"
    );

    let err = fixture
        .prescribe(json!({ "session": session(0), "date": "2026-09-25" }))
        .await
        .expect_err("a group numbered outside the session is refused");
    assert!(
        format!("{err:?}").contains("structure[2].repeat_group"),
        "the refusal names the step and the field; got: {err:?}"
    );
    assert_eq!(stub.requests().await.len(), 1, "nothing more was pushed");
    Ok(())
}

/// A family session is measured on the athlete's stored anchors (carnet#1496):
/// a ride MAP stated with no definition is named on the envelope of a session
/// whose targets are a share of MAP, and the result names that anchor with its
/// origin and confidence. With no anchors stored, no anchor is named.
#[tokio::test]
async fn a_family_prescription_is_measured_on_the_athletes_stored_anchors() -> Result<()> {
    let stub = stub_live(5_200).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let thirty_fifteen = |date: &str| {
        json!({
            "template_slug": "vo2max_short", "preset": "30_15", "sport": "ride", "date": date
        })
    };

    let before = fixture
        .ok("prescribe_workout", thirty_fifteen("2026-09-26"))
        .await?;
    assert!(
        before.get("envelope_anchor").is_none(),
        "bug: an anchor was named for an athlete with none stored: {before}"
    );

    fixture
        .ok(
            "set_physiology",
            json!({ "sport_anchors": [
                { "sport": "ride", "anchor": "map", "value": 380, "kind": "estimated" }
            ]}),
        )
        .await?;
    let result = fixture
        .ok("prescribe_workout", thirty_fifteen("2026-09-27"))
        .await?;

    assert_eq!(result["status"].as_str(), Some("pushed"), "got: {result}");
    let flags_map_definition = result["envelope"]["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|finding| finding["code"] == "map_without_definition");
    assert!(
        flags_map_definition,
        "bug: prescribe_workout did not read the stored MAP anchor; got: {result}"
    );
    let anchor = &result["envelope_anchor"];
    assert_eq!(anchor["anchor"], "map", "the targets sit on MAP: {result}");
    assert_eq!(anchor["value"], 380.0, "the stored value: {result}");
    assert_eq!(anchor["origin"], "athlete", "no source was named: {result}");
    assert_eq!(
        anchor["confidence"], "low",
        "no confidence was stated: {result}"
    );
    assert_eq!(
        anchor["kind"], "estimated",
        "bug: the anchor names the kind it was stored with: {result}"
    );
    Ok(())
}

#[tokio::test]
async fn an_athlete_without_intervals_icu_is_told_to_connect_it() -> Result<()> {
    let stub = stub_live(1).await;
    // Strava-connected only: past the dispatch chokepoint, short of a calendar.
    let fixture = Box::pin(fixture(&stub.base_url, false)).await?;

    let resp = fixture
        .prescribe(json!({ "template_slug": "long_run_z2", "date": "2026-09-22" }))
        .await;
    let rendered = match resp {
        Ok(response) => {
            assert!(
                !response.success,
                "a calendar-less athlete must not succeed"
            );
            format!("{:?}", response.error)
        }
        Err(err) => format!("{err:?}"),
    };
    assert!(
        rendered.contains("calendar_write") && rendered.contains(INTERVALS_ICU),
        "the refusal must name the missing capability and who has it; got: {rendered}"
    );
    assert!(
        stub.requests().await.is_empty(),
        "nothing may be pushed without a linked account"
    );
    assert!(fixture.ledger().await.is_empty());
    Ok(())
}

// ── Plan push ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn pushing_a_plan_puts_every_future_session_on_the_calendar_and_reconciles_adjustments(
) -> Result<()> {
    let stub = stub_live(1000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let user = fixture.user_id;
    let monday = next_plan_monday();
    let d = |offset: i64| monday + Elapsed::days(offset);

    // Two weeks: one full microcycle with a focus, one sparse week without.
    fixture
        .save_weeks(
            true,
            &[
                (
                    d(0),
                    "Volume back up",
                    vec![
                        planned(d(0), "vélo", "Endurance 60 min, low HR", Some(60), "Z2"),
                        rest_day(d(1)),
                        planned(
                            d(2),
                            "run",
                            "Intervals. Keep the recoveries easy",
                            Some(60),
                            "3x8min @ 88-93% FTP",
                        ),
                        planned(
                            d(3),
                            "muscu",
                            "- 20 min gainage\n- 20 min jambes",
                            Some(40),
                            "",
                        ),
                        rest_day(d(4)),
                        planned(d(5), "mtb", "Long ride", Some(150), "Z2"),
                        rest_day(d(6)),
                    ],
                ),
                (
                    d(7),
                    "",
                    vec![
                        planned(d(7), "vélo", "Tempo blocks", Some(75), "tempo"),
                        rest_day(d(8)),
                    ],
                ),
            ],
        )
        .await;

    // Before any push, the plan read shows an empty calendar that a push would fill.
    let before = fixture.ok("get_training_plan", json!({})).await?;
    assert_eq!(
        before["calendar"]["entries"].as_array().map(Vec::len),
        Some(0)
    );
    assert_eq!(before["calendar"]["pending"]["create"].as_u64(), Some(6));
    assert_eq!(before["calendar"]["stale"].as_bool(), Some(true));

    // ── First push: everything is created ──────────────────────────────
    let report = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(
        report["created"].as_u64(),
        Some(6),
        "4 sessions + 1 week note + 1 session; got: {report}"
    );
    assert_eq!(report["updated"].as_u64(), Some(0));
    assert_eq!(report["unchanged"].as_u64(), Some(0));
    assert_eq!(report["removed"].as_u64(), Some(0));
    assert_eq!(report["failed"].as_array().map(Vec::len), Some(0));
    assert_eq!(report["provider"].as_str(), Some("intervals_icu"));

    let lines = stub.request_lines().await;
    assert_eq!(
        lines[0],
        format!("GET /api/v1/athlete/{ATHLETE_ID}/events"),
        "the window is read first"
    );
    assert_eq!(
        lines.iter().filter(|l| l.starts_with("POST ")).count(),
        6,
        "one create per entry; got: {lines:?}"
    );
    assert_eq!(stub.events().await.len(), 6);

    // Each entry went out keyed, typed, timed, and — where the plan had an
    // in-grammar intensity — with one DSL step.
    let ride = stub
        .event_by_key(&CalendarKey::plan_day(user, d(0), 0))
        .await
        .expect("Monday ride on the calendar");
    assert_eq!(ride.body["type"].as_str(), Some("Ride"));
    assert_eq!(ride.body["moving_time"].as_u64(), Some(3600));
    assert_eq!(ride.body["category"].as_str(), Some("WORKOUT"));
    assert_eq!(
        ride.body["start_date_local"].as_str(),
        Some(format!("{}T00:00:00", iso(d(0))).as_str())
    );
    let ride_text = ride.body["description"].as_str().unwrap_or_default();
    assert!(
        ride_text.contains("Endurance 60 min, low HR"),
        "coach prose first; got: {ride_text}"
    );
    assert!(
        ride_text.contains("60m Z2"),
        "then the DSL step; got: {ride_text}"
    );

    // Interval structure the plan states only as prose goes out timed, with
    // no step — never as one wrong 60-minute block at 88-93 %.
    let intervals = stub
        .event_by_key(&CalendarKey::plan_day(user, d(2), 0))
        .await
        .expect("Wednesday intervals");
    let intervals_text = intervals.body["description"].as_str().unwrap_or_default();
    assert!(
        !intervals_text.contains("\n- "),
        "no DSL step for prose structure; got: {intervals_text}"
    );
    assert!(
        intervals_text.contains("3x8min @ 88-93% FTP"),
        "the coach's words survive; got: {intervals_text}"
    );
    assert_eq!(intervals.body["moving_time"].as_u64(), Some(3600));

    // Prose that looks like DSL is escaped, so Intervals.icu cannot turn the
    // agent's bullet list into two mystery steps.
    let strength = stub
        .event_by_key(&CalendarKey::plan_day(user, d(3), 0))
        .await
        .expect("Thursday strength");
    let strength_text = strength.body["description"].as_str().unwrap_or_default();
    assert!(
        strength_text.contains("– 20 min gainage"),
        "got: {strength_text}"
    );
    assert!(!strength_text.contains("- 20 min"), "got: {strength_text}");

    // The week's focus is a note pinned to the whole week; the second week
    // has none.
    let note = stub
        .event_by_key(&CalendarKey::plan_week_note(user, d(0)))
        .await
        .expect("week note");
    assert_eq!(note.body["category"].as_str(), Some("NOTE"));
    assert_eq!(note.body["for_week"].as_bool(), Some(true));
    assert_eq!(note.body["name"].as_str(), Some("Volume back up"));
    assert!(stub
        .event_by_key(&CalendarKey::plan_week_note(user, d(7)))
        .await
        .is_none());

    // The ledger mirrors the calendar: six live plan rows, each naming its
    // event and its week.
    let live = fixture.live().await;
    assert_eq!(live.len(), 6);
    assert!(live
        .iter()
        .all(|r| r.source.is_plan() && r.plan_week_id.is_some() && r.provider_event_id.is_some()));
    assert_eq!(
        live.iter()
            .filter(|r| r.source == CalendarEventSource::PlanWeekNote)
            .count(),
        1
    );

    let after = fixture.ok("get_training_plan", json!({})).await?;
    assert_eq!(
        after["calendar"]["entries"].as_array().map(Vec::len),
        Some(6)
    );
    assert_eq!(after["calendar"]["stale"].as_bool(), Some(false));

    // ── Second push, nothing changed: nothing is written ───────────────
    let again = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(again["unchanged"].as_u64(), Some(6), "got: {again}");
    assert_eq!(again["created"].as_u64(), Some(0));
    let lines = stub.request_lines().await;
    assert_eq!(lines.len(), 8, "only one more GET; got: {lines:?}");
    assert_eq!(
        fixture.ledger().await.len(),
        6,
        "no new ledger rows for an unchanged push"
    );

    // ── The agent adjusts week one through the tool ────────────────────
    // Wednesday becomes rest, Saturday gets longer. The save sends nothing
    // (carnet#1841); the athlete's send puts the change on the calendar.
    let saved = fixture
        .ok(
            "save_training_plan",
            json!({
                "weeks": [{
                    "week_start": iso(d(0)),
                    "focus": "Volume back up",
                    "days": [
                        { "date": iso(d(0)), "sport": "vélo", "workout": "Endurance 60 min, low HR", "duration_min": 60, "intensity": "Z2" },
                        { "date": iso(d(1)), "sport": "rest", "workout": "Repos" },
                        { "date": iso(d(2)), "sport": "rest", "workout": "legs heavy, skip the intervals" },
                        { "date": iso(d(3)), "sport": "muscu", "workout": "- 20 min gainage\n- 20 min jambes", "duration_min": 40 },
                        { "date": iso(d(4)), "sport": "rest", "workout": "Repos" },
                        { "date": iso(d(5)), "sport": "mtb", "workout": "Long ride", "duration_min": 180, "intensity": "Z2" },
                        { "date": iso(d(6)), "sport": "rest", "workout": "Repos" }
                    ],
                    "adjustment_reason": "legs heavy after the race"
                }]
            }),
        )
        .await?;
    assert!(
        saved.get("calendar_push").is_none() && saved.get("calendar").is_none(),
        "bug: the athlete's own save sent or previewed a push: {saved}"
    );
    assert_eq!(
        stub.request_lines().await.len(),
        8,
        "bug: the save reached the calendar"
    );
    // Saturday changed and the week note changed (its adjustment reason is
    // part of it); Wednesday is gone; Monday, Thursday and next week's tempo
    // ride are as they were.
    let pushed = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(
        pushed["updated"].as_u64(),
        Some(2),
        "Saturday and the week note; got: {pushed}"
    );
    assert_eq!(
        pushed["removed"].as_u64(),
        Some(1),
        "Wednesday; got: {pushed}"
    );
    assert_eq!(pushed["unchanged"].as_u64(), Some(3), "got: {pushed}");
    assert_eq!(pushed["created"].as_u64(), Some(0), "got: {pushed}");

    let lines = stub.request_lines().await;
    let save_lines = &lines[8..];
    assert_eq!(
        save_lines[0],
        format!("GET /api/v1/athlete/{ATHLETE_ID}/events")
    );
    assert!(
        save_lines
            .iter()
            .any(|l| l.starts_with("PUT ") && !l.ends_with("bulk-delete")),
        "got: {save_lines:?}"
    );
    assert!(
        save_lines.iter().any(|l| l.ends_with("bulk-delete")),
        "got: {save_lines:?}"
    );
    assert!(
        !save_lines.iter().any(|l| l.starts_with("POST ")),
        "nothing is created twice; got: {save_lines:?}"
    );
    let after_save = lines.len();

    // Meanwhile the athlete edited next week's tempo ride on Intervals.icu,
    // and the agent also re-saved that week with a longer version.
    let tempo_key = CalendarKey::plan_day(user, d(7), 0);
    let tempo = stub.event_by_key(&tempo_key).await.expect("tempo ride");
    stub.touch(tempo.id, Timestamp::now() + Elapsed::hours(1))
        .await;
    fixture
        .save_weeks(
            false,
            &[(
                d(7),
                "",
                vec![
                    planned(d(7), "vélo", "Tempo blocks", Some(90), "tempo"),
                    rest_day(d(8)),
                ],
            )],
        )
        .await;

    // ── Third push: leave the edited one alone ─────────────────────────
    let reconciled = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(
        reconciled["unchanged"].as_u64(),
        Some(4),
        "Monday, Thursday, Saturday and the week note; got: {reconciled}"
    );
    assert_eq!(reconciled["updated"].as_u64(), Some(0), "got: {reconciled}");
    assert_eq!(reconciled["removed"].as_u64(), Some(0), "got: {reconciled}");
    assert_eq!(reconciled["created"].as_u64(), Some(0), "got: {reconciled}");
    let skipped = reconciled["skipped"].as_array().expect("skipped");
    assert_eq!(skipped.len(), 1, "the edited tempo ride; got: {reconciled}");
    assert_eq!(skipped[0]["external_id"].as_str(), Some(tempo_key.as_str()));
    assert_eq!(skipped[0]["reason"].as_str(), Some("edited_on_provider"));
    let lines = stub.request_lines().await;
    assert_eq!(
        &lines[after_save..],
        [format!("GET /api/v1/athlete/{ATHLETE_ID}/events")],
        "only the read: the edited ride is not written"
    );

    assert_eq!(
        stub.events().await.len(),
        5,
        "Wednesday is gone from the calendar"
    );
    let saturday = stub
        .event_by_key(&CalendarKey::plan_day(user, d(5), 0))
        .await
        .expect("Saturday still on the calendar");
    assert_eq!(
        saturday.body["moving_time"].as_u64(),
        Some(10_800),
        "and it now carries 180 minutes"
    );
    let tempo_after = stub
        .event_by_key(&tempo_key)
        .await
        .expect("tempo ride left alone");
    assert_eq!(
        tempo_after.body["moving_time"].as_u64(),
        Some(4500),
        "the athlete's edit was not overwritten"
    );

    let live = fixture.live().await;
    assert_eq!(live.len(), 5);
    let saturday_row = live
        .iter()
        .find(|r| r.external_id.as_deref() == Some(CalendarKey::plan_day(user, d(5), 0).as_str()))
        .expect("Saturday's live row");
    assert!(
        saturday_row.replaces_id.is_some(),
        "the new row points at the one it superseded"
    );
    let ledger = fixture.ledger().await;
    let wednesday_key = CalendarKey::plan_day(user, d(2), 0);
    let wednesday_rows: Vec<&PrescribedWorkout> = ledger
        .iter()
        .filter(|r| r.external_id.as_deref() == Some(wednesday_key.as_str()))
        .collect();
    assert_eq!(wednesday_rows.len(), 1);
    assert_eq!(
        wednesday_rows[0].status, "withdrawn",
        "Wednesday's row is withdrawn"
    );

    // ── A ledger row lost while the calendar still has the event ───────
    // (a write that landed whose ledger write did not): the push adopts the
    // entry by its key instead of creating a twin.
    let monday_row = live
        .iter()
        .find(|r| r.external_id.as_deref() == Some(CalendarKey::plan_day(user, d(0), 0).as_str()))
        .expect("Monday's live row")
        .clone();
    fixture
        .executor
        .resources
        .repos()
        .prescribed_workouts
        .set_prescribed_workout_status(
            fixture.tenant,
            monday_row.id,
            PrescribedWorkout::STATUS_WITHDRAWN,
        )
        .await?;
    let adopted = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(
        adopted["updated"].as_u64(),
        Some(1),
        "Monday adopted; got: {adopted}"
    );
    assert_eq!(
        adopted["created"].as_u64(),
        Some(0),
        "never a twin; got: {adopted}"
    );
    assert_eq!(stub.events().await.len(), 5);
    let monday_again = fixture
        .live()
        .await
        .into_iter()
        .find(|r| r.external_id.as_deref() == Some(CalendarKey::plan_day(user, d(0), 0).as_str()))
        .expect("Monday is live again");
    assert_eq!(
        monday_again.provider_event_id, monday_row.provider_event_id,
        "same provider event"
    );

    // ── Plan entries are not prescriptions ─────────────────────────────
    let err = fixture
        .execute(
            "withdraw_prescribed_workout",
            json!({ "prescription_id": monday_again.id.to_string() }),
        )
        .await
        .expect_err("a plan entry is withdrawn by adjusting the plan");
    assert!(format!("{err:?}").contains("training plan"), "got: {err:?}");
    Ok(())
}

/// A season carries weeks written by several agents: each ledger row names
/// the agent that wrote the week it came from, else the one that laid the
/// season.
#[tokio::test]
async fn each_pushed_plan_day_names_the_agent_that_wrote_its_week() -> Result<()> {
    let stub = stub_live(3000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    let d = |offset: i64| monday + Elapsed::days(offset);
    fixture
        .save_weeks_by(
            PlanAuthor::agent("endurance-agent"),
            true,
            &[(
                d(0),
                "",
                vec![planned(d(0), "run", "Long run", Some(90), "Z2")],
            )],
        )
        .await;
    fixture
        .save_weeks_by(
            PlanAuthor::agent("taper-builder-agent"),
            false,
            &[(
                d(7),
                "",
                vec![planned(d(7), "run", "Openers", Some(40), "tempo")],
            )],
        )
        .await;
    fixture
        .save_weeks_by(
            PlanAuthor::none(),
            false,
            &[(
                d(14),
                "",
                vec![planned(d(14), "run", "Race-week jog", Some(30), "Z1")],
            )],
        )
        .await;

    let report = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(report["created"].as_u64(), Some(3), "got: {report}");
    let named: Vec<(CivilDate, Option<String>)> = fixture
        .live()
        .await
        .into_iter()
        .map(|row| (row.prescribed_for_date, row.agent_id))
        .collect();
    assert_eq!(
        named,
        vec![
            (d(0), Some("endurance-agent".to_owned())),
            (d(7), Some("taper-builder-agent".to_owned())),
            (d(14), Some("endurance-agent".to_owned())),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_structured_plan_day_reaches_the_calendar_as_repeat_blocks() -> Result<()> {
    // carnet#125: Phil's first real push landed four days with the right sport
    // and duration and a week header reading "Load 0" — interval structure
    // stated as prose reaches Intervals.icu as a timed entry it cannot build
    // a workout from. A day saved with steps goes out as the workout-builder
    // DSL, repeats grouped into one block, so the provider computes the load.
    let stub = stub_live(2000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let user = fixture.user_id;
    let monday = next_plan_monday();
    let d = |offset: i64| monday + Elapsed::days(offset);
    let workout = "Threshold 3x8. Keep the recoveries easy";
    let mut structured = planned(d(2), "vélo", workout, Some(61), "Z4");
    structured.steps = threshold_steps();
    fixture
        .save_weeks(
            true,
            &[(
                d(0),
                "",
                vec![
                    planned(d(0), "vélo", "Endurance", Some(60), "Z2"),
                    structured,
                ],
            )],
        )
        .await;

    let report = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(report["created"].as_u64(), Some(2), "got: {report}");

    let key = CalendarKey::plan_day(user, d(2), 0);
    let event = stub
        .event_by_key(&key)
        .await
        .expect("the structured day is on the calendar");
    assert_eq!(
        event.body["moving_time"].as_u64(),
        Some(3660),
        "summed from the steps, not read from the day"
    );
    let text = event.body["description"].as_str().unwrap_or_default();
    assert!(text.starts_with(workout), "coach prose first; got: {text}");
    assert!(
        text.contains(
            "- Warm-up 15m Z1\n\n3x\n- Work 8m 88-93%\n- Recovery 4m Z1\n\n- Cool-down 10m Z1"
        ),
        "the workout-builder DSL with the repeats as one block; got: {text}"
    );

    // The agent re-saves the day without its steps: the calendar follows,
    // visibly — one update, a prose-only entry — rather than keeping a
    // structure the plan no longer states.
    fixture
        .save_weeks(
            false,
            &[(
                d(0),
                "",
                vec![
                    planned(d(0), "vélo", "Endurance", Some(60), "Z2"),
                    planned(d(2), "vélo", workout, Some(61), "Z4"),
                ],
            )],
        )
        .await;
    let again = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(again["updated"].as_u64(), Some(1), "got: {again}");
    assert_eq!(again["unchanged"].as_u64(), Some(1), "got: {again}");
    let event = stub
        .event_by_key(&key)
        .await
        .expect("still on the calendar");
    let text = event.body["description"].as_str().unwrap_or_default();
    assert_eq!(event.body["moving_time"].as_u64(), Some(3660));
    assert!(
        !text.lines().any(|line| line == "3x"),
        "no repeat block once the steps are gone; got: {text}"
    );
    assert!(
        text.ends_with(&format!("\n\n- {} 61m Z4", SportType::Ride.display_name())),
        "back to the single intensity step, cued by the sport; got: {text}"
    );
    Ok(())
}

#[tokio::test]
async fn a_flagged_athletes_calendar_note_loses_its_fuelling_rates_on_the_next_push() -> Result<()>
{
    // A protocol pushed before a medical flag was raised is still on the
    // athlete's calendar. Once a clinician sets their amounts, the next push
    // rewrites that note with the statement in place of the rates — and the
    // plan read's preview says so before the push, so the two agree.
    let stub = stub_live(4000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let user = fixture.user_id;
    let monday = next_plan_monday();
    let d = |offset: i64| monday + Elapsed::days(offset);
    let mut ride = planned(d(5), "mtb", "Long ride, eat early", Some(150), "Z2");
    ride.fueling = Some(FuelingProtocol {
        carbs_g_per_h: 90.0,
        fluid_ml_per_h: 700.0,
        sodium_mg_per_h: Some(600.0),
        carb_source: Some("glucose:fructose 1:0.8".to_owned()),
    });
    fixture.save_weeks(true, &[(d(0), "", vec![ride])]).await;

    let report = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(report["created"].as_u64(), Some(1), "got: {report}");
    let key = CalendarKey::plan_day(user, d(5), 0);
    let text = |event: FakeEvent| {
        event.body["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let before = text(
        stub.event_by_key(&key)
            .await
            .expect("the ride is on the calendar"),
    );
    assert!(
        before.contains("90 g/h carbs · 700 ml/h fluid"),
        "got: {before}"
    );

    parq::persist_parq_flags(
        fixture.executor.resources.repos().memory.as_ref(),
        fixture.tenant,
        &user.to_string(),
        &["heart_condition".to_owned()],
    )
    .await?;

    let preview = fixture.ok("get_training_plan", json!({})).await?;
    assert_eq!(
        preview["calendar"]["pending"]["update"].as_u64(),
        Some(1),
        "the preview renders the ride the way the push will: {}",
        preview["calendar"]
    );

    let again = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(again["updated"].as_u64(), Some(1), "got: {again}");
    let after = text(
        stub.event_by_key(&key)
            .await
            .expect("still on the calendar"),
    );
    assert!(after.contains(FUELING_WITHHELD_CLAUSE), "got: {after}");
    assert!(
        !after.contains("g/h"),
        "no rate stays on the calendar: {after}"
    );
    assert!(after.starts_with("Long ride, eat early"), "got: {after}");

    let settled = fixture.ok("get_training_plan", json!({})).await?;
    assert_eq!(
        settled["calendar"]["pending"]["unchanged"].as_u64(),
        Some(1),
        "{}",
        settled["calendar"]
    );
    assert_eq!(settled["calendar"]["stale"].as_bool(), Some(false));
    Ok(())
}

/// A push an outside assistant starts writes the athlete's own note, rates or
/// the flag's statement, as their app would: the calendar is theirs, not the
/// caller's. The caller reads the report's counts and the plan's own
/// withheld statement, which are the same whatever is on file (carnet#1565).
#[tokio::test]
async fn a_push_from_outside_dravr_writes_the_athletes_own_note_and_tells_the_caller_no_flag(
) -> Result<()> {
    let stub = stub_live(4000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let user = fixture.user_id;
    let monday = next_plan_monday();
    let d = |offset: i64| monday + Elapsed::days(offset);
    let mut ride = planned(d(5), "mtb", "Long ride, eat early", Some(150), "Z2");
    ride.fueling = Some(FuelingProtocol {
        carbs_g_per_h: 90.0,
        fluid_ml_per_h: 700.0,
        sodium_mg_per_h: Some(600.0),
        carb_source: Some("glucose:fructose 1:0.8".to_owned()),
    });
    fixture.save_weeks(true, &[(d(0), "", vec![ride])]).await;
    let key = CalendarKey::plan_day(user, d(5), 0);
    let note = |event: FakeEvent| {
        event.body["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let flag_words = |text: &str| {
        ["clinician", "medical", "PAR-Q", "g/h", "ml/h"]
            .iter()
            .any(|word| text.contains(word))
    };

    let report = fixture
        .execute_over(Transport::McpHttp, "push_training_plan", json!({}))
        .await?;
    assert!(report.success, "an MCP push runs: {:?}", report.error);
    let report = report.result.expect("a push report");
    assert_eq!(report["created"].as_u64(), Some(1), "got: {report}");
    assert!(!flag_words(&report.to_string()), "the report: {report}");
    let unflagged = note(stub.event_by_key(&key).await.expect("the ride is pushed"));
    assert!(
        unflagged.contains("90 g/h carbs · 700 ml/h fluid"),
        "an unflagged athlete's own calendar keeps their rates: {unflagged}"
    );

    parq::persist_parq_flags(
        fixture.executor.resources.repos().memory.as_ref(),
        fixture.tenant,
        &user.to_string(),
        &["heart_condition".to_owned()],
    )
    .await?;

    let preview = fixture
        .execute_over(Transport::McpHttp, "get_training_plan", json!({}))
        .await?;
    assert!(preview.success, "{:?}", preview.error);
    let preview = preview.result.expect("the plan");
    assert_eq!(
        preview["calendar"]["pending"]["update"].as_u64(),
        Some(1),
        "the preview counts what the push will write: {}",
        preview["calendar"]
    );
    assert_eq!(
        preview["fueling_withheld"]["figures_withheld"]["reason"], "external_transport",
        "the plan read names no flag: {}",
        preview["fueling_withheld"]
    );

    let again = fixture
        .execute_over(Transport::McpHttp, "push_training_plan", json!({}))
        .await?;
    assert!(again.success, "{:?}", again.error);
    let again = again.result.expect("a push report");
    assert_eq!(again["updated"].as_u64(), Some(1), "got: {again}");
    assert!(!flag_words(&again.to_string()), "the report: {again}");
    let flagged = note(stub.event_by_key(&key).await.expect("still pushed"));
    assert!(
        flagged.contains(FUELING_WITHHELD_CLAUSE) && !flagged.contains("g/h"),
        "a flagged athlete's own calendar carries the flag's statement: {flagged}"
    );
    Ok(())
}

#[tokio::test]
async fn a_band_keeps_its_threshold_and_adjacent_sets_keep_their_groups() -> Result<()> {
    // A percent band that names its threshold is stated against that
    // threshold on every sport: "88-93% FTP" on a run is a power target, not
    // a pace one. Only a bare band takes the sport's own family, and an RPE
    // band, which the workout-builder text has no target for, goes out timed.
    let stub = stub_live(3000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let user = fixture.user_id;
    let monday = next_plan_monday();
    let d = |offset: i64| monday + Elapsed::days(offset);
    let step =
        |label: &str, seconds: u32, zone: &str, repeat: u32, group: Option<u32>| WorkoutStep {
            label: label.to_owned(),
            duration_seconds: seconds,
            distance_meters: None,
            target_zone: zone.to_owned(),
            repeat,
            repeat_group: group,
            note: None,
        };
    let banded = || {
        vec![
            step("Tempo", 600, "88-93% FTP", 1, None),
            step("Steady", 600, "95-100% threshold HR", 1, None),
            step("Strides", 60, "105-110% threshold pace", 1, None),
            step("Easy", 300, "75%", 1, None),
            step("Float", 300, "RPE 3", 1, None),
        ]
    };
    let mut run = planned(d(1), "run", "Banded run", Some(31), "Z2");
    run.steps = banded();
    let mut ride = planned(d(2), "vélo", "Banded ride", Some(31), "Z2");
    ride.steps = banded();
    // 3 × (1 min on / 1 min off) straight into 3 × (30 s on / 30 s off): the
    // same count, two sets.
    let mut sets = planned(d(3), "vélo", "Two sets", Some(9), "Z4");
    sets.steps = vec![
        step("On", 60, "Z5", 3, Some(1)),
        step("Off", 60, "Z1", 3, Some(1)),
        step("Sprint", 30, "Z6", 3, Some(2)),
        step("Float", 30, "Z1", 3, Some(2)),
    ];
    fixture
        .save_weeks(true, &[(d(0), "", vec![run, ride, sets])])
        .await;

    let report = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(report["created"].as_u64(), Some(3), "got: {report}");

    let description = |event: FakeEvent| {
        event.body["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let run_text = description(
        stub.event_by_key(&CalendarKey::plan_day(user, d(1), 0))
            .await
            .expect("the run is on the calendar"),
    );
    assert!(
        run_text.ends_with(
            "- Tempo 10m 88-93%\n- Steady 10m 95-100% LTHR\n- Strides 1m 105-110% Pace\n\
             - Easy 5m 75% Pace\n- Float 5m"
        ),
        "each band in its own threshold's unit on a run; got: {run_text}"
    );
    let ride_text = description(
        stub.event_by_key(&CalendarKey::plan_day(user, d(2), 0))
            .await
            .expect("the ride is on the calendar"),
    );
    assert!(
        ride_text.ends_with(
            "- Tempo 10m 88-93%\n- Steady 10m 95-100% LTHR\n- Strides 1m 105-110% Pace\n\
             - Easy 5m 75%\n- Float 5m"
        ),
        "each band in its own threshold's unit on a ride; got: {ride_text}"
    );

    let sets_text = description(
        stub.event_by_key(&CalendarKey::plan_day(user, d(3), 0))
            .await
            .expect("the set day is on the calendar"),
    );
    assert!(
        sets_text.ends_with("3x\n- On 1m Z5\n- Off 1m Z1\n\n3x\n- Sprint 30s Z6\n- Float 30s Z1"),
        "two sets with the same count stay two blocks; got: {sets_text}"
    );
    assert_eq!(
        sets_text.lines().filter(|line| *line == "3x").count(),
        2,
        "got: {sets_text}"
    );
    Ok(())
}

#[tokio::test]
async fn pushing_without_a_plan_is_refused_before_the_provider_is_called() -> Result<()> {
    let stub = stub_live(1).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    let err = fixture
        .execute("push_training_plan", json!({}))
        .await
        .expect_err("no plan, nothing to push");
    assert!(
        format!("{err:?}").contains("no active training plan"),
        "got: {err:?}"
    );
    let found = stub.requests().await;
    assert!(found.is_empty(), "expected empty, got {found:?}");
    Ok(())
}

#[tokio::test]
async fn a_refused_plan_push_records_every_failure_and_leaves_the_ledger_honest() -> Result<()> {
    let stub = stub_refusing("HTTP/1.1 503 Service Unavailable").await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    fixture
        .save_weeks(
            true,
            &[(
                monday,
                "",
                vec![
                    planned(monday, "run", "Easy", Some(30), "Z1"),
                    rest_day(monday + Elapsed::days(1)),
                ],
            )],
        )
        .await;

    // The window read itself is refused, so the push cannot even start — and
    // says so rather than pretending.
    let err = fixture
        .execute("push_training_plan", json!({}))
        .await
        .expect_err("a calendar that cannot be read cannot be reconciled");
    assert!(format!("{err:?}").contains("503"), "got: {err:?}");
    assert!(
        fixture.live().await.is_empty(),
        "nothing is recorded as live"
    );
    Ok(())
}

// ── The athlete's own save pushes (carnet#1492) ────────────────────────────

/// `save_training_plan`'s arguments re-laying the week of `monday` as two
/// runs, Monday and Wednesday, with no focus (so no week note).
fn two_runs(monday: CivilDate) -> Value {
    json!({
        "weeks": [{
            "week_start": iso(monday),
            "focus": "",
            "days": [
                { "date": iso(monday), "sport": "run", "workout": "Easy 40", "duration_min": 40, "intensity": "Z1" },
                { "date": iso(monday + Elapsed::days(2)), "sport": "run", "workout": "Steady 50", "duration_min": 50, "intensity": "Z2" }
            ]
        }]
    })
}

/// The season a weeks-only save attaches to, written without the tool so
/// nothing is pushed before the save under test.
async fn lay_season(fixture: &Fixture, monday: CivilDate) {
    fixture
        .save_weeks(
            true,
            &[(
                monday,
                "",
                vec![planned(monday, "run", "Easy", Some(30), "Z1")],
            )],
        )
        .await;
}

/// The athlete's own save sends nothing (Phil, 2026-11-26): their send puts
/// the saved week on their calendar (carnet#1841).
#[tokio::test]
async fn an_athletes_own_save_waits_for_their_send() -> Result<()> {
    let stub = stub_live(6000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    fixture.keep_names_plain().await;
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;
    assert!(stub.requests().await.is_empty(), "nothing pushed yet");

    let saved = fixture.ok("save_training_plan", two_runs(monday)).await?;
    assert!(
        saved.get("calendar_push").is_none(),
        "bug: the athlete's own save pushed: {saved}"
    );
    assert!(
        stub.requests().await.is_empty(),
        "bug: the athlete's own save reached the calendar"
    );
    let pushed = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(pushed["created"].as_u64(), Some(2), "got: {pushed}");
    assert_eq!(pushed["provider"], INTERVALS_ICU, "got: {pushed}");
    let names: HashSet<String> = stub
        .events()
        .await
        .iter()
        .filter_map(|event| event.body["name"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        names,
        HashSet::from(["Easy 40".to_owned(), "Steady 50".to_owned()]),
        "the calendar carries the saved week"
    );
    assert_eq!(
        fixture.live().await.len(),
        2,
        "bug: the send recorded no live ledger row per written day"
    );
    Ok(())
}

/// A day's own title is its calendar title, through the save and the send,
/// while its prose rides the notes; a day without one keeps a title drawn
/// from its words. A title past 30 characters is refused at the save, before
/// anything reaches the calendar (carnet#2019).
#[tokio::test]
async fn a_saved_days_title_is_its_calendar_title() -> Result<()> {
    let stub = stub_live(6100).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    fixture.keep_names_plain().await;
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;

    let prose = "Footing facile de 40 min en aisance respiratoire, cadence haute";
    let mut too_long = two_runs(monday);
    too_long["weeks"][0]["days"][0]["title"] = json!("Footing facile en aisance respiratoire");
    let refused = match fixture.execute("save_training_plan", too_long).await {
        Err(error) => error.to_string(),
        Ok(response) => {
            assert!(
                !response.success,
                "bug: a title past 30 characters was saved"
            );
            format!("{:?}", response.error)
        }
    };
    assert!(
        refused.contains("title is too long"),
        "bug: the refusal names the title: {refused}"
    );
    assert!(
        stub.requests().await.is_empty(),
        "bug: a refused save reached the calendar"
    );

    let mut titled = two_runs(monday);
    titled["weeks"][0]["days"][0]["workout"] = json!(prose);
    titled["weeks"][0]["days"][0]["title"] = json!("Footing 40' Z1");
    fixture.ok("save_training_plan", titled).await?;
    let pushed = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(pushed["created"].as_u64(), Some(2), "got: {pushed}");
    let events = stub.events().await;
    let names: HashSet<String> = events
        .iter()
        .filter_map(|event| event.body["name"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        names,
        HashSet::from(["Footing 40' Z1".to_owned(), "Steady 50".to_owned()]),
        "bug: the day's own title is the calendar title"
    );
    let titled_event = events
        .iter()
        .find(|event| event.body["name"] == "Footing 40' Z1")
        .expect("the titled day is on the calendar");
    assert!(
        titled_event.body.to_string().contains(prose),
        "bug: the day's prose rides the entry: {}",
        titled_event.body
    );
    Ok(())
}

/// An athlete who left the preference on, as it is by default, gets « · Dravr »
/// at the end of every workout name on their intervals.icu calendar
/// (carnet#2019). Switching the preference off rewrites those entries on the
/// next push, and a push after that writes nothing: the send review and the
/// push agree on the credit.
#[tokio::test]
async fn a_credited_athletes_workouts_end_with_dravr_until_they_switch_it_off() -> Result<()> {
    let stub = stub_live(6200).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let repos = fixture.executor.resources.repos();
    assert!(
        calendar_shows_session_titles(
            fixture.executor.resources.provider_registry(),
            INTERVALS_ICU
        ),
        "bug: intervals.icu shows the titles Dravr writes"
    );
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;
    let mut titled = two_runs(monday);
    titled["weeks"][0]["days"][0]["title"] = json!("Footing 40' Z1");
    fixture.ok("save_training_plan", titled).await?;

    let pushed = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(pushed["created"].as_u64(), Some(2), "got: {pushed}");
    let names = |events: Vec<FakeEvent>| -> HashSet<String> {
        events
            .iter()
            .filter_map(|event| event.body["name"].as_str().map(str::to_owned))
            .collect()
    };
    assert_eq!(
        names(stub.events().await),
        HashSet::from([
            "Footing 40' Z1 · Dravr".to_owned(),
            "Steady 50 · Dravr".to_owned()
        ]),
        "bug: a credited athlete's workouts end with the credit"
    );
    let plan = fixture.ok("get_training_plan", json!({})).await?;
    assert_eq!(
        plan["calendar"]["stale"].as_bool(),
        Some(false),
        "bug: the review reads the credited entries as written: {}",
        plan["calendar"]
    );

    repos
        .workout_preferences
        .set_workout_preferences(
            fixture.user_id,
            WorkoutPreferencesUpdate {
                credit_dravr: Some(false),
            },
        )
        .await?;
    let off = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(off["updated"].as_u64(), Some(2), "got: {off}");
    assert_eq!(
        names(stub.events().await),
        HashSet::from(["Footing 40' Z1".to_owned(), "Steady 50".to_owned()]),
        "bug: switching the credit off takes it off the calendar"
    );

    let again = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(again["unchanged"].as_u64(), Some(2), "got: {again}");
    assert_eq!(again["updated"].as_u64(), Some(0), "got: {again}");
    Ok(())
}

/// A single prescription for a credited athlete carries the credit too, after
/// its title is cut to the gist.
#[tokio::test]
async fn a_credited_athletes_prescription_ends_with_dravr() -> Result<()> {
    let stub = stub_live(6300).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;

    let resp = fixture
        .prescribe(json!({ "session": trail_session(), "date": "2026-09-17" }))
        .await?;
    assert!(resp.success, "session push must succeed: {:?}", resp.error);
    let names: Vec<String> = stub
        .events()
        .await
        .iter()
        .filter_map(|event| event.body["name"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        names,
        ["Trail technique — montées 55 · Dravr"],
        "bug: a credited prescription's title ends with the credit"
    );
    Ok(())
}

/// A tenant that switched `push_training_plan` off writes no calendar on a
/// save either: the save lands and says the push was refused, and why.
#[tokio::test]
async fn a_tenant_that_switched_the_push_off_keeps_its_saves_off_the_calendar() -> Result<()> {
    let stub = stub_live(8000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;
    fixture
        .executor
        .resources
        .tool_selection()
        .set_tool_override(
            fixture.tenant,
            "push_training_plan",
            false,
            fixture.user_id,
            None,
        )
        .await?;

    let saved = fixture.ok("save_training_plan", two_runs(monday)).await?;
    assert_eq!(saved["weeks_saved"], 1, "the save lands: {saved}");
    // A tenant that switched the push off is not told so on every save
    // (Phil, 2026-11-12): the reply says nothing about the calendar.
    assert!(
        saved.get("calendar_push").is_none(),
        "a switched-off push is not relayed on each save: {saved}"
    );
    assert!(
        stub.requests().await.is_empty(),
        "bug: a switched-off push reached the calendar"
    );
    assert!(
        fixture.live().await.is_empty(),
        "bug: a switched-off push recorded a live ledger row"
    );
    Ok(())
}

#[tokio::test]
async fn an_athlete_with_no_calendar_saves_without_a_word_about_one() -> Result<()> {
    let stub = stub_live(7000).await;
    // Strava-connected only: nothing Dravr writes a calendar on.
    let fixture = Box::pin(fixture(&stub.base_url, false)).await?;
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;

    let saved = fixture.ok("save_training_plan", two_runs(monday)).await?;
    assert_eq!(saved["weeks_saved"], 1, "got: {saved}");
    assert!(
        saved.get("calendar_push").is_none(),
        "an athlete without a calendar is not told about one: {saved}"
    );
    assert_eq!(
        stub.requests().await.len(),
        0,
        "no calendar was called for an athlete who holds none"
    );
    Ok(())
}

#[tokio::test]
async fn a_save_never_calls_a_calendar_that_would_refuse_it() -> Result<()> {
    let stub = stub_refusing("HTTP/1.1 503 Service Unavailable").await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;

    let saved = fixture.ok("save_training_plan", two_runs(monday)).await?;
    assert!(
        saved.get("calendar_push").is_none(),
        "bug: the athlete's own save tried a push: {saved}"
    );
    // The week is saved, and nothing met the refusing calendar.
    let plan = fixture.ok("get_training_plan", json!({})).await?;
    assert!(
        plan.to_string().contains("Steady 50"),
        "the save stands: {plan}"
    );
    assert_eq!(
        fixture.live().await.len(),
        0,
        "nothing is recorded as live on a calendar that refused"
    );
    Ok(())
}

// ── A plan saved in batches in one chat turn (carnet#1702, carnet#1841) ────

/// The executor of one chat turn over the fixture's resources: its turn token
/// and the turn ask the pipeline scopes before it builds one — answering the
/// athlete's message `asked`, or a prompt the platform composed with none.
fn chat_turn_executor(fixture: &Fixture, turn: &str, asked: Option<&str>) -> UniversalToolExecutor {
    let ask = TurnAsk {
        turn_id: turn.to_owned(),
        user_message_id: asked.map(str::to_owned),
        asked_privately: false,
    };
    TURN_ASK.sync_scope(Some(ask), || {
        UniversalToolExecutor::new(Arc::clone(&fixture.executor.resources))
            .with_scopes(OAuthScope::self_grant())
            .with_turn_token(turn.to_owned())
    })
}

/// `tool` called with `params` on `executor`, as the fixture's athlete.
async fn run_on(
    executor: &UniversalToolExecutor,
    fixture: &Fixture,
    tool: &str,
    params: Value,
) -> Result<UniversalResponse> {
    Ok(executor
        .execute_tool(UniversalRequest {
            tool_name: tool.to_owned(),
            parameters: params,
            user_id: fixture.user_id.to_string(),
            protocol: "chat".to_owned(),
            tenant_id: Some(fixture.tenant_str()),
        })
        .await?)
}

/// What the turn under `key` has spent: its destructive charges and writes.
fn spent(fixture: &Fixture, key: &TurnKey) -> (u16, u16) {
    fixture
        .executor
        .resources
        .guardian_turns()
        .decide_and_reserve(
            key,
            SecurityLabels::empty(),
            false,
            |state: &TurnState| (state.destructive_count(), state.write_count()),
            |_| CallFate::Unchanged,
        )
        .0
}

/// Four batches of one plan, saved in one chat turn, each a week of two runs.
async fn save_four_batches(
    fixture: &Fixture,
    executor: &UniversalToolExecutor,
    monday: CivilDate,
) -> Result<Vec<Value>> {
    let mut replies = Vec::new();
    for batch in 0..4 {
        let saved = run_on(
            executor,
            fixture,
            "save_training_plan",
            two_runs(monday + Elapsed::weeks(batch)),
        )
        .await?;
        assert!(
            saved.success,
            "bug: batch {} of one plan was refused: {:?}",
            batch + 1,
            saved.error
        );
        replies.push(saved.result.expect("result payload"));
    }
    Ok(replies)
}

#[tokio::test]
async fn an_asked_for_plan_saved_in_four_batches_sends_nothing_until_the_athlete_sends_it(
) -> Result<()> {
    let stub = stub_live(9000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;
    let turn = format!("batched-plan-{}", Uuid::new_v4());
    let key = TurnKey::new(Some(fixture.tenant.as_uuid()), turn.clone());
    let executor = chat_turn_executor(&fixture, &turn, Some("athlete-message"));

    for saved in save_four_batches(&fixture, &executor, monday).await? {
        assert!(
            saved.get("calendar_push").is_none() && saved.get("draft").is_none(),
            "bug: the athlete's asked-for save is live and pushes nothing: {saved}"
        );
        assert!(
            saved["message"]
                .as_str()
                .is_some_and(|message| message.contains("Nothing was sent")),
            "bug: the reply says nothing was sent: {saved}"
        );
    }
    assert!(
        stub.requests().await.is_empty(),
        "bug: an athlete's own save reached the calendar (Phil, 2026-11-26)"
    );
    assert_eq!(
        spent(&fixture, &key),
        (0, 4),
        "four writes, and no destructive charge: nothing reached a calendar"
    );

    // The athlete's yes to sending it: one push, one destructive charge.
    let ran = run_on(&executor, &fixture, "push_training_plan", json!({})).await?;
    assert!(ran.success, "the athlete's send runs: {:?}", ran.error);
    let report = ran.result.expect("push report");
    assert_eq!(report["created"].as_u64(), Some(8), "got: {report}");
    assert_eq!(stub.events().await.len(), 8, "every saved day is on it");
    assert_eq!(fixture.live().await.len(), 8, "one ledger row per day");
    assert_eq!(
        spent(&fixture, &key),
        (1, 5),
        "the send is the plan's one destructive charge"
    );
    Ok(())
}

#[tokio::test]
async fn an_unasked_save_is_proposed_never_live_and_never_sent() -> Result<()> {
    let stub = stub_live(9200).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;
    let turn = format!("routine-{}", Uuid::new_v4());
    let key = TurnKey::new(Some(fixture.tenant.as_uuid()), turn.clone());
    // A turn the platform composed answers no message of the athlete's.
    let executor = chat_turn_executor(&fixture, &turn, None);
    let saved = run_on(
        &executor,
        &fixture,
        "save_training_plan",
        two_runs(monday + Elapsed::weeks(5)),
    )
    .await?;
    assert!(saved.success, "{:?}", saved.error);
    let saved = saved.result.expect("result payload");
    assert_eq!(
        saved["draft"], true,
        "bug: an unasked save lands in the athlete's own overlay: {saved}"
    );
    assert!(
        saved["message"]
            .as_str()
            .is_some_and(|message| message.contains("Proposed to the athlete")),
        "bug: the reply says it is a proposal: {saved}"
    );
    let live_weeks = fixture.live_week_starts().await;
    assert!(
        !live_weeks.contains(&(monday + Elapsed::weeks(5)).to_string()),
        "bug: an unasked save reached the live plan: {live_weeks:?}"
    );
    assert!(stub.requests().await.is_empty(), "no calendar was called");
    assert_eq!(spent(&fixture, &key), (0, 1), "a proposal spends no charge");

    // An outline nobody asked for is refused: accepting works date by date.
    let outline = run_on(
        &executor,
        &fixture,
        "save_training_plan",
        json!({ "outline": {
            "goal_race": { "name": "Unasked", "date": "2027-05-16", "discipline": "run",
                           "priority": "A" },
            "strategy": "an unasked re-lay",
        } }),
    )
    .await;
    match outline {
        Err(refused) => assert!(
            refused.to_string().contains("an outline is not a date"),
            "{refused}"
        ),
        Ok(written) => panic!("bug: an unasked outline was written: {:?}", written.result),
    }
    Ok(())
}

#[tokio::test]
async fn an_athlete_with_no_calendar_saves_four_batches_in_one_turn() -> Result<()> {
    let stub = stub_live(9500).await;
    // Strava-connected only: nothing Dravr writes a calendar on.
    let fixture = Box::pin(fixture(&stub.base_url, false)).await?;
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;
    let turn = format!("batched-plan-{}", Uuid::new_v4());
    let key = TurnKey::new(Some(fixture.tenant.as_uuid()), turn.clone());
    let executor = chat_turn_executor(&fixture, &turn, Some("athlete-message"));

    for saved in save_four_batches(&fixture, &executor, monday).await? {
        assert!(
            saved.get("calendar_push").is_none(),
            "an athlete without a calendar is not told about one: {saved}"
        );
    }
    assert_eq!(
        spent(&fixture, &key),
        (0, 4),
        "bug: a save that reached no calendar spent a destructive charge"
    );
    assert!(stub.requests().await.is_empty(), "no calendar was called");
    Ok(())
}

// ── The athlete's own « Envoyer » (carnet#1841) ────────────────────────────

/// The athlete's own context, as their Plan tab's routes build it.
fn own_context(fixture: &Fixture) -> ToolExecutionContext {
    ToolExecutionContext::new(
        fixture.user_id,
        Some(fixture.tenant),
        Arc::clone(&fixture.executor.resources),
        AuthMethod::JwtBearer,
    )
}

/// The athlete's live weeks, as the send is judged on them.
async fn own_live_weeks(fixture: &Fixture) -> Vec<PlanWeek> {
    let repos = fixture.executor.resources.repos();
    let (tenant, user) = (fixture.tenant_str(), fixture.user_id.to_string());
    let plan = repos
        .training_plans
        .get_active_plan(&tenant, &user)
        .await
        .expect("read the live plan")
        .expect("a live plan");
    repos
        .training_plans
        .list_plan_weeks(&tenant, &user, &plan.id, false)
        .await
        .expect("read the live weeks")
}

#[tokio::test]
async fn the_send_review_names_an_entry_edited_on_the_provider_and_the_send_replaces_it_only_when_asked(
) -> Result<()> {
    let stub = stub_live(9700).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    lay_season(&fixture, monday).await;
    fixture.ok("save_training_plan", two_runs(monday)).await?;
    let context = own_context(&fixture);
    let today = Timestamp::now().utc_date();

    // The first send puts both runs on the calendar.
    let first = send_own_plan(&context, &[])
        .await?
        .expect("the first send runs");
    assert_eq!(first.created, 2, "got: {first:?}");

    // The athlete edits Monday's run on Intervals.icu, and their plan
    // changes it too.
    let monday_key = CalendarKey::plan_day(fixture.user_id, monday, 0);
    let edited = stub.event_by_key(&monday_key).await.expect("Monday's run");
    stub.touch(edited.id, Timestamp::now() + Elapsed::hours(1))
        .await;
    fixture
        .save_weeks(
            false,
            &[(
                monday,
                "",
                // Edited and added from the Plan tab: each carries its mark.
                vec![
                    PlannedDay {
                        coach_original: Some(Box::new(planned(
                            monday,
                            "run",
                            "Tempo 45",
                            Some(45),
                            "Z3",
                        ))),
                        ..planned(monday, "run", "Easy 60", Some(60), "Z1")
                    },
                    planned(
                        monday + Elapsed::days(2),
                        "run",
                        "Steady 50",
                        Some(50),
                        "Z2",
                    ),
                    PlannedDay {
                        coach_added: true,
                        ..planned(
                            monday + Elapsed::days(3),
                            "run",
                            "Strides 30",
                            Some(30),
                            "Z2",
                        )
                    },
                ],
            )],
        )
        .await;
    let weeks = own_live_weeks(&fixture).await;

    let review = review_own_send(&context, &weeks, today)
        .await?
        .expect("the review reads the calendar");
    assert_eq!(
        review.edited_on_provider,
        [monday_key.as_str()],
        "bug: the review names the entry the athlete edited on the provider"
    );

    // Sent as it stands, the edited entry is left alone.
    let kept = send_own_plan(&context, &[]).await?.expect("the send runs");
    assert_eq!(kept.updated, 0, "got: {kept:?}");
    assert_eq!(
        kept.skipped
            .iter()
            .map(|entry| entry.date)
            .collect::<Vec<_>>(),
        [monday],
        "bug: the edited entry was overwritten without « Remplacer »: {kept:?}"
    );
    // The send clears the mark of the session it put on the calendar and
    // keeps the one it left alone (Phil, 2026-11-27).
    let marks: Vec<(String, bool)> = own_live_weeks(&fixture)
        .await
        .iter()
        .flat_map(|week| week.days.iter())
        .map(|day| {
            (
                day.date.clone(),
                day.coach_original.is_some() || day.coach_added,
            )
        })
        .collect();
    assert!(
        marks.contains(&(monday.to_string(), true)),
        "bug: the skipped session lost its mark: {marks:?}"
    );
    assert!(
        marks.contains(&((monday + Elapsed::days(3)).to_string(), false)),
        "bug: the sent session kept its mark: {marks:?}"
    );

    // « Remplacer » on Monday overwrites it.
    let replaced = send_own_plan(&context, &[monday])
        .await?
        .expect("the send runs");
    assert_eq!(replaced.updated, 1, "got: {replaced:?}");
    assert!(replaced.skipped.is_empty(), "got: {replaced:?}");

    let sends = fixture
        .executor
        .resources
        .repos()
        .plan_change_events
        .list_plan_changes(&PlanChangeQuery {
            tenant: fixture.tenant,
            athlete: fixture.user_id,
            coach: fixture.user_id,
            before: None,
            limit: 10,
        })
        .await?;
    assert!(
        sends
            .iter()
            .any(|event| event.kind == PlanChangeKind::Send
                && event.source == PlanChangeSource::Athlete),
        "bug: a send is recorded in the athlete's own history: {sends:?}"
    );
    Ok(())
}

// ── Cooperative cancellation (MCP task handle) ─────────────────────────────

/// A cancel raised before the entry loop stops the push before ANY provider
/// write — and, critically, before the removal pass: a cut-short run's
/// `wanted` set is incomplete, so falling through to removal would bulk-delete
/// calendar entries the plan still wants. The follow-up push then reconciles
/// everything the cancelled run left, proving a partial run is always
/// recoverable.
#[tokio::test]
async fn a_cancelled_push_writes_nothing_and_never_reaches_the_removal_pass() -> Result<()> {
    let stub = stub_live(4000).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    let d = |offset: i64| monday + Elapsed::days(offset);

    // Two sessions (no week focus → no note entry), pushed to completion.
    fixture
        .save_weeks(
            true,
            &[(
                d(0),
                "",
                vec![
                    planned(d(0), "vélo", "Endurance", Some(60), "Z2"),
                    planned(d(2), "run", "Easy run", Some(40), ""),
                ],
            )],
        )
        .await;
    let report = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(report["created"].as_u64(), Some(2), "got: {report}");

    // Adjust the plan: day 0 changes (a pending update), day 2 becomes rest
    // (its calendar entry becomes removable on the next push).
    fixture
        .save_weeks(
            false,
            &[(
                d(0),
                "",
                vec![
                    planned(d(0), "vélo", "Endurance, easier", Some(45), "Z1"),
                    rest_day(d(2)),
                ],
            )],
        )
        .await;

    // Cancelled push: the report says so, nothing lands, nothing is removed.
    let lines_before = stub.request_lines().await.len();
    let flag = Arc::new(AtomicBool::new(true));
    let report = scoped_with_cancel_flag(flag, fixture.ok("push_training_plan", json!({}))).await?;
    assert_eq!(report["cancelled"].as_bool(), Some(true), "got: {report}");
    assert_eq!(report["created"].as_u64(), Some(0));
    assert_eq!(report["updated"].as_u64(), Some(0));
    assert_eq!(report["removed"].as_u64(), Some(0));
    let lines = stub.request_lines().await;
    let new_lines = &lines[lines_before..];
    assert!(
        new_lines.len() == 1 && new_lines[0].starts_with("GET "),
        "a cancelled push reads the window and writes nothing; got: {new_lines:?}"
    );
    assert_eq!(fixture.live().await.len(), 2, "both ledger rows stay live");
    assert_eq!(stub.events().await.len(), 2, "both calendar entries stay");

    // The next (uncancelled) push converges: one update, one removal.
    let report = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(report["cancelled"].as_bool(), Some(false), "got: {report}");
    assert_eq!(report["updated"].as_u64(), Some(1));
    assert_eq!(report["removed"].as_u64(), Some(1));
    assert_eq!(fixture.live().await.len(), 1);
    assert_eq!(stub.events().await.len(), 1);
    Ok(())
}

/// A cancel that lands while the push is mid-loop stops it at the next entry
/// boundary: the entry whose write already started finishes (cancellation is
/// cooperative, never mid-write), everything after it is left for the next
/// push, which completes the plan without duplicating what landed.
#[tokio::test]
async fn a_mid_push_cancel_stops_between_entries_and_the_next_push_finishes() -> Result<()> {
    let flag = Arc::new(AtomicBool::new(false));
    let stub = stub_cancelling_after_writes(5000, Arc::clone(&flag), 1).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    let d = |offset: i64| monday + Elapsed::days(offset);

    // Three sessions; the stub raises the flag when the first create lands,
    // so the loop notices at the second entry's head.
    fixture
        .save_weeks(
            true,
            &[(
                d(0),
                "",
                vec![
                    planned(d(0), "vélo", "Endurance", Some(60), "Z2"),
                    planned(d(2), "run", "Intervals", Some(50), ""),
                    planned(d(4), "mtb", "Long ride", Some(120), "Z2"),
                ],
            )],
        )
        .await;

    let report = scoped_with_cancel_flag(
        Arc::clone(&flag),
        fixture.ok("push_training_plan", json!({})),
    )
    .await?;
    assert_eq!(report["cancelled"].as_bool(), Some(true), "got: {report}");
    assert_eq!(report["created"].as_u64(), Some(1), "got: {report}");
    let lines = stub.request_lines().await;
    assert_eq!(
        lines.iter().filter(|l| l.starts_with("POST ")).count(),
        1,
        "exactly the one in-flight create landed; got: {lines:?}"
    );

    // The next push finishes the plan: the landed entry reads as unchanged,
    // the two never reached are created — no duplicates, no removals.
    let report = fixture.ok("push_training_plan", json!({})).await?;
    assert_eq!(report["cancelled"].as_bool(), Some(false), "got: {report}");
    assert_eq!(report["created"].as_u64(), Some(2), "got: {report}");
    assert_eq!(report["unchanged"].as_u64(), Some(1));
    assert_eq!(report["removed"].as_u64(), Some(0));
    assert_eq!(stub.events().await.len(), 3);
    Ok(())
}

/// A plan stamped first-party-only is refused over MCP and A2A, exactly as
/// reading it is, before the provider is called and before any ledger row is
/// written; the athlete's own app still pushes it (carnet#901).
#[tokio::test]
async fn a_first_party_only_plan_is_not_pushed_over_an_external_transport() -> Result<()> {
    let stub = stub_live(1).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let monday = next_plan_monday();
    fixture
        .save_weeks_stamped(
            PlanAuthor::none(),
            true,
            &[(
                monday,
                "",
                vec![planned(
                    monday,
                    "run",
                    "Strava-built easy run",
                    Some(30),
                    "Z1",
                )],
            )],
            TransportPolicy::FirstPartyOnly,
        )
        .await;

    for transport in [Transport::McpHttp, Transport::A2a] {
        let refused = fixture
            .execute_over(transport, "push_training_plan", json!({}))
            .await?;
        assert!(!refused.success, "{transport:?} must be refused");
        let text = refused.result.as_ref().map_or_default(Value::to_string);
        assert!(
            text.contains("_unavailable_over_this_interface"),
            "{transport:?}: {text}"
        );
        assert!(!text.contains("Strava-built"), "{transport:?}: {text}");
    }
    assert!(
        stub.requests().await.is_empty(),
        "the calendar provider must not be called"
    );
    assert!(
        fixture.ledger().await.is_empty(),
        "no ledger row is written"
    );

    let report = fixture
        .execute_over(Transport::WebApp, "push_training_plan", json!({}))
        .await?;
    assert!(
        report.success,
        "the athlete's own app pushes: {:?}",
        report.error
    );
    let report = report.result.expect("result payload");
    assert_eq!(report["created"].as_u64(), Some(1), "{report}");
    assert_eq!(stub.events().await.len(), 1);
    Ok(())
}

/// carnet#901: a workout a turn derives after reading first-party-only data
/// does not leave over an external transport. The gate in `prescribe_workout`
/// is the one `push_training_plan` applies to a stored plan, applied to what
/// the call itself derives: reachable whenever the derivation it runs in has
/// served such data and its executor serves an external transport.
#[tokio::test]
async fn a_workout_derived_from_first_party_only_data_is_not_pushed_over_an_external_transport(
) -> Result<()> {
    let stub = stub_live(4_242).await;
    let fixture = Box::pin(fixture(&stub.base_url, true)).await?;
    let prescription = json!({ "template_slug": "long_run_z2", "date": "2026-09-15" });

    for transport in [Transport::McpHttp, Transport::A2a] {
        let tainted = ai_scope::Provenance::new();
        tainted.mark();
        let refused = ai_scope::tracking(
            tainted,
            fixture.execute_over(transport, "prescribe_workout", prescription.clone()),
        )
        .await?;
        assert!(!refused.success, "{transport:?} must be refused");
        let text = refused.result.as_ref().map_or_default(Value::to_string);
        assert!(
            text.contains("_unavailable_over_this_interface"),
            "{transport:?}: {text}"
        );
    }
    assert!(
        stub.requests().await.is_empty(),
        "the calendar provider must not be called"
    );
    assert!(
        fixture.ledger().await.is_empty(),
        "no ledger row is written"
    );

    // The same external call over a derivation that served nothing
    // first-party-only pushes: the refusal above is the provenance gate.
    let open = fixture
        .execute_over(
            Transport::McpHttp,
            "prescribe_workout",
            prescription.clone(),
        )
        .await?;
    assert!(open.success, "an untainted call pushes: {:?}", open.error);

    // And the athlete's own app pushes even a tainted derivation.
    let tainted = ai_scope::Provenance::new();
    tainted.mark();
    let own_app = ai_scope::tracking(
        tainted,
        fixture.execute_over(Transport::WebApp, "prescribe_workout", prescription),
    )
    .await?;
    assert!(
        own_app.success,
        "the athlete's own app pushes: {:?}",
        own_app.error
    );
    assert_eq!(
        stub.events().await.len(),
        2,
        "only the untainted call and the athlete's own app reach the calendar"
    );
    assert_eq!(
        fixture.ledger().await.len(),
        2,
        "the two pushed prescriptions are recorded"
    );
    Ok(())
}
