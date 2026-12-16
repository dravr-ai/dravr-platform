// ABOUTME: What a tool loop takes in and what it hands back — params, result, and the tally
// ABOUTME: that turns a loop's running accounting into one of the result's five exit shapes

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Inputs and outputs of a tool loop.
//!
//! Every loop strategy in [`crate::tool_execution`] reads the same
//! [`ToolLoopParams`] and returns the same [`ToolLoopResult`], and the chat
//! pipeline reads that result without knowing which strategy produced it.
//!
//! `ToolLoopTally` is the running half of that contract: the activity list,
//! reconnect offer, tool count and tool names a loop accumulates as it runs.
//! Each of its constructors stamps one exit shape — an auth trip, a Guardian
//! block, an answer, or an exhausted iteration budget
//! — onto that accounting, so the four shapes are written once instead of once
//! per loop.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use pierre_llm::call_record::LlmCallRecorder;
use pierre_llm::{
    ChatProvider, ChatResponse, ChatResponseWithTools, McpServerConfig, TokenUsage, Tool,
};
use pierre_services::chat_stream::TurnEventSink;

use pierre_core::errors::AppError;
use pierre_core::llm::is_llm_provider_fault;
use pierre_core::models::{CarriedRead, TenantId, GUARDIAN_DENIED_FINISH_REASON};

use crate::consent_offers::ConsentOffers;
use crate::envelope_notices::{merge_notice_days, NoticeDay};
use crate::protocol::UniversalExecutor;
use crate::registry::ToolRegistry;
use crate::tool_loop_telemetry::{accumulate_optional, tool_search_counts};

/// One round of tool dispatch as the in-memory loop sees it.
///
/// Carries an optional preamble of assistant text that accompanied the tool
/// request, plus the formatted tool result text. Persisting both lets a
/// follow-up turn replay the same [`pierre_llm::ChatMessage`] sequence the in-memory
/// loop produced and gives the model the same evidence base when answering
/// grounded follow-ups.
#[derive(Debug, Clone)]
pub struct ToolRoundRecord {
    /// Assistant text emitted alongside the tool call. Empty when the
    /// model returned only a tool call (no preamble). The replay path
    /// inserts this as `ChatMessage::assistant(content)`.
    pub assistant_text: String,
    /// Formatted tool result the loop pushes back to the model
    /// (e.g. `"[Tool Result for get_activities]: ..."`), but for the
    /// calls in [`Self::refused_result_text`]. Empty when every call was.
    pub tool_result_text: String,
    /// The formatted results of the round's calls the conversation's state
    /// refused (carnet#2041): kept in a row of their own, stamped so no
    /// later turn replays a refusal true only of this one. Both rows carry
    /// the round's reads. Empty when none was refused.
    pub refused_result_text: String,
    /// The member reads the round's calls made, each with how it was made
    /// (carnet#1174, carnet#1511 call 19): what its rows carry.
    pub members_read: BTreeSet<CarriedRead>,
}

/// Sink that receives one [`ToolRoundRecord`] per tool dispatch round.
///
/// Implementations persist the round so subsequent turns rebuild the same
/// `Vec<ChatMessage>` that the in-memory loop produced. Without this, the
/// next turn sees only the final assistant text and the model — having no
/// trace of the tool result it consumed — defaults to refusing grounded
/// follow-ups ("I don't have access to your Strava data").
///
/// The loop awaits each round's record before it runs the next one, so the
/// rows are written inside the turn's request rather than after it answers,
/// where a Cloud Run instance with `cpu_idle` has no CPU for them and may be
/// reaped (carnet#1352).
#[async_trait]
pub trait ToolMessageRecorder: Send + Sync {
    /// Record a completed tool dispatch round.
    async fn record(&self, record: ToolRoundRecord);
}

/// Parameters for the multi-turn tool execution loop
pub struct ToolLoopParams<'a> {
    /// LLM provider to use for completions
    pub provider: &'a ChatProvider,
    /// MCP executor for running tool calls (Arc for sharing with SDK tool handler closures)
    pub executor: Arc<UniversalExecutor>,
    /// Tool definitions available for function calling
    pub tools: &'a Tool,
    /// Model identifier for the LLM request
    pub model: &'a str,
    /// User ID for tool execution context
    pub user_id: &'a str,
    /// Tenant ID for multi-tenant isolation
    pub tenant_id: TenantId,
    /// Maximum number of tool-calling iterations before forcing a response
    pub max_iterations: usize,
    /// Optional per-LLM-call sink. When set, each provider call inside
    /// the loop produces a [`pierre_llm::call_record::LlmCallRecord`] that the sink persists.
    /// When absent, the loop still accumulates cumulative usage for
    /// the returned [`ToolLoopResult`] without recording individual calls.
    pub call_recorder: Option<Arc<dyn LlmCallRecorder>>,
    /// Optional sink that persists each tool dispatch round (assistant
    /// preamble + formatted tool result) so follow-up turns can replay
    /// the grounded evidence the model already saw. Absent in callers
    /// that have no conversation to attach the rows to (e.g. one-shot
    /// non-conversational tool runs).
    pub tool_message_recorder: Option<Arc<dyn ToolMessageRecorder>>,
    /// Optional per-agent LLM sampling temperature. When `Some`, applied
    /// to every `ChatRequest` in the loop via `with_temperature`. When
    /// `None`, the provider/server default is used.
    pub temperature: Option<f32>,
    /// The turn's event sink, present exactly when the surface reads frames as
    /// they arrive (the in-app SSE body, the only place a sink is installed)
    /// and absent on a surface that takes the reply whole (a messaging
    /// webhook). Every loop reports each tool it runs through it as started /
    /// completed / failed / not run, whatever the provider; whether reply text
    /// streams through it too is [`Self::streams_text`]'s answer. The sink is a
    /// [`pierre_services::chat_stream::TurnEventSink`] — see that type for the
    /// event shape.
    pub stream_sink: Option<TurnEventSink>,
    /// MCP servers exposed to an ACP-managed provider (Copilot Headless) so
    /// the model can call Dravr tools natively over the Agent Client Protocol
    /// instead of text-based `<tool_call>` simulation. Only the headless tool
    /// loop forwards these into the ACP `session/new`; other loops ignore
    /// them. Empty for providers without SDK tool calling.
    pub mcp_servers: Vec<McpServerConfig>,
}

