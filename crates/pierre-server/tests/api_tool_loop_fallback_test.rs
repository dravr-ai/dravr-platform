// ABOUTME: A FUNCTION_CALLING chain head that faults hands the turn to the tail by the TAIL's capability
// ABOUTME: Pins that a Copilot tail gets its MCP servers through the headless loop, and that a head cooling on quota is skipped
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Sent through the whole embacle chain, the API tool loop's tool-carrying
//! request would reach `copilot_sdk.complete()` when an Anthropic head
//! answered 429 or 402 — a session with an empty tool allowlist when the
//! request carries no MCP servers, so the athlete would get a fluent reply
//! with no data behind it.
//!
//! The loop therefore converses with the chain's head alone and, on a
//! provider fault or a lost turn, re-runs the whole turn on the chain's tail,
//! routed by the tail head's own capabilities. These tests drive scripted
//! tiers through `run_tool_loop`:
//!
//! - (a) the head's quota refusal sends the turn to a Copilot-shaped tail
//!   through the headless loop, which hands it the turn's MCP servers;
//! - (b) a head that faults on its second call leaves its tool results with the
//!   tail, and the turn still records the tool the head ran;
//! - (c) a second Anthropic account behind the first keeps the API loop;
//! - (d) an empty answer from the head is a lost turn the tail serves;
//! - (e) a head that spends its iteration budget is not rerouted: it is asked
//!   once more, with no tool callable, and so is a CLI tier;
//! - (f) a head that rejects one request and answers the probe is not rerouted;
//! - (m) a head that rejects every request, the probe included, is benched and
//!   the tail serves, on the API loop and on the headless loop;
//! - (g) driven through the chat pipeline, an Anthropic head opens the turn's
//!   MCP tool session for the Copilot tier behind it;
//! - (h) an API head refused on quota is not asked again while its cooldown in
//!   the chain's shared book runs, and is asked again once it ends;
//! - (i) the same for a Copilot head on the headless loop;
//! - (j) an API head that faults for any reason but quota starts no cooldown:
//!   the tail serves that turn, and the head is asked again on the next one;
//! - (k) the same for a Copilot head on the headless loop;
//! - (l) an Opus head sent deferred tools hands a Haiku tier every tool loaded,
//!   and an Opus tier behind it keeps them deferred (carnet#406).

mod common;

use std::collections::VecDeque;
use std::env;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::{
    create_test_server_resources, create_test_server_resources_with_real_chat_provider,
    create_test_user, create_test_user_with_plan,
};
use embacle::types::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider as EmbacleLlmProvider,
    RunnerError, TokenUsage, ToolCallRequest, ToolChoice,
};
use pierre_chat_pipeline::{
    CommandPersistence, InputSource, PipelineHooks, SurfaceId, SurfaceProfile, SurfaceRequest,
    TurnOrigin, TurnRequest,
};
use pierre_core::errors::ErrorCode;
use pierre_core::models::{ConversationTurnId, TenantId};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_core::usage_log;
use pierre_llm::{
    ChatMessage, ChatProvider, EmbacleProvider, FunctionDeclaration, HeadlessEventStream,
    HeadlessToolResponse, HeadlessTurnProvider, McpServerConfig, McpTransport, ObservedToolCall,
    QuotaCooldowns, Tool,
};
use pierre_test_support::log_capture::{capture_target, drain};
use pierre_tool_runtime::chat_catalogue;
use pierre_tool_runtime::protocol::UniversalToolExecutor;
use pierre_tool_runtime::tool_execution::run_tool_loop;
use pierre_tool_runtime::tool_loop_io::{ToolLoopParams, ToolLoopResult, PLATFORM_MCP_SERVER_NAME};
use serde_json::json;
use serial_test::serial;
use tokio::time::sleep;
use uuid::Uuid;

/// A real registry tool that needs no provider connection and no fixture data.
const ROUND_TRIP_TOOL: &str = "get_connection_status";

/// What the Copilot-shaped tail answers.
const TAIL_ANSWER: &str = "Tu es connecté à Strava.";

/// What the CLI-shaped tier answers once it stops asking for tools.
const CLI_ANSWER: &str = "Strava est bien connecté.";

/// What a dead account answers every request with, worded as a rejection.
const DEAD_ACCOUNT: &str = "Your credit balance is too low to access the API.";

/// The MCP server name the turn hands the Copilot runtime.
const TURN_MCP_SERVER: &str = PLATFORM_MCP_SERVER_NAME;

/// One scripted reply of an API-shaped tier.
#[derive(Clone, Copy)]
enum Step {
    /// An HTTP 402 credit exhaustion, as embacle maps it.
    CreditSpent,
    /// An HTTP 429 asking for a slower pace: a quota refusal from an account
    /// that is not out, so it cools for the book's own window.
    TooFast,
    /// An HTTP 503 from the provider: a provider fault that is not a quota
    /// refusal, so the turn falls to the tail but no cooldown starts.
    Unavailable,
    /// An HTTP 400 the provider read and refused. From a live account it is
    /// the caller's fault and no other tier would answer it differently; from
    /// a dead one (Anthropic's spent credit is a 400) it is every answer.
    Rejects,
    /// A structured call of `ROUND_TRIP_TOOL`.
    CallsTool,
    /// The same call beside words announcing it.
    AnnouncesTool(&'static str),
    /// A final answer.
    Answers(&'static str),
}

/// A structured call of `ROUND_TRIP_TOOL`, as an API tier reports it.
fn round_trip_call() -> ToolCallRequest {
    ToolCallRequest {
        id: "toolu_1".to_owned(),
        function_name: ROUND_TRIP_TOOL.to_owned(),
        arguments: json!({}),
    }
}

/// An Anthropic-API-shaped tier: native function calling, a scripted reply per
/// call, and a record of what it was asked.
struct ScriptedApi {
    name: &'static str,
    script: Mutex<VecDeque<Step>>,
    /// What every call answers once the script is spent; `None` fails the
    /// test instead.
    then: Option<Step>,
    calls: AtomicUsize,
    calls_with_tools: AtomicUsize,
    /// Calls that declared tools and let the model call none of them.
    uncallable_calls: AtomicUsize,
    /// The tool-result feedback messages the last call carried.
    tool_results_seen: Mutex<Vec<String>>,
    /// The tools the last call's history shows being called, each with
    /// whether a tool message answers that very call.
    calls_seen: Mutex<Vec<(String, bool)>>,
    /// Per call, whether any tool it was handed was deferred.
    deferred_seen: Mutex<Vec<bool>>,
    models: Vec<String>,
}

impl ScriptedApi {
    fn new(name: &'static str, script: Vec<Step>) -> Arc<Self> {
        Self::scripted(name, script, None)
    }

    /// An account whose credit is spent for good: every call is refused, the
    /// pipeline's own background calls through the chain included.
    fn spent(name: &'static str) -> Arc<Self> {
        Self::scripted(name, Vec::new(), Some(Step::CreditSpent))
    }

    fn scripted(name: &'static str, script: Vec<Step>, then: Option<Step>) -> Arc<Self> {
        Self::scripted_on(name, script, then, "claude-haiku-5-5")
    }

    /// A tier whose model is `model`, which decides whether it is sent
    /// deferred tools.
    fn scripted_on(
        name: &'static str,
        script: Vec<Step>,
        then: Option<Step>,
        model: &str,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            script: Mutex::new(script.into_iter().collect()),
            then,
            calls: AtomicUsize::new(0),
            calls_with_tools: AtomicUsize::new(0),
            uncallable_calls: AtomicUsize::new(0),
            tool_results_seen: Mutex::new(Vec::new()),
            calls_seen: Mutex::new(Vec::new()),
            deferred_seen: Mutex::new(Vec::new()),
            models: vec![model.to_owned()],
        })
    }
}

