// ABOUTME: Publishes Dravr's tools to an ACP agent through embacle's loopback MCP host
// ABOUTME: Replaces the bridge that minted a JWT so our own subprocess could call us back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Dravr's tools, as an agent sees them.
//!
//! An ACP agent runs its own tool loop in its own subprocess, so the only way
//! it reaches ours is over MCP. Until now the platform hosted that endpoint
//! itself: it minted a short-TTL JWT per turn, handed the subprocess a URL
//! back into `/mcp`, and the call arrived as a fresh HTTP request that had to
//! re-resolve identity from the token it carried.
//!
//! `embacle-tool-host` owns the listener now, so none of that is needed. The
//! agent's credential is a session bearer embacle mints and revokes; identity
//! comes from the turn's own executor, which already holds it. What is left
//! here is the part that was always ours: which tools this turn may see, and
//! what running one means.
//!
//! The executor and the listing are the turn's own: the pipeline builds one
//! [`TurnTools`] per turn and opens the session on it, so this surface binds
//! its executor with [`TurnTools::executor`] and lists from
//! [`TurnTools::listing`], never from settings of its own.
//!
//! ## A guided walk does not change the listing
//!
//! Each `tools/list` is built from the registry and the turn's listing (its
//! seat and what an admin switched off for the caller), read under
//! the grant, transport and room the executor carries. A guided walk is
//! deliberately not an input — the listing is the same whether or not one is
//! running, so the agent's cached prefix survives a walk starting and ending
//! (carnet#1256), and
//! `save_training_plan` refuses the mid-walk save itself.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::OnceCell;
use tokio::time::timeout;

use async_trait::async_trait;
use dravr_tronc::mcp::canonical::to_canonical_value;
use embacle::types::RunnerError;
use embacle::McpToolDefinition;
use embacle_tool_host::{ToolHost, ToolHostConfig, ToolOutcome, ToolSession, ToolSurface};
use pierre_chat_pipeline::stages::prompt_assembly::IDENTITY_ANCHOR;
use pierre_chat_pipeline::stages::turn_tools::TurnTools;
use pierre_chat_pipeline::McpBridgeProvider;
use pierre_core::models::TenantId;
use pierre_mcp_schema::ToolSchema;
use pierre_tool_runtime::chat_catalogue::{self, SwitchedOff, TurnListing, TurnReaders};
use pierre_tool_runtime::clean_room;
use pierre_tool_runtime::coach_seat::{MemberReads, TurnSeat};
use pierre_tool_runtime::function_dispatch;
use pierre_tool_runtime::guardian::TurnKey;
use pierre_tool_runtime::protocol::{
    state_block, UniversalRequest, UniversalResponse, UniversalToolExecutor,
};
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::state_refusal::RefusedCall;
use pierre_tool_runtime::tool_execution;
use pierre_tool_runtime::tool_loop_io::PLATFORM_MCP_SERVER_NAME;
use pierre_tool_runtime::tool_results;
use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::tool_handlers;

use pierre_tool_runtime::registry::ToolRegistry;

/// What this surface calls itself to the rest of the platform.
///
/// The agent reached us over MCP, so this is the `protocol` every dispatch is
/// charged and reported under — and therefore the `channel` dimension on both
/// notify events below. One constant rather than two literals: a refusal rate
/// is `messaging.tool_call_refused` over `messaging.tool_executed`, and the
/// two events have to agree on the dimension for that ratio to exist at all.
const NATIVE_PROTOCOL: &str = "mcp";

