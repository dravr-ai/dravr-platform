// ABOUTME: A group's coach links TrainingPeaks roster athletes to members over REST; members confirm, decline or unlink
// ABOUTME: Pins who may take each step, the refusal reasons, the rows each step writes and the feed row each side reads
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! A TrainingPeaks coach account has no calendar of its own; its session
//! reads the athletes on its roster. A group's human coach links a roster
//! athlete to a live member (`POST …/delegated-connections`), the member
//! confirms (`…/confirm`) — their consent to the read — and either side
//! ends it (`DELETE`). The member is told when asked; the coach is told the
//! answer; both are told when TrainingPeaks drops the athlete from the
//! coach's roster. An Intervals.icu drop names the athlete's app-access
//! setting as the likely cause. Every notice is read back from the feed the
//! clients read, in the reader's own language.
//!
//! The session reader is a loopback stand-in (a test double, per the repo's mock rule) that
//! answers by session and counts the roster reads it serves.

use crate::common;
use crate::helpers;
use secrecy::SecretString;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::from_fn;
use axum::routing::{get, post};
use axum::{Json, Router};
use common::{
    create_test_server_resources_with_sciotte, create_test_user_with_plan, generate_test_token,
};
use dravr_barrage::record_log::entry::EntryKind;
use dravr_barrage::{LiveSource, Scope, SourceKey};
use dravr_tronc::dates::Timestamp;
use helpers::axum_test::AxumTestRequest;
use pierre_auth::api_keys::{ApiKey, ApiKeyManager, ApiKeyTier};
use pierre_auth::auth::OWN_SESSION_REQUIRED;
use pierre_contremaitre::messaging_strings::{
    KEY_NOTIFICATION_DELEGATION_OFF_COACH_ROSTER_APP_ACCESS_BODY,
    KEY_NOTIFICATION_DELEGATION_OFF_ROSTER_APP_ACCESS_BODY,
};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::constants::oauth::providers::provider_terms_version;
use pierre_core::constants::oauth_providers::TOKEN_TYPE_SESSION;
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
    UpdateGroupRequest,
};
use pierre_core::models::{
    AgentCategory, ConnectionType, CreateAgentRequest, DelegatedConnection, DelegationEndReason,
    DelegationStatus, ProviderAccountRole, RosterAthlete, TenantId, UserOAuthToken,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_mcp_server::routes::request_transport::declare_request_transport;
use pierre_notifications::events::{OFF_ROSTER_CAUSE_APP_ACCESS, OFF_ROSTER_CAUSE_PARAM};
use pierre_routes_auth::AuthRoutes;
use pierre_routes_groups::{DelegatedConnectionRoutes, GroupRoutes, NotificationRoutes};
use pierre_services::delegated_connections::{end_off_roster, roster_cache_key};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::time::sleep;
use uuid::Uuid;

/// The backend TrainingPeaks' exposure notice guards.
const TP_NOTICE_BACKEND: &str = "sciotte_trainingpeaks";

/// TrainingPeaks' current exposure-notice version.
fn tp_terms_version() -> &'static str {
    provider_terms_version(TP_NOTICE_BACKEND).expect("TrainingPeaks carries a notice")
}

const PROVIDER: &str = oauth_providers::SCIOTTE_TRAININGPEAKS;
const COACH_SESSION: &str = "coach-session";
const ATHLETE_SESSION: &str = "athlete-session";
const GROUP_NAME: &str = "Squad";
const COACH_NAME: &str = "Casey Coach";
const M1_NAME: &str = "Alex Athléte";
const M2_NAME: &str = "Sam Swimmer";

/// How long a fire-and-forget notice gets to land in the feed.
const NOTICE_DEADLINE: Duration = Duration::from_secs(10);

/// Roster reads the stand-in served.
type Calls = Arc<Mutex<usize>>;

/// Athlete ids the stand-in's roster no longer lists.
type Dropped = Arc<Mutex<Vec<&'static str>>>;

/// The coach's roster as `TrainingPeaks` lists it, before any drop: each
/// athlete's id, name and email. A link binds an athlete to the member whose
/// verified email it is, case aside; 900003 is a second, unnamed roster entry
/// under m1's email.
const ROSTER: [(&str, Option<&str>, &str); 3] = [
    ("900001", Some("Alex Athlete"), "M1@Links.Test"),
    ("900002", Some("Sam Swimmer"), "m2@links.test"),
    ("900003", None, "m1@links.test"),
];

fn session_json(session_id: &str) -> Value {
    json!({
        "session_id": session_id,
        "cookies": [],
        "created_at": "2026-09-23T12:00:00Z",
        "expires_at": null
    })
}

