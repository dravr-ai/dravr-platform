// ABOUTME: Tier 1 conversation compaction — keep long conversations under the context window
// ABOUTME: Pre-flight token count, summarize oldest turns, fall back to sliding window above emergency
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Conversation Compaction
//!
//! Implements the Tier 1 harness compactor described in the coaching harness
//! architecture gist. On every turn the pipeline estimates how big the
//! prompt is about to be, compares it against the model's context window,
//! and takes one of three actions:
//!
//! 1. **Under the warn threshold and within the message cap** — do nothing.
//! 2. **Between the warn and emergency thresholds OR over the message cap** —
//!    summarize the oldest N
//!    turns via the LLM, persist a [`CompactionBlock`], and replace those
//!    turns in the outgoing [`ChatMessage`] vector with a single system
//!    message. The block is re-injected on later turns by
//!    `build_llm_messages_with_blocks`, so summarized context survives instead
//!    of being lost. The message cap routes here too (rather than dropping)
//!    because it is an under-estimation backstop, not a reason to lose history.
//! 3. **Above the emergency threshold** — sliding-window
//!    fallback: drop the oldest turns outright. This is the one place there is
//!    no budget for a summarizer LLM call before the window would overflow, and
//!    the backstop when summarization can't shrink an over-cap thread. When the
//!    token cliff or a kept-out oldest run (carnet#1158) sends a thread here,
//!    the cut lands at `PERSISTED_SLIDE_BUDGET_PERCENT` of the warn budget
//!    and is persisted as an omitted-turns block carrying only
//!    `OMITTED_TURNS_NOTE`, so later turns load only what follows it instead
//!    of reloading the dropped rows and sliding again on every turn.
//!
//! The service intentionally takes a `&mut Vec<ChatMessage>` rather than
//! rebuilding the message list from scratch — the caller owns prompt
//! assembly and the compactor just edits the slice.

use core::iter::once;
use core::ops::Range;
use pierre_providers::ai_scope;
use std::fmt;
use std::sync::Arc;

use pierre_core::config::CompactionConfig;
use pierre_core::constants::oauth_providers::{names_kept_out_source, union_consent_sources};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_core::narration::scrub_replayed_narration;
use pierre_core::tokens::estimate_context_tokens;
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::{HarnessMemoryRepository, InsertCompactionBlockParams};
use pierre_llm::call_record::{complete_recorded, LlmCallRecorder};
use pierre_llm::stage::LlmStage;
use pierre_llm::{ChatMessage, ChatRequest, MessageRole};
use pierre_memory::CompactionBlock;
use tracing::{info, warn};

use pierre_llm::ChatProvider;

/// Prefix used on compaction summary messages so the UI can render them as
/// "earlier conversation summary" callouts.
pub const COMPACTION_MARKER: &str = "[pierre:compaction]\n";

/// The summary an omitted-turns block carries: the cut point an emergency
/// slide persists over the turns it dropped.
///
/// Fixed text and nothing drawn from the rows it covers, so a block over rows
/// kept out of the agent's memory carries none of their content (carnet#1158)
/// and names no consent. It replays under [`REPLAYED_SUMMARY_PREFIX`] like any
/// block, which tells the model earlier turns exist without restating them.
const OMITTED_TURNS_NOTE: &str = "Earlier turns of this conversation were omitted to keep \
     it within the context window. Nothing from them is carried here.";

/// Share of the warn budget, in percent, the history keeps after a slide that
/// persists its cut point.
///
/// The budget counts history only. Cutting to the warn budget itself would
/// leave the system prompt on top of a full warn budget of history, so every
/// following turn would cross the emergency line, slide again, move the
/// history start and defeat the provider's prompt cache. At 60% a system
/// prompt under the remaining 40% of warn lands the next prompt below the
/// warn line, and the next turns add to a stable history start; the
/// ~30k-token production system prompt leaves about 84k against the 89.6k
/// warn line.
const PERSISTED_SLIDE_BUDGET_PERCENT: u32 = 60;

/// Which bound sent the thread to the sliding-window drop.
///
/// Only the log distinguishes these, and that is the point: one shared message
/// reporting `tokens`/`window` on all three sent admins looking at the token
/// cliff while the message cap was what actually breached (registre#198).
#[derive(Debug, Clone, Copy)]
enum SlideReason {
    /// The prompt crossed the emergency token threshold.
    TokenCliff,
    /// Over `max_messages` and nothing could be summarized.
    MessageCapBackstop,
    /// A summary was attempted and did not come back usable.
    SummarizationFailed,
    /// Every row of the oldest run is kept out of summaries (carnet#1158).
    KeptOutOfSummaries,
}

/// A contiguous run of dropped history rows one omitted-turns block covers.
struct OmittedRun<'ids> {
    /// First persisted row id of the run.
    first_id: &'ids str,
    /// Last persisted row id of the run.
    last_id: &'ids str,
    /// Index in the prompt of the run's first message.
    start: usize,
    /// Index in the prompt of the run's last message, inclusive.
    end: usize,
    /// Token estimate of the run's messages.
    original_tokens: u32,
}

/// Fewest real turns worth summarizing into a block.
///
/// A user turn and its reply. Below that there is no exchange — a lone turn
/// summarized on its own costs an LLM call to say what the row already said.
const MIN_COMPACTABLE_RUN: usize = 2;