impl ToolLoopParams<'_> {
    /// Whether this loop puts reply text on [`Self::stream_sink`] as the model
    /// produces it: the one rule for "does this athlete watch the reply
    /// appear", asked of the head's loop for the turn and of each tail's loop
    /// when the turn falls back to it.
    ///
    /// True only where both halves meet: a sink, which is there exactly when
    /// the surface reads frames, and a provider whose tool loop emits deltas
    /// (`ChatProvider::streams_tool_loop_text`): SDK tool calling (the headless
    /// loop then calls `converse_stream()` rather than `converse()`), or an API
    /// head that streams a tool-calling turn. False leaves the sink carrying
    /// tool progress alone, and the reply arrives whole in the terminal frame.
    #[must_use]
    pub fn streams_text(&self) -> bool {
        self.stream_sink.is_some() && self.provider.streams_tool_loop_text()
    }
}

impl fmt::Debug for ToolLoopParams<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolLoopParams")
            .field("provider", &self.provider)
            .field("executor", &self.executor)
            .field("tools", &self.tools)
            .field("model", &self.model)
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .field("max_iterations", &self.max_iterations)
            .field("temperature", &self.temperature)
            .field("stream_sink", &self.stream_sink)
            .field("streams_text", &self.streams_text())
            // Names only: each server's transport carries its bearer header.
            .field(
                "mcp_servers",
                &self
                    .mcp_servers
                    .iter()
                    .map(|server| server.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// A tool blocked by the runtime Guardian.
///
/// Surfaced out of the tool loop as an out-of-band signal (parallel to
/// `pending_provider_auth_required`) so the chat pipeline can render a
/// deterministic, localized "blocked for safety" reply instead of feeding the
/// raw in-band denial back to the LLM and letting it paraphrase a refusal.
/// The chokepoint raises one whenever the Guardian denies a call.
#[derive(Debug, Clone)]
pub struct GuardianDenial {
    /// Name of the tool the Guardian blocked.
    pub tool_name: String,
    /// Machine-readable denial reason (`DenyReason::as_str`), e.g.
    /// `budget_exceeded`, `turn_blocked`. Used for structured logging — never
    /// shown verbatim to the user.
    pub reason: String,
    /// Registry names of the consequential calls that succeeded before the
    /// block, in order, repeats kept. The reply has to say these went through.
    pub committed: Vec<String>,
    /// Registry names of the consequential calls abandoned while running, in
    /// order, repeats kept. The reply has to say these may have gone through.
    pub unconfirmed: Vec<String>,
}

/// One tool search a provider ran for the agent, counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSearchCount {
    /// The most tools the search could return: the limit the model asked
    /// for, else the provider's default.
    pub limit: u64,
    /// How many tools it returned.
    pub found: usize,
    /// The search failed (a malformed pattern) and returned nothing.
    pub failed: bool,
}

impl ToolSearchCount {
    /// Whether the search returned as many tools as it could, so tools past
    /// its limit that matched too were never shown.
    fn came_back_full(self) -> bool {
        u64::try_from(self.found).unwrap_or(u64::MAX) >= self.limit
    }
}

/// What the agent that answered a tool loop was shown of the tools it was
/// offered (carnet#2041).
///
/// A deferred tool reaches the model only once a tool search finds it, so an
/// agent that answers it has no tool for a request may never have seen the
/// one it needed. Only the API loop sends deferred tools, and only the
/// Anthropic API searches; every other loop reports its tools all loaded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolDiscovery {
    /// Some of the loop's tools went out deferred.
    pub deferred: bool,
    /// The tool searches of the calls the loop kept, in order.
    pub searches: Vec<ToolSearchCount>,
}

impl ToolDiscovery {
    /// Whether the agent may have answered without seeing every tool it was
    /// offered: some went out deferred, and either no search of its completed
    /// or one came back full. On 2026-12-07 one broad search returned 20 read
    /// tools, its limit, and the agent said it had no tool for a write it had.
    #[must_use]
    pub fn left_tools_unseen(&self) -> bool {
        self.deferred
            && (self.searches.iter().all(|search| search.failed)
                || self.searches.iter().any(|search| search.came_back_full()))
    }

    /// Fold in one call the loop kept: whether `tools` it was sent deferred
    /// any, and the searches its `response` ran.
    pub(crate) fn note_call(&mut self, tools: &Tool, response: &ChatResponseWithTools) {
        self.deferred = tools
            .function_declarations
            .iter()
            .any(|decl| decl.defer_loading);
        self.searches.extend(tool_search_counts(response));
    }
}