/// The session reader stand-in: a coach session reads the three-athlete roster,
/// less the athletes dropped from it; any other session is an athlete
/// account. A login's email picks the account.
async fn spawn_session_reader(roster_reads: Calls, dropped: Dropped) -> String {
    let app = Router::new()
        .route(
            "/auth/login-with-credentials",
            post(|Json(body): Json<Value>| async move {
                let session = if body["email"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("coach")
                {
                    COACH_SESSION
                } else {
                    ATHLETE_SESSION
                };
                Json(json!({
                    "status": "authenticated",
                    "session_id": session,
                    "provider": body["provider"],
                }))
            }),
        )
        .route(
            "/auth/sessions/{session_id}/export",
            get(|Path(session_id): Path<String>| async move {
                Json(json!({ "session": session_json(&session_id) }))
            }),
        )
        .route(
            "/auth/import-session",
            post(|Json(body): Json<Value>| async move {
                Json(json!({ "session_id": body["session"]["session_id"] }))
            }),
        )
        .route(
            "/api/athlete",
            get(
                |State((reads, dropped)): State<(Calls, Dropped)>, headers: HeaderMap| async move {
                    let session = headers
                        .get("x-session-id")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    if session == COACH_SESSION {
                        *reads.lock().unwrap() += 1;
                        let dropped = dropped.lock().unwrap().clone();
                        let athletes: Vec<Value> = ROSTER
                            .iter()
                            .filter(|(id, _, _)| !dropped.contains(id))
                            .map(|(id, name, email)| {
                                let mut athlete = json!({ "id": id, "email": email });
                                if let Some(name) = name {
                                    athlete["display_name"] = json!(name);
                                }
                                athlete
                            })
                            .collect();
                        return Json(json!({
                            "id": "900101",
                            "role": "coach",
                            "email": "coach@links.test",
                            "coached_athletes": athletes,
                            "display_name": "Casey Coach"
                        }));
                    }
                    Json(json!({ "id": "900001", "role": "athlete", "display_name": "Alex" }))
                },
            ),
        )
        .route(
            "/api/activities",
            get(|| async { Json(json!({ "count": 0, "activities": [], "head_complete": true })) }),
        )
        .with_state((roster_reads, dropped));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

/// One signed-in user.
struct Person {
    id: Uuid,
    tenant: TenantId,
    auth: String,
    email: String,
}

struct World {
    res: Arc<ServerContext>,
    router: Router,
    group: Uuid,
    coach: Person,
    m1: Person,
    m2: Person,
    outsider: Person,
    roster_reads: Calls,
    dropped: Dropped,
}

async fn person(res: &Arc<ServerContext>, email: &str, name: &str) -> Person {
    let (id, user, tenant) = create_test_user_with_plan(&res.agent.database, email, "professional")
        .await
        .unwrap();
    let users = &res.common.repos.users;
    users.update_display_name(id, name).await.unwrap();
    users.update_locale(id, "en").await.unwrap();
    // A verified email: what binds a coach account, and a roster athlete, to
    // this person.
    res.common
        .repos
        .email_verification
        .mark_verified(id)
        .await
        .unwrap();
    let auth = format!("Bearer {}", generate_test_token(res, &user).await);
    Person {
        id,
        tenant,
        auth,
        email: email.to_owned(),
    }
}

/// The world, its server reading through the session reader stand-in at `url`.
async fn world(roster_reads: Calls, dropped: Dropped, url: &str) -> World {
    let res = create_test_server_resources_with_sciotte(url)
        .await
        .unwrap();
    let repos = Arc::clone(&res.common.repos);
    let owner = person(&res, "owner@links.test", "Olive Owner").await;
    let coach = person(&res, "coach@links.test", COACH_NAME).await;
    let m1 = person(&res, "m1@links.test", M1_NAME).await;
    let m2 = person(&res, "m2@links.test", M2_NAME).await;
    let outsider = person(&res, "outsider@links.test", "Otto Outsider").await;

    let agent_id = repos
        .agents
        .create(
            owner.id,
            owner.tenant,
            &CreateAgentRequest {
                title: "Group Agent".to_owned(),
                description: None,
                system_prompt: "You are helpful".to_owned(),
                category: AgentCategory::Custom,
                tags: vec![],
                sample_prompts: vec![],
                startup_query: None,
                data_requirements: None,
                purpose: None,
                when_to_use: None,
                instructions: None,
                example_inputs: None,
                example_outputs: None,
                success_criteria: None,
                max_tool_iterations: None,
            },
        )
        .await
        .unwrap()
        .id
        .to_string();
    let now = Timestamp::now();
    let group = repos
        .groups
        .create_group(
            owner.tenant,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: owner.tenant.to_string(),
                name: GROUP_NAME.to_owned(),
                description: None,
                agent_id,
                owner_id: owner.id,
                coach_user_id: None,
                peer_data_sharing: false,
                respond_mode: GroupRespondMode::default(),
                digest_mode: GroupDigestMode::Off,
                max_members: 10,
                is_active: true,
                channel_type: None,
                channel_chat_id: None,
                chat_connection: None,
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .unwrap()
        .id;
    assert!(repos
        .groups
        .set_group_coach_user(&group.to_string(), Some(coach.id), owner.tenant)
        .await
        .unwrap());
    for member in [&m1, &m2] {
        repos
            .groups
            .add_member(&GroupMember {
                id: Uuid::new_v4(),
                group_id: group,
                user_id: member.id,
                tenant_id: member.tenant.to_string(),
                role: GroupRole::Member,
                peer_sharing_consent: false,
                coach_sharing_consent: false,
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

    // The coach's own TrainingPeaks session, with the notice accepted.
    repos
        .oauth_tokens
        .upsert_token(&session_token(coach.id, coach.tenant, COACH_SESSION))
        .await
        .unwrap();
    repos
        .provider_connections
        .register_connection(
            coach.id,
            coach.tenant,
            PROVIDER,
            &ConnectionType::Manual,
            None,
        )
        .await
        .unwrap();
    repos
        .users
        .record_provider_terms(coach.id, TP_NOTICE_BACKEND, tp_terms_version())
        .await
        .unwrap();

    // Every request is served over the transport its credential names, as
    // the production app declares it: a session is Dravr's own app, an API
    // key an external caller.
    let router = GroupRoutes::routes(Arc::clone(&res))
        .merge(DelegatedConnectionRoutes::routes(Arc::clone(&res)))
        .merge(NotificationRoutes::routes(Arc::clone(&res)))
        .layer(from_fn(declare_request_transport));
    World {
        res,
        router,
        group,
        coach,
        m1,
        m2,
        outsider,
        roster_reads,
        dropped,
    }
}

fn session_token(user: Uuid, tenant: TenantId, session_id: &str) -> UserOAuthToken {
    let now = Timestamp::now();
    UserOAuthToken {
        id: Uuid::new_v4().to_string(),
        user_id: user,
        tenant_id: tenant.to_string(),
        provider: PROVIDER.to_owned(),
        access_token: SecretString::from(session_json(session_id).to_string()),
        refresh_token: None,
        token_type: TOKEN_TYPE_SESSION.to_owned(),
        expires_at: None,
        scope: None,
        provider_user_id: None,
        oauth_app_client_id: None,
        created_at: now,
        updated_at: now,
    }
}

impl World {
    fn links_path(&self) -> String {
        format!("/api/groups/{}/delegated-connections", self.group)
    }

    /// The account role recorded on the coach's own TrainingPeaks connection.
    async fn recorded_role(&self) -> Option<ProviderAccountRole> {
        self.res
            .common
            .repos
            .provider_connections
            .get_for_user(self.coach.id, Some(self.coach.tenant))
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.provider == PROVIDER)
            .and_then(|c| c.account_role)
    }

    async fn get(&self, path: &str, who: &Person) -> (StatusCode, Value) {
        let resp = AxumTestRequest::get(path)
            .header("authorization", &who.auth)
            .send(self.router.clone())
            .await;
        (resp.status_code(), parse(&resp.text()))
    }

    async fn post(&self, path: &str, who: &Person, body: &Value) -> (StatusCode, Value) {
        let resp = AxumTestRequest::post(path)
            .header("authorization", &who.auth)
            .json(body)
            .send(self.router.clone())
            .await;
        (resp.status_code(), parse(&resp.text()))
    }

    /// A request carrying `authorization` as it is, a session or an API key,
    /// with `body` as JSON when one is given and no body at all otherwise.
    async fn send(
        &self,
        request: AxumTestRequest,
        authorization: &str,
        body: Option<&Value>,
    ) -> (StatusCode, Value) {
        let request = request.header("authorization", authorization);
        let request = match body {
            Some(body) => request.json(body),
            None => request,
        };
        let resp = request.send(self.router.clone()).await;
        (resp.status_code(), parse(&resp.text()))
    }

    async fn delete(&self, path: &str, who: &Person) -> (StatusCode, Value) {
        let resp = AxumTestRequest::delete(path)
            .header("authorization", &who.auth)
            .send(self.router.clone())
            .await;
        (resp.status_code(), parse(&resp.text()))
    }

    async fn propose(&self, athlete: &str, member: Uuid) -> (StatusCode, Value) {
        self.post(
            &self.links_path(),
            &self.coach,
            &json!({
                "provider": "trainingpeaks",
                "provider_athlete_id": athlete,
                "member_user_id": member,
            }),
        )
        .await
    }

    async fn confirm(&self, link: &str, who: &Person) -> (StatusCode, Value) {
        self.post(
            &format!("{}/{link}/confirm", self.links_path()),
            who,
            &json!({}),
        )
        .await
    }

    async fn end(&self, link: &str, who: &Person) -> (StatusCode, Value) {
        self.delete(&format!("{}/{link}", self.links_path()), who)
            .await
    }

    /// The link as stored, read as its coach.
    async fn stored(&self, link: &str) -> DelegatedConnection {
        self.res
            .common
            .repos
            .delegated_connections
            .get_for_participant(Uuid::parse_str(link).unwrap(), self.group, self.coach.id)
            .await
            .unwrap()
            .expect("an ended link stays for audit")
    }

    async fn connection_type(&self, who: &Person) -> Option<ConnectionType> {
        self.res
            .common
            .repos
            .provider_connections
            .get_for_user(who.id, Some(who.tenant))
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.provider == PROVIDER)
            .map(|c| c.connection_type)
    }

    fn roster_reads(&self) -> usize {
        *self.roster_reads.lock().unwrap()
    }

    /// The feed row of `wire` type `who` reads, waiting for the
    /// fire-and-forget dispatch to land.
    async fn notice(&self, who: &Person, wire: &str) -> Value {
        self.notices(who, wire, 1).await.swap_remove(0)
    }

    /// The feed rows of `wire` type `who` reads, waiting until `count` of
    /// them have landed.
    async fn notices(&self, who: &Person, wire: &str, count: usize) -> Vec<Value> {
        let started = Instant::now();
        loop {
            let (status, body) = self.get("/api/notifications", who).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let rows: Vec<Value> = body["data"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["notification_type"] == wire)
                .cloned()
                .collect();
            if rows.len() >= count {
                return rows;
            }
            assert!(
                started.elapsed() < NOTICE_DEADLINE,
                "{} of {count} {wire} notices reached {}",
                rows.len(),
                who.email
            );
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// The athlete ids the roster at `path` lists, as the coach reads it.
    async fn roster_ids(&self, path: &str) -> Vec<String> {
        let (status, body) = self.get(path, &self.coach).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["athletes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["provider_athlete_id"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// Assert a refusal with `status` whose `details.reason` is `reason`.
fn assert_refused((status, body): (StatusCode, Value), expected: StatusCode, reason: &str) {
    assert_eq!(status, expected, "{body}");
    assert_eq!(body["details"]["reason"], reason, "{body}");
}

/// Assert a 403 carrying exactly `message`.
fn assert_denied((status, body): (StatusCode, Value), message: &str) {
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["message"], message);
}

/// Assert a feed row's category, title and body.
fn assert_notice(row: &Value, title: &str, body: &str) {
    assert_eq!(row["category"], "coach");
    assert_eq!(row["title"], title);
    assert_eq!(row["body"], body);
}

const COACH_ONLY: &str = "Only the group's coach can link coaching-platform athletes";

/// The coach holds no membership, yet reads the group's info and members;
/// every other group surface keeps its member gate.
async fn the_coach_sees_the_group(w: &World) {
    let group_path = format!("/api/groups/{}", w.group);
    let (status, body) = w.get(&group_path, &w.coach).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], GROUP_NAME);

    let (status, body) = w.get(&format!("{group_path}/members"), &w.coach).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2);

    let (status, _) = w.get(&format!("{group_path}/invites"), &w.coach).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "invites keep the member gate"
    );

    let (status, _) = w.get(&group_path, &w.outsider).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

fn roster_path(w: &World) -> String {
    format!("{}/roster", w.links_path())
}

/// Only the coach reads the roster, and, once the `provider_exposure_notice`
/// flag arms the notice for them, only with its current version accepted;
/// the refusal comes before any session read.
async fn only_the_coach_reads_the_roster_with_the_notice_accepted(w: &World) {
    assert_denied(w.get(&roster_path(w), &w.m1).await, COACH_ONLY);

    w.res
        .common
        .repos
        .feature_flags
        .set_user_override(w.coach.id, FeatureKey::ProviderExposureNotice, true, None)
        .await
        .unwrap();
    let users = &w.res.common.repos.users;
    users
        .record_provider_terms(w.coach.id, TP_NOTICE_BACKEND, "2026-01-01")
        .await
        .unwrap();
    assert_refused(
        w.get(&roster_path(w), &w.coach).await,
        StatusCode::BAD_REQUEST,
        "coach_platform_terms_outdated",
    );
    assert_eq!(w.roster_reads(), 0, "refused before any session read");
    users
        .record_provider_terms(w.coach.id, TP_NOTICE_BACKEND, tp_terms_version())
        .await
        .unwrap();
}

/// A roster planted under the coach's key before their connection's role was
/// ever read is not served: the first read goes live, which is what records
/// the account as a coach's.
async fn an_unread_role_never_serves_a_cached_roster(w: &World) {
    assert_eq!(w.recorded_role().await, None);
    let planted = vec![RosterAthlete::new(
        "999999",
        Some("Someone Else".to_owned()),
        None,
    )];
    w.res
        .common
        .cache
        .set(
            &roster_cache_key(w.coach.id, w.coach.tenant, PROVIDER),
            &planted,
            Duration::from_mins(10),
        )
        .await
        .unwrap();

    let (status, body) = w.get(&roster_path(w), &w.coach).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body["athletes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["provider_athlete_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["900001", "900002", "900003"]);
    assert_eq!(w.roster_reads(), 1, "read live");
    assert_eq!(w.recorded_role().await, Some(ProviderAccountRole::Coach));
}

/// The roster lists every athlete, and suggests the member whose verified
/// email the athlete's roster email is: the one member a proposal binds.
/// The roster name plays no part.
async fn the_roster_suggests_members_by_email(w: &World) {
    let (status, body) = w.get(&roster_path(w), &w.coach).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], "trainingpeaks");
    let athletes = body["athletes"].as_array().unwrap();
    assert_eq!(athletes.len(), 3);
    assert_eq!(athletes[0]["provider_athlete_id"], "900001");
    assert_eq!(athletes[0]["display_name"], "Alex Athlete");
    assert_eq!(athletes[0]["connection"], Value::Null);
    // "M1@Links.Test" is m1's verified email, case aside.
    assert_eq!(athletes[0]["suggested_member_user_id"], w.m1.id.to_string());
    assert_eq!(athletes[1]["suggested_member_user_id"], w.m2.id.to_string());
    // An entry with no name at all binds by its email alone.
    assert_eq!(athletes[2]["display_name"], Value::Null);
    assert_eq!(athletes[2]["suggested_member_user_id"], w.m1.id.to_string());
}

/// The read is the fourth way a coach account is learned and granted, and
/// it is cached until asked to refresh.
async fn the_roster_read_grants_the_coach_and_is_cached(w: &World) {
    let repos = &w.res.common.repos;
    let role = repos
        .provider_connections
        .get_for_user(w.coach.id, Some(w.coach.tenant))
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.provider == PROVIDER)
        .and_then(|c| c.account_role);
    assert_eq!(role, Some(ProviderAccountRole::Coach));
    let coach = repos.users.get_global(w.coach.id).await.unwrap().unwrap();
    assert!(coach.manages_roster);

    assert_eq!(w.roster_reads(), 1);
    let (status, _) = w.get(&roster_path(w), &w.coach).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(w.roster_reads(), 1, "the second read is the cached roster");

    // The role is recorded once, when it is learned: a live read of an
    // account already recorded as a coach's writes nothing, so it does not
    // re-grant a permission an admin took back since.
    repos
        .users
        .set_manages_roster(w.coach.id, false)
        .await
        .unwrap();
    let (status, _) = w
        .get(&format!("{}?refresh=true", roster_path(w)), &w.coach)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(w.roster_reads(), 2, "refresh reads it live");
    let coach = repos.users.get_global(w.coach.id).await.unwrap().unwrap();
    assert!(
        !coach.manages_roster,
        "an unchanged role is not re-recorded"
    );
    repos
        .users
        .set_manages_roster(w.coach.id, true)
        .await
        .unwrap();
}

/// A new TrainingPeaks login drops the roster read through the session it
/// replaces: the login may be another account's.
async fn a_new_coach_login_drops_the_cached_roster(w: &World) {
    let key = roster_cache_key(w.coach.id, w.coach.tenant, PROVIDER);
    let cache = &w.res.common.cache;
    assert!(cache
        .get::<Vec<RosterAthlete>>(&key)
        .await
        .unwrap()
        .is_some());
    // The stored session lapsed, so the login signs in afresh rather than
    // reusing it.
    let mut lapsed = session_token(w.coach.id, w.coach.tenant, COACH_SESSION);
    lapsed.access_token = SecretString::from(
        json!({
            "session_id": COACH_SESSION,
            "cookies": [],
            "created_at": "2026-09-23T12:00:00Z",
            "expires_at": "2026-09-23T13:00:00Z"
        })
        .to_string(),
    );
    w.res
        .common
        .repos
        .oauth_tokens
        .upsert_token(&lapsed)
        .await
        .unwrap();
    let resp = AxumTestRequest::post("/api/providers/sciotte/login")
        .header("authorization", &w.coach.auth)
        .json(&json!({
            "email": "coach@links.test",
            "password": "not-a-real-password",
            "target": "trainingpeaks",
            "tos_consent": true,
        }))
        .send(AuthRoutes::routes(w.res.auth_routes_context()))
        .await;
    let status = resp.status_code();
    let text = resp.text();
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(cache
        .get::<Vec<RosterAthlete>>(&key)
        .await
        .unwrap()
        .is_none());
}

/// Every proposal rule refuses with its reason.
async fn every_proposal_rule_refuses_with_its_reason(w: &World) {
    let bad = StatusCode::BAD_REQUEST;
    assert_refused(
        w.propose("999", w.m1.id).await,
        bad,
        "athlete_not_on_roster",
    );
    assert_refused(
        w.propose("not an id!", w.m1.id).await,
        bad,
        "invalid_athlete",
    );
    assert_refused(
        w.propose("900001", w.coach.id).await,
        bad,
        "member_is_coach",
    );
    let (status, _) = w.propose("900001", w.outsider.id).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not a live member");
    let strava = json!({
        "provider": "strava",
        "provider_athlete_id": "900001",
        "member_user_id": w.m1.id,
    });
    assert_refused(
        w.post(&w.links_path(), &w.coach, &strava).await,
        bad,
        "unsupported_provider",
    );
    let by_member = json!({
        "provider": "trainingpeaks",
        "provider_athlete_id": "900001",
        "member_user_id": w.m1.id,
    });
    assert_denied(w.post(&w.links_path(), &w.m1, &by_member).await, COACH_ONLY);
}

/// The coach proposes; a second live link for the member is refused, and so
/// is an athlete whose roster email is another member's, before any conflict
/// is looked for.
async fn the_coach_proposes(w: &World) -> String {
    let (status, link) = w.propose("900001", w.m1.id).await;
    assert_eq!(status, StatusCode::CREATED, "{link}");
    assert_eq!(link["status"], "proposed");
    assert_eq!(link["provider"], "trainingpeaks");
    assert_eq!(link["coach_display_name"], COACH_NAME);
    assert_eq!(link["member_user_id"], w.m1.id.to_string());
    assert_eq!(link["member_display_name"], w.m1.email);
    assert_eq!(link["provider_athlete_id"], "900001");
    assert_eq!(link["provider_athlete_name"], "Alex Athlete");
    assert_eq!(link["confirmed_at"], Value::Null);

    let conflict = StatusCode::CONFLICT;
    assert_refused(
        w.propose("900003", w.m1.id).await,
        conflict,
        "already_proposed",
    );
    assert_refused(
        w.propose("900001", w.m2.id).await,
        StatusCode::BAD_REQUEST,
        "athlete_email_mismatch",
    );
    link["id"].as_str().unwrap().to_owned()
}

/// The member reads the request in their feed, in their language, and it
/// opens their connections.
async fn the_member_is_asked(w: &World) {
    let notice = w.notice(&w.m1, "delegation_proposed").await;
    assert_notice(
        &notice,
        "TrainingPeaks link request",
        "Casey Coach asked to read your TrainingPeaks workouts through their own \
         TrainingPeaks account, in Squad. Nothing is read until you confirm.",
    );
    assert_eq!(notice["data"]["screen"], "connections");
    assert_eq!(notice["data"]["provider"], "trainingpeaks");
    assert_eq!(notice["data"]["params"]["coach_name"], COACH_NAME);
    assert_eq!(notice["data"]["params"]["group_name"], GROUP_NAME);
}

/// The coach lists every live link, a member only their own.
async fn each_side_lists_what_it_may_see(w: &World, link: &str) {
    let (status, body) = w.get(&w.links_path(), &w.coach).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["viewer"], "coach");
    assert_eq!(body["total"], 1);
    let (_, body) = w.get(&w.links_path(), &w.m1).await;
    assert_eq!(body["viewer"], "member");
    assert_eq!(body["connections"][0]["id"], link);
    let (_, body) = w.get(&w.links_path(), &w.m2).await;
    assert_eq!(body["viewer"], "member");
    assert_eq!(body["total"], 0);
    let (status, _) = w.get(&w.links_path(), &w.outsider).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Only the member a link names confirms it, and not over a TrainingPeaks
/// login of their own.
async fn only_the_named_member_confirms_without_a_login_of_their_own(w: &World, link: &str) {
    const MEMBER_ONLY: &str = "Only the member a link names can confirm it";
    assert_denied(w.confirm(link, &w.coach).await, MEMBER_ONLY);
    assert_denied(w.confirm(link, &w.m2).await, MEMBER_ONLY);

    let tokens = &w.res.common.repos.oauth_tokens;
    tokens
        .upsert_token(&session_token(w.m1.id, w.m1.tenant, ATHLETE_SESSION))
        .await
        .unwrap();
    assert_refused(
        w.confirm(link, &w.m1).await,
        StatusCode::CONFLICT,
        "own_connection",
    );
    tokens
        .delete_token(w.m1.id, w.m1.tenant, PROVIDER)
        .await
        .unwrap();
}

/// The confirm registers the member's delegated connection in the tenant
/// they confirmed in, logs the connect in their log (carnet#1542), and tells
/// the coach.
async fn the_confirm_registers_the_link_and_tells_the_coach(w: &World, link: &str) {
    let (status, body) = w.confirm(link, &w.m1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "confirmed");
    assert!(body["confirmed_at"].is_string());
    assert_eq!(
        w.connection_type(&w.m1).await,
        Some(ConnectionType::Delegated)
    );
    assert_eq!(w.stored(link).await.member_tenant_id, Some(w.m1.tenant));
    let connects: Vec<_> = w
        .res
        .common
        .activity_records
        .log_entries(&Scope::new(w.m1.tenant.as_uuid(), w.m1.id), 0, 10)
        .await
        .expect("the log reads")
        .into_iter()
        .filter(|entry| entry.kind == EntryKind::Connect)
        .collect();
    let [connect] = connects.as_slice() else {
        panic!("bug: the confirm did not log exactly one connect: {connects:?}");
    };
    assert_eq!(
        connect.source,
        SourceKey::Live(LiveSource::SciotteTrainingpeaks),
        "bug: the connect was logged under the wrong source"
    );
    let (status, _) = w.confirm(link, &w.m1).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no longer a proposal");

    let notice = w.notice(&w.coach, "delegation_confirmed").await;
    assert_notice(
        &notice,
        "TrainingPeaks link confirmed",
        "Alex Athléte confirmed your TrainingPeaks link in Squad. Their workouts are \
         now read through your account.",
    );
    assert_eq!(notice["data"]["screen"], Value::Null);
    assert_eq!(notice["data"]["params"]["member_name"], M1_NAME);
}

/// The member's own TrainingPeaks login takes the link's place.
async fn an_own_login_supersedes_the_link(w: &World, link: &str) {
    let resp = AxumTestRequest::post("/api/providers/sciotte/login")
        .header("authorization", &w.m1.auth)
        .json(&json!({
            "email": "m1@links.test",
            "password": "not-a-real-password",
            "target": "trainingpeaks",
            "tos_consent": true,
        }))
        .send(AuthRoutes::routes(w.res.auth_routes_context()))
        .await;
    let status = resp.status_code();
    let text = resp.text();
    assert_eq!(status, StatusCode::OK, "{text}");

    let ended = w.stored(link).await;
    assert_eq!(ended.status, DelegationStatus::Revoked);
    assert_eq!(ended.revoke_reason, Some(DelegationEndReason::Superseded));
    assert_eq!(ended.revoked_by, Some(w.m1.id));
    assert_eq!(
        w.connection_type(&w.m1).await,
        Some(ConnectionType::Manual),
        "the member's own login, not the coach's link"
    );
}

async fn proposed_to_m2(w: &World) -> String {
    let (status, link) = w.propose("900002", w.m2.id).await;
    assert_eq!(status, StatusCode::CREATED, "{link}");
    link["id"].as_str().unwrap().to_owned()
}

async fn confirmed_by_m2(w: &World) -> String {
    let link = proposed_to_m2(w).await;
    let (status, body) = w.confirm(&link, &w.m2).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        w.connection_type(&w.m2).await,
        Some(ConnectionType::Delegated)
    );
    link
}

/// A member declines a proposal and the coach is told; nobody else can end it.
async fn a_member_declines_and_the_coach_is_told(w: &World) {
    let declined = proposed_to_m2(w).await;
    let (status, _) = w.end(&declined, &w.outsider).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = w.end(&declined, &w.m2).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let stored = w.stored(&declined).await;
    assert_eq!(stored.revoke_reason, Some(DelegationEndReason::Declined));
    assert_eq!(stored.revoked_by, Some(w.m2.id));

    let notice = w.notice(&w.coach, "delegation_declined").await;
    assert_notice(
        &notice,
        "TrainingPeaks link declined",
        "Sam Swimmer declined your TrainingPeaks link in Squad.",
    );
}

/// The coach withdraws a proposal, and revokes a confirmed link, whose
/// delegated connection goes with it.
async fn the_coach_withdraws_and_revokes(w: &World) {
    let withdrawn = proposed_to_m2(w).await;
    let (status, _) = w.end(&withdrawn, &w.coach).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        w.stored(&withdrawn).await.revoke_reason,
        Some(DelegationEndReason::Withdrawn)
    );

    let revoked = confirmed_by_m2(w).await;
    assert_denied(
        w.end(&revoked, &w.outsider).await,
        "Only the group's coach or the linked member can end this link",
    );
    let (status, _) = w.end(&revoked, &w.coach).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let stored = w.stored(&revoked).await;
    assert_eq!(
        stored.revoke_reason,
        Some(DelegationEndReason::RevokedByCoach)
    );
    assert!(stored.confirmed_at.is_some());
    assert_eq!(w.connection_type(&w.m2).await, None);
    let (status, _) = w.end(&revoked, &w.coach).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "already ended");
}

