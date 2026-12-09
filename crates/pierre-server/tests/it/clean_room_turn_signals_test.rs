// ABOUTME: carnet#2041: a clean room runs under its turn's key and settles none of what the turn left there
// ABOUTME: A reconnect offer and a consent switch pass 1 raised before its held write still reach pass 1's result

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The clean room settles nothing of its turn (carnet#2041).
//!
//! A held write is composed in a clean room whose tool loop runs under the
//! key of the turn that held it, so the Guardian's budgets carry over. Under
//! that key the turn's stores hold what pass 1's calls left before the write:
//! a reconnect offer for a connection a read was served without, a consent
//! switch for data a read held back. They are the turn's, and its own loop
//! settles them when it returns; a clean room whose loop settled them took
//! them first, and the turn's reply lost them.
//!
//! Pass 1's text loop runs for real: its model calls `remember_fact` after a
//! read of another member, dispatch holds the write, and the round runs the
//! turn's clean room. That clean room runs its loop as the chat pipeline's
//! does, over an executor inside the clean room and under the turn's key, and
//! its model writes nothing.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::stream;
use pierre_core::ai_policy::{ConsentPointer, Withheld};
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatMessage, ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk,
    TokenUsage,
};
use pierre_core::models::{CarriedRead, TenantId};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_llm::{ChatProvider, FunctionDeclaration, Tool};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_providers::ai_scope::{self, Provenance};
use pierre_tool_runtime::ai_view::WITHHELD_KEY;
use pierre_tool_runtime::clean_room::{
    CleanRoomCall, CleanRoomOutcome, CleanRoomWriter, HeldWrite, TurnWriter,
};
use pierre_tool_runtime::consent_offers::{consent_offers_in_payload, ConsentOffers};
use pierre_tool_runtime::guardian::TurnKey;
use pierre_tool_runtime::protocol::UniversalToolExecutor;
use pierre_tool_runtime::tool_execution::run_tool_loop;
use pierre_tool_runtime::tool_loop_io::{ToolLoopParams, ToolLoopResult};
use pierre_tool_runtime::ToolRuntime;
use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;

use crate::common::{create_test_server_resources_with_chat_provider, create_test_user_with_plan};

const MODEL: &str = "mock-model";

/// A free-text write onto the caller's own account: held after a read of
/// another member.
const WRITE: &str = "remember_fact";

/// What the athlete asked.
const ASK: &str = "Remember that I ride every Sunday morning.";

/// What pass 1's model answers once its round is done.
const ANSWER: &str = "Noted: Sunday mornings are your long rides.";

/// What the clean room's model answers: it writes nothing.
const ROOM_SAYS: &str = "Nothing in their message is theirs to remember.";

/// The connection a pass-1 read was served without.
const DEAD_BACKEND: &str = "strava";

/// Answers with the replies it was given, then with `last` for good.
struct Scripted {
    replies: Mutex<VecDeque<String>>,
    last: &'static str,
}

impl Scripted {
    fn model(replies: Vec<String>, last: &'static str) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            last,
        })
    }

    fn chat(replies: Vec<String>, last: &'static str) -> ChatProvider {
        ChatProvider::Custom(Self::model(replies, last))
    }
}