#[async_trait]
impl EmbacleLlmProvider for ScriptedApi {
    fn name(&self) -> &'static str {
        self.name
    }

    fn display_name(&self) -> &str {
        self.name
    }

    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::STREAMING
            | LlmCapabilities::SYSTEM_MESSAGES
            | LlmCapabilities::FUNCTION_CALLING
    }

    fn default_model(&self) -> &str {
        &self.models[0]
    }

    fn available_models(&self) -> &[String] {
        &self.models
    }

    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, RunnerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if request.tools.as_ref().is_some_and(|t| !t.is_empty()) {
            self.calls_with_tools.fetch_add(1, Ordering::SeqCst);
            if matches!(request.tool_choice, Some(ToolChoice::None)) {
                self.uncallable_calls.fetch_add(1, Ordering::SeqCst);
            }
        }
        self.deferred_seen.lock().unwrap().push(
            request
                .tools
                .as_ref()
                .is_some_and(|tools| tools.iter().any(|tool| tool.defer_loading)),
        );
        *self.tool_results_seen.lock().unwrap() = request
            .messages
            .iter()
            .filter(|m| m.content.contains("[Tool Result for "))
            .map(|m| m.content.clone())
            .collect();
        *self.calls_seen.lock().unwrap() = request
            .messages
            .iter()
            .flat_map(|m| m.tool_calls.iter().flatten())
            .map(|call| {
                let answered = request
                    .messages
                    .iter()
                    .filter(|m| m.tool_call_id.as_ref() == Some(&call.id))
                    .count();
                (call.function_name.clone(), answered == 1)
            })
            .collect();
        let step = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .or(self.then)
            .unwrap_or_else(|| panic!("{} ran out of script", self.name));
        let (content, tool_calls) = match step {
            Step::CreditSpent => {
                return Err(RunnerError::rate_limit(
                    self.name,
                    "credit balance exhausted: Your credit balance is too low",
                ))
            }
            Step::TooFast => {
                return Err(RunnerError::rate_limit(
                    self.name,
                    "429 Too Many Requests: rate limit exceeded",
                ))
            }
            Step::Unavailable => {
                return Err(RunnerError::external_service(
                    self.name,
                    "503 Service Unavailable: upstream overloaded",
                ))
            }
            Step::Rejects => {
                return Err(RunnerError::invalid_request(
                    "messages: tool_result block does not match a tool_use id",
                ))
            }
            Step::CallsTool => (String::new(), Some(vec![round_trip_call()])),
            Step::AnnouncesTool(text) => (text.to_owned(), Some(vec![round_trip_call()])),
            Step::Answers(text) => (text.to_owned(), None),
        };
        Ok(ChatResponse {
            replay_blocks: None,
            content,
            model: self.models[0].clone(),
            usage: Some(TokenUsage::new(10, 5, 15)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, RunnerError> {
        Err(RunnerError::internal(
            "the tool loop never streams an API tier",
        ))
    }

    async fn health_check(&self) -> Result<bool, RunnerError> {
        Ok(true)
    }
}

/// A Copilot-SDK-shaped tier: SDK tool calling through `converse()`, which
/// records the request it was handed. A bare `complete()` is the bug under
/// test, so it is counted.
struct ScriptedSdk {
    name: &'static str,
    /// How many `converse()` calls still fail before the tier answers.
    refusals_left: AtomicUsize,
    /// Whether those failures are quota refusals (`RateLimit`) or a provider
    /// fault that is not one (`ExternalService`).
    refuses_on_quota: bool,
    /// A dead account whose every answer, to a turn and to the probe alike,
    /// is a rejected request.
    rejects_everything: bool,
    conversed: Mutex<Vec<ChatRequest>>,
    completes: AtomicUsize,
    models: Vec<String>,
}

impl ScriptedSdk {
    fn new() -> Arc<Self> {
        Self::refusing("copilot_sdk", 0)
    }

    /// A tier whose first `refusals` turns are refused on quota, as a spent
    /// Copilot premium-request budget is.
    fn refusing(name: &'static str, refusals: usize) -> Arc<Self> {
        Self::failing(name, refusals, true)
    }

    /// A tier whose first `faults` turns fail with a provider fault that is
    /// not a quota refusal, as a Copilot runtime outage does.
    fn faulting(name: &'static str, faults: usize) -> Arc<Self> {
        Self::failing(name, faults, false)
    }

    /// A tier that rejects every request as invalid, the probe included.
    fn rejecting(name: &'static str) -> Arc<Self> {
        Self::built(name, 0, false, true)
    }

    fn failing(name: &'static str, failures: usize, on_quota: bool) -> Arc<Self> {
        Self::built(name, failures, on_quota, false)
    }

    fn built(
        name: &'static str,
        failures: usize,
        on_quota: bool,
        rejects_everything: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            refusals_left: AtomicUsize::new(failures),
            refuses_on_quota: on_quota,
            rejects_everything,
            conversed: Mutex::new(Vec::new()),
            completes: AtomicUsize::new(0),
            models: vec!["claude-sonnet-5.5".to_owned()],
        })
    }
}

