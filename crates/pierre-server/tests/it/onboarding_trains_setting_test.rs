// ABOUTME: HTTP tests for PUT /api/me/trains, the coach's « I train too » setting (carnet#2150)
// ABOUTME: Pins the step rows each direction leaves, the answers that outlive both, the threads that follow, and who is refused
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::StatusCode;
use axum::Router;
use serde_json::{json, Value};
use uuid::Uuid;

use common::{create_test_server_resources, create_test_user, generate_test_token};
use helpers::axum_test::AxumTestRequest;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::agents::{
    Agent, AgentCategory, AgentVisibility, CreateSystemAgentRequest,
};
use pierre_core::models::{CreateAgentRequest, GuidedFlow, OnboardingState, TenantId};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    NewConversation, OnboardingReset, OnboardingResetScope, OnboardingStepRecord, SlotClaim,
    StalledAtConnect, UserOnboardingRepository,
};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::onboarding::OnboardingRoutes;
use pierre_services::conversation_forge::{self, start_guided_flow};
use pierre_services::default_agent::ROSTER_AGENT_HANDLE;
use pierre_services::intake::IntakeTopic;
use pierre_services::invitation::settle_coach_seat;
use pierre_services::{intake, trains_setting};

/// A signed-in account, and what the setting is read back through.
struct Account {
    resources: Arc<ServerContext>,
    id: Uuid,
    tenant: TenantId,
    auth: String,
}

impl Account {
    /// An account with no role and no step recorded: an athlete's.
    async fn new() -> Self {
        let resources = create_test_server_resources()
            .await
            .expect("server resources");
        let (id, user) = create_test_user(&resources.agent.database)
            .await
            .expect("test user");
        let tenant = resources
            .common
            .repos
            .tenants
            .list_for_user(id)
            .await
            .unwrap()[0]
            .id;
        let auth = format!("Bearer {}", generate_test_token(&resources, &user).await);
        Self {
            resources,
            id,
            tenant,
            auth,
        }
    }

    /// A coach by the role answer alone, no step recorded and no coach access.
    async fn coach() -> Self {
        let account = Self::new().await;
        account
            .repos()
            .users
            .set_coaches_others(account.id, true)
            .await
            .unwrap();
        account
    }

    /// A coach whose coach-seat invitation settled the role: a coach who does
    /// not train, whom nobody asked the athlete steps.
    async fn invited_coach() -> Self {
        let account = Self::new().await;
        settle_coach_seat(account.repos(), account.id, account.tenant, None)
            .await
            .unwrap();
        account
    }

    fn repos(&self) -> &RepositoryRegistry {
        &self.resources.common.repos
    }

    fn router(&self) -> Router {
        OnboardingRoutes::routes(Arc::clone(&self.resources))
    }