/// Upper bound on one loopback tool call, enforced platform-side.
///
/// The ACP subprocess awaits the call inside its own turn; a call that never
/// resolves parks the whole session in silence until the whole-turn ACP cap
/// guillotines it — the leading hypothesis for the 2026-08-22 group-turn
/// stall (4m15s of silence after a tool result returned). Every legitimate
/// tool answers well inside this bound: a live provider fetch degrades to the
/// stale cache long before it, and a deep history ask is served from the
/// durable cache while the capture runs on the rail in `activity_backfill`.
/// Must stay below the ACP idle timeout so a bounded call can never read as a
/// dead session, and above a clean room's own deadline
/// ([`clean_room::LOOPBACK_DEADLINE`], carnet#2041): a clean room run inside a
/// call answers the agent before this bound cuts it.
///
/// Nothing detaches *here*, and this comment used to claim otherwise. A tool
/// marked `task_capable` gets a task handle only on the `/mcp` JSON-RPC
/// transport; `call` below always awaits `execute_tool` inline, and
/// `build_tool_context` never sets client task capabilities, so
/// `ctx.supports_tasks()` is false for every call that arrives through the
/// executor. carnet#245 closed threading the tasks extension into chat as a
/// deliberate non-goal. Long work therefore has to be *started* and answered
/// from what is already stored — not awaited behind this bound.
const LOOPBACK_TOOL_TIMEOUT: Duration = Duration::from_secs(90);

const _: () = assert!(
    clean_room::LOOPBACK_DEADLINE.as_secs() < LOOPBACK_TOOL_TIMEOUT.as_secs(),
    "bug: a clean room run inside a loopback call must answer before the call's bound"
);

/// One turn's view of Dravr's tools, and the executor that runs them.
///
/// Holds the handles it needs rather than the whole `ServerContext`, because
/// it is built while that context is assembling its pipeline view.
pub struct TurnToolSurface {
    tool_registry: Arc<ToolRegistry>,
    /// Carries this turn's conversation and Guardian turn token, so a tool that
    /// starts detached work can route its result back and budgets accumulate
    /// against the right turn.
    executor: Arc<UniversalToolExecutor>,
    user_id: String,
    tenant_id: TenantId,
    /// How many tool calls this turn may serve, resolved once by the pipeline
    /// (`tool_budget::resolve_max_iterations`) and handed down. Resolving it
    /// again here would be a second budget free to disagree with the first.
    budget: usize,
    /// Calls served so far. The agent runs its loop in its own subprocess, so
    /// this is the only place the platform can spend a budget against it.
    ///
    /// Counts the same quantity as `ToolSession::calls_served`, from the other
    /// side of the host: that one is what the pipeline logs per turn as
    /// `loopback_calls_served`, this one is what enforces. They are two
    /// counters because the surface cannot see the session that wraps it — not
    /// because they measure different things, and they must agree.
    calls: AtomicUsize,
    /// The half of the turn's offered set fixed when it starts: whose data
    /// its tools run against, what an admin switched off for the caller, how
    /// it treats a write its reads would hold, and what of the set it offers.
    /// The tools the seat withholds — the coach's own data tools on
    /// [`TurnSeat::Coach`] (carnet#742), every write on the coach's own
    /// account on [`TurnSeat::AthleteThread`] on a turn with no clean-room
    /// writer (carnet#1070, carnet#2041) — are left out of the listing, and
    /// the executor this surface calls through refuses them as well; what an
    /// admin switched off is left out as the turn's declarations leave it
    /// out, and a clean room's surface lists only what it offers.
    listing: TurnListing,
}

impl fmt::Debug for TurnToolSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnToolSurface")
            .field("tool_registry", &self.tool_registry)
            .field("executor", &self.executor)
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .field("budget", &self.budget)
            .field("calls", &self.calls)
            .field("listing", &self.listing)
            .finish_non_exhaustive()
    }
}

impl TurnToolSurface {
    /// The turn's offered set ([`TurnListing::schemas`]) under
    /// `member_reads`: what `tools/list` answers under the reads the topic
    /// carries when the agent lists, and, under none, the set a call's name
    /// is checked against before it runs (carnet#1511 design calls 13, 25).
    /// A turn with a clean-room writer lists what it composes whatever it
    /// read (carnet#2041), and a clean room's own surface offers its held
    /// write and the reads of no one else: the check enforces that too.
    async fn offered(&self, member_reads: MemberReads) -> Vec<ToolSchema> {
        // The room the executor's calls are decided in, read as dispatch
        // reads it, so a name is offered only where a call would take it. A
        // caller whose id does not parse is read as a conversation others
        // read, so only the tools taken anywhere are offered.
        let readers = match Uuid::parse_str(&self.user_id) {
            Ok(caller) => {
                self.executor
                    .turn_readers(caller, Some(self.tenant_id.as_uuid()))
                    .await
            }
            Err(_) => TurnReaders::Others,
        };
        self.listing.schemas(
            &self.tool_registry,
            chat_catalogue::OfferedTo {
                // The executor's transport, not the task-local: this listing
                // runs on embacle's host task, where the turn's declaration is
                // gone.
                transport: self.executor.served_transport(),
                grant: self.executor.granted_scopes(),
                role: self.executor.turn_role(),
                readers,
                member_reads,
            },
            self.executor.resources.config(),
        )
    }

