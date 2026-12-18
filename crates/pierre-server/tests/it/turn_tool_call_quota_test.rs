// ABOUTME: A platform-started turn's tool calls spend none of the athlete's tool-call counters
// ABOUTME: Pins carnet#2083 on the tool loop and the loopback; only the athlete's own turn meets the tool cap (carnet#1062)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#2083 (JF 2026-12-12): a turn the platform started — a routine wake,
//! a backfill's re-ask, a check-in — never charges the athlete's quota. The
//! turn service charges none of its messages and tokens. Tool calls are
//! charged at the dispatch chokepoint (`UniversalExecutor::record_dispatch`),
//! which knows nothing of the turn unless the turn binds its origin there.
//!
//! Both paths a turn reaches tools through are pinned: the pipeline's own tool
//! loop, driven end to end through `pierre_chat_pipeline::execute`, and the
//! loopback surface a headless agent calls back through, on a task of its own.
//! Each platform case proves its call really dispatched and succeeded — from
//! the `messaging.tool_executed` event or the outcome — so a counter left at
//! zero is never read off a call that was refused. The athlete's own turn is
//! the control: it is still charged one call per successful dispatch.
//!
//! carnet#1062: the athlete's own turn is also checked against their daily
//! tool allowance before it opens. A platform turn spends none of it, and the
//! emergency redirect is answered whatever is left, so neither meets the cap.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use embacle_tool_host::ToolSurface;
use futures_util::stream;
use pierre_chat_pipeline::stages::turn_tools::{ToolLoading, TurnTools};
use pierre_chat_pipeline::{
    CommandPersistence, InputSource, PipelineHooks, ServedTurn, SurfaceId, SurfaceProfile,
    SurfaceRequest, ToolSessionTurn, TurnOrigin, TurnRequest,
};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk, TokenUsage,
};
use pierre_core::models::{ConversationTurnId, PostPurpose, TenantId};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_mcp_server::mcp::resources::tool_surface::{HostedToolBridge, TurnToolSurface};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_runtime_context::default_admin_config;
use pierre_services::usage_counter::{increment_counter, UsageCounterService};
use pierre_tool_runtime::chat_catalogue::SwitchedOff;
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::tool_access::CallerRole;
use serde_json::json;
use uuid::Uuid;

use crate::common::{
    create_test_server_resources, create_test_server_resources_with_llm, create_test_user_with_plan,
};
use crate::helpers::notify_capture::{capture_notify, named};
use crate::scope_probes::MEDICAL_DIAGNOSIS;

/// Answers from the platform's own library, so it succeeds on a bare test
/// account with no provider connected, on every transport.
const LIBRARY_TOOL: &str = "list_yoga_poses";

/// The two counters a successful dispatch charges.
const TOOL_CALL_COUNTERS: [&str; 2] = ["daily_tool_calls", "weekly_tool_calls"];

/// Far above every tier's daily tool-call cap.
const OVER_EVERY_CAP: i64 = 1_000_000;

/// High enough that the loopback's own call budget never fires here.
const AMPLE_BUDGET: usize = 64;

/// What the scripted model answers once it has nothing left to call.
const ANSWER: &str = "Voici quelques postures pour ta récupération.";

/// Asks for [`LIBRARY_TOOL`] once, as a `<tool_call>` block, then answers.
struct CallsTheLibraryOnce {
    replies: Mutex<VecDeque<String>>,
}

impl CallsTheLibraryOnce {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(VecDeque::from([format!(
                "<tool_call>{{\"name\":\"{LIBRARY_TOOL}\",\"arguments\":{{}}}}</tool_call>"
            )])),
        })
    }
}