    /// `PUT /api/me/trains` with `body`, as `auth` sends it.
    async fn put_trains_as(&self, auth: Option<&str>, body: &Value) -> (StatusCode, Value) {
        let mut request = AxumTestRequest::put("/api/me/trains").json(body);
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }
        let response = request.send(self.router()).await;
        let status = response.status_code();
        let text = response.body_text();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// Turn the setting `on` or off, and hold the route to its answer: the
    /// whole body, and the same value on the status every client reads.
    async fn set(&self, on: bool) {
        let (status, body) = self
            .put_trains_as(Some(&self.auth), &json!({ "trains": on }))
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "bug: the coach's own setting was refused: {body}"
        );
        assert_eq!(
            body,
            json!({ "trains": on }),
            "bug: the reply is not the answer the server now reads"
        );
        assert_eq!(
            self.status().await["trains"],
            json!(on),
            "bug: the onboarding status disagrees with the setting's reply"
        );
    }

    async fn status(&self) -> Value {
        AxumTestRequest::get("/api/me/onboarding-status")
            .header("Authorization", &self.auth)
            .send(self.router())
            .await
            .assert_status(StatusCode::OK)
            .json()
    }

    /// Answer a step the way its own screen does.
    async fn answer(&self, step_id: &str, status: &str) {
        AxumTestRequest::put(&format!("/api/me/onboarding/steps/{step_id}"))
            .header("Authorization", &self.auth)
            .json(&json!({ "status": status }))
            .send(self.router())
            .await
            .assert_status(StatusCode::NO_CONTENT);
    }

    async fn records(&self) -> Vec<OnboardingStepRecord> {
        self.repos()
            .user_onboarding
            .get_onboarding_steps(&self.id.to_string())
            .await
            .unwrap()
    }

    /// Every recorded step and its status.
    async fn steps(&self) -> BTreeMap<String, String> {
        self.records()
            .await
            .into_iter()
            .map(|step| (step.step_id, step.status))
            .collect()
    }

    /// Whether Home's Getting started asks the health screen: its row, open.
    async fn home_asks_the_health_screen(&self) -> bool {
        let list: Value = AxumTestRequest::get("/api/me/getting-started")
            .header("Authorization", &self.auth)
            .send(self.router())
            .await
            .assert_status(StatusCode::OK)
            .json();
        list["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "health_check" && row["done"] == false)
    }

    /// The question a conversation a chat app opens for this account starts
    /// its intake on, as the messaging intake chooses it; `None` when no
    /// intake starts.
    async fn chat_app_opens_on(&self) -> Option<IntakeTopic> {
        let chat = &self.repos().chat;
        let user = self.id.to_string();
        let thread = chat
            .create_conversation(&user, self.tenant, "DM", "mock-model", None, None)
            .await
            .unwrap()
            .id;
        start_guided_flow(self.repos(), self.tenant, &user, &thread).await;
        let opened = chat
            .get_conversation(&thread, &user, self.tenant)
            .await
            .unwrap()
            .expect("the thread just opened");
        let intake = OnboardingState::from_column(opened.onboarding_state.as_deref())
            .is_some_and(|state| state.flow == GuidedFlow::Intake);
        let steps = self.records().await;
        intake.then(|| IntakeTopic::first(&steps))
    }

    /// An athlete-facing agent of the account's own, titled `title`.
    async fn create_agent(&self, title: &str) -> String {
        let request: CreateAgentRequest = serde_json::from_value(json!({
            "title": title, "system_prompt": "Test.", "category": "training", "tags": ["run"]
        }))
        .unwrap();
        self.repos()
            .agents
            .create(self.id, self.tenant, &request)
            .await
            .unwrap()
            .id
            .to_string()
    }

    /// Select an agent of the account's own, as sign-up selects a starter.
    async fn select_an_agent(&self) -> String {
        let agent = self.create_agent("Starter").await;
        self.repos()
            .tenants
            .set_selected_agent(self.tenant, self.id, Some(&agent))
            .await
            .unwrap();
        agent
    }

    /// A system agent titled `title`, newer than every one before it.
    async fn system_agent(&self, title: &str, tags: Vec<String>) -> String {
        self.repos()
            .agents
            .create_system_agent(
                self.id,
                self.tenant,
                &CreateSystemAgentRequest {
                    title: title.to_owned(),
                    description: None,
                    system_prompt: "Test.".to_owned(),
                    category: AgentCategory::Custom,
                    tags,
                    sample_prompts: vec![],
                    visibility: AgentVisibility::Tenant,
                },
            )
            .await
            .unwrap()
            .id
            .to_string()
    }

    /// The catalogue a person's own thread resolves from: an athlete's agent,
    /// then the roster agent, which the list (newest first) puts ahead.
    async fn catalogue(&self) -> Catalogue {
        let athlete = self.system_agent("Endurance", vec![]).await;
        let roster = self
            .system_agent("Roster Agent", vec![Agent::COACH_TOOL_TAG.to_owned()])
            .await;
        let handle = self
            .repos()
            .store_listings
            .assign_catalogue_handle(&roster, self.tenant)
            .await
            .unwrap();
        assert_eq!(
            handle, ROSTER_AGENT_HANDLE,
            "test setup bug: the roster agent took another handle"
        );
        Catalogue { athlete, roster }
    }

    /// Their own Home thread, bound to `agent`.
    async fn home_thread(&self, agent: &str) -> String {
        let chat = &self.repos().chat;
        let user = self.id.to_string();
        let thread = chat
            .create_conversation(&user, self.tenant, "Home", "mock-model", Some(agent), None)
            .await
            .unwrap()
            .id;
        assert!(
            chat.designate_personal_conversation(&thread, &user, self.tenant)
                .await
                .unwrap(),
            "test setup bug: the thread is not their Home"
        );
        thread
    }

    /// Their own « Mon plan » thread, bound to `agent`.
    async fn plan_thread(&self, agent: &str) -> String {
        let user = self.id.to_string();
        let opened = self
            .repos()
            .chat
            .create_conversation_within_cap(
                &NewConversation {
                    id: None,
                    user_id: &user,
                    tenant_id: self.tenant,
                    title: "Mon plan",
                    model: "mock-model",
                    agent_id: Some(agent),
                    group_id: None,
                    plan_thread: true,
                },
                None,
            )
            .await
            .unwrap();
        match opened {
            SlotClaim::Claimed(thread) => thread.id,
            SlotClaim::AtCap { current } => {
                panic!("test setup bug: no cap was set, yet {current} threads refused one")
            }
        }
    }

    /// The agent `thread` answers with.
    async fn bound(&self, thread: &str) -> Option<String> {
        self.repos()
            .chat
            .get_conversation(thread, &self.id.to_string(), self.tenant)
            .await
            .unwrap()
            .expect("the thread is still there")
            .agent_id
    }

    async fn selected_agent(&self) -> Option<String> {
        self.repos()
            .tenants
            .get_selected_agent(self.tenant, self.id)
            .await
            .unwrap()
    }

    /// Select `agent`, as every pick of an agent for Home does: the topic a
    /// pick opens and `/agent add` both write the selection.
    async fn select(&self, agent: &str) {
        self.repos()
            .tenants
            .set_selected_agent(self.tenant, self.id, Some(agent))
            .await
            .unwrap();
    }

    /// Point `thread` at `agent`.
    async fn rebind(&self, thread: &str, agent: &str) {
        assert!(
            self.repos()
                .chat
                .set_conversation_agent_id(thread, Some(agent), self.tenant)
                .await
                .unwrap(),
            "test setup bug: the thread to rebind is gone"
        );
    }

    /// A registry of its own over the account's database, whose repositories
    /// a test may wrap.
    fn registry(&self) -> RepositoryRegistry {
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => RepositoryRegistry::from_sqlite(Arc::clone(db)),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => RepositoryRegistry::from_postgres(Arc::clone(db)),
        }
    }
}