#[async_trait]
impl EmbacleLlmProvider for ScriptedSdk {
    fn name(&self) -> &'static str {
        self.name
    }

    fn display_name(&self) -> &'static str {
        "Copilot SDK (scripted)"
    }

    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::STREAMING
            | LlmCapabilities::SYSTEM_MESSAGES
            | LlmCapabilities::SDK_TOOL_CALLING
    }

    fn default_model(&self) -> &str {
        &self.models[0]
    }

    fn available_models(&self) -> &[String] {
        &self.models
    }

    async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, RunnerError> {
        // What embacle's chain used to do with the head's tool-carrying
        // request: a session with no tools, answering without data.
        self.completes.fetch_add(1, Ordering::SeqCst);
        if self.rejects_everything {
            return Err(RunnerError::invalid_request(DEAD_ACCOUNT));
        }
        Ok(ChatResponse {
            replay_blocks: None,
            content: "ungrounded".to_owned(),
            model: self.models[0].clone(),
            usage: None,
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, RunnerError> {
        Err(RunnerError::internal("not asked in this test"))
    }

    async fn health_check(&self) -> Result<bool, RunnerError> {
        Ok(true)
    }
}

#[async_trait]
impl HeadlessTurnProvider for ScriptedSdk {
    async fn converse(&self, request: &ChatRequest) -> Result<HeadlessToolResponse, RunnerError> {
        self.conversed.lock().unwrap().push(request.clone());
        if self.rejects_everything {
            return Err(RunnerError::invalid_request(DEAD_ACCOUNT));
        }
        let refused = self
            .refusals_left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if refused {
            return Err(if self.refuses_on_quota {
                RunnerError::rate_limit(
                    self.name,
                    "402 Payment Required: premium request quota exhausted",
                )
            } else {
                RunnerError::external_service(self.name, "Copilot runtime exited unexpectedly")
            });
        }
        Ok(HeadlessToolResponse {
            content: TAIL_ANSWER.to_owned(),
            model: self.models[0].clone(),
            tool_calls: vec![ObservedToolCall {
                id: "call-1".to_owned(),
                title: "Checking connections".to_owned(),
                status: "Completed".to_owned(),
                name: Some(format!("{TURN_MCP_SERVER}-{ROUND_TRIP_TOOL}")),
                arguments: Some(json!({})),
                result: Some("{\"strava\":\"connected\"}".to_owned()),
            }],
            usage: None,
            finish_reason: Some("stop".to_owned()),
        })
    }

    async fn converse_stream(
        &self,
        _request: &ChatRequest,
    ) -> Result<HeadlessEventStream, RunnerError> {
        Err(RunnerError::internal("the test turn does not stream"))
    }
}

/// An API tier as a chain tier.
fn api_tier(tier: &Arc<ScriptedApi>) -> EmbacleProvider {
    EmbacleProvider::from_runner(Box::new(Arc::clone(tier)), "Anthropic API (scripted)")
}

/// A CLI-shaped tier: no native or SDK tool calling, so the turn runs the
/// text-simulation loop. Its first `tool_calls` replies each announce a check
/// and ask for `ROUND_TRIP_TOOL` as a `<tool_call>` block; every later one is
/// [`CLI_ANSWER`].
struct ScriptedCli {
    tool_calls: usize,
    calls: AtomicUsize,
    models: Vec<String>,
}

#[async_trait]
impl EmbacleLlmProvider for ScriptedCli {
    fn name(&self) -> &'static str {
        "claude_code"
    }

    fn display_name(&self) -> &'static str {
        "Claude Code CLI (scripted)"
    }

    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::SYSTEM_MESSAGES
    }

    fn default_model(&self) -> &str {
        &self.models[0]
    }

    fn available_models(&self) -> &[String] {
        &self.models
    }

    async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, RunnerError> {
        let earlier = self.calls.fetch_add(1, Ordering::SeqCst);
        let content = if earlier < self.tool_calls {
            format!(
                "Je vérifie.\n<tool_call>\n{{\"name\": \"{ROUND_TRIP_TOOL}\", \"arguments\": {{}}}}\n</tool_call>"
            )
        } else {
            CLI_ANSWER.to_owned()
        };
        Ok(ChatResponse {
            replay_blocks: None,
            content,
            model: self.models[0].clone(),
            usage: None,
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, RunnerError> {
        Err(RunnerError::internal("the CLI tool loop never streams"))
    }

    async fn health_check(&self) -> Result<bool, RunnerError> {
        Ok(true)
    }
}

/// A CLI tier whose first `tool_calls` replies ask for a tool.
fn scripted_cli(tool_calls: usize) -> Arc<ScriptedCli> {
    Arc::new(ScriptedCli {
        tool_calls,
        calls: AtomicUsize::new(0),
        models: vec!["claude-sonnet-5.5".to_owned()],
    })
}

/// A chain whose one tier is `cli`.
fn cli_chain(cli: &Arc<ScriptedCli>) -> ChatProvider {
    ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![EmbacleProvider::from_runner(
                Box::new(Arc::clone(cli)),
                "Claude Code CLI (scripted)",
            )],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    )
}

/// The Copilot tier as a chain tier, reachable as a turn provider.
fn sdk_tier(tier: &Arc<ScriptedSdk>) -> EmbacleProvider {
    let turn_provider: Arc<dyn HeadlessTurnProvider> = Arc::<ScriptedSdk>::clone(tier);
    EmbacleProvider::from_turn_provider(turn_provider, "GitHub Copilot (SDK)")
}

/// The MCP server a turn hands the Copilot runtime.
fn turn_mcp_servers() -> Vec<McpServerConfig> {
    vec![McpServerConfig {
        name: TURN_MCP_SERVER.to_owned(),
        transport: McpTransport::Http {
            url: "http://127.0.0.1:8081/mcp".to_owned(),
            headers: Vec::new(),
        },
    }]
}

/// What every turn of a test shares: one database, one user, one executor.
struct TurnContext {
    executor: Arc<UniversalToolExecutor>,
    user: String,
    tools: Tool,
}

impl TurnContext {
    async fn new() -> Self {
        let resources = create_test_server_resources()
            .await
            .expect("server resources");
        let (user_id, _) = create_test_user(&resources.agent.database)
            .await
            .expect("test user");
        let executor = Arc::new(
            UniversalToolExecutor::new(resources)
                .with_scopes(OAuthScope::self_grant())
                .with_turn_token("fallback-turn".to_owned()),
        );
        let tools = Tool {
            function_declarations: vec![FunctionDeclaration::new(
                ROUND_TRIP_TOOL.to_owned(),
                "Report which fitness providers are connected".to_owned(),
                Some(json!({ "type": "object", "properties": {} })),
            )],
        };
        Self {
            executor,
            user: user_id.to_string(),
            tools,
        }
    }

    /// Run one turn of the production tool loop on `chain`.
    async fn run(&self, chain: &ChatProvider) -> (ToolLoopResult, Vec<ChatMessage>) {
        self.run_with(chain, &self.tools).await
    }

    /// Run one turn of the production tool loop on `chain`, handing it `tools`.
    async fn run_with(
        &self,
        chain: &ChatProvider,
        tools: &Tool,
    ) -> (ToolLoopResult, Vec<ChatMessage>) {
        let params = ToolLoopParams {
            provider: chain,
            executor: Arc::clone(&self.executor),
            tools,
            model: chain.default_model(),
            user_id: &self.user,
            tenant_id: TenantId::from_uuid(Uuid::new_v4()),
            max_iterations: 4,
            call_recorder: None,
            tool_message_recorder: None,
            temperature: None,
            stream_sink: None,
            mcp_servers: turn_mcp_servers(),
        };
        let mut messages = vec![
            ChatMessage::system("You are a test coach."),
            ChatMessage::user("suis-je connecté ?"),
        ];
        let result = run_tool_loop(&params, &mut messages)
            .await
            .expect("the turn is served by a tier behind the faulting head");
        (result, messages)
    }
}

/// Run one turn of the production tool loop on `chain`.
async fn run_turn(chain: &ChatProvider) -> (ToolLoopResult, Vec<ChatMessage>) {
    TurnContext::new().await.run(chain).await
}

/// (a) A spent Anthropic credit on the first call: the Copilot tail serves the
/// turn through the headless loop, with the turn's MCP servers.
#[tokio::test]
async fn a_spent_head_hands_the_turn_to_a_copilot_tail_with_its_tools() {
    let head = ScriptedApi::new("anthropic", vec![Step::CreditSpent]);
    let tail = ScriptedSdk::new();
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), sdk_tier(&tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );
    assert!(
        chain.capabilities().supports_function_calling(),
        "the Anthropic head routes the turn to the API loop"
    );

    let (result, _) = run_turn(&chain).await;

    assert_eq!(
        head.calls.load(Ordering::SeqCst),
        1,
        "the head is asked once"
    );
    assert_eq!(
        head.calls_with_tools.load(Ordering::SeqCst),
        1,
        "the head got the tool declarations"
    );
    assert_eq!(
        tail.completes.load(Ordering::SeqCst),
        0,
        "the head's tool-carrying request must never reach the Copilot tier as a bare \
         complete() — that session has no tools and answers ungrounded"
    );
    let conversed = tail.conversed.lock().unwrap();
    assert_eq!(conversed.len(), 1, "the tail ran the headless loop once");
    assert_eq!(
        conversed[0]
            .mcp_servers
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec![TURN_MCP_SERVER],
        "the Copilot runtime was handed the turn's MCP server, so it can call the tools"
    );
    assert_eq!(
        conversed[0].model.as_deref(),
        Some("claude-sonnet-5.5"),
        "the tail runs its own model, never the head's"
    );
    assert_eq!(result.content, TAIL_ANSWER);
    assert_eq!(
        result.tools_called,
        vec![ROUND_TRIP_TOOL.to_owned()],
        "the tool the tail ran over the bridge is recorded by its registry name"
    );
}