/// Framing prefix carried by a compaction summary on the wire.
///
/// Summaries ride in a `User` message rather than a `System` one — see the
/// one-system-message invariant in
/// [`build_llm_messages`](../../pierre_chat_pipeline/stages/prompt_builder/index.html) —
/// so the model needs to be told the text is recovered history and not
/// something the athlete just said. Used by both the same-turn splice
/// ([`ConversationCompactor::apply_summary`]) and the later-turn replay in
/// `prompt_builder`, so one summary reads identically on the turn it is
/// created and on every turn after it.
///
/// Distinct from [`COMPACTION_MARKER`], which is a UI render artifact and is
/// deliberately kept off the wire.
pub const REPLAYED_SUMMARY_PREFIX: &str = "[Earlier conversation summary — recovered context, \
     not a new message from the athlete]\n";

/// Outcome of a compaction attempt.
#[derive(Debug, Clone)]
pub enum CompactionOutcome {
    /// Prompt fit under the warn threshold — no change applied.
    NoOp {
        /// Estimated total prompt size in tokens.
        estimated_tokens: u32,
    },
    /// Oldest turns summarized into a persisted compaction block.
    Summarized {
        /// Estimated prompt tokens before the compactor ran.
        estimated_tokens_before: u32,
        /// Estimated prompt tokens after the compactor replaced the range.
        estimated_tokens_after: u32,
        /// Persisted block describing what was compacted, boxed: the other
        /// outcomes carry three numbers.
        block: Box<CompactionBlock>,
    },
    /// Emergency sliding window — oldest turns dropped without summarization.
    SlidingWindow {
        /// Estimated prompt tokens before the fallback triggered.
        estimated_tokens_before: u32,
        /// Estimated prompt tokens after the oldest turns were dropped.
        estimated_tokens_after: u32,
        /// Number of messages cut from the head of the non-system slice. A
        /// slide that persists its cut puts one omitted-turns note in place of
        /// each persisted run and keeps the summaries spliced inside the cut,
        /// so the prompt can shrink by fewer messages than this.
        dropped: usize,
        /// The omitted-turns blocks persisted over the dropped rows, one per
        /// contiguous run of them; empty when the slide persists no cut.
        omitted: Vec<CompactionBlock>,
    },
}

impl CompactionOutcome {
    /// Returns the summary block if the outcome persisted one. A slide's
    /// omitted-turns blocks are in [`Self::SlidingWindow`]'s `omitted`.
    #[must_use]
    pub fn block(&self) -> Option<&CompactionBlock> {
        match self {
            Self::Summarized { block, .. } => Some(&**block),
            Self::NoOp { .. } | Self::SlidingWindow { .. } => None,
        }
    }
}

/// Message range inside the LLM message vector that the compactor will
/// collapse. The vector is always laid out as
/// `[system_prompt?, role:user/assistant/system*...]` so the system prompt
/// at index 0 (if any) is preserved.
struct CompactRange {
    /// Inclusive start index in `llm_messages` of the first turn to compact.
    start: usize,
    /// Exclusive end index.
    end: usize,
}

/// Metadata about which history records the compacted range corresponds to.
///
/// `first_id` / `last_id` borrow from the caller's `source_ids` slice — the
/// first and last real history-row id within the compacted range (skipping
/// `None` entries such as the system prompt).
struct HistoryRange<'a> {
    first_id: &'a str,
    last_id: &'a str,
    /// Token estimate of the raw turns being replaced.
    original_tokens: u32,
}

/// Everything needed to call the summarizer LLM and persist the result.
///
/// Built once by [`ConversationCompactor::plan_summary`] so the LLM call
/// site doesn't hold any borrow on the message vector.
struct SummaryPlan {
    /// Concatenated `role: content` text of the compacted range, fed to the LLM.
    combined: String,
    /// Index range inside the LLM message vector that will be replaced.
    range: CompactRange,
    /// First persisted message ID covered by the block.
    first_id: String,
    /// Last persisted message ID covered by the block.
    last_id: String,
    /// Approximate token count of the raw turns being replaced.
    original_tokens: u32,
    /// The AI-consent keys of the rows summarized (carnet#1157).
    ai_consent_sources: Vec<String>,
}

/// The conversation compactor.
///
/// Stateless beyond its [`CompactionConfig`]; the LLM and DB handles are
/// passed per call so the same service can be invoked from both the route
/// handler and the messaging pipeline without rebuilding.
#[derive(Debug)]
pub struct ConversationCompactor {
    config: CompactionConfig,
}

impl ConversationCompactor {
    /// Build a compactor with the given tuning.
    #[must_use]
    pub const fn new(config: CompactionConfig) -> Self {
        Self { config }
    }