/// The system agents a person's own thread resolves from.
struct Catalogue {
    /// The first athlete-facing one: a person who trains.
    athlete: String,
    /// The roster agent: a coach who does not train.
    roster: String,
}

fn rows(steps: &[(&str, &str)]) -> BTreeMap<String, String> {
    steps
        .iter()
        .map(|(step, status)| ((*step).to_owned(), (*status).to_owned()))
        .collect()
}

/// The invitation recorded both athlete steps as not theirs. On takes both
/// rows away, so the PAR-Q nobody asked them is asked: by Home and by a chat
/// app alike.
#[tokio::test]
async fn an_invited_coach_who_turns_it_on_trains_and_still_owes_the_health_screen() {
    let coach = Account::invited_coach().await;
    assert_eq!(
        coach.status().await["trains"],
        false,
        "test setup bug: the invitation settles a coach who does not train"
    );
    assert!(
        !coach.home_asks_the_health_screen().await && coach.chat_app_opens_on().await.is_none(),
        "test setup bug: a coach who does not train is asked the PAR-Q"
    );

    coach.set(true).await;

    assert_eq!(
        coach.steps().await,
        rows(&[("profile_type", "complete"), ("coach_seat", "complete")]),
        "bug: the PAR-Q nobody asked is recorded, or the seat's own rows moved"
    );
    assert!(
        coach.home_asks_the_health_screen().await,
        "bug: Home no longer asks the PAR-Q"
    );
    assert_eq!(
        coach.chat_app_opens_on().await,
        Some(IntakeTopic::HeartCondition),
        "bug: a chat app does not open on the PAR-Q, or asks the role again"
    );
    let status = coach.status().await;
    assert_eq!(
        (&status["coaches_others"], &status["settled_by_invite"]),
        (&json!(true), &json!(true)),
        "bug: the setting changed the role or the seat: {status}"
    );
}

