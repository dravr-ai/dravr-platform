// ABOUTME: The one sink that persists an LLM call's usage as an llm_usage row, priced by the tenant-aware registry
// ABOUTME: Used by the tool loops and every side call — language, extraction, compaction, judge, capture, re-asks
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The `llm_usage` recorder.
//!
//! One row per LLM call, keyed on the turn the call belongs to and typed by
//! `call_type`, so a turn's cost is the sum of its rows and a side call is
//! counted apart from the reply it serves. Each row is charged to a bucket, a
//! purpose and the seat that pays ([`UsageAttribution`], carnet#2025), settled
//! when the recorder is built. Deliberately fire-and-forget: a
//! failed usage row is logged, never propagated, because losing an
//! accounting row is strictly better than failing the athlete's turn over it.
//!
//! It lives here, below the chat pipeline, because the calls it records do:
//! memory extraction, advice capture and the outcome evaluator run in this
//! crate, and the resume sweep and the evaluator build their recorders without
//! a turn in hand.
//!
//! Each write is awaited by the call that made the LLM call, so the row lands
//! inside the turn, delivery or sweep that paid for it: nothing is left to run
//! after a request answers, where a Cloud Run instance with `cpu_idle` has no
//! CPU for it and may be reaped (carnet#1352). A write that panics is logged
//! and the call it records goes on.

use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use async_trait::async_trait;
use embacle::pricing::TokenCounts;
use futures_util::FutureExt;
use pierre_core::errors::AppResult;
use pierre_core::models::usage::{InsertLlmUsage, UsageAttribution};
use pierre_core::models::ConversationTurnId;
use pierre_database::repositories::LlmUsageRepository;
use pierre_database::RepositoryRegistry;
use pierre_llm::call_record::{LlmCallRecord, LlmCallRecorder};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::coach_roster::seat_holder;
use crate::pricing::GLOBAL_PRICING_REGISTRY;

/// The suffix a row's `call_type` carries when its token counts were
/// estimated rather than reported by the provider.
pub const ESTIMATED_CALL_TYPE_SUFFIX: &str = "_estimated";

/// Where `llm_usage` rows go: the repository they are written to.
#[derive(Clone)]
pub struct LlmUsageSink {
    /// The `llm_usage` table.
    repo: Arc<dyn LlmUsageRepository>,
}

impl fmt::Debug for LlmUsageSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlmUsageSink").finish_non_exhaustive()
    }
}

impl LlmUsageSink {
    /// Rows written to `repo`, each write awaited by the call it records.
    #[must_use]
    pub const fn new(repo: Arc<dyn LlmUsageRepository>) -> Self {
        Self { repo }
    }
}

/// The user whose seat pays for `user_id`'s LLM usage (carnet#2025).
///
/// The coach of the group they joined first, among the active groups they
/// are still a live member of, whose coach holds coach access
/// (`manages_roster`, carnet#2160); with none, `user_id` themselves. A
/// group's coach is its seat holder by the one rule for who coaches a group
/// ([`holds_coach_seat`](crate::coach_roster::holds_coach_seat)): its
/// recorded coach, else an owner who coaches. That seat does not take
/// `manages_roster`: an owner who said they coach others, or that they
/// coach and do not train, holds it without the flag, and so does a
/// platform admin attached as the group's coach
/// ([`User::holds_coach_access`](pierre_core::models::User::holds_coach_access)).
/// Without the flag, neither pays for the members. Two groups joined at the
/// same instant are taken in group id order.
///
/// `None` when it cannot be read: the row is written without a payer rather
/// than charged to a guess, and the failure is logged.
pub async fn usage_payer(repos: &RepositoryRegistry, user_id: Uuid) -> Option<Uuid> {
    // Pinned to the heap: the coach rule's lookups would otherwise sit inline
    // in every turn's future, past clippy's `large_futures` budget.
    match Box::pin(coached_by_first(repos, user_id)).await {
        Ok(coach) => Some(coach.unwrap_or(user_id)),
        Err(e) => {
            warn!(%user_id, error = %e, "whose seat pays for this usage could not be read; the row names no payer");
            None
        }
    }
}

