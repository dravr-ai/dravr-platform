// ABOUTME: A human coach writes a coached athlete's Intervals.icu calendar with athlete= — push, prescribe, withdraw, publish, record done
// ABOUTME: Pins the coach's key at the athlete's path, the ledger under the athlete, each refusal before any write, and the turn budget
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(all(feature = "provider-intervals-icu", feature = "tools-data"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! A group's human coach names a coached athlete with `athlete=` on
//! `push_training_plan`, `prescribe_workout`, `withdraw_prescribed_workout` or
//! `record_session_done` and writes that athlete's Intervals.icu calendar
//! through the coach's own API key, at the athlete's path, once the athlete
//! allowed their coach calendar writes (on their coach relationship,
//! carnet#1055) and Intervals.icu lists the coach as their coach. The
//! athlete's path is the one their confirmed link names, or their own
//! Intervals.icu id when they connect it themselves: no link stands behind
//! that write.
//!
//! Intervals.icu is a loopback stand-in (a test double, per the repo's mock
//! rule: the real provider's wire shape is pinned by
//! `intervals_icu_delegated_read_test` in pierre-providers) that records the
//! method, path and key of every request. Every refusal is asserted with no
//! call to any athlete's events and no live ledger row, and every positive
//! case runs on Dravr's own app (`Transport::WebApp`): an undeclared or
//! external caller writes no one's calendar.

use crate::common;
use crate::common::{offline_provider_config, offline_provider_registry};
use crate::helpers;
use secrecy::SecretString;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use common::{
    create_test_server_resources, create_test_user_with_plan, generate_test_token, in_web_turn,
};
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp, Weekday};
use dravr_tronc::mcp::tool::{McpTool, ToolContext};
use helpers::axum_test::AxumTestRequest;
use pierre_core::constants::oauth::providers::{provider_terms_version, INTERVALS_ICU};
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
};
use pierre_core::models::periodization::PhaseKind;
use pierre_core::models::{
    ActivityBuilder, ConnectionStatus, ConnectionType, ConversationSubject, DelegatedConnection,
    PrescribedWorkout, RosterAthlete, SportType, Tenant, TenantId, UserId, UserOAuthToken,
    API_KEY_TOKEN_TYPE,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::training_plans::PlanAuthor;
use pierre_database::repositories::{
    NewSubjectConversation, PlanOutlineInput, PlanWeekInput, SavePlanBundleParams,
};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_memory::training_plans::{GoalRace, PlanPhase, PlannedDay, RacePriority};
use pierre_providers::ai_scope::{self, serve_over};
use pierre_services::athlete_state::AthleteState;
use pierre_services::call_room::CallRoom;
use pierre_services::provider_notice;
use pierre_test_support::delegation::{create_group_agent, grant_coach_access};
use pierre_tool_runtime::context::{CONVERSATION_ID, CONVERSATION_TENANT, TURN_DIRECT_MESSAGE};
use pierre_tool_runtime::guardian::GuardianConfigDocument;
use pierre_tool_runtime::implementations::endurance_workouts::{
    PrescribeWorkoutTool, WithdrawPrescribedWorkoutTool,
};
use pierre_tool_runtime::implementations::import_activities::ImportActivitiesTool;
use pierre_tool_runtime::implementations::planned_workouts::GetPlannedWorkoutsTool;
use pierre_tool_runtime::implementations::record_session_done::RecordSessionDoneTool;
use pierre_tool_runtime::implementations::training_plan_drafts::PublishTrainingPlanTool;
use pierre_tool_runtime::implementations::training_plan_push::PushTrainingPlanTool;
use pierre_tool_runtime::implementations::training_plans::{
    GetTrainingPlanTool, SaveTrainingPlanTool,
};
use pierre_tool_runtime::implementations::workout_library::SaveWorkoutToLibraryTool;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalResponse, UniversalToolExecutor};
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::{json, Value};
use sqlx::Row;
use tokio::net::TcpListener;
use uuid::Uuid;

const COACH_EMAIL: &str = "coach@calendar-write.test";
/// The coach's own Intervals.icu athlete id.
const COACH_ATHLETE: &str = "i100";
/// The coach's API key, the one the stand-in honours.
const COACH_KEY: &str = "coach-key";
/// A key of another Intervals.icu account, which no write may go through.
const OTHER_KEY: &str = "other-account-key";

/// One request the stand-in received.
#[derive(Debug, Clone)]
struct Hit {
    method: &'static str,
    path: String,
    key: String,
}

/// The stand-in's record and what it answers.
#[derive(Clone, Default)]
struct Api {
    hits: Arc<Mutex<Vec<Hit>>>,
    /// The roster entries listed beside the coach's own.
    roster: Arc<Mutex<Vec<Value>>>,
    /// Athletes whose calendar the coach's writes are refused at.
    write_refused: Arc<Mutex<HashSet<String>>>,
    /// Whether the coach's key has stopped working, as a regenerated key
    /// does: every request is then refused as unauthenticated.
    dead: Arc<AtomicBool>,
    next_id: Arc<AtomicI64>,
    /// The events every athlete's calendar lists; none unless a test sets
    /// them.
    events: Arc<Mutex<Vec<Value>>>,
    /// The pairing the activity listing answers (`{id, paired_event_id}`).
    pairing: Arc<Mutex<Vec<Value>>>,
    /// Every manual activity a bulk create received, in order.
    manual: Arc<Mutex<Vec<Value>>>,
    /// The activity id each manual `external_id` holds: the bulk create
    /// upserts on it, so a second create under one key answers the first's
    /// activity, as Intervals.icu does.
    manual_ids: Arc<Mutex<BTreeMap<String, String>>>,
    /// Whether a manual create answers already paired with its event, or
    /// unpaired so a second call pairs it.
    pairs_on_create: Arc<AtomicBool>,
}

impl Api {
    /// Record a `method` request to `path`, returning whether its key is the
    /// coach's.
    fn record(&self, method: &'static str, path: &str, headers: &HeaderMap) -> bool {
        let key = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Basic "))
            .and_then(|encoded| STANDARD.decode(encoded).ok())
            .and_then(|pair| String::from_utf8(pair).ok())
            .and_then(|pair| pair.strip_prefix("API_KEY:").map(str::to_owned))
            .unwrap_or_default();
        let coach = key == COACH_KEY && !self.dead.load(Ordering::SeqCst);
        self.hits.lock().unwrap().push(Hit {
            method,
            path: path.to_owned(),
            key,
        });
        coach
    }

    fn hits(&self) -> Vec<Hit> {
        self.hits.lock().unwrap().clone()
    }

    fn roster_reads(&self) -> usize {
        self.hits()
            .iter()
            .filter(|h| h.path == "/api/v1/athletes")
            .count()
    }

    /// Every call to an athlete's events, read or write.
    fn event_calls(&self) -> Vec<Hit> {
        self.hits()
            .into_iter()
            .filter(|h| h.path.contains("/events"))
            .collect()
    }

    /// The writes to an athlete's events, each asserted to carry the coach's
    /// key.
    fn event_writes(&self) -> Vec<Hit> {
        let hits = self.hits();
        hits.iter()
            .filter(|h| h.path.contains("/events") && h.method != "GET")
            .map(|h| {
                assert_eq!(h.key, COACH_KEY, "{hits:?}");
                h.clone()
            })
            .collect()
    }

    fn refuse_writes(&self, athlete: &str) {
        self.write_refused
            .lock()
            .unwrap()
            .insert(athlete.to_owned());
    }
}

type Answer = (StatusCode, Json<Value>);

fn unauthorized() -> Answer {
    (StatusCode::UNAUTHORIZED, Json(json!({})))
}

async fn athletes_route(State(api): State<Api>, headers: HeaderMap) -> Answer {
    if !api.record("GET", "/api/v1/athletes", &headers) {
        return unauthorized();
    }
    // The coach's own entry binds the key to the coach by email.
    let mut roster = vec![json!({ "id": COACH_ATHLETE, "name": "Casey", "email": COACH_EMAIL })];
    roster.extend(api.roster.lock().unwrap().iter().cloned());
    (StatusCode::OK, Json(Value::Array(roster)))
}

async fn list_events(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(athlete): Path<String>,
) -> Answer {
    if !api.record(
        "GET",
        &format!("/api/v1/athlete/{athlete}/events"),
        &headers,
    ) {
        return unauthorized();
    }
    (
        StatusCode::OK,
        Json(Value::Array(api.events.lock().unwrap().clone())),
    )
}

/// The activity listing the planned read takes each event's pairing from.
async fn list_activities(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(athlete): Path<String>,
) -> Answer {
    if !api.record(
        "GET",
        &format!("/api/v1/athlete/{athlete}/activities"),
        &headers,
    ) {
        return unauthorized();
    }
    (
        StatusCode::OK,
        Json(Value::Array(api.pairing.lock().unwrap().clone())),
    )
}

/// A bulk manual-activity create, answered with one activity per item: a new
/// one per `external_id` it has not seen, the same one for a key it has.
async fn create_manual_activities(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(athlete): Path<String>,
    Json(items): Json<Vec<Value>>,
) -> Answer {
    if !api.record(
        "POST",
        &format!("/api/v1/athlete/{athlete}/activities/manual/bulk"),
        &headers,
    ) {
        return unauthorized();
    }
    if api.write_refused.lock().unwrap().contains(&athlete) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    let paired = api.pairs_on_create.load(Ordering::SeqCst);
    let mut ids = api.manual_ids.lock().unwrap();
    let created: Vec<Value> = items
        .iter()
        .map(|item| {
            let key = item["external_id"].as_str().unwrap_or_default().to_owned();
            let id = ids
                .entry(key)
                .or_insert_with(|| {
                    format!("i{}", api.next_id.fetch_add(1, Ordering::SeqCst) + 9001)
                })
                .clone();
            let event = if paired {
                item["paired_event_id"].clone()
            } else {
                Value::Null
            };
            json!({ "id": id, "paired_event_id": event, "external_id": item["external_id"] })
        })
        .collect();
    api.manual.lock().unwrap().extend(items);
    (StatusCode::OK, Json(Value::Array(created)))
}

/// An activity update: the pairing a record makes when its create came back
/// unpaired.
async fn update_activity(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(activity): Path<String>,
) -> Answer {
    if !api.record("PUT", &format!("/api/v1/activity/{activity}"), &headers) {
        return unauthorized();
    }
    (StatusCode::OK, Json(json!({})))
}

async fn create_event(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(athlete): Path<String>,
) -> Answer {
    if !api.record(
        "POST",
        &format!("/api/v1/athlete/{athlete}/events"),
        &headers,
    ) {
        return unauthorized();
    }
    if api.write_refused.lock().unwrap().contains(&athlete) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    let id = api.next_id.fetch_add(1, Ordering::SeqCst) + 1;
    (StatusCode::OK, Json(json!({ "id": id })))
}

async fn update_event(
    State(api): State<Api>,
    headers: HeaderMap,
    Path((athlete, event)): Path<(String, String)>,
) -> Answer {
    if !api.record(
        "PUT",
        &format!("/api/v1/athlete/{athlete}/events/{event}"),
        &headers,
    ) {
        return unauthorized();
    }
    (StatusCode::OK, Json(json!({})))
}

async fn delete_events(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(athlete): Path<String>,
    Json(doomed): Json<Vec<Value>>,
) -> Answer {
    if !api.record(
        "PUT",
        &format!("/api/v1/athlete/{athlete}/events/bulk-delete"),
        &headers,
    ) {
        return unauthorized();
    }
    (
        StatusCode::OK,
        Json(json!({ "eventsDeleted": doomed.len() })),
    )
}

/// An empty workout library: every folder listing is empty.
async fn list_folders(
    State(api): State<Api>,
    headers: HeaderMap,
    Path(athlete): Path<String>,
) -> Answer {
    if !api.record(
        "GET",
        &format!("/api/v1/athlete/{athlete}/folders"),
        &headers,
    ) {
        return unauthorized();
    }
    (StatusCode::OK, Json(json!([])))
}

/// A library create — a folder or a workout — answered with a fresh id.
async fn create_library_item(State(api): State<Api>, headers: HeaderMap, uri: Uri) -> Answer {
    if !api.record("POST", uri.path(), &headers) {
        return unauthorized();
    }
    let id = api.next_id.fetch_add(1, Ordering::SeqCst) + 1;
    (StatusCode::OK, Json(json!({ "id": id })))
}