/// Result of running the multi-turn tool execution loop
#[derive(Debug, Default)]
pub struct ToolLoopResult {
    /// Final text content from LLM
    pub content: String,
    /// Token usage statistics if available
    pub usage: Option<TokenUsage>,
    /// The part of [`Self::usage`] spent on a call the platform decided to
    /// make on its own, such as capability recovery's re-ask of a refusal
    /// (carnet#2083).
    ///
    /// Still inside `usage`, so telemetry and the turn's cost rows keep the
    /// spend; the turn leaves it out of the tokens it charges the athlete's
    /// quota, since nobody asked for that call.
    pub quota_exempt_usage: Option<TokenUsage>,
    /// Finish reason if available
    pub finish_reason: Option<String>,
    /// Activity list from `get_activities` tool (to prepend to response)
    pub activity_list: Option<String>,
    /// Total tool calls executed across all iterations
    pub tool_calls_count: u32,
    /// Names of every MCP tool invoked during the loop, in call order.
    /// Persisted alongside the LLM usage row so per-turn observability
    /// can answer "which tools ran for this turn".
    pub tools_called: Vec<String>,
    /// Whether a call of a tool that writes or is irreversible reached the
    /// Guardian's gate under this turn's key, whatever became of it.
    ///
    /// [`Self::tools_called`] cannot say this: the API and text loops list only
    /// the calls that succeeded, and a headless leg re-run on the chain's tail
    /// loses its list altogether. The dispatch chokepoint sees them all, on every
    /// transport.
    pub write_attempted: bool,
    /// Provider slug that triggered an `AppError::ProviderAuthRequired`
    /// during a tool dispatch in this loop. The chat pipeline detects this
    /// and short-circuits the turn with a deterministic re-auth reply
    /// (containing a minted hosted-login URL) instead of letting the LLM
    /// rephrase a generic refusal.
    pub pending_provider_auth_required: Option<String>,
    /// Backend key of a provider the athlete must reconnect on a turn that was
    /// ANSWERED anyway — `get_activities` read the window from the athlete's
    /// healthy connections while this one's token was dead.
    ///
    /// The soft twin of `pending_provider_auth_required`: that one means the ask
    /// went unanswered and the reply becomes the reconnect message, this one
    /// means the reply is the model's own and the reconnect offer joins it. The
    /// chat pipeline's auth-recovery stage reads the hard signal first, so a turn
    /// carrying both blanks: it did not answer what the athlete asked, and the
    /// provider that blanked it is the one to offer.
    pub served_without_provider: Option<String>,
    /// Whether an activity window this turn read was incomplete (its
    /// `coverage.complete` false): a count or total the reply states from it
    /// is not a fact, and capability recovery re-asks a reply that states one.
    pub window_incomplete: bool,
    /// The sessions this turn's plan saves, publishes and prescriptions
    /// reported, in the order written: those found outside their family's
    /// evidence envelope, and the plan days stored clean, which show nothing.
    /// A session written twice keeps its latest report. The chat pipeline
    /// renders the findings itself under the reply (carnet#1495).
    pub envelope_days: Vec<NoticeDay>,
    /// The AI consents this turn's reads held data back for, whose switch
    /// the reply carries on a surface that draws one (carnet#1968): each
    /// consent once, with every relay any read named.
    pub ai_consent: ConsentOffers,
    /// The first tool the runtime Guardian blocked this turn (`enforce` mode).
    /// The chat pipeline detects this and short-circuits with a localized reply
    /// saying what went through before the block. `None` when nothing was denied.
    pub guardian_denied: Option<GuardianDenial>,
    /// Set by the capability-recovery stage when the delivered reply carries a
    /// data-access claim the platform could not stand behind — either an
    /// unrefuted "I can't reach your data" or the reconnect message that
    /// replaced it. The turn then persists with
    /// `UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON` so the row never re-enters a
    /// later prompt: connection state is re-derived every turn, and replaying a
    /// moment-in-time failure is what turned one 2026-07-24 apology into an
    /// identical one 18 days later.
    pub capability_claim_unverified: bool,
    /// What the serving provider reported ignoring across the loop's LLM
    /// calls — a temperature it has no knob for, tools it simulated in text,
    /// an image it could not see. Deduplicated, in first-seen order: a loop
    /// re-sends the same request shape every iteration.
    pub provider_warnings: Vec<String>,
    /// What the agent that answered was shown of the tools it was offered:
    /// capability recovery re-asks a "no tool" answer given before it saw
    /// them all.
    pub tool_discovery: ToolDiscovery,
}

/// The accounting a tool loop carries from iteration to iteration.
///
/// Every exit a loop can take reports the same four things — the activity list
/// it captured, the provider a window was served without, how many tool calls
/// ran and which tools they were. Holding them together lets each exit name
/// only what distinguishes it.
#[derive(Debug, Default)]
pub(crate) struct ToolLoopTally {
    /// Activity list captured from a `get_activities` result this turn.
    pub activity_list: Option<String>,
    /// Total tool calls dispatched across every iteration so far.
    pub tool_calls_count: u32,
    /// Names of the tools that actually ran, in call order.
    pub tools_called: Vec<String>,
    /// Backend key of a provider a window was served without.
    pub served_without_provider: Option<String>,
    /// Whether a window read this turn was incomplete.
    pub window_incomplete: bool,
    /// Sessions this turn's writes reported, plan days stored clean included.
    pub envelope_days: Vec<NoticeDay>,
    /// The AI consents the turn's reads offered as switches so far.
    pub ai_consent: ConsentOffers,
    /// Provider warnings seen so far, deduplicated in first-seen order.
    pub provider_warnings: Vec<String>,
    /// What the calls kept so far were shown of the loop's tools.
    pub tool_discovery: ToolDiscovery,
}

