// ABOUTME: A recorded group turn cut while storing its question: one row, one room entry, one post, one answer
// ABOUTME: Resumes each prefix a dead run can leave, and cuts live and delivered turns while the post is parked
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The question of a turn cut on its way through storing it (carnet#2136).
//!
//! A recorded turn in a connected group's room stores its question in four
//! steps: the chat row, its room entry, the claim on the turn's row, and the
//! post into the group's chat. A run can die, or be cut by a drain, a hang-up
//! or a stop, between any two of them, and another run then takes the turn
//! over. This suite leaves each prefix a dead run can leave and delivers the
//! turn, then cuts running turns while their post is held in the chat's API,
//! and counts what the athlete, the room and the chat end up with: one of
//! each. A run that died between the claim and the post leaves the chat
//! without it, since a question posted twice is worse than one kept in the
//! app.

#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::stages::persistence::persist_user_message;
use pierre_chat_pipeline::turn_stop::question_blocks;
use pierre_chat_pipeline::{InputSource, QuotaState, TurnInput, TurnOrigin};
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, ConnectGroupChat, GroupChatConnectCode, GroupChatConnectOutcome,
    GroupDigestMode, GroupMember, GroupRespondMode, GroupRole, RoomEntryBody,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    AddMessageParams, CarriedReads, ConnectionType, ConversationTurnId, MessageRecord, TenantId,
    UsageAttribution, STOPPED_TURN_FINISH_REASON,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{ResumableTurnRow, TurnClaim, TurnLease};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use pierre_mcp_server::services::turn_lease::MAX_TURN_ATTEMPTS;
use pierre_mcp_server::services::turn_lifecycle::DrainReport;
use pierre_mcp_server::services::turn_runner::TurnRunner;
use pierre_services::channel_adapters::ChannelAdapterFactory;
use pierre_services::group_chat_poster::GroupChatPoster;
use pierre_test_support::delegation::create_group_agent;
use pierre_tool_runtime::tool_access::CallerRole;
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout, Instant};
use tower::ServiceExt;
use uuid::Uuid;

use crate::common::{
    create_sibling_server_resources_with_chat_provider_and_runner,
    create_test_server_resources_with_chat_provider_and_runner, create_test_user_with_plan,
    generate_test_token,
};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::cloud_tasks_stub::{
    cloud_tasks_turn_runner, QueueStub, ReceivedTask, SERVICE_ACCOUNT, TARGET,
};
use crate::helpers::drained_turn::ParkedProvider;
use crate::helpers::google_token::{GoogleClaims, TestSigner};
use crate::helpers::offline_channel::OfflineSendAdapters;
use crate::helpers::room_reads::room_page;

/// Too short for the turn to ask the model which language it is in, so the
/// model is only ever asked for the answer.
const QUESTION: &str = "Hill reps?";
const ANSWER: &str = "Keep them short and controlled.";
/// The chat the group is connected to.
const CHAT: &str = "-1002136";

/// How long any wait here lasts before it fails its test.
const WAIT: Duration = Duration::from_secs(30);
/// The drain's grace: short, since the parked turn always outlives it.
const GRACE: Duration = Duration::from_millis(50);
/// The drain's signal window: longer than a test ever holds the post.
const SIGNAL_WINDOW: Duration = Duration::from_mins(2);

/// A group chat that holds the member's question until the test opens its
/// gate, as a slow channel API does, and records what it finished posting.
struct GatedPoster {
    open: watch::Sender<bool>,
    entered: watch::Sender<bool>,
    sent: Mutex<Vec<String>>,
}

impl GatedPoster {
    fn new(open: bool) -> Arc<Self> {
        Arc::new(Self {
            open: watch::channel(open).0,
            entered: watch::channel(false).0,
            sent: Mutex::new(Vec::new()),
        })
    }

    /// Whether `text` is the athlete's question as the chat reads it: under
    /// their name, which no agent reply is.
    fn is_question(text: &str) -> bool {
        text.ends_with(&format!(": {QUESTION}"))
    }

    fn release(&self) {
        self.open.send_replace(true);
    }

    /// Wait until the question's post is held at the gate.
    async fn holds_the_question(&self) {
        let mut entered = self.entered.subscribe();
        let seen = timeout(WAIT, entered.wait_for(|entered| *entered))
            .await
            .is_ok();
        assert!(seen, "the question's post never reached the group chat");
    }