/// A stored API key for `user_id`, and the full key to present.
async fn api_key(res: &Arc<ServerContext>, user_id: Uuid) -> String {
    let data = ApiKeyManager::new().generate_api_key(false);
    let key = ApiKey {
        id: Uuid::new_v4().to_string(),
        user_id,
        name: "consent key".to_owned(),
        key_prefix: data.key_prefix,
        key_hash: data.key_hash,
        description: None,
        tier: ApiKeyTier::Starter,
        rate_limit_requests: 1_000,
        rate_limit_window_seconds: 3_600,
        is_active: true,
        last_used_at: None,
        expires_at: None,
        created_at: Timestamp::now(),
    };
    res.common.repos.api_keys.create(&key).await.unwrap();
    data.full_key
}

/// Assert the consents a link response carries, and those its platform
/// offers: `[calendar_write, calendar_write_supported, wellness_read,
/// wellness_read_supported]`; and that nothing skips a wellness its platform
/// never offered.
fn assert_consents(link: &Value, expected: [bool; 4]) {
    let got = [
        "calendar_write",
        "calendar_write_supported",
        "wellness_read",
        "wellness_read_supported",
    ]
    .map(|field| {
        link[field]
            .as_bool()
            .unwrap_or_else(|| panic!("{field}: {link}"))
    });
    assert_eq!(got, expected, "{link}");
    assert_eq!(
        link.get("wellness_read_skipped"),
        Some(&Value::Null),
        "{link}"
    );
}

