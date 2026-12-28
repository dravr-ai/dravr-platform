// ABOUTME: Pure stage functions composed by the unified chat pipeline
// ABOUTME: Each submodule owns a single pipeline concern (prompt building, memory, guardrails, etc.)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Pipeline stages.
//!
//! Each stage is a small, independently-testable function with a narrow
//! input/output contract. [`super::run`] composes these in a fixed order;
//! per-surface behavior is gated by the capabilities on
//! [`super::SurfaceProfile`], never by reordering stages or adding
//! conditional branches inside stage bodies.
//!
//! Stages are grouped by the pipeline phase they belong to:
//!
//! - Prompt assembly: [`prompt_builder`], [`refresh`], [`memory`],
//!   [`introduction`]
//! - Pre-LLM preparation: [`prefetch`], [`compaction`]
//! - Post-LLM processing: `guardrails`, [`verification`]
//! - Lifecycle I/O: [`persistence`], [`command_persistence`]

/// First-use acronym expansion: gloss catalogued acronyms deterministically.
pub mod acronym_expansion;
/// Shape a `get_activities` list for a surface that folds it into prose.
pub mod activity_fold;
/// Per-turn `@handle` routing: an installed agent named in the message
/// answers that turn only.
pub mod agent_mention;
pub mod agent_session;
/// Stage 19.1 — the AI consent switches a reply carries under it (carnet#1968).
pub(crate) mod ai_consent;
/// Re-auth recovery: short-circuit a turn with a hosted-login URL.
pub mod auth_recovery;
/// The sender's calendars for the turn, placed like the clock (carnet#2035)
pub(crate) mod calendar_context;
/// Whether a turn's message is the athlete's own ask for data (capability
/// recovery's ungrounded trigger).
mod capability_ask;
/// The repair re-asks capability recovery sends, and when their reply replaces
/// the draft.
mod capability_reask;
/// Capability-failure recovery: verify a "my data access is broken" claim
/// with a real fetch, then re-ask with the data or route to re-auth.
pub mod capability_recovery;
/// Capability recovery's one re-ask, with every tool loaded, of a "no tool"
/// answer given before the agent saw its whole tool list (carnet#2041).
pub(crate) mod capability_retry;
/// Subject-routed capability recovery: an ask about a roster peer is
/// adjudicated with that peer's data, never the requester's.
pub mod capability_subject;
/// The clean-room writer: a write the turn's reads of other members hold,
/// composed apart from them (carnet#2041).
pub(crate) mod clean_room;
/// Slash-command turns written to the transcript — and kept out of prompts.
pub mod command_persistence;
/// Open athlete commitments rendered into the agent's system prompt.
pub mod commitments;
pub mod compaction;
/// Deterministic completion for the calibration interview — the facts-landed
/// check and the platform-rendered wrap-up.
pub mod completion;
/// The athlete's dead provider connections, read once when the turn starts.
pub(crate) mod dead_connection;
/// Turns the platform answers itself, without the LLM.
pub mod deterministic_reply;
/// Which reply an athlete disputes and what they supplied, for the figure count.
mod disputed_claims;
/// Stage 15.8 — the envelope notice: what the envelope check found on this turn's sessions.
pub(crate) mod envelope_notice;
/// The group a turn's prompt carries: the cards its sender may read.
#[cfg(feature = "tools-groups")]
pub mod group_context;
/// Whether a group turn's sender is the group's coach, not an athlete in it.
pub(crate) mod group_subject;
/// Guardian-denied recovery: short-circuit a turn with a localized reply saying
/// what went through when the runtime Guardian blocked a tool in enforce mode.
pub(crate) mod guardian_denied;
/// Admin-configured text guardrails applied to the assistant reply.
pub(crate) mod guardrails;
/// What of a conversation's loaded history a turn may read.
pub(crate) mod history_scope;
/// Agent introduction: an agent names itself and its role the first time it
/// answers in a thread.
pub mod introduction;
pub mod memory;
pub mod onboarding;
/// What the athlete asked for mid-walk, lifted out of the reply's `dravr-parked` fence (carnet#1938).
pub(crate) mod parked_requests;
/// Peer-mention grounding: a turn naming a roster member fetches their data.
pub mod peer_grounding;
pub mod persistence;
/// Stage 15.7 — the workout_plan block on the turn that saved a plan.
pub mod plan_block;
pub mod platform_grounding;
/// The platform's own message framings, and their defang for athlete text.
pub mod platform_markers;
/// Post-LLM content processing: canary scan, guardrails, verification, hook.
pub mod post_process;
pub mod prefetch;
/// Prompt assembly: agent/default → provider/group/memory → canary → messages.
pub mod prompt_assembly;
pub mod prompt_builder;
/// The caveat on a reply the provider truncated or filtered.
pub(crate) mod provider_stop;
/// The model's quick replies, lifted out of its reply's `dravr-actions` fence (carnet#1486).
pub(crate) mod quick_replies;
pub mod refresh;
/// The replay window a turn's history and its member reads are bounded by
/// (carnet#2041).
pub(crate) mod replay_window;
/// The language a platform note appended to a reply is written in.
pub(crate) mod reply_locale;
/// Whose data a coach reply may show: the roster tools and the coach's roster scope.
pub(crate) mod roster_reads;
/// What a turn is told about its sender's routines, and the offer cue (carnet#1793).
pub(crate) mod routine_context;
/// The model's routine proposal, lifted out of its reply's `dravr-routine` fence (carnet#1793).
pub(crate) mod routine_draft;
/// The note a reply carries once when a science change moved numbers the athlete saw (carnet#1718).
pub(crate) mod science_note;
/// Whether a reply owes the Garmin attribution line: the turn's provenance and whether the model answered.
pub(crate) mod source_attribution;
/// A coach's thread bound to one athlete: the gates re-run, then the athlete's coach view (carnet#1070).
pub(crate) mod subject_athlete;
/// The turn subject's own athlete context (prompt stages 7d–7f.1).
pub mod subject_context;
/// Pre-dispatch prep + multi-turn tool execution loop.
pub mod tool_dispatch;
/// Older tool output replays as a stub naming the tool and its size.
pub(crate) mod tool_output_replay;
/// The turn clock, sent after the cache breakpoints (carnet#895).
pub mod turn_clock;
/// What the peer-claim verifier may treat as evidence: platform-framed data only.
mod turn_evidence;
/// Post-turn memory extraction, recorded before it runs
pub mod turn_extraction;
/// A turn's tool surface, built once: its executor, its offered set, which tools load.
pub mod turn_tools;
/// The unit system the reader writes in (prompt stage 7b.1).
pub mod units;
#[cfg(feature = "tools-verification")]
pub mod verification;
/// Inline visual blocks lifted out of a reply's prose.
pub mod viz_blocks;
pub mod viz_route;
/// The compiled JSON-schema validators inline visual blocks are checked against.
pub mod viz_schema;