    /// How many times the question was posted to the end.
    fn questions(&self) -> usize {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|text| Self::is_question(text))
            .count()
    }
}

#[async_trait]
impl GroupChatPoster for GatedPoster {
    async fn post(
        &self,
        _tenant_id: TenantId,
        _channel_type: ChannelType,
        _chat_id: &str,
        text: &str,
    ) -> usize {
        if Self::is_question(text) {
            self.entered.send_replace(true);
            let mut gate = self.open.subscribe();
            let opened = gate.wait_for(|open| *open).await.is_ok();
            assert!(opened, "the gate outlives the post it holds");
        }
        self.sent.lock().unwrap().push(text.to_owned());
        1
    }
}

/// How often the athlete's question and its answer ended up where each goes.
#[derive(Debug, PartialEq, Eq)]
struct Tally {
    /// The question's rows in the athlete's thread.
    questions: usize,
    /// The question's entries in the group's room.
    entries: usize,
    /// The question's posts in the group's chat.
    posts: usize,
    /// The agent's answers in the athlete's thread.
    answers: usize,
}

/// Everything once.
const ONCE: Tally = Tally {
    questions: 1,
    entries: 1,
    posts: 1,
    answers: 1,
};

/// How far a run that died got with its question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Died {
    BeforeTheRow,
    AfterTheRow,
    AfterTheRoomEntry,
    AfterTheClaim,
}

/// How a dead run's lease reads to the next one.
#[derive(Debug, Clone, Copy)]
enum Lease {
    /// The run gave the turn back on its way out.
    Released,
    /// The instance died with the turn, and the lease ran out.
    Lapsed,
}

/// One instance on the Cloud Tasks runner, and one athlete's thread in the
/// room of a group connected to a chat.
struct Instance {
    resources: Arc<ServerContext>,
    chat: Router,
    internal: Router,
    queue: Arc<QueueStub>,
    signer: Arc<TestSigner>,
    runner: Arc<TurnRunner>,
    poster: Arc<GatedPoster>,
    athlete: Uuid,
    tenant: TenantId,
    token: String,
    group: Uuid,
    conversation_id: String,
}

impl Instance {
    /// Boot, the group's chat taking posts at once when `chat_open`.
    async fn boot(chat_open: bool) -> Self {
        let queue = QueueStub::accepting();
        let signer = Arc::new(TestSigner::generate());
        let jwks = signer.serve_jwks().await;
        let runner =
            cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
        let base = create_test_server_resources_with_chat_provider_and_runner(
            model(),
            Arc::clone(&runner),
        )
        .await
        .unwrap();
        let poster = GatedPoster::new(chat_open);
        let resources = posting_through(&base, &poster);

        let email = format!("question-cut-{}@example.com", Uuid::new_v4());
        // A plan whose tier enables groups, which `starter` does not.
        let (athlete, user, tenant) =
            create_test_user_with_plan(&resources.agent.database, &email, "professional")
                .await
                .unwrap();
        let token = generate_test_token(&resources, &user).await;
        let repos = &resources.common.repos;
        // A connected source, so the turn reaches the model rather than an
        // onboarding answer.
        repos
            .provider_connections
            .register_connection(
                athlete,
                tenant,
                "synthetic",
                &ConnectionType::Synthetic,
                None,
            )
            .await
            .unwrap();
        let group = connected_group(repos, athlete, tenant).await;

        let chat = ChatRoutes::routes(Arc::clone(&resources));
        // The athlete opens the room to write in it: the agent posts no
        // welcome, so the thread holds only the turn's own rows.
        let created = AxumTestRequest::post("/api/chat/conversations")
            .header("authorization", &format!("Bearer {token}"))
            .json(&json!({
                "title": "Squad room",
                "group_id": group,
                "athlete_speaks_first": true,
            }))
            .send(chat.clone())
            .await;
        assert_eq!(
            created.status_code(),
            StatusCode::CREATED,
            "test setup bug: the athlete's room is not opened"
        );
        let room: Value = created.json();
        Self {
            chat,
            internal: internal_routes(&resources),
            resources,
            queue,
            signer,
            runner,
            poster,
            athlete,
            tenant,
            token,
            group,
            conversation_id: room["id"].as_str().unwrap().to_owned(),
        }
    }