/// Off records the coach-only answer on the setting's own row, the role
/// answered, and the athlete's agent released. Nothing asks them the PAR-Q,
/// although no row of its own says it is not theirs.
#[tokio::test]
async fn turning_it_off_records_the_coach_only_answer_on_its_own_row() {
    let coach = Account::coach().await;
    coach.answer("profile_type", "complete").await;
    let agent = coach.select_an_agent().await;
    assert_eq!(
        coach.selected_agent().await,
        Some(agent),
        "test setup bug: no agent is selected"
    );

    coach.set(false).await;

    assert_eq!(
        coach.steps().await,
        rows(&[
            ("own_training", "not_applicable"),
            ("profile_type", "complete")
        ]),
        "bug: off wrote an athlete step, or left the role open"
    );
    assert_eq!(
        coach.selected_agent().await,
        None,
        "bug: a coach who does not train keeps an athlete's agent"
    );
    assert!(
        !coach.home_asks_the_health_screen().await,
        "bug: Home asks the PAR-Q of a coach who does not train"
    );
    assert_eq!(
        coach.chat_app_opens_on().await,
        None,
        "bug: a chat app asks the PAR-Q of a coach who does not train"
    );
}

/// Off then on again is the state before: an invited coach who never answered
/// the PAR-Q owes it the second time too.
#[tokio::test]
async fn on_again_after_off_leaves_the_health_screen_to_ask() {
    let coach = Account::invited_coach().await;
    coach.set(true).await;
    coach.set(false).await;
    assert_eq!(
        coach.steps().await,
        rows(&[
            ("own_training", "not_applicable"),
            ("profile_type", "complete"),
            ("coach_seat", "complete"),
        ]),
        "bug: off did not record the coach-only answer on its own row"
    );
    coach.set(true).await;
    assert!(
        coach.home_asks_the_health_screen().await,
        "bug: Home no longer asks a PAR-Q never answered"
    );
    assert_eq!(
        coach.chat_app_opens_on().await,
        Some(IntakeTopic::HeartCondition),
        "bug: a chat app does not open on a PAR-Q never answered"
    );
}

/// Sending an answer already on record changes nothing: no step row, and no
/// thread they pointed at the other side's agent since.
#[tokio::test]
async fn each_direction_is_idempotent() {
    let coach = Account::invited_coach().await;
    let catalogue = coach.catalogue().await;
    let plan = coach.plan_thread(&catalogue.roster).await;
    for (on, other_side) in [(false, &catalogue.athlete), (true, &catalogue.roster)] {
        coach.set(on).await;
        coach.rebind(&plan, other_side).await;
        let once = coach.steps().await;

        coach.set(on).await;

        assert_eq!(coach.steps().await, once, "bug: a repeated {on} moved rows");
        assert_eq!(
            coach.bound(&plan).await.as_ref(),
            Some(other_side),
            "bug: a repeated {on} moved a thread they had pointed elsewhere"
        );
    }
}

/// A health screen the coach answered outlives both directions, its row
/// untouched, and is never asked twice.
#[tokio::test]
async fn an_answered_health_screen_survives_off_and_on() {
    let coach = Account::coach().await;
    coach.answer("profile_type", "complete").await;
    coach.answer("parq", "complete").await;
    let parq = |steps: Vec<OnboardingStepRecord>| {
        steps
            .into_iter()
            .find(|step| step.step_id == "parq")
            .expect("the answered PAR-Q has its row")
    };
    let answered = parq(coach.records().await);

    coach.set(false).await;
    assert_eq!(
        coach.steps().await,
        rows(&[
            ("own_training", "not_applicable"),
            ("parq", "complete"),
            ("profile_type", "complete"),
        ]),
        "bug: the coach-only answer took the answered PAR-Q's row"
    );
    coach.set(true).await;

    assert_eq!(
        parq(coach.records().await),
        answered,
        "bug: the answered PAR-Q was lost or written again"
    );
    assert!(
        !coach.home_asks_the_health_screen().await && coach.chat_app_opens_on().await.is_none(),
        "bug: an answered PAR-Q is asked again"
    );
}

/// Off then on gives back the rows as they were: an answered about-you, and
/// a health screen put off, which Home still asks and a chat app does not.
#[tokio::test]
async fn off_then_on_leaves_an_answered_about_you_and_a_screen_put_off_as_they_were() {
    let coach = Account::coach().await;
    coach.answer("profile_type", "complete").await;
    coach.answer("about_you", "complete").await;
    coach.answer("parq", "skipped").await;
    let before = coach.records().await;

    coach.set(false).await;
    assert_eq!(
        coach.steps().await,
        rows(&[
            ("about_you", "complete"),
            ("own_training", "not_applicable"),
            ("parq", "skipped"),
            ("profile_type", "complete"),
        ]),
        "bug: turning training off wrote over a step they answered or put off"
    );
    coach.set(true).await;

    assert_eq!(
        coach.records().await,
        before,
        "bug: off then on did not give back the rows as they were"
    );
    assert!(
        coach.home_asks_the_health_screen().await,
        "bug: Home no longer asks the PAR-Q they put off"
    );
    assert_eq!(
        coach.chat_app_opens_on().await,
        None,
        "bug: a chat app asks again a PAR-Q they put off"
    );
}