/// The coach of the first group `user_id` joined whose coach holds coach
/// access, among the active groups they are still a live member of.
///
/// One member list per group serves both the join instant and the seat rule,
/// so a turn pays one read per group the user is in, and one user read per
/// group that has a coach.
async fn coached_by_first(repos: &RepositoryRegistry, user_id: Uuid) -> AppResult<Option<Uuid>> {
    let mut joined = Vec::new();
    for membership in repos.groups.list_member_groups(user_id).await? {
        let group = membership.group;
        let members = repos.groups.list_members(&group.id.to_string()).await?;
        // A membership that ended between the two reads is no longer one.
        let Some(joined_at) = members
            .iter()
            .find(|member| member.user_id == user_id)
            .map(|member| member.joined_at)
        else {
            continue;
        };
        joined.push((joined_at, group, members));
    }
    joined.sort_by(|(at, group, _), (other_at, other, _)| {
        at.cmp(other_at).then_with(|| group.id.cmp(&other.id))
    });
    for (_, group, members) in joined {
        let Some(coach) = seat_holder(repos, &group, &members).await? else {
            continue;
        };
        if holds_paying_access(repos, coach).await? {
            return Ok(Some(coach));
        }
    }
    Ok(None)
}

/// Whether `coach` holds coach access (`manages_roster`): what makes a group's
/// coach the one who pays for its members.
///
/// # Errors
///
/// Returns the repository error from the user lookup.
async fn holds_paying_access(repos: &RepositoryRegistry, coach: Uuid) -> AppResult<bool> {
    Ok(repos
        .users
        .get_global(coach)
        .await?
        .is_some_and(|user| user.manages_roster))
}

/// The attribution of background work of type `call_type` done for
/// `user_id`, on the platform's own key: charged to the seat paying for their
/// usage ([`usage_payer`]).
pub async fn background_charge(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    call_type: &'static str,
) -> UsageAttribution {
    UsageAttribution::background(call_type, usage_payer(repos, user_id).await)
}

/// Per-call sink that persists one `llm_usage` row per LLM invocation.
#[derive(Debug)]
pub struct UsageRepoCallRecorder {
    sink: LlmUsageSink,
    tenant_id: String,
    user_id: String,
    conversation_id: Option<String>,
    turn_id: ConversationTurnId,
    call_type: &'static str,
    attribution: UsageAttribution,
}

impl UsageRepoCallRecorder {
    /// Build a recorder scoped to a single turn, writing through `sink`, each
    /// row charged as `attribution` says.
    #[must_use]
    pub fn new(
        sink: LlmUsageSink,
        tenant_id: String,
        user_id: String,
        conversation_id: Option<String>,
        turn_id: ConversationTurnId,
        call_type: &'static str,
        attribution: UsageAttribution,
    ) -> Self {
        Self {
            sink,
            tenant_id,
            user_id,
            conversation_id,
            turn_id,
            call_type,
            attribution,
        }
    }
}