impl ToolLoopTally {
    /// Fold one LLM call's provider warnings into the loop's list.
    pub(crate) fn note_provider_warnings(&mut self, warnings: Option<&[String]>) {
        for warning in warnings.unwrap_or_default() {
            if !self.provider_warnings.contains(warning) {
                self.provider_warnings.push(warning.clone());
            }
        }
    }

    /// Exit carrying a provider the athlete must re-authorize before the ask
    /// can be answered.
    pub(crate) fn provider_auth_required(
        self,
        usage: Option<TokenUsage>,
        provider: String,
    ) -> ToolLoopResult {
        ToolLoopResult {
            content: String::new(),
            usage,
            quota_exempt_usage: None,
            finish_reason: Some("provider_auth_required".to_owned()),
            activity_list: self.activity_list,
            tool_calls_count: self.tool_calls_count,
            tools_called: self.tools_called,
            write_attempted: false,
            pending_provider_auth_required: Some(provider),
            served_without_provider: self.served_without_provider,
            window_incomplete: self.window_incomplete,
            envelope_days: self.envelope_days,
            ai_consent: self.ai_consent,
            guardian_denied: None,
            capability_claim_unverified: false,
            provider_warnings: self.provider_warnings,
            tool_discovery: self.tool_discovery,
        }
    }

    /// Exit carrying the Guardian block that stopped the turn.
    pub(crate) fn guardian_denied(
        self,
        usage: Option<TokenUsage>,
        denial: GuardianDenial,
    ) -> ToolLoopResult {
        ToolLoopResult {
            content: String::new(),
            usage,
            quota_exempt_usage: None,
            finish_reason: Some(GUARDIAN_DENIED_FINISH_REASON.to_owned()),
            activity_list: self.activity_list,
            tool_calls_count: self.tool_calls_count,
            tools_called: self.tools_called,
            write_attempted: false,
            pending_provider_auth_required: None,
            served_without_provider: self.served_without_provider,
            window_incomplete: self.window_incomplete,
            envelope_days: self.envelope_days,
            ai_consent: self.ai_consent,
            guardian_denied: Some(denial),
            capability_claim_unverified: false,
            provider_warnings: self.provider_warnings,
            tool_discovery: self.tool_discovery,
        }
    }

    /// Exit carrying the model's own answer and the finish reason it reported.
    pub(crate) fn answered(
        self,
        content: String,
        usage: Option<TokenUsage>,
        finish_reason: Option<String>,
    ) -> ToolLoopResult {
        ToolLoopResult {
            content,
            usage,
            quota_exempt_usage: None,
            finish_reason,
            activity_list: self.activity_list,
            tool_calls_count: self.tool_calls_count,
            tools_called: self.tools_called,
            write_attempted: false,
            pending_provider_auth_required: None,
            served_without_provider: self.served_without_provider,
            window_incomplete: self.window_incomplete,
            envelope_days: self.envelope_days,
            ai_consent: self.ai_consent,
            guardian_denied: None,
            capability_claim_unverified: false,
            provider_warnings: self.provider_warnings,
            tool_discovery: self.tool_discovery,
        }
    }

    /// Exit taken when the iteration budget ran out: the `closing` call's
    /// answer, or an empty turn when that call failed or wrote none.
    pub(crate) fn out_of_iterations(
        mut self,
        closing: Option<ChatResponse>,
        usage: Option<TokenUsage>,
    ) -> ToolLoopResult {
        self.note_provider_warnings(closing.as_ref().and_then(|call| call.warnings.as_deref()));
        let Some(answer) = closing.filter(|call| !call.content.is_empty()) else {
            return self.max_iterations(usage);
        };
        self.answered(answer.content, usage, answer.finish_reason)
    }

    /// Exit taken when the iteration budget ran out and left no answer.
    fn max_iterations(self, usage: Option<TokenUsage>) -> ToolLoopResult {
        ToolLoopResult {
            content: String::new(),
            usage,
            quota_exempt_usage: None,
            finish_reason: Some(MAX_ITERATIONS_FINISH_REASON.to_owned()),
            activity_list: self.activity_list,
            tool_calls_count: self.tool_calls_count,
            tools_called: self.tools_called,
            write_attempted: false,
            pending_provider_auth_required: None,
            served_without_provider: self.served_without_provider,
            window_incomplete: self.window_incomplete,
            envelope_days: self.envelope_days,
            ai_consent: self.ai_consent,
            guardian_denied: None,
            capability_claim_unverified: false,
            provider_warnings: self.provider_warnings,
            tool_discovery: self.tool_discovery,
        }
    }

    /// What the loop had done when its LLM call failed: the rounds that
    /// completed before it, with no answer of its own. The re-run on the
    /// chain's tail continues from those rounds and folds this in with
    /// [`ToolLoopResult::after_prior`], so the tools that already ran stay
    /// recorded for the turn.
    pub(crate) fn interrupted(self, usage: Option<TokenUsage>) -> ToolLoopResult {
        self.answered(String::new(), usage, None)
    }
}

/// The finish reason of a loop that spent its iteration budget and left no
/// answer.
pub(crate) const MAX_ITERATIONS_FINISH_REASON: &str = "max_iterations";

