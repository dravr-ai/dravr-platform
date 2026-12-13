// ABOUTME: carnet#2048 end to end: a room turn asks privately through the real pipeline, and the private turn answers in Home
// ABOUTME: A question asked privately into a Home whose guided walk is open is answered as a question; the walk is untouched

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Answering privately, both halves together (carnet#2048).
//!
//! `answer_privately_tool_test` pins where the tool is offered, against a
//! recording asker; `answer_privately_test` pins what the server's asker
//! does, called directly. Here they meet on the real `ServerContext`, its
//! private asker installed:
//!
//! - a coach's message in an in-app room runs through the chat route and the
//!   pipeline; the model calls `answer_privately`, the coach's words are
//!   asked again in their Home, the private turn answers there, and the room
//!   hears one line;
//! - a question asked privately into a Home whose guided walk is open gets an
//!   ordinary turn: no probe directive, and the walk neither takes it as an
//!   answer nor advances.
//!
//! The model answers by what each request carries, never by a counter: a
//! request carrying `answer_privately`'s result answers the room's line; one
//! declaring the tool with no result of it yet calls it; any other coaching
//! request, which declares no such tool, is Home's and answers the question.

#![cfg(all(feature = "client-messaging", feature = "client-chat"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use dravr_tronc::dates::Timestamp;
use embacle::types::ToolCallRequest;
use embacle_tool_host::{ToolOutcome, ToolSurface};
use futures_util::stream;
use pierre_chat_pipeline::stages::persistence::{answers_question, asked_privately};
use pierre_chat_pipeline::stages::turn_tools::{ToolLoading, TurnTools};
use pierre_chat_pipeline::turn_stop::question_blocks;
use pierre_chat_pipeline::{ToolSessionTurn, TurnOrigin};
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, MessageRole, StreamChunk,
    TokenUsage,
};
use pierre_core::models::{
    AddMessageParams, ConversationTurnId, CoverageTarget, GuidedFlow, MessageRecord,
    OnboardingState, PrivateReach,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_mcp_server::mcp::resources::tool_surface::HostedToolBridge;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_mcp_server::services::ask_privately::install_private_asker;
use pierre_providers::ai_scope;
use pierre_services::channel_adapters::ChannelAdapterFactory;
use pierre_services::personal_thread::{
    find_personal_thread, resolve_personal_thread, PersonalForge,
};
use pierre_tool_runtime::chat_catalogue::{SwitchedOff, TurnReaders};
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::context::{TurnAsk, TURN_ASK, TURN_DIRECT_MESSAGE};
use pierre_tool_runtime::implementations::answer_privately::PrivateAskOffer;
use pierre_tool_runtime::private_asker::{AskPrivately, PrivateAskOutcome, PrivatePlace};
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::tool_access::CallerRole;
use serde_json::{json, Value};
use tokio::time::{sleep, Instant};
use uuid::Uuid;

use crate::common::create_test_server_resources_with_chat_provider_on_adapters;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::coach_roster_fixtures::{
    coach, coached_group, group_agent, join, person, Person,
};
use crate::helpers::language_classification::language_classification_reply;
use crate::helpers::offline_channel::OfflineSendAdapters;

const MODEL: &str = "mock-model";

/// The tool, by the name the model calls it.
const ANSWER_PRIVATELY_TOOL: &str = "answer_privately";

/// How the tool loop frames a result for the model.
const TOOL_RESULT_FRAME: &str = "[Tool Result";

/// How the tool loop frames `answer_privately`'s result for the model.
const ANSWER_PRIVATELY_RESULT: &str = "[Tool Result for answer_privately]";

/// What the coach asks in the room: their own training, which the room does
/// not answer.
const ASK: &str = "How should I pace my long ride this Sunday?";

/// The room's one line once the question is asked privately.
const ROOM_LINE: &str = "I have answered you privately in Home, where only you read it.";

/// The private turn's answer, in Home.
const HOME_ANSWER: &str =
    "Keep the long ride steady and easy, stay in your endurance zone, and eat early.";

/// What the coach types in Home once the private question is answered: the
/// walk takes it as its answer.
const WALK_REPLY: &str = "I ride to stay patient with my athletes and to keep my head clear.";

/// Heads a pillars walk's probe directive.
const WALK_DIRECTIVE: &str = "# Onboarding mode";

/// How long a test waits for the detached private turn.
const PATIENCE: Duration = Duration::from_secs(20);

/// One coaching request, as the model received it.
#[derive(Debug, Clone)]
struct Seen {
    /// Its system message.
    system: String,
    /// The tools it declared.
    declared: Vec<String>,
}

/// Calls `answer_privately` where it is declared and not yet answered,
/// answers the room's line once its result is in, and answers the question
/// anywhere else.
#[derive(Default)]
struct Scripted {
    seen: Mutex<Vec<Seen>>,
}

impl Scripted {
    /// Every coaching request so far, in the order they came.
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn reply(content: &str, call: Option<&str>) -> ChatResponse {
    ChatResponse {
        replay_blocks: None,
        content: content.to_owned(),
        model: MODEL.to_owned(),
        usage: Some(TokenUsage::new(10, 5, 15)),
        finish_reason: Some("stop".to_owned()),
        warnings: None,
        tool_calls: call.map(|name| {
            vec![ToolCallRequest {
                id: format!("call-{name}"),
                function_name: name.to_owned(),
                arguments: json!({}),
            }]
        }),
    }
}

#[async_trait]
impl LlmProvider for Scripted {
    fn name(&self) -> &'static str {
        "answer_privately_flow_mock"
    }
    fn display_name(&self) -> &'static str {
        "Answer-privately flow mock (carnet#2048)"
    }
    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
    }
    fn default_model(&self) -> &'static str {
        MODEL
    }
    fn available_models(&self) -> &[String] {
        &[]
    }

    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
        if let Some(locale) = language_classification_reply(request) {
            return Ok(reply(&locale, None));
        }
        // Background passes (memory extraction, judges) carry no tools.
        let Some(tools) = request.tools.as_deref().filter(|tools| !tools.is_empty()) else {
            return Ok(reply("[]", None));
        };
        let system = request
            .messages
            .iter()
            .filter(|message| message.role == MessageRole::System)
            .map(|message| message.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        // This turn's rounds: what follows the person's own last message.
        let own = request
            .messages
            .iter()
            .rposition(|message| {
                message.role == MessageRole::User && !message.content.starts_with(TOOL_RESULT_FRAME)
            })
            .unwrap_or(0);
        let answered_privately = request.messages[own..]
            .iter()
            .any(|message| message.content.starts_with(ANSWER_PRIVATELY_RESULT));
        let declared: Vec<String> = tools.iter().map(|tool| tool.name.clone()).collect();
        let offered = declared.iter().any(|name| name == ANSWER_PRIVATELY_TOOL);
        self.seen.lock().unwrap().push(Seen { system, declared });
        Ok(if answered_privately {
            reply(ROOM_LINE, None)
        } else if offered {
            reply("", Some(ANSWER_PRIVATELY_TOOL))
        } else {
            reply(HOME_ANSWER, None)
        })
    }

    async fn complete_stream(&self, request: &ChatRequest) -> Result<ChatStream, AppError> {
        let response = self.complete(request).await?;
        let chunk = StreamChunk {
            delta: response.content,
            is_final: true,
            finish_reason: response.finish_reason,
        };
        Ok(Box::pin(stream::once(async move { Ok(chunk) })))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// A coach of an in-app room of two athletes, on a context whose private
/// asker is installed, with the coach's copy of the room.
struct Flow {
    res: Arc<ServerContext>,
    model: Arc<Scripted>,
    coach: Person,
    athlete: Person,
    group: Uuid,
    room: String,
}

impl Flow {
    async fn open() -> Self {
        let model = Arc::new(Scripted::default());
        let adapters: Arc<dyn ChannelAdapterFactory> = Arc::new(OfflineSendAdapters::default());
        let res =
            create_test_server_resources_with_chat_provider_on_adapters(model.clone(), adapters)
                .await
                .unwrap();
        install_private_asker(&res);
        let tag = Uuid::new_v4().simple().to_string();
        let coach = coach(
            &res,
            &format!("casey-{tag}@flow.example.com"),
            "Casey Coach",
        )
        .await;
        let athlete = person(
            &res,
            &format!("alex-{tag}@flow.example.com"),
            "Alex Athlete",
        )
        .await;
        let other = person(&res, &format!("bea-{tag}@flow.example.com"), "Bea Bright").await;
        let agent = group_agent(&res, &coach).await;
        let group = coached_group(&res, coach.tenant, coach.id, &agent, "Sunday Riders").await;
        // Two athletes: the coach's question goes to Home, never a lane.
        join(&res, group, athlete.id, athlete.tenant, true).await;
        join(&res, group, other.id, other.tenant, true).await;
        let room = room_of(&res, &coach, group).await;
        Self {
            res,
            model,
            coach,
            athlete,
            group,
            room,
        }
    }

    /// The coach typing `content` in `conversation`, through the app's chat
    /// route: the real pipeline.
    async fn coach_types(&self, conversation: &str, content: &str) {
        let sent =
            AxumTestRequest::post(&format!("/api/chat/conversations/{conversation}/messages"))
                .header("authorization", &self.coach.auth)
                .json(&json!({ "content": content }))
                .send(ChatRoutes::routes(Arc::clone(&self.res)))
                .await;
        assert_eq!(
            sent.status_code(),
            StatusCode::OK,
            "test setup bug: the app's turn did not run: {}",
            sent.body_text()
        );
    }

    /// The coach's question `ASK` stored in the room as the pipeline stores
    /// a question, with no turn run on it.
    async fn stored_question(&self) -> String {
        let author = self.coach.id.to_string();
        let blocks = question_blocks(&author, None);
        self.res
            .common
            .repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id: self.coach.tenant,
                conversation_id: &self.room,
                user_id: &author,
                role: "user",
                content: ASK,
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
            })
            .await
            .unwrap()
            .id
    }

    /// The coach's Home, forged as the private asker forges it.
    async fn forge_home(&self) -> String {
        resolve_personal_thread(
            &self.res.common.repos,
            &self.coach.id.to_string(),
            self.coach.tenant,
            PersonalForge {
                title_fallback: "Home",
                guided_flow: false,
                llm_chain: &self.res.common.config.llm_chain,
            },
        )
        .await
        .unwrap()
        .conversation
        .id
    }

    /// The coach's Home, once the private asker forged it.
    async fn home(&self) -> Option<String> {
        find_personal_thread(
            &self.res.common.repos,
            &self.coach.id.to_string(),
            self.coach.tenant,
        )
        .await
        .unwrap()
        .map(|conversation| conversation.id)
    }

    /// The coach's rows in `conversation`.
    async fn rows(&self, conversation: &str) -> Vec<MessageRecord> {
        self.res
            .common
            .repos
            .chat
            .get_messages(conversation, &self.coach.id.to_string(), self.coach.tenant)
            .await
            .unwrap()
    }

    /// The question asked privately in `conversation`.
    async fn private_question(&self, conversation: &str) -> MessageRecord {
        self.rows(conversation)
            .await
            .into_iter()
            .find(|row| asked_privately(row).is_some())
            .expect("bug: no question was asked privately here")
    }

    /// The reply answering `question` in `conversation`, once the detached
    /// private turn stored it.
    async fn answer_to(&self, conversation: &str, question: &str) -> MessageRecord {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let held = self.rows(conversation).await;
            if let Some(answer) = held.iter().find(|row| answers_question(row, question)) {
                return answer.clone();
            }
            let held: Vec<(String, String)> = held
                .into_iter()
                .map(|row| (row.role, row.content))
                .collect();
            assert!(
                Instant::now() < deadline,
                "bug: the private turn never answered its question: {held:?}"
            );
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// `conversation`'s walk column, as stored.
    async fn walk_column(&self, conversation: &str) -> Option<String> {
        self.res
            .common
            .repos
            .chat
            .get_conversation(conversation, &self.coach.id.to_string(), self.coach.tenant)
            .await
            .unwrap()
            .expect("test setup bug: the coach reads the conversation")
            .onboarding_state
    }

    /// The room's transcript as `who` reads it, raw.
    async fn transcript_as(&self, who: &Person) -> String {
        let response = AxumTestRequest::get(&format!("/api/chat/groups/{}/transcript", self.group))
            .header("authorization", &who.auth)
            .send(ChatRoutes::routes(Arc::clone(&self.res)))
            .await;
        assert_eq!(
            response.status_code(),
            StatusCode::OK,
            "test setup bug: the room's transcript was not read: {}",
            response.body_text()
        );
        response.body_text()
    }

    /// A second turn of the room answering message `origin`, as a run of it
    /// resumed elsewhere would: its call of `answer_privately`, on the
    /// coach's seat, through the dispatch and the server's own asker.
    async fn room_turn_calls_again(&self, origin: &str) -> ToolOutcome {
        let repos = &self.res.common.repos;
        let user = self.coach.id.to_string();
        let row = repos
            .chat
            .get_conversation(&self.room, &user, self.coach.tenant)
            .await
            .unwrap()
            .expect("test setup bug: the coach reads the room");
        let readers = TurnReaders::of_turn(repos, &row, false, self.coach.id).await;
        let ask = Some(TurnAsk {
            turn_id: Uuid::new_v4().to_string(),
            user_message_id: Some(origin.to_owned()),
            asked_privately: false,
        });
        let runtime: Arc<dyn ToolRuntime> = self.res.clone();
        let offer = TURN_ASK.sync_scope(ask.clone(), || {
            PrivateAskOffer::of_turn(runtime.as_ref(), TurnSeat::Coach, readers)
        });
        assert!(
            offer.is_some(),
            "test setup bug: the room's turn offers answer_privately"
        );
        let bridge = HostedToolBridge::new(
            true,
            self.res.mcp.tool_registry.clone(),
            Arc::clone(&runtime),
        );
        let grant = OAuthScope::self_grant();
        let switched_off = SwitchedOff::default();
        let built = ai_scope::serve_over(Transport::WebApp, async {
            TURN_ASK.sync_scope(ask, || {
                bridge.turn_surface(
                    &TurnTools::new(
                        ToolSessionTurn {
                            user_id: &user,
                            tenant_id: self.coach.tenant,
                            conversation_tenant_id: self.coach.tenant,
                            conversation_id: &self.room,
                            turn_id: ConversationTurnId(Uuid::new_v4()),
                            turn_agent_id: None,
                            budget: 16,
                            seat: TurnSeat::Coach,
                            switched_off: &switched_off,
                            grant: &grant,
                            role: CallerRole::default(),
                            origin: TurnOrigin::Athlete,
                        },
                        ToolLoading::AllLoaded,
                    )
                    .with_private_ask(offer),
                )
            })
        });
        let surface = TURN_DIRECT_MESSAGE.scope(Some(false), built).await;
        surface.call(ANSWER_PRIVATELY_TOOL, &json!({})).await
    }
}

