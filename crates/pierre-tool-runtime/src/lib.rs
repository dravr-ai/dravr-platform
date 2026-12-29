// ABOUTME: Tool execution scaffolding — McpTool trait, ToolExecutionContext, ToolRuntime, ToolRegistry
// ABOUTME: Batch B extraction; tool implementations + protocol envelopes stay in pierre-server
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pierre Tool Runtime
//!
//! Scaffolding crate for tool execution infrastructure shared across the
//! Pierre platform.
//!
//! ## What lives here
//!
//! - [`capabilities::PROVIDER_READ`] — the capability set shared by the
//!   provider-backed read tools, on dravr-tronc's `ToolCapabilities`.
//! - [`ToolSelectionService`] — per-tenant tool filtering that combines
//!   global env-driven disabling, plan restrictions, and admin-configured
//!   per-tenant overrides into a single effective tool list with LRU caching.
//! - [`McpTool`] trait — the canonical interface every tool implements.
//! - [`ToolExecutionContext`] — request-scoped context handed to each tool
//!   (user, tenant, narrow runtime façade, auth method).
//! - [`runtime::ToolRuntime`] — narrow service façade the context exposes;
//!   pierre-server's `ServerContext` implements it.
//! - [`registry::ToolRegistry`] — central registry with capability-based
//!   filtering, schema generation, and execution dispatch.
//! - [`decorators::AuditedTool`] — wrapping decorator that logs every tool
//!   invocation for audit/security tracking.
//!
//! ## What still lives in pierre-server
//!
//! - `tools::implementations::*` — most concrete tools (~17k LOC). The
//!   clean-leaf categories `admin`, `agents`, `mobility` have moved into
//!   [`implementations`] here; pierre-server re-exports them via a shim so
//!   `crate::tools::implementations::{admin,agents,mobility}` paths stay
//!   stable for the registry-builtin wiring and tests.
//! - `tools::protocol::*` — JSON-RPC envelope, executor, auth, format helpers.
//! - `tools::registry_builtin::register_builtin_tools` — wires the
//!   `super::implementations::*` modules into a [`registry::ToolRegistry`]
//!   instance at startup.
//! - `mcp::resources::ServerContext` — the canonical DI container that
//!   implements [`runtime::ToolRuntime`].
//!
//! ## What's *not* here
//!
//! Tool *I/O value types* (`ToolResult`, `ToolNotification`, `NotificationType`)
//! live in [`pierre_tools_core`]; the two crates compose to form the complete
//! pluggable surface.

#![deny(unsafe_code)]
#![warn(missing_docs)]