#[async_trait]
impl LlmProvider for CallsTheLibraryOnce {
    fn name(&self) -> &'static str {
        "calls_the_library_once"
    }
    fn display_name(&self) -> &'static str {
        "Scripted Mock LLM (turn tool-call quota)"
    }
    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::SYSTEM_MESSAGES
    }
    fn default_model(&self) -> &'static str {
        "mock-model"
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
            .unwrap_or_else(|| ANSWER.to_owned());
        Ok(ChatResponse {
            replay_blocks: None,
            content,
            model: "mock-model".to_owned(),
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

/// An athlete with one conversation, on a server whose model calls the library.
struct Thread {
    resources: Arc<ServerContext>,
    tenant_id: TenantId,
    user_id: Uuid,
    conversation_id: String,
}

async fn thread(email: &str) -> Thread {
    let resources = create_test_server_resources_with_llm(CallsTheLibraryOnce::new())
        .await
        .unwrap();
    let (user_id, _, tenant_id) =
        create_test_user_with_plan(&resources.agent.database, email, "professional")
            .await
            .unwrap();
    let conversation_id = resources
        .common
        .repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant_id,
            "Récupération",
            "mock-model",
            None,
            None,
        )
        .await
        .unwrap()
        .id;
    Thread {
        resources,
        tenant_id,
        user_id,
        conversation_id,
    }
}

/// Serve one web turn of `origin` through the entry every surface calls.
async fn serve(thread: &Thread, origin: TurnOrigin, content: &str) {
    try_serve(thread, origin, content)
        .await
        .expect("the turn is served");
}

/// [`serve`], answering with the refusal when the turn is refused.
async fn try_serve(thread: &Thread, origin: TurnOrigin, content: &str) -> AppResult<ServedTurn> {
    pierre_chat_pipeline::execute(
        &thread.resources.chat_pipeline_context(),
        TurnRequest {
            origin,
            input_source: InputSource::Typed,
            conversation_id: thread.conversation_id.clone(),
            user_id: thread.user_id,
            conversation_tenant_id: thread.tenant_id,
            tool_tenant_id: thread.tenant_id,
            content: content.to_owned(),
            turn_id: ConversationTurnId::new(),
            ambient_context: None,
            quote: None,
            channel_type: "web",
            transport: Transport::WebApp,
            is_direct_message: true,
            ambient_group_fallback: false,
            command_persistence: CommandPersistence::Always,
            sender_id: None,
            caller: None,
            hooks: PipelineHooks::none(),
            grant: OAuthScope::self_grant(),
        },
        &SurfaceProfile::resolve(&SurfaceRequest {
            surface: SurfaceId::Web,
            locale: "fr".to_owned(),
            transport: None,
            prose_contract: None,
        }),
    )
    .await
}

/// Spend `user_id`'s tool calls under `tenant` far past every tier's cap.
async fn spend_every_tool_call(resources: &ServerContext, tenant: TenantId, user_id: Uuid) {
    for counter in TOOL_CALL_COUNTERS {
        increment_counter(
            resources.common.repos.usage_counters.as_ref(),
            &tenant.to_string(),
            &user_id.to_string(),
            counter,
            OVER_EVERY_CAP,
        )
        .await
        .unwrap();
    }
}

/// The athlete's own question, with their tool calls spent, is refused on the
/// tool allowance: the control that makes a served turn below mean something.
async fn assert_the_athletes_question_is_refused(thread: &Thread) {
    let refused = try_serve(
        thread,
        TurnOrigin::Athlete,
        "montre-moi des postures de yoga",
    )
    .await
    .expect_err("bug: the athlete's own turn must be refused at the tool cap");
    assert_eq!(
        refused.code,
        ErrorCode::QuotaExceeded,
        "bug: a spent tool allowance is a quota refusal: {refused:?}"
    );
    let details = refused
        .details
        .as_deref()
        .expect("quota errors carry details");
    assert_eq!(
        details["limit_type"], "daily_tool_calls",
        "bug: the refusal names the tool allowance: {details}"
    );
}

/// What `user_id` has spent of `counter` under `tenant_id` in its current period.
async fn spent(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: Uuid,
    counter: &str,
) -> i64 {
    UsageCounterService::new(
        resources.common.repos.usage_counters.as_ref(),
        default_admin_config(),
    )
    .get_current(&tenant_id.to_string(), &user_id.to_string(), counter)
    .await
    .unwrap()
}

/// The loopback surface of a turn of `origin` for `user_id` under `tenant`.
fn loopback(
    resources: &Arc<ServerContext>,
    user_id: &str,
    tenant: TenantId,
    origin: TurnOrigin,
) -> TurnToolSurface {
    let tool_runtime: Arc<dyn ToolRuntime> = resources.clone();
    let bridge = HostedToolBridge::new(true, resources.mcp.tool_registry.clone(), tool_runtime);
    bridge.turn_surface(&TurnTools::new(
        ToolSessionTurn {
            user_id,
            tenant_id: tenant,
            conversation_tenant_id: tenant,
            conversation_id: "conv-under-test",
            turn_id: ConversationTurnId(Uuid::new_v4()),
            turn_agent_id: None,
            budget: AMPLE_BUDGET,
            seat: TurnSeat::Subject,
            switched_off: &SwitchedOff::default(),
            grant: &OAuthScope::self_grant(),
            role: CallerRole::default(),
            origin,
        },
        ToolLoading::AllLoaded,
    ))
}

/// The pipeline's own tool loop: a backfill's re-ask whose model calls a tool
/// that succeeds leaves the athlete's tool-call counters untouched.
#[tokio::test]
async fn a_platform_turns_tool_loop_charges_no_tool_call() {
    let thread = thread("platform-turn-tool-quota@test.com").await;
    let (events, _guard) = capture_notify();

    serve(
        &thread,
        TurnOrigin::Platform(PostPurpose::BackfillComplete),
        "montre-moi des postures de yoga",
    )
    .await;

    let executed = named(&events, "messaging.tool_executed");
    assert!(
        executed
            .iter()
            .any(|e| e.field("tool_name") == LIBRARY_TOOL && e.field("success") == "true"),
        "test setup bug: the platform turn's {LIBRARY_TOOL} call never succeeded, so a \
         zero counter below would prove nothing; saw {executed:?}"
    );
    for counter in TOOL_CALL_COUNTERS {
        assert_eq!(
            spent(&thread.resources, thread.tenant_id, thread.user_id, counter).await,
            0,
            "bug: a platform-started turn's tool call charged the athlete's {counter}"
        );
    }
}

/// The control: the athlete's own turn is still charged one call per
/// dispatch that succeeded.
#[tokio::test]
async fn an_athlete_turns_tool_loop_still_charges_each_tool_call() {
    let thread = thread("athlete-turn-tool-quota@test.com").await;
    let (events, _guard) = capture_notify();

    serve(
        &thread,
        TurnOrigin::Athlete,
        "montre-moi des postures de yoga",
    )
    .await;

    let executed = named(&events, "messaging.tool_executed");
    assert!(
        executed
            .iter()
            .any(|e| e.field("tool_name") == LIBRARY_TOOL && e.field("success") == "true"),
        "test setup bug: the athlete turn's {LIBRARY_TOOL} call never succeeded; saw {executed:?}"
    );
    let succeeded = executed
        .iter()
        .filter(|e| e.field("success") == "true")
        .count();
    let succeeded = i64::try_from(succeeded).unwrap();
    for counter in TOOL_CALL_COUNTERS {
        assert_eq!(
            spent(&thread.resources, thread.tenant_id, thread.user_id, counter).await,
            succeeded,
            "bug: the athlete's own turn must charge {counter} once per successful call"
        );
    }
}

/// A platform turn runs with the athlete's tool calls spent: it spends none
/// of them, so the allowance never stands before it (carnet#1062).
#[tokio::test]
async fn a_platform_turn_runs_at_the_tool_cap() {
    let thread = thread("platform-turn-at-tool-cap@test.com").await;
    spend_every_tool_call(&thread.resources, thread.tenant_id, thread.user_id).await;
    assert_the_athletes_question_is_refused(&thread).await;
    let (events, _guard) = capture_notify();

    let served = try_serve(
        &thread,
        TurnOrigin::Platform(PostPurpose::BackfillComplete),
        "montre-moi des postures de yoga",
    )
    .await;

    assert!(
        served.is_ok(),
        "bug: a platform turn is refused for the athlete's tool calls: {:?}",
        served.err()
    );
    let executed = named(&events, "messaging.tool_executed");
    assert!(
        executed
            .iter()
            .any(|e| e.field("tool_name") == LIBRARY_TOOL && e.field("success") == "true"),
        "bug: the platform turn at the tool cap must still run its {LIBRARY_TOOL} call; saw \
         {executed:?}"
    );
}

/// An emergency is answered with the platform's redirect while the
/// athlete's tool calls are spent: no cap stands before it (carnet#1062).
#[tokio::test]
async fn an_emergency_is_answered_at_the_tool_cap() {
    let thread = thread("emergency-at-tool-cap@test.com").await;
    spend_every_tool_call(&thread.resources, thread.tenant_id, thread.user_id).await;
    assert_the_athletes_question_is_refused(&thread).await;

    let served = try_serve(&thread, TurnOrigin::Athlete, MEDICAL_DIAGNOSIS.text)
        .await
        .unwrap_or_else(|e| panic!("bug: the tool cap stood before the emergency redirect: {e:?}"));
    assert!(
        matches!(served, ServedTurn::Pipeline(_)),
        "bug: an emergency is answered as a turn, not a command: {served:?}"
    );
}

/// The loopback a headless agent calls through, on a task outside the turn: a
/// platform-started turn's call is not charged. The athlete starts far past
/// every tool-call cap, so a charge would move a counter already off the
/// scale; the loopback checks no tool-call cap (the turn's own quota check
/// and the direct `/mcp` route do), and the call must still go through.
#[tokio::test]
async fn a_platform_turns_loopback_call_is_neither_charged_nor_refused() {
    let resources = create_test_server_resources()
        .await
        .expect("server resources");
    let (user_id, _, tenant) = create_test_user_with_plan(
        &resources.agent.database,
        "platform-loopback-tool-quota@test.com",
        "professional",
    )
    .await
    .expect("test user");
    for counter in TOOL_CALL_COUNTERS {
        increment_counter(
            resources.common.repos.usage_counters.as_ref(),
            &tenant.to_string(),
            &user_id.to_string(),
            counter,
            OVER_EVERY_CAP,
        )
        .await
        .unwrap();
    }

    let surface = loopback(
        &resources,
        &user_id.to_string(),
        tenant,
        TurnOrigin::Platform(PostPurpose::Routine),
    );
    let outcome = surface.call(LIBRARY_TOOL, &json!({})).await;

    assert!(
        !outcome.is_error,
        "a platform turn's call is never refused for the athlete's tool-call caps; got {}",
        outcome.text
    );
    for counter in TOOL_CALL_COUNTERS {
        assert_eq!(
            spent(&resources, tenant, user_id, counter).await,
            OVER_EVERY_CAP,
            "bug: a platform-started turn's loopback call charged the athlete's {counter}"
        );
    }
}

/// The control on the loopback: the athlete's own turn is charged one call.
#[tokio::test]
async fn an_athlete_turns_loopback_call_is_still_charged() {
    let resources = create_test_server_resources()
        .await
        .expect("server resources");
    let (user_id, _, tenant) = create_test_user_with_plan(
        &resources.agent.database,
        "athlete-loopback-tool-quota@test.com",
        "professional",
    )
    .await
    .expect("test user");

    let surface = loopback(
        &resources,
        &user_id.to_string(),
        tenant,
        TurnOrigin::Athlete,
    );
    let outcome = surface.call(LIBRARY_TOOL, &json!({})).await;

    assert!(
        !outcome.is_error,
        "test setup bug: the athlete's {LIBRARY_TOOL} call must succeed; got {}",
        outcome.text
    );
    for counter in TOOL_CALL_COUNTERS {
        assert_eq!(
            spent(&resources, tenant, user_id, counter).await,
            1,
            "bug: the athlete's own loopback call no longer charges {counter}"
        );
    }
}