/// With both athlete steps answered, off then on keeps both rows untouched:
/// the coach-only answer has a row of its own.
#[tokio::test]
async fn with_both_steps_answered_off_then_on_keeps_both() {
    let coach = Account::coach().await;
    for step in ["profile_type", "about_you", "parq"] {
        coach.answer(step, "complete").await;
    }
    let before = coach.records().await;

    coach.set(false).await;
    coach.set(true).await;

    assert_eq!(
        coach.records().await,
        before,
        "bug: an answered step did not survive turning training off and on"
    );
}

/// A coach who put the role question off answers it here, either way.
#[tokio::test]
async fn the_setting_answers_a_role_question_never_answered() {
    for on in [true, false] {
        let coach = Account::coach().await;
        coach.answer("profile_type", "skipped").await;
        assert!(
            coach.status().await["trains"].is_null(),
            "test setup bug: a role put off reads as an answer"
        );
        coach.set(on).await;
        assert_eq!(
            coach.steps().await.get("profile_type").map(String::as_str),
            Some("complete"),
            "bug: {on} left the role question open"
        );
    }
}

/// Coach access makes a coach too, with no role answer behind it: a
/// TrainingPeaks coach account grants it to whoever connects one. Either
/// answer records that they coach others, as every surface records a coach,
/// so a coach who loses the access later still has the setting.
#[tokio::test]
async fn coach_access_alone_may_set_it_and_records_the_role() {
    for first in [false, true] {
        let coach = Account::new().await;
        coach
            .repos()
            .users
            .set_manages_roster(coach.id, true)
            .await
            .unwrap();
        assert_eq!(
            coach.status().await["coaches_others"],
            false,
            "test setup bug: the role is already on record"
        );

        coach.set(first).await;

        assert_eq!(
            coach.status().await["coaches_others"],
            true,
            "bug: training set to {first} left a coach with access and no role"
        );
        coach.set(!first).await;
    }
}

/// Someone who answered that they only coach, then gave the role up, still
/// reads as not training: they may take their own training back, and are an
/// athlete like any other from there.
#[tokio::test]
async fn a_coach_only_answer_left_without_the_role_may_be_turned_on() {
    let person = Account::new().await;
    person.answer("parq", "not_applicable").await;
    assert_eq!(
        person.status().await["coaches_others"],
        false,
        "test setup bug: the role is still on record"
    );

    person.set(true).await;

    let (status, body) = person
        .put_trains_as(Some(&person.auth), &json!({ "trains": false }))
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "bug: an athlete again set whether they train: {body}"
    );
    assert_eq!(
        body["details"]["reason"], "not_a_coach",
        "bug: the refusal does not say why: {body}"
    );
    assert_eq!(
        person.status().await["trains"],
        true,
        "bug: a refused answer was written"
    );
}

/// The setting is a coach's. An athlete who sent `false` would lose their own
/// steps, so both directions are refused and nothing is written.
#[tokio::test]
async fn an_athlete_is_refused_in_both_directions_and_keeps_their_steps() {
    let athlete = Account::new().await;
    athlete.answer("profile_type", "complete").await;
    athlete.answer("about_you", "complete").await;
    let agent = athlete.select_an_agent().await;
    let before = athlete.records().await;

    for on in [false, true] {
        let (status, body) = athlete
            .put_trains_as(Some(&athlete.auth), &json!({ "trains": on }))
            .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "bug: an athlete set whether they train: {body}"
        );
        assert_eq!(
            body["code"], "PermissionDenied",
            "bug: the refusal has another code: {body}"
        );
        assert_eq!(
            body["details"]["reason"], "not_a_coach",
            "bug: the refusal does not say why: {body}"
        );
        assert_eq!(
            body["message"], "Only a coach can say whether they also train",
            "bug: the refusal reads otherwise: {body}"
        );
    }

    assert_eq!(
        athlete.records().await,
        before,
        "bug: a refused answer wrote a step row"
    );
    assert_eq!(
        athlete.selected_agent().await,
        Some(agent),
        "bug: a refused answer released the athlete's agent"
    );
    assert_eq!(
        athlete.status().await["trains"],
        true,
        "bug: a refused answer changed what the athlete reads"
    );
}