async fn spawn_api(api: Api) -> String {
    let app = Router::new()
        .route("/api/v1/athletes", get(athletes_route))
        .route(
            "/api/v1/athlete/{athlete}/folders",
            get(list_folders).post(create_library_item),
        )
        .route(
            "/api/v1/athlete/{athlete}/workouts",
            post(create_library_item),
        )
        .route(
            "/api/v1/athlete/{athlete}/events",
            get(list_events).post(create_event),
        )
        .route(
            "/api/v1/athlete/{athlete}/events/bulk-delete",
            put(delete_events),
        )
        .route(
            "/api/v1/athlete/{athlete}/events/{event}",
            put(update_event),
        )
        .route("/api/v1/athlete/{athlete}/activities", get(list_activities))
        .route(
            "/api/v1/athlete/{athlete}/activities/manual/bulk",
            post(create_manual_activities),
        )
        .route("/api/v1/activity/{activity}", put(update_activity))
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

/// `who`'s own Intervals.icu API key in `tenant`, for account `athlete`,
/// with the connection a linked key registers.
async fn connect_intervals(
    repos: &RepositoryRegistry,
    who: Person,
    tenant: TenantId,
    key: &str,
    athlete: &str,
) {
    connect_intervals_as(repos, who, tenant, key, API_KEY_TOKEN_TYPE, Some(athlete)).await;
}

/// `who`'s own Intervals.icu session in `tenant`, of `token_type` (an API
/// key, or `Bearer` for an OAuth grant), naming account `athlete` when it
/// does, with the connection it registers.
async fn connect_intervals_as(
    repos: &RepositoryRegistry,
    who: Person,
    tenant: TenantId,
    key: &str,
    token_type: &str,
    athlete: Option<&str>,
) {
    let now = Timestamp::now();
    repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id: who.id,
            tenant_id: tenant.to_string(),
            provider: INTERVALS_ICU.to_owned(),
            access_token: SecretString::from(key.to_owned()),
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
    repos
        .provider_connections
        .register_connection(who.id, tenant, INTERVALS_ICU, &ConnectionType::Manual, None)
        .await
        .unwrap();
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

fn planned(date: CivilDate, workout: &str, minutes: u32) -> PlannedDay {
    PlannedDay {
        date: date.to_string(),
        sport: "run".to_owned(),
        workout: workout.to_owned(),
        title: None,
        duration_min: Some(minutes),
        intensity: "Z2".to_owned(),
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

/// A structured session the coach authored in conversation.
fn tempo_session() -> Value {
    json!({
        "name": "Coach tempo 40",
        "sport": "run",
        "intensity_distribution": "threshold",
        "structure": [
            { "label": "Warm-up", "duration_seconds": 600, "target_zone": "Z1" },
            { "label": "Tempo", "duration_seconds": 1200, "target_zone": "Z3" },
            { "label": "Cool-down", "duration_seconds": 600, "target_zone": "Z1" }
        ]
    })
}

impl World {
    /// A server whose Intervals.icu calls go to the stand-in; a group the
    /// coach coaches; the coach's own Intervals.icu key. The roster cache
    /// starts cold.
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

        let owner = person(&res, "owner@calendar-write.test", "Olive Owner").await;
        let coach = person(&res, COACH_EMAIL, "Casey Coach").await;
        let repos = &res.common.repos;
        connect_intervals(repos, coach, coach.tenant, COACH_KEY, COACH_ATHLETE).await;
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

    /// `who` joins the coach's group, sharing with its coach or not.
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

    /// `member` allows the coach of `group` calendar writes, on their coach
    /// relationship.
    async fn grant(&self, group: &CoachingGroup, member: Person) {
        self.repos()
            .groups
            .set_coach_consents(
                &group.id.to_string(),
                member.id,
                Some(true),
                None,
                Timestamp::now(),
            )
            .await
            .unwrap()
            .expect("the member is in the group");
    }

    /// `athlete` on the coach's roster with the wire `icu_permission` value
    /// `access` (`None` leaves it out).
    fn list_on_roster(&self, athlete: &str, email: &str, access: Option<Value>) {
        let mut entry = json!({ "id": athlete, "name": "Roster Name", "email": email });
        if let Some(access) = access {
            entry["icu_permission"] = access;
        }
        self.api.roster.lock().unwrap().push(entry);
    }

    /// A member of the coach's group named `name` who connects Intervals.icu
    /// themselves, as account `athlete` with a session of `token_type`
    /// (naming no account when `names_account` is false), on the coach's
    /// roster with `access`, allowing calendar writes when `calendar_write`.
    /// No link is made.
    async fn own_athlete(
        &self,
        name: &str,
        athlete: &str,
        access: Option<Value>,
        calendar_write: bool,
        token_type: &str,
        names_account: bool,
    ) -> Person {
        let email = format!("{athlete}@calendar-write.test");
        let member = person(&self.res, &email, name).await;
        self.join(&self.group, member, true).await;
        connect_intervals_as(
            self.repos(),
            member,
            member.tenant,
            &format!("{athlete}-own-key"),
            token_type,
            names_account.then_some(athlete),
        )
        .await;
        if access.is_some() {
            self.list_on_roster(athlete, &email, access);
        }
        if calendar_write {
            self.grant(&self.group, member).await;
        }
        member
    }

    /// A member of the coach's group named `name`, on the roster as
    /// `athlete` with the wire `icu_permission` value `access` (`None`
    /// leaves it out), linked and confirmed, allowing calendar writes when
    /// `calendar_write`.
    async fn athlete(
        &self,
        name: &str,
        athlete: &str,
        access: Option<Value>,
        calendar_write: bool,
    ) -> (Person, DelegatedConnection) {
        let email = format!("{athlete}@calendar-write.test");
        let member = person(&self.res, &email, name).await;
        self.join(&self.group, member, true).await;
        self.list_on_roster(athlete, &email, access);
        let link = self
            .link(self.coach, &self.group, member, athlete, calendar_write)
            .await;
        (member, link)
    }

    /// A confirmed Intervals.icu link of `coach`'s in `group` for roster
    /// athlete `athlete` as `member`, with the connection it registers; the
    /// member allows the group's coach calendar writes when
    /// `calendar_write`.
    async fn link(
        &self,
        coach: Person,
        group: &CoachingGroup,
        member: Person,
        athlete: &str,
        calendar_write: bool,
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
                RosterAthlete::new(
                    athlete,
                    None,
                    Some(format!("{athlete}@calendar-write.test")),
                ),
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
        if calendar_write {
            self.grant(group, member).await;
        }
        link
    }

    /// `athlete`'s active plan: two sessions from next week on, derived from
    /// data stamped `policy`.
    async fn plan(&self, athlete: Person, policy: TransportPolicy) {
        let monday = next_plan_monday();
        let goal = GoalRace {
            name: "Fall race".to_owned(),
            date: (monday + Elapsed::days(70)).to_string(),
            discipline: "trail".to_owned(),
            priority: RacePriority::A,
        };
        let phases = vec![PlanPhase {
            kind: PhaseKind::Base,
            start: monday.to_string(),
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
        let days = vec![
            planned(monday, "Easy 45", 45),
            planned(monday + Elapsed::days(2), "Steady 60", 60),
        ];
        let start = monday.to_string();
        self.repos()
            .training_plans
            .save_plan_bundle(&SavePlanBundleParams {
                tenant_id: &athlete.tenant.to_string(),
                user_id: &athlete.id.to_string(),
                author: PlanAuthor::none(),
                goal_fact_id: None,
                replace_season: false,
                outline: Some(PlanOutlineInput {
                    goal_race: Some(&goal),
                    races: Some(&[]),
                    strategy: "steady base",
                    phases: &phases,
                    source_conversation_id: None,
                    flavour: None,
                    season_start: None,
                    season_end: None,
                }),
                weeks: &[PlanWeekInput {
                    week_start: &start,
                    focus: "base",
                    days: &days,
                    adjustment_reason: "",
                    phase_index: None,
                }],
                transport_policy: policy,
            })
            .await
            .unwrap();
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

    /// The coach's thread about `athlete` in the coach's group — where the
    /// plan card's Publish button acts.
    async fn coach_thread(&self, athlete: Person) -> String {
        self.repos()
            .chat
            .open_subject_conversation(&NewSubjectConversation {
                user_id: &self.coach.id.to_string(),
                tenant_id: self.coach.tenant,
                title: "The athlete's plan",
                model: "model",
                agent_id: &self.coach_agent,
                subject: ConversationSubject {
                    athlete_user_id: athlete.id,
                    group_id: self.group.id,
                },
            })
            .await
            .unwrap()
            .conversation
            .id
    }

    /// Call `tool` as `who` in `tenant` with `args`: its payload, and whether
    /// it refused.
    async fn call<T: McpTool<dyn ToolRuntime>>(
        &self,
        tool: &T,
        who: Person,
        tenant: TenantId,
        args: Value,
    ) -> (Value, bool) {
        let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(&self.res);
        let ctx = ToolContext::new()
            .with_user(who.id.to_string())
            .with_tenant(tenant.to_string())
            .with_auth_method("jwt_bearer");
        let response = in_web_turn(
            &self.res,
            who.id,
            tenant,
            tool.execute(&runtime, &ctx, args),
        )
        .await;
        (
            response
                .structured_content
                .expect("tool result carries structured content"),
            response.is_error,
        )
    }

    /// `tool` as the coach, from Dravr's web app, outside any conversation.
    async fn in_app<T: McpTool<dyn ToolRuntime>>(&self, tool: &T, args: Value) -> (Value, bool) {
        serve_over(
            Transport::WebApp,
            self.call(tool, self.coach, self.coach.tenant, args),
        )
        .await
    }

    /// `tool` as the coach, from their direct chat in Dravr's web app.
    async fn in_dm<T: McpTool<dyn ToolRuntime>>(&self, tool: &T, args: Value) -> (Value, bool) {
        let conversation = self.coach_dm().await;
        CONVERSATION_ID
            .scope(Some(conversation), self.in_app(tool, args))
            .await
    }

    /// The rows live on `who`'s Intervals.icu calendar, by the ledger.
    async fn live(&self, who: Person) -> Vec<PrescribedWorkout> {
        self.repos()
            .prescribed_workouts
            .list_live_calendar_events(who.tenant, who.id, INTERVALS_ICU, None)
            .await
            .unwrap()
    }

    /// `tool` as `who`, in their own tenant, from Dravr's web app: the
    /// athlete's own call.
    async fn as_athlete<T: McpTool<dyn ToolRuntime>>(
        &self,
        tool: &T,
        who: Person,
        args: Value,
    ) -> (Value, bool) {
        serve_over(Transport::WebApp, self.call(tool, who, who.tenant, args)).await
    }

    /// How many ledger rows of any status `who` holds. The repository reads
    /// a row by id or the live rows of one provider, never the whole ledger,
    /// so the rows are counted on the table.
    async fn ledger_rows(&self, who: Person) -> i64 {
        const SQL: &str =
            "SELECT COUNT(*) AS n FROM prescribed_workouts WHERE tenant_id = $1 AND user_id = $2";
        match self.res.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query(SQL)
                .bind(who.tenant)
                .bind(UserId::from_uuid(who.id))
                .fetch_one(db.pool())
                .await
                .unwrap()
                .get::<i64, _>("n"),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query(SQL)
                .bind(who.tenant)
                .bind(UserId::from_uuid(who.id))
                .fetch_one(db.pool())
                .await
                .unwrap()
                .get::<i64, _>("n"),
        }
    }

    /// The status of `who`'s own Intervals.icu connection.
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

    /// Whether `member`'s link is still live.
    async fn linked(&self, member: Person) -> bool {
        self.repos()
            .delegated_connections
            .find_active_for_member(member.id, member.tenant, INTERVALS_ICU)
            .await
            .unwrap()
            .is_some()
    }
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

fn reason(payload: &Value) -> &str {
    payload["reason"]
        .as_str()
        .unwrap_or_else(|| panic!("expected a named refusal, got {payload}"))
}

/// An athlete's own write to the calendar their human coach's link holds,
/// refused in that coach's terms and never with a request to connect one.
fn assert_human_coach_writes(payload: &Value, refused: bool) {
    assert!(refused, "{payload}");
    assert_eq!(reason(payload), "human_coach_writes_calendar", "{payload}");
    let text = error_text(payload);
    assert!(text.contains("human coach's link"), "{payload}");
    // The coach writes it only with the athlete's calendar_write consent,
    // which the refusal names so the athlete can give it.
    assert!(text.contains("allow calendar writes"), "{payload}");
    assert!(!text.contains("Connect one of"), "{payload}");
    assert!(payload.get("details").is_none(), "{payload}");
}

fn error_text(payload: &Value) -> &str {
    payload["error"]
        .as_str()
        .unwrap_or_else(|| panic!("expected a refusal, got {payload}"))
}

/// A write refusal that names both steps an Intervals.icu athlete takes: the
/// Coach role on their Athletes page, and the app-access setting without
/// which the coach's key lists them nowhere, Coach or not.
fn assert_names_both_write_steps(payload: &Value) {
    let text = error_text(payload);
    assert!(
        text.contains("intervals.icu/athletes"),
        "bug: the refusal leaves out the Coach role on the athlete's Athletes page: {payload}"
    );
    assert!(
        text.contains("Who can access your data using apps") && text.contains("Your coaches"),
        "bug: the refusal leaves out the app-access setting the coach's roster waits on: \
         {payload}"
    );
}

// ════════════════════════════════════════════════════════════════════════
// Writes
// ════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_coach_pushes_a_consenting_athletes_plan_with_the_coach_key_at_the_athletes_path() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;

    let (report, refused) = w
        .in_dm(&PushTrainingPlanTool, json!({ "athlete": "Alex" }))
        .await;
    assert!(!refused, "{report}");
    assert_eq!(report["failed"], json!([]), "{report}");
    let created = report["created"].as_u64().unwrap();
    // Two sessions and the week's note.
    assert_eq!(created, 3, "{report}");

    let writes = w.api.event_writes();
    assert_eq!(writes.len(), 3, "{writes:?}");
    assert!(writes
        .iter()
        .all(|h| h.method == "POST" && h.path == "/api/v1/athlete/i201/events"));
    assert_eq!(w.api.roster_reads(), 1, "the access check read the roster");

    // The ledger is the athlete's: their rows, each holding the event the
    // calendar issued; nothing is filed under the coach.
    let live = w.live(alex).await;
    assert_eq!(live.len(), 3);
    assert!(live.iter().all(|row| row.provider_event_id.is_some()));
    assert!(w.live(w.coach).await.is_empty());
    assert!(
        report.get("unpublished_draft").is_none(),
        "no draft, nothing to say: {report}"
    );
}

/// A coach's unpublished draft never reaches the athlete's calendar: the push
/// carries the published plan, and says the draft is still the coach's
/// (carnet#1069).
#[tokio::test]
async fn a_coachs_push_carries_the_published_plan_never_their_draft() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    let monday = next_plan_monday();
    let date = |offset: i64| (monday + Elapsed::days(offset)).to_string();
    let (saved, refused) = w
        .in_dm(
            &SaveTrainingPlanTool,
            json!({
                "athlete": "Alex",
                "weeks": [{
                    "week_start": date(0),
                    "focus": "the coach's draft",
                    "days": [{ "date": date(1), "sport": "run", "workout": "Draft tempo", "duration_min": 50, "intensity": "Z3" }],
                }],
            }),
        )
        .await;
    assert!(!refused, "{saved}");
    assert_eq!(saved["draft"], true, "{saved}");

    let (report, refused) = w
        .in_dm(&PushTrainingPlanTool, json!({ "athlete": "Alex" }))
        .await;
    assert!(!refused, "{report}");
    assert!(
        report["unpublished_draft"]
            .as_str()
            .is_some_and(|note| note.contains("only the published plan is pushed")),
        "{report}"
    );
    // The published plan's two sessions and its week note went out; the
    // draft's day, a Tuesday the published plan leaves empty, did not.
    assert_eq!(report["created"], 3, "{report}");
    let drafted_day = monday + Elapsed::days(1);
    assert!(
        w.live(alex)
            .await
            .iter()
            .all(|row| row.prescribed_for_date != drafted_day
                && !row.payload_json.contains("Draft tempo")),
        "the draft never reaches the calendar"
    );
}

/// A coach keeps a session of a consenting athlete's plan, as the coach sees
/// it — their draft included — in the coach's own Intervals.icu library: the
/// coach's key at the coach's own path, never the athlete's, and nothing on
/// the athlete's calendar (carnet#1726).
#[tokio::test]
async fn a_coach_saves_an_athletes_session_to_the_coachs_own_library() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    let monday = next_plan_monday();
    let date = |offset: i64| (monday + Elapsed::days(offset)).to_string();
    let (saved, refused) = w
        .in_dm(
            &SaveTrainingPlanTool,
            json!({
                "athlete": "Alex",
                "weeks": [{
                    "week_start": date(0),
                    "focus": "the coach's draft",
                    "days": [{ "date": date(1), "sport": "run", "workout": "Draft tempo", "duration_min": 50, "intensity": "Z3" }],
                }],
            }),
        )
        .await;
    assert!(!refused, "{saved}");

    let (report, refused) = w
        .in_dm(
            &SaveWorkoutToLibraryTool,
            json!({ "athlete": "Alex", "date": date(1) }),
        )
        .await;
    assert!(!refused, "{report}");
    assert_eq!(report["athlete"], "Alex Athlete", "{report}");
    assert!(
        report["name"]
            .as_str()
            .is_some_and(|name| name.contains("Draft tempo")),
        "the coach saves the session they see, their draft's: {report}"
    );
    let library: Vec<Hit> = w
        .api
        .hits()
        .into_iter()
        .filter(|h| h.path.ends_with("/folders") || h.path.ends_with("/workouts"))
        .collect();
    assert_eq!(
        library
            .iter()
            .map(|h| (h.method, h.path.as_str()))
            .collect::<Vec<_>>(),
        [
            ("GET", "/api/v1/athlete/i100/folders"),
            ("POST", "/api/v1/athlete/i100/folders"),
            ("POST", "/api/v1/athlete/i100/workouts"),
        ],
        "the coach's own path: {library:?}"
    );
    assert!(library.iter().all(|h| h.key == COACH_KEY), "{library:?}");
    assert!(
        w.api.event_calls().is_empty(),
        "nothing reaches the athlete's calendar"
    );
    assert!(
        w.live(alex).await.is_empty(),
        "bug: a library save lays nothing on the athlete's calendar"
    );
}

/// An athlete who reaches Intervals.icu only through their human coach's
/// link keeps no library Dravr writes: their save is refused before any
/// library request, in their coach's terms, and never by asking them to
/// connect Intervals.icu themselves, which would end the link (carnet#1726).
#[tokio::test]
async fn an_athlete_linked_through_their_coach_saves_to_no_library() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;

    let (refusal, refused) = w
        .as_athlete(
            &SaveWorkoutToLibraryTool,
            alex,
            json!({ "date": next_plan_monday().to_string() }),
        )
        .await;

    assert!(refused, "bug: the link writes no library: {refusal}");
    assert_eq!(
        reason(&refusal),
        "library_through_coach_link",
        "bug: {refusal}"
    );
    let text = error_text(&refusal);
    assert!(
        text.contains("human coach's link"),
        "bug: refused in the coach's terms: {refusal}"
    );
    assert!(
        !text.contains("Connect your own"),
        "bug: connecting would end the link: {refusal}"
    );
    assert!(
        w.api
            .hits()
            .iter()
            .all(|h| !h.path.ends_with("/folders") && !h.path.ends_with("/workouts")),
        "bug: no library request: {:?}",
        w.api.hits()
    );
}

#[tokio::test]
async fn a_coach_prescribes_and_withdraws_on_a_consenting_athletes_calendar() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    let date = (Timestamp::now().utc_date() + Elapsed::days(3)).to_string();

    let (prescribed, refused) = w
        .in_dm(
            &PrescribeWorkoutTool,
            json!({ "athlete": "Alex", "date": date, "session": tempo_session() }),
        )
        .await;
    assert!(!refused, "{prescribed}");
    let id: Uuid = prescribed["prescription_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let repos = w.repos();
    let row = repos
        .prescribed_workouts
        .get_prescribed_workout(alex.tenant, alex.id, id)
        .await
        .unwrap()
        .expect("the ledger row is the athlete's");
    assert_eq!(row.status, PrescribedWorkout::STATUS_PUSHED);
    assert_eq!(row.agent_id.as_deref(), Some(w.coach_agent.as_str()));
    // The session the coach authored is stored as the athlete's, never as
    // the coach's.
    let slug = prescribed["template_slug"].as_str().unwrap();
    assert!(repos
        .workout_templates
        .get_user_workout_template(alex.tenant, alex.id, slug)
        .await
        .unwrap()
        .is_some());
    assert!(repos
        .workout_templates
        .get_user_workout_template(w.coach.tenant, w.coach.id, slug)
        .await
        .unwrap()
        .is_none());

    let (withdrawn, refused) = w
        .in_dm(
            &WithdrawPrescribedWorkoutTool,
            json!({ "athlete": "Alex", "prescription_id": id.to_string() }),
        )
        .await;
    assert!(!refused, "{withdrawn}");
    let row = repos
        .prescribed_workouts
        .get_prescribed_workout(alex.tenant, alex.id, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, PrescribedWorkout::STATUS_WITHDRAWN);

    let lines: Vec<String> = w
        .api
        .event_writes()
        .iter()
        .map(|h| format!("{} {}", h.method, h.path))
        .collect();
    assert_eq!(
        lines,
        [
            "POST /api/v1/athlete/i201/events",
            "PUT /api/v1/athlete/i201/events/bulk-delete",
        ]
    );
}

#[tokio::test]
async fn the_key_that_writes_is_the_links_never_one_in_the_coachs_request_tenant() {
    let w = World::new().await;
    let (alex, link) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    // The coach works from a second tenant, which holds a key of another
    // Intervals.icu account.
    let now = Timestamp::now();
    let elsewhere = TenantId::generate();
    w.repos()
        .tenants
        .create(&Tenant {
            id: elsewhere,
            name: "Coach's other workspace".to_owned(),
            slug: format!("elsewhere-{elsewhere}"),
            domain: None,
            plan: "professional".to_owned(),
            owner_user_id: w.coach.id,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    connect_intervals(w.repos(), w.coach, elsewhere, OTHER_KEY, "i300").await;
    assert_ne!(link.coach_tenant_id, elsewhere);

    let (report, refused) = serve_over(
        Transport::WebApp,
        w.call(
            &PushTrainingPlanTool,
            w.coach,
            elsewhere,
            json!({ "athlete": "Alex" }),
        ),
    )
    .await;
    assert!(!refused, "{report}");
    assert_eq!(report["created"], 3, "{report}");
    let hits = w.api.hits();
    assert!(
        hits.iter().all(|h| h.key == COACH_KEY),
        "only the key the link was proposed under is used: {hits:?}"
    );
    assert_eq!(w.live(alex).await.len(), 3);
}

#[tokio::test]
async fn a_plan_from_first_party_only_data_is_pushed_from_the_app_never_over_mcp() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::FirstPartyOnly).await;

    let (refusal, refused) = serve_over(
        Transport::McpHttp,
        w.call(
            &PushTrainingPlanTool,
            w.coach,
            w.coach.tenant,
            json!({ "athlete": "Alex" }),
        ),
    )
    .await;
    assert!(refused);
    assert_eq!(reason(&refusal), "external_transport", "{refusal}");
    assert!(w.api.hits().is_empty(), "nothing was read or written");

    // The athlete granted their human coach calendar writes, which is the
    // opt-in their data's terms ask for (carnet#770).
    let (report, refused) = w
        .in_app(&PushTrainingPlanTool, json!({ "athlete": "Alex" }))
        .await;
    assert!(!refused, "{report}");
    let live = w.live(alex).await;
    assert_eq!(live.len(), 3);
    assert!(live
        .iter()
        .all(|row| row.transport_policy == TransportPolicy::FirstPartyOnly));
}

// ════════════════════════════════════════════════════════════════════════
// Refusals
// ════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn every_refusal_is_named_and_reaches_no_athletes_calendar() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    let (nora, _) = w
        .athlete("Nora Noconsent", "i211", Some(json!("WRITE")), false)
        .await;
    let (fiona, _) = w
        .athlete("Fiona Follower", "i212", Some(json!("READ")), true)
        .await;
    let (nico, _) = w
        .athlete("Nico Noaccess", "i213", Some(json!("NONE")), true)
        .await;
    let (uma, _) = w
        .athlete("Uma Unknown", "i214", Some(Value::Null), true)
        .await;
    // An athlete who connects Intervals.icu themselves holds no link, and
    // has not allowed calendar writes.
    let owen = person(&w.res, "owen@calendar-write.test", "Owen Ownkey").await;
    w.join(&w.group, owen, true).await;
    connect_intervals(w.repos(), owen, owen.tenant, "owen-key", "i230").await;
    // An athlete who stopped sharing with the coach.
    let sara = person(&w.res, "sara@calendar-write.test", "Sara Stopped").await;
    w.join(&w.group, sara, false).await;
    // An athlete linked through another coach, who is also in this coach's
    // group.
    let blake = person(&w.res, "blake@calendar-write.test", "Blake Othercoach").await;
    connect_intervals(w.repos(), blake, blake.tenant, "blake-key", "i400").await;
    let other_group = coached_group(&w.res, w.owner, blake, "Other Squad").await;
    let bea = person(&w.res, "i216@calendar-write.test", "Bea Elsewhere").await;
    w.join(&other_group, bea, true).await;
    w.join(&w.group, bea, true).await;
    w.link(blake, &other_group, bea, "i216", true).await;

    let push = |athlete: &str| json!({ "athlete": athlete });
    let prescribe = |athlete: &str| json!({ "athlete": athlete, "date": "2030-01-07", "session": tempo_session() });

    let (refusal, _) = w.in_app(&PushTrainingPlanTool, push("Nora")).await;
    assert_eq!(reason(&refusal), "no_calendar_write_consent", "{refusal}");
    let (refusal, _) = w.in_app(&PrescribeWorkoutTool, prescribe("Nora")).await;
    assert_eq!(reason(&refusal), "no_calendar_write_consent", "{refusal}");
    assert_eq!(
        w.api.roster_reads(),
        0,
        "nothing provider-side is read before the athlete's consent is known"
    );

    let (refusal, _) = w.in_app(&PushTrainingPlanTool, push("Fiona")).await;
    assert_eq!(reason(&refusal), "coach_follower", "{refusal}");
    assert!(error_text(&refusal).contains("follow this athlete"));
    assert_names_both_write_steps(&refusal);
    assert_eq!(w.api.roster_reads(), 1);
    let (refusal, _) = w.in_app(&PrescribeWorkoutTool, prescribe("Fiona")).await;
    assert_eq!(reason(&refusal), "coach_follower", "{refusal}");

    let (refusal, _) = w.in_app(&PushTrainingPlanTool, push("Nico")).await;
    assert_eq!(reason(&refusal), "athlete_no_access", "{refusal}");
    assert_eq!(w.api.roster_reads(), 1, "the cached roster answers");

    // Access the platform did not report is read once more, live, and is
    // never taken for a follower's.
    let (refusal, _) = w.in_app(&PushTrainingPlanTool, push("Uma")).await;
    assert_eq!(reason(&refusal), "coach_access_unknown", "{refusal}");
    assert!(!error_text(&refusal).contains("follow"), "{refusal}");
    assert_eq!(w.api.roster_reads(), 2);

    let (refusal, _) = w.in_app(&PushTrainingPlanTool, push("Owen")).await;
    assert_eq!(reason(&refusal), "no_calendar_write_consent", "{refusal}");
    assert_eq!(w.api.roster_reads(), 2, "consent is read before the roster");

    let (refusal, _) = w.in_app(&PushTrainingPlanTool, push("Sara")).await;
    assert!(
        error_text(&refusal).contains("stopped sharing"),
        "{refusal}"
    );

    let (refusal, _) = w.in_app(&PushTrainingPlanTool, push("Bea")).await;
    assert_eq!(
        reason(&refusal),
        "linked_through_another_coach",
        "{refusal}"
    );

    // A group's room is read by every member.
    let (refusal, _) = CONVERSATION_ID
        .scope(
            Some("a-room-the-coachs-tenant-cannot-resolve".to_owned()),
            w.in_app(&PushTrainingPlanTool, push("Alex")),
        )
        .await;
    assert_eq!(reason(&refusal), "group_room", "{refusal}");

    // carnet#1422: a row under the coach's own tenant with no group, on a
    // turn other people read — a messaging group chat whose binding failed.
    let shared = w.coach_dm().await;
    let (refusal, _) = TURN_DIRECT_MESSAGE
        .scope(
            Some(false),
            CONVERSATION_ID.scope(Some(shared), w.in_app(&PushTrainingPlanTool, push("Alex"))),
        )
        .await;
    assert_eq!(reason(&refusal), "group_room", "{refusal}");

    // An external caller writes no one's calendar.
    for transport in [Transport::McpHttp, Transport::A2a, Transport::ApiKey] {
        let (refusal, _) = serve_over(
            transport,
            w.call(
                &PrescribeWorkoutTool,
                w.coach,
                w.coach.tenant,
                prescribe("Alex"),
            ),
        )
        .await;
        assert_eq!(reason(&refusal), "external_transport", "{refusal}");
    }

    assert!(
        w.api.event_calls().is_empty(),
        "no refusal reached a calendar: {:?}",
        w.api.event_calls()
    );
    for athlete in [alex, nora, fiona, nico, uma, owen, sara, bea] {
        assert!(w.live(athlete).await.is_empty());
        // A refused prescription saves nothing among the athlete's sessions.
        let saved = w
            .repos()
            .workout_templates
            .get_user_workout_template(athlete.tenant, athlete.id, "coach_tempo_40")
            .await
            .unwrap();
        assert!(saved.is_none(), "{saved:?}");
    }
}

/// `call` on a turn in the room `room`, its row filed under `tenant`, that
/// every member of the room reads.
async fn in_room<F: Future>(room: &str, tenant: TenantId, call: F) -> F::Output {
    TURN_DIRECT_MESSAGE
        .scope(
            Some(false),
            CONVERSATION_TENANT.scope(
                Some(tenant.as_uuid()),
                CONVERSATION_ID.scope(Some(room.to_owned()), call),
            ),
        )
        .await
}

/// carnet#2048: a messaging group chat's room files its rows under the bot
/// tenant serving the chat, never under the coach's own. The room classifier
/// reads the coach's row there and takes it for its group's room, and every
/// site that keeps an athlete's calendar and plan out of a room asks it: a
/// coach of another tenant writes, reads and plans for no athlete there.
#[tokio::test]
async fn a_bound_messaging_room_under_the_bot_tenant_is_its_groups_room() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;

    // The bot tenant serves the chat: the group bound to it and the coach's
    // row in its room live there.
    let bot = person(&w.res, "bot@calendar-write.test", "Dravr Bot").await;
    assert_ne!(
        bot.tenant, w.coach.tenant,
        "premise: the coach's own tenant is not the bot's"
    );
    let repos = w.repos();
    let agent_id = create_group_agent(repos, bot.id, bot.tenant).await.unwrap();
    let now = Timestamp::now();
    let chat_group = repos
        .groups
        .create_group(
            bot.tenant,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: bot.tenant.to_string(),
                name: "Tempo Squad chat".to_owned(),
                description: None,
                agent_id: agent_id.clone(),
                owner_id: bot.id,
                coach_user_id: None,
                peer_data_sharing: false,
                respond_mode: GroupRespondMode::default(),
                digest_mode: GroupDigestMode::Off,
                max_members: 20,
                is_active: true,
                channel_type: Some("telegram".to_owned()),
                channel_chat_id: Some("-1002048".to_owned()),
                chat_connection: None,
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .unwrap();
    assert!(
        repos
            .groups
            .set_group_coach_user(&chat_group.id.to_string(), Some(w.coach.id), bot.tenant)
            .await
            .unwrap(),
        "test setup bug: the coach was not set on the bound group"
    );
    w.join(&chat_group, alex, true).await;
    let room = repos
        .chat
        .create_conversation(
            &w.coach.id.to_string(),
            bot.tenant,
            "Tempo Squad chat",
            "gemini-2.0-flash",
            Some(&agent_id),
            Some(&chat_group.id.to_string()),
        )
        .await
        .unwrap()
        .id;

    // The coach's row, read under the conversation's own tenant, is the
    // group's room.
    let row = repos
        .chat
        .get_conversation(&room, &w.coach.id.to_string(), bot.tenant)
        .await
        .unwrap()
        .expect("the coach's row in the room resolves under the bot tenant");
    assert_eq!(
        CallRoom::of_conversation(repos, &row, false).await,
        CallRoom::Group(chat_group.id.to_string()),
        "bug: a bound messaging room under the bot tenant is not its group's room"
    );

    // The calendar scope's room check.
    let (refusal, refused) = in_room(
        &room,
        bot.tenant,
        w.in_app(&PushTrainingPlanTool, json!({ "athlete": "Alex" })),
    )
    .await;
    assert!(refused, "the plan was pushed from a room: {refusal}");
    assert_eq!(reason(&refusal), "group_room", "{refusal}");

    // The planned-calendar read's room check.
    let (refusal, refused) = in_room(
        &room,
        bot.tenant,
        w.in_app(&GetPlannedWorkoutsTool, json!({ "athlete": "Alex" })),
    )
    .await;
    assert!(refused, "the calendar was read into a room: {refusal}");
    assert_eq!(reason(&refusal), "group_room", "{refusal}");

    // The plan scope's room gate.
    let (refusal, refused) = in_room(
        &room,
        bot.tenant,
        w.in_app(&GetTrainingPlanTool, json!({ "athlete": "Alex" })),
    )
    .await;
    assert!(
        refused,
        "the athlete's plan was read into a room: {refusal}"
    );
    assert!(
        error_text(&refusal).contains(
            "An athlete's plan is not acted on here — a room would publish it to every member. \
             Call `answer_privately` when it is offered, so the asker is answered privately."
        ),
        "{refusal}"
    );

    assert!(
        w.api.event_calls().is_empty(),
        "no refusal reached a calendar: {:?}",
        w.api.event_calls()
    );
    assert_eq!(
        w.live(alex).await.len(),
        0,
        "nothing landed on Alex's calendar"
    );
}

/// A coach still attached whose coach access was withdrawn writes no
/// athlete's calendar (carnet#1511): no name is matched, so one that matches
/// an athlete and one that matches no one are refused alike, nothing is read
/// from the platform, and the push goes through once access is back.
#[tokio::test]
async fn a_coach_whose_access_is_off_writes_no_athletes_calendar() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    w.repos()
        .users
        .set_manages_roster(w.coach.id, false)
        .await
        .unwrap();

    let prescription =
        json!({ "athlete": "Alex", "date": "2030-01-07", "session": tempo_session() });
    for (refusal, refused) in [
        w.in_dm(&PushTrainingPlanTool, json!({ "athlete": "Alex" }))
            .await,
        w.in_dm(&PushTrainingPlanTool, json!({ "athlete": "Zed" }))
            .await,
        w.in_dm(&PrescribeWorkoutTool, prescription).await,
    ] {
        assert!(refused, "{refusal}");
        assert!(
            error_text(&refusal).starts_with("Your coach access is off"),
            "bug: no name is looked up for a caller without coach access: {refusal}"
        );
        assert!(
            !refusal.to_string().contains("Alex Athlete"),
            "bug: the name was matched for a caller without coach access: {refusal}"
        );
    }
    assert_eq!(w.api.roster_reads(), 0, "nothing provider-side is read");
    assert!(
        w.api.event_calls().is_empty(),
        "no refusal reached a calendar: {:?}",
        w.api.event_calls()
    );
    assert!(
        w.live(alex).await.is_empty(),
        "bug: a refused push left a live row on the athlete's calendar"
    );

    w.repos()
        .users
        .set_manages_roster(w.coach.id, true)
        .await
        .unwrap();
    let (report, refused) = w
        .in_dm(&PushTrainingPlanTool, json!({ "athlete": "Alex" }))
        .await;
    assert!(!refused, "access is back: {report}");
    assert_eq!(w.live(alex).await.len(), 3, "{report}");
}

#[tokio::test]
async fn an_athlete_off_the_coachs_roster_is_refused_and_the_live_read_ends_the_link() {
    let w = World::new().await;
    // Linked, consenting, and no longer listed on the coach's roster.
    let (gone, _) = w
        .athlete("Gale Gone", "i240", Some(json!("WRITE")), true)
        .await;
    w.api.roster.lock().unwrap().clear();

    let (refusal, refused) = w
        .in_app(&PushTrainingPlanTool, json!({ "athlete": "Gale" }))
        .await;
    assert!(refused);
    assert_eq!(reason(&refusal), "athlete_not_on_roster", "{refusal}");
    assert!(w.api.event_calls().is_empty());
    assert!(
        !w.linked(gone).await,
        "the live roster read ends a link whose athlete it no longer lists"
    );
}

/// An athlete who lets the coach in after a refusal is written at once: the
/// cached roster that left them out is read once more, live, before it
/// refuses, never served for its ten minutes.
#[tokio::test]
async fn an_athlete_who_lets_the_coach_in_is_written_without_waiting_out_the_cached_roster() {
    let w = World::new().await;
    let rory = w
        .own_athlete(
            "Rory Returning",
            "i791",
            None,
            true,
            API_KEY_TOKEN_TYPE,
            true,
        )
        .await;
    w.plan(rory, TransportPolicy::AnyTransport).await;

    let (refusal, refused) = w
        .in_dm(&PushTrainingPlanTool, json!({ "athlete": "Rory" }))
        .await;
    assert!(refused, "{refusal}");
    assert_eq!(reason(&refusal), "athlete_not_on_roster", "{refusal}");
    assert!(
        w.api.event_calls().is_empty(),
        "bug: the calendar of an athlete off the roster was written: {:?}",
        w.api.event_calls()
    );
    let reads = w.api.roster_reads();

    // The athlete lets the coach's apps reach their data on Intervals.icu.
    w.list_on_roster("i791", "i791@calendar-write.test", Some(json!("WRITE")));
    let (report, refused) = w
        .in_dm(&PushTrainingPlanTool, json!({ "athlete": "Rory" }))
        .await;
    assert!(!refused, "bug: the cached roster still refused: {report}");
    assert_eq!(w.live(rory).await.len(), 3, "{report}");
    assert_eq!(
        w.api.roster_reads(),
        reads + 1,
        "the cached roster that left the athlete out was read again, live, once"
    );
}

#[tokio::test]
async fn a_write_the_platform_refuses_is_named_and_the_link_survives() {
    let w = World::new().await;
    let (wren, _) = w
        .athlete("Wren Refused", "i220", Some(json!("WRITE")), true)
        .await;
    w.plan(wren, TransportPolicy::AnyTransport).await;
    // The roster read says Coach; Intervals.icu still refuses the write.
    w.api.refuse_writes("i220");

    let (refusal, refused) = w
        .in_app(
            &PrescribeWorkoutTool,
            json!({ "athlete": "Wren", "date": "2030-01-07", "session": tempo_session() }),
        )
        .await;
    assert!(refused);
    assert!(
        error_text(&refusal).contains("refused this calendar write"),
        "{refusal}"
    );

    let (report, refused) = w
        .in_app(&PushTrainingPlanTool, json!({ "athlete": "Wren" }))
        .await;
    assert!(!refused, "per-entry failures are reported: {report}");
    let failed = report["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 3, "{report}");
    assert!(failed.iter().all(|entry| entry["error"]
        .as_str()
        .is_some_and(|e| e.contains("refused this calendar write"))));

    assert!(w.live(wren).await.is_empty());
    assert!(w.linked(wren).await, "a refused write ends nothing");
}

#[tokio::test]
async fn a_dead_coach_key_on_a_write_flags_the_coachs_connection_and_refuses_the_next_first() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    let prescribe =
        || json!({ "athlete": "Alex", "date": "2030-01-07", "session": tempo_session() });
    let (first, refused) = w.in_app(&PrescribeWorkoutTool, prescribe()).await;
    assert!(!refused, "{first}");

    // The coach regenerates their key on Intervals.icu: the one Dravr holds
    // stops working. The roster is still cached, so the write is what finds
    // it dead.
    w.api.dead.store(true, Ordering::SeqCst);
    let (refusal, refused) = w.in_app(&PrescribeWorkoutTool, prescribe()).await;
    assert!(refused);
    assert!(
        error_text(&refusal).contains("the coach needs to reconnect"),
        "{refusal}"
    );
    let connection = w
        .repos()
        .provider_connections
        .get_for_user(w.coach.id, Some(w.coach.tenant))
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.provider == INTERVALS_ICU)
        .expect("the coach's own connection");
    assert!(
        connection.status.requires_reauth(),
        "the coach's connection is flagged: {:?}",
        connection.status
    );

    // The next write is refused before any request, in the coach's words.
    let calls = w.api.event_calls().len();
    let (refusal, refused) = w.in_app(&PrescribeWorkoutTool, prescribe()).await;
    assert!(refused);
    assert_eq!(
        reason(&refusal),
        "coach_platform_reconnect_needed",
        "{refusal}"
    );
    assert_eq!(w.api.event_calls().len(), calls);
    assert!(
        w.linked(alex).await,
        "the member's link stands: only the coach can renew the key"
    );
}