    /// The next instance: a fresh process over the same rows, with its own
    /// tracker, posting into the same chat.
    async fn sibling(&self) -> Self {
        let base = create_sibling_server_resources_with_chat_provider_and_runner(
            &self.resources,
            model(),
            Some(Arc::clone(&self.runner)),
        )
        .await
        .unwrap();
        let resources = posting_through(&base, &self.poster);
        Self {
            chat: ChatRoutes::routes(Arc::clone(&resources)),
            internal: internal_routes(&resources),
            resources,
            queue: Arc::clone(&self.queue),
            signer: Arc::clone(&self.signer),
            runner: Arc::clone(&self.runner),
            poster: Arc::clone(&self.poster),
            athlete: self.athlete,
            tenant: self.tenant,
            token: self.token.clone(),
            group: self.group,
            conversation_id: self.conversation_id.clone(),
        }
    }

    fn repos(&self) -> &RepositoryRegistry {
        &self.resources.common.repos
    }

    /// Ask over SSE and hold the stream open, unread.
    async fn ask(&self) -> Response {
        let request = Request::post(format!(
            "/api/chat/conversations/{}/messages",
            self.conversation_id
        ))
        .header("authorization", format!("Bearer {}", self.token))
        .header("accept", "text/event-stream")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "content": QUESTION }).to_string()))
        .unwrap();
        let stream = self.chat.clone().oneshot(request).await.unwrap();
        assert_eq!(stream.status(), StatusCode::OK, "the stream opened");
        stream
    }

    /// The queued task whose name ends with `suffix`: `-w` for the watch over
    /// a live turn, `-e1` for its first hand-off.
    async fn task(&self, suffix: &str) -> ReceivedTask {
        let deadline = Instant::now() + WAIT;
        loop {
            let found = self
                .queue
                .received()
                .into_iter()
                .find(|task| task.name().ends_with(suffix));
            if let Some(task) = found {
                return task;
            }
            assert!(
                Instant::now() < deadline,
                "no task ending in {suffix} was queued"
            );
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// Deliver row `row_id` with `body`, as Cloud Tasks would, and return
    /// what the route answered.
    fn deliver(&self, row_id: &str, body: &Value) -> JoinHandle<(StatusCode, Value)> {
        let token = self
            .signer
            .mint(&GoogleClaims::cloud_tasks(TARGET, SERVICE_ACCOUNT));
        let request = AxumTestRequest::post(&format!("/internal/turns/{row_id}/run"))
            .header("content-type", "application/json")
            .header("authorization", &format!("Bearer {token}"))
            .json(body);
        let router = self.internal.clone();
        tokio::spawn(async move {
            let response = request.send(router).await;
            (response.status_code(), response.json())
        })
    }

    /// Deliver row `row_id` with `body` and assert the turn is done with.
    async fn finishes(&self, row_id: &str, body: &Value) {
        let (status, answer) = answered(self.deliver(row_id, body)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the delivery ends the turn: {answer}"
        );
        assert_eq!(answer["status"], "finished", "{answer}");
    }

    /// What a delivery of one of the athlete's turns carries.
    fn delivery_body(&self) -> Value {
        json!({ "tenant_id": self.tenant.to_string(), "watch": false })
    }

    /// The athlete's question on file as a turn no run has taken.
    async fn recorded(&self) -> ResumableTurnRow {
        let tenant = self.tenant.to_string();
        let user = self.athlete.to_string();
        let turn_id = Uuid::new_v4().to_string();
        let row = ResumableTurnRow {
            id: Uuid::new_v4().to_string(),
            tenant_id: tenant.clone(),
            channel_tenant_id: tenant.clone(),
            user_tenant_id: tenant,
            session_id: self.conversation_id.clone(),
            conversation: self.conversation_id.clone(),
            user_id: user.clone(),
            channel: "web".to_owned(),
            sender_id: user,
            conversation_id: None,
            channel_message_id: turn_id.clone(),
            thread_id: None,
            text_content: QUESTION.to_owned(),
            is_group_chat: true,
            locale: "en".to_owned(),
            turn_id,
            placeholder_message_id: None,
            attempts: 0,
            enqueue_seq: 0,
            created_at_ms: Timestamp::now().epoch_millis() - 60_000,
            surface: Some("web".to_owned()),
            input_source: None,
            question_message_id: None,
            quote_entry_id: None,
            write_dispatched_at_ms: None,
        };
        let recorded = self
            .repos()
            .resumable_turns
            .record_resumable_turn(&row)
            .await
            .unwrap();
        assert!(recorded, "test setup bug: the turn row is not recorded");
        row
    }

    /// Take `row` as a run that then died: its lease as `lease` leaves it,
    /// its question as far as `died` says.
    async fn leave(&self, row: &ResumableTurnRow, died: Died, lease: Lease) {
        let now = Timestamp::now().epoch_millis();
        let turns = &self.repos().resumable_turns;
        let claimed = turns
            .claim_resumable_turn(
                self.tenant,
                &row.id,
                &TurnLease {
                    leased_by: "dead-run",
                    now_ms: now - 30_000,
                    lease_until_ms: now - 10_000,
                    max_attempts: MAX_TURN_ATTEMPTS,
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(claimed, TurnClaim::Claimed(_)),
            "test setup bug: the dead run never held the turn"
        );
        if died == Died::AfterTheRow {
            self.store_the_row(&row.turn_id).await;
        }
        if died >= Died::AfterTheRoomEntry {
            self.store_the_question(&row.turn_id).await;
        }
        if died == Died::AfterTheClaim {
            let first = turns
                .claim_resumable_turn_question(self.tenant, &row.id, &row.turn_id)
                .await
                .unwrap();
            assert!(first, "test setup bug: the dead run never took the post");
        }
        if matches!(lease, Lease::Released) {
            turns
                .release_resumable_turn(self.tenant, &row.id, now - 1_000)
                .await
                .unwrap();
        }
    }

    /// Store the question's row alone, as a turn stores it.
    async fn store_the_row(&self, turn_id: &str) {
        let user = self.athlete.to_string();
        let blocks = question_blocks(&user, None);
        let params = AddMessageParams {
            tenant_id: self.tenant,
            conversation_id: &self.conversation_id,
            user_id: &user,
            role: "user",
            content: QUESTION,
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: blocks.as_deref(),
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: Some("web"),
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        };
        self.repos()
            .chat
            .add_question(turn_id, &params, &CarriedReads::default())
            .await
            .unwrap();
    }

    /// Store the question's row and its room entry, through the pipeline's
    /// own writer.
    async fn store_the_question(&self, turn_id: &str) {
        let input = TurnInput {
            origin: TurnOrigin::Athlete,
            input_source: InputSource::Typed,
            conversation_id: self.conversation_id.clone(),
            user_id: self.athlete.to_string(),
            conversation_tenant_id: self.tenant,
            tool_tenant_id: self.tenant,
            is_direct_message: false,
            content: QUESTION.to_owned(),
            turn_id: ConversationTurnId::from_uuid(Uuid::parse_str(turn_id).unwrap()),
            ambient_context: None,
            quote: None,
            quota: QuotaState::Ok,
            mentioned_agent: None,
            steps_after: None,
            grant: OAuthScope::self_grant(),
            role: CallerRole::default(),
            served_outside: false,
            usage: UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
        };
        let repos = self.repos();
        persist_user_message(repos.chat.as_ref(), repos.groups.as_ref(), &input, "web")
            .await
            .unwrap();
    }

    /// SIGTERM in the background: a short grace, then the signal, then a
    /// wait for whatever is still running.
    fn drain(&self) -> JoinHandle<DrainReport> {
        let resources = Arc::clone(&self.resources);
        tokio::spawn(async move { resources.common.turns.drain(GRACE, SIGNAL_WINDOW).await })
    }

    /// Wait until nothing of the instance's turns is left running.
    async fn settled(&self) {
        let deadline = Instant::now() + WAIT;
        while !self.resources.common.turns.is_empty() {
            assert!(Instant::now() < deadline, "the instance never settled");
            sleep(Duration::from_millis(20)).await;
        }
    }

    async fn messages(&self) -> Vec<MessageRecord> {
        self.repos()
            .chat
            .get_messages(
                &self.conversation_id,
                &self.athlete.to_string(),
                self.tenant,
            )
            .await
            .unwrap()
    }

    async fn tally(&self) -> Tally {
        let messages = self.messages().await;
        let room = room_page(
            self.repos(),
            &self.group.to_string(),
            self.athlete,
            None,
            50,
        )
        .await
        .unwrap();
        Tally {
            questions: messages
                .iter()
                .filter(|m| m.role == "user" && m.content == QUESTION)
                .count(),
            entries: room
                .iter()
                .filter(|entry| match &entry.body {
                    RoomEntryBody::Shared(shared) => shared.content == QUESTION,
                    RoomEntryBody::Withheld => false,
                })
                .count(),
            posts: self.poster.questions(),
            answers: messages
                .iter()
                .filter(|m| m.role == "assistant" && m.content.contains(ANSWER))
                .count(),
        }
    }
}

/// A model that answers at once.
fn model() -> Arc<ParkedProvider> {
    let provider = Arc::new(ParkedProvider::answering(ANSWER));
    provider.release();
    provider
}

/// `base` with its group chats reached through `poster`: every post into a
/// group's chat goes out through this seam.
fn posting_through(base: &Arc<ServerContext>, poster: &Arc<GatedPoster>) -> Arc<ServerContext> {
    let shared: Arc<dyn GroupChatPoster> = Arc::<GatedPoster>::clone(poster);
    let mut context = (**base).clone();
    context.mcp.group_chat_poster = shared;
    Arc::new(context)
}

fn internal_routes(resources: &Arc<ServerContext>) -> Router {
    let adapters: Arc<dyn ChannelAdapterFactory> = Arc::new(OfflineSendAdapters::default());
    MessagingRoutes::routes_with_adapters(Arc::clone(resources), adapters)
}

/// What `delivery` was answered, once it is.
async fn answered(delivery: JoinHandle<(StatusCode, Value)>) -> (StatusCode, Value) {
    timeout(WAIT, delivery)
        .await
        .expect("the delivery is never answered")
        .unwrap()
}

/// The report of a drain that has nothing left to wait for.
async fn drained(drain: JoinHandle<DrainReport>) -> DrainReport {
    timeout(WAIT, drain)
        .await
        .expect("the drain never ended once the post was let through")
        .unwrap()
}

/// A group of `athlete`'s own, who shares their training with it, connected
/// from the web app to a Telegram chat: the group whose posts cross.
async fn connected_group(repos: &RepositoryRegistry, athlete: Uuid, tenant: TenantId) -> Uuid {
    let agent_id = create_group_agent(repos, athlete, tenant).await.unwrap();
    let now = Timestamp::now();
    let group = repos
        .groups
        .create_group(
            tenant,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: tenant.to_string(),
                name: "Hill Squad".to_owned(),
                description: None,
                agent_id,
                owner_id: athlete,
                coach_user_id: None,
                peer_data_sharing: true,
                respond_mode: GroupRespondMode::All,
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
        .unwrap()
        .id;
    repos
        .groups
        .add_member(&GroupMember {
            id: Uuid::new_v4(),
            group_id: group,
            user_id: athlete,
            tenant_id: tenant.to_string(),
            role: GroupRole::Owner,
            peer_sharing_consent: true,
            coach_sharing_consent: true,
            coach_sharing_consent_at: None,
            coach_consents: CoachConsents::default(),
            consent_given_at: now,
            joined_at: now,
            left_at: None,
            display_name: None,
        })
        .await
        .unwrap();
    let code = Uuid::new_v4().simple().to_string();
    repos
        .groups
        .create_chat_connect_code(
            &GroupChatConnectCode {
                code: code.clone(),
                group_id: group,
                channel_type: "telegram".to_owned(),
                channel_tenant_id: tenant,
                created_by: athlete,
                expires_at: now + Elapsed::days(1),
            },
            now,
        )
        .await
        .unwrap();
    let connected = repos
        .groups
        .connect_group_chat(&ConnectGroupChat {
            code: &code,
            group_id: group,
            group_tenant_id: tenant,
            channel_type: "telegram",
            channel_chat_id: CHAT,
            channel_tenant_id: tenant,
            chat_title: Some("Hill Squad"),
            release_group_id: None,
            now,
        })
        .await
        .unwrap();
    assert!(
        matches!(connected, GroupChatConnectOutcome::Connected),
        "test setup bug: the group is not connected to its chat"
    );
    group
}

/// Deliver a turn whose first run died at `died` and expect `expected`,
/// however that run's lease ended.
async fn assert_resumed(died: Died, expected: &Tally) {
    for lease in [Lease::Released, Lease::Lapsed] {
        let instance = Instance::boot(true).await;
        let row = instance.recorded().await;
        instance.leave(&row, died, lease).await;

        instance.finishes(&row.id, &instance.delivery_body()).await;

        assert_eq!(
            &instance.tally().await,
            expected,
            "bug: a turn whose first run died {died:?}, its lease {lease:?}, is resumed wrong"
        );
    }
}

/// The fixture, with nothing cut: what every other test here is read against.
#[tokio::test(flavor = "multi_thread")]
async fn an_uncut_turn_stores_posts_and_answers_once() {
    let instance = Instance::boot(true).await;
    let stream = instance.ask().await;
    let body = timeout(WAIT, to_bytes(stream.into_body(), usize::MAX))
        .await
        .expect("the stream never ended")
        .unwrap();
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("event: done"),
        "test setup bug: the turn is not served: {body}"
    );
    instance.settled().await;
    assert_eq!(
        instance.tally().await,
        ONCE,
        "test setup bug: an uncut turn does not store, post and answer once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_before_its_question_is_resumed_whole() {
    assert_resumed(Died::BeforeTheRow, &ONCE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_after_the_row_still_reaches_the_room_and_the_chat() {
    assert_resumed(Died::AfterTheRow, &ONCE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_after_the_room_entry_still_reaches_the_chat() {
    assert_resumed(Died::AfterTheRoomEntry, &ONCE).await;
}

/// The one gap left open on purpose: the run that took the post died before
/// making it, and nothing tells a later run it was never made.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_after_the_claim_is_answered_and_never_posted_twice() {
    let kept_in_the_app = Tally { posts: 0, ..ONCE };
    assert_resumed(Died::AfterTheClaim, &kept_in_the_app).await;
}

/// Two runs of one turn store its question at once: the one that finds it
/// already recorded leaves the post to the other, and still answers. The
/// trigger is the other run, recording the question as soon as it is stored.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_finds_the_question_already_recorded_does_not_post_it() {
    let instance = Instance::boot(true).await;
    let row = instance.recorded().await;
    match instance.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(
                "CREATE TRIGGER other_run_records AFTER INSERT ON chat_messages \
                 WHEN NEW.role = 'user' BEGIN \
                 UPDATE messaging_resumable_turns SET question_message_id = NEW.id \
                 WHERE turn_id = NEW.id; END",
            )
            .execute(db.pool())
            .await
            .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            for statement in [
                "CREATE FUNCTION other_run_records() RETURNS trigger AS $$ BEGIN \
                 UPDATE messaging_resumable_turns SET question_message_id = NEW.id \
                 WHERE turn_id = NEW.id; RETURN NEW; END $$ LANGUAGE plpgsql",
                "CREATE TRIGGER other_run_records AFTER INSERT ON chat_messages \
                 FOR EACH ROW WHEN (NEW.role = 'user') EXECUTE FUNCTION other_run_records()",
            ] {
                sqlx::query(statement).execute(db.pool()).await.unwrap();
            }
        }
    }

    instance.finishes(&row.id, &instance.delivery_body()).await;

    assert_eq!(
        instance.tally().await,
        Tally { posts: 0, ..ONCE },
        "bug: a run posted a question another run had already recorded"
    );
}

/// A live turn the drain cuts while the chat holds its question is handed off
/// at once, the drain waits for the post, and the next instance answers the
/// question without posting it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_drain_while_a_live_turn_posts_its_question_posts_it_once() {
    let instance = Instance::boot(false).await;
    let stream = instance.ask().await;
    instance.poster.holds_the_question().await;

    let drain = instance.drain();
    let hand_off = instance.task("-e1").await;
    assert_eq!(
        instance.poster.questions(),
        0,
        "test setup bug: the turn was cut after its post, not during it"
    );
    assert!(
        !drain.is_finished(),
        "bug: the drain let the instance go while the post was running"
    );
    instance.poster.release();
    let report = drained(drain).await;
    assert_eq!(report.abandoned, 0, "bug: the post was lost: {report:?}");
    drop(stream);

    let next = instance.sibling().await;
    next.finishes(&hand_off.turn_id(), &hand_off.delivery_body())
        .await;
    assert_eq!(
        next.tally().await,
        ONCE,
        "bug: a drain during the post lost or repeated the question"
    );
}

/// The same drain, under a turn Cloud Tasks delivered: its request answers
/// `drained` while the post runs on.
#[tokio::test(flavor = "multi_thread")]
async fn a_drain_while_a_delivered_turn_posts_its_question_posts_it_once() {
    let instance = Instance::boot(false).await;
    let row = instance.recorded().await;
    let delivery = instance.deliver(&row.id, &instance.delivery_body());
    instance.poster.holds_the_question().await;

    let drain = instance.drain();
    let (status, answer) = answered(delivery).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["status"], "drained", "{answer}");
    assert_eq!(
        instance.poster.questions(),
        0,
        "test setup bug: the turn was cut after its post, not during it"
    );
    assert!(
        !drain.is_finished(),
        "bug: the drain let the instance go while the post was running"
    );
    instance.poster.release();
    let report = drained(drain).await;
    assert_eq!(report.abandoned, 0, "bug: the post was lost: {report:?}");

    let next = instance.sibling().await;
    next.finishes(&row.id, &next.delivery_body()).await;
    assert_eq!(
        next.tally().await,
        ONCE,
        "bug: a drain during a delivered turn's post lost or repeated the question"
    );
}

/// The athlete closes the app while the chat holds their question: the turn
/// is handed off, the post goes through, and the delivery answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_hang_up_while_the_question_is_posted_posts_it_once() {
    let instance = Instance::boot(false).await;
    let stream = instance.ask().await;
    instance.poster.holds_the_question().await;

    drop(stream);
    let hand_off = instance.task("-e1").await;
    assert_eq!(
        instance.poster.questions(),
        0,
        "test setup bug: the turn was cut after its post, not during it"
    );
    instance.poster.release();
    instance.settled().await;

    instance
        .finishes(&hand_off.turn_id(), &hand_off.delivery_body())
        .await;
    assert_eq!(
        instance.tally().await,
        ONCE,
        "bug: a hang-up during the post lost or repeated the question"
    );
}