    /// Evaluate the prompt and compact if needed.
    ///
    /// # Errors
    ///
    /// Returns the persistence error if inserting the compaction block fails.
    /// LLM summarization failures are converted to sliding-window fallback
    /// with a warning log rather than propagated — losing precise summaries
    /// is better than failing an entire turn.
    pub async fn compact_if_needed<R: HarnessMemoryRepository + ?Sized>(
        &self,
        mut ctx: CompactionContext<'_, R>,
    ) -> AppResult<CompactionOutcome> {
        let before = estimate_messages_tokens(ctx.llm_messages);
        let over_messages = non_system_count(ctx.llm_messages) > self.config.max_messages;

        match decide_action(
            before,
            over_messages,
            self.config.warn_tokens(),
            self.config.emergency_tokens(),
        ) {
            CompactionAction::Slide => Ok(self
                .slide_and_mark(&mut ctx, before, SlideReason::TokenCliff)
                .await),
            CompactionAction::NoOp => Ok(CompactionOutcome::NoOp {
                estimated_tokens: before,
            }),
            CompactionAction::Summarize => {
                // Summarize the oldest turns into a durable block (re-injected
                // on later turns by `build_llm_messages_with_blocks`) instead of
                // raw-dropping, so the thread keeps its context. `try_summarize`
                // already falls back to sliding on an LLM error. If it returns
                // `NoOp` (too few real turns to compact) while we are still over
                // the message cap, slide as the backstop. A summary that did run
                // can leave the turn over the cap: it removes at most
                // `summarize_oldest_n` rows per turn.
                let outcome = self.try_summarize(&mut ctx, before).await?;
                // The backstop still exists, but it is genuinely a last resort
                // rather than the live
                // path. `pick_range` truncates a short run instead of aborting
                // on it, so `NoOp` here means there really was nothing to
                // summarize, and the log says so.
                if over_messages && matches!(outcome, CompactionOutcome::NoOp { .. }) {
                    Ok(self.run_emergency_sliding(
                        ctx.llm_messages,
                        before,
                        SlideReason::MessageCapBackstop,
                    ))
                } else {
                    Ok(outcome)
                }
            }
        }
    }

    /// Log why the sliding window runs, naming the bound that breached.
    ///
    /// This warned "above emergency threshold" with `tokens` and `window` on
    /// every path, including the message-cap backstop — so an admin reading
    /// `tokens=25118, window=1000000` on a jammed thread saw compaction
    /// misfiring on a prompt at 2.5% of its window and had no way to reach
    /// the real cause (registre#198). Every line now carries every bound and
    /// says which one ran it; the rows kept out of summaries are expected,
    /// so that one is not a warning (carnet#1158).
    fn log_slide(&self, llm_messages: &[ChatMessage], before: u32, reason: SlideReason) {
        let message = match reason {
            SlideReason::TokenCliff => {
                "Conversation above the emergency token threshold — sliding window fallback; \
                 the dropped turns are persisted as omitted"
            }
            SlideReason::MessageCapBackstop => {
                "Over the message cap and nothing could be summarized — sliding window \
                 backstop; history is dropped without a compaction block"
            }
            SlideReason::SummarizationFailed => {
                "Summarization did not produce a usable block — sliding window fallback"
            }
            SlideReason::KeptOutOfSummaries => {
                "The oldest turns are kept out of summaries — sliding window; the dropped \
                 turns are persisted as omitted"
            }
        };
        let non_system = non_system_count(llm_messages);
        if matches!(reason, SlideReason::KeptOutOfSummaries) {
            info!(
                tokens = before,
                window = self.config.window_tokens,
                non_system_count = non_system,
                max_messages = self.config.max_messages,
                "{message}"
            );
        } else {
            warn!(
                tokens = before,
                window = self.config.window_tokens,
                non_system_count = non_system,
                max_messages = self.config.max_messages,
                "{message}"
            );
        }
    }

    /// Emergency sliding-window fallback. Drops the oldest turns and
    /// returns the resulting outcome.
    fn run_emergency_sliding(
        &self,
        llm_messages: &mut Vec<ChatMessage>,
        before: u32,
        reason: SlideReason,
    ) -> CompactionOutcome {
        self.log_slide(llm_messages, before, reason);
        let dropped = self.sliding_window(llm_messages);
        let after = estimate_messages_tokens(llm_messages);
        CompactionOutcome::SlidingWindow {
            estimated_tokens_before: before,
            estimated_tokens_after: after,
            dropped,
            omitted: Vec::new(),
        }
    }

    /// Sliding window that persists its cut point: the token cliff and a
    /// kept-out oldest run (carnet#1158).
    ///
    /// Both recur on every later turn unless the dropped rows stay dropped. A
    /// failed summary may succeed next turn, and the message-cap backstop
    /// found nothing to summarize, so those two slide through
    /// [`Self::run_emergency_sliding`] and leave the rows for a later summary.
    ///
    /// Cuts to [`PERSISTED_SLIDE_BUDGET_PERCENT`] of the warn budget, then
    /// writes one omitted-turns block per contiguous run of dropped history
    /// rows. A run stops at a spliced summary (a `None` source id): a block
    /// spanning an earlier block's rows would overlap it, and the read side
    /// keeps the earlier block and skips the overlapping one, which would leave
    /// the dropped rows to reload on the next turn.
    ///
    /// The block is written only when `source_ids` is index-aligned with the
    /// messages, as [`Self::plan_summary`] requires; otherwise the turn still
    /// slides and nothing is anchored. A write failure is logged and the turn
    /// keeps its slide: the next turn then reloads the rows and slides again.
    ///
    /// This turn's prompt then reads as the next turn's will: each persisted
    /// run gives way to its omitted-turns note, rendered as the replay renders
    /// a block, and a summary spliced inside the cut stays in place, since the
    /// next turn splices it again. The prompt prefix therefore does not change
    /// between this turn and the next, and the model is told on this turn too
    /// that earlier turns were omitted.
    async fn slide_and_mark<R: HarnessMemoryRepository + ?Sized>(
        &self,
        ctx: &mut CompactionContext<'_, R>,
        before: u32,
        reason: SlideReason,
    ) -> CompactionOutcome {
        self.log_slide(ctx.llm_messages, before, reason);
        let budget = persisted_slide_budget(&self.config);
        let system_count = leading_system_count(ctx.llm_messages);
        let dropped = slide_drop_count(ctx.llm_messages, &self.config, budget);
        let source_ids: &[Option<String>] = ctx.source_ids;
        let aligned = source_ids.len() == ctx.llm_messages.len();
        let cut = system_count..system_count + dropped;
        let runs = if aligned {
            omitted_runs(source_ids, ctx.llm_messages, cut.clone())
        } else {
            if dropped > 0 {
                warn!(
                    source_ids = source_ids.len(),
                    messages = ctx.llm_messages.len(),
                    "Source ids out of step with the prompt — sliding without persisting the cut"
                );
            }
            Vec::new()
        };
        let persisted = persist_omitted(ctx, &runs).await;
        let replacement = if aligned {
            persisted_cut_replacement(ctx, cut.clone(), &runs, &persisted)
        } else {
            Vec::new()
        };
        ctx.llm_messages.splice(cut, replacement);
        let omitted: Vec<CompactionBlock> = persisted.into_iter().flatten().collect();
        let after = estimate_messages_tokens(ctx.llm_messages);
        info!(
            tokens_before = before,
            tokens_after = after,
            dropped,
            omitted_blocks = omitted.len(),
            "Sliding window cut persisted as omitted turns"
        );
        CompactionOutcome::SlidingWindow {
            estimated_tokens_before: before,
            estimated_tokens_after: after,
            dropped,
            omitted,
        }
    }