#[tokio::test]
async fn a_second_push_in_one_turn_is_held_by_the_guardian_budget() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    let (ben, _) = w
        .athlete("Ben Second", "i202", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    w.plan(ben, TransportPolicy::AnyTransport).await;
    // A budget of one, so the second push is the one past it.
    w.res
        .fitness
        .guardian_config_registry
        .install(GuardianConfigDocument {
            max_destructive_per_turn: Some(1),
            ..GuardianConfigDocument::default()
        });

    let runtime: Arc<dyn ToolRuntime> = w.res.clone();
    let executor = UniversalToolExecutor::new(runtime)
        .with_scopes(OAuthScope::self_grant())
        .with_turn_token("coach-turn".to_owned())
        .with_transport(Transport::WebApp);
    let push = |athlete: &str| UniversalRequest {
        tool_name: "push_training_plan".to_owned(),
        parameters: json!({ "athlete": athlete }),
        user_id: w.coach.id.to_string(),
        protocol: "chat".to_owned(),
        tenant_id: Some(w.coach.tenant.to_string()),
    };

    let first = executor.execute_tool(push("Alex")).await.unwrap();
    assert!(first.success, "{:?}", first.error);
    let second = executor.execute_tool(push("Ben")).await.unwrap();
    assert!(!second.success);
    let result = second.result.expect("the denial is in-band");
    assert_eq!(result["error_code"], "guardian_denied", "{result}");
    assert_eq!(result["reason"], "budget_exceeded", "{result}");

    assert_eq!(w.live(alex).await.len(), 3);
    assert!(w.live(ben).await.is_empty());
    assert!(w
        .api
        .event_calls()
        .iter()
        .all(|h| h.path.starts_with("/api/v1/athlete/i201/")));
}