/// An API key is the coach's own credential in someone else's app: it never
/// sets what their health screen hangs on.
#[tokio::test]
async fn an_outside_client_is_refused_and_writes_nothing() {
    let coach = Account::invited_coach().await;
    let before = coach.records().await;
    let api_key = common::issue_test_api_key(&coach.resources.agent.database, coach.id, "script")
        .await
        .unwrap();

    let (status, body) = coach
        .put_trains_as(Some(&api_key), &json!({ "trains": true }))
        .await;

    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "bug: an outside client set whether the coach trains: {body}"
    );
    assert_eq!(
        body["code"], "PermissionDenied",
        "bug: the refusal has another code: {body}"
    );
    assert!(
        body["details"].is_null(),
        "bug: the coach is a coach, so the refusal is the client's, not the account's: {body}"
    );
    assert_eq!(
        coach.records().await,
        before,
        "bug: a refused client wrote a step row"
    );
}

#[tokio::test]
async fn a_request_with_no_session_is_unauthorized() {
    let coach = Account::invited_coach().await;
    let (status, body) = coach.put_trains_as(None, &json!({ "trains": true })).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "bug: a request with no session was let through: {body}"
    );
    assert_eq!(
        body["code"], "AuthInvalid",
        "bug: the refusal has another code: {body}"
    );
    assert_eq!(
        coach.status().await["trains"],
        false,
        "bug: a request with no session wrote the answer"
    );
}

/// A body without the answer is no answer: never read as `false`.
#[tokio::test]
async fn a_body_with_no_answer_is_refused() {
    let coach = Account::invited_coach().await;
    coach.set(true).await;
    for body in [
        json!({}),
        json!({ "trains": null }),
        json!({ "trains": "no" }),
    ] {
        let (status, reply) = coach.put_trains_as(Some(&coach.auth), &body).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "bug: {body} was read as an answer: {reply}"
        );
    }
    assert_eq!(
        coach.status().await["trains"],
        true,
        "bug: a body with no answer wrote one"
    );
}

/// The real repository, with what a client would have read after each write.
///
/// A double only in that it looks: every call is the live repository's. The
/// order of the writes inside one request shows in no request after it.
struct Watched {
    live: Arc<dyn UserOnboardingRepository>,
    /// The step written or cleared, and `trains` as it read right after.
    reads: Mutex<Vec<(String, Option<bool>)>>,
}

impl Watched {
    async fn read_after(&self, user_id: &str, step_id: &str) -> AppResult<()> {
        let read = intake::trains(&self.live.get_onboarding_steps(user_id).await?);
        self.reads.lock().unwrap().push((step_id.to_owned(), read));
        Ok(())
    }
}

#[async_trait]
impl UserOnboardingRepository for Watched {
    async fn set_onboarding_step(
        &self,
        user_id: &str,
        step_id: &str,
        status: &str,
        chosen_channel: Option<&str>,
        tenant_id: Option<&str>,
    ) -> AppResult<()> {
        self.live
            .set_onboarding_step(user_id, step_id, status, chosen_channel, tenant_id)
            .await?;
        self.read_after(user_id, step_id).await
    }

    async fn clear_onboarding_step(
        &self,
        user_id: &str,
        step_id: &str,
        status: &str,
    ) -> AppResult<()> {
        self.live
            .clear_onboarding_step(user_id, step_id, status)
            .await?;
        self.read_after(user_id, step_id).await
    }

    async fn get_onboarding_steps(&self, user_id: &str) -> AppResult<Vec<OnboardingStepRecord>> {
        self.live.get_onboarding_steps(user_id).await
    }

    async fn list_stalled_at_connect(&self, limit: i64) -> AppResult<Vec<StalledAtConnect>> {
        self.live.list_stalled_at_connect(limit).await
    }