    /// What the turn this surface serves read of members other than its
    /// caller, from the provenance its executor carries: every read for a
    /// caller whose id does not parse.
    fn member_reads(&self) -> MemberReads {
        Uuid::parse_str(&self.user_id).map_or(MemberReads::every_read(), |caller| {
            self.executor.member_reads(caller)
        })
    }

    /// What the agent reads of a call `execute_tool` answered.
    fn outcome_of(&self, tool_name: &str, response: UniversalResponse) -> ToolOutcome {
        let on_state = state_block(&response);
        let payload = response.result.unwrap_or(Value::Null);
        if response.success {
            // The fourth seam, and the one that matters: `copilot_headless`
            // never reports FUNCTION_CALLING, so `tool_dispatch` takes the
            // loopback branch and this is the path production runs. The
            // three seams 3c2e5056a projected are the fallbacks, and the
            // agent re-sends this payload on every pass of its own loop.
            //
            // Same projection as those seams, deliberately: it keeps
            // id/name/sport_type/start_date per activity plus the envelope
            // fields, which is exactly what the five tools taking a
            // required `activity_id` need to chain. Those tools are
            // reached through this very surface, so the agent's chaining
            // requirement is the API loop's requirement.
            //
            // The plan-building tools (carnet#1197) go through the same
            // dispatch, so a result is cut once, the same way, on every path.
            //
            // `None` for anything that is not a recognised envelope, and then
            // the payload travels whole. The projection must never be the
            // reason an agent has no data.
            tool_execution::log_loopback_tool_response_size(tool_name, &payload);
            return ToolOutcome::json(
                tool_results::project_tool_payload(tool_name, &payload).unwrap_or(payload),
            );
        }
        // The tool ran and declined — a Guardian block, a tenant
        // disable, a provider needing reconnection. The model must
        // read the reason and adapt, so the payload's JSON follows
        // the reason in the text rather than being flattened to
        // prose. In the text, not `structuredContent`: an error
        // result carries no structured part on any surface, the
        // rule `ProtocolConverter::error_result` states for `/mcp`.
        let reason = response
            .error
            .unwrap_or_else(|| "the tool declined".to_owned());
        if on_state {
            self.note_state_refusal(tool_name, &reason);
        }
        ToolOutcome::refused(if payload.is_null() {
            reason
        } else {
            format!("{reason}\n\n{payload}")
        })
    }

    /// Record, under the turn this surface serves, that its call to
    /// `tool_name` was refused on the conversation's state with `reason`:
    /// the turn's round keeps that call apart, in a row that never replays
    /// (carnet#2041). The agent's answer reaches the turn only as the text
    /// its runtime reports, so the round finds the call by its tool and its
    /// reason. A surface with no turn token has no round to tell.
    fn note_state_refusal(&self, tool_name: &str, reason: &str) {
        let Some(token) = self.executor.turn_token() else {
            return;
        };
        let turn = TurnKey::new(Some(self.tenant_id.as_uuid()), token);
        self.executor
            .resources
            .state_refusals()
            .record(&turn, RefusedCall::new(tool_name, reason));
    }

