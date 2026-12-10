// ABOUTME: A human coach reads a linked athlete's Intervals.icu planned calendar with get_planned_workouts(athlete=…)
// ABOUTME: Pins the coach's key at the athlete's path, the hidden drafts the coach alone sees, each refusal before any read, and the link's reactions
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(all(feature = "provider-intervals-icu", feature = "tools-data"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! A group's human coach names a coached athlete with `athlete=` on
//! `get_planned_workouts` and reads that athlete's Intervals.icu calendar
//! through the coach's own API key, at the athlete's path: the path a link
//! the athlete confirmed names, or the athlete's own Intervals.icu id when
//! they connect it themselves (carnet#1055). The read needs no consent beyond
//! the athlete's sharing with the coach (carnet#1066): every athlete here
//! keeps `calendar_write` off.
//!
//! The coach is the reader, so the sessions the coach hides from the athlete
//! come back titled "Hidden from athlete: …", while the athlete's own read of
//! the same calendar, through the same link, leaves them out.
//!
//! Intervals.icu is a loopback stand-in (a test double, per the repo's mock
//! rule: the real provider's wire shape is pinned by
//! `intervals_icu_delegated_read_test` in pierre-providers) that records the
//! path and key of every request. Every refusal is asserted with no call to
//! any athlete's calendar.

use crate::common;
use crate::common::{offline_provider_config, offline_provider_registry};
use crate::helpers::coach_roster_fixtures::plan_with_days;
use secrecy::SecretString;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use common::{create_test_server_resources, create_test_user_with_plan, in_web_turn};
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp, Zone};
use dravr_tronc::mcp::tool::{McpTool, ToolContext};
use pierre_config::coach_home::CoachHomeConfig;
use pierre_core::constants::oauth::providers::INTERVALS_ICU;
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
};
use pierre_core::models::{
    ActivityBuilder, ConnectionStatus, ConnectionType, DataSource, DelegatedConnection, DeviceType,
    RosterAthlete, SportType, StoredRecoveryMetrics, TenantId, UserOAuthToken, API_KEY_TOKEN_TYPE,
};
use pierre_core::transport::Transport;
use pierre_database::repositories::{CoachReadClass, WellnessWriteMode};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_providers::ai_scope::{self, serve_over};
use pierre_services::coached_athlete::coached_athlete_access;
use pierre_services::missed_sessions::PlannedVsDone;
use pierre_test_support::delegation::{create_group_agent, grant_coach_access};
use pierre_tool_runtime::context::{CONVERSATION_ID, TURN_DIRECT_MESSAGE};
use pierre_tool_runtime::implementations::planned_workouts::GetPlannedWorkoutsTool;
use pierre_tool_runtime::missed_session_check::{check_sessions, MissedCheckRequest};
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use uuid::Uuid;

const COACH_EMAIL: &str = "coach@planned-read.test";
/// The coach's own Intervals.icu athlete id.
const COACH_ATHLETE: &str = "i100";
/// The coach's API key, the one the stand-in honours.
const COACH_KEY: &str = "coach-key";

/// One request the stand-in received.
#[derive(Debug, Clone)]
struct Hit {
    path: String,
    key: String,
}

/// The stand-in's record and what it answers.
#[derive(Clone, Default)]
struct Api {
    hits: Arc<Mutex<Vec<Hit>>>,
    /// The athlete ids the coach's roster lists beside the coach's own.
    roster: Arc<Mutex<Vec<String>>>,
    /// Athletes the coach's key may no longer read: their calendar answers
    /// 403, as Intervals.icu answers for an athlete off the coach's roster.
    off_roster: Arc<Mutex<HashSet<String>>>,
    /// Whether the coach's key has stopped working, as a regenerated key
    /// does: every request is then refused as unauthenticated.
    dead: Arc<AtomicBool>,
    /// The calendar and pairing to answer instead of [`calendar`] and the
    /// default pairing, when a test sets them.
    week: Arc<Mutex<Option<(Value, Value)>>>,
}

impl Api {
    /// Record a request to `path`, returning whether its key is the
    /// coach's, live.
    fn record(&self, path: String, headers: &HeaderMap) -> bool {
        let key = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Basic "))
            .and_then(|encoded| STANDARD.decode(encoded).ok())
            .and_then(|pair| String::from_utf8(pair).ok())
            .and_then(|pair| pair.strip_prefix("API_KEY:").map(str::to_owned))
            .unwrap_or_default();
        let coach = key == COACH_KEY && !self.dead.load(Ordering::SeqCst);
        self.hits.lock().unwrap().push(Hit { path, key });
        coach
    }

    fn hits(&self) -> Vec<Hit> {
        self.hits.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.hits.lock().unwrap().clear();
    }

    /// Every call to an athlete's calendar or activities.
    fn calendar_calls(&self) -> Vec<Hit> {
        self.hits()
            .into_iter()
            .filter(|h| h.path.starts_with("/api/v1/athlete/"))
            .collect()
    }

    /// List `athlete` on the coach's roster, as an athlete who lets the
    /// coach's apps reach their data is listed.
    fn list(&self, athlete: &str) {
        self.roster.lock().unwrap().push(athlete.to_owned());
    }

    /// Leave `athlete` off the coach's roster, as Intervals.icu leaves an
    /// athlete who keeps app access to themselves.
    fn unlist(&self, athlete: &str) {
        self.roster.lock().unwrap().retain(|id| id != athlete);
    }

    fn roster_reads(&self) -> usize {
        self.hits()
            .iter()
            .filter(|h| h.path == "/api/v1/athletes")
            .count()
    }
}

type Answer = (StatusCode, Json<Value>);

/// The athlete's calendar: a session they did, a race, one of Dravr's own
/// pushes, and a draft the coach keeps hidden from them, which they did too.
fn calendar() -> Value {
    json!([
        { "id": 42, "category": "WORKOUT", "name": "Threshold 3x10", "type": "Ride",
          "description": "Hold the line.", "start_date_local": "2026-09-29T00:00:00",
          "moving_time": 3600 },
        { "id": 43, "category": "RACE_A", "name": "Fall Classic", "type": "Run",
          "start_date_local": "2026-10-04" },
        { "id": 45, "category": "WORKOUT", "name": "Dravr session",
          "start_date_local": "2026-09-30T00:00:00",
          "external_id": "dravr:plan:4b0f3c1e-8a2d-4f6b-9c3e-2d1a7e5f9b10:2026-09-30:0" },
        { "id": 46, "category": "WORKOUT", "name": "Coach draft", "type": "Ride",
          "hide_from_athlete": true, "start_date_local": "2026-10-01T00:00:00" }
    ])
}