const CONSENTS_MEMBER_ONLY: &str = "Only a member decides what their coach may do";

/// No consent of a TrainingPeaks link: nothing granted, nothing offered.
const NO_CONSENT: [bool; 4] = [false; 4];

impl World {
    fn coach_consents_path(&self) -> String {
        format!("/api/groups/{}/members/me/coach-consents", self.group)
    }

    /// `member`'s coach consents as stored on their membership.
    async fn coach_consents(&self, member: &Person) -> CoachConsents {
        self.res
            .common
            .repos
            .groups
            .get_member(&self.group.to_string(), member.id)
            .await
            .unwrap()
            .expect("a live member")
            .coach_consents
    }
}

/// TrainingPeaks takes no calendar write and its coach session reads no
/// wellness, so a link there offers neither consent: a confirm with no body,
/// as today's clients send it, grants nothing.
async fn a_bodyless_confirm_grants_nothing(w: &World) {
    let link = proposed_to_m2(w).await;
    let confirm_path = format!("{}/{link}/confirm", w.links_path());
    let (status, body) = w
        .send(AxumTestRequest::post(&confirm_path), &w.m2.auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "confirmed");
    assert_consents(&body, NO_CONSENT);
    assert_eq!(w.coach_consents(&w.m2).await, CoachConsents::default());
    let (status, _) = w.end(&link, &w.coach).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

/// Grants the link's platform does not offer are ignored at confirm, never
/// stored on the member's relationship; the link carries no consent of its
/// own, so its per-link consent route is gone; and only the member changes
/// their consents: the coach is refused, an outsider is no member.
async fn unoffered_grants_are_ignored_and_only_the_member_changes_them(w: &World) {
    let link = proposed_to_m2(w).await;
    let both = json!({ "calendar_write": true, "wellness_read": true });
    let (status, body) = w
        .post(&format!("{}/{link}/confirm", w.links_path()), &w.m2, &both)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_consents(&body, NO_CONSENT);
    assert_eq!(
        w.coach_consents(&w.m2).await,
        CoachConsents::default(),
        "a TrainingPeaks link offers no consent, so its confirm grants none"
    );

    let (status, _) = w
        .send(
            AxumTestRequest::put(&format!("{}/{link}/consents", w.links_path())),
            &w.m2.auth,
            Some(&both),
        )
        .await;
    assert!(
        status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED,
        "a link carries no consent: {status}"
    );

    let revoke = json!({ "calendar_write": false });
    assert_denied(
        w.send(
            AxumTestRequest::put(&w.coach_consents_path()),
            &w.coach.auth,
            Some(&revoke),
        )
        .await,
        CONSENTS_MEMBER_ONLY,
    );
    let (status, body) = w
        .send(
            AxumTestRequest::put(&w.coach_consents_path()),
            &w.outsider.auth,
            Some(&revoke),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = w
        .send(
            AxumTestRequest::get(&w.coach_consents_path()),
            &w.m2.auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["wellness_read_supported"], true,
        "a coached member is asked for their wellness whatever their link reads: {body}"
    );
    assert_eq!(body["wellness_read"], false, "{body}");
    assert_eq!(body["wellness_notice_due"], false, "{body}");
    let (status, _) = w.end(&link, &w.coach).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

/// Over an API key a confirm is refused before anything is written, whether
/// or not it grants a consent with it, and so is a grant on the member's
/// relationship; a revoke is not.
async fn an_api_key_never_grants(w: &World) {
    let revoke = json!({ "calendar_write": false });
    let link = proposed_to_m2(w).await;
    let key = api_key(&w.res, w.m2.id).await;
    for confirm in [json!({}), json!({ "wellness_read": true })] {
        assert_denied(
            w.send(
                AxumTestRequest::post(&format!("{}/{link}/confirm", w.links_path())),
                &key,
                Some(&confirm),
            )
            .await,
            OWN_SESSION_REQUIRED,
        );
        assert_eq!(
            w.stored(&link).await.status,
            DelegationStatus::Proposed,
            "bug: a refused confirm of {confirm} confirmed the link"
        );
    }
    let (status, body) = w
        .post(
            &format!("{}/{link}/confirm", w.links_path()),
            &w.m2,
            &json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_consents(&body, NO_CONSENT);
    assert_refused(
        w.send(
            AxumTestRequest::put(&w.coach_consents_path()),
            &key,
            Some(&json!({ "calendar_write": true })),
        )
        .await,
        StatusCode::FORBIDDEN,
        "consent_grant_needs_app",
    );
    assert!(!w.coach_consents(&w.m2).await.calendar_write);
    let (status, body) = w
        .send(
            AxumTestRequest::put(&w.coach_consents_path()),
            &key,
            Some(&revoke),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a revoke works from anywhere: {body}"
    );
    let (status, _) = w.end(&link, &w.coach).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

const OFF_ROSTER_COACH_BODY: &str = "Your TrainingPeaks roster no longer lists Sam Swimmer, so \
     their link in Squad ended. Link them again once they are back on your roster.";
const OFF_ROSTER_MEMBER_BODY: &str = "Casey Coach's TrainingPeaks roster no longer lists you, \
     so your workouts are no longer read through their account in Squad. Ask Casey Coach to \
     link you again, or connect TrainingPeaks yourself.";

/// TrainingPeaks no longer lists the athlete on the coach's roster: the link
/// ends as the system's doing, and both sides are told.
async fn a_roster_drop_ends_the_link_and_tells_both_sides(w: &World) {
    let link = confirmed_by_m2(w).await;
    let ended = end_off_roster(
        &w.res.common.repos,
        &w.res.common.provider_purge,
        w.res.common.notification_service.as_ref(),
        w.m2.id,
        w.m2.tenant,
        PROVIDER,
    )
    .await
    .unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].id.to_string(), link);
    assert_eq!(
        ended[0].revoke_reason,
        Some(DelegationEndReason::NotOnRoster)
    );
    assert_eq!(ended[0].revoked_by, None);
    assert_eq!(w.connection_type(&w.m2).await, None);

    let coach_notice = w.notice(&w.coach, "delegation_off_roster").await;
    assert_notice(
        &coach_notice,
        "TrainingPeaks link ended",
        OFF_ROSTER_COACH_BODY,
    );
    let member_notice = w.notice(&w.m2, "delegation_off_coach_roster").await;
    assert_notice(
        &member_notice,
        "TrainingPeaks link ended",
        OFF_ROSTER_MEMBER_BODY,
    );
    assert_eq!(member_notice["data"]["screen"], "connections");
    // A TrainingPeaks roster lists an athlete on the coaching relation alone,
    // so neither notice points to the app-access setting.
    for notice in [&coach_notice, &member_notice] {
        assert!(
            notice["data"]["params"]
                .get(OFF_ROSTER_CAUSE_PARAM)
                .is_none(),
            "a TrainingPeaks drop stores no cause: {notice}"
        );
    }
}

/// A proposal whose athlete left the roster ends on the next live roster
/// read, before the roster is answered: the coach could no longer see it to
/// withdraw it, while it kept the member from being linked. A roster served
/// from the cache ends nothing.
async fn a_live_roster_read_ends_a_proposal_off_the_roster(w: &World) {
    let link = proposed_to_m2(w).await;
    let refresh = format!("{}?refresh=true", roster_path(w));
    assert_eq!(w.roster_ids(&refresh).await, ["900001", "900002", "900003"]);
    w.dropped.lock().unwrap().push("900002");

    let reads = w.roster_reads();
    assert_eq!(
        w.roster_ids(&roster_path(w)).await,
        ["900001", "900002", "900003"],
        "the cached roster, read before the drop"
    );
    assert_eq!(w.roster_reads(), reads, "served from the cache");
    assert_eq!(w.stored(&link).await.status, DelegationStatus::Proposed);

    assert_eq!(w.roster_ids(&refresh).await, ["900001", "900003"]);
    assert_eq!(w.roster_reads(), reads + 1, "read live");
    let ended = w.stored(&link).await;
    assert_eq!(ended.status, DelegationStatus::Revoked);
    assert_eq!(ended.revoke_reason, Some(DelegationEndReason::NotOnRoster));
    assert_eq!(ended.revoked_by, None);

    let (status, body) = w.get(&w.links_path(), &w.m2).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "the member's request is gone: {body}");
    an_athlete_back_on_the_roster_is_proposed_again(w, &refresh).await;

    // The confirmed link the previous step ended told each side once; this
    // proposal tells each side again.
    for row in w.notices(&w.coach, "delegation_off_roster", 2).await {
        assert_notice(&row, "TrainingPeaks link ended", OFF_ROSTER_COACH_BODY);
    }
    for row in w.notices(&w.m2, "delegation_off_coach_roster", 2).await {
        assert_notice(&row, "TrainingPeaks link ended", OFF_ROSTER_MEMBER_BODY);
    }
}

/// Back on the roster, the athlete whose proposal ended can be proposed to
/// the member again.
async fn an_athlete_back_on_the_roster_is_proposed_again(w: &World, refresh: &str) {
    w.dropped.lock().unwrap().retain(|id| *id != "900002");
    assert_eq!(w.roster_ids(refresh).await, ["900001", "900002", "900003"]);
    let (status, body) = w.propose("900002", w.m2.id).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// An inactive group admits nobody, member or coach, on the group surfaces
/// and in its room alike: only an active group is listed, and both gates ask
/// the one rule.
async fn an_inactive_group_admits_nobody(w: &World) {
    let group_path = format!("/api/groups/{}", w.group);
    let transcript_path = format!("/api/chat/groups/{}/transcript", w.group);
    let chat = ChatRoutes::routes(Arc::clone(&w.res));
    let transcript = |who: &Person| {
        AxumTestRequest::get(&transcript_path)
            .header("authorization", &who.auth)
            .send(chat.clone())
    };
    assert_eq!(w.get(&group_path, &w.m1).await.0, StatusCode::OK);
    assert_eq!(transcript(&w.coach).await.status_code(), StatusCode::OK);

    // The flag alone, so the members' rows stay live.
    let groups = &w.res.common.repos.groups;
    let owner_tenant = groups
        .get_group(&w.group.to_string(), w.m1.tenant)
        .await
        .unwrap()
        .unwrap()
        .tenant_id;
    let deactivated = groups
        .update_group(
            &w.group.to_string(),
            TenantId::parse_str(&owner_tenant).unwrap(),
            &UpdateGroupRequest {
                name: None,
                description: None,
                agent_id: None,
                peer_data_sharing: None,
                respond_mode: None,
                digest_mode: None,
                is_active: Some(false),
            },
            None,
        )
        .await
        .unwrap()
        .expect("the owner's tenant holds the group");
    assert!(!deactivated.is_active);
    for who in [&w.m1, &w.coach] {
        assert_eq!(w.get(&group_path, who).await.0, StatusCode::NOT_FOUND);
        assert_eq!(
            w.get(&format!("{group_path}/members"), who).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(transcript(who).await.status_code(), StatusCode::FORBIDDEN);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_coach_links_trainingpeaks_athletes_and_members_answer() {
    let roster_reads: Calls = Arc::new(Mutex::new(0));
    let dropped: Dropped = Arc::new(Mutex::new(Vec::new()));
    let url = spawn_session_reader(roster_reads.clone(), dropped.clone()).await;
    let w = world(roster_reads, dropped, &url).await;

    the_coach_sees_the_group(&w).await;
    only_the_coach_reads_the_roster_with_the_notice_accepted(&w).await;
    an_unread_role_never_serves_a_cached_roster(&w).await;
    the_roster_suggests_members_by_email(&w).await;
    the_roster_read_grants_the_coach_and_is_cached(&w).await;
    a_new_coach_login_drops_the_cached_roster(&w).await;
    every_proposal_rule_refuses_with_its_reason(&w).await;
    let link = the_coach_proposes(&w).await;
    the_member_is_asked(&w).await;
    each_side_lists_what_it_may_see(&w, &link).await;
    only_the_named_member_confirms_without_a_login_of_their_own(&w, &link).await;
    the_confirm_registers_the_link_and_tells_the_coach(&w, &link).await;
    an_own_login_supersedes_the_link(&w, &link).await;
    a_member_declines_and_the_coach_is_told(&w).await;
    the_coach_withdraws_and_revokes(&w).await;
    a_bodyless_confirm_grants_nothing(&w).await;
    unoffered_grants_are_ignored_and_only_the_member_changes_them(&w).await;
    an_api_key_never_grants(&w).await;
    a_roster_drop_ends_the_link_and_tells_both_sides(&w).await;
    a_live_roster_read_ends_a_proposal_off_the_roster(&w).await;
    an_inactive_group_admits_nobody(&w).await;
}

/// Intervals.icu lists an athlete on a coach's roster only while they let
/// their coaches' apps reach their data, so when its roster drops a linked
/// athlete, both sides are told that setting is the likely cause: each notice
/// stores the cause and reads the body that names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_intervals_icu_roster_drop_names_the_app_access_setting() {
    let roster_reads: Calls = Arc::new(Mutex::new(0));
    let dropped: Dropped = Arc::new(Mutex::new(Vec::new()));
    let url = spawn_session_reader(roster_reads.clone(), dropped.clone()).await;
    let w = world(roster_reads, dropped, &url).await;
    let links = &w.res.common.repos.delegated_connections;

    // A confirmed Intervals.icu link, written straight to the store: the
    // roster read and the confirm that make one are the TrainingPeaks test's
    // subject, the drop is this one's.
    let proposal = DelegatedConnection::propose(
        oauth_providers::INTERVALS_ICU.to_owned(),
        w.group,
        w.coach.id,
        w.coach.tenant,
        w.m1.id,
        RosterAthlete::new("i201", Some(M1_NAME.to_owned()), Some(w.m1.email.clone())),
    );
    let link = links
        .propose(&proposal)
        .await
        .unwrap()
        .expect("the proposal is stored");
    links
        .confirm(link.id, w.m1.id, w.m1.tenant, Timestamp::now())
        .await
        .unwrap()
        .expect("the member confirms the proposal");

    let ended = end_off_roster(
        &w.res.common.repos,
        &w.res.common.provider_purge,
        w.res.common.notification_service.as_ref(),
        w.m1.id,
        w.m1.tenant,
        oauth_providers::INTERVALS_ICU,
    )
    .await
    .unwrap();
    assert_eq!(ended.len(), 1, "the confirmed link ends: {ended:?}");
    assert_eq!(ended[0].id, link.id, "the drop ends the member's link");

    let strings = &w.res.mcp.messaging_strings_registry;
    for (who, wire, key, other) in [
        (
            &w.coach,
            "delegation_off_roster",
            KEY_NOTIFICATION_DELEGATION_OFF_ROSTER_APP_ACCESS_BODY,
            M1_NAME,
        ),
        (
            &w.m1,
            "delegation_off_coach_roster",
            KEY_NOTIFICATION_DELEGATION_OFF_COACH_ROSTER_APP_ACCESS_BODY,
            COACH_NAME,
        ),
    ] {
        let notice = w.notice(who, wire).await;
        assert_eq!(
            notice["data"]["params"][OFF_ROSTER_CAUSE_PARAM], OFF_ROSTER_CAUSE_APP_ACCESS,
            "an Intervals.icu drop stores the app-access cause: {notice}"
        );
        let body = strings.render(key, "en", &[other, GROUP_NAME, "Intervals.icu"]);
        assert!(
            body.contains(other) && body.contains(GROUP_NAME),
            "the catalogue holds {key} with its slots: {body:?}"
        );
        assert_notice(&notice, "Intervals.icu link ended", &body);
    }
}