    /// Build the surface for one turn, bounded to `budget` tool calls,
    /// listing the whole set `seat` and `switched_off` leave, as a turn with
    /// no clean-room writer lists it.
    #[must_use]
    pub const fn new(
        tool_registry: Arc<ToolRegistry>,
        executor: Arc<UniversalToolExecutor>,
        user_id: String,
        tenant_id: TenantId,
        budget: usize,
        seat: TurnSeat,
        switched_off: SwitchedOff,
    ) -> Self {
        Self {
            tool_registry,
            executor,
            user_id,
            tenant_id,
            budget,
            calls: AtomicUsize::new(0),
            listing: TurnListing::new(seat, switched_off),
        }
    }
}

#[async_trait]
impl ToolSurface for TurnToolSurface {
    /// The turn's whole offered set (`chat_catalogue::offered_schemas`), with
    /// no deferral: the agents that call in over this surface — the Copilot
    /// runtime and the Claude Code CLI on the chain's fallback tiers — load MCP
    /// tools by their own rules. The Copilot runtime's own tool search is off
    /// (embacle sets it explicitly), so it sees every tool the turn offers
    /// rather than an unannounced subset (carnet#406). Narrowing by message
    /// keyword was deleted in c89da2396 for starving turns of tools they
    /// needed; the iteration budget is enforced in `call` (registre#103).
    ///
    /// A guided walk does not narrow it: the listing is the same whether or
    /// not one is running, so the agent's cached prefix survives the walk
    /// starting and ending (carnet#1256). `save_training_plan` refuses the
    /// mid-walk save itself.
    ///
    /// The agent lists once and is never told the list changed, so the set
    /// is the one the reads the topic carries when it lists allow, its
    /// replayed history included (carnet#1511 call 25). A read a tool makes
    /// later in the turn refuses a write at dispatch, which says why.
    async fn list_tools(&self) -> Vec<McpToolDefinition> {
        self.offered(self.member_reads())
            .await
            .into_iter()
            .map(|s| McpToolDefinition {
                name: s.name,
                description: s.description,
                // Key order is part of the prompt prefix the ACP agent caches;
                // the properties are a `HashMap`, so sort them like every
                // other surface does.
                input_schema: to_canonical_value(&s.input_schema),
            })
            .collect()
    }