    async fn reset_onboarding(
        &self,
        user_id: &str,
        scope: OnboardingResetScope,
    ) -> AppResult<OnboardingReset> {
        self.live.reset_onboarding(user_id, scope).await
    }
}

/// No read while the rows are being written says a coach who just turned it
/// off trains (carnet#2060), and a role already answered is not written again:
/// the connect-stall sweep dates the athlete's answer by that row.
#[tokio::test]
async fn no_read_between_the_writes_says_a_coach_who_turned_it_off_trains() {
    for (role, expected) in [
        (
            "skipped",
            vec![("own_training", Some(false)), ("profile_type", Some(false))],
        ),
        ("complete", vec![("own_training", Some(false))]),
    ] {
        let coach = Account::coach().await;
        coach.answer("profile_type", role).await;
        let mut repos = coach.registry();
        let watched = Arc::new(Watched {
            live: Arc::clone(&repos.user_onboarding),
            reads: Mutex::new(Vec::new()),
        });
        repos.user_onboarding = Arc::<Watched>::clone(&watched);

        assert_eq!(
            trains_setting::set_trains(&repos, coach.id, None, false)
                .await
                .unwrap(),
            Some(false),
            "bug: the setting answered other than what it wrote"
        );

        let reads = watched.reads.lock().unwrap().clone();
        let reads: Vec<_> = reads.iter().map(|(s, read)| (s.as_str(), *read)).collect();
        assert_eq!(
            reads, expected,
            "bug: from a role {role}, a read between the writes said otherwise"
        );
    }
}

/// A coach-only coach's own threads were bound to the roster agent, whose
/// prompt never talks about their own training. Turning training on moves
/// Home and « Mon plan » to an athlete's agent.
#[tokio::test]
async fn turning_it_on_moves_their_own_threads_off_the_roster_agent() {
    let coach = Account::invited_coach().await;
    let catalogue = coach.catalogue().await;
    let home = coach.home_thread(&catalogue.roster).await;
    let plan = coach.plan_thread(&catalogue.roster).await;

    coach.set(true).await;

    assert_eq!(
        coach.bound(&home).await,
        Some(catalogue.athlete.clone()),
        "bug: Home still answers with the roster agent"
    );
    assert_eq!(
        coach.bound(&plan).await,
        Some(catalogue.athlete),
        "bug: « Mon plan » still answers with the roster agent"
    );
}

/// The roster agent a coach who did not train selected is no athlete's agent:
/// turning training on clears it, so neither Home nor their messaging DM
/// answers with it again.
#[tokio::test]
async fn turning_it_on_drops_a_roster_agent_they_selected() {
    let coach = Account::invited_coach().await;
    let catalogue = coach.catalogue().await;
    coach.select(&catalogue.roster).await;
    let home = coach.home_thread(&catalogue.roster).await;

    coach.set(true).await;

    assert_eq!(
        coach.selected_agent().await,
        None,
        "bug: a coach who trains keeps the roster agent selected"
    );
    assert_eq!(
        coach.bound(&home).await,
        Some(catalogue.athlete.clone()),
        "bug: Home still answers with the roster agent they selected"
    );
    assert_eq!(
        conversation_forge::selected_or_system_agent(coach.repos(), coach.tenant, coach.id).await,
        Some(catalogue.athlete),
        "bug: their messaging DM still rebinds to the roster agent"
    );
}

/// Turning training off moves the threads on the athlete's starter, the
/// system agent signup selected, to the roster agent.
#[tokio::test]
async fn turning_it_off_moves_their_own_threads_to_the_roster_agent() {
    let coach = Account::coach().await;
    coach.answer("profile_type", "complete").await;
    let catalogue = coach.catalogue().await;
    coach.select(&catalogue.athlete).await;
    let home = coach.home_thread(&catalogue.athlete).await;
    let plan = coach.plan_thread(&catalogue.athlete).await;

    coach.set(false).await;

    assert_eq!(
        coach.bound(&home).await,
        Some(catalogue.roster.clone()),
        "bug: Home still answers with the starter signup selected"
    );
    assert_eq!(
        coach.bound(&plan).await,
        Some(catalogue.roster),
        "bug: « Mon plan » still answers with an athlete's agent"
    );
    assert_eq!(
        coach.selected_agent().await,
        None,
        "bug: a coach who does not train keeps the starter selected"
    );
}