    /// Summarize the oldest N turns; on LLM failure, fall back to sliding
    /// window. Returns an error only if persisting the compaction block fails.
    async fn try_summarize<R: HarnessMemoryRepository + ?Sized>(
        &self,
        ctx: &mut CompactionContext<'_, R>,
        before: u32,
    ) -> AppResult<CompactionOutcome> {
        let Some(plan) = self.plan_summary(ctx) else {
            return Ok(CompactionOutcome::NoOp {
                estimated_tokens: before,
            });
        };
        // Every row of the range is kept out of summaries (carnet#1158):
        // there is nothing to summarize, and the rows are dropped instead,
        // the cut persisted so the next turn does not reload them.
        if plan.combined.is_empty() {
            return Ok(self
                .slide_and_mark(ctx, before, SlideReason::KeptOutOfSummaries)
                .await);
        }

        let summary = match summarize_turns(ctx, &plan.combined).await {
            Ok(s) => s,
            Err(e) => {
                warn!(error = %e, "Summarization failed; falling back to sliding window");
                return Ok(self.run_emergency_sliding(
                    ctx.llm_messages,
                    before,
                    SlideReason::SummarizationFailed,
                ));
            }
        };
        // A summary that scrubbed to empty (pure capability-failure/narration
        // content) must not persist: an empty block still COVERS its range on
        // read, silently deleting that history span. Treat it like a failed
        // summarization instead.
        if summary.is_empty() {
            warn!("Summary empty after narration scrub; falling back to sliding window");
            return Ok(self.run_emergency_sliding(
                ctx.llm_messages,
                before,
                SlideReason::SummarizationFailed,
            ));
        }

        self.apply_summary(ctx, plan, &summary, before).await
    }

    /// Pick the compaction range and gather the metadata needed to summarize.
    /// Returns `None` if there isn't enough history to compact.
    fn plan_summary<R: HarnessMemoryRepository + ?Sized>(
        &self,
        ctx: &CompactionContext<'_, R>,
    ) -> Option<SummaryPlan> {
        // `source_ids` is index-aligned with `llm_messages` as built by
        // `build_llm_messages`, and nothing mutates `llm_messages` between that
        // build and here on a compacting turn: the only pre-compaction mutator,
        // `inject_startup_context`, fires solely on the first turn
        // (`history_len == 1`), which never reaches the compaction thresholds.
        // This guard makes that invariant safe — if a future stage ever inserts
        // into `llm_messages` without updating `source_ids`, we skip compaction
        // this turn rather than anchor a block to the wrong rows.
        // `source_consents` is built beside `source_ids` and held to it the
        // same way.
        if ctx.source_ids.len() != ctx.llm_messages.len()
            || ctx.source_consents.len() != ctx.source_ids.len()
        {
            return None;
        }
        let range = self.pick_range(ctx.source_ids)?;
        let history_range =
            history_range_for(ctx.source_ids, ctx.llm_messages, range.start, range.end)?;
        // A row drawn from data kept out of the agent's memory is replaced
        // with the rest, but none of it reaches the summary (carnet#1158).
        let summarized = |i: usize| !names_kept_out_source(&ctx.source_consents[i]);
        let combined = extract_range_text(ctx.llm_messages, &range, summarized);
        let ai_consent_sources = (range.start..range.end)
            .filter(|i| summarized(*i))
            .fold(Vec::new(), |sources, i| {
                union_consent_sources(&sources, &ctx.source_consents[i])
            });
        Some(SummaryPlan {
            combined,
            range,
            first_id: history_range.first_id.to_owned(),
            last_id: history_range.last_id.to_owned(),
            original_tokens: history_range.original_tokens,
            ai_consent_sources,
        })
    }