#[async_trait]
impl LlmCallRecorder for UsageRepoCallRecorder {
    async fn record(&self, record: LlmCallRecord) {
        let llm_usage = Arc::clone(&self.sink.repo);
        let tenant_id = self.tenant_id.clone();
        let user_id = self.user_id.clone();
        let conversation_id = self.conversation_id.clone();
        let turn_id = self.turn_id;
        let base_call_type = self.call_type;
        let call_sequence = record.call_sequence;
        let attribution = self.attribution;
        let tenant_id_for_cost = self.tenant_id.clone();
        let write = async move {
            // Reasoning tokens are consumed and billed, and every provider that
            // reports them separately excludes them from `completion_tokens`, so
            // leaving them out made `total_tokens` smaller than the tokens the
            // turn actually spent.
            //
            // The tradeoff, recorded because it is not free: on a reasoning
            // model this no longer matches a provider dashboard that reports
            // `totalTokens = input + output`. The one ACP payload captured
            // 2026-08-27 had `thoughtTokens: 0`, so it could not settle whether
            // upstream counts them in its own total. Cost is unaffected either
            // way — `cost_from_pricing` charges reasoning at the output rate
            // from its own field, not from this sum.
            let total_tokens =
                record.prompt_tokens + record.completion_tokens + record.reasoning_tokens;
            let counts = TokenCounts::new(record.prompt_tokens, record.completion_tokens)
                .with_cache(record.cached_tokens, record.cached_write_tokens)
                .with_cache_write_1h(record.cached_write_1h_tokens)
                .with_reasoning(record.reasoning_tokens);
            let cost_usd = GLOBAL_PRICING_REGISTRY.calculate_cost(
                Some(tenant_id_for_cost.as_str()),
                &record.provider,
                &record.model,
                &counts,
            );
            // The line carries the counts its cost was priced from, the cache
            // split included, and the turn it belongs to, so a turn's spend is
            // one query on `turn_id` rather than a timestamp join against the
            // tool-loop lines and a back-solve of the cache split from
            // `cost_usd` against the price card (carnet#1194, carnet#1190).
            info!(
                target: "notify",
                event = "embacle.cost_usd",
                user_id = %user_id,
                tenant_id = %tenant_id,
                provider = %record.provider,
                model = %record.model,
                call_type = base_call_type,
                // Absent rather than "" when the call belongs to no
                // conversation, so a query on the field never matches a blank.
                conversation_id = conversation_id.as_deref(),
                turn_id = %turn_id,
                call_sequence = call_sequence,
                prompt_tokens = record.prompt_tokens,
                completion_tokens = record.completion_tokens,
                cached_read_tokens = record.cached_tokens,
                cached_write_tokens = record.cached_write_tokens,
                cached_write_1h_tokens = record.cached_write_1h_tokens,
                reasoning_tokens = record.reasoning_tokens,
                cost_usd = cost_usd,
                "LLM call cost"
            );
            // A real LLM call that accounts for nothing is the silent failure
            // this warning exists to surface: the row lands priced at zero and,
            // with no `_estimated` suffix, reads downstream as a measured zero
            // rather than a missing measurement. It never fails the turn —
            // losing an accounting row beats failing the athlete — but it must
            // not pass unseen the way it did for 163 rows in 2026.
            if record.is_unaccounted() {
                warn!(
                    provider = %record.provider,
                    model = %record.model,
                    call_type = base_call_type,
                    success = record.success,
                    latency_ms = record.latency_ms,
                    "llm_usage row accounts for nothing: provider reported no usage and no text \
                     reached the estimator, so this call is recorded as free"
                );
            }
            let call_type_owned = if record.token_counts_estimated {
                format!("{base_call_type}{ESTIMATED_CALL_TYPE_SUFFIX}")
            } else {
                base_call_type.to_owned()
            };
            let tool_calls_count = i64::try_from(record.tools_called.len()).unwrap_or(i64::MAX);
            let tools_called_json =
                serde_json::to_string(&record.tools_called).unwrap_or_else(|_| "[]".to_owned());
            let params = InsertLlmUsage {
                tenant_id: &tenant_id,
                user_id: &user_id,
                conversation_id: conversation_id.as_deref(),
                turn_id,
                provider: &record.provider,
                model: &record.model,
                prompt_tokens: record.prompt_tokens,
                completion_tokens: record.completion_tokens,
                total_tokens,
                cached_tokens: record.cached_tokens,
                cached_write_tokens: record.cached_write_tokens,
                cached_write_1h_tokens: record.cached_write_1h_tokens,
                reasoning_tokens: record.reasoning_tokens,
                call_type: &call_type_owned,
                tool_calls_count,
                tools_called: &tools_called_json,
                execution_time_ms: Some(record.latency_ms),
                cost_usd,
                call_sequence,
                attribution,
            };
            if let Err(e) = llm_usage.insert_llm_usage(&params).await {
                warn!("Failed to record per-LLM-call usage: {e}");
            }
        };
        if AssertUnwindSafe(write).catch_unwind().await.is_err() {
            error!(
                call_type = base_call_type,
                "per-LLM-call usage write panicked; its llm_usage row is lost"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::TurnOrigin;
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::log_capture::{capture_events, CapturedEvent, CapturedLog};

    use super::*;
    use crate::pricing::cost_for_record;

    /// The `LLM call cost` lines the capture saw, leaving none behind.
    fn cost_lines(log: &CapturedLog) -> Vec<CapturedEvent> {
        log.drain()
            .into_iter()
            .filter(|event| event.message() == Some("LLM call cost"))
            .collect()
    }

    /// The cost line names the turn, the call and the cache split it was
    /// priced from, so a turn's spend is one query on `turn_id` with no
    /// timestamp join and no back-solve of the split (carnet#1190, #1194).
    #[tokio::test]
    async fn the_cost_line_carries_the_turn_and_the_cache_split() {
        let db = create_test_db().await.expect("test db"); // Safe: test assertion
        let sink = LlmUsageSink::new(Arc::clone(&db.repositories().llm_usage));
        let turn_id = ConversationTurnId::new();
        let recorder = UsageRepoCallRecorder::new(
            sink,
            "tenant-1".to_owned(),
            "user-1".to_owned(),
            Some("conv-1".to_owned()),
            turn_id,
            "chat",
            UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
        );
        let (log, _guard) = capture_events();

        recorder
            .record(LlmCallRecord {
                provider: "anthropic".to_owned(),
                model: "claude-opus-5-5".to_owned(),
                prompt_tokens: 70_000,
                completion_tokens: 1_000,
                cached_tokens: 62_000,
                cached_write_tokens: 7_000,
                cached_write_1h_tokens: 5_000,
                reasoning_tokens: 0,
                latency_ms: 900,
                success: true,
                call_sequence: Some(3),
                token_counts_estimated: false,
                tools_called: Vec::new(),
            })
            .await;

        let lines = cost_lines(&log);
        let [line] = lines.as_slice() else {
            panic!("expected one cost line, got {lines:?}"); // Safe: test assertion
        };
        let field = |name: &str| line.field(name);
        let expected = [
            ("provider", "anthropic".to_owned()),
            ("model", "claude-opus-5-5".to_owned()),
            ("call_type", "chat".to_owned()),
            ("conversation_id", "conv-1".to_owned()),
            ("turn_id", turn_id.to_string()),
            ("call_sequence", "3".to_owned()),
            ("prompt_tokens", "70000".to_owned()),
            ("completion_tokens", "1000".to_owned()),
            ("cached_read_tokens", "62000".to_owned()),
            ("cached_write_tokens", "7000".to_owned()),
            ("cached_write_1h_tokens", "5000".to_owned()),
        ];
        for (name, value) in &expected {
            assert_eq!(
                field(name),
                Some(value.as_str()),
                "bug: the cost line carries {name}: {line:?}"
            );
        }
        // Opus 5.5 at $4/$20: 1,000 fresh ($0.004), 62,000 read at 0.05x
        // ($0.0124), 5,000 written for an hour at 2x ($0.04), 2,000 for five
        // minutes at 1.25x ($0.01), 1,000 out ($0.02).
        let logged: f64 = field("cost_usd")
            .and_then(|v| v.parse().ok())
            .expect("a numeric cost_usd"); // Safe: test assertion
        assert!(
            (logged - 0.0864).abs() < 1e-9,
            "bug: the logged cost must price the 1-hour and 5-minute writes apart: {line:?}"
        );

        // The row has landed by the time `record` returns: the recorder awaits
        // the insert instead of spawning it, so nothing is left to run after
        // the request that made the call answers (carnet#1352). The row keeps
        // the split, and pricing it again gives the logged cost.
        let rows = db
            .repositories()
            .llm_usage
            .find_llm_usage_by_turn_id(turn_id)
            .await
            .expect("the turn's rows"); // Safe: test assertion
        let [row] = rows.as_slice() else {
            panic!("bug: the row must have landed when record returned, got {rows:?}");
            // Safe: test assertion
        };
        assert_eq!(
            row.cached_write_1h_tokens, 5_000,
            "bug: the stored row must keep the 1-hour write split"
        );
        assert!(
            (cost_for_record(row) - logged).abs() < 1e-9,
            "bug: repricing the row must give the logged cost: {row:?}"
        );
        assert!(
            (row.cost_usd - logged).abs() < 1e-9,
            "bug: the stored cost must equal the logged one: {row:?}"
        );
    }

    /// A call outside any conversation logs no `conversation_id` at all,
    /// rather than an empty string a query would match.
    #[tokio::test]
    async fn a_call_outside_a_conversation_logs_no_conversation_id() {
        let db = create_test_db().await.expect("test db"); // Safe: test assertion
        let sink = LlmUsageSink::new(Arc::clone(&db.repositories().llm_usage));
        let recorder = UsageRepoCallRecorder::new(
            sink,
            "tenant-1".to_owned(),
            "user-1".to_owned(),
            None,
            ConversationTurnId::new(),
            "chat",
            UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
        );
        let (log, _guard) = capture_events();
        recorder
            .record(LlmCallRecord {
                provider: "anthropic".to_owned(),
                model: "claude-opus-5-5".to_owned(),
                prompt_tokens: 100,
                completion_tokens: 10,
                cached_tokens: 0,
                cached_write_tokens: 0,
                cached_write_1h_tokens: 0,
                reasoning_tokens: 0,
                latency_ms: 10,
                success: true,
                call_sequence: None,
                token_counts_estimated: false,
                tools_called: Vec::new(),
            })
            .await;
        let lines = cost_lines(&log);
        let [line] = lines.as_slice() else {
            panic!("expected one cost line, got {lines:?}"); // Safe: test assertion
        };
        assert!(
            !line.fields.contains_key("conversation_id"),
            "bug: a call outside any conversation must log no conversation_id: {line:?}"
        );
    }
}