    /// Run one tool for the agent, or refuse and say why.
    ///
    /// Every call that reaches a dispatch is already reported: `execute_tool`
    /// emits `messaging.tool_executed` from `record_dispatch`, one per call,
    /// for this surface exactly as for every other transport. What it cannot
    /// report is a call that produces no response, and all three of those exits
    /// are here rather than in the executor — the budget refusal returns before
    /// `execute_tool` is called, the bound below abandons its future, and a
    /// `ProtocolError` return skips `record_dispatch` on the way out.
    ///
    /// So each one emits `messaging.tool_call_refused` with the reason that
    /// distinguishes it. Before that, a turn whose coach answered from data it
    /// could not refresh was indistinguishable in the notify lane from a turn
    /// that asked for no data at all, and the budget this surface enforces had
    /// no admin signal that it fires.
    async fn call(&self, tool_name: &str, arguments: &Value) -> ToolOutcome {
        // The agent's loop lives in its own subprocess and nothing bounded it:
        // `max_iterations` stopped at the platform-run loop, so a native turn
        // could iterate until the model chose to stop, re-sending the whole
        // prefix each round. The budget is spent here because this is the only
        // point in the process the agent's loop passes through.
        //
        // Refused, not dropped: a refusal is a result the model reads and
        // adapts to, and it carries the same instruction the timeout refusal
        // does -- answer from what you have, and say what you could not
        // refresh. Ending the session instead would strand the turn with no
        // reply, which is the failure this whole path already had once.
        let served = self.calls.fetch_add(1, Ordering::Relaxed);
        if served >= self.budget {
            warn!(
                target: "notify",
                event = "messaging.tool_call_refused",
                tenant_id = %self.tenant_id,
                channel = NATIVE_PROTOCOL,
                tool_name = tool_name,
                reason = "budget_spent",
                budget = self.budget,
                served,
                "native tool-loop budget spent; refusing further calls this turn"
            );
            return ToolOutcome::refused(format!(
                "This turn's tool budget of {} calls is spent. Do not call \
                 another tool. Answer from the data you already have, and say \
                 plainly which data you could not gather.",
                self.budget
            ));
        }

        // Only a name the turn offers runs, the check the in-process loop
        // makes (`function_dispatch::not_offered`), a clean room's narrower
        // offer included. A write the turn's member reads refuse passes this
        // check and reaches dispatch, which composes it in the turn's clean
        // room or, on a turn with none, refuses it naming the read that took
        // it away: the agent listed once, before a read made mid-turn, and
        // would otherwise read only "not found" (carnet#1511 call 25,
        // carnet#2041).
        let offered = self.offered(MemberReads::default()).await;
        if !offered.iter().any(|schema| schema.name == tool_name) {
            warn!(
                target: "notify",
                event = "messaging.tool_call_refused",
                tenant_id = %self.tenant_id,
                channel = NATIVE_PROTOCOL,
                tool_name = tool_name,
                reason = "not_offered",
                "the agent called a tool this turn did not offer; refusing it"
            );
            let reason = function_dispatch::not_offered(tool_name, offered.len())
                .error
                .unwrap_or_else(|| format!("'{tool_name}' is not offered here"));
            self.note_state_refusal(tool_name, &reason);
            return ToolOutcome::refused(reason);
        }

        let request = UniversalRequest {
            tool_name: tool_name.to_owned(),
            parameters: chat_catalogue::chat_arguments(arguments.clone()),
            user_id: self.user_id.clone(),
            // The agent reached us over MCP, and this is what the charge and the
            // admin event are attributed to.
            protocol: NATIVE_PROTOCOL.to_owned(),
            tenant_id: Some(self.tenant_id.to_string()),
        };

        match timeout(LOOPBACK_TOOL_TIMEOUT, self.executor.execute_tool(request)).await {
            Ok(Ok(response)) => self.outcome_of(tool_name, response),
            Ok(Err(e)) => {
                warn!(
                    target: "notify",
                    event = "messaging.tool_call_refused",
                    tenant_id = %self.tenant_id,
                    channel = NATIVE_PROTOCOL,
                    tool_name = tool_name,
                    reason = "dispatch_failed",
                    error = %e,
                    "tool dispatch failed for the agent"
                );
                // A reconnect names the provider the athlete knows, the same
                // words `/mcp` answers with; never the backend.
                ToolOutcome::refused(
                    e.provider_auth_required_provider()
                        .map_or_else(|| e.to_string(), tool_handlers::provider_auth_required_text),
                )
            }
            Err(_) => {
                warn!(
                    target: "notify",
                    event = "messaging.tool_call_refused",
                    tenant_id = %self.tenant_id,
                    channel = NATIVE_PROTOCOL,
                    tool_name = tool_name,
                    reason = "platform_timeout",
                    timeout_secs = LOOPBACK_TOOL_TIMEOUT.as_secs(),
                    "loopback tool call hit the platform bound; refusing so the \
                     agent's turn continues instead of stalling"
                );
                ToolOutcome::refused(format!(
                    "The tool did not respond within {}s. Do not retry it this \
                     turn — answer from the data you already have and say which \
                     data you could not refresh.",
                    LOOPBACK_TOOL_TIMEOUT.as_secs()
                ))
            }
        }
    }
}

/// Opens a turn-scoped session on the process's loopback tool host.
///
/// Replaces the bridge that minted a per-turn JWT and pointed the subprocess
/// back at `/mcp`. The listener, the credential and its revocation are
/// embacle's now; what stays here is the tool surface and the executor.
pub struct HostedToolBridge {
    /// Bound on the first native turn, not at startup. Construction happens in
    /// a sync context, and a server that never calls tools natively should not
    /// hold a listener it never serves.
    host: OnceCell<ToolHost>,
    enabled: bool,
    tool_registry: Arc<ToolRegistry>,
    tool_runtime: Arc<dyn ToolRuntime>,
}

impl fmt::Debug for HostedToolBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostedToolBridge")
            .field("enabled", &self.enabled)
            .field("tool_registry", &self.tool_registry)
            .finish_non_exhaustive()
    }
}

