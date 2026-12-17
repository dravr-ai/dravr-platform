// ABOUTME: A group connected to a chat on the Cloud Tasks runner: one athlete's thread in its room, and what each place ends up with
// ABOUTME: Shared by the suites that cut a recorded turn while it stores its question or its reply
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "client-messaging")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::stages::persistence::persist_user_message;
use pierre_chat_pipeline::{InputSource, QuotaState, TurnInput, TurnOrigin};
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, ConnectGroupChat, GroupChatConnectCode, GroupChatConnectOutcome,
    GroupDigestMode, GroupMember, GroupRespondMode, GroupRole, RoomEntryBody,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    ConnectionType, ConversationTurnId, MessageRecord, TenantId, UsageAttribution,
};
use pierre_core::permissions::scopes::OAuthScope;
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
pub(crate) const QUESTION: &str = "Hill reps?";
pub(crate) const ANSWER: &str = "Keep them short and controlled.";
/// The chat the group is connected to.
const CHAT: &str = "-1002136";

/// How long any wait here lasts before it fails its test.
pub(crate) const WAIT: Duration = Duration::from_secs(30);
/// The drain's grace: short, since the parked turn always outlives it.
const GRACE: Duration = Duration::from_millis(50);
/// The drain's signal window: longer than a test ever holds the post.
const SIGNAL_WINDOW: Duration = Duration::from_mins(2);

/// Which post the group's chat holds until the test lets it through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holds {
    Nothing,
    Question,
    Answer,
}

/// A group chat that holds one post until the test opens its gate, as a slow
/// channel API does, and records what it finished posting.
pub(crate) struct GatedPoster {
    pub(crate) holds: Holds,
    pub(crate) open: watch::Sender<bool>,
    pub(crate) entered: watch::Sender<bool>,
    pub(crate) sent: Mutex<Vec<String>>,
}

impl GatedPoster {
    fn new(holds: Holds) -> Arc<Self> {
        Arc::new(Self {
            holds,
            open: watch::channel(false).0,
            entered: watch::channel(false).0,
            sent: Mutex::new(Vec::new()),
        })
    }

    /// Whether `text` is the athlete's question as the chat reads it: under
    /// their name, which no agent reply is.
    fn is_question(text: &str) -> bool {
        text.ends_with(&format!(": {QUESTION}"))
    }

    /// Whether `text` is the agent's reply, which is posted unattributed.
    fn is_answer(text: &str) -> bool {
        text.contains(ANSWER)
    }

    fn is_held(&self, text: &str) -> bool {
        match self.holds {
            Holds::Nothing => false,
            Holds::Question => Self::is_question(text),
            Holds::Answer => Self::is_answer(text),
        }
    }

    pub(crate) fn release(&self) {
        self.open.send_replace(true);
    }

    /// Wait until the post this chat holds is at the gate.
    pub(crate) async fn is_holding(&self) {
        let mut entered = self.entered.subscribe();
        let seen = timeout(WAIT, entered.wait_for(|entered| *entered))
            .await
            .is_ok();
        assert!(
            seen,
            "the {:?}'s post never reached the group chat",
            self.holds
        );
    }

    /// How many times the question was posted to the end.
    pub(crate) fn questions(&self) -> usize {
        self.posted(Self::is_question)
    }

    /// How many times the answer was posted to the end.
    pub(crate) fn answers(&self) -> usize {
        self.posted(Self::is_answer)
    }