/// `who`'s conversation in `group`'s room, opened through the app's route.
async fn room_of(res: &Arc<ServerContext>, who: &Person, group: Uuid) -> String {
    let response = AxumTestRequest::post(&format!("/api/chat/groups/{group}/room"))
        .header("authorization", &who.auth)
        .send(ChatRoutes::routes(Arc::clone(res)))
        .await;
    assert!(
        matches!(response.status_code(), StatusCode::OK | StatusCode::CREATED),
        "test setup bug: the room was not opened: {}",
        response.status_code()
    );
    response.json::<Value>()["id"]
        .as_str()
        .expect("test setup bug: the room has an id")
        .to_owned()
}

/// The newest agent reply in `rows`.
fn newest_reply(rows: &[MessageRecord]) -> &MessageRecord {
    rows.iter()
        .rfind(|row| row.role == "assistant")
        .expect("bug: the room's turn stored no reply")
}

/// A coach asks about their own training in an in-app room. The room turn
/// runs through the chat route and the pipeline, and its model calls
/// `answer_privately`: the coach's words land in their Home marked asked
/// privately, the private turn answers there with a reply keyed to the
/// question, and the room hears one line and nothing of the answer. A second
/// turn of the room on the same message asks nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_question_is_answered_in_home_and_the_room_hears_one_line() {
    let flow = Flow::open().await;

    flow.coach_types(&flow.room, ASK).await;

    let origin = flow
        .rows(&flow.room)
        .await
        .into_iter()
        .find(|row| row.role == "user" && row.content == ASK)
        .expect("test setup bug: the room holds the coach's question")
        .id;
    let home = flow.home().await.unwrap_or_else(|| {
        let declared: Vec<Vec<String>> = flow
            .model
            .seen()
            .into_iter()
            .map(|seen| seen.declared)
            .collect();
        panic!("bug: the room's turn asked nothing privately; its requests declared {declared:?}")
    });
    let question = flow.private_question(&home).await;
    assert_eq!(
        question.content, ASK,
        "bug: the coach's words did not travel verbatim"
    );
    let asked = asked_privately(&question).expect("the question's private ask");
    assert_eq!(
        asked.origin_message_id, origin,
        "bug: Home's question names another message"
    );
    assert_eq!(
        asked.reach,
        PrivateReach::App,
        "bug: an in-app room's answer is not reached in the app"
    );

    let answer = flow.answer_to(&home, &question.id).await;
    assert_eq!(
        answer.content, HOME_ANSWER,
        "bug: the reply keyed to the question is not the private turn's answer"
    );
    let in_room = flow.rows(&flow.room).await;
    assert_eq!(
        newest_reply(&in_room).content,
        ROOM_LINE,
        "bug: the room did not hear the one line"
    );

    let held = flow.rows(&home).await.len();
    let requests = flow.model.seen().len();
    let again = flow.room_turn_calls_again(&origin).await;
    assert!(
        !again.is_error
            && again.structured.as_ref().is_some_and(|told| {
                told["status"] == "already_asked" && told["place"] == "home"
            }),
        "bug: a second turn on the same message was not told it was already asked: {}",
        again.text
    );
    sleep(Duration::from_millis(500)).await;
    assert_eq!(
        flow.rows(&home).await.len(),
        held,
        "bug: a second turn on the same message wrote into Home"
    );
    assert_eq!(
        flow.model.seen().len(),
        requests,
        "bug: a second turn on the same message ran another private turn"
    );

    for row in flow.rows(&flow.room).await {
        let blocks = row.content_blocks.unwrap_or_default();
        assert!(
            !row.content.contains(HOME_ANSWER) && !blocks.contains(HOME_ANSWER),
            "bug: Home's answer reached the room in a {} row",
            row.role
        );
    }
    let coach_view = flow.transcript_as(&flow.coach).await;
    assert!(
        coach_view.contains(ROOM_LINE),
        "premise: the room's transcript holds the room's line: {coach_view}"
    );
    let member_view = flow.transcript_as(&flow.athlete).await;
    for (reader, view) in [("its coach", coach_view), ("a member", member_view)] {
        assert!(
            !view.contains(HOME_ANSWER),
            "bug: Home's answer reached the room's transcript {reader} reads: {view}"
        );
    }
}