#[tokio::test]
async fn a_calendar_read_only_through_a_coachs_link_is_not_the_athletes_to_push() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;

    let (state, _) = AthleteState::read(w.repos(), alex.tenant, alex.id, Timestamp::now())
        .await
        .unwrap();
    assert!(
        !state.calendar_writable,
        "the athlete's only Intervals.icu calendar takes their human coach's writes"
    );

    // Named or not, the athlete's own push and prescription are refused in
    // their human coach's terms before anything is read: never by asking
    // them to connect a calendar, which would end the link.
    let session = |extra: Value| {
        let mut args = json!({ "date": "2030-01-07", "session": tempo_session() });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    let (refusal, refused) = w.as_athlete(&PushTrainingPlanTool, alex, json!({})).await;
    assert_human_coach_writes(&refusal, refused);
    let (refusal, refused) = w
        .as_athlete(
            &PushTrainingPlanTool,
            alex,
            json!({ "provider": "intervals_icu" }),
        )
        .await;
    assert_human_coach_writes(&refusal, refused);
    let (refusal, refused) = w
        .as_athlete(
            &PrescribeWorkoutTool,
            alex,
            session(json!({ "provider": "intervals_icu" })),
        )
        .await;
    assert_human_coach_writes(&refusal, refused);
    assert!(
        w.api.hits().is_empty(),
        "nothing was read through the coach's key: {:?}",
        w.api.hits()
    );
    assert_eq!(w.ledger_rows(alex).await, 0, "not even a failed row");

    // The coach's own entry on the athlete's calendar is replaced or
    // withdrawn by the coach alone.
    let (prescribed, refused) = w
        .in_dm(&PrescribeWorkoutTool, session(json!({ "athlete": "Alex" })))
        .await;
    assert!(!refused, "{prescribed}");
    let coach_entry = prescribed["prescription_id"].as_str().unwrap().to_owned();
    let hits = w.api.hits().len();
    let (refusal, refused) = w
        .as_athlete(
            &PrescribeWorkoutTool,
            alex,
            session(json!({ "replaces": coach_entry })),
        )
        .await;
    assert_human_coach_writes(&refusal, refused);
    let (refusal, refused) = w
        .as_athlete(
            &WithdrawPrescribedWorkoutTool,
            alex,
            json!({ "prescription_id": coach_entry }),
        )
        .await;
    assert_human_coach_writes(&refusal, refused);
    assert_eq!(w.api.hits().len(), hits, "{:?}", w.api.hits());
    assert_eq!(w.ledger_rows(alex).await, 1, "the coach's entry alone");
    let live = w.live(alex).await;
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id.to_string(), coach_entry);
}