    fn posted(&self, is_one: impl Fn(&str) -> bool) -> usize {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|text| is_one(text))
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
        if self.is_held(text) {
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
pub(crate) struct Tally {
    /// The question's rows in the athlete's thread.
    pub(crate) questions: usize,
    /// The question's entries in the group's room.
    pub(crate) entries: usize,
    /// The question's posts in the group's chat.
    pub(crate) posts: usize,
    /// The agent's answers in the athlete's thread.
    pub(crate) answers: usize,
    /// The answer's entries in the group's room.
    pub(crate) answer_entries: usize,
    /// The answer's posts in the group's chat.
    pub(crate) answer_posts: usize,
}

/// Everything once.
pub(crate) const ONCE: Tally = Tally {
    questions: 1,
    entries: 1,
    posts: 1,
    answers: 1,
    answer_entries: 1,
    answer_posts: 1,
};

/// How a dead run's lease reads to the next one.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Lease {
    /// The run gave the turn back on its way out.
    Released,
    /// The instance died with the turn, and the lease ran out.
    Lapsed,
}

/// The holder a run that died took its lease as.
pub(crate) const DEAD_RUN: &str = "dead-run";

/// One instance on the Cloud Tasks runner, and one athlete's thread in the
/// room of a group connected to a chat.
pub(crate) struct Instance {
    pub(crate) resources: Arc<ServerContext>,
    pub(crate) chat: Router,
    pub(crate) internal: Router,
    pub(crate) queue: Arc<QueueStub>,
    pub(crate) signer: Arc<TestSigner>,
    pub(crate) runner: Arc<TurnRunner>,
    pub(crate) poster: Arc<GatedPoster>,
    pub(crate) athlete: Uuid,
    pub(crate) tenant: TenantId,
    pub(crate) token: String,
    pub(crate) group: Uuid,
    pub(crate) conversation_id: String,
}

impl Instance {
    /// Boot, the group's chat holding `holds`.
    pub(crate) async fn boot(holds: Holds) -> Self {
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
        let poster = GatedPoster::new(holds);
        let resources = posting_through(&base, &poster);

        let email = format!("room-turn-{}@example.com", Uuid::new_v4());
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
    pub(crate) async fn sibling(&self) -> Self {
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

    pub(crate) fn repos(&self) -> &RepositoryRegistry {
        &self.resources.common.repos
    }

    /// Ask over SSE and hold the stream open, unread.
    pub(crate) async fn ask(&self) -> Response {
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
    pub(crate) async fn task(&self, suffix: &str) -> ReceivedTask {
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
    pub(crate) fn deliver(&self, row_id: &str, body: &Value) -> JoinHandle<(StatusCode, Value)> {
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
    pub(crate) async fn finishes(&self, row_id: &str, body: &Value) {
        let (status, answer) = answered(self.deliver(row_id, body)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the delivery ends the turn: {answer}"
        );
        assert_eq!(answer["status"], "finished", "{answer}");
    }

    /// What a delivery of one of the athlete's turns carries.
    pub(crate) fn delivery_body(&self) -> Value {
        json!({ "tenant_id": self.tenant.to_string(), "watch": false })
    }

    /// The athlete's question on file as a turn no run has taken.
    pub(crate) async fn recorded(&self) -> ResumableTurnRow {
        self.recorded_asking(QUESTION).await
    }

    /// `text` from the athlete, on file as a turn no run has taken.
    pub(crate) async fn recorded_asking(&self, text: &str) -> ResumableTurnRow {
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
            text_content: text.to_owned(),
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

    /// Take `row` as a run that then died, its lease run out.
    pub(crate) async fn claimed_by_a_dead_run(&self, row: &ResumableTurnRow) {
        let now = Timestamp::now().epoch_millis();
        let claimed = self
            .repos()
            .resumable_turns
            .claim_resumable_turn(
                self.tenant,
                &row.id,
                &TurnLease {
                    leased_by: DEAD_RUN,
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
    }

    /// Record the dead run's question on `row`, as the run that posts it does,
    /// and return whether this call was the first to.
    pub(crate) async fn claim_the_question(&self, row: &ResumableTurnRow) -> bool {
        self.repos()
            .resumable_turns
            .claim_resumable_turn_question(self.tenant, &row.id, &row.turn_id)
            .await
            .unwrap()
    }

    /// Leave `row`'s lease as `lease` says the dead run left it.
    pub(crate) async fn let_go(&self, row: &ResumableTurnRow, lease: Lease) {
        if matches!(lease, Lease::Released) {
            self.repos()
                .resumable_turns
                .release_resumable_turn(
                    self.tenant,
                    &row.id,
                    Timestamp::now().epoch_millis() - 1_000,
                )
                .await
                .unwrap();
        }
    }

    /// Store the question's row and its room entry, through the pipeline's
    /// own writer.
    pub(crate) async fn store_the_question(&self, turn_id: &str) {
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
            replies: None,
        };
        let repos = self.repos();
        persist_user_message(repos.chat.as_ref(), repos.groups.as_ref(), &input, "web")
            .await
            .unwrap();
    }

    /// SIGTERM in the background: a short grace, then the signal, then a
    /// wait for whatever is still running.
    pub(crate) fn drain(&self) -> JoinHandle<DrainReport> {
        let resources = Arc::clone(&self.resources);
        tokio::spawn(async move { resources.common.turns.drain(GRACE, SIGNAL_WINDOW).await })
    }

    /// Wait until nothing of the instance's turns is left running.
    pub(crate) async fn settled(&self) {
        let deadline = Instant::now() + WAIT;
        while !self.resources.common.turns.is_empty() {
            assert!(Instant::now() < deadline, "the instance never settled");
            sleep(Duration::from_millis(20)).await;
        }
    }

    pub(crate) async fn messages(&self) -> Vec<MessageRecord> {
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

    pub(crate) async fn tally(&self) -> Tally {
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
        let entries = |text: &str| {
            room.iter()
                .filter(|entry| match &entry.body {
                    RoomEntryBody::Shared(shared) => shared.content.contains(text),
                    RoomEntryBody::Withheld => false,
                })
                .count()
        };
        Tally {
            questions: messages
                .iter()
                .filter(|m| m.role == "user" && m.content == QUESTION)
                .count(),
            entries: entries(QUESTION),
            posts: self.poster.questions(),
            answers: messages
                .iter()
                .filter(|m| m.role == "assistant" && m.content.contains(ANSWER))
                .count(),
            answer_entries: entries(ANSWER),
            answer_posts: self.poster.answers(),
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
pub(crate) async fn answered(delivery: JoinHandle<(StatusCode, Value)>) -> (StatusCode, Value) {
    timeout(WAIT, delivery)
        .await
        .expect("the delivery is never answered")
        .unwrap()
}

/// The report of a drain that has nothing left to wait for.
pub(crate) async fn drained(drain: JoinHandle<DrainReport>) -> DrainReport {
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