    /// Persist the compaction block and splice the summary into `llm_messages`.
    async fn apply_summary<R: HarnessMemoryRepository + ?Sized>(
        &self,
        ctx: &mut CompactionContext<'_, R>,
        plan: SummaryPlan,
        summary: &str,
        before: u32,
    ) -> AppResult<CompactionOutcome> {
        let _ = self;
        let summary_tokens = i32::try_from(estimate_context_tokens(summary)).unwrap_or(i32::MAX);
        let original_tokens = i32::try_from(plan.original_tokens).unwrap_or(i32::MAX);

        let block = ctx
            .repo
            .insert_compaction_block(&InsertCompactionBlockParams {
                tenant_id: ctx.tenant_id,
                conversation_id: ctx.conversation_id,
                summary,
                summary_tokens,
                original_tokens,
                first_message_id: &plan.first_id,
                last_message_id: &plan.last_id,
                // Stamped with what the turn replayed into the summarized range (carnet#769).
                transport_policy: ai_scope::derived_policy(),
                // A block names no member itself: what it may be read by is
                // the union of the reads its covered rows carry, recorded on
                // those rows when they were written and never rewritten. Every
                // reader decides the block by them: the replay splices it only
                // over rows it replays, which stop before the first row
                // carrying a read the reader may not read, and the export
                // withholds it with any row it covers (carnet#1511 call 19,
                // design A18).
                about_user_id: None,
                // The keys of the rows it summarizes, so a withdrawal reaches
                // it (carnet#1157).
                ai_consent_sources: &plan.ai_consent_sources,
            })
            .await?;

        // `User`, not `System`: the live provider keeps only the first system
        // message and filters the rest, so a mid-list system summary never
        // reached the model at all. Framed with REPLAYED_SUMMARY_PREFIX — not
        // COMPACTION_MARKER, which is a UI-only render artifact — so the model
        // reads it as recovered history rather than as an athlete turn. The
        // summary in it goes through `summary_for_prompt`, the caller's replay
        // rendering, while the persisted block keeps the raw text.
        let rendered = format!(
            "{REPLAYED_SUMMARY_PREFIX}Earlier conversation summary ({} turns, ~{} → ~{} tokens):\n{}",
            plan.range.end - plan.range.start,
            original_tokens,
            summary_tokens,
            (ctx.summary_for_prompt)(summary),
        );
        replace_range(ctx.llm_messages, &plan.range, ChatMessage::user(&rendered));

        let after = estimate_messages_tokens(ctx.llm_messages);
        info!(
            tokens_before = before,
            tokens_after = after,
            summary_tokens,
            original_tokens,
            "Conversation compacted"
        );

        Ok(CompactionOutcome::Summarized {
            estimated_tokens_before: before,
            estimated_tokens_after: after,
            block: Box::new(block),
        })
    }

    /// Choose which range of `llm_messages` indices to compact.
    ///
    /// `source_ids` is index-aligned with `llm_messages`: `None` marks a
    /// non-history entry (the leading system prompt **and** any compaction
    /// summary spliced back in by `build_llm_messages_with_blocks`),
    /// `Some(id)` a real persisted turn. We anchor the compaction window on
    /// real turns only, which both preserves the system prompt and — crucially
    /// — never re-summarizes an already-injected summary (those carry `None`,
    /// so they fall outside the range).
    ///
    /// `start` is the first real turn. The window then extends over the
    /// *contiguous* run of real turns beginning there, up to
    /// `summarize_oldest_n` of them, and at least two more real turns must
    /// survive after it so the most recent user+assistant pair stays for the
    /// LLM to reply to.
    ///
    /// The run is truncated, never rejected. This used to abort outright when
    /// an injected summary's `None` fell inside the first `n` slots — and that
    /// is a state the pipeline reaches on its own and never leaves. A block
    /// covers exactly `n` emitted rows, so once its `first_message_id` scrolls
    /// out of the history window the head becomes `[None(system), Some x 1..n-1,
    /// None(summary), Some…]` and the `None` sits permanently inside the guard's
    /// range. Compaction succeeded once per conversation, created a block, and
    /// the block then jammed the compactor for good: 27 sliding-window
    /// fallbacks and zero successful compactions over three weeks of one live
    /// thread, with the athlete's corrections falling out of the window a few
    /// turns after he made them (registre#198).
    ///
    /// Compacting a short run is strictly better than compacting nothing: the
    /// alternative is `run_emergency_sliding`, which drops the same rows with
    /// no summary written at all.
    fn pick_range(&self, source_ids: &[Option<String>]) -> Option<CompactRange> {
        let n = self.config.summarize_oldest_n;

        // First real turn: skips the system prompt and any leading injected
        // summaries (all `None`).
        let start = source_ids.iter().position(Option::is_some)?;

        // The contiguous run of real turns from `start`, capped at `n`. A row
        // that carries a group member's read is covered like any other: the
        // block is read by the union of its covered rows' reads, each reader
        // decides it by them, and a thread where every reply carries one (a
        // coach's thread about an athlete, a group room) still compacts
        // rather than sliding its oldest turns away unsummarized
        // (registre#198; carnet#1511 design A18).
        let run_len = source_ids[start..]
            .iter()
            .take(n)
            .take_while(|id| id.is_some())
            .count();
        // Two real turns is the floor: a user turn and its reply. Below that
        // there is no exchange to summarize.
        if run_len < MIN_COMPACTABLE_RUN {
            return None;
        }
        let window_end = start.checked_add(run_len)?;
        if window_end > source_ids.len() {
            return None;
        }

        // Keep-the-last-pair rule: at least two real turns must remain after
        // the compaction window.
        let real_after = source_ids[window_end..]
            .iter()
            .filter(|id| id.is_some())
            .count();
        if real_after < 2 {
            return None;
        }

        Some(CompactRange {
            start,
            end: window_end,
        })
    }