/// The athlete stops the turn while the chat holds their question: the stream
/// ends on the stop without waiting for the chat, the question they sent still
/// reaches it once, and nothing answers it, not even the turn's own watch.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_while_the_question_is_posted_posts_it_once_and_answers_nothing() {
    let instance = Instance::boot(false).await;
    let stream = instance.ask().await;
    instance.poster.holds_the_question().await;

    let stopped = AxumTestRequest::post(&format!(
        "/api/chat/conversations/{}/stop",
        instance.conversation_id
    ))
    .header("authorization", &format!("Bearer {}", instance.token))
    .send(instance.chat.clone())
    .await;
    assert_eq!(stopped.status_code(), StatusCode::OK, "the stop is taken");
    let stopped: Value = stopped.json();
    assert_eq!(stopped, json!({ "stopped": true }), "the turn is stopped");
    let body = timeout(WAIT, to_bytes(stream.into_body(), usize::MAX))
        .await
        .expect("bug: a stopped turn waits for the chat before its stream ends")
        .unwrap();
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("event: done"),
        "bug: a stopped turn's stream does not end as served: {body}"
    );
    assert_eq!(
        instance.poster.questions(),
        0,
        "test setup bug: the turn was stopped after its post, not during it"
    );
    instance.poster.release();
    instance.settled().await;

    let unanswered = Tally { answers: 0, ..ONCE };
    assert_eq!(
        instance.tally().await,
        unanswered,
        "bug: a stop during the post lost, repeated or answered the question"
    );
    let watch = instance.task("-w").await;
    instance
        .finishes(&watch.turn_id(), &watch.delivery_body())
        .await;
    assert_eq!(
        instance.tally().await,
        unanswered,
        "bug: the watch ran a turn its athlete had stopped"
    );
    let notices = instance
        .messages()
        .await
        .iter()
        .filter(|m| m.finish_reason.as_deref() == Some(STOPPED_TURN_FINISH_REASON))
        .count();
    assert_eq!(notices, 1, "the question is closed by one stopped notice");
}