impl ToolLoopResult {
    /// Whether this turn tried to change anything, so sending its question again
    /// could repeat it: the Guardian blocked it, a consequential call reached the
    /// gate, or a tool it lists may change data ([`ToolRegistry::may_change_data`]),
    /// which is how a headless call the transport named only by title counts.
    #[must_use]
    pub fn attempted_write(&self, registry: &ToolRegistry) -> bool {
        self.guardian_denied.is_some()
            || self.write_attempted
            || self
                .tools_called
                .iter()
                .any(|tool| registry.may_change_data(tool))
    }

    /// `true` when the loop's iteration budget ran out and left no answer.
    ///
    /// Such a turn is empty but not lost to a provider: the model kept calling
    /// tools. Re-running it on another tier would spend a second budget on the
    /// same loop, so the tail fallback leaves it to the chat pipeline.
    #[must_use]
    pub(crate) fn ran_out_of_iterations(&self) -> bool {
        self.finish_reason.as_deref() == Some(MAX_ITERATIONS_FINISH_REASON)
    }

    /// This result, continuing a turn whose earlier rounds `prior` ran: on a
    /// tier that then failed, or in a first pass capability recovery asked
    /// again.
    ///
    /// The answer, every exit signal and what the answering agent was shown
    /// of its tools are this result's; the tools that ran,
    /// their count, the tokens spent (the quota-exempt share among them) and
    /// the warnings seen are both results' together, earlier rounds first,
    /// and so are the consents offered as switches. The activity list and the
    /// served-without-a-provider offer are this result's when it has its own,
    /// else the earlier rounds': the tail may answer from the tool results it
    /// was handed without calling the tool again.
    #[must_use]
    pub fn after_prior(self, prior: Self) -> Self {
        let mut tools_called = prior.tools_called;
        tools_called.extend(self.tools_called);
        let mut provider_warnings = prior.provider_warnings;
        for warning in self.provider_warnings {
            if !provider_warnings.contains(&warning) {
                provider_warnings.push(warning);
            }
        }
        Self {
            usage: sum_usage(prior.usage, self.usage),
            quota_exempt_usage: sum_usage(prior.quota_exempt_usage, self.quota_exempt_usage),
            activity_list: self.activity_list.or(prior.activity_list),
            tool_calls_count: prior.tool_calls_count.saturating_add(self.tool_calls_count),
            tools_called,
            write_attempted: prior.write_attempted || self.write_attempted,
            served_without_provider: self
                .served_without_provider
                .or(prior.served_without_provider),
            window_incomplete: prior.window_incomplete || self.window_incomplete,
            envelope_days: {
                let mut days = prior.envelope_days;
                merge_notice_days(&mut days, self.envelope_days);
                days
            },
            ai_consent: {
                let mut offers = prior.ai_consent;
                offers.merge(self.ai_consent);
                offers
            },
            provider_warnings,
            ..self
        }
    }

    /// This result with every token it spent marked quota-exempt: the call
    /// was the platform's own decision, never the athlete's ask.
    ///
    /// Its tokens stay in [`Self::usage`] for telemetry and cost rows; the
    /// turn subtracts [`Self::quota_exempt_usage`] from what it charges the
    /// athlete's quota (carnet#2083).
    #[must_use]
    pub fn exempt_from_quota(mut self) -> Self {
        self.quota_exempt_usage.clone_from(&self.usage);
        self
    }

    /// `true` when this turn produced nothing the athlete can be shown.
    ///
    /// Mirrors the rule the messaging egress applies before it sends the
    /// lost-turn string: prose **and** list both empty. A turn carrying an
    /// activity list is a real reply — the egress renders it — so it is not lost.
    ///
    /// The short-circuit signals are excluded deliberately. Empty `content`
    /// alongside any of them is not a lost turn but a *deliberate* one: the chat
    /// pipeline is about to replace the reply with a hosted re-auth URL or a
    /// Guardian refusal. Falling those back to a second
    /// provider would spend money to overwrite an answer the platform has already
    /// decided to give, and would read to the athlete as the refusal not sticking.
    #[must_use]
    pub fn is_lost_turn(&self) -> bool {
        self.content.trim().is_empty()
            && self.activity_list.is_none()
            && self.pending_provider_auth_required.is_none()
            && self.guardian_denied.is_none()
    }

    /// The error describing a lost turn, for the fallback's log line.
    ///
    /// Carries the tool-call count because that is exactly what separates "the
    /// model said nothing" from "the turn died on or after a tool batch" — the
    /// distinction embacle's own empty-turn warn cannot make, since it drops
    /// `tool_calls` on the floor.
    #[must_use]
    pub fn lost_turn_error(&self, provider: &str) -> AppError {
        AppError::external_service(
            provider,
            format!(
                "empty turn: no content and no activity list after {} tool call(s)",
                self.tool_calls_count
            ),
        )
    }
}

/// Where a headless (Copilot) turn's outcome goes next.
///
/// The headless loop converses with the chain's head directly, outside
/// embacle's fallback walk, so neither of the chain's fall-throughs fires for
/// it — not the empty-completion one, not the provider-fault one. This is
/// where both are re-created, from [`ToolLoopResult::is_lost_turn`] and
/// [`is_llm_provider_fault`]; the loop only acts on the route it is handed.
pub(crate) enum HeadlessRoute {
    /// The head answered, left a deliberate empty reply the chat pipeline is
    /// about to replace, or spent its iteration budget calling tools: serve
    /// it. Boxed so a route is the size of an error, not of a whole result.
    Serve(Box<ToolLoopResult>),
    /// The head lost the turn or failed with a provider fault: re-run the turn
    /// against the chain's tail, logging this as the reason it moved.
    Reroute(AppError),
    /// A deterministic failure every tier would answer the same way: return it.
    Fail(AppError),
}