/// (b) The head runs a tool, then faults: the tail continues with the tool
/// result the head gathered, and the turn keeps the head's tool on record.
#[tokio::test]
async fn a_head_that_faults_mid_loop_leaves_its_tool_results_with_the_tail() {
    let head = ScriptedApi::new("anthropic", vec![Step::CallsTool, Step::CreditSpent]);
    let tail = ScriptedSdk::new();
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), sdk_tier(&tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );

    let (result, messages) = run_turn(&chain).await;

    assert_eq!(head.calls.load(Ordering::SeqCst), 2);
    assert_eq!(tail.completes.load(Ordering::SeqCst), 0);
    let conversed = tail.conversed.lock().unwrap();
    assert_eq!(conversed.len(), 1);
    assert!(
        conversed[0].messages.iter().any(|m| m
            .content
            .contains(&format!("[Tool Result for {ROUND_TRIP_TOOL}"))),
        "the tail is handed the tool result the head's first round produced"
    );
    assert!(
        conversed[0]
            .messages
            .iter()
            .all(|m| m.role.as_str() != "tool"),
        "a Copilot turn ends at its last user message, so a tool message would be left out"
    );
    assert!(
        messages.iter().any(|m| m
            .content
            .contains(&format!("[Tool Result for {ROUND_TRIP_TOOL}"))),
        "the turn's messages keep the head's round"
    );
    assert_eq!(result.content, TAIL_ANSWER);
    assert_eq!(
        result.tools_called,
        vec![ROUND_TRIP_TOOL.to_owned(), ROUND_TRIP_TOOL.to_owned()],
        "the head's executed tool stays on record ahead of the tail's"
    );
    assert_eq!(
        result.tool_calls_count, 2,
        "both tiers' tool calls count for the turn"
    );
}

/// (b2) While the API loop runs, every later call shows the model the calls it
/// already made, each answered once. Without them it cannot tell that it has
/// asked, and asks again until the budget is gone (carnet#2138). Once the
/// turn ends the messages are text again, which is all the pipeline reads.
#[tokio::test]
async fn the_model_sees_the_calls_it_already_made() {
    let head = ScriptedApi::new(
        "anthropic",
        vec![
            Step::CallsTool,
            Step::CallsTool,
            Step::Answers("Strava est connecté."),
        ],
    );
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![api_tier(&head)], QuotaCooldowns::default()).unwrap(),
    );

    let (_, messages) = run_turn(&chain).await;

    assert_eq!(
        *head.calls_seen.lock().unwrap(),
        vec![
            (ROUND_TRIP_TOOL.to_owned(), true),
            (ROUND_TRIP_TOOL.to_owned(), true),
        ],
        "both rounds' calls reach the last request, each with its own result"
    );
    assert!(
        messages
            .iter()
            .all(|m| m.tool_calls.is_none() && m.tool_call_id.is_none()),
        "a finished turn leaves no tool pair behind"
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.role.as_str() == "user" && m.content.starts_with("[Tool Result for "))
            .count(),
        2,
        "both results stay in the turn as user messages"
    );
}

/// (b3) A head that faults mid-loop hands its round to a second API account
/// as text. That account's loop numbers its own rounds from zero, so a round
/// still paired there would share an id with its first one.
#[tokio::test]
async fn an_api_tail_never_shares_a_call_id_with_the_head() {
    let head = ScriptedApi::new("anthropic", vec![Step::CallsTool, Step::Unavailable]);
    let second = ScriptedApi::new(
        "anthropic#2",
        vec![Step::CallsTool, Step::Answers("Strava est connecté.")],
    );
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), api_tier(&second)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );

    let (result, _) = run_turn(&chain).await;

    assert_eq!(
        *second.calls_seen.lock().unwrap(),
        vec![(ROUND_TRIP_TOOL.to_owned(), true)],
        "the second account sees its own call alone, answered once"
    );
    assert_eq!(
        second.tool_results_seen.lock().unwrap().len(),
        2,
        "the head's result reaches the second account beside its own"
    );
    assert_eq!(
        result.content, "Strava est connecté.",
        "the second account's answer is the turn's reply"
    );
}

/// (c) A second Anthropic account behind the first keeps the API loop: it is
/// asked with the tools, runs one, answers, and the Copilot tier is never asked.
#[tokio::test]
async fn a_pooled_api_account_behind_the_head_keeps_the_api_loop() {
    let head = ScriptedApi::new("anthropic", vec![Step::CreditSpent]);
    let second = ScriptedApi::new(
        "anthropic#2",
        vec![Step::CallsTool, Step::Answers("Strava est connecté.")],
    );
    let tail = ScriptedSdk::new();
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), api_tier(&second), sdk_tier(&tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );

    let (result, _) = run_turn(&chain).await;

    assert_eq!(head.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        second.calls.load(Ordering::SeqCst),
        2,
        "account 2 runs the whole API loop: a tool round, then the answer"
    );
    assert_eq!(
        second.calls_with_tools.load(Ordering::SeqCst),
        2,
        "account 2 is asked with the native tool declarations every round"
    );
    assert_eq!(
        second.tool_results_seen.lock().unwrap().len(),
        1,
        "account 2 saw its own tool result on its second round"
    );
    assert_eq!(tail.completes.load(Ordering::SeqCst), 0);
    assert!(
        tail.conversed.lock().unwrap().is_empty(),
        "the Copilot tier behind the pool is never reached"
    );
    assert_eq!(result.content, "Strava est connecté.");
    assert_eq!(result.tools_called, vec![ROUND_TRIP_TOOL.to_owned()]);
}

/// A single API provider keeps today's behaviour: its error comes back as is,
/// with no tail to try.
#[tokio::test]
async fn a_solo_api_provider_returns_its_own_fault() {
    let solo = ScriptedApi::new("anthropic", vec![Step::CreditSpent]);
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![api_tier(&solo)], QuotaCooldowns::default()).unwrap(),
    );
    let resources = create_test_server_resources()
        .await
        .expect("server resources");
    let executor =
        Arc::new(UniversalToolExecutor::new(resources).with_scopes(OAuthScope::self_grant()));
    let tools = Tool {
        function_declarations: Vec::new(),
    };
    let user = Uuid::new_v4().to_string();
    let params = ToolLoopParams {
        provider: &chain,
        executor,
        tools: &tools,
        model: chain.default_model(),
        user_id: &user,
        tenant_id: TenantId::from_uuid(Uuid::new_v4()),
        max_iterations: 2,
        call_recorder: None,
        tool_message_recorder: None,
        temperature: None,
        stream_sink: None,
        mcp_servers: Vec::new(),
    };
    let mut messages = vec![ChatMessage::user("bonjour")];
    let Err(err) = run_tool_loop(&params, &mut messages).await else {
        panic!("a solo provider has nothing to fall back to");
    };
    assert!(
        err.message.contains("anthropic: credit balance exhausted"),
        "the head's own error comes back: {}",
        err.message
    );
}

/// (d) A head that answers with nothing has lost the turn: the tail serves it.
#[tokio::test]
async fn a_head_that_answers_empty_hands_the_turn_to_the_tail() {
    let head = ScriptedApi::new("anthropic", vec![Step::Answers("")]);
    let tail = ScriptedSdk::new();
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), sdk_tier(&tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );

    let (result, _) = run_turn(&chain).await;

    assert_eq!(head.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        tail.conversed.lock().unwrap().len(),
        1,
        "an empty answer is a lost turn, and a lost turn is re-run on the tail"
    );
    assert_eq!(result.content, TAIL_ANSWER);
}