impl HostedToolBridge {
    /// Build the bridge. The listener is bound on first use.
    #[must_use]
    pub const fn new(
        enabled: bool,
        tool_registry: Arc<ToolRegistry>,
        tool_runtime: Arc<dyn ToolRuntime>,
    ) -> Self {
        Self {
            host: OnceCell::const_new(),
            enabled,
            tool_registry,
            tool_runtime,
        }
    }

    /// The process's tool host, bound on first request.
    ///
    /// One listener on loopback with a kernel-assigned port: nothing to
    /// configure, and no collision between concurrent stacks on one machine.
    /// A bind failure yields `None` so the turn proceeds without tools rather
    /// than erroring — an agent that cannot reach data should say so.
    async fn host(&self) -> Option<&ToolHost> {
        self.host
            .get_or_try_init(|| async {
                let host = ToolHost::bind(ToolHostConfig {
                    // Namespaces the tools in the model's view, and is the
                    // prefix the agent reports them back under.
                    server_name: PLATFORM_MCP_SERVER_NAME.to_owned(),
                    // Served at `initialize`, which an opting-in agent folds
                    // into its SYSTEM prompt. That is the only route we have
                    // into the system layer of a CLI runner with no
                    // system-prompt flag — and without it the agent answers as
                    // the underlying model and the reply is withheld.
                    instructions: Some(IDENTITY_ANCHOR.to_owned()),
                    ..ToolHostConfig::default()
                })
                .await;
                if let Ok(ref h) = host {
                    info!(addr = %h.local_addr(), "tool host bound for native tool calling");
                }
                host
            })
            .await
            .map_err(|e: RunnerError| warn!(error = %e, "tool host could not bind; turn proceeds without tools"))
            .ok()
    }

    /// The surface [`McpBridgeProvider::open_tool_session`] opens for the
    /// turn `tools` describes.
    ///
    /// Its executor is bound to that turn's conversation, Guardian turn
    /// token, answering agent and clean-room writer.
    ///
    /// Separate from [`McpBridgeProvider::open_tool_session`] because that one
    /// hands the surface to embacle's host and returns only a session guard,
    /// which puts the binding out of reach of anything that does not speak
    /// MCP. The binding is what the blast-radius budgets are keyed on,
    /// so it is reachable on its own.
    #[must_use]
    pub fn turn_surface(&self, tools: &TurnTools<'_>) -> TurnToolSurface {
        self.surface(tools)
    }

    /// The surface the turn `tools` describes, bounded to its budget.
    ///
    /// Its executor is the turn's own ([`TurnTools::executor`]), carrying its
    /// grant, role, conversation, Guardian turn token, seat and answering
    /// agent. They are bound because none can be inherited here:
    /// `UniversalToolExecutor::new` reads them from the task-locals scoped
    /// around a tool body, and this runs in the pipeline task. Without the
    /// turn token every loopback call would mint its own turn key and start
    /// from a virgin budget. This is also why the signed conversation claim
    /// the old bridge put in its JWT is no longer needed: the value never
    /// leaves the process.
    ///
    /// The turn's transport, by contrast, IS inherited: the turn service
    /// scopes it around the whole turn (carnet#724), so the executor reads it
    /// here and carries it onto the loopback task its calls run on.
    fn surface(&self, tools: &TurnTools<'_>) -> TurnToolSurface {
        let turn = tools.turn();
        TurnToolSurface {
            // The turn's own listing, the one its declarations list from.
            listing: tools.listing().clone(),
            ..TurnToolSurface::new(
                self.tool_registry.clone(),
                Arc::new(tools.executor(self.tool_runtime.clone())),
                turn.user_id.to_owned(),
                turn.tenant_id,
                turn.budget,
                turn.seat,
                turn.switched_off.clone(),
            )
        }
    }
}

#[async_trait]
impl McpBridgeProvider for HostedToolBridge {
    async fn open_tool_session(&self, tools: &TurnTools<'_>) -> Option<ToolSession> {
        if !self.enabled {
            return None;
        }
        let host = self.host().await?;

        let surface = Arc::new(self.surface(tools));
        Some(host.open_session(surface))
    }
}