#[tokio::test]
async fn an_athlete_reading_through_the_link_is_told_their_human_coach_pushes_it() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    let (report, refused) = w
        .in_dm(&PushTrainingPlanTool, json!({ "athlete": "Alex" }))
        .await;
    assert!(!refused, "{report}");

    let (plan, refused) = w.as_athlete(&GetTrainingPlanTool, alex, json!({})).await;
    assert!(!refused, "{plan}");
    assert_eq!(plan["calendar"]["provider"], INTERVALS_ICU, "{plan}");
    assert_eq!(plan["calendar"]["pushed_by"], "human_coach", "{plan}");

    // The coach reading for the athlete pushes it themselves.
    let (coach_view, refused) = w
        .in_dm(&GetTrainingPlanTool, json!({ "athlete": "Alex" }))
        .await;
    assert!(!refused, "{coach_view}");
    assert!(
        coach_view["calendar"].get("pushed_by").is_none(),
        "{coach_view}"
    );

    // The athlete's own change leaves the calendar behind and sends nothing
    // (carnet#1841); their read says who brings it up to date.
    let monday = next_plan_monday();
    let day = |offset: i64, workout: &str, minutes: u32| {
        json!({
            "date": (monday + Elapsed::days(offset)).to_string(),
            "sport": "run",
            "workout": workout,
            "duration_min": minutes,
            "intensity": "Z2",
        })
    };
    let (saved, refused) = w
        .as_athlete(
            &SaveTrainingPlanTool,
            alex,
            json!({ "weeks": [{
                "week_start": monday.to_string(),
                "focus": "base",
                "days": [day(0, "Easy 50", 50), day(2, "Steady 60", 60)],
            }] }),
        )
        .await;
    assert!(!refused, "{saved}");
    assert!(
        saved.get("calendar_push").is_none(),
        "bug: the athlete's own save tried a push: {saved}"
    );
    let (plan, refused) = w.as_athlete(&GetTrainingPlanTool, alex, json!({})).await;
    assert!(!refused, "{plan}");
    assert_eq!(plan["calendar"]["stale"], true, "{plan}");
    assert_eq!(plan["calendar"]["pushed_by"], "human_coach", "{plan}");
    assert_eq!(
        w.api.event_writes().len(),
        3,
        "only the coach's push wrote the calendar: {:?}",
        w.api.event_writes()
    );
}

// ════════════════════════════════════════════════════════════════════════
// An athlete who connects Intervals.icu themselves (carnet#1055)
// ════════════════════════════════════════════════════════════════════════

/// No link holds `member`: the coach's write reached them without one.
async fn assert_unlinked(w: &World, member: Person) {
    assert!(
        w.repos()
            .delegated_connections
            .list_live_for_member(member.id)
            .await
            .unwrap()
            .is_empty(),
        "no link stands behind the write"
    );
}

#[tokio::test]
async fn a_coach_writes_an_own_key_athletes_calendar_with_the_coach_key_at_their_own_id() {
    let w = World::new().await;
    let owen = w
        .own_athlete(
            "Owen Ownkey",
            "i777",
            Some(json!("WRITE")),
            true,
            API_KEY_TOKEN_TYPE,
            true,
        )
        .await;
    w.plan(owen, TransportPolicy::AnyTransport).await;

    let (report, refused) = w
        .in_dm(&PushTrainingPlanTool, json!({ "athlete": "Owen" }))
        .await;
    assert!(!refused, "{report}");
    assert_eq!(report["created"], 3, "{report}");
    // `event_writes` asserts every write carries the coach's key, never the
    // athlete's own.
    let writes = w.api.event_writes();
    assert_eq!(writes.len(), 3, "{writes:?}");
    assert!(writes
        .iter()
        .all(|h| h.method == "POST" && h.path == "/api/v1/athlete/i777/events"));
    assert_eq!(w.live(owen).await.len(), 3, "the ledger is the athlete's");
    assert!(w.live(w.coach).await.is_empty());

    // Prescribe and withdraw go the same way.
    let date = (Timestamp::now().utc_date() + Elapsed::days(3)).to_string();
    let (prescribed, refused) = w
        .in_dm(
            &PrescribeWorkoutTool,
            json!({ "athlete": "Owen", "date": date, "session": tempo_session() }),
        )
        .await;
    assert!(!refused, "{prescribed}");
    let id = prescribed["prescription_id"].as_str().unwrap().to_owned();
    let (withdrawn, refused) = w
        .in_dm(
            &WithdrawPrescribedWorkoutTool,
            json!({ "athlete": "Owen", "prescription_id": id }),
        )
        .await;
    assert!(!refused, "{withdrawn}");
    let lines: Vec<String> = w
        .api
        .event_writes()
        .iter()
        .skip(3)
        .map(|h| format!("{} {}", h.method, h.path))
        .collect();
    assert_eq!(
        lines,
        [
            "POST /api/v1/athlete/i777/events",
            "PUT /api/v1/athlete/i777/events/bulk-delete",
        ]
    );
    assert_unlinked(&w, owen).await;
}