/// (e) A head that keeps calling tools until the budget runs out has not lost
/// the turn: a second tier would spend a second budget on the same loop. The
/// head is asked once more, with no tool callable, and writes the answer from
/// what the turn read (carnet#2138).
#[tokio::test]
async fn a_head_that_runs_out_of_iterations_stays_off_the_tail() {
    let head = ScriptedApi::new(
        "anthropic",
        vec![
            Step::CallsTool,
            Step::CallsTool,
            Step::CallsTool,
            Step::CallsTool,
            Step::Answers("Strava est connecté."),
        ],
    );
    let tail = ScriptedSdk::new();
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), sdk_tier(&tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );

    let turn = TurnContext::new().await;
    let (usage_lines, usage_guard) = capture_target(usage_log::TARGET);
    let (result, _) = turn.run(&chain).await;
    drop(usage_guard);

    assert_eq!(
        head.calls.load(Ordering::SeqCst),
        5,
        "the head spends the whole budget of 4, then writes the answer"
    );
    assert_eq!(
        head.calls_with_tools.load(Ordering::SeqCst),
        5,
        "the closing call declares the turn's tools, so the cached prefix holds"
    );
    assert_eq!(
        head.uncallable_calls.load(Ordering::SeqCst),
        1,
        "only the closing call forbids a tool"
    );
    assert_eq!(
        head.tool_results_seen.lock().unwrap().len(),
        4,
        "the closing call carries every result the turn read"
    );
    assert!(
        head.calls_seen.lock().unwrap().is_empty(),
        "the closing call goes as text: any tier may answer it, and a Copilot one would count \
         each call as one more message of its capped history"
    );
    // The cut-short reply is logged against the athlete with the cap that
    // cut it (carnet#1630).
    let lines = drain(&usage_lines);
    assert_eq!(lines.len(), 1, "one usage line per cut reply: {lines:?}");
    let line = &lines[0];
    assert_eq!(
        line.get("event").map(String::as_str),
        Some(usage_log::REPLY_CUT_SHORT),
        "the line is a cut-short reply: {line:?}"
    );
    assert_eq!(
        line.get("user_id").map(String::as_str),
        Some(turn.user.as_str()),
        "the line names the athlete whose turn was cut: {line:?}"
    );
    assert_eq!(
        line.get("limit_type").map(String::as_str),
        Some("max_tool_iterations"),
        "the line names the iteration cap: {line:?}"
    );
    assert_eq!(
        line.get("current").map(String::as_str),
        Some("4"),
        "the loop ran the whole budget of 4: {line:?}"
    );
    assert_eq!(
        line.get("limit").map(String::as_str),
        Some("4"),
        "the cap is the turn's budget of 4: {line:?}"
    );
    assert!(
        tail.conversed.lock().unwrap().is_empty(),
        "an exhausted budget is not a lost turn: the tail is never asked"
    );
    assert_eq!(
        tail.completes.load(Ordering::SeqCst),
        0,
        "the head served the closing call, so the chain never moved past it"
    );
    assert_eq!(
        result.content, "Strava est connecté.",
        "the closing call's answer is the turn's reply"
    );
    assert_eq!(
        result.finish_reason.as_deref(),
        Some("stop"),
        "the model wrote the reply, so its own finish reason stands"
    );
    assert_eq!(
        result.tool_calls_count, 4,
        "the closing call runs no tool of its own"
    );
    assert_eq!(
        result.usage.map(|usage| usage.total_tokens),
        Some(75),
        "the closing call's 15 tokens are counted with the loop's four calls"
    );
}

/// A closing call that is served but writes nothing leaves the turn cut short,
/// and the turn still reports the tokens that call billed.
#[tokio::test]
async fn a_closing_call_that_writes_nothing_is_still_counted() {
    let head = ScriptedApi::new(
        "anthropic",
        vec![
            Step::CallsTool,
            Step::CallsTool,
            Step::CallsTool,
            Step::CallsTool,
            Step::Answers(""),
        ],
    );
    let solo = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![api_tier(&head)], QuotaCooldowns::default()).unwrap(),
    );

    let (result, _) = run_turn(&solo).await;

    assert_eq!(result.content, "", "an empty closing reply is no answer");
    assert_eq!(
        result.finish_reason.as_deref(),
        Some("max_iterations"),
        "with no answer the turn reports the budget that cut it"
    );
    assert_eq!(
        result.usage.map(|usage| usage.total_tokens),
        Some(75),
        "the answerless closing call was billed, so its 15 tokens are counted"
    );
}

/// A provider that ignores `tool_choice: none` (Gemini, Cohere) can still call
/// a tool on the closing call: the words beside that call announce a check
/// nothing will run, so they are never delivered as the turn's answer.
#[tokio::test]
async fn a_closing_reply_that_calls_a_tool_is_no_answer() {
    let head = ScriptedApi::new(
        "gemini",
        vec![
            Step::CallsTool,
            Step::CallsTool,
            Step::CallsTool,
            Step::CallsTool,
            Step::AnnouncesTool("Je vérifie encore tes connexions."),
        ],
    );
    let solo = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![api_tier(&head)], QuotaCooldowns::default()).unwrap(),
    );

    let (result, _) = run_turn(&solo).await;

    assert_eq!(
        result.content, "",
        "words announcing a call are not the answer"
    );
    assert_eq!(
        result.finish_reason.as_deref(),
        Some("max_iterations"),
        "with no answer the turn reports the budget that cut it"
    );
    assert_eq!(
        result.tool_calls_count, 4,
        "the closing reply's call is never run"
    );
}

/// A closing call the provider refuses leaves the turn cut short and empty, as
/// it was before the call, and never fails it: the tools already ran.
#[tokio::test]
async fn a_closing_call_that_fails_leaves_the_turn_cut_short() {
    let head = ScriptedApi::new(
        "anthropic",
        vec![
            Step::CallsTool,
            Step::CallsTool,
            Step::CallsTool,
            Step::CallsTool,
            Step::Rejects,
        ],
    );
    let solo = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![api_tier(&head)], QuotaCooldowns::default()).unwrap(),
    );

    let (result, _) = run_turn(&solo).await;

    assert_eq!(
        head.uncallable_calls.load(Ordering::SeqCst),
        1,
        "the closing call is asked once and not retried"
    );
    assert_eq!(result.content, "", "a refused closing call wrote no answer");
    assert_eq!(
        result.finish_reason.as_deref(),
        Some("max_iterations"),
        "with no answer the turn reports the budget that cut it"
    );
    assert_eq!(
        result.tool_calls_count, 4,
        "the tools that ran stay recorded on the turn"
    );
}

/// The text-simulation loop closes the same way: a CLI model that stops asking
/// for tools on the closing call has its answer delivered.
#[tokio::test]
async fn a_cli_turn_that_runs_out_of_iterations_still_answers() {
    let cli = scripted_cli(4);

    let (result, _) = run_turn(&cli_chain(&cli)).await;

    assert_eq!(
        cli.calls.load(Ordering::SeqCst),
        5,
        "the CLI loop spends the whole budget of 4, then asks for the answer"
    );
    assert_eq!(
        result.content, CLI_ANSWER,
        "the closing call's answer is the turn's reply"
    );
    assert_eq!(
        result.finish_reason.as_deref(),
        Some("stop"),
        "the model wrote the reply, so its own finish reason stands"
    );
    assert_eq!(
        result.tool_calls_count, 4,
        "every tool the budget allowed ran"
    );
}