impl HeadlessRoute {
    /// Route the head's outcome; `provider` names the head in a lost turn's
    /// error, which is what the fallback logs.
    pub(crate) fn of(outcome: Result<ToolLoopResult, AppError>, provider: &str) -> Self {
        match outcome {
            // A turn that spent its iteration budget kept calling tools: the
            // text loop a headless reply can be handed to runs them, and a
            // re-run on the tail would run them again. Served, like the API
            // loop's own exhausted turn.
            Ok(result) if result.is_lost_turn() && !result.ran_out_of_iterations() => {
                Self::Reroute(result.lost_turn_error(provider))
            }
            Ok(result) => Self::Serve(Box::new(result)),
            Err(err) if is_llm_provider_fault(&err) => Self::Reroute(err),
            Err(err) => Self::Fail(err),
        }
    }
}

/// The identifier a tool call is recorded under.
///
/// The SDK transport reports the name the Copilot runtime calls the tool by,
/// which for a tool served over the turn's MCP server is
/// `<server>-<tool>` (`dravr-get_activities`); the ACP adapter sends only a
/// display title, which is then the best available identifier. Either way the
/// platform's own server prefix comes off, so the turn records the name the
/// registry, the plan card and the plan-saved check all compare against. A
/// tool from any other server keeps its prefix: it is a different tool.
pub(crate) fn observed_tool_name(call: &pierre_llm::ObservedToolCall) -> String {
    let reported = call.name.as_deref().unwrap_or(&call.title);
    reported
        .strip_prefix(PLATFORM_MCP_SERVER_NAME)
        .and_then(|rest| rest.strip_prefix('-'))
        .unwrap_or(reported)
        .to_owned()
}

/// The name the turn's MCP tool server is registered under.
///
/// It namespaces the platform's tools in the model's view, and the Copilot
/// runtime reports each one back as this name, a hyphen, and the tool's own
/// name.
pub const PLATFORM_MCP_SERVER_NAME: &str = "dravr";

/// Two optional usages summed, counting the optional counts too.
pub(crate) fn sum_usage(
    first: Option<TokenUsage>,
    second: Option<TokenUsage>,
) -> Option<TokenUsage> {
    match (first, second) {
        (None, None) => None,
        (Some(only), None) | (None, Some(only)) => Some(only),
        (Some(a), Some(b)) => {
            let mut sum = TokenUsage::new(
                a.prompt_tokens.saturating_add(b.prompt_tokens),
                a.completion_tokens.saturating_add(b.completion_tokens),
                a.total_tokens.saturating_add(b.total_tokens),
            );
            sum.cached_read_tokens =
                accumulate_optional(a.cached_read_tokens, b.cached_read_tokens);
            sum.cached_write_tokens =
                accumulate_optional(a.cached_write_tokens, b.cached_write_tokens);
            sum.cached_write_1h_tokens =
                accumulate_optional(a.cached_write_1h_tokens, b.cached_write_1h_tokens);
            sum.reasoning_tokens = accumulate_optional(a.reasoning_tokens, b.reasoning_tokens);
            Some(sum)
        }
    }
}

#[cfg(test)]
mod tests {
    //! The tool loop's results, and the headless turn's routing as the loop acts on it.
    //!
    //! `is_lost_turn` is pinned on its own in `tests/` and
    //! `is_llm_provider_fault` beside the error conversion in `pierre-core`;
    //! these pin that [`HeadlessRoute`] actually sends what they flag to the
    //! chain's tail. Without the lost-turn arm a head that
    //! answers nothing is served as-is, and the athlete gets the empty-turn
    //! apology while a configured fallback tier sits unused (carnet#108).

    use pierre_core::errors::{AppError, ErrorCode};
    use pierre_llm::TokenUsage;

    use super::{
        GuardianDenial, HeadlessRoute, ToolDiscovery, ToolLoopResult, ToolLoopTally,
        ToolSearchCount,
    };
    use crate::consent_offers::ConsentOffers;
    use crate::registry::ToolRegistry;

    fn tally(tools: &[&str], activity_list: Option<&str>, warning: &str) -> ToolLoopTally {
        ToolLoopTally {
            activity_list: activity_list.map(str::to_owned),
            tool_calls_count: u32::try_from(tools.len()).unwrap_or(u32::MAX),
            tools_called: tools.iter().map(|t| (*t).to_owned()).collect(),
            served_without_provider: None,
            window_incomplete: false,
            envelope_days: Vec::new(),
            ai_consent: ConsentOffers::default(),
            provider_warnings: vec![warning.to_owned()],
            tool_discovery: ToolDiscovery::default(),
        }
    }

    const PROVIDER: &str = "copilot_sdk";

    /// A turn the head answered after one tool call.
    fn answered() -> ToolLoopResult {
        ToolLoopResult {
            content: "Tu as couru 42 km ce mois-ci.".to_owned(),
            usage: None,
            quota_exempt_usage: None,
            finish_reason: Some("stop".to_owned()),
            activity_list: None,
            tool_calls_count: 1,
            tools_called: vec!["get_activities".to_owned()],
            write_attempted: false,
            pending_provider_auth_required: None,
            served_without_provider: None,
            window_incomplete: false,
            envelope_days: Vec::new(),
            ai_consent: ConsentOffers::default(),
            guardian_denied: None,
            capability_claim_unverified: false,
            provider_warnings: Vec::new(),
            tool_discovery: ToolDiscovery::default(),
        }
    }