#[tokio::test]
async fn an_oauth_connected_athlete_is_reached_through_the_coach_key_too() {
    let w = World::new().await;
    let olga = w
        .own_athlete(
            "Olga Oauth",
            "i778",
            Some(json!("WRITE")),
            true,
            "Bearer",
            true,
        )
        .await;

    let (prescribed, refused) = w
        .in_dm(
            &PrescribeWorkoutTool,
            json!({ "athlete": "Olga", "date": "2030-01-07", "session": tempo_session() }),
        )
        .await;
    assert!(!refused, "{prescribed}");
    let writes = w.api.event_writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].path, "/api/v1/athlete/i778/events");
    assert_eq!(w.live(olga).await.len(), 1);
    assert_unlinked(&w, olga).await;
}

#[tokio::test]
async fn every_own_connection_refusal_is_named_and_reaches_no_calendar() {
    let w = World::new().await;
    let prescribe = |athlete: &str| json!({ "athlete": athlete, "date": "2030-01-07", "session": tempo_session() });

    // Consent not given: refused before the roster is read.
    let nadia = w
        .own_athlete(
            "Nadia Noconsent",
            "i781",
            Some(json!("WRITE")),
            false,
            API_KEY_TOKEN_TYPE,
            true,
        )
        .await;
    let (refusal, refused) = w.in_app(&PrescribeWorkoutTool, prescribe("Nadia")).await;
    assert!(refused);
    assert_eq!(reason(&refusal), "no_calendar_write_consent", "{refusal}");
    assert!(error_text(&refusal).contains("in the group"), "{refusal}");
    assert_eq!(w.api.roster_reads(), 0);

    // The coach only follows them on Intervals.icu.
    let fern = w
        .own_athlete(
            "Fern Follower",
            "i782",
            Some(json!("READ")),
            true,
            API_KEY_TOKEN_TYPE,
            true,
        )
        .await;
    let (refusal, _) = w.in_app(&PrescribeWorkoutTool, prescribe("Fern")).await;
    assert_eq!(reason(&refusal), "coach_follower", "{refusal}");
    assert_names_both_write_steps(&refusal);

    // Not on the coach's roster at all.
    let rory = w
        .own_athlete(
            "Rory Offroster",
            "i783",
            None,
            true,
            API_KEY_TOKEN_TYPE,
            true,
        )
        .await;
    let (refusal, _) = w.in_app(&PrescribeWorkoutTool, prescribe("Rory")).await;
    assert_eq!(reason(&refusal), "athlete_not_on_roster", "{refusal}");
    assert_names_both_write_steps(&refusal);
    assert_unlinked(&w, rory).await;

    // Their own session names no Intervals.icu account.
    let ivan = w
        .own_athlete(
            "Ivan Idless",
            "i784",
            Some(json!("WRITE")),
            true,
            API_KEY_TOKEN_TYPE,
            false,
        )
        .await;
    let (refusal, _) = w.in_app(&PrescribeWorkoutTool, prescribe("Ivan")).await;
    assert_eq!(reason(&refusal), "athlete_platform_id_unknown", "{refusal}");

    // In another coach's group only: not this coach's athlete to write.
    let blake = person(&w.res, "blake@calendar-write.test", "Blake Othercoach").await;
    let other_group = coached_group(&w.res, w.owner, blake, "Other Squad").await;
    let ola = person(&w.res, "i785@calendar-write.test", "Ola Othergroup").await;
    w.join(&other_group, ola, true).await;
    connect_intervals(w.repos(), ola, ola.tenant, "ola-key", "i785").await;
    w.grant(&other_group, ola).await;
    w.list_on_roster("i785", "i785@calendar-write.test", Some(json!("WRITE")));
    let (refusal, refused) = w.in_app(&PrescribeWorkoutTool, prescribe("Ola")).await;
    assert!(refused, "{refusal}");

    // An own-connection athlete who stopped sharing with the coach.
    let sid = person(&w.res, "i786@calendar-write.test", "Sid Stopped").await;
    w.join(&w.group, sid, false).await;
    connect_intervals(w.repos(), sid, sid.tenant, "sid-key", "i786").await;
    w.grant(&w.group, sid).await;
    w.list_on_roster("i786", "i786@calendar-write.test", Some(json!("WRITE")));
    let (refusal, refused) = w.in_app(&PrescribeWorkoutTool, prescribe("Sid")).await;
    assert!(refused);
    assert!(
        error_text(&refusal).contains("stopped sharing"),
        "{refusal}"
    );

    // The coach's own Intervals.icu connection is an OAuth grant, which
    // reaches no coached athlete.
    connect_intervals_as(
        w.repos(),
        w.coach,
        w.coach.tenant,
        "coach-oauth-token",
        "Bearer",
        Some(COACH_ATHLETE),
    )
    .await;
    let (refusal, _) = w.in_app(&PrescribeWorkoutTool, prescribe("Fern")).await;
    assert_eq!(
        reason(&refusal),
        "coach_platform_api_key_required",
        "{refusal}"
    );
    assert!(error_text(&refusal).contains("API key"), "{refusal}");
    assert!(
        error_text(&refusal).contains("Settings, Data providers"),
        "the refusal names where the key is entered: {refusal}"
    );

    assert!(
        w.api.event_calls().is_empty(),
        "no refusal reached a calendar: {:?}",
        w.api.event_calls()
    );
    for athlete in [nadia, fern, rory, ivan, ola, sid] {
        assert!(w.live(athlete).await.is_empty());
    }
}

#[tokio::test]
async fn a_dead_coach_key_on_an_own_connection_write_flags_the_coach_alone() {
    let w = World::new().await;
    let owen = w
        .own_athlete(
            "Owen Ownkey",
            "i777",
            Some(json!("WRITE")),
            true,
            API_KEY_TOKEN_TYPE,
            true,
        )
        .await;
    let prescribe =
        || json!({ "athlete": "Owen", "date": "2030-01-07", "session": tempo_session() });
    let (first, refused) = w.in_app(&PrescribeWorkoutTool, prescribe()).await;
    assert!(!refused, "{first}");

    w.api.dead.store(true, Ordering::SeqCst);
    let (refusal, refused) = w.in_app(&PrescribeWorkoutTool, prescribe()).await;
    assert!(refused, "{refusal}");
    assert!(
        w.connection_status(w.coach).await.requires_reauth(),
        "the coach's own connection is flagged, with no link to find it through"
    );
    assert_eq!(
        w.connection_status(owen).await,
        ConnectionStatus::Active,
        "never the athlete's own connection"
    );

    let calls = w.api.event_calls().len();
    let (refusal, refused) = w.in_app(&PrescribeWorkoutTool, prescribe()).await;
    assert!(refused);
    assert_eq!(
        reason(&refusal),
        "coach_platform_reconnect_needed",
        "{refusal}"
    );
    assert_eq!(w.api.event_calls().len(), calls);
}

/// `who` accepts WHOOP's notice: their consent to AI use of their WHOOP data
/// (carnet#726).
async fn accept_whoop(repos: &RepositoryRegistry, who: Person) {
    repos
        .users
        .record_provider_terms(
            who.id,
            "whoop",
            provider_terms_version("whoop").expect("WHOOP carries a notice"),
        )
        .await
        .unwrap();
}

impl World {
    /// `tool` as the coach through the dispatch chokepoint, from their direct
    /// chat in Dravr's web app, with what the call recorded of the AI
    /// consents it ran under: the set its output boundary applies, as an
    /// enclosing derivation reads it.
    async fn dispatched(
        &self,
        tool: &str,
        args: Value,
    ) -> (UniversalResponse, Option<BTreeSet<String>>) {
        let conversation = self.coach_dm().await;
        // The direct chat's turn is read by the coach alone, as the chat
        // pipeline scopes it; the executor carries it from its builder.
        let (response, consents) = TURN_DIRECT_MESSAGE
            .scope(Some(true), async {
                let executor = UniversalToolExecutor::new(self.res.clone())
                    .with_scopes(OAuthScope::self_grant())
                    .with_transport(Transport::WebApp)
                    .with_conversation_id(conversation)
                    .with_conversation_tenant(self.coach.tenant.as_uuid())
                    .with_turn_token(Uuid::new_v4().to_string());
                ai_scope::subject_consents(executor.execute_tool(UniversalRequest {
                    tool_name: tool.to_owned(),
                    parameters: args,
                    user_id: self.coach.id.to_string(),
                    protocol: "test".to_owned(),
                    tenant_id: Some(self.coach.tenant.to_string()),
                }))
                .await
            })
            .await;
        (
            response.unwrap_or_else(|e| panic!("{tool} raised: {e}")),
            consents,
        )
    }
}

/// carnet#1387: a coach's calendar writes, dispatched as the chat loop and an
/// MCP client dispatch them, run under the athlete's AI consents and never
/// the coach's, and the coach's write of their own calendar under no one
/// else's.
#[tokio::test]
async fn a_coachs_dispatched_calendar_writes_run_under_the_athletes_ai_consents() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    // The athlete withheld WHOOP from AI; the coach accepted it.
    accept_whoop(w.repos(), w.coach).await;
    let athletes =
        provider_notice::ai_consent_withheld(w.repos(), alex.tenant.as_uuid(), alex.id).await;
    let coachs =
        provider_notice::ai_consent_withheld(w.repos(), w.coach.tenant.as_uuid(), w.coach.id).await;
    assert!(
        athletes.contains("whoop") && !coachs.contains("whoop"),
        "the fixture's two sets differ on WHOOP: athlete {athletes:?}, coach {coachs:?}"
    );

    let (pushed, consents) = w
        .dispatched("push_training_plan", json!({ "athlete": "Alex" }))
        .await;
    assert!(pushed.success, "{:?} {:?}", pushed.error, pushed.result);
    assert_eq!(
        pushed.result.as_ref().unwrap()["created"],
        3,
        "the plan's two sessions and its week note reach the athlete's calendar"
    );
    assert_eq!(
        consents.as_ref(),
        Some(&athletes),
        "bug: a coach's push runs under the athlete's AI consents, never the coach's"
    );

    let date = (Timestamp::now().utc_date() + Elapsed::days(3)).to_string();
    let (prescribed, consents) = w
        .dispatched(
            "prescribe_workout",
            json!({ "athlete": "Alex", "date": date, "session": tempo_session() }),
        )
        .await;
    assert!(
        prescribed.success,
        "{:?} {:?}",
        prescribed.error, prescribed.result
    );
    assert_eq!(
        consents.as_ref(),
        Some(&athletes),
        "bug: a coach's prescription runs under the athlete's AI consents, never the coach's"
    );
    assert!(
        w.api
            .event_writes()
            .iter()
            .all(|h| h.path.starts_with("/api/v1/athlete/i201/")),
        "every write went to the athlete's calendar"
    );

    // The coach's own calendar: their own consents, which the dispatch
    // declared, stand, and no one else's are recorded.
    let (own, consents) = w
        .dispatched(
            "prescribe_workout",
            json!({ "date": date, "session": tempo_session() }),
        )
        .await;
    assert_eq!(
        consents, None,
        "bug: a write of the caller's own calendar records no one else's consents: {:?}",
        own.result
    );
}

// ════════════════════════════════════════════════════════════════════════
// A coach's publish puts the plan on the athlete's calendar (carnet#1492)
// ════════════════════════════════════════════════════════════════════════

/// `save_training_plan`'s arguments for the coach's draft of next week, of
/// the athlete `athlete` names (or the thread's, when `None`): one tempo run
/// on the Tuesday the athlete's own plan leaves empty.
fn draft_args(athlete: Option<&str>) -> Value {
    let monday = next_plan_monday();
    let date = |offset: i64| (monday + Elapsed::days(offset)).to_string();
    let mut args = json!({
        "weeks": [{
            "week_start": date(0),
            "focus": "the coach's draft",
            "days": [{ "date": date(1), "sport": "run", "workout": "Draft tempo", "duration_min": 50, "intensity": "Z3" }],
        }],
    });
    if let Some(name) = athlete {
        args["athlete"] = json!(name);
    }
    args
}

/// The coach drafts `name`'s next week from their direct chat.
async fn coach_drafts(w: &World, name: &str) {
    let (saved, refused) = w.in_dm(&SaveTrainingPlanTool, draft_args(Some(name))).await;
    assert!(!refused, "{saved}");
    assert_eq!(saved["draft"], true, "{saved}");
    assert!(
        saved.get("calendar_push").is_none(),
        "a draft reaches no calendar: {saved}"
    );
}