/// (e') The text-simulation loop a CLI provider runs has the same budget: a
/// model that keeps asking for tools until it runs out is cut short, and the
/// cut reply is logged against the athlete with the cap (carnet#1630).
#[tokio::test]
async fn a_cli_turn_that_runs_out_of_iterations_logs_the_cap() {
    let cli = scripted_cli(usize::MAX);
    let chain = cli_chain(&cli);
    assert!(
        !chain.capabilities().supports_function_calling()
            && !chain.capabilities().supports_sdk_tool_calling(),
        "fixture: the scripted tier routes the turn to the text-simulation loop"
    );

    let turn = TurnContext::new().await;
    let (usage_lines, usage_guard) = capture_target(usage_log::TARGET);
    let (result, _) = turn.run(&chain).await;
    drop(usage_guard);

    assert_eq!(
        result.finish_reason.as_deref(),
        Some("max_iterations"),
        "a closing call that still asks for a tool wrote no answer"
    );
    assert_eq!(
        cli.calls.load(Ordering::SeqCst),
        5,
        "the CLI loop asks once per iteration of the budget of 4, then once for the answer"
    );
    let lines = drain(&usage_lines);
    assert_eq!(lines.len(), 1, "one usage line per cut reply: {lines:?}");
    let line = &lines[0];
    assert_eq!(
        line.get("event").map(String::as_str),
        Some(usage_log::REPLY_CUT_SHORT),
        "the line is a cut-short reply: {line:?}"
    );
    assert_eq!(
        line.get("user_id").map(String::as_str),
        Some(turn.user.as_str()),
        "the line names the athlete whose turn was cut: {line:?}"
    );
    assert_eq!(
        line.get("limit_type").map(String::as_str),
        Some("max_tool_iterations"),
        "the line names the iteration cap: {line:?}"
    );
    assert_eq!(
        line.get("current").map(String::as_str),
        Some("4"),
        "the loop ran the whole budget of 4: {line:?}"
    );
    assert_eq!(
        line.get("limit").map(String::as_str),
        Some("4"),
        "the cap is the turn's budget of 4, under the CLI ceiling of 5: {line:?}"
    );
}

/// (f) A head error that is not a provider fault comes back as it is when the
/// head answers the probe: the request was refused as malformed, which no
/// other tier would answer. The second opinion costs that one probe.
#[tokio::test]
async fn a_head_error_that_is_not_a_provider_fault_stays_on_the_head() {
    let head = ScriptedApi::scripted(
        "anthropic",
        vec![Step::Rejects],
        Some(Step::Answers("pong")),
    );
    let tail = ScriptedSdk::new();
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), sdk_tier(&tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );
    let resources = create_test_server_resources()
        .await
        .expect("server resources");
    let executor =
        Arc::new(UniversalToolExecutor::new(resources).with_scopes(OAuthScope::self_grant()));
    let tools = Tool {
        function_declarations: Vec::new(),
    };
    let user = Uuid::new_v4().to_string();
    let params = ToolLoopParams {
        provider: &chain,
        executor,
        tools: &tools,
        model: chain.default_model(),
        user_id: &user,
        tenant_id: TenantId::from_uuid(Uuid::new_v4()),
        max_iterations: 2,
        call_recorder: None,
        tool_message_recorder: None,
        temperature: None,
        stream_sink: None,
        mcp_servers: turn_mcp_servers(),
    };
    let mut messages = vec![ChatMessage::user("bonjour")];
    let Err(err) = run_tool_loop(&params, &mut messages).await else {
        panic!("a refused request is not served by another tier");
    };

    assert_eq!(err.code, ErrorCode::InvalidInput, "{}", err.message);
    assert!(
        tail.conversed.lock().unwrap().is_empty(),
        "a caller-side refusal never reaches the tail"
    );
    assert_eq!(tail.completes.load(Ordering::SeqCst), 0);
    assert_eq!(
        head.calls.load(Ordering::SeqCst),
        2,
        "the turn, then the probe the head answered"
    );
    assert!(!chain.is_tier_benched("anthropic"));
}

/// (m) The 2026-11-20 outage on the API loop: an Anthropic head whose spent
/// credit reads as a rejected request, on every call. It cannot answer the
/// probe either, so it is benched, the Copilot tail serves the turn, and the
/// next turn does not ask it.
#[tokio::test]
async fn an_api_head_that_rejects_everything_is_benched_and_the_tail_serves() {
    let head = ScriptedApi::scripted("anthropic", Vec::new(), Some(Step::Rejects));
    let tail = ScriptedSdk::new();
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), sdk_tier(&tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );
    let turns = TurnContext::new().await;

    let (first, _) = turns.run(&chain).await;

    assert_eq!(first.content, TAIL_ANSWER, "the tail served the turn");
    assert_eq!(
        head.calls.load(Ordering::SeqCst),
        2,
        "the head is asked the turn, then the probe"
    );
    assert!(chain.is_tier_benched("anthropic"));

    let (second, _) = turns.run(&chain).await;

    assert_eq!(second.content, TAIL_ANSWER);
    assert_eq!(
        head.calls.load(Ordering::SeqCst),
        2,
        "a benched head is passed over on the next turn"
    );
    assert_eq!(tail.conversed.lock().unwrap().len(), 2);
}

/// (m) The same on the headless loop: a Copilot head that rejects every turn
/// and cannot answer the probe hands the turn to the API tier behind it.
#[tokio::test]
async fn a_headless_head_that_rejects_everything_is_benched_and_the_tail_serves() {
    let head = ScriptedSdk::rejecting("copilot_sdk");
    let tail = ScriptedApi::scripted(
        "anthropic",
        Vec::new(),
        Some(Step::Answers("Réponse du second palier.")),
    );
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![sdk_tier(&head), api_tier(&tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );
    let turns = TurnContext::new().await;

    let (first, _) = turns.run(&chain).await;

    assert_eq!(first.content, "Réponse du second palier.");
    assert!(chain.is_tier_benched("copilot_sdk"));
    assert_eq!(head.conversed.lock().unwrap().len(), 1);

    let (second, _) = turns.run(&chain).await;

    assert_eq!(second.content, "Réponse du second palier.");
    assert_eq!(
        head.conversed.lock().unwrap().len(),
        1,
        "a benched head is passed over on the next turn"
    );
}

/// (g) Through the chat pipeline: an Anthropic head opens the turn's MCP tool
/// session for the Copilot tier behind it.
///
/// Tests (a)-(c) hand `run_tool_loop` its MCP servers; in production the only
/// thing that opens them is the pipeline's tool dispatch. Asked of the head
/// alone, a function-calling head would answer no, the turn would carry no
/// servers, and the Copilot tier the turn fell to would answer with no tools
/// behind it.
#[tokio::test]
#[serial]
async fn the_pipeline_opens_the_tool_session_for_a_copilot_tier_behind_an_api_head() {
    let head = ScriptedApi::spent("anthropic");
    let tail = ScriptedSdk::new();
    let chain = Arc::new(ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), sdk_tier(&tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    ));
    let resources = create_test_server_resources_with_real_chat_provider(Arc::clone(&chain))
        .await
        .expect("server resources");
    let (user_id, _user, tenant_id) = create_test_user_with_plan(
        &resources.agent.database,
        "anthropic-head-bridge@test.com",
        "professional",
    )
    .await
    .expect("test user");
    // The bridge is armed by the Copilot tool-calling toggle, read once when
    // the pipeline context is built — as a deployed Copilot tier has it.
    let ctx = {
        let _armed = EnvGuard::set("COPILOT_SDK_MCP_TOOL_CALLING", "true");
        resources.chat_pipeline_context()
    };
    let conversation_id = resources
        .common
        .repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant_id,
            "Connexions",
            "claude-haiku-5-5",
            None,
            None,
        )
        .await
        .expect("conversation")
        .id;

    pierre_chat_pipeline::execute(
        &ctx,
        TurnRequest {
            origin: TurnOrigin::Athlete,
            input_source: InputSource::Typed,
            conversation_id,
            user_id,
            conversation_tenant_id: tenant_id,
            tool_tenant_id: tenant_id,
            content: "suis-je connecté à Strava ?".to_owned(),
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
    .expect("the turn is served by the Copilot tier");

    assert!(
        head.calls_with_tools.load(Ordering::SeqCst) >= 1,
        "premise: the turn was routed to the Anthropic head's API loop"
    );
    let conversed = tail.conversed.lock().unwrap();
    let first = conversed
        .first()
        .expect("the spent head handed the turn to the Copilot tier's headless loop");
    assert_eq!(
        first
            .mcp_servers
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec![PLATFORM_MCP_SERVER_NAME],
        "the Copilot tier was handed the turn's MCP server, so it can call the tools"
    );
}

/// Sets one environment variable and restores what it was on drop.
struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = env::var(key).ok();
        env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => env::set_var(self.key, value),
            None => env::remove_var(self.key),
        }
    }
}