    /// The live shape: the head ran its tool and returned no prose, with
    /// `finish_reason` still "stop".
    fn lost() -> ToolLoopResult {
        ToolLoopResult {
            content: String::new(),
            ..answered()
        }
    }

    #[test]
    fn a_lost_turn_is_rerouted_to_the_tail() {
        match HeadlessRoute::of(Ok(lost()), PROVIDER) {
            HeadlessRoute::Reroute(reason) => {
                let logged = reason.to_string();
                assert!(
                    logged.contains(PROVIDER) && logged.contains("1 tool call"),
                    "the fallback's reason must name the head and its tool calls: {logged}"
                );
            }
            HeadlessRoute::Serve(_) => panic!(
                "a lost turn was served as-is: the athlete gets the empty-turn apology \
                 instead of the tail's answer"
            ),
            HeadlessRoute::Fail(err) => {
                panic!("a lost turn failed the turn instead of moving to the tail: {err}")
            }
        }
    }

    #[test]
    fn an_answered_turn_is_served_as_is() {
        match HeadlessRoute::of(Ok(answered()), PROVIDER) {
            HeadlessRoute::Serve(result) => assert_eq!(result.content, answered().content),
            HeadlessRoute::Reroute(reason) => panic!(
                "an answered turn was re-run on the tail, paying for an answer already in \
                 hand: {reason}"
            ),
            HeadlessRoute::Fail(err) => panic!("an answered turn failed: {err}"),
        }
    }

    #[test]
    fn a_provider_fault_moves_to_the_tail_and_a_rejected_request_does_not() {
        let timeout = AppError::new(
            ErrorCode::ResourceUnavailable,
            "copilot-acp: prompt timed out after 150s",
        );
        assert!(
            matches!(
                HeadlessRoute::of(Err(timeout), PROVIDER),
                HeadlessRoute::Reroute(err) if err.code == ErrorCode::ResourceUnavailable
            ),
            "a provider fault must re-run the turn on the tail, carrying its own error"
        );

        let rejected = AppError::invalid_input("the request names no model");
        assert!(
            matches!(
                HeadlessRoute::of(Err(rejected), PROVIDER),
                HeadlessRoute::Fail(err) if err.code == ErrorCode::InvalidInput
            ),
            "a rejected request fails as-is: the tail would reject it the same way"
        );
    }

    #[test]
    fn a_tail_result_keeps_what_the_head_already_did() {
        let mut head_usage = TokenUsage::new(100, 10, 110);
        head_usage.cached_read_tokens = Some(40);
        let prior = tally(&["get_activities"], Some("list"), "temperature ignored")
            .interrupted(Some(head_usage));
        let tail = tally(&["get_connection_status"], None, "temperature ignored").answered(
            "answer".to_owned(),
            Some(TokenUsage::new(50, 5, 55)),
            Some("stop".to_owned()),
        );

        let merged = tail.after_prior(prior);

        assert_eq!(merged.content, "answer");
        assert_eq!(merged.finish_reason.as_deref(), Some("stop"));
        assert_eq!(
            merged.tools_called,
            ["get_activities", "get_connection_status"],
            "the head's tools first"
        );
        assert_eq!(merged.tool_calls_count, 2);
        assert_eq!(
            merged.activity_list.as_deref(),
            Some("list"),
            "the tail answered from the list the head fetched"
        );
        assert_eq!(merged.provider_warnings, ["temperature ignored"]);
        let usage = merged.usage.expect("both legs spent tokens");
        assert_eq!(usage.prompt_tokens, 150);
        assert_eq!(usage.total_tokens, 165);
        assert_eq!(usage.cached_read_tokens, Some(40));
    }

    #[test]
    fn an_exhausted_budget_is_not_a_lost_turn_to_reroute() {
        let exhausted = ToolLoopTally::default().max_iterations(None);
        assert!(exhausted.is_lost_turn());
        assert!(exhausted.ran_out_of_iterations());
        let empty = ToolLoopTally::default().answered(String::new(), None, None);
        assert!(empty.is_lost_turn());
        assert!(!empty.ran_out_of_iterations());
    }

    #[test]
    fn a_headless_turn_that_spent_its_budget_is_served_not_rerouted() {
        let exhausted = ToolLoopTally::default().max_iterations(None);
        assert!(
            matches!(
                HeadlessRoute::of(Ok(exhausted), "copilot_sdk"),
                HeadlessRoute::Serve(_)
            ),
            "a re-run on the tail would run the same tools a second time"
        );
        let empty = ToolLoopTally::default().answered(String::new(), None, None);
        assert!(matches!(
            HeadlessRoute::of(Ok(empty), "copilot_sdk"),
            HeadlessRoute::Reroute(_)
        ));
    }