    /// Sliding-window fallback: delegates to [`sliding_window_to_fit`].
    fn sliding_window(&self, llm_messages: &mut Vec<ChatMessage>) -> usize {
        sliding_window_to_fit(llm_messages, &self.config)
    }
}

/// What [`ConversationCompactor::compact_if_needed`] does this turn, decided
/// purely from the size signals so the routing is unit-testable without an LLM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionAction {
    /// Under every threshold — leave the prompt unchanged.
    NoOp,
    /// Summarize the oldest turns into a durable block (re-injected on later
    /// turns), preserving context.
    Summarize,
    /// Emergency drop of the oldest turns — reserved for the hard token cliff,
    /// where there is no budget for a summarizer LLM call before the prompt
    /// would overflow the window.
    Slide,
}

/// Decide the compaction action from the size signals. Pure; exposed for
/// integration tests.
///
/// The hard token cliff (`before >= emergency_tokens`) slides immediately — a
/// multi-second summarizer call risks overflowing the window first. Otherwise
/// an over-message thread OR a warn-band thread summarizes, persisting a durable
/// block rather than raw-dropping history: the message cap is an
/// under-estimation backstop, not a reason to lose context. Below every
/// threshold is a no-op.
#[must_use]
pub const fn decide_action(
    before: u32,
    over_messages: bool,
    warn_tokens: u32,
    emergency_tokens: u32,
) -> CompactionAction {
    if before >= emergency_tokens {
        CompactionAction::Slide
    } else if over_messages || before >= warn_tokens {
        CompactionAction::Summarize
    } else {
        CompactionAction::NoOp
    }
}

/// Count of non-system messages (the system prompt at index 0, if present, is
/// preserved and excluded from the message cap). Exposed for integration tests.
#[must_use]
pub fn non_system_count(messages: &[ChatMessage]) -> usize {
    messages
        .len()
        .saturating_sub(leading_system_count(messages))
}

/// 1 when `messages` opens on the system prompt, else 0.
fn leading_system_count(messages: &[ChatMessage]) -> usize {
    messages
        .first()
        .map_or(0, |m| usize::from(matches!(m.role, MessageRole::System)))
}

/// The history token budget a slide that persists its cut keeps:
/// [`PERSISTED_SLIDE_BUDGET_PERCENT`] of the warn budget.
fn persisted_slide_budget(config: &CompactionConfig) -> u32 {
    let warn = config.warn_tokens();
    u32::try_from(u64::from(warn) * u64::from(PERSISTED_SLIDE_BUDGET_PERCENT) / 100).unwrap_or(warn)
}

/// Drop the oldest non-system turns until the prompt fits within both the
/// message cap (`config.max_messages`) and the warn-level token budget.
///
/// Walks newest → oldest keeping turns until the next-older one would breach the
/// message cap or the token budget, then drops everything older — always
/// retaining at least the most recent user+assistant pair, and dropping at least
/// `config.sliding_drop_n` so a barely-over thread does not re-trigger emergency
/// on the next turn. Unlike a fixed-count drop, this bounds an already-ballooned
/// thread in a single pass. Returns the number of messages removed. Exposed for
/// integration tests.
pub fn sliding_window_to_fit(
    llm_messages: &mut Vec<ChatMessage>,
    config: &CompactionConfig,
) -> usize {
    let system_count = leading_system_count(llm_messages);
    let dropped = slide_drop_count(llm_messages, config, config.warn_tokens());
    llm_messages.drain(system_count..system_count + dropped);
    dropped
}

/// How many of the oldest non-system messages a slide to `token_budget` (and
/// the message cap) drops, by the rules [`sliding_window_to_fit`] documents.
fn slide_drop_count(
    llm_messages: &[ChatMessage],
    config: &CompactionConfig,
    token_budget: u32,
) -> usize {
    let system_count = leading_system_count(llm_messages);
    let total = llm_messages.len();
    let non_system = total.saturating_sub(system_count);
    let min_keep = non_system.min(2);
    let msg_cap = config.max_messages.max(min_keep);

    let mut kept = 0usize;
    let mut tokens = 0u32;
    let mut keep_start = total;
    for i in (system_count..total).rev() {
        let next_kept = kept + 1;
        let next_tokens = tokens.saturating_add(estimate_context_tokens(&llm_messages[i].content));
        if next_kept > min_keep && (next_kept > msg_cap || next_tokens > token_budget) {
            break;
        }
        kept = next_kept;
        tokens = next_tokens;
        keep_start = i;
    }

    // Nothing breached the bounds — the thread already fits, so drop nothing
    // (the `sliding_drop_n` floor only applies when we are actually trimming).
    let fit_dropped = keep_start.saturating_sub(system_count);
    if fit_dropped == 0 {
        return 0;
    }

    let max_droppable = non_system.saturating_sub(min_keep);
    fit_dropped.max(config.sliding_drop_n).min(max_droppable)
}