/// The window the cooldown tests run under: long enough that a scripted turn
/// fits inside it many times over, short enough to wait out.
const TEST_COOLDOWN: Duration = Duration::from_secs(2);

/// Wait until `tier`'s window in `book` has run out.
async fn wait_out(book: &QuotaCooldowns, tier: &str) {
    let left = book.remaining(tier).expect("the tier is cooling");
    sleep(left + Duration::from_millis(50)).await;
    assert!(!book.is_cooling(tier), "the window is over");
}

/// (h) An API head refused on quota is not asked again while its cooldown
/// runs: the next turn on the same chain goes straight to the tail, and once
/// the window is over the head is asked again.
#[tokio::test]
async fn an_api_head_refused_on_quota_is_skipped_until_its_cooldown_ends() {
    let head = ScriptedApi::new(
        "anthropic",
        vec![Step::TooFast, Step::Answers("Le quota est revenu.")],
    );
    let tail = ScriptedSdk::new();
    let book = QuotaCooldowns::new(TEST_COOLDOWN);
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![api_tier(&head), sdk_tier(&tail)], book.clone()).unwrap(),
    );
    let turns = TurnContext::new().await;

    let (first, _) = turns.run(&chain).await;
    assert_eq!(head.calls.load(Ordering::SeqCst), 1, "turn 1 asks the head");
    assert_eq!(first.content, TAIL_ANSWER, "turn 1 is served by the tail");
    assert!(
        book.is_cooling("anthropic"),
        "the head's 429 started its cooldown in the chain's book"
    );

    let (second, _) = turns.run(&chain).await;
    assert_eq!(
        head.calls.load(Ordering::SeqCst),
        1,
        "turn 2 must not ask a head inside its quota cooldown"
    );
    assert_eq!(second.content, TAIL_ANSWER, "turn 2 is served by the tail");
    assert_eq!(tail.conversed.lock().unwrap().len(), 2);

    wait_out(&book, "anthropic").await;
    let (third, _) = turns.run(&chain).await;
    assert_eq!(
        head.calls.load(Ordering::SeqCst),
        2,
        "after the window the head is asked again"
    );
    assert_eq!(third.content, "Le quota est revenu.");
    assert_eq!(
        tail.conversed.lock().unwrap().len(),
        2,
        "the recovered head served turn 3 itself"
    );
}

/// (h) An API head whose credit is spent is passed over for longer than the
/// book's own window: asking it again that soon would only repeat the refusal.
#[tokio::test]
async fn an_api_head_out_of_credit_outlasts_the_books_own_window() {
    let head = ScriptedApi::new("anthropic", vec![Step::CreditSpent]);
    let tail = ScriptedSdk::new();
    let book = QuotaCooldowns::new(TEST_COOLDOWN);
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![api_tier(&head), sdk_tier(&tail)], book.clone()).unwrap(),
    );

    let (served, _) = TurnContext::new().await.run(&chain).await;

    assert_eq!(served.content, TAIL_ANSWER, "the tail serves the turn");
    let left = book.remaining("anthropic").expect("the head is cooling");
    assert!(
        left > TEST_COOLDOWN,
        "an empty account is asked again within the hour, not in {left:?}"
    );
}

/// (i) The same for a Copilot head on the headless loop: a quota refusal
/// starts its cooldown, the next turn goes to the tail without conversing
/// with it, and after the window it is asked again.
#[tokio::test]
async fn a_headless_head_refused_on_quota_is_skipped_until_its_cooldown_ends() {
    let head = ScriptedSdk::refusing("copilot_sdk", 1);
    let tail = ScriptedApi::scripted(
        "anthropic",
        Vec::new(),
        Some(Step::Answers("Réponse du second palier.")),
    );
    let book = QuotaCooldowns::new(TEST_COOLDOWN);
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![sdk_tier(&head), api_tier(&tail)], book.clone()).unwrap(),
    );
    assert!(
        chain.capabilities().supports_sdk_tool_calling(),
        "the Copilot head routes the turn to the headless loop"
    );
    let turns = TurnContext::new().await;

    let (first, _) = turns.run(&chain).await;
    assert_eq!(
        head.conversed.lock().unwrap().len(),
        1,
        "turn 1 asks the head"
    );
    assert_eq!(first.content, "Réponse du second palier.");
    assert!(
        book.is_cooling("copilot_sdk"),
        "the head's quota refusal started its cooldown in the chain's book"
    );

    let (second, _) = turns.run(&chain).await;
    assert_eq!(
        head.conversed.lock().unwrap().len(),
        1,
        "turn 2 must not converse with a head inside its quota cooldown"
    );
    assert_eq!(second.content, "Réponse du second palier.");
    assert_eq!(tail.calls.load(Ordering::SeqCst), 2);

    wait_out(&book, "copilot_sdk").await;
    let (third, _) = turns.run(&chain).await;
    assert_eq!(
        head.conversed.lock().unwrap().len(),
        2,
        "after the window the head is asked again"
    );
    assert_eq!(
        third.content, TAIL_ANSWER,
        "the recovered head served turn 3"
    );
    assert_eq!(tail.calls.load(Ordering::SeqCst), 2);
}

/// (j) An API head that faults for a reason other than quota hands the turn
/// to the tail but starts no cooldown: the next turn asks it again.
#[tokio::test]
async fn an_api_head_fault_that_is_not_quota_starts_no_cooldown() {
    let head = ScriptedApi::new(
        "anthropic",
        vec![Step::Unavailable, Step::Answers("Le service est revenu.")],
    );
    let tail = ScriptedSdk::new();
    let book = QuotaCooldowns::new(TEST_COOLDOWN);
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![api_tier(&head), sdk_tier(&tail)], book.clone()).unwrap(),
    );
    let turns = TurnContext::new().await;

    let (first, _) = turns.run(&chain).await;
    assert_eq!(head.calls.load(Ordering::SeqCst), 1, "turn 1 asks the head");
    assert_eq!(first.content, TAIL_ANSWER, "turn 1 is served by the tail");
    assert!(
        !book.is_cooling("anthropic"),
        "a 503 is the provider's fault but not a quota refusal: no cooldown"
    );

    let (second, _) = turns.run(&chain).await;
    assert_eq!(
        head.calls.load(Ordering::SeqCst),
        2,
        "turn 2 asks the head again, since no window was started"
    );
    assert_eq!(second.content, "Le service est revenu.");
    assert_eq!(
        tail.conversed.lock().unwrap().len(),
        1,
        "the head served turn 2 itself"
    );
}

/// (k) The same for a Copilot head on the headless loop: a runtime fault
/// that is not a quota refusal falls to the tail and starts no cooldown.
#[tokio::test]
async fn a_headless_head_fault_that_is_not_quota_starts_no_cooldown() {
    let head = ScriptedSdk::faulting("copilot_sdk", 1);
    let tail = ScriptedApi::scripted(
        "anthropic",
        Vec::new(),
        Some(Step::Answers("Réponse du second palier.")),
    );
    let book = QuotaCooldowns::new(TEST_COOLDOWN);
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(vec![sdk_tier(&head), api_tier(&tail)], book.clone()).unwrap(),
    );
    let turns = TurnContext::new().await;

    let (first, _) = turns.run(&chain).await;
    assert_eq!(
        head.conversed.lock().unwrap().len(),
        1,
        "turn 1 asks the head"
    );
    assert_eq!(first.content, "Réponse du second palier.");
    assert!(
        !book.is_cooling("copilot_sdk"),
        "a runtime fault is the provider's fault but not a quota refusal: no cooldown"
    );

    let (second, _) = turns.run(&chain).await;
    assert_eq!(
        head.conversed.lock().unwrap().len(),
        2,
        "turn 2 converses with the head again, since no window was started"
    );
    assert_eq!(second.content, TAIL_ANSWER, "the head served turn 2 itself");
    assert_eq!(tail.calls.load(Ordering::SeqCst), 1);
}