/// A question asked privately lands in a Home whose guided walk is open. It
/// is a question, not the walk's answer: its turn carries no probe directive,
/// and the walk is left as it was, no topic answered and none advanced. The
/// coach's own next message there is the walk's, which shows the walk was
/// open all along.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_asked_privately_into_an_open_walk_gets_an_ordinary_turn() {
    let flow = Flow::open().await;
    let home = flow.forge_home().await;
    // The walk asked its North Star question: the next message of the coach's
    // would answer it.
    let walk = OnboardingState::start(Timestamp::now().to_rfc3339(), GuidedFlow::Pillars)
        .with_delivered_probe(CoverageTarget::NorthStar.slug())
        .to_column()
        .unwrap();
    assert!(
        flow.res
            .common
            .repos
            .chat
            .set_conversation_onboarding_state(&home, Some(&walk), flow.coach.tenant)
            .await
            .unwrap(),
        "test setup bug: the walk was not opened in Home"
    );
    let origin = flow.stored_question().await;

    let outcome = flow
        .res
        .private_asker()
        .expect("test setup bug: the private asker is installed")
        .ask_privately(AskPrivately {
            asker: flow.coach.id,
            asker_tenant: flow.coach.tenant,
            origin_message_id: origin,
            origin_conversation_id: flow.room.clone(),
            origin_conversation_tenant: flow.coach.tenant,
            to_lane: false,
        })
        .await;
    assert_eq!(
        outcome,
        PrivateAskOutcome::Asked(PrivatePlace::Home),
        "bug: {outcome:?}"
    );
    let question = flow.private_question(&home).await;
    let answer = flow.answer_to(&home, &question.id).await;
    assert_eq!(
        answer.content, HOME_ANSWER,
        "bug: the reply keyed to the question is not the private turn's answer"
    );

    let private_turn = flow.model.seen();
    assert_ne!(
        private_turn.len(),
        0,
        "bug: the private turn never reached the model"
    );
    for request in &private_turn {
        assert!(
            !request.system.contains(WALK_DIRECTIVE),
            "bug: the private question was put to the model as the walk's answer: {}",
            request.system
        );
    }
    assert_eq!(
        flow.walk_column(&home).await.as_deref(),
        Some(walk.as_str()),
        "bug: the private question answered the walk's topic or advanced it"
    );

    flow.coach_types(&home, WALK_REPLY).await;
    let typed = flow.model.seen().split_off(private_turn.len());
    assert!(
        typed
            .iter()
            .any(|request| request.system.contains(WALK_DIRECTIVE)),
        "premise: the walk was open: the coach's own message in Home is probed"
    );
    let advanced = OnboardingState::from_column(flow.walk_column(&home).await.as_deref())
        .expect("premise: the walk is still open after the coach's own message");
    assert_eq!(
        advanced.probed.len(),
        2,
        "premise: the coach's own message answered the walk and advanced it: {:?}",
        advanced.probed
    );
}