/// The contiguous runs of persisted history rows among `messages[range]`,
/// split at every non-history entry (a `None` source id: the system prompt or
/// a spliced summary). `source_ids` is index-aligned with `messages`.
fn omitted_runs<'a>(
    source_ids: &'a [Option<String>],
    messages: &[ChatMessage],
    range: Range<usize>,
) -> Vec<OmittedRun<'a>> {
    let mut runs = Vec::new();
    let mut current: Option<OmittedRun<'a>> = None;
    let first = range.start;
    let ids_with_messages = source_ids[range.clone()].iter().zip(&messages[range]);
    for (offset, (id, message)) in ids_with_messages.enumerate() {
        let index = first + offset;
        let Some(id) = id.as_deref() else {
            runs.extend(current.take());
            continue;
        };
        let run = current.get_or_insert(OmittedRun {
            first_id: id,
            last_id: id,
            start: index,
            end: index,
            original_tokens: 0,
        });
        run.last_id = id;
        run.end = index;
        run.original_tokens = run
            .original_tokens
            .saturating_add(estimate_context_tokens(&message.content));
    }
    runs.extend(current);
    runs
}

/// What `ctx.llm_messages[cut]` becomes once `runs` were persisted as
/// `persisted` (index-aligned with `runs`): each persisted run gives way to the
/// omitted-turns note, rendered as the replay renders a block.
fn persisted_cut_replacement<R: HarnessMemoryRepository + ?Sized>(
    ctx: &CompactionContext<'_, R>,
    cut: Range<usize>,
    runs: &[OmittedRun<'_>],
    persisted: &[Option<CompactionBlock>],
) -> Vec<ChatMessage> {
    let persisted_runs: Vec<(usize, usize)> = runs
        .iter()
        .zip(persisted)
        .filter(|(_, block)| block.is_some())
        .map(|(run, _)| (run.start, run.end))
        .collect();
    let note = (ctx.summary_for_prompt)(OMITTED_TURNS_NOTE);
    let marker =
        (!note.is_empty()).then(|| ChatMessage::user(format!("{REPLAYED_SUMMARY_PREFIX}{note}")));
    cut_replacement(
        ctx.llm_messages,
        ctx.source_ids,
        cut,
        &persisted_runs,
        marker.as_ref(),
    )
}

/// What a persisted cut leaves in place of `llm_messages[cut]`, as the next
/// turn's replay will read it: `marker` once in place of each `persisted_runs` entry
/// (inclusive prompt indices), every spliced summary inside the cut (a `None`
/// source id) kept, and every other row dropped.
fn cut_replacement(
    llm_messages: &[ChatMessage],
    source_ids: &[Option<String>],
    cut: Range<usize>,
    persisted_runs: &[(usize, usize)],
    marker: Option<&ChatMessage>,
) -> Vec<ChatMessage> {
    let mut kept = Vec::new();
    for index in cut {
        let run = persisted_runs
            .iter()
            .find(|&&(first, last)| first <= index && index <= last);
        match run {
            Some(&(first, _)) if index == first => kept.extend(marker.cloned()),
            Some(_) => {}
            None => {
                if source_ids.get(index).is_some_and(Option::is_none) {
                    kept.extend(llm_messages.get(index).cloned());
                }
            }
        }
    }
    kept
}

/// Persist one omitted-turns block per run, index-aligned with `runs`; a
/// failed write is logged and left `None` (see
/// [`ConversationCompactor::slide_and_mark`]).
///
/// The block carries [`OMITTED_TURNS_NOTE`] and nothing from its rows, so it
/// names no consent source (carnet#1157, #1158) and may go over any transport.
async fn persist_omitted<R: HarnessMemoryRepository + ?Sized>(
    ctx: &CompactionContext<'_, R>,
    runs: &[OmittedRun<'_>],
) -> Vec<Option<CompactionBlock>> {
    let summary_tokens =
        i32::try_from(estimate_context_tokens(OMITTED_TURNS_NOTE)).unwrap_or(i32::MAX);
    let mut blocks = Vec::with_capacity(runs.len());
    for run in runs {
        let inserted = ctx
            .repo
            .insert_compaction_block(&InsertCompactionBlockParams {
                tenant_id: ctx.tenant_id,
                conversation_id: ctx.conversation_id,
                summary: OMITTED_TURNS_NOTE,
                summary_tokens,
                original_tokens: i32::try_from(run.original_tokens).unwrap_or(i32::MAX),
                first_message_id: run.first_id,
                last_message_id: run.last_id,
                transport_policy: TransportPolicy::AnyTransport,
                about_user_id: None,
                ai_consent_sources: &[],
            })
            .await;
        match inserted {
            Ok(block) => blocks.push(Some(block)),
            Err(e) => {
                warn!(
                    error = %e,
                    "Could not persist the omitted-turns block; the next turn reloads those rows"
                );
                blocks.push(None);
            }
        }
    }
    blocks
}

/// Everything the compactor needs per call.
///
/// Packaged into a struct so the public entry point doesn't grow a six-arg
/// method signature.
pub struct CompactionContext<'a, R: HarnessMemoryRepository + ?Sized> {
    /// Repository for persisting compaction blocks.
    pub repo: &'a R,
    /// LLM provider used to generate the summary text, which routes it to the
    /// [`LlmStage::CompactionSummary`] model when it is the platform's head.
    pub provider: &'a ChatProvider,
    /// Instructions for the summary call — the `conversation_summary` system
    /// prompt, resolved from the prompt registry so a catalogue edit reaches
    /// the next compaction without a deploy.
    pub summary_prompt: &'a str,
    /// Receives the summary call's usage record; `None` records nothing.
    pub recorder: Option<&'a Arc<dyn LlmCallRecorder>>,
    /// Tenant that owns the conversation.
    pub tenant_id: TenantId,
    /// Conversation being compacted.
    pub conversation_id: &'a str,
    /// Per-message history-row ids, index-aligned with `llm_messages` at the
    /// point `plan_summary` reads them (before any mutation): `None` for the
    /// system prompt, `Some(MessageRecord.id)` for each surviving history row.
    /// Used to anchor the compaction block's `first_message_id` /
    /// `last_message_id` metadata to real persisted rows.
    pub source_ids: &'a [Option<String>],
    /// The AI-consent keys each `source_ids` row names, index-aligned with it
    /// (carnet#1157): none for the system prompt and a spliced summary. A row
    /// naming a key kept out of the agent's memory is covered by the block but
    /// left out of what it summarizes (carnet#1158), and the block names the
    /// keys of the rows it does summarize.
    pub source_consents: &'a [Vec<String>],
    /// The LLM message list being assembled; the compactor mutates it in place.
    pub llm_messages: &'a mut Vec<ChatMessage>,
    /// Renders the summary for the message spliced into `llm_messages`; the
    /// persisted block keeps the raw text. A caller that replays persisted
    /// blocks on later turns passes the rendering it replays them with, so
    /// the turn that writes a summary shows the model the same summary text
    /// every later turn does.
    pub summary_for_prompt: fn(&str) -> String,
}

impl<R: HarnessMemoryRepository + ?Sized> fmt::Debug for CompactionContext<'_, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompactionContext")
            .field("provider", &self.provider)
            .field("summary_prompt", &self.summary_prompt)
            .field("tenant_id", &self.tenant_id)
            .field("conversation_id", &self.conversation_id)
            .field("source_ids", &self.source_ids)
            .field("source_consents", &self.source_consents)
            .field("llm_messages", &self.llm_messages.len())
            .finish_non_exhaustive()
    }
}