    /// A block counts on its own: the Guardian can refuse a call that is no
    /// write, and that turn must not read as safe to send again.
    #[test]
    fn a_blocked_turn_attempted_a_write_though_no_write_reached_the_gate() {
        let registry = ToolRegistry::new();
        let quiet = ToolLoopResult {
            tools_called: Vec::new(),
            ..answered()
        };
        assert!(
            !quiet.attempted_write(&registry),
            "a turn with no call and no block changed nothing"
        );

        let blocked = ToolLoopResult {
            guardian_denied: Some(GuardianDenial {
                tool_name: "get_activities".to_owned(),
                reason: "budget_exceeded".to_owned(),
                committed: Vec::new(),
                unconfirmed: Vec::new(),
            }),
            ..quiet
        };
        assert!(
            blocked.attempted_write(&registry),
            "a blocked turn must never read as safe to send again"
        );
    }

    #[test]
    fn an_interrupted_head_carries_no_answer() {
        let interrupted: ToolLoopResult = tally(&["get_activities"], None, "w").interrupted(None);
        assert_eq!(interrupted.content, "");
        assert!(interrupted.finish_reason.is_none());
        assert_eq!(interrupted.tools_called, ["get_activities"]);
    }

    fn search(limit: u64, found: usize, failed: bool) -> ToolSearchCount {
        ToolSearchCount {
            limit,
            found,
            failed,
        }
    }

    fn deferred_with(searches: Vec<ToolSearchCount>) -> ToolDiscovery {
        ToolDiscovery {
            deferred: true,
            searches,
        }
    }

    /// With tools deferred, an agent that never searched, whose only search
    /// failed, or whose search came back full may not have seen the tool it
    /// needed (carnet#2041).
    #[test]
    fn deferred_tools_stay_unseen_until_a_search_comes_back_short() {
        assert!(
            deferred_with(Vec::new()).left_tools_unseen(),
            "never searched"
        );
        assert!(
            deferred_with(vec![search(5, 0, true)]).left_tools_unseen(),
            "its only search failed"
        );
        assert!(
            deferred_with(vec![search(20, 20, false)]).left_tools_unseen(),
            "the 2026-12-07 search: twenty tools, its limit"
        );
        assert!(
            deferred_with(vec![search(5, 2, false), search(5, 5, false)]).left_tools_unseen(),
            "one full search is enough"
        );
        assert!(
            !deferred_with(vec![search(20, 7, false)]).left_tools_unseen(),
            "a search that came back short showed every tool it matched"
        );
    }

    #[test]
    fn tools_sent_loaded_are_never_unseen() {
        let loaded = ToolDiscovery {
            deferred: false,
            searches: Vec::new(),
        };
        assert!(
            !loaded.left_tools_unseen(),
            "bug: an agent sent every tool loaded reads as having missed one"
        );
    }

    /// What the agent was shown is the answering loop's: a tail sent every
    /// tool loaded saw them all, whatever the head was sent.
    #[test]
    fn the_answering_loop_says_what_its_agent_was_shown() {
        let head = ToolLoopResult {
            tool_discovery: deferred_with(Vec::new()),
            ..tally(&["get_activities"], None, "w").interrupted(None)
        };
        let tail = tally(&[], None, "w").answered("answer".to_owned(), None, None);

        let merged = tail.after_prior(head);

        assert!(
            !merged.tool_discovery.left_tools_unseen(),
            "bug: the merged result reports what the head was shown, not the answering tail"
        );
    }

    /// A tail that continues a failed head is the athlete's own turn served
    /// elsewhere: both legs' tokens stay charged.
    #[test]
    fn a_failover_keeps_every_token_charged() {
        let head =
            tally(&["get_activities"], None, "w").interrupted(Some(TokenUsage::new(100, 0, 100)));
        let tail = tally(&[], None, "w").answered(
            "answer".to_owned(),
            Some(TokenUsage::new(40, 10, 50)),
            None,
        );

        let merged = tail.after_prior(head);

        assert_eq!(
            merged.usage.as_ref().map(|usage| usage.total_tokens),
            Some(150),
            "bug: the legs' tokens are not summed"
        );
        assert!(
            merged.quota_exempt_usage.is_none(),
            "bug: a failover's tokens are exempted from the athlete's quota"
        );
    }

    /// An exempt continuation keeps its tokens in the turn's usage and marks
    /// only its own share exempt, whatever share the earlier rounds had.
    #[test]
    fn an_exempt_continuation_marks_only_its_own_tokens() {
        let mut first = tally(&[], None, "w").answered(
            "refused".to_owned(),
            Some(TokenUsage::new(100, 10, 110).with_cache(Some(60), Some(40))),
            None,
        );
        first.quota_exempt_usage = Some(TokenUsage::new(7, 0, 7));
        let reask = tally(&[], None, "w").answered(
            "answer".to_owned(),
            Some(TokenUsage::new(50, 5, 55).with_cache(Some(30), Some(0))),
            None,
        );

        let merged = reask.exempt_from_quota().after_prior(first);

        let usage = merged.usage.expect("the turn's usage"); // Safe: both passes reported
        assert_eq!(
            usage.total_tokens, 165,
            "bug: the passes' tokens are not summed"
        );
        assert_eq!(
            usage.cached_read_tokens,
            Some(90),
            "bug: the passes' cache reads are not summed"
        );
        let exempt = merged.quota_exempt_usage.expect("an exempt share"); // Safe: the re-ask reported
        assert_eq!(
            (
                exempt.prompt_tokens,
                exempt.completion_tokens,
                exempt.total_tokens
            ),
            (57, 5, 62),
            "bug: the exempt share is not the re-ask's tokens plus the earlier exempt share"
        );
        assert_eq!(
            exempt.cached_read_tokens,
            Some(30),
            "bug: the exempt share's cache reads are not the re-ask's"
        );
    }
}