/// The publish reply's push, asserted to have run and written `created`
/// entries to `athlete`'s calendar alone, with the coach's key.
fn assert_pushed(w: &World, published: &Value, athlete: &str, created: usize) {
    assert_eq!(published["status"], "published", "{published}");
    let push = &published["calendar_push"];
    assert_eq!(push["status"], "pushed", "{published}");
    assert_eq!(push["report"]["created"], created, "{published}");
    assert_eq!(push["report"]["failed"], json!([]), "{published}");
    assert!(
        published.get("calendar").is_none(),
        "nothing is pending once the push ran: {published}"
    );
    let writes = w.api.event_writes();
    assert_eq!(writes.len(), created, "{writes:?}");
    let path = format!("/api/v1/athlete/{athlete}/events");
    assert!(
        writes.iter().all(|h| h.method == "POST" && h.path == path),
        "{writes:?}"
    );
}

/// A coach's publish puts the plan it made live on the athlete's calendar,
/// through the coach's key, with no second step, and says what it wrote.
#[tokio::test]
async fn a_coachs_publish_puts_the_published_plan_on_the_athletes_calendar() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    coach_drafts(&w, "Alex").await;
    assert!(
        w.api.event_calls().is_empty(),
        "a draft reaches no calendar"
    );

    let (published, refused) = w
        .in_dm(
            &PublishTrainingPlanTool,
            json!({ "athlete": "Alex", "action": "publish" }),
        )
        .await;
    assert!(!refused, "{published}");
    // The drafted Tuesday and its week's note. The athlete's own days of that
    // week were replaced by the draft, so none of them goes out.
    assert_pushed(&w, &published, "i201", 2);
    assert!(
        published["message"]
            .as_str()
            .is_some_and(|message| message.contains("calendar too")),
        "{published}"
    );
    let live = w.live(alex).await;
    assert_eq!(live.len(), 2, "{live:?}");
    assert!(
        live.iter()
            .any(|row| row.payload_json.contains("Draft tempo")),
        "what went out is the plan just published: {live:?}"
    );
    assert!(
        w.live(w.coach).await.is_empty(),
        "bug: the publish's push wrote the coach's own calendar"
    );
}

/// From the coach's thread bound to the athlete — where the Publish button
/// acts — a publish naming no one pushes that athlete's calendar.
#[tokio::test]
async fn a_publish_from_the_athletes_thread_pushes_their_calendar() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    let thread = w.coach_thread(alex).await;

    let (saved, refused) = CONVERSATION_ID
        .scope(
            Some(thread.clone()),
            w.in_app(&SaveTrainingPlanTool, draft_args(None)),
        )
        .await;
    assert!(!refused, "{saved}");
    assert_eq!(saved["draft"], true, "{saved}");
    let (published, refused) = CONVERSATION_ID
        .scope(
            Some(thread),
            w.in_app(&PublishTrainingPlanTool, json!({ "action": "publish" })),
        )
        .await;
    assert!(!refused, "{published}");
    assert_pushed(&w, &published, "i201", 2);
}

/// The Publish button itself — `POST …/subject-plan/publish` — pushes the
/// thread's athlete's calendar through the coach's key, never the coach's
/// own, and its 200 carries what the push wrote.
#[tokio::test]
async fn the_publish_button_puts_the_plan_on_the_athletes_calendar() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    let thread = w.coach_thread(alex).await;
    let (saved, refused) = CONVERSATION_ID
        .scope(
            Some(thread.clone()),
            w.in_app(&SaveTrainingPlanTool, draft_args(None)),
        )
        .await;
    assert!(!refused, "{saved}");

    let coach = w
        .repos()
        .users
        .get(w.coach.id, w.coach.tenant)
        .await
        .unwrap()
        .expect("the coach's account reads back");
    let auth = format!("Bearer {}", generate_test_token(&w.res, &coach).await);
    let resp = AxumTestRequest::post(&format!(
        "/api/chat/conversations/{thread}/subject-plan/publish"
    ))
    .header("authorization", &auth)
    .json(&json!({ "overwrite_athlete_changes": false }))
    .send(ChatRoutes::routes(Arc::clone(&w.res)))
    .await;
    let status = resp.status_code();
    let body: Value = resp.json();
    assert_eq!(status, StatusCode::OK, "the publish lands: {body}");
    let push = &body["calendar_push"];
    assert_eq!(push["status"], "pushed", "{body}");
    assert_eq!(push["report"]["created"], 2, "{body}");
    assert_eq!(push["report"]["failed"], json!([]), "{body}");
    let writes = w.api.event_writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(
        writes
            .iter()
            .all(|h| h.method == "POST" && h.path == "/api/v1/athlete/i201/events"),
        "every write lands on the thread's athlete's calendar: {writes:?}"
    );
    assert!(
        w.live(w.coach).await.is_empty(),
        "bug: the Publish button's push wrote the coach's own calendar"
    );
}

/// A publish whose push a gate refuses still lands, and the coach reads why:
/// an athlete who never allowed calendar writes. A publish over an external
/// transport writes neither the plan nor the calendar.
#[tokio::test]
async fn a_consent_refused_push_still_publishes_and_an_external_publish_is_refused() {
    let w = World::new().await;
    let (nora, _) = w
        .athlete("Nora Noconsent", "i211", Some(json!("WRITE")), false)
        .await;
    w.plan(nora, TransportPolicy::AnyTransport).await;
    coach_drafts(&w, "Nora").await;
    let (published, refused) = w
        .in_dm(
            &PublishTrainingPlanTool,
            json!({ "athlete": "Nora", "action": "publish" }),
        )
        .await;
    assert!(!refused, "{published}");
    assert_eq!(published["status"], "published", "{published}");
    assert_eq!(
        published["calendar_push"]["status"], "not_pushed",
        "{published}"
    );
    assert_eq!(
        published["calendar_push"]["reason"], "no_calendar_write_consent",
        "{published}"
    );
    assert!(
        published["message"]
            .as_str()
            .is_some_and(|message| message.contains("not put on")),
        "{published}"
    );
    let live_plan = w
        .repos()
        .training_plans
        .get_active_plan(&nora.tenant.to_string(), &nora.id.to_string())
        .await
        .unwrap()
        .expect("the publish stands");
    assert_eq!(published["plan_id"], live_plan.id.as_str(), "{published}");

    let (alex, _) = w
        .athlete("Alex Athlete", "i201", Some(json!("WRITE")), true)
        .await;
    w.plan(alex, TransportPolicy::AnyTransport).await;
    coach_drafts(&w, "Alex").await;
    let season = w
        .repos()
        .training_plans
        .get_active_plan(&alex.tenant.to_string(), &alex.id.to_string())
        .await
        .unwrap()
        .expect("Alex's season");
    // Over an external transport the publish itself is refused, not only its
    // push: a coach writes an athlete's plan from Dravr alone (carnet#1533).
    let (refusal, refused) = serve_over(
        Transport::McpHttp,
        w.call(
            &PublishTrainingPlanTool,
            w.coach,
            w.coach.tenant,
            json!({ "athlete": "Alex", "action": "publish" }),
        ),
    )
    .await;
    assert!(refused, "{refusal}");
    assert_eq!(reason(&refusal), "external_transport", "{refusal}");
    let unchanged = w
        .repos()
        .training_plans
        .get_active_plan(&alex.tenant.to_string(), &alex.id.to_string())
        .await
        .unwrap()
        .expect("Alex's season stands");
    assert_eq!(
        unchanged.id, season.id,
        "bug: an external publish replaced the athlete's season"
    );

    assert!(
        w.api.event_calls().is_empty(),
        "no refused push reached a calendar: {:?}",
        w.api.event_calls()
    );
    assert!(
        w.live(nora).await.is_empty(),
        "bug: a push refused for consent left a live ledger row"
    );
    assert!(
        w.live(alex).await.is_empty(),
        "bug: a push refused over an external transport left a live ledger row"
    );
}

// ════════════════════════════════════════════════════════════════════════
// record_session_done (carnet#2013)
// ════════════════════════════════════════════════════════════════════════

/// The coach's `CrossFit` on `date`, event 501, an hour long, on the athlete's
/// calendar.
fn crossfit_on(date: CivilDate) -> Value {
    json!({ "id": 501, "category": "WORKOUT", "name": "CrossFit du jeudi", "type": "Crossfit",
            "start_date_local": format!("{date}T00:00:00"), "moving_time": 3600 })
}

/// Three days ago, a day every record may name.
fn three_days_ago() -> CivilDate {
    Timestamp::now().utc_date() - Elapsed::days(3)
}

/// What a record may carry: what a person stated and the session it pairs,
/// never a figure another provider recorded (distance, power, heart rate).
const STATED_FIELDS: &[&str] = &[
    "start_date_local",
    "type",
    "name",
    "moving_time",
    "elapsed_time",
    "paired_event_id",
    "external_id",
    "icu_rpe",
    "description",
];

/// Every write the stand-in received, as `METHOD path`, each asserted to
/// carry the coach's key.
fn writes(api: &Api) -> Vec<String> {
    let hits = api.hits();
    hits.iter()
        .filter(|h| h.method != "GET")
        .map(|h| {
            assert_eq!(
                h.key, COACH_KEY,
                "bug: a write went through another key: {hits:?}"
            );
            format!("{} {}", h.method, h.path)
        })
        .collect()
}

#[tokio::test]
async fn a_coach_records_an_athletes_session_done_with_only_what_was_stated() {
    let w = World::new().await;
    w.athlete("Alex Athlete", "i301", Some(json!("WRITE")), true)
        .await;
    let day = three_days_ago();
    *w.api.events.lock().unwrap() = vec![crossfit_on(day)];
    let notes = "5 rounds: goblet good morning, KB front rack squat, cal bike";

    let (recorded, refused) = w
        .in_dm(
            &RecordSessionDoneTool,
            json!({ "athlete": "Alex", "event_id": "501", "date": day.to_string(),
                    "rpe": 7, "notes": notes }),
        )
        .await;
    assert!(!refused, "{recorded}");
    assert_eq!(
        (
            &recorded["activity_id"],
            &recorded["duration_minutes"],
            &recorded["duration_from_plan"]
        ),
        (&json!("i9001"), &json!(60), &json!(true)),
        "bug: the reply does not name the activity and the planned hour: {recorded}"
    );

    let manual = w.api.manual.lock().unwrap().clone();
    assert_eq!(manual.len(), 1, "bug: not one manual activity: {manual:?}");
    let body = &manual[0];
    assert_eq!(
        (
            &body["paired_event_id"],
            &body["external_id"],
            &body["start_date_local"],
            &body["type"],
            &body["name"],
        ),
        (
            &json!(501),
            &json!("dravr:done:501"),
            &json!(format!("{day}T00:00:00")),
            &json!("Crossfit"),
            &json!("CrossFit du jeudi"),
        ),
        "bug: the record does not pair the session on its day: {body}"
    );
    assert_eq!(
        (&body["moving_time"], &body["icu_rpe"], &body["description"]),
        (&json!(3600), &json!(7), &json!(notes)),
        "bug: the record does not carry what was stated: {body}"
    );
    let fields: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert!(
        fields.iter().all(|field| STATED_FIELDS.contains(field)),
        "bug: the record carries a field nobody stated: {fields:?}"
    );
    // The stand-in answers the create unpaired, so a second call pairs it.
    assert_eq!(
        writes(&w.api),
        [
            "POST /api/v1/athlete/i301/activities/manual/bulk",
            "PUT /api/v1/activity/i9001",
        ],
        "bug: the record is not one create at the athlete's path and its pairing"
    );
}

#[tokio::test]
async fn a_create_that_comes_back_paired_is_not_paired_again() {
    let w = World::new().await;
    w.athlete("Alex Athlete", "i302", Some(json!("WRITE")), true)
        .await;
    let day = three_days_ago();
    *w.api.events.lock().unwrap() = vec![crossfit_on(day)];
    w.api.pairs_on_create.store(true, Ordering::SeqCst);

    let args = json!({ "athlete": "Alex", "event_id": "501", "date": day.to_string(),
                       "duration_minutes": 45 });
    let (recorded, refused) = w.in_dm(&RecordSessionDoneTool, args.clone()).await;
    assert!(!refused, "{recorded}");
    assert_eq!(
        (
            &recorded["duration_minutes"],
            &recorded["duration_from_plan"]
        ),
        (&json!(45), &json!(false)),
        "bug: the stated duration did not stand: {recorded}"
    );
    // Recorded again, it carries the same key: the bulk create's upsert
    // replaces the first activity rather than adding a second.
    let (again, refused) = w.in_dm(&RecordSessionDoneTool, args).await;
    assert!(!refused, "{again}");
    assert_eq!(
        writes(&w.api),
        [
            "POST /api/v1/athlete/i302/activities/manual/bulk",
            "POST /api/v1/athlete/i302/activities/manual/bulk",
        ],
        "bug: a create that came back paired was paired again"
    );
    let keys: Vec<Value> = w
        .api
        .manual
        .lock()
        .unwrap()
        .iter()
        .map(|item| item["external_id"].clone())
        .collect();
    assert_eq!(
        keys,
        [json!("dravr:done:501"), json!("dravr:done:501")],
        "bug: a second record of one session carries another key"
    );
    assert_eq!(
        (&recorded["activity_id"], &again["activity_id"]),
        (&json!("i9001"), &json!("i9001")),
        "bug: a second record of one session is not the one activity the upsert keeps"
    );
}