/// The coach's roster: their own entry, whose email binds the key to the
/// coach, and each athlete listed, with Coach access.
async fn athletes_route(State(api): State<Api>, headers: HeaderMap) -> Answer {
    if !api.record("/api/v1/athletes".to_owned(), &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    let mut roster = vec![json!({ "id": COACH_ATHLETE, "name": "Casey", "email": COACH_EMAIL })];
    roster.extend(api.roster.lock().unwrap().iter().map(|athlete| {
        json!({
            "id": athlete,
            "name": "Roster Name",
            "email": format!("{athlete}@planned-read.test"),
            "icu_permission": "WRITE",
        })
    }));
    (StatusCode::OK, Json(Value::Array(roster)))
}

async fn events_route(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(athlete): Path<String>,
) -> Answer {
    if !api.record(format!("/api/v1/athlete/{athlete}/events"), &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    if api.off_roster.lock().unwrap().contains(&athlete) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    let week = api
        .week
        .lock()
        .unwrap()
        .as_ref()
        .map(|(events, _)| events.clone());
    (StatusCode::OK, Json(week.unwrap_or_else(calendar)))
}

/// The pairing, null values left out as `fields=` leaves them.
async fn activities_route(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(athlete): Path<String>,
) -> Answer {
    if !api.record(format!("/api/v1/athlete/{athlete}/activities"), &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    let week = api
        .week
        .lock()
        .unwrap()
        .as_ref()
        .map(|(_, pairing)| pairing.clone());
    (
        StatusCode::OK,
        Json(week.unwrap_or_else(|| {
            json!([
                { "id": "i101", "paired_event_id": 42 },
                { "id": "i102", "paired_event_id": 46 },
                { "id": "i103" }
            ])
        })),
    )
}

async fn spawn_api(api: Api) -> String {
    let app = Router::new()
        .route("/api/v1/athletes", get(athletes_route))
        .route("/api/v1/athlete/{athlete}/events", get(events_route))
        .route(
            "/api/v1/athlete/{athlete}/activities",
            get(activities_route),
        )
        .with_state(api);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

#[derive(Debug, Clone, Copy)]
struct Person {
    id: Uuid,
    tenant: TenantId,
}

struct World {
    res: Arc<ServerContext>,
    api: Api,
    owner: Person,
    coach: Person,
    /// The group the coach coaches.
    group: CoachingGroup,
    /// The agent the coach's direct chat answers as.
    coach_agent: String,
}

/// A verified user whose email is `email` and display name `name`, in a
/// tenant of their own.
async fn person(res: &Arc<ServerContext>, email: &str, name: &str) -> Person {
    let (id, _, tenant) = create_test_user_with_plan(&res.agent.database, email, "professional")
        .await
        .unwrap();
    let repos = &res.common.repos;
    repos.users.update_display_name(id, name).await.unwrap();
    repos.email_verification.mark_verified(id).await.unwrap();
    Person { id, tenant }
}

/// `who`'s own Intervals.icu API key, for account `athlete`, with the
/// connection a linked key registers.
async fn connect_intervals(repos: &RepositoryRegistry, who: Person, key: &str, athlete: &str) {
    let now = Timestamp::now();
    repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id: who.id,
            tenant_id: who.tenant.to_string(),
            provider: INTERVALS_ICU.to_owned(),
            access_token: SecretString::from(key.to_owned()),
            refresh_token: None,
            token_type: API_KEY_TOKEN_TYPE.to_owned(),
            expires_at: None,
            scope: None,
            provider_user_id: Some(athlete.to_owned()),
            oauth_app_client_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    repos
        .provider_connections
        .register_connection(
            who.id,
            who.tenant,
            INTERVALS_ICU,
            &ConnectionType::Manual,
            None,
        )
        .await
        .unwrap();
}

/// An active group `owner` owns and `coach` coaches.
async fn coached_group(
    res: &Arc<ServerContext>,
    owner: Person,
    coach: Person,
    name: &str,
) -> CoachingGroup {
    let repos = &res.common.repos;
    let agent_id = create_group_agent(repos, owner.id, owner.tenant)
        .await
        .unwrap();
    let now = Timestamp::now();
    let group = repos
        .groups
        .create_group(
            owner.tenant,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: owner.tenant.to_string(),
                name: name.to_owned(),
                description: None,
                agent_id,
                owner_id: owner.id,
                coach_user_id: None,
                peer_data_sharing: false,
                respond_mode: GroupRespondMode::default(),
                digest_mode: GroupDigestMode::Off,
                max_members: 20,
                is_active: true,
                channel_type: None,
                channel_chat_id: None,
                chat_connection: None,
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .unwrap();
    grant_coach_access(repos, coach.id).await.unwrap();
    assert!(repos
        .groups
        .set_group_coach_user(&group.id.to_string(), Some(coach.id), owner.tenant)
        .await
        .unwrap());
    group
}

impl World {
    /// A server whose Intervals.icu calls go to the stand-in; a group the
    /// coach coaches; the coach's own Intervals.icu key.
    async fn new() -> Self {
        let api = Api::default();
        let base = spawn_api(api.clone()).await;
        let resources = create_test_server_resources().await.unwrap();
        let mut registry = offline_provider_registry();
        let mut config = offline_provider_config(INTERVALS_ICU).unwrap();
        config.api_base_url = base;
        registry.set_default_config(INTERVALS_ICU, config);
        let mut context = (*resources).clone();
        context.fitness.provider_registry = Arc::new(registry);
        let res = Arc::new(context);

        let owner = person(&res, "owner@planned-read.test", "Olive Owner").await;
        let coach = person(&res, COACH_EMAIL, "Casey Coach").await;
        let repos = &res.common.repos;
        connect_intervals(repos, coach, COACH_KEY, COACH_ATHLETE).await;
        let coach_agent = create_group_agent(repos, coach.id, coach.tenant)
            .await
            .unwrap();
        let group = coached_group(&res, owner, coach, "Tempo Squad").await;
        Self {
            res,
            api,
            owner,
            coach,
            group,
            coach_agent,
        }
    }

    fn repos(&self) -> &RepositoryRegistry {
        &self.res.common.repos
    }

    /// `who` joins `group`, sharing with its coach or not.
    async fn join(&self, group: &CoachingGroup, who: Person, shares: bool) {
        let now = Timestamp::now();
        self.repos()
            .groups
            .add_member(&GroupMember {
                id: Uuid::new_v4(),
                group_id: group.id,
                user_id: who.id,
                tenant_id: who.tenant.to_string(),
                role: GroupRole::Member,
                peer_sharing_consent: false,
                coach_sharing_consent: shares,
                coach_sharing_consent_at: None,
                coach_consents: CoachConsents::default(),
                consent_given_at: now,
                joined_at: now,
                left_at: None,
                display_name: None,
            })
            .await
            .unwrap();
    }

    /// A member of the coach's group named `name`, sharing with the coach,
    /// on the coach's roster and linked as roster athlete `athlete` through
    /// the coach's key, with calendar writes left off.
    async fn athlete(&self, name: &str, athlete: &str) -> Person {
        let member = person(&self.res, &format!("{athlete}@planned-read.test"), name).await;
        self.join(&self.group, member, true).await;
        self.api.list(athlete);
        self.link(self.coach, &self.group, member, athlete).await;
        member
    }

    /// A confirmed Intervals.icu link of `coach`'s in `group` for roster
    /// athlete `athlete` as `member`, with no per-link consent, and the
    /// connection it registers.
    async fn link(
        &self,
        coach: Person,
        group: &CoachingGroup,
        member: Person,
        athlete: &str,
    ) -> DelegatedConnection {
        let repos = self.repos();
        let proposed = repos
            .delegated_connections
            .propose(&DelegatedConnection::propose(
                INTERVALS_ICU.to_owned(),
                group.id,
                coach.id,
                coach.tenant,
                member.id,
                RosterAthlete::new(athlete, None, Some(format!("{athlete}@planned-read.test"))),
            ))
            .await
            .unwrap()
            .expect("no live link holds this member or athlete yet");
        let link = repos
            .delegated_connections
            .confirm(proposed.id, member.id, member.tenant, Timestamp::now())
            .await
            .unwrap()
            .expect("the proposal names the member");
        repos
            .provider_connections
            .register_connection(
                member.id,
                member.tenant,
                INTERVALS_ICU,
                &ConnectionType::Delegated,
                Some(&json!({ "delegated_connection_id": link.id }).to_string()),
            )
            .await
            .unwrap();
        link
    }

    /// The coach's direct chat: a conversation under their own tenant,
    /// bound to their agent and to no group.
    async fn coach_dm(&self) -> String {
        self.repos()
            .chat
            .create_conversation(
                &self.coach.id.to_string(),
                self.coach.tenant,
                "coach dm",
                "gemini-2.0-flash",
                Some(&self.coach_agent),
                None,
            )
            .await
            .unwrap()
            .id
    }

    /// `get_planned_workouts` as `who` in their own tenant, from Dravr's web
    /// app: its payload, and whether it refused.
    async fn call(&self, who: Person, args: Value) -> (Value, bool) {
        self.call_over(Transport::WebApp, who, args).await
    }

    /// `get_planned_workouts` as `who` in their own tenant, served over
    /// `transport`: its payload, and whether it refused.
    async fn call_over(&self, transport: Transport, who: Person, args: Value) -> (Value, bool) {
        let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(&self.res);
        let ctx = ToolContext::new()
            .with_user(who.id.to_string())
            .with_tenant(who.tenant.to_string())
            .with_auth_method("jwt_bearer");
        let response = serve_over(
            transport,
            in_web_turn(
                &self.res,
                who.id,
                who.tenant,
                GetPlannedWorkoutsTool.execute(&runtime, &ctx, args),
            ),
        )
        .await;
        (
            response
                .structured_content
                .expect("tool result carries structured content"),
            response.is_error,
        )
    }

    /// The coach's read of `athlete`'s calendar over the stand-in's week,
    /// from their direct chat.
    async fn coach_reads(&self, athlete: &str) -> (Value, bool) {
        let conversation = self.coach_dm().await;
        CONVERSATION_ID
            .scope(Some(conversation), self.call(self.coach, week_of(athlete)))
            .await
    }

    /// Whether `member`'s link is still live.
    async fn linked(&self, member: Person) -> bool {
        self.repos()
            .delegated_connections
            .find_active_for_member(member.id, member.tenant, INTERVALS_ICU)
            .await
            .unwrap()
            .is_some()
    }

    /// The status of `who`'s Intervals.icu connection.
    async fn connection_status(&self, who: Person) -> ConnectionStatus {
        self.repos()
            .provider_connections
            .get_for_user(who.id, Some(who.tenant))
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.provider == INTERVALS_ICU)
            .expect("an Intervals.icu connection")
            .status
    }
}

/// The arguments of a read of the stand-in's week, for `athlete`.
fn week_of(athlete: &str) -> Value {
    json!({ "athlete": athlete, "start_date": "2026-09-28", "end_date": "2026-10-04" })
}

/// Each workout's (date, title, completing activity), in the order the model
/// reads them.
fn read(payload: &Value) -> Vec<(String, String, Option<String>)> {
    payload["planned_workouts"]
        .as_array()
        .unwrap_or_else(|| panic!("expected planned workouts, got {payload}"))
        .iter()
        .map(|w| {
            (
                w["date"].as_str().unwrap().to_owned(),
                w["title"].as_str().unwrap().to_owned(),
                w["completed_activity_id"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

fn workout(date: &str, title: &str, done: Option<&str>) -> (String, String, Option<String>) {
    (date.to_owned(), title.to_owned(), done.map(str::to_owned))
}

fn reason(payload: &Value) -> &str {
    payload["reason"]
        .as_str()
        .unwrap_or_else(|| panic!("expected a named refusal, got {payload}"))
}

fn error_text(payload: &Value) -> &str {
    payload["error"]
        .as_str()
        .unwrap_or_else(|| panic!("expected a refusal, got {payload}"))
}

/// A read refusal that names the app-access setting a coach's roster waits
/// on, with the choice that lets a follower read too, and never asks the
/// athlete to make a follower their coach.
fn assert_names_the_read_step(payload: &Value) {
    let text = error_text(payload);
    assert!(
        text.contains("Who can access your data using apps"),
        "bug: the refusal leaves out the app-access setting the coach's roster waits on: \
         {payload}"
    );
    assert!(
        text.contains("Your followers"),
        "bug: the refusal leaves out the choice that lets a follower read: {payload}"
    );
    assert!(
        !text.contains("(not Follower)"),
        "bug: a read refusal asks for the Coach role, which a read does not need: {payload}"
    );
}

#[tokio::test]
async fn a_coach_reads_a_linked_athletes_calendar_hidden_drafts_and_all_with_the_coach_key() {
    let w = World::new().await;
    let alex = w.athlete("Alex Athlete", "i201").await;

    let (payload, refused) = w.coach_reads("Alex").await;
    assert!(!refused, "{payload}");
    assert_eq!(payload["athlete"], "Alex Athlete", "{payload}");
    assert_eq!(payload["providers"], json!(["intervals_icu"]), "{payload}");
    assert_eq!(
        read(&payload),
        [
            workout("2026-09-29", "Threshold 3x10", Some("i101")),
            workout(
                "2026-10-01",
                "Hidden from athlete: Coach draft",
                Some("i102")
            ),
            workout("2026-10-04", "A race: Fall Classic", None),
        ],
        "the coach reads the draft they hide, labelled, and never Dravr's own push"
    );
    let calls = w.api.calendar_calls();
    assert!(!calls.is_empty());
    for call in &calls {
        assert_eq!(call.key, COACH_KEY, "{calls:?}");
        assert!(
            call.path.starts_with("/api/v1/athlete/i201/"),
            "only the athlete's own path is read: {calls:?}"
        );
    }

    // Naming the platform reads the same calendar; naming one that keeps no
    // planned calendar is refused with the ones that do.
    let conversation = w.coach_dm().await;
    let mut named = week_of("Alex");
    named["provider"] = json!("intervals_icu");
    let (narrowed, refused) = CONVERSATION_ID
        .scope(Some(conversation.clone()), w.call(w.coach, named.clone()))
        .await;
    assert!(!refused, "{narrowed}");
    assert_eq!(read(&narrowed), read(&payload));
    named["provider"] = json!("strava");
    let (refusal, refused) = CONVERSATION_ID
        .scope(Some(conversation), w.call(w.coach, named))
        .await;
    assert!(refused, "{refusal}");
    assert!(
        refusal.to_string().contains("intervals_icu"),
        "names the providers that keep a planned calendar: {refusal}"
    );

    // The athlete's own read of the same calendar, through the same link,
    // leaves the coach's draft out.
    w.api.clear();
    let (own, refused) = w
        .call(
            alex,
            json!({ "start_date": "2026-09-28", "end_date": "2026-10-04" }),
        )
        .await;
    assert!(!refused, "{own}");
    assert!(own.get("athlete").is_none(), "{own}");
    assert_eq!(
        read(&own),
        [
            workout("2026-09-29", "Threshold 3x10", Some("i101")),
            workout("2026-10-04", "A race: Fall Classic", None),
        ]
    );
    assert!(w
        .api
        .calendar_calls()
        .iter()
        .all(|call| call.key == COACH_KEY && call.path.starts_with("/api/v1/athlete/i201/")));
}

#[tokio::test]
async fn every_refusal_is_named_and_reaches_no_athletes_calendar() {
    let w = World::new().await;
    let alex = w.athlete("Alex Athlete", "i201").await;
    // An athlete who stopped sharing with the coach.
    let sara = person(&w.res, "i231@planned-read.test", "Sara Stopped").await;
    w.join(&w.group, sara, false).await;
    w.link(w.coach, &w.group, sara, "i231").await;
    // A member with no coaching platform at all.
    let nell = person(&w.res, "nell@planned-read.test", "Nell Nolink").await;
    w.join(&w.group, nell, true).await;
    // An athlete linked through another coach, who is also in this coach's
    // group.
    let blake = person(&w.res, "blake@planned-read.test", "Blake Othercoach").await;
    connect_intervals(w.repos(), blake, "blake-key", "i400").await;
    let other_group = coached_group(&w.res, w.owner, blake, "Other Squad").await;
    let bea = person(&w.res, "i216@planned-read.test", "Bea Elsewhere").await;
    w.join(&other_group, bea, true).await;
    w.join(&w.group, bea, true).await;
    w.link(blake, &other_group, bea, "i216").await;

    let (refusal, refused) = w.coach_reads("Sara").await;
    assert!(refused);
    assert!(
        error_text(&refusal).contains("stopped sharing"),
        "{refusal}"
    );

    let (refusal, refused) = w.coach_reads("Nell").await;
    assert!(refused);
    assert_eq!(reason(&refusal), "not_linked", "{refusal}");
    assert!(error_text(&refusal).contains("propose_athlete_link"));

    let (refusal, refused) = w.coach_reads("Bea").await;
    assert!(refused);
    assert_eq!(
        reason(&refusal),
        "linked_through_another_coach",
        "{refusal}"
    );
    assert!(
        error_text(&refusal).contains("only that coach reads their calendar"),
        "{refusal}"
    );

    // A name no athlete the caller coaches answers to — and a member, who
    // coaches no one, reads no one's calendar.
    let (refusal, refused) = w.coach_reads("Zed").await;
    assert!(refused);
    assert!(
        error_text(&refusal).contains("No athlete matching"),
        "{refusal}"
    );
    let (refusal, refused) = w.call(alex, week_of("Bea")).await;
    assert!(refused);
    assert!(
        error_text(&refusal).contains("No athlete matching"),
        "{refusal}"
    );

    // A group's room is read by every member.
    let (refusal, refused) = CONVERSATION_ID
        .scope(
            Some("a-room-the-coachs-tenant-cannot-resolve".to_owned()),
            w.call(w.coach, week_of("Alex")),
        )
        .await;
    assert!(refused);
    assert_eq!(reason(&refusal), "group_room", "{refusal}");

    // carnet#1422: a row under the coach's own tenant with no group, on a
    // turn other people read — a messaging group chat whose binding failed.
    let shared = w.coach_dm().await;
    let (refusal, refused) = TURN_DIRECT_MESSAGE
        .scope(
            Some(false),
            CONVERSATION_ID.scope(Some(shared), w.call(w.coach, week_of("Alex"))),
        )
        .await;
    assert!(
        refused,
        "the calendar was read into a shared chat: {refusal}"
    );
    assert_eq!(reason(&refusal), "group_room", "{refusal}");

    assert!(
        w.api.calendar_calls().is_empty(),
        "no refusal reached a calendar: {:?}",
        w.api.calendar_calls()
    );
}

#[tokio::test]
async fn an_athlete_off_the_coachs_roster_ends_the_link_on_the_read() {
    let w = World::new().await;
    let gale = w.athlete("Gale Gone", "i240").await;
    w.api.off_roster.lock().unwrap().insert("i240".to_owned());

    let (refusal, refused) = w.coach_reads("Gale").await;
    assert!(refused, "{refusal}");
    assert_eq!(refusal["provider"], "intervals_icu", "{refusal}");
    assert!(
        !w.linked(gale).await,
        "the platform no longer lets the coach read the athlete, so the link ends"
    );

    // The next read finds no link to go through.
    w.api.clear();
    let (refusal, refused) = w.coach_reads("Gale").await;
    assert!(refused, "{refusal}");
    assert!(w.api.calendar_calls().is_empty(), "{:?}", w.api.hits());
}

/// An athlete who keeps app access to themselves on Intervals.icu drops off
/// the coach's roster while their calendar still answers the coach's key: the
/// read is refused before any call, and the live roster read ends the link.
#[tokio::test]
async fn a_linked_athlete_the_roster_no_longer_lists_is_not_read_and_the_link_ends() {
    let w = World::new().await;
    let gale = w.athlete("Gale Gone", "i241").await;
    w.api.unlist("i241");

    let (refusal, refused) = w.coach_reads("Gale").await;
    assert!(refused, "{refusal}");
    assert_eq!(reason(&refusal), "athlete_not_on_roster", "{refusal}");
    assert!(
        error_text(&refusal).contains("not yours to read"),
        "{refusal}"
    );
    assert_names_the_read_step(&refusal);
    assert!(
        w.api.calendar_calls().is_empty(),
        "bug: a calendar the roster no longer lists was read: {:?}",
        w.api.hits()
    );
    assert!(
        !w.linked(gale).await,
        "the live roster read ends a link whose athlete it no longer lists"
    );
}

/// The athlete's own read through their link is gated the same way: the
/// coach's key reads nothing of an athlete its roster no longer lists.
#[tokio::test]
async fn an_athletes_own_read_through_a_link_the_roster_no_longer_lists_ends_it() {
    let w = World::new().await;
    let gale = w.athlete("Gale Gone", "i242").await;
    w.api.unlist("i242");

    let (refusal, refused) = w
        .call(
            gale,
            json!({ "start_date": "2026-09-28", "end_date": "2026-10-04" }),
        )
        .await;
    assert!(refused, "{refusal}");
    assert!(
        refusal.to_string().contains("has ended"),
        "the athlete is told the link ended: {refusal}"
    );
    assert!(
        refusal
            .to_string()
            .contains("Who can access your data using apps"),
        "bug: the athlete is not told the app-access setting the coach's roster waits on: \
         {refusal}"
    );
    assert!(
        w.api.calendar_calls().is_empty(),
        "bug: a calendar the roster no longer lists was read: {:?}",
        w.api.hits()
    );
    assert!(
        !w.linked(gale).await,
        "bug: the live roster read left standing a link whose athlete it no longer lists"
    );
}

/// An athlete who connects Intervals.icu themselves but keeps app access to
/// themselves is off the coach's roster, so the coach's key reads nothing of
/// theirs. Once they let the coach's apps in, the next read goes through at
/// once: the cached roster that left them out is read again, live, never
/// served for its ten minutes.
#[tokio::test]
async fn an_own_connection_athlete_off_the_roster_is_read_once_they_let_the_coach_in() {
    let w = World::new().await;
    own_connection(&w, "Rory Offroster", "i233", true).await;
    w.api.unlist("i233");

    let (refusal, refused) = w.coach_reads("Rory").await;
    assert!(refused, "{refusal}");
    assert_eq!(reason(&refusal), "athlete_not_on_roster", "{refusal}");
    assert_names_the_read_step(&refusal);
    assert!(
        w.api.calendar_calls().is_empty(),
        "bug: a calendar the roster does not list was read: {:?}",
        w.api.hits()
    );
    let reads = w.api.roster_reads();
    assert!(reads > 0, "the refusal came from the roster");

    w.api.list("i233");
    let (payload, refused) = w.coach_reads("Rory").await;
    assert!(!refused, "bug: the cached roster still refused: {payload}");
    assert!(
        read(&payload).contains(&workout(
            "2026-10-01",
            "Hidden from athlete: Coach draft",
            Some("i102")
        )),
        "the coach's key reads the calendar once the roster lists the athlete: {payload}"
    );
    assert!(
        w.api.roster_reads() > reads,
        "the cached roster that left the athlete out was read again, live"
    );
}

#[tokio::test]
async fn a_dead_coach_key_flags_the_coach_and_the_next_read_names_the_reconnect() {
    let w = World::new().await;
    let alex = w.athlete("Alex Athlete", "i201").await;
    w.api.dead.store(true, Ordering::SeqCst);

    let (refusal, refused) = w.coach_reads("Alex").await;
    assert!(refused, "{refusal}");
    assert_eq!(
        w.connection_status(w.coach).await,
        ConnectionStatus::NeedsReauth,
        "the coach's own connection is the one to renew"
    );
    assert_eq!(
        w.connection_status(alex).await,
        ConnectionStatus::Active,
        "never the athlete's"
    );
    assert!(w.linked(alex).await, "a dead coach key ends no link");

    // The next read is refused before any call, telling the coach to
    // reconnect.
    w.api.clear();
    let (refusal, refused) = w.coach_reads("Alex").await;
    assert!(refused, "{refusal}");
    assert_eq!(
        reason(&refusal),
        "coach_platform_reconnect_needed",
        "{refusal}"
    );
    assert!(w.api.calendar_calls().is_empty(), "{:?}", w.api.hits());
}

// ════════════════════════════════════════════════════════════════════════
// An athlete who connects Intervals.icu themselves (carnet#1055)
// ════════════════════════════════════════════════════════════════════════

/// A coached member who connects Intervals.icu with a key of their own, as
/// account `athlete`, on the coach's roster: no link, and no calendar-write
/// consent.
async fn own_connection(w: &World, name: &str, athlete: &str, shares: bool) -> Person {
    let member = person(&w.res, &format!("{athlete}@planned-read.test"), name).await;
    w.join(&w.group, member, shares).await;
    connect_intervals(w.repos(), member, &format!("{athlete}-own-key"), athlete).await;
    w.api.list(athlete);
    member
}

#[tokio::test]
async fn a_coach_reads_an_own_connection_athletes_calendar_through_the_coach_key() {
    let w = World::new().await;
    let owen = own_connection(&w, "Owen Ownkey", "i230", true).await;

    let (payload, refused) = w.coach_reads("Owen").await;
    assert!(!refused, "{payload}");
    assert!(
        read(&payload).contains(&workout(
            "2026-10-01",
            "Hidden from athlete: Coach draft",
            Some("i102")
        )),
        "the coach reads it as their coach, hidden drafts labelled: {payload}"
    );
    let calls = w.api.calendar_calls();
    assert!(!calls.is_empty());
    assert!(
        calls
            .iter()
            .all(|call| call.key == COACH_KEY && call.path.starts_with("/api/v1/athlete/i230/")),
        "the coach's key, at the athlete's own id, never the athlete's key: {calls:?}"
    );
    assert!(
        w.repos()
            .delegated_connections
            .list_live_for_member(owen.id)
            .await
            .unwrap()
            .is_empty(),
        "no link stands behind the read"
    );
    let membership = w
        .repos()
        .groups
        .get_member(&w.group.id.to_string(), owen.id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !membership.coach_consents.calendar_write,
        "a read asks for no calendar-write consent"
    );
}

#[tokio::test]
async fn an_own_connection_athlete_who_stopped_sharing_is_not_read() {
    let w = World::new().await;
    own_connection(&w, "Sam Stopped", "i232", false).await;

    let (refusal, refused) = w.coach_reads("Sam").await;
    assert!(refused, "{refusal}");
    assert!(
        error_text(&refusal).contains("stopped sharing"),
        "{refusal}"
    );
    assert!(w.api.calendar_calls().is_empty(), "{:?}", w.api.hits());
}

#[tokio::test]
async fn a_dead_coach_key_on_an_own_connection_read_flags_the_coach_alone() {
    let w = World::new().await;
    let owen = own_connection(&w, "Owen Ownkey", "i230", true).await;
    w.api.dead.store(true, Ordering::SeqCst);

    let (refusal, refused) = w.coach_reads("Owen").await;
    assert!(refused, "{refusal}");
    assert_eq!(
        w.connection_status(w.coach).await,
        ConnectionStatus::NeedsReauth,
        "the coach's own connection is the one to renew"
    );
    assert_eq!(
        w.connection_status(owen).await,
        ConnectionStatus::Active,
        "never the athlete's own connection"
    );

    w.api.clear();
    let (refusal, refused) = w.coach_reads("Owen").await;
    assert!(refused, "{refusal}");
    assert_eq!(
        reason(&refusal),
        "coach_platform_reconnect_needed",
        "{refusal}"
    );
    assert!(w.api.calendar_calls().is_empty(), "{:?}", w.api.hits());
}

// ════════════════════════════════════════════════════════════════════════
// The missed-session check reads the calendar the coach reaches (carnet#1792)
// ════════════════════════════════════════════════════════════════════════

/// The morning the check runs on.
fn check_day() -> CivilDate {
    CivilDate::from_ymd(2026, 10, 1).unwrap()
}

/// A week on `athlete`'s calendar before [`check_day`].
///
/// The coach's ride on the 24th, done, and on the 26th, not done; and the
/// ride Dravr pushed for the 28th from the athlete's plan, which the calendar
/// paired with nothing.
fn missed_week(athlete: Uuid) -> (Value, Value) {
    let pushed = format!("dravr:plan:{athlete}:2026-09-28:0");
    (
        json!([
            { "id": 61, "category": "WORKOUT", "name": "Endurance", "type": "Ride",
              "start_date_local": "2026-09-24T00:00:00" },
            { "id": 62, "category": "WORKOUT", "name": "Sweet spot", "type": "Ride",
              "start_date_local": "2026-09-26T00:00:00" },
            { "id": 64, "category": "WORKOUT", "name": "Dravr ride", "type": "Ride",
              "start_date_local": "2026-09-28T00:00:00", "external_id": pushed }
        ]),
        json!([{ "id": "i301", "paired_event_id": 61 }, { "id": "i302" }]),
    )
}

/// The coach's missed-session check of `member` on [`check_day`].
async fn missed_check(w: &World, member: Person) -> PlannedVsDone {
    checked_for(w, member, false).await
}

/// The coach's missed-session check of `member` on [`check_day`], read for a
/// model (the morning brief's, over its platform-job transport) when
/// `for_model`.
async fn checked_for(w: &World, member: Person, for_model: bool) -> PlannedVsDone {
    let access = coached_athlete_access(w.repos(), w.coach.id, member.id, w.group.id)
        .await
        .unwrap()
        .expect("the coach coaches the member");
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(&w.res);
    let zone = Zone::utc();
    let thresholds = CoachHomeConfig::default();
    let check = Box::pin(check_sessions(
        &runtime,
        MissedCheckRequest {
            coach: w.coach.id,
            access: &access,
            zone: &zone,
            today: check_day(),
            thresholds: &thresholds,
            plan_read: true,
            surface: "coach_roster",
            outside: false,
            for_model,
        },
    ));
    let checks = if for_model {
        // The brief's own transport, as `morning_brief` declares it: a model
        // read that declared none is treated as external.
        serve_over(Transport::PlatformJob, ai_scope::for_model(check))
            .await
            .unwrap()
    } else {
        ai_scope::for_human_coach(check).await.unwrap()
    };
    checks.missed
}

/// `member` shares their wellness with the coach and noted "tired" on the
/// 29th, in the window the check reads.
async fn tired_on_the_29th(w: &World, member: Person) {
    let repos = w.repos();
    repos
        .groups
        .set_coach_consents(
            &w.group.id.to_string(),
            member.id,
            None,
            Some(true),
            Timestamp::now(),
        )
        .await
        .unwrap()
        .expect("the member is live");
    let source = repos
        .data_sources
        .upsert_data_source(
            &member.tenant,
            &DataSource {
                id: String::new(),
                user_id: member.id.to_string(),
                provider: INTERVALS_ICU.to_owned(),
                device_model: None,
                software_version: None,
                source: None,
                device_type: DeviceType::Band,
                original_source_name: None,
            },
        )
        .await
        .unwrap();
    let now = Timestamp::now();
    repos
        .recovery
        .upsert_recovery_metrics(
            &member.tenant,
            &StoredRecoveryMetrics {
                id: format!("icu-day-{}", Uuid::new_v4()),
                user_id: member.id.to_string(),
                data_source_id: source,
                date: CivilDate::from_ymd(2026, 9, 29).unwrap(),
                recovery_score: None,
                readiness_score: Some(61),
                hrv_ms: None,
                hrv_rmssd: None,
                resting_heart_rate: None,
                stress_score: None,
                body_battery: None,
                spo2: None,
                respiratory_rate: None,
                skin_temp_deviation: None,
                daily_strain: None,
                athlete_note: Some("tired".to_owned()),
                source_name: INTERVALS_ICU.to_owned(),
                recorded_at: now,
            },
            WellnessWriteMode::FullDay,
            now,
        )
        .await
        .unwrap();
}

/// How many wellness reads the coach has on `member`'s who-read record.
async fn wellness_reads(w: &World, member: Person) -> usize {
    w.repos()
        .coach_data_reads
        .list_coach_reads(member.tenant, member.id, w.group.id, 100)
        .await
        .unwrap()
        .iter()
        .filter(|read| read.class == CoachReadClass::Wellness)
        .count()
}

/// A member with their own Intervals.icu key whose Dravr plan rides on the
/// 28th, the day [`missed_week`] shows Dravr pushed.
async fn planned_member(w: &World, name: &str, athlete: &str) -> Person {
    let member = own_connection(w, name, athlete, true).await;
    let day = CivilDate::from_ymd(2026, 9, 28).unwrap();
    plan_with_days(&w.res, (member.id, member.tenant), day, &[(day, "ride")]).await;
    *w.api.week.lock().unwrap() = Some(missed_week(member.id));
    member
}

#[tokio::test]
async fn the_check_judges_the_coachs_sessions_and_dravrs_push_by_the_calendars_pairing() {
    let w = World::new().await;
    let olga = planned_member(&w, "Olga Ownkey", "i240").await;

    let PlannedVsDone::Read {
        run: Some(run),
        wellness,
        ..
    } = missed_check(&w, olga).await
    else {
        panic!("bug: two missed planned days raised no run");
    };
    assert_eq!(
        run.days,
        [
            CivilDate::from_ymd(2026, 9, 26).unwrap(),
            CivilDate::from_ymd(2026, 9, 28).unwrap()
        ],
        "bug: the run is not the coach's unpaired ride and Dravr's unpaired push"
    );
    assert!(
        run.sessions
            .iter()
            .all(|session| session.provider.as_deref() == Some(INTERVALS_ICU)),
        "bug: Dravr's push was judged by something other than the calendar's pairing: {run:?}"
    );
    assert_eq!(
        (run.missed, run.planned),
        (2, 3),
        "bug: the window's counts are not two missed of three planned: {run:?}"
    );
    assert_eq!(
        wellness, None,
        "bug: a note was read without the athlete's wellness grant"
    );
    assert!(
        w.api
            .calendar_calls()
            .iter()
            .all(|hit| hit.key == COACH_KEY),
        "bug: the check read the calendar with a key other than the coach's: {:?}",
        w.api.hits()
    );
}

#[tokio::test]
async fn a_calendar_the_coach_cannot_read_is_never_a_miss() {
    let w = World::new().await;
    let olga = planned_member(&w, "Olga Ownkey", "i241").await;
    w.api.dead.store(true, Ordering::SeqCst);

    assert_eq!(
        missed_check(&w, olga).await,
        PlannedVsDone::Unreadable,
        "bug: a refused read was judged"
    );
    // The next read is refused before any call: the coach must reconnect,
    // and it is still unreadable rather than a calendar with nothing on it.
    assert_eq!(
        missed_check(&w, olga).await,
        PlannedVsDone::Unreadable,
        "bug: a read refused before any call was judged as an empty calendar"
    );
}

#[tokio::test]
async fn an_athlete_who_switched_the_check_off_is_not_read_for_it() {
    let w = World::new().await;
    let olga = planned_member(&w, "Olga Ownkey", "i242").await;
    w.repos()
        .groups
        .set_coach_missed_session_check(&w.group.id.to_string(), olga.id, false, Timestamp::now())
        .await
        .unwrap()
        .expect("Olga is a live member");
    w.api.clear();

    assert_eq!(
        missed_check(&w, olga).await,
        PlannedVsDone::Off,
        "bug: a switched-off check still ran"
    );
    assert!(
        w.api.calendar_calls().is_empty(),
        "bug: a switched-off check read the calendar: {:?}",
        w.api.hits()
    );
}

#[tokio::test]
async fn under_the_wellness_grant_to_handle_quotes_the_last_note_and_records_the_read() {
    let w = World::new().await;
    let olga = planned_member(&w, "Olga Ownkey", "i243").await;
    tired_on_the_29th(&w, olga).await;

    let PlannedVsDone::Read { wellness, .. } = missed_check(&w, olga).await else {
        panic!("bug: the check did not read");
    };
    let note = wellness.expect("bug: the granted note was not quoted");
    assert_eq!(
        note.text, "tired",
        "bug: the note was not quoted as written"
    );
    assert_eq!(
        note.date,
        CivilDate::from_ymd(2026, 9, 29).unwrap(),
        "bug: the note carries another day"
    );
    assert_eq!(
        wellness_reads(&w, olga).await,
        1,
        "bug: the coach's wellness read is not on the athlete's record"
    );
}

#[tokio::test]
async fn a_check_a_model_reads_never_fetches_the_note() {
    let w = World::new().await;
    let olga = planned_member(&w, "Olga Ownkey", "i244").await;
    tired_on_the_29th(&w, olga).await;

    let PlannedVsDone::Read { run, wellness, .. } = checked_for(&w, olga, true).await else {
        panic!("bug: the brief's check did not read");
    };
    assert!(run.is_some(), "bug: the brief's check lost the run");
    assert_eq!(
        wellness, None,
        "bug: the note reached a read a model receives"
    );
    assert_eq!(
        wellness_reads(&w, olga).await,
        0,
        "bug: a wellness read nobody was shown went on the athlete's record"
    );
}

/// A week of the coach's sessions the calendar paired with nothing: a ride
/// on the 26th and `CrossFit` on the 28th, both done on a source that never
/// reaches the calendar.
fn strava_only_week() -> (Value, Value) {
    (
        json!([
            { "id": 71, "category": "WORKOUT", "name": "PowerWatts", "type": "Ride",
              "start_date_local": "2026-09-26T00:00:00" },
            { "id": 72, "category": "WORKOUT", "name": "CrossFit", "type": "Crossfit",
              "start_date_local": "2026-09-28T00:00:00" }
        ]),
        json!([]),
    )
}

/// `member`'s Strava activity `id` of `sport`, at 18:00 UTC on `day`, in
/// their activity cache as a sync lands it.
async fn on_strava(w: &World, member: Person, id: &str, sport: SportType, day: CivilDate) {
    let start = day.at_midnight().and_utc().unwrap() + Elapsed::hours(18);
    let activity = ActivityBuilder::new(
        id.to_owned(),
        id.to_owned(),
        sport,
        start,
        3_600,
        "strava".to_owned(),
    )
    .build();
    w.repos()
        .activity_cache
        .upsert_activities(member.id, &member.tenant, "strava", &[activity])
        .await
        .unwrap();
}

#[tokio::test]
async fn sessions_the_calendar_never_paired_are_done_by_the_athletes_strava_activities() {
    // carnet#2012: PowerWatts rides sync only to Strava, so intervals.icu
    // pairs none of them; the athlete did them all the same.
    let w = World::new().await;
    let hana = own_connection(&w, "Hana Stravaonly", "i250", true).await;
    *w.api.week.lock().unwrap() = Some(strava_only_week());

    let PlannedVsDone::Read { run: Some(run), .. } = missed_check(&w, hana).await else {
        panic!("test setup bug: two unpaired sessions with nothing recorded raised no run");
    };
    assert_eq!(
        run.days.len(),
        2,
        "test setup bug: the run is not the two unpaired sessions: {run:?}"
    );

    on_strava(
        &w,
        hana,
        "s-ride",
        SportType::VirtualRide,
        CivilDate::from_ymd(2026, 9, 26).unwrap(),
    )
    .await;
    on_strava(
        &w,
        hana,
        "s-crossfit",
        SportType::Crossfit,
        CivilDate::from_ymd(2026, 9, 28).unwrap(),
    )
    .await;

    for for_model in [false, true] {
        let PlannedVsDone::Read { run, .. } = checked_for(&w, hana, for_model).await else {
            panic!("bug: the check did not read (for a model: {for_model})");
        };
        assert_eq!(
            run, None,
            "bug: sessions done on Strava were judged missed (for a model: {for_model})"
        );
    }
}

#[tokio::test]
async fn a_coachs_read_lists_the_sessions_another_source_did_and_never_their_figures() {
    // carnet#2069: the coach's agent learns which sessions the calendar never
    // paired that Strava shows done, so it can offer to record them.
    let w = World::new().await;
    let hana = own_connection(&w, "Hana Stravaonly", "i251", true).await;
    *w.api.week.lock().unwrap() = Some(strava_only_week());
    on_strava(
        &w,
        hana,
        "s-crossfit",
        SportType::Crossfit,
        CivilDate::from_ymd(2026, 9, 28).unwrap(),
    )
    .await;

    let (payload, refused) = w.coach_reads("Hana").await;
    assert!(!refused, "bug: the coach's read was refused: {payload}");
    assert_eq!(
        payload["done_elsewhere"],
        json!([{
            "provider": payload["providers"][0],
            "provider_workout_id": "72",
            "date": "2026-09-28",
            "done_on": ["strava"],
        }]),
        "bug: the CrossFit Strava did is not listed with its source, or the ride nothing did is: \
         {payload}"
    );
}

#[tokio::test]
async fn an_outside_clients_read_is_offered_no_session_on_stravas_word() {
    // carnet#2069: Strava's terms keep its workouts on Dravr's own surfaces,
    // so the coach's assistant reading over MCP is never told a session is
    // done because Strava shows it.
    let w = World::new().await;
    let hana = own_connection(&w, "Hana Stravaonly", "i252", true).await;
    *w.api.week.lock().unwrap() = Some(strava_only_week());
    on_strava(
        &w,
        hana,
        "s-crossfit",
        SportType::Crossfit,
        CivilDate::from_ymd(2026, 9, 28).unwrap(),
    )
    .await;

    let (payload, refused) = w
        .call_over(Transport::McpHttp, w.coach, week_of("Hana"))
        .await;
    assert!(
        !refused,
        "test setup bug: the outside client's read was refused: {payload}"
    );
    assert!(
        read(&payload).contains(&workout("2026-09-28", "CrossFit", None)),
        "test setup bug: the calendar was not read: {payload}"
    );
    assert!(
        payload.get("done_elsewhere").is_none(),
        "bug: an outside client was offered a session on Strava's word: {payload}"
    );
}