/// A Copilot-SDK-shaped tier that asks for its tool with a text `<tool_call>`
/// block and no native call.
///
/// What `copilot_sdk` did on nearly every data question in the live incident
/// lane (carnet#1032): the block was stripped to nothing, the identical retry
/// asked the same way, and the turn fell through to the next tier. `complete()`
/// answers from the tool result once one is in the conversation, and asks again
/// until then.
struct TextCallingSdk {
    conversed: AtomicUsize,
    completes: Mutex<Vec<ChatRequest>>,
    models: Vec<String>,
}

const TEXT_TOOL_CALL: &str =
    "<tool_call>\n{\"name\": \"get_connection_status\", \"arguments\": {}}\n</tool_call>";

impl TextCallingSdk {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            conversed: AtomicUsize::new(0),
            completes: Mutex::new(Vec::new()),
            models: vec!["claude-sonnet-5.5".to_owned()],
        })
    }
}

#[async_trait]
impl EmbacleLlmProvider for TextCallingSdk {
    fn name(&self) -> &'static str {
        "copilot_sdk"
    }

    fn display_name(&self) -> &'static str {
        "Copilot SDK (text tool calls)"
    }

    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::STREAMING
            | LlmCapabilities::SYSTEM_MESSAGES
            | LlmCapabilities::SDK_TOOL_CALLING
    }

    fn default_model(&self) -> &str {
        &self.models[0]
    }

    fn available_models(&self) -> &[String] {
        &self.models
    }

    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, RunnerError> {
        let answered = request.messages.iter().any(|m| {
            m.content
                .contains("<tool_result name=\"get_connection_status\">")
        });
        self.completes.lock().unwrap().push(request.clone());
        Ok(ChatResponse {
            replay_blocks: None,
            content: if answered {
                TAIL_ANSWER
            } else {
                TEXT_TOOL_CALL
            }
            .to_owned(),
            model: self.models[0].clone(),
            usage: None,
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, RunnerError> {
        Err(RunnerError::internal("not asked in this test"))
    }

    async fn health_check(&self) -> Result<bool, RunnerError> {
        Ok(true)
    }
}

#[async_trait]
impl HeadlessTurnProvider for TextCallingSdk {
    async fn converse(&self, _request: &ChatRequest) -> Result<HeadlessToolResponse, RunnerError> {
        self.conversed.fetch_add(1, Ordering::SeqCst);
        Ok(HeadlessToolResponse {
            content: TEXT_TOOL_CALL.to_owned(),
            model: self.models[0].clone(),
            tool_calls: Vec::new(),
            usage: None,
            finish_reason: Some("stop".to_owned()),
        })
    }

    async fn converse_stream(
        &self,
        _request: &ChatRequest,
    ) -> Result<HeadlessEventStream, RunnerError> {
        Err(RunnerError::internal("the test turn does not stream"))
    }
}

/// A Copilot SDK turn that asks for a tool as a text `<tool_call>` block runs
/// that tool and answers from its result, on the same tier.
#[tokio::test]
async fn a_text_tool_call_from_the_copilot_sdk_runs_the_tool_instead_of_falling_through() {
    let sdk = TextCallingSdk::new();
    let turn_provider: Arc<dyn HeadlessTurnProvider> = Arc::<TextCallingSdk>::clone(&sdk);
    let chain = ChatProvider::Embacle(EmbacleProvider::from_turn_provider(
        turn_provider,
        "GitHub Copilot (SDK)",
    ));

    let (result, messages) = run_turn(&chain).await;

    assert_eq!(
        result.content, TAIL_ANSWER,
        "the turn is answered from the tool's result, not stripped to empty"
    );
    assert!(
        messages.iter().any(|m| m
            .content
            .contains("<tool_result name=\"get_connection_status\">")),
        "the tool's result lands in the turn's own messages, where the claim checks read \
         their evidence; on a copy it was lost (carnet#1038)"
    );
    assert!(
        result.tools_called.iter().any(|t| t == ROUND_TRIP_TOOL),
        "the text block ran {ROUND_TRIP_TOOL} through the executor: {:?}",
        result.tools_called
    );
    assert_eq!(
        sdk.conversed.load(Ordering::SeqCst),
        1,
        "no identical retry"
    );
    let completes = sdk.completes.lock().unwrap();
    assert_eq!(
        completes.len(),
        1,
        "the reply's own blocks ran: the model is asked once more, with their results, and never re-asked for the call it already made"
    );
    assert!(
        completes
            .last()
            .is_some_and(|req| req.messages.iter().any(|m| m
                .content
                .contains("<tool_result name=\"get_connection_status\">"))),
        "the final ask carries the tool's result"
    );
}

/// The tools an Opus head was sent, the round-trip tool deferred beside a
/// loaded one, as the dispatch stage defers them.
fn deferred_tools(ctx: &TurnContext) -> Tool {
    let mut tools = ctx.tools.clone();
    tools.function_declarations.push(FunctionDeclaration::new(
        "get_activities".to_owned(),
        "Recent activities".to_owned(),
        Some(json!({ "type": "object", "properties": {} })),
    ));
    chat_catalogue::defer_beyond_core(&mut tools);
    assert!(
        tools
            .function_declarations
            .iter()
            .any(|decl| decl.defer_loading),
        "premise: the round-trip tool is outside the core and deferred"
    );
    tools
}

/// (l) Haiku answered rare-tool turns without loading the tool when sent
/// deferred tools, so a Haiku tier behind an Opus head is handed every tool
/// loaded, while an Opus tier keeps the deferral the head was sent.
#[tokio::test]
async fn a_tier_whose_model_does_not_defer_gets_every_tool_loaded() {
    let head = ScriptedApi::scripted_on(
        "anthropic",
        vec![Step::CreditSpent],
        None,
        "claude-opus-5-5",
    );
    let haiku = ScriptedApi::scripted_on(
        "anthropic#2",
        vec![Step::CallsTool, Step::Answers("Strava est connecté.")],
        None,
        "claude-haiku-5-5",
    );
    let chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&head), api_tier(&haiku)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );
    let ctx = TurnContext::new().await;
    let tools = deferred_tools(&ctx);

    let (result, _) = ctx.run_with(&chain, &tools).await;

    assert_eq!(
        *head.deferred_seen.lock().unwrap(),
        [true],
        "the Opus head is sent the deferred tools"
    );
    assert_eq!(
        *haiku.deferred_seen.lock().unwrap(),
        [false, false],
        "the Haiku tier is sent every tool loaded on every round"
    );
    assert_eq!(
        result.tools_called,
        vec![ROUND_TRIP_TOOL.to_owned()],
        "the Haiku tier runs the tool it was handed loaded"
    );

    let opus_head = ScriptedApi::scripted_on(
        "anthropic",
        vec![Step::CreditSpent],
        None,
        "claude-opus-5-5",
    );
    let opus_tail = ScriptedApi::scripted_on(
        "anthropic#2",
        vec![Step::Answers("Strava est connecté.")],
        None,
        "claude-opus-5-5",
    );
    let opus_chain = ChatProvider::Embacle(
        EmbacleProvider::chain(
            vec![api_tier(&opus_head), api_tier(&opus_tail)],
            QuotaCooldowns::default(),
        )
        .unwrap(),
    );

    ctx.run_with(&opus_chain, &tools).await;

    assert_eq!(
        *opus_tail.deferred_seen.lock().unwrap(),
        [true],
        "an Opus tier keeps the deferral"
    );
}