/// Background historical-activity backfill (deep `after` never reads inline).
///
/// Gated to match its only consumer, the `tools-data` `data` module — without
/// it the whole module is dead-code when the crate is built as a dependency
/// that doesn't enable `tools-data` (e.g. under per-crate preflight clippy).
#[cfg(feature = "tools-data")]
pub mod activity_backfill;
/// The sweep that re-runs the backfills an instance died holding; gated with
/// the module whose job rows it claims.
#[cfg(feature = "tools-data")]
pub mod activity_backfill_resume;
/// The one store of activity detail reads.
pub mod activity_detail_store;
/// Shared provider activity fetching (used by group snapshots + agent recs).
pub mod activity_fetch;
/// The one aggregator: every count, distance or time over a period, from one read of the store.
pub mod activity_query;
/// What a model may see of provider data under each provider's AI policy.
pub mod ai_view;
/// The weekly promotion of one athlete's training anchors.
///
/// Gated with the physiology tools (`tools-config`), whose writer it saves
/// through.
#[cfg(feature = "tools-config")]
pub mod anchor_promotion;
/// The MCP behaviour hints every tool declares (carnet#1198).
pub mod annotations;
pub mod capabilities;
/// Nightly capture refresh — the actor behind the capture-staleness reader.
pub mod capture_sweep;
/// The tool declarations a chat turn sends, and their wire size (carnet#1196).
pub mod chat_catalogue;
/// The clean-room writer a held write is composed by (carnet#2041).
pub mod clean_room;
/// Which members the coach tools show the AI assistant a human coach connects (carnet#1511).
#[cfg(feature = "tools-groups")]
pub mod coach_assistant;
/// Whose training a group view built from every member's shows its viewer:
/// for the group's coach, each member gated and on their record (carnet#1445)
#[cfg(feature = "tools-groups")]
pub mod coach_group_view;
/// The coach roster both the agent tool and the coach REST read project from.
#[cfg(feature = "tools-groups")]
pub mod coach_roster;
/// Which tools a group's coach may call in their own group (carnet#742).
pub mod coach_seat;
pub mod commitment_refresh;
/// The AI consents a turn offers as switches under its reply, and their per-turn store (carnet#1968).
pub mod consent_offers;
pub mod context;
/// Conversions wiring host tool types onto the tronc MCP tool trait surface.
pub mod conversions;
pub mod decorators;
/// Tools the deployment is not configured to answer with, left out of an external listing
pub mod deployment_tools;
/// Holds a thread opened from an activity to that activity's terms (carnet#769)
pub mod derived_content;
/// The past calendar sessions another source shows done, for a planned read (carnet#2069)
#[cfg(feature = "tools-data")]
pub mod done_elsewhere;
/// The envelope findings a turn's writes reported, and their per-turn store (carnet#1495).
pub mod envelope_notices;
/// The words of one envelope finding and of a session's anchor, shared by the
/// notice and the coach's family editor (carnet#1515).
pub mod envelope_words;
/// Tools Dravr's own surfaces list and run, kept from external callers but an admin holding `admin`.
pub mod first_party_tools;
/// Stale-while-revalidate activity cache backing the group member snapshots
#[cfg(feature = "tools-groups")]
pub mod group_activity_cache;
/// Batch fitness snapshot fetcher for group coaching context
#[cfg(feature = "tools-groups")]
pub mod group_fitness;
/// The Guardian: dispatch-time per-turn budget guard + the absorbed tenant
/// tool-disable allowlist, interposed at the universal execution chokepoint.
pub mod guardian;
/// Streaming Copilot ACP turn execution, feeding the turn-event sink.
#[cfg(feature = "client-chat")]
pub mod headless_stream;
pub mod implementations;
/// The incomplete-window signal and its per-turn store (carnet#1481).
pub mod incomplete_window;
/// The note on a result whose caller owes the Terms and is only asked for them (carnet#1081).
mod legal_notice;
/// The missed-session check of one coached athlete, read for To handle and the morning brief (carnet#1792)
#[cfg(feature = "tools-data")]
pub mod missed_session_check;
/// An athlete's own break check, read as themselves under their grant (carnet#1793)
#[cfg(feature = "tools-data")]
pub mod own_break_check;
/// The seam a chat tool asks a question again through, in its asker's private place (carnet#2048)
pub mod private_asker;
/// The gate streamed reply text crosses on its way to the turn sink: canary
/// and `<tool_call>` filtering, and the retraction of text that is not the reply
#[cfg(feature = "client-chat")]
pub mod prose_stream;
/// Universal protocol envelope (types, executor, auth, format, provider helpers, handlers)
pub mod protocol;
/// Protocol conversion + universal request/response re-exports
pub mod protocols;
/// Whose data a read tool reads: the caller's own or a coached athlete's (carnet#1387).
pub mod read_subject;
/// Throttled retry of a signed-in session flagged `needs_reauth`.
pub mod reauth_retry;
/// The served-without-a-provider signal and its per-turn store.
pub mod reconnect;
pub mod registry;
/// Fits a tool reply under the token budget MCP clients enforce
mod reply_budget;
/// The note on a result whose caller writes the reply Dravr does not check.
mod reply_check;
/// Single-flight slots for background activity-cache revalidations.
pub mod revalidation;
/// The shared store a discovered or composed route's line is read back from by its `route_ref`.
pub mod route_store;
pub mod runtime;
/// The capability -> OAuth scope derivation and the check the chokepoint reads.
pub mod scopes;
/// Guardian security classification: the blast-radius axis every tool declares
/// (`SecurityLabels` + the `RuntimeTool` supertrait) for the dispatch-time guard.
pub mod security;
/// An athlete's recorded training days, read for the checks that score them
#[cfg(feature = "tools-data")]
mod session_days;
/// Checks with Strava what its push events said is gone, and erases only what Strava confirms;
/// gated with the sweep that runs it
#[cfg(feature = "tools-data")]
mod strava_claims;
#[cfg(feature = "tools-data")]
pub use session_days::stored_sport_profile;
/// Refusals the conversation's state caused, kept from replaying as facts (carnet#2041).
pub mod state_refusal;
/// How a curable step-up refusal says the athlete approves: re-authorize, or in the Dravr app (carnet#1833).
pub mod step_up_ask;
/// An admin's support session through their own assistant over MCP and A2A (carnet#1511)
pub mod support_session;
/// Cooperative cancel flag for tool calls running behind an MCP task handle.
pub mod task_cancellation;
/// The one-time repair giving a profile row the origin of the coach's or
/// app's anchor its threshold mirrors (carnet#2155).
#[cfg(feature = "tools-config")]
pub mod threshold_origin_repair;
/// The one predicate deciding which tools a caller is offered and may call: scope, transport, role (carnet#1511).
pub mod tool_access;
/// What each registered tool reads: its data class, streams and written text.
pub mod tool_data;
pub mod tool_progress;
/// Daily CTL/ATL/TSB rollup, sourced from the durable activity cache.
pub mod training_history_compute;
/// The destructive charge a chat turn's call gives back when it wrote nothing destructive (carnet#1702, carnet#1841).
pub mod turn_end;
/// What each tool a chat turn calls is doing, as the step key every client reads (carnet#1887).
pub mod turn_step;
/// The per-turn store a headless turn's signals leave the ACP loopback through.
mod turn_store;
/// The tools an outside caller's chat turn ran, kept per turn (carnet#1543).
pub mod turn_tools;