#[tokio::test]
async fn a_record_is_refused_by_name_before_anything_is_written() {
    let w = World::new().await;
    w.athlete("Alex Athlete", "i303", Some(json!("WRITE")), true)
        .await;
    w.athlete("Bea Blocked", "i304", Some(json!("WRITE")), false)
        .await;
    let day = three_days_ago();
    *w.api.events.lock().unwrap() = vec![crossfit_on(day)];
    let ahead = (Timestamp::now().utc_date() + Elapsed::days(3)).to_string();

    for (args, expected) in [
        (
            json!({ "athlete": "Alex", "event_id": "501", "date": ahead }),
            "session_in_future",
        ),
        (
            json!({ "athlete": "Alex", "event_id": "999", "date": day.to_string() }),
            "session_not_found",
        ),
        (
            json!({ "athlete": "Bea", "event_id": "501", "date": day.to_string() }),
            "no_calendar_write_consent",
        ),
    ] {
        let (payload, refused) = w.in_dm(&RecordSessionDoneTool, args).await;
        assert!(refused, "bug: {expected} was not refused: {payload}");
        assert_eq!(reason(&payload), expected, "{payload}");
    }

    *w.api.pairing.lock().unwrap() = vec![json!({ "id": "i777", "paired_event_id": 501 })];
    let (payload, refused) = w
        .in_dm(
            &RecordSessionDoneTool,
            json!({ "athlete": "Alex", "event_id": "501", "date": day.to_string() }),
        )
        .await;
    assert!(
        refused,
        "bug: a session already paired was recorded again: {payload}"
    );
    assert_eq!(reason(&payload), "session_already_done", "{payload}");

    assert!(
        writes(&w.api).is_empty(),
        "bug: a refused record wrote to a calendar: {:?}",
        w.api.hits()
    );
}

/// The coach's ride on `date`, event 501, an hour long, on the athlete's
/// calendar.
fn ride_on(date: CivilDate) -> Value {
    json!({ "id": 501, "category": "WORKOUT", "name": "Sortie tempo", "type": "Ride",
            "start_date_local": format!("{date}T00:00:00"), "moving_time": 3600 })
}

/// An activity of intervals.icu `kind` on the athlete's calendar, `paired`
/// with a planned event or not, started at noon UTC on `day`: the same day
/// wherever the athlete lives. `key` is the external id Dravr's records
/// carry.
fn calendar_activity(
    id: &str,
    kind: &str,
    day: CivilDate,
    paired: Option<u64>,
    key: Option<&str>,
) -> Value {
    json!({ "id": id, "type": kind, "name": "Session",
            "start_date": format!("{day}T12:00:00Z"), "start_date_local": format!("{day}T12:00:00"),
            "moving_time": 3600, "elapsed_time": 3600, "paired_event_id": paired,
            "external_id": key })
}

#[tokio::test]
async fn a_session_the_calendar_holds_unpaired_is_never_recorded_a_second_time() {
    let w = World::new().await;
    w.athlete("Alex Athlete", "i305", Some(json!("WRITE")), true)
        .await;
    let day = three_days_ago();
    *w.api.events.lock().unwrap() = vec![ride_on(day)];
    // The ride reached the calendar from the athlete's own sync and the
    // calendar did not pair it: a record would be its second copy.
    *w.api.pairing.lock().unwrap() = vec![calendar_activity("i778", "Ride", day, None, None)];

    let (payload, refused) = w
        .in_dm(
            &RecordSessionDoneTool,
            json!({ "athlete": "Alex", "event_id": "501", "date": day.to_string() }),
        )
        .await;
    assert!(
        refused,
        "bug: a session already on the calendar was recorded again: {payload}"
    );
    assert_eq!(
        reason(&payload),
        "activity_on_calendar",
        "bug: the refusal does not name the activity already on the calendar: {payload}"
    );
    assert!(
        writes(&w.api).is_empty(),
        "bug: a refused record wrote to a calendar: {:?}",
        w.api.hits()
    );
}

#[tokio::test]
async fn a_recording_the_calendar_paired_with_another_session_that_day_leaves_this_one_free() {
    let w = World::new().await;
    w.athlete("Alex Athlete", "i307", Some(json!("WRITE")), true)
        .await;
    let day = three_days_ago();
    // A double day: the morning ride synced from the athlete's device and
    // the calendar paired it with its own session; the afternoon one was
    // done where the calendar never sees it.
    let mut morning = ride_on(day);
    morning["id"] = json!(502);
    *w.api.events.lock().unwrap() = vec![morning, ride_on(day)];
    *w.api.pairing.lock().unwrap() = vec![calendar_activity("i780", "Ride", day, Some(502), None)];

    let (recorded, refused) = w
        .in_dm(
            &RecordSessionDoneTool,
            json!({ "athlete": "Alex", "event_id": "501", "date": day.to_string() }),
        )
        .await;
    assert!(
        !refused,
        "bug: the ride paired with the morning session blocked the afternoon one: {recorded}"
    );
    assert_eq!(
        writes(&w.api).first().map(String::as_str),
        Some("POST /api/v1/athlete/i307/activities/manual/bulk"),
        "bug: the session was not recorded"
    );
}

#[tokio::test]
async fn a_crossfit_class_the_calendar_holds_unpaired_is_never_recorded_a_second_time() {
    // intervals.icu names an activity's sport as it names an event's: the
    // class on the calendar is the CrossFit session's own (carnet#2070).
    let w = World::new().await;
    w.athlete("Alex Athlete", "i307", Some(json!("WRITE")), true)
        .await;
    let day = three_days_ago();
    *w.api.events.lock().unwrap() = vec![crossfit_on(day)];
    *w.api.pairing.lock().unwrap() = vec![calendar_activity("i780", "Crossfit", day, None, None)];

    let (payload, refused) = w
        .in_dm(
            &RecordSessionDoneTool,
            json!({ "athlete": "Alex", "event_id": "501", "date": day.to_string() }),
        )
        .await;
    assert!(
        refused,
        "bug: a CrossFit class already on the calendar was recorded again: {payload}"
    );
    assert_eq!(reason(&payload), "activity_on_calendar", "bug: {payload}");
    assert!(
        writes(&w.api).is_empty(),
        "bug: a refused record wrote to a calendar: {:?}",
        w.api.hits()
    );
}

#[tokio::test]
async fn dravrs_record_of_another_session_that_day_leaves_this_one_free() {
    let w = World::new().await;
    w.athlete("Alex Athlete", "i306", Some(json!("WRITE")), true)
        .await;
    let day = three_days_ago();
    *w.api.events.lock().unwrap() = vec![ride_on(day)];
    // A double day: the morning ride was recorded done by Dravr and paired
    // with its own session; it is a statement, not this session's recording.
    *w.api.pairing.lock().unwrap() = vec![calendar_activity(
        "i779",
        "Ride",
        day,
        Some(502),
        Some("dravr:done:502"),
    )];

    let (recorded, refused) = w
        .in_dm(
            &RecordSessionDoneTool,
            json!({ "athlete": "Alex", "event_id": "501", "date": day.to_string() }),
        )
        .await;
    assert!(
        !refused,
        "bug: Dravr's record of another session blocked this one: {recorded}"
    );
    assert_eq!(
        writes(&w.api).first().map(String::as_str),
        Some("POST /api/v1/athlete/i306/activities/manual/bulk"),
        "bug: the session was not recorded"
    );
}

// ════════════════════════════════════════════════════════════════════════
// import_activities (carnet#2104)
// ════════════════════════════════════════════════════════════════════════

/// `member`'s Strava recording `id` of `sport` at 12:00 UTC on `day`, an
/// hour long with the summary figures Strava gives, in their activity cache
/// as a sync lands it.
async fn on_strava(w: &World, member: Person, id: &str, sport: SportType, day: CivilDate) {
    let noon = day.at_midnight().and_utc().unwrap() + Elapsed::hours(12);
    let recording = ActivityBuilder::new(
        id.to_owned(),
        format!("Strava {id}"),
        sport,
        noon,
        3_720,
        "strava".to_owned(),
    )
    .moving_time_seconds(3_600)
    .distance_meters(31_400.0)
    .average_heart_rate(142)
    .average_power(198)
    // Strava sends max power only with a power meter; without it the cached
    // ride's watts read as Strava's estimate and are withheld (carnet#2105).
    .max_power(540)
    .build();
    w.repos()
        .activity_cache
        .upsert_activities(member.id, &member.tenant, "strava", &[recording])
        .await
        .unwrap();
}

#[tokio::test]
async fn a_coach_is_listed_the_strava_recordings_the_calendar_lacks_and_nothing_is_written() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i310", Some(json!("WRITE")), true)
        .await;
    let day = three_days_ago();
    let before = day - Elapsed::days(1);
    on_strava(&w, alex, "s-cf", SportType::Crossfit, before).await;
    on_strava(&w, alex, "s-ride", SportType::Ride, day).await;
    // The run reached the calendar from the athlete's own watch: it is
    // there already.
    on_strava(&w, alex, "s-run", SportType::Run, day - Elapsed::days(2)).await;
    *w.api.pairing.lock().unwrap() = vec![calendar_activity(
        "i777",
        "Run",
        day - Elapsed::days(2),
        None,
        None,
    )];
    *w.api.events.lock().unwrap() = vec![ride_on(day)];

    let (listed, refused) = w
        .in_dm(
            &ImportActivitiesTool,
            json!({ "athlete": "Alex", "from": (day - Elapsed::days(5)).to_string() }),
        )
        .await;
    assert!(!refused, "{listed}");
    assert_eq!(
        listed["imported"],
        json!(false),
        "bug: a listing claims a write: {listed}"
    );
    let found: Vec<(&Value, &Value)> = listed["activities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (&entry["activity_id"], &entry["pairs_with"]))
        .collect();
    assert_eq!(
        found,
        [
            (&json!("s-cf"), &Value::Null),
            (&json!("s-ride"), &json!("501")),
        ],
        "bug: the run the calendar holds was offered, or the ride does not pair its session: {listed}"
    );
    assert!(
        writes(&w.api).is_empty(),
        "bug: listing wrote to the calendar: {:?}",
        w.api.hits()
    );
}

#[tokio::test]
async fn a_confirmed_import_writes_stravas_figures_paired_with_its_session() {
    let w = World::new().await;
    let (alex, _) = w
        .athlete("Alex Athlete", "i311", Some(json!("WRITE")), true)
        .await;
    let day = three_days_ago();
    on_strava(&w, alex, "16273849", SportType::Ride, day).await;
    *w.api.events.lock().unwrap() = vec![ride_on(day)];

    let (imported, refused) = w
        .in_dm(
            &ImportActivitiesTool,
            json!({ "athlete": "Alex", "from": day.to_string(),
                    "activity_ids": ["16273849", "not-a-strava-id"] }),
        )
        .await;
    assert!(!refused, "{imported}");
    assert_eq!(
        (
            &imported["imported"],
            &imported["activities"][0]["calendar_activity_id"],
            &imported["not_importable"],
        ),
        (&json!(true), &json!("i9001"), &json!(["not-a-strava-id"])),
        "bug: the reply does not name what was written and what was not: {imported}"
    );

    let manual = w.api.manual.lock().unwrap().clone();
    assert_eq!(manual.len(), 1, "bug: not one manual activity: {manual:?}");
    let body = &manual[0];
    assert_eq!(
        (
            &body["external_id"],
            &body["paired_event_id"],
            &body["start_date_local"],
            &body["type"],
        ),
        (
            &json!("dravr:import:strava:16273849"),
            &json!(501),
            &json!(format!("{day}T12:00:00")),
            &json!("Ride"),
        ),
        "bug: the import is not Strava's recording paired with its session: {body}"
    );
    assert_eq!(
        (
            &body["elapsed_time"],
            &body["moving_time"],
            &body["distance"],
            &body["average_heartrate"],
            &body["icu_average_watts"],
        ),
        (
            &json!(3_720),
            &json!(3_600),
            &json!(31_400.0),
            &json!(142),
            &json!(198)
        ),
        "bug: Strava's figures did not go across: {body}"
    );
    // The stand-in answers the create unpaired, so a second call pairs it.
    assert_eq!(
        writes(&w.api),
        [
            "POST /api/v1/athlete/i311/activities/manual/bulk",
            "PUT /api/v1/activity/i9001",
        ],
        "bug: the import is not one create at the athlete's path and its pairing"
    );
}