#[async_trait]
impl LlmProvider for Scripted {
    fn name(&self) -> &'static str {
        "scripted_mock"
    }
    fn display_name(&self) -> &'static str {
        "Scripted Mock LLM (clean room turn signals)"
    }
    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::SYSTEM_MESSAGES
    }
    fn default_model(&self) -> &'static str {
        MODEL
    }
    fn available_models(&self) -> &[String] {
        &[]
    }

    async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, AppError> {
        let content = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| self.last.to_owned());
        Ok(ChatResponse {
            replay_blocks: None,
            content,
            model: MODEL.to_owned(),
            usage: Some(TokenUsage::new(30, 40, 70)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
        let chunk = StreamChunk {
            delta: String::new(),
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        };
        Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// Pass 1's model asking for the held write, as a text tool call.
fn remember_call() -> String {
    let call = json!({
        "name": WRITE,
        "arguments": {
            "kind": "preference",
            "predicate_code": "rides_on",
            "object": "sunday-morning-rides",
            "confidence": 0.9,
        },
    });
    format!("<tool_call>{call}</tool_call>")
}

/// The turn both loops run under: its caller, their tenant and its token.
#[derive(Clone)]
struct Turn {
    resources: Arc<ServerContext>,
    caller: Uuid,
    tenant: TenantId,
    token: String,
}

impl Turn {
    /// The key the turn's stores hold its signals under.
    fn key(&self) -> TurnKey {
        TurnKey::new(Some(self.tenant.as_uuid()), self.token.clone())
    }

    fn runtime(&self) -> Arc<dyn ToolRuntime> {
        self.resources.clone()
    }

    /// An executor of the turn, under its token.
    fn executor(&self) -> UniversalToolExecutor {
        UniversalToolExecutor::new(self.resources.clone())
            .with_scopes(OAuthScope::self_grant())
            .with_transport(Transport::WebApp)
            .with_turn_token(self.token.clone())
    }

    /// One tool loop of the turn over `executor`, offering the held write.
    async fn run(&self, executor: UniversalToolExecutor, model: &ChatProvider) -> ToolLoopResult {
        let tools = Tool {
            function_declarations: vec![FunctionDeclaration::new(
                WRITE.to_owned(),
                "Remember a fact about the athlete.".to_owned(),
                None,
            )],
        };
        let user = self.caller.to_string();
        let params = ToolLoopParams {
            provider: model,
            executor: Arc::new(executor),
            tools: &tools,
            model: MODEL,
            user_id: &user,
            tenant_id: self.tenant,
            max_iterations: 3,
            call_recorder: None,
            tool_message_recorder: None,
            temperature: None,
            stream_sink: None,
            mcp_servers: Vec::new(),
        };
        Box::pin(run_tool_loop(&params, &mut vec![ChatMessage::user(ASK)]))
            .await
            .expect("the loop answers")
    }
}

/// A clean-room writer running its clean room's loop as the chat pipeline's
/// does: over an executor inside the clean room, under the turn's key. Keeps
/// what that loop's result carried of the turn's signals.
struct LoopingRoom {
    turn: Turn,
    settled: Mutex<Option<(Option<String>, ConsentOffers)>>,
}

#[async_trait]
impl CleanRoomWriter for LoopingRoom {
    async fn write(&self, held: HeldWrite, deadline: Option<Instant>) -> CleanRoomOutcome {
        let call = CleanRoomCall::new(held, self.turn.caller, deadline);
        let model = Scripted::chat(Vec::new(), ROOM_SAYS);
        let ended = self
            .turn
            .run(self.turn.executor().inside_clean_room(call), &model)
            .await;
        *self.settled.lock().unwrap() = Some((ended.served_without_provider, ended.ai_consent));
        CleanRoomOutcome::NothingWritten(ROOM_SAYS.to_owned())
    }
}

#[tokio::test]
async fn what_pass_one_left_under_the_turn_reaches_its_result_after_the_clean_room() {
    let resources =
        create_test_server_resources_with_chat_provider(Scripted::model(Vec::new(), ANSWER))
            .await
            .unwrap();
    let (caller, _, tenant) = create_test_user_with_plan(
        &resources.agent.database,
        "clean-room-turn-signals@test.com",
        "professional",
    )
    .await
    .unwrap();
    let turn = Turn {
        resources,
        caller,
        tenant,
        token: Uuid::new_v4().to_string(),
    };

    // What pass 1's reads left under the turn before it asked for the write.
    let consent = consent_offers_in_payload(&json!({
        WITHHELD_KEY: Withheld::for_missing_consent("garmin")
            .to_note(ConsentPointer::SwitchInReply { settings_link: None }),
    }));
    assert!(
        !consent.is_empty(),
        "test setup bug: the withheld note offers no switch"
    );
    let runtime = turn.runtime();
    runtime
        .reconnect_offers()
        .record_offer(&turn.key(), DEAD_BACKEND.to_owned());
    runtime
        .consent_offers()
        .record(&turn.key(), consent.clone());

    let room = Arc::new(LoopingRoom {
        turn: turn.clone(),
        settled: Mutex::new(None),
    });
    let pass_one = Scripted::chat(vec![remember_call()], ANSWER);
    let result = ai_scope::tracking(Provenance::new(), async {
        // Pass 1 read another member before the write it asks for.
        ai_scope::note_member_read(CarriedRead::peer(Uuid::new_v4(), None));
        let executor = turn
            .executor()
            .with_turn_writer(TurnWriter::new(room.clone()));
        turn.run(executor, &pass_one).await
    })
    .await;

    let room_took = room
        .settled
        .lock()
        .unwrap()
        .take()
        .expect("bug: the held write never reached the turn's clean room");
    assert_eq!(
        room_took,
        (None, ConsentOffers::default()),
        "bug: the clean room's loop took what pass 1 left under the turn"
    );
    assert_eq!(
        result.served_without_provider.as_deref(),
        Some(DEAD_BACKEND),
        "bug: pass 1's reconnect offer did not reach its result after the clean room ran"
    );
    assert_eq!(
        result.ai_consent, consent,
        "bug: pass 1's consent switch did not reach its result after the clean room ran"
    );
    assert_eq!(
        runtime.reconnect_offers().take_offer(&turn.key()),
        None,
        "bug: the turn's loop left its reconnect offer in the store"
    );
}