/// Request construction and the provider call for the text-simulation CLI tool loop
#[cfg(feature = "client-chat")]
pub mod cli_loop;
/// The answer a turn writes after its tool budget ran out.
#[cfg(feature = "client-chat")]
mod closing_answer;
/// Tool execution strategies for multi-turn LLM chat (API, headless, CLI modes).
///
/// Three strategies share the same MCP executor infrastructure:
/// - `run_api_tool_loop`: native function calling (Gemini, Groq)
/// - `run_headless_tool_loop`: ACP-managed tool calling (Copilot Headless)
/// - `run_cli_tool_loop`: text-based `<tool_call>` blocks (CLI providers, and a
///   headless reply that wrote them instead of calling its tools natively)
#[cfg(feature = "client-chat")]
pub mod function_dispatch;
/// One streamed API tool-loop call to the chain head, its prose forwarded to the turn sink
#[cfg(feature = "client-chat")]
mod head_stream;
/// How a Copilot headless turn ends: a text tool call handed to the text
/// loop, a degenerate reply retried once, its tool round recorded, the
/// loopback's signals drained
#[cfg(feature = "client-chat")]
mod headless_finalize;
/// The calls a native tool round leaves in the conversation while the API loop runs
#[cfg(feature = "client-chat")]
mod native_history;
#[cfg(feature = "client-chat")]
mod prompt_projection;
#[cfg(feature = "client-chat")]
pub mod tool_execution;
/// One API tool-loop iteration's call to the chain head, routed per iteration
#[cfg(feature = "client-chat")]
mod tool_iteration;
/// The runtime fallback chain, re-created for the tool loops that converse
/// with the chain's head alone: quota cooldown, fall-through to the tail
#[cfg(feature = "client-chat")]
mod tool_loop_fallback;
/// Inputs and outputs shared by every tool loop strategy.
#[cfg(feature = "client-chat")]
pub mod tool_loop_io;
/// Timing, attribution and logging helpers shared by the tool loops
#[cfg(feature = "client-chat")]
mod tool_loop_telemetry;
#[cfg(feature = "client-chat")]
pub mod tool_results;
pub mod tool_selection;

pub use context::{AuthMethod, ToolExecutionContext};
pub use decorators::AuditedTool;
pub use dravr_tronc::mcp::tool::McpTool;
pub use guardian::Guardian;
pub use registry::ToolRegistry;
pub use runtime::ToolRuntime;
pub use security::{RuntimeTool, SecurityLabels};
pub use tool_selection::ToolSelectionService;