/// Sum-of-content token estimate across all chat messages.
///
/// Exposed for integration tests; callers should not rely on this as a
/// substitute for real provider usage counts.
#[must_use]
pub fn estimate_messages_tokens(messages: &[ChatMessage]) -> u32 {
    messages
        .iter()
        .map(|m| estimate_context_tokens(&m.content))
        .sum()
}

/// The `role: content` text of the messages in `range` that `summarized`
/// keeps, by index.
fn extract_range_text(
    messages: &[ChatMessage],
    range: &CompactRange,
    summarized: impl Fn(usize) -> bool,
) -> String {
    let mut out = String::new();
    for msg in (range.start..range.end)
        .filter(|i| summarized(*i))
        .map(|i| &messages[i])
    {
        let role = match msg.role {
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::System => "system",
            MessageRole::Tool => "tool",
        };
        out.push_str(role);
        out.push_str(": ");
        out.push_str(&msg.content);
        out.push('\n');
    }
    out
}

fn replace_range(messages: &mut Vec<ChatMessage>, range: &CompactRange, replacement: ChatMessage) {
    messages.splice(range.start..range.end, once(replacement));
}

fn history_range_for<'a>(
    source_ids: &'a [Option<String>],
    llm_messages: &[ChatMessage],
    start: usize,
    end: usize,
) -> Option<HistoryRange<'a>> {
    // `source_ids` is index-aligned with `llm_messages`: `None` marks the
    // system prompt, `Some(id)` carries the originating history-row id. We
    // map the compaction range `[start, end)` directly through it — no
    // positional history assumption — because `build_llm_messages` drops
    // history rows that strip to empty, so a position-based remap would be
    // off by the number of dropped rows.
    if end > source_ids.len() || start >= end {
        return None;
    }

    let span = &source_ids[start..end];
    let first_id = span.iter().flatten().next()?;
    let last_id = span.iter().flatten().next_back()?;
    let original_tokens: u32 = llm_messages[start..end]
        .iter()
        .map(|m| estimate_context_tokens(&m.content))
        .sum();
    Some(HistoryRange {
        first_id: first_id.as_str(),
        last_id: last_id.as_str(),
        original_tokens,
    })
}

async fn summarize_turns<R: HarnessMemoryRepository + ?Sized>(
    ctx: &CompactionContext<'_, R>,
    turns_text: &str,
) -> AppResult<String> {
    let messages = vec![
        ChatMessage::system(ctx.summary_prompt),
        ChatMessage::user(turns_text),
    ];
    // Low temperature for consistent condensation
    let request = ctx.provider.routed(
        LlmStage::CompactionSummary,
        ChatRequest::new(messages).with_temperature(0.2),
    );

    let response = complete_recorded(ctx.provider, &request, ctx.recorder)
        .await
        .map_err(|e| {
            AppError::external_service("compactor", format!("summarization failed: {e}"))
        })?;
    // The summarizer is itself an LLM and can echo capability-failure or
    // narration content from the turns despite the omit instruction; a block
    // is re-injected into every later prompt, so it must be born clean, not
    // only cleaned at injection time.
    Ok(scrub_replayed_narration(response.content.trim()).cleaned)
}

// Unit tests live in crates/pierre-server/tests/conversation_compaction_test.rs
// per the project rule that src/ must not contain inline cfg-test modules.
