// ABOUTME: Calendar sources end to end against a local stand-in for Google: connect, refresh, a refused grant, the digest, disconnect, deletion, the flag gate, routes and turns
// ABOUTME: Red if a connect counts holidays, a spent state connects twice, a refused refresh goes unrecorded, the digest drops or invents an event, a dark route answers, or a turn shows a calendar where it must not (carnet#2035)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use common::{
    create_test_server_resources_with_chat_provider_and_config, create_test_user,
    generate_test_token, test_server_config,
};
use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use helpers::axum_test::AxumTestRequest;
use helpers::notify_capture::{capture_logs, named};
use pierre_auth::config::GoogleSignInConfig;
use pierre_core::errors::ErrorCode;
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::{ConversationSubject, TenantId};
use pierre_database::repositories::{
    CalendarCredentials, CalendarSourceKind, CalendarSourceStatus, NewSubjectConversation,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::calendar_sources::CalendarSourceRoutes;
use pierre_services::calendar_digest::DigestReader;
use pierre_services::calendar_sources::{
    disconnect, finish_connect, fresh_access_token, google_calendar_client, start_connect,
    withdraw_all_grants, GoogleCalendarClient,
};
use pierre_test_support::delegation::{add_group_member, create_coached_group, create_group_agent};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tracing::Level;
use uuid::Uuid;

use crate::helpers::recording_llm::RecordingProvider;
use crate::routine_card_test::{
    person, say, sent_to_the_model, Desk, Person, RecordingScheduler, Sent,
};

/// What the stand-in for Google answers, and what it was asked.
#[derive(Clone, Default)]
struct Google {
    refuse_refresh: Arc<AtomicBool>,
    revoked: Arc<Mutex<Vec<String>>>,
}

async fn token(
    State(google): State<Google>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    match form.get("grant_type").map(String::as_str) {
        // Expires at once, so the first read refreshes.
        Some("authorization_code") => Json(json!({
            "access_token": "access-1",
            "token_type": "Bearer",
            "expires_in": 1,
            "refresh_token": "refresh-1"
        }))
        .into_response(),
        Some("refresh_token") if google.refuse_refresh.load(Ordering::SeqCst) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_grant", "error_description": "Token has been expired or revoked." })),
        )
            .into_response(),
        // Google keeps the refresh token: none comes back.
        Some("refresh_token") => Json(json!({
            "access_token": "access-2",
            "token_type": "Bearer",
            "expires_in": 3600
        }))
        .into_response(),
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn primary() -> Json<Value> {
    Json(json!({ "id": "athlete@example.com" }))
}

async fn calendar_list() -> Json<Value> {
    Json(json!({
        "items": [
            { "id": "athlete@example.com", "summary": "athlete@example.com", "primary": true },
            { "id": "family@group.calendar.google.com", "summary": "Famille" },
            { "id": "fr.canadian#holiday@group.v.calendar.google.com", "summary": "Jours fériés" }
        ]
    }))
}

/// Tomorrow 09:00 to 10:00 busy and 11:00 to 12:00 marked free on the
/// account's own calendar, placed from the window Dravr asked for; nothing on
/// its other calendars.
async fn events(
    Path(calendar): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<Value> {
    if calendar != "athlete@example.com" {
        return Json(json!({ "items": [] }));
    }
    let from = Timestamp::parse_from_rfc3339(query.get("timeMin").expect("timeMin is asked"))
        .expect("timeMin is RFC 3339");
    let at = |hours: i64| (from + Elapsed::hours(hours)).to_rfc3339();
    Json(json!({
        "items": [
            {
                "status": "confirmed",
                "summary": "Travail",
                "start": { "dateTime": at(33) },
                "end": { "dateTime": at(34) }
            },
            {
                "status": "confirmed",
                "summary": "Bloc perso",
                "transparency": "transparent",
                "start": { "dateTime": at(35) },
                "end": { "dateTime": at(36) }
            }
        ]
    }))
}

async fn revoke(
    State(google): State<Google>,
    Form(form): Form<HashMap<String, String>>,
) -> StatusCode {
    if let Some(token) = form.get("token") {
        google.revoked.lock().unwrap().push(token.clone());
    }
    StatusCode::OK
}

/// The stand-in on a local port, and its base URL.
async fn serve_google() -> (Google, String) {
    let google = Google::default();
    let app = Router::new()
        .route("/token", post(token))
        .route("/revoke", post(revoke))
        .route("/calendar/v3/calendars/primary", get(primary))
        .route("/calendar/v3/users/me/calendarList", get(calendar_list))
        .route("/calendar/v3/calendars/{calendar}/events", get(events))
        .with_state(google.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (google, base)
}

pub(crate) struct Setup {
    pub(crate) resources: Arc<ServerContext>,
    model: Arc<RecordingProvider>,
    google: Google,
    base: String,
    pub(crate) user_id: Uuid,
    pub(crate) tenant: TenantId,
    token: String,
}

pub(crate) async fn setup() -> Setup {
    let (google, base) = serve_google().await;
    let mut config = test_server_config();
    "https://app.test".clone_into(&mut config.base_url);
    // As `OAuth2ServerConfig::from_env` lists it, for the sign-in a connect asks for.
    config
        .oauth2_server
        .first_party_redirects
        .web_origins
        .push("https://app.test".to_owned());
    let mut client = GoogleSignInConfig::new(
        "dravr-test-web-client.apps.googleusercontent.com",
        "GOCSPX-test-google-client-secret",
    );
    "https://accounts.google.test/o/oauth2/v2/auth".clone_into(&mut client.authorization_endpoint);
    client.token_endpoint = format!("{base}/token");
    config.oauth2_server.google_sign_in = Some(Box::new(client));
    config.external_services.google_calendar_api_base = Some(format!("{base}/calendar/v3"));
    let model = Arc::new(RecordingProvider::answering("Noted."));
    let resources =
        create_test_server_resources_with_chat_provider_and_config(model.clone(), config)
            .await
            .expect("server resources");
    let (user_id, user) = create_test_user(&resources.agent.database)
        .await
        .expect("test user");
    let token = format!("Bearer {}", generate_test_token(&resources, &user).await);
    let tenant = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .expect("tenants")
        .first()
        .expect("user has a tenant")
        .id;
    Setup {
        resources,
        model,
        google,
        base,
        user_id,
        tenant,
        token,
    }
}

impl Setup {
    fn calendar_api(&self) -> GoogleCalendarClient {
        google_calendar_client(&self.resources.common.config)
    }

    /// Start a connect and return the state Google would send back.
    pub(crate) async fn start(&self) -> String {
        self.start_as(self.tenant, self.user_id).await
    }

    /// Start a connect for `user` and return the state Google would send back.
    async fn start_as(&self, tenant: TenantId, user: Uuid) -> String {
        let url = start_connect(
            &self.resources.common.repos,
            &self.resources.common.config,
            tenant,
            user,
            CalendarSourceKind::Google,
            None,
        )
        .await
        .expect("connect starts");
        assert!(
            url.starts_with("https://accounts.google.test/o/oauth2/v2/auth?"),
            "{url}"
        );
        for expected in [
            "access_type=offline",
            "prompt=consent",
            "calendar.events.readonly",
            "calendar.calendarlist.readonly",
            "code_challenge=",
            "redirect_uri=https%3A%2F%2Fapp.test%2Fapi%2Fcalendar-sources%2Fcallback%2Fgoogle",
        ] {
            assert!(url.contains(expected), "{expected} missing from {url}");
        }
        url.split("&state=")
            .nth(1)
            .and_then(|rest| rest.split('&').next())
            .expect("state in the authorize URL")
            .to_owned()
    }

    async fn connect(&self) -> String {
        self.connect_as(self.tenant, self.user_id).await
    }

    /// Connect `user`'s Google account through the stand-in.
    async fn connect_as(&self, tenant: TenantId, user: Uuid) -> String {
        let state = self.start_as(tenant, user).await;
        finish_connect(
            &self.resources.common.repos,
            &self.resources.common.config,
            &self.calendar_api(),
            CalendarSourceKind::Google,
            &state,
            "code-1",
        )
        .await
        .expect("connect finishes")
        .source_id
    }

    async fn enable_flag(&self) {
        self.enable_flag_for(self.user_id).await;
    }

    async fn enable_flag_for(&self, user: Uuid) {
        self.resources
            .common
            .repos
            .feature_flags
            .set_user_override(user, FeatureKey::CalendarSources, true, None)
            .await
            .expect("flag set");
    }
}

#[tokio::test]
async fn a_connect_stores_the_account_with_every_calendar_but_holidays() {
    let s = setup().await;
    let state = s.start().await;
    let connected = finish_connect(
        &s.resources.common.repos,
        &s.resources.common.config,
        &s.calendar_api(),
        CalendarSourceKind::Google,
        &state,
        "code-1",
    )
    .await
    .expect("connect finishes");
    assert_eq!(
        connected.user_id, s.user_id,
        "bug: the connect is filed under another athlete"
    );
    assert_eq!(
        connected.tenant, s.tenant,
        "bug: the connect is filed under another tenant"
    );

    let sources = s
        .resources
        .common
        .repos
        .calendar_sources
        .list_calendar_sources(s.tenant, s.user_id)
        .await
        .unwrap();
    assert_eq!(
        sources.len(),
        1,
        "bug: the connect did not store one source"
    );
    let source = &sources[0];
    assert_eq!(
        source.kind,
        CalendarSourceKind::Google,
        "bug: the stored source is not a Google one"
    );
    assert_eq!(
        source.account_hint, "athlete@example.com",
        "bug: the stored source's hint is not the account's email"
    );
    assert_eq!(
        source.selected_calendars,
        vec![
            "athlete@example.com".to_owned(),
            "family@group.calendar.google.com".to_owned()
        ],
        "holidays are not counted until the athlete ticks them"
    );
    assert_eq!(
        source
            .credentials
            .refresh_token
            .as_ref()
            .map(ExposeSecret::expose_secret),
        Some("refresh-1"),
        "bug: the connect's refresh token is not stored"
    );

    let replay = finish_connect(
        &s.resources.common.repos,
        &s.resources.common.config,
        &s.calendar_api(),
        CalendarSourceKind::Google,
        &state,
        "code-1",
    )
    .await;
    assert!(replay.is_err(), "a spent state connects nothing");
}

#[tokio::test]
async fn a_refresh_lands_and_a_refused_one_asks_to_reconnect() {
    let s = setup().await;
    let id = s.connect().await;
    let repos = &s.resources.common.repos;
    let read = || async {
        repos
            .calendar_sources
            .get_calendar_source(s.tenant, s.user_id, &id)
            .await
            .unwrap()
            .unwrap()
    };

    let before = read().await;
    let token = fresh_access_token(
        repos,
        &s.resources.common.config,
        s.tenant,
        s.user_id,
        &before,
    )
    .await
    .expect("refreshed");
    assert_eq!(
        token.expose_secret(),
        "access-2",
        "bug: the refresh did not return the new access token"
    );
    let after = read().await;
    assert!(
        after.revision > before.revision,
        "the refreshed pair is stored"
    );
    assert_eq!(
        after
            .credentials
            .refresh_token
            .as_ref()
            .map(ExposeSecret::expose_secret),
        Some("refresh-1"),
        "Google's refresh keeps the stored refresh token"
    );

    // Expire the stored access token, then have Google refuse the grant.
    let expired = CalendarCredentials {
        access_token: Some(SecretString::from("access-2".to_owned())),
        access_expires_at: Some(Timestamp::now() - Elapsed::hours(1)),
        refresh_token: None,
        link_url: None,
    };
    assert!(
        repos
            .calendar_sources
            .swap_calendar_tokens(
                s.tenant,
                s.user_id,
                &id,
                after.revision,
                &expired,
                Timestamp::now()
            )
            .await
            .unwrap(),
        "test setup: the expired tokens were not stored"
    );
    s.google.refuse_refresh.store(true, Ordering::SeqCst);
    let stale = read().await;
    let refused = fresh_access_token(
        repos,
        &s.resources.common.config,
        s.tenant,
        s.user_id,
        &stale,
    )
    .await
    .expect_err("a refused grant fails the read");
    assert_eq!(
        refused.code,
        ErrorCode::AuthInvalid,
        "bug: a refused refresh is not an auth error"
    );
    assert_eq!(
        read().await.status,
        CalendarSourceStatus::NeedsReauth,
        "bug: a refused refresh does not mark the source needs_reauth"
    );
}

#[tokio::test]
async fn a_disconnect_withdraws_the_grant_and_forgets_the_source() {
    let s = setup().await;
    let id = s.connect().await;
    let gone = disconnect(
        &s.resources.common.repos,
        &format!("{}/revoke", s.base),
        s.tenant,
        s.user_id,
        &id,
    )
    .await
    .unwrap();
    assert!(gone, "bug: disconnecting a stored source reports none");
    assert_eq!(
        *s.google.revoked.lock().unwrap(),
        vec!["refresh-1".to_owned()],
        "bug: the grant is not withdrawn with the stored refresh token"
    );
    assert!(
        s.resources
            .common
            .repos
            .calendar_sources
            .list_calendar_sources(s.tenant, s.user_id)
            .await
            .unwrap()
            .is_empty(),
        "bug: a disconnected source is still listed"
    );
}

#[tokio::test]
async fn the_digest_folds_the_selected_calendars_onto_days_and_leaves_free_time_out() {
    let s = setup().await;
    s.connect().await;
    let google = s.calendar_api();
    let zone = Zone::utc();
    let digest = DigestReader {
        repos: &s.resources.common.repos,
        config: &s.resources.common.config,
        google: &google,
    }
    .read(
        s.tenant,
        s.user_id,
        &zone,
        zone.date_at(Timestamp::now()),
        3,
    )
    .await
    .expect("digest");

    assert!(digest.failed.is_empty(), "{:?}", digest.failed);
    assert_eq!(digest.days.len(), 3, "one day per day of the horizon");
    let tomorrow = &digest.days[1];
    assert_eq!(
        tomorrow
            .busy
            .iter()
            .map(|entry| (entry.from_minute, entry.to_minute, entry.title.as_deref()))
            .collect::<Vec<_>>(),
        vec![(540, 600, Some("Travail"))],
        "the busy event lands on its day, the one marked free takes no time"
    );
    assert!(
        digest.days[0].busy.is_empty() && digest.days[2].busy.is_empty(),
        "no event lands on a day it is not on"
    );
}

#[tokio::test]
async fn the_digest_names_an_account_whose_grant_was_refused() {
    let s = setup().await;
    s.connect().await;
    // The connect's access token lapses at once, so the read refreshes.
    s.google.refuse_refresh.store(true, Ordering::SeqCst);
    let google = s.calendar_api();
    let zone = Zone::utc();
    let digest = DigestReader {
        repos: &s.resources.common.repos,
        config: &s.resources.common.config,
        google: &google,
    }
    .read(
        s.tenant,
        s.user_id,
        &zone,
        zone.date_at(Timestamp::now()),
        3,
    )
    .await
    .expect("a refused source does not fail the digest");

    assert_eq!(
        digest.failed.len(),
        1,
        "bug: the refused account is not named once"
    );
    assert_eq!(
        digest.failed[0].account_hint, "athlete@example.com",
        "bug: the failed source is not named by its account"
    );
    assert!(
        digest.failed[0].needs_reconnect,
        "a refused grant asks the athlete to reconnect"
    );
    assert!(
        digest.days.iter().all(|day| day.busy.is_empty()),
        "nothing is read from a refused account"
    );
}

#[tokio::test]
async fn an_account_deletion_withdraws_every_calendar_grant() {
    let s = setup().await;
    s.connect().await;
    withdraw_all_grants(
        &s.resources.common.repos,
        &format!("{}/revoke", s.base),
        s.user_id,
    )
    .await;
    assert_eq!(
        *s.google.revoked.lock().unwrap(),
        vec!["refresh-1".to_owned()],
        "the stored refresh token's grant is withdrawn at Google"
    );
}

#[tokio::test]
async fn the_routes_do_not_exist_for_an_athlete_the_flag_is_off_for() {
    let s = setup().await;
    let router = CalendarSourceRoutes::routes(Arc::clone(&s.resources));
    AxumTestRequest::get("/api/me/calendar-sources")
        .header("Authorization", &s.token)
        .send(router.clone())
        .await
        .assert_status(StatusCode::NOT_FOUND);

    s.enable_flag().await;
    let body = AxumTestRequest::get("/api/me/calendar-sources")
        .header("Authorization", &s.token)
        .send(router.clone())
        .await
        .assert_status(StatusCode::OK)
        .json::<Value>();
    assert_eq!(
        body,
        json!({ "sources": [] }),
        "bug: an athlete with no source lists one"
    );

    AxumTestRequest::put("/api/me/calendar-sources/no-such-source/selection")
        .header("Authorization", &s.token)
        .json(&json!({ "calendars": [] }))
        .send(router)
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_routes_list_the_account_and_serve_its_days_from_google() {
    let s = setup().await;
    s.connect().await;
    s.enable_flag().await;
    let router = CalendarSourceRoutes::routes(Arc::clone(&s.resources));

    let listed = AxumTestRequest::get("/api/me/calendar-sources")
        .header("Authorization", &s.token)
        .send(router.clone())
        .await
        .assert_status(StatusCode::OK)
        .json::<Value>();
    let source = &listed["sources"][0];
    assert_eq!(
        (source["account_hint"].clone(), source["status"].clone()),
        (json!("athlete@example.com"), json!("active")),
        "bug: the route does not list the connected account as active: {listed}"
    );
    let primary: Vec<&Value> = source["calendars"]
        .as_array()
        .unwrap_or_else(|| panic!("bug: the source lists no calendars: {listed}"))
        .iter()
        .filter(|calendar| calendar["primary"] == json!(true))
        .collect();
    assert_eq!(
        primary,
        vec![&json!({
            "id": "athlete@example.com",
            "name": "athlete@example.com",
            "primary": true,
            "selected": true
        })],
        "bug: the route does not list the account's own calendar, read from Google and selected: {listed}"
    );

    let digest = AxumTestRequest::get("/api/me/calendar-sources/digest")
        .header("Authorization", &s.token)
        .send(router)
        .await
        .assert_status(StatusCode::OK)
        .json::<Value>();
    assert_eq!(
        (digest["days"][1]["busy"].clone(), digest["failed"].clone()),
        (
            json!([{ "from_minute": 540, "to_minute": 600, "title": "Travail", "location": null }]),
            json!([])
        ),
        "bug: the digest route did not read tomorrow's busy event from Google: {digest}"
    );
}

/// An ask that plans around the week, as an athlete types it.
const PLAN_ASK: &str = "Plan my sessions around what I have on this week, please.";

impl Setup {
    /// The turn harness over this server, with the athlete writing in a
    /// conversation of their own.
    async fn desk(&self) -> Desk {
        common::init_server_config();
        common::init_test_http_clients();
        let conversation = self
            .resources
            .common
            .repos
            .chat
            .create_conversation(
                &self.user_id.to_string(),
                self.tenant,
                "Calendar",
                "mock-model",
                None,
                None,
            )
            .await
            .expect("conversation")
            .id;
        Desk {
            res: self.resources.clone(),
            model: self.model.clone(),
            scheduler: Arc::new(RecordingScheduler::default()),
            owner: Person {
                user: self.user_id,
                tenant: self.tenant,
                conversation,
            },
        }
    }
}

/// What the model was sent on `sent`'s turn.
async fn told(desk: &Desk, sent: Sent<'_>) -> String {
    let calls = desk.model.calls_so_far();
    say(desk, sent, "Noted.").await;
    sent_to_the_model(desk, calls, PLAN_ASK)
}

#[tokio::test]
async fn the_athletes_own_turn_carries_the_titled_days_and_then_the_rules() {
    let s = setup().await;
    s.connect().await;
    let desk = s.desk().await;
    let owner = desk.owner.clone();

    let dark = told(&desk, Sent::by(&owner, PLAN_ASK)).await;
    assert!(
        !dark.contains("Calendar for this turn:"),
        "bug: a turn was told the calendar while the flag is off: {dark}"
    );

    s.enable_flag().await;
    let sent = told(&desk, Sent::by(&owner, PLAN_ASK)).await;
    let rules = s.resources.mcp.prompt_registry.calendar_context_prompt();
    let lead = sent
        .find("Calendar for this turn:\n")
        .unwrap_or_else(|| panic!("bug: the athlete's turn carries no calendar: {sent}"));
    let rules_at = sent
        .find(rules.trim())
        .unwrap_or_else(|| panic!("bug: the calendar came without its rules: {sent}"));
    let days = sent
        .get(lead..rules_at)
        .unwrap_or_else(|| panic!("bug: the calendar's rules come before its days: {sent}"));
    assert!(
        days.contains("09:00-10:00 Travail"),
        "bug: the busy event is not on its day, titled, between the lead and the rules: {days}"
    );
    assert!(
        !days.contains("Bloc perso"),
        "bug: time the calendar marks free was told as busy: {days}"
    );
}

#[tokio::test]
async fn a_room_turn_says_when_the_athlete_is_busy_and_never_what() {
    let s = setup().await;
    s.connect().await;
    s.enable_flag().await;
    let desk = s.desk().await;
    let owner = desk.owner.clone();

    let sent = told(&desk, Sent::by(&owner, PLAN_ASK).in_a_room()).await;
    assert!(
        sent.contains("Calendar for this turn:\n") && sent.contains("busy 09:00-10:00"),
        "bug: a room turn was not told when the athlete is busy: {sent}"
    );
    assert!(
        !sent.contains("Travail"),
        "bug: a room others read was told what the athlete's event is: {sent}"
    );
}

#[tokio::test]
async fn a_coach_never_gets_a_calendar_in_their_thread_about_an_athlete() {
    let s = setup().await;
    s.connect().await;
    s.enable_flag().await;
    let desk = s.desk().await;
    let repos = &s.resources.common.repos;

    // A human coach whose own calendar is connected and read, the athlete on
    // their roster.
    let coach = person(&s.resources).await;
    s.connect_as(coach.tenant, coach.user).await;
    s.enable_flag_for(coach.user).await;
    let agent = create_group_agent(repos, coach.user, coach.tenant)
        .await
        .unwrap();
    let group = create_coached_group(repos, coach.user, coach.tenant, &agent, "Squad", coach.user)
        .await
        .unwrap();
    add_group_member(repos, group, s.user_id, s.tenant)
        .await
        .unwrap();
    let agent_id = repos
        .groups
        .get_group(&group.to_string(), coach.tenant)
        .await
        .unwrap()
        .expect("test setup bug: the squad is gone")
        .agent_id;
    let thread = Person {
        conversation: repos
            .chat
            .open_subject_conversation(&NewSubjectConversation {
                user_id: &coach.user.to_string(),
                tenant_id: coach.tenant,
                title: "The athlete",
                model: "mock-model",
                agent_id: &agent_id,
                subject: ConversationSubject {
                    athlete_user_id: s.user_id,
                    group_id: group,
                },
            })
            .await
            .unwrap()
            .conversation
            .id,
        ..coach.clone()
    };

    let own = told(&desk, Sent::by(&coach, PLAN_ASK)).await;
    assert!(
        own.contains("Calendar for this turn:\n"),
        "bug: a coach's own conversation was not told their own calendar: {own}"
    );
    let about = told(&desk, Sent::by(&thread, PLAN_ASK)).await;
    assert!(
        !about.contains("Calendar for this turn:"),
        "bug: a coach's thread about an athlete was told a calendar: {about}"
    );
}

#[tokio::test]
async fn a_blank_rules_prompt_sends_no_calendar() {
    let s = setup().await;
    s.connect().await;
    s.enable_flag().await;
    let desk = s.desk().await;
    let owner = desk.owner.clone();
    s.resources.mcp.prompt_registry.update_system_prompt(
        "calendar_context",
        " \n".to_owned(),
        String::new(),
    );

    let (logs, guard) = capture_logs();
    let sent = told(&desk, Sent::by(&owner, PLAN_ASK)).await;
    drop(guard);
    assert!(
        !sent.contains("Calendar for this turn:"),
        "bug: a calendar was sent without its rules: {sent}"
    );
    let warned: Vec<Level> = named(
        &logs,
        "the calendar_context prompt is blank; a calendar is never sent without its rules",
    )
    .iter()
    .map(|line| line.level)
    .collect();
    assert_eq!(
        warned,
        vec![Level::WARN],
        "bug: a turn that dropped its calendar for a blank rules prompt did not warn once"
    );
}