/// Home on an agent they picked, which the pick also selected, keeps it in
/// either direction, while « Mon plan » on the system default follows.
#[tokio::test]
async fn a_thread_on_an_agent_they_picked_keeps_it() {
    let coach = Account::coach().await;
    coach.answer("profile_type", "complete").await;
    let catalogue = coach.catalogue().await;
    let tempo = coach.create_agent("Tempo").await;
    coach.select(&tempo).await;
    let home = coach.home_thread(&tempo).await;
    let plan = coach.plan_thread(&catalogue.athlete).await;

    coach.set(false).await;
    assert_eq!(
        coach.bound(&home).await,
        Some(tempo.clone()),
        "bug: turning training off took the agent they picked"
    );
    assert_eq!(
        coach.bound(&plan).await,
        Some(catalogue.roster),
        "bug: the plan thread on an athlete's agent did not follow"
    );

    coach.set(true).await;
    assert_eq!(
        coach.bound(&home).await,
        Some(tempo),
        "bug: turning training on took the agent they picked"
    );
    assert_eq!(
        coach.bound(&plan).await,
        Some(catalogue.athlete),
        "bug: the plan thread on the roster agent did not follow"
    );
}

/// The step rows, with one step's first write failing: a double only to reach
/// a failure part-way through the setting, which the live repository never
/// gives on demand. Every other call is the live repository's.
struct FailsOnce {
    live: Arc<dyn UserOnboardingRepository>,
    /// The step whose next write fails, until one has.
    step: Mutex<Option<&'static str>>,
}

#[async_trait]
impl UserOnboardingRepository for FailsOnce {
    async fn set_onboarding_step(
        &self,
        user_id: &str,
        step_id: &str,
        status: &str,
        chosen_channel: Option<&str>,
        tenant_id: Option<&str>,
    ) -> AppResult<()> {
        let fails = self.step.lock().unwrap().take_if(|step| *step == step_id);
        if fails.is_some() {
            return Err(AppError::internal("the step write failed"));
        }
        self.live
            .set_onboarding_step(user_id, step_id, status, chosen_channel, tenant_id)
            .await
    }

    async fn clear_onboarding_step(
        &self,
        user_id: &str,
        step_id: &str,
        status: &str,
    ) -> AppResult<()> {
        self.live
            .clear_onboarding_step(user_id, step_id, status)
            .await
    }

    async fn get_onboarding_steps(&self, user_id: &str) -> AppResult<Vec<OnboardingStepRecord>> {
        self.live.get_onboarding_steps(user_id).await
    }

    async fn list_stalled_at_connect(&self, limit: i64) -> AppResult<Vec<StalledAtConnect>> {
        self.live.list_stalled_at_connect(limit).await
    }

    async fn reset_onboarding(
        &self,
        user_id: &str,
        scope: OnboardingResetScope,
    ) -> AppResult<OnboardingReset> {
        self.live.reset_onboarding(user_id, scope).await
    }
}

/// Off that failed part-way finishes when it is sent again. The threads move
/// before any step row, so the failed call already moved them; the retry
/// writes the answer and releases the selection, which nothing before it
/// reads.
#[tokio::test]
async fn off_that_failed_part_way_finishes_when_sent_again() {
    let coach = Account::coach().await;
    coach.answer("profile_type", "complete").await;
    let catalogue = coach.catalogue().await;
    coach.select(&catalogue.athlete).await;
    let home = coach.home_thread(&catalogue.athlete).await;
    let mut repos = coach.registry();
    repos.user_onboarding = Arc::new(FailsOnce {
        live: Arc::clone(&repos.user_onboarding),
        step: Mutex::new(Some("own_training")),
    });

    assert!(
        trains_setting::set_trains(&repos, coach.id, None, false)
            .await
            .is_err(),
        "test setup bug: the coach-only answer was written"
    );
    assert_eq!(
        coach.status().await["trains"],
        true,
        "test setup bug: the failed call recorded the answer"
    );
    assert_eq!(
        coach.bound(&home).await,
        Some(catalogue.roster.clone()),
        "bug: the threads did not move before the step rows"
    );

    coach.set(false).await;

    assert_eq!(
        coach.bound(&home).await,
        Some(catalogue.roster),
        "bug: the retry moved Home off the roster agent"
    );
    assert_eq!(
        coach.selected_agent().await,
        None,
        "bug: the retry left the athlete's agent selected"
    );
}
