// ABOUTME: Post-turn usage recording — the write side of the same counters the pre-turn check reads
// ABOUTME: Recorded under the athlete's own tenant so messaging usage depletes the budget web enforces

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Usage recording for a completed turn.
//!
//! The write half of [`crate::quota_policy`]. Both halves take the athlete's
//! own tenant and both are driven from [`crate::turn_service::execute`], which
//! is what keeps the counter a cap is measured against and the counter a turn
//! increments from drifting apart. Recording under the channel-owner tenant is
//! precisely how messaging usage became invisible to every quota read
//! (registre#9), so the tenant is a parameter of the turn, not of the surface.

use pierre_core::errors::AppResult;
use pierre_core::models::{ConversationTurnId, LlmUsageRecord, TenantId};
use pierre_core::tokens::estimate_chat_tokens;
use pierre_llm::TokenUsage;
use pierre_runtime_context::{default_admin_config, AdminConfigLookup};
use pierre_services::llm_usage_recorder::ESTIMATED_CALL_TYPE_SUFFIX;
use pierre_services::usage_counter::UsageCounterService;
use tracing::{info, warn};
use uuid::Uuid;

use crate::envelope::TurnEnvelope;
use crate::recorders::CAPABILITY_RETRY_CALL_TYPE;
use crate::turn_stop::is_quota_exempt_call;
use crate::ChatPipelineContext;

/// Per-turn dimensions that drive the scoped counter increments.
///
/// Mirrors [`crate::quota_policy::PreChatScope`] on the read side so
/// pre-check and post-increment stay in lockstep.
#[derive(Debug, Default, Clone)]
pub struct UsageIncrementScope<'a> {
    /// `chat_conversations.id` — drives the daily per-conversation message
    /// counter the pre-turn check enforces against
    /// `max_messages_per_conversation`.
    pub conversation_id: Option<&'a str>,
    /// `agents.id` — drives the daily per-agent message counter the pre-turn
    /// check enforces against `max_messages_per_agent_per_day`.
    pub agent_id: Option<&'a str>,
}

/// Weight, in percent of a fresh token, that a prompt-cache read carries
/// against the token quotas (`daily_tokens`, `weekly_tokens`).
///
/// Zero by product decision (carnet#691): a cache read is context the provider
/// already holds and bills at a steep discount, and on the Copilot ACP path it
/// is mostly the vendor's own preamble re-served on every tool-loop iteration.
/// One five-tool activity question reported 455,493 prompt tokens of which
/// 378,608 were cache reads; charged at full weight that single turn spent 91%
/// of the Starter plan's daily budget. Fresh input and output are charged in
/// full. The `llm_usage` cost rows are unaffected — they record the read split
/// as reported and price it with the model's own cache multiplier.
///
/// # Cache writes
///
/// A cache write is charged only for the tokens beyond the prefix the
/// conversation already had cached (JF 2026-12-12, settling carnet#1195
/// item 3). The rule is positional, read off what the provider reports for
/// each call: a call's prompt is its cache read, then its cache write, then
/// its fresh input, in that order. The previously cached prefix is the cached
/// extent (read + write) of the call before it — within the turn, or for the
/// turn's first call, the conversation's last call of an earlier turn. The
/// part of the write that lies inside that prefix only re-caches context the
/// athlete was already charged for, so it charges nothing: a turn hours after
/// the last one, whose 5-minute history entry expired, or one a failover
/// moved to a provider with a cold cache, costs its new message and its
/// reply, not the 100k+ tokens of history written again. Content beyond the
/// prefix — the new message, this turn's tool output — is charged in full.
/// See [`rewritten_prefix_tokens`]. A prompt the platform reshaped (a
/// compaction summary, a slid history window, a changed tool set) re-writes
/// positions inside the old prefix too, and is free on the same rule: the
/// athlete never asked for it.
pub(crate) const CACHE_READ_QUOTA_WEIGHT_PERCENT: i64 = 0;

/// How many of a conversation's newest cache-reporting calls
/// [`rewritten_prefix_for_turn`] reads: every call of one turn's tool loop and
/// its re-ask, and the earlier turn's last call behind them. A turn that made
/// more calls than this loses only the discount of its earliest ones.
const CACHED_CALLS_LOOKBACK: i64 = 64;

/// Tokens one provider-reported usage charges against the token quotas.
///
/// `prompt_tokens` is gross — every embacle provider folds cache reads and
/// writes into it — so the cache-read share is carved back out and re-added at
/// [`CACHE_READ_QUOTA_WEIGHT_PERCENT`]. The read is clamped to the prompt so a
/// provider over-reporting it can never drive the charge below the output.
/// A provider that reports no cache split charges the gross prompt, as it
/// always has.
#[must_use]
pub(crate) fn quota_tokens_for_usage(usage: &TokenUsage) -> i64 {
    let prompt = i64::from(usage.prompt_tokens);
    let cached_read = usage
        .cached_read_tokens
        .map_or(0, i64::from)
        .clamp(0, prompt);
    let charged_prompt = prompt - cached_read + cached_read * CACHE_READ_QUOTA_WEIGHT_PERCENT / 100;
    charged_prompt + i64::from(usage.completion_tokens)
}

/// Tokens a completed turn charges against the token quotas.
///
/// Prefers real provider-reported counts, weighed by
/// [`quota_tokens_for_usage`]. When the provider does not report usage
/// (CLI-based providers such as Copilot headless), falls back to
/// character-based estimation on the athlete's input for the prompt side and
/// on the persisted assistant row — the same bytes the athlete was sent — for
/// the completion side. The quota-exempt share of the usage (a capability
/// re-ask the platform chose to make, carnet#2083) is left out: see
/// [`quota_tokens_for_turn`].
///
/// `rewritten_prefix` is what the turn's cache writes only re-cached of the
/// conversation's earlier prefix ([`rewritten_prefix_for_turn`]), left out of
/// the charge as [`CACHE_READ_QUOTA_WEIGHT_PERCENT`] explains.
#[must_use]
pub(crate) fn quota_tokens_from_envelope(
    envelope: &TurnEnvelope,
    user_content: &str,
    rewritten_prefix: i64,
) -> i64 {
    quota_tokens_for_turn(
        envelope.telemetry.usage.as_ref(),
        envelope.telemetry.quota_exempt_usage.as_ref(),
        rewritten_prefix,
        user_content,
        &envelope.assistant.message.content,
    )
}

/// Tokens a turn charges, from its reported `usage` and the `exempt` share of
/// it, or estimated from `user_content` and `reply` when nothing was reported.
///
/// The exempt share is weighed as the usage is and subtracted, so a turn whose
/// capability re-ask spent 100k tokens charges what its first pass spent. When
/// the subtraction leaves nothing, the first pass reported no usage of its own
/// (a CLI tier answered it and the re-ask ran on an API tier), and the turn is
/// estimated as any turn without a provider count is: the athlete's own ask
/// never goes free.
///
/// `rewritten_prefix` is then taken off, never more than the cache writes the
/// charged share reported: the discount only ever removes re-cached writes,
/// so a turn still pays at least its fresh input and its output.
fn quota_tokens_for_turn(
    usage: Option<&TokenUsage>,
    exempt: Option<&TokenUsage>,
    rewritten_prefix: i64,
    user_content: &str,
    reply: &str,
) -> i64 {
    let estimate = || {
        let (prompt, completion) = estimate_chat_tokens(user_content, reply);
        i64::from(prompt) + i64::from(completion)
    };
    let Some(usage) = usage else {
        return estimate();
    };
    let writes = |usage: &TokenUsage| usage.cached_write_tokens.map_or(0, i64::from);
    let (charged, charged_writes) = exempt.map_or_else(
        || (quota_tokens_for_usage(usage), writes(usage)),
        |exempt| {
            (
                quota_tokens_for_usage(usage).saturating_sub(quota_tokens_for_usage(exempt)),
                writes(usage).saturating_sub(writes(exempt)),
            )
        },
    );
    if charged > 0 {
        charged.saturating_sub(rewritten_prefix.clamp(0, charged_writes.max(0)))
    } else {
        estimate()
    }
}

/// What a turn's cache writes only re-cached of a prefix the conversation had
/// already cached, read from its `llm_usage` rows
/// ([`rewritten_prefix_tokens`]).
///
/// Zero when the rows cannot be read: the turn is then charged its writes in
/// full, and the failure is logged rather than failing a turn the athlete
/// already has.
pub(crate) async fn rewritten_prefix_for_turn(
    ctx: &ChatPipelineContext,
    tenant_id: TenantId,
    user_id: Uuid,
    conversation_id: &str,
    turn_id: ConversationTurnId,
    prompt_call_type: &str,
) -> i64 {
    match ctx
        .repos
        .llm_usage
        .find_cached_calls_in_conversation(
            &tenant_id.to_string(),
            &user_id.to_string(),
            conversation_id,
            CACHED_CALLS_LOOKBACK,
        )
        .await
    {
        Ok(calls) => rewritten_prefix_tokens(&calls, turn_id, prompt_call_type),
        Err(e) => {
            warn!(
                conversation_id,
                "could not read the conversation's cached calls; the turn's cache writes are \
                 charged in full: {e}"
            );
            0
        }
    }
}

/// The tokens `turn_id`'s calls wrote to the prompt cache that only re-cached
/// a prefix already cached, from a conversation's cache-reporting calls,
/// newest first.
///
/// Only the calls that send the turn's own prompt count — the reply loop's
/// (`prompt_call_type`, the surface's) and its capability re-ask's: a side
/// call (the language classifier, a judge, a summary) caches a prompt of its
/// own that says nothing about this one. The newest such call of any other
/// turn seeds the cached prefix; the walk then runs over the turn's calls in
/// the order they were made, each crediting the part of its write that lies
/// inside the previous call's cached extent and then becoming the prefix the
/// next is measured against. A re-ask's write is charged nothing already
/// ([`is_quota_exempt_call`]), so it earns no credit, but what it cached
/// still moves the prefix.
fn rewritten_prefix_tokens(
    newest_first: &[LlmUsageRecord],
    turn_id: ConversationTurnId,
    prompt_call_type: &str,
) -> i64 {
    let sends_turn_prompt = |call: &&LlmUsageRecord| {
        let call_type = call
            .call_type
            .strip_suffix(ESTIMATED_CALL_TYPE_SUFFIX)
            .unwrap_or(&call.call_type);
        call_type == prompt_call_type || call_type == CAPABILITY_RETRY_CALL_TYPE
    };
    let cached_extent = |call: &LlmUsageRecord| {
        call.cached_tokens
            .max(0)
            .saturating_add(call.cached_write_tokens.max(0))
    };

    // Every call of the turn is collected even past an earlier turn's call:
    // rows sharing a timestamp, or a turn overlapping another in the same
    // conversation, can interleave, and a call left out would lose its
    // discount without anyone seeing it.
    let mut turn_calls: Vec<&LlmUsageRecord> = Vec::new();
    let mut earlier_extent = None;
    let prompt_calls = newest_first.iter().filter(sends_turn_prompt);
    for call in prompt_calls {
        if call.turn_id == turn_id {
            turn_calls.push(call);
        } else if earlier_extent.is_none() {
            earlier_extent = Some(cached_extent(call));
        }
    }
    let mut cached_prefix = earlier_extent.unwrap_or(0);

    let mut rewritten: i64 = 0;
    let oldest_first = turn_calls.into_iter().rev();
    for call in oldest_first {
        let read = call.cached_tokens.max(0);
        let write = call.cached_write_tokens.max(0);
        if !is_quota_exempt_call(&call.call_type) {
            let recached = cached_prefix.saturating_sub(read).clamp(0, write);
            rewritten = rewritten.saturating_add(recached);
        }
        cached_prefix = cached_extent(call);
    }
    rewritten
}

/// Increment the daily/weekly message and token counters for one served turn,
/// plus the per-conversation and per-agent counters when their ids are present
/// in [`UsageIncrementScope`].
///
/// The same dimension keys the pre-turn check reads
/// (`conversation_messages:<conv>`, `daily_coach_messages:<agent>`) are
/// written here. Failures are logged rather than propagated: the athlete
/// already has their reply, and losing a counter must not turn a delivered
/// turn into an error.
pub async fn increment_usage_counters_scoped(
    ctx: &ChatPipelineContext,
    tenant_id: TenantId,
    user_id: Uuid,
    total_tokens: i64,
    scope: &UsageIncrementScope<'_>,
) {
    // Record against tier defaults even when admin config is absent, so the
    // counters the always-on enforcement path reads keep accumulating.
    let compiled_defaults: &dyn AdminConfigLookup = default_admin_config();
    let admin_config: &dyn AdminConfigLookup =
        ctx.admin_config.as_deref().unwrap_or(compiled_defaults);

    let usage_svc = UsageCounterService::new(ctx.repos.usage_counters.as_ref(), admin_config);
    let tenant_str = tenant_id.to_string();
    let user_str = user_id.to_string();

    increment_base_counters(&usage_svc, &tenant_str, &user_str, total_tokens).await;
    increment_scoped_counters(&usage_svc, &tenant_str, &user_str, scope).await;
}

/// Bump the global daily/weekly message and token counters.
async fn increment_base_counters(
    usage_svc: &UsageCounterService<'_>,
    tenant_id: &str,
    user_id: &str,
    total_tokens: i64,
) {
    let mut counters: Vec<(&str, i64)> = vec![("daily_messages", 1), ("weekly_messages", 1)];
    if total_tokens > 0 {
        counters.push(("daily_tokens", total_tokens));
        counters.push(("weekly_tokens", total_tokens));
    }

    for (counter_type, amount) in counters {
        let outcome = usage_svc
            .increment(tenant_id, user_id, counter_type, amount)
            .await;
        note_counter_charge(counter_type, None, amount, &outcome);
    }
}

/// Log what a turn charged against one counter and where the counter stands.
///
/// Without it the 80% and burst notices a turn triggers can only be inferred,
/// since nothing else says what the turn charged against `daily_tokens` or
/// what the counter read afterwards (carnet#1194). `current` is the value the
/// increment returned, so the line and the counter the next pre-turn check
/// reads agree. The caps are not repeated here: the pre-turn ladder resolved
/// them for this turn already and refused it if a hard one was breached.
fn note_counter_charge(
    counter_type: &str,
    dimension: Option<&str>,
    charged: i64,
    outcome: &AppResult<i64>,
) {
    match outcome {
        Ok(current) => info!(
            counter_type,
            dimension, charged, current, "quota counter charged for the turn"
        ),
        Err(e) => warn!("Failed to increment {counter_type} counter: {e}"),
    }
}

/// Bump the per-conversation and per-agent dimensioned counters.
async fn increment_scoped_counters(
    usage_svc: &UsageCounterService<'_>,
    tenant_id: &str,
    user_id: &str,
    scope: &UsageIncrementScope<'_>,
) {
    if let Some(conv_id) = scope.conversation_id {
        let outcome = usage_svc
            .increment_with_dimension(tenant_id, user_id, "conversation_messages", conv_id, 1)
            .await;
        note_counter_charge("conversation_messages", Some(conv_id), 1, &outcome);
    }

    if let Some(agent_id) = scope.agent_id {
        let outcome = usage_svc
            .increment_with_dimension(tenant_id, user_id, "daily_coach_messages", agent_id, 1)
            .await;
        note_counter_charge("daily_coach_messages", Some(agent_id), 1, &outcome);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use pierre_core::errors::AppError;
    use pierre_test_support::log_capture::capture_events_while;

    use super::*;

    /// The fields of every quota-charge line `run` logs.
    fn charge_lines_while(run: impl FnOnce()) -> Vec<HashMap<String, String>> {
        let ((), events) = capture_events_while(run);
        events
            .into_iter()
            .filter(|event| event.message() == Some("quota counter charged for the turn"))
            .map(|event| event.fields)
            .collect()
    }

    /// The line says what the turn charged and what the counter reads after,
    /// so the 80% and burst notices are explained by the log rather than
    /// inferred (carnet#1194).
    #[test]
    fn a_charged_counter_logs_the_charge_and_where_it_stands() {
        let lines =
            charge_lines_while(|| note_counter_charge("daily_tokens", None, 70_973, &Ok(146_249)));
        assert_eq!(lines.len(), 1, "one line per counter: {lines:?}");
        let line = lines.first().expect("one charge line"); // Safe: asserted above
        let field = |name: &str| line.get(name).map(String::as_str);
        assert_eq!(field("counter_type"), Some("daily_tokens"));
        assert_eq!(field("charged"), Some("70973"));
        assert_eq!(field("current"), Some("146249"));
        assert_eq!(field("dimension"), None);
    }

    /// A scoped counter keeps its type and its dimension apart, so a query on
    /// the exact `counter_type` finds it.
    #[test]
    fn a_scoped_counter_logs_its_dimension_apart_from_its_type() {
        let lines = charge_lines_while(|| {
            note_counter_charge("conversation_messages", Some("conv-1"), 1, &Ok(4));
        });
        assert_eq!(lines.len(), 1, "one line per counter: {lines:?}");
        let line = lines.first().expect("one charge line"); // Safe: asserted above
        assert_eq!(
            line.get("counter_type").map(String::as_str),
            Some("conversation_messages")
        );
        assert_eq!(line.get("dimension").map(String::as_str), Some("conv-1"));
    }

    /// A counter that could not be incremented charged nothing, so no charge
    /// line claims it did.
    #[test]
    fn a_failed_increment_logs_no_charge() {
        let lines = charge_lines_while(|| {
            note_counter_charge("daily_tokens", None, 1, &Err(AppError::internal("db down")));
        });
        assert!(
            lines.is_empty(),
            "no charge line on a failed increment: {lines:?}"
        );
    }

    /// The 2026-10-01 incident turn: five Copilot ACP tool-loop calls,
    /// split by the usage line as cachedRead 378,608 + cachedWrite 76,873
    /// + 12 fresh.
    fn incident_usage(completion: u32) -> TokenUsage {
        TokenUsage::new(455_493, completion, 455_493 + completion)
            .with_cache(Some(378_608), Some(76_873))
    }

    #[test]
    fn incident_turn_charges_fresh_plus_cache_write_plus_output() {
        assert_eq!(
            quota_tokens_for_usage(&incident_usage(1_204)),
            76_885 + 1_204
        );
    }

    #[test]
    fn provider_without_cache_split_charges_the_gross_prompt() {
        let usage = TokenUsage::new(455_493, 1_204, 456_697);
        assert_eq!(quota_tokens_for_usage(&usage), 456_697);
    }

    #[test]
    fn cache_write_only_turn_charges_in_full() {
        let usage = TokenUsage::new(62_564, 40, 62_604).with_cache(Some(0), Some(62_564));
        assert_eq!(quota_tokens_for_usage(&usage), 62_604);
    }

    /// The 4ce0310a shape: the capability re-ask spent more than the first
    /// pass, and the athlete is charged the first pass alone (carnet#2083).
    #[test]
    fn a_turn_with_a_reask_charges_only_the_first_attempt() {
        let first = TokenUsage::new(40_000, 500, 40_500).with_cache(Some(30_000), Some(9_000));
        let reask = TokenUsage::new(107_000, 483, 107_483).with_cache(Some(20_000), Some(80_000));
        let turn = TokenUsage::new(147_000, 983, 147_983).with_cache(Some(50_000), Some(89_000));

        assert_eq!(
            quota_tokens_for_turn(Some(&turn), Some(&reask), 0, "question", "reply"),
            quota_tokens_for_usage(&first),
            "bug: the re-ask's tokens are charged to the athlete"
        );
        assert_eq!(
            quota_tokens_for_turn(Some(&turn), None, 0, "question", "reply"),
            quota_tokens_for_usage(&turn),
            "bug: a turn with no re-ask is not charged in full"
        );
    }

    /// A first pass that reported nothing, before a re-ask that did, is
    /// estimated like any unreported turn rather than charged nothing.
    #[test]
    fn an_unreported_first_pass_is_estimated_not_free() {
        let reask = TokenUsage::new(1_000, 50, 1_050);
        let question = "word ".repeat(200);
        let reply = "word ".repeat(100);
        let (prompt, completion) = estimate_chat_tokens(&question, &reply);

        assert_eq!(
            quota_tokens_for_turn(Some(&reask), Some(&reask), 0, &question, &reply),
            i64::from(prompt) + i64::from(completion),
            "bug: the athlete's own ask went free because only the re-ask reported usage"
        );
    }

    #[test]
    fn over_reported_cache_read_never_charges_below_output() {
        let usage = TokenUsage::new(1_000, 25, 1_025).with_cache(Some(5_000), None);
        assert_eq!(quota_tokens_for_usage(&usage), 25);
    }

    /// One `llm_usage` row of `turn`, typed `call_type`, that read `read`
    /// tokens from the prompt cache and wrote `write` to it.
    fn cached_call(
        turn: ConversationTurnId,
        call_type: &str,
        read: i64,
        write: i64,
    ) -> LlmUsageRecord {
        LlmUsageRecord {
            id: Uuid::new_v4().to_string(),
            tenant_id: "tenant".to_owned(),
            user_id: "alice".to_owned(),
            conversation_id: Some("conv".to_owned()),
            turn_id: turn,
            provider: "anthropic".to_owned(),
            model: "claude-sonnet-5".to_owned(),
            prompt_tokens: read + write,
            completion_tokens: 0,
            total_tokens: read + write,
            cached_tokens: read,
            cached_write_tokens: write,
            cached_write_1h_tokens: 0,
            reasoning_tokens: 0,
            call_type: call_type.to_owned(),
            tool_calls_count: 0,
            tools_called: "[]".to_owned(),
            execution_time_ms: None,
            cost_usd: 0.0,
            call_sequence: None,
            created_at: "2026-12-12T10:00:00Z".to_owned(),
            outcome: None,
        }
    }

    /// The earlier turn's last call: 41k of system prompt and tools read from
    /// the 1-hour entry, 95k of history, 136k cached in all.
    const EARLIER_PREFIX: i64 = 136_000;
    const SYSTEM_AND_TOOLS: i64 = 41_000;

    fn earlier_turn_call() -> LlmUsageRecord {
        cached_call(ConversationTurnId::new(), "chat", 130_000, 6_000)
    }

    /// The 2b33b251 shape: the athlete writes again hours later, the 5-minute
    /// history entry has expired and the whole history is written again. Only
    /// the 700 tokens past the earlier prefix (the last reply and the new
    /// question) and the reply are charged (carnet#1195).
    #[test]
    fn a_cold_rewrite_of_an_unchanged_prefix_charges_only_new_input_and_output() {
        let turn = ConversationTurnId::new();
        let write = EARLIER_PREFIX + 700 - SYSTEM_AND_TOOLS;
        let calls = [
            cached_call(turn, "chat", SYSTEM_AND_TOOLS, write),
            earlier_turn_call(),
        ];

        let rewritten = rewritten_prefix_tokens(&calls, turn, "chat");
        assert_eq!(
            rewritten,
            EARLIER_PREFIX - SYSTEM_AND_TOOLS,
            "bug: re-caching the expired history is charged to the athlete"
        );

        // The same call as the provider reported it: 136,700 prompt tokens,
        // 41,000 read and 95,700 written.
        let usage = TokenUsage::new(136_700, 400, 137_100).with_cache(Some(41_000), Some(95_700));
        assert_eq!(
            quota_tokens_for_turn(Some(&usage), None, rewritten, "question", "reply"),
            700 + 400,
            "bug: a cold turn charges more than its new input and its reply"
        );
    }

    /// A warm turn reads the earlier prefix and writes only what is new: its
    /// question, then the tool output its second call carries. All of it is
    /// charged.
    #[test]
    fn genuinely_new_content_is_still_charged() {
        let turn = ConversationTurnId::new();
        let calls = [
            cached_call(turn, "chat", EARLIER_PREFIX + 700, 8_300),
            cached_call(turn, "chat", EARLIER_PREFIX, 700),
            earlier_turn_call(),
        ];
        assert_eq!(
            rewritten_prefix_tokens(&calls, turn, "chat"),
            0,
            "bug: a warm turn's new writes were credited as a re-cached prefix"
        );

        // Both calls summed: 136,700 + 145,000 prompt tokens, all of them
        // read but the 9,000 written.
        let usage = TokenUsage::new(281_700, 900, 282_600).with_cache(Some(272_700), Some(9_000));
        assert_eq!(
            quota_tokens_for_turn(Some(&usage), None, 0, "question", "reply"),
            9_000 + 900,
            "bug: a warm turn's new content is not charged"
        );
    }

    /// A cold turn whose tool loop runs a second call: the first call's
    /// rewrite of the history is free, the tool output the second one writes
    /// is not.
    #[test]
    fn a_cold_turn_still_pays_for_its_own_tool_output() {
        let turn = ConversationTurnId::new();
        let calls = [
            cached_call(turn, "chat", EARLIER_PREFIX + 700, 8_300),
            cached_call(
                turn,
                "chat",
                SYSTEM_AND_TOOLS,
                EARLIER_PREFIX + 700 - SYSTEM_AND_TOOLS,
            ),
            earlier_turn_call(),
        ];
        assert_eq!(
            rewritten_prefix_tokens(&calls, turn, "chat"),
            EARLIER_PREFIX - SYSTEM_AND_TOOLS,
            "bug: the second call's tool output went free, or the rewrite was charged"
        );
    }

    /// A failover mid-turn lands on a provider holding nothing: it writes the
    /// whole prompt again, and only the tool output past what the first call
    /// cached is charged.
    #[test]
    fn a_failover_rewrite_is_free_and_its_new_tail_is_not() {
        let turn = ConversationTurnId::new();
        let calls = [
            cached_call(turn, "chat", 0, EARLIER_PREFIX + 700 + 8_300),
            cached_call(turn, "chat", EARLIER_PREFIX, 700),
            earlier_turn_call(),
        ];
        assert_eq!(
            rewritten_prefix_tokens(&calls, turn, "chat"),
            EARLIER_PREFIX + 700,
            "bug: the failover's rewrite of the cached prefix was charged, or its new tail went free"
        );
    }

    /// The first turn of a conversation has no earlier prefix: every write is
    /// new content.
    #[test]
    fn the_first_turn_of_a_conversation_charges_its_writes_in_full() {
        let turn = ConversationTurnId::new();
        let calls = [cached_call(turn, "chat", SYSTEM_AND_TOOLS, 2_000)];
        assert_eq!(
            rewritten_prefix_tokens(&calls, turn, "chat"),
            0,
            "bug: a first turn's writes were credited against a prefix that never existed"
        );
    }

    /// A side call caches a prompt of its own: a judge of the earlier turn
    /// never seeds the prefix, and the language classifier of this one is
    /// neither credited nor moves it. Its `_estimated` twin of the reply loop
    /// still counts as the reply loop.
    #[test]
    fn only_the_calls_that_send_the_turn_prompt_count() {
        let turn = ConversationTurnId::new();
        let earlier = ConversationTurnId::new();
        let calls = [
            cached_call(turn, "chat_estimated", SYSTEM_AND_TOOLS, 96_000),
            cached_call(turn, "language_classification", 0, 3_000),
            cached_call(earlier, "claim_judge", 0, 4_000),
            cached_call(earlier, "chat", 130_000, 6_000),
        ];
        assert_eq!(
            rewritten_prefix_tokens(&calls, turn, "chat"),
            EARLIER_PREFIX - SYSTEM_AND_TOOLS,
            "bug: a side call seeded, moved or earned credit against the turn's prompt prefix"
        );
    }

    /// The capability re-ask's writes are charged nothing already, so it
    /// earns no credit; what it cached still is the prefix the next call is
    /// measured against.
    #[test]
    fn a_reask_earns_no_credit_but_moves_the_prefix() {
        let turn = ConversationTurnId::new();
        let calls = [
            cached_call(turn, "chat", 0, 150_000),
            cached_call(turn, CAPABILITY_RETRY_CALL_TYPE, 0, 140_000),
            earlier_turn_call(),
        ];
        assert_eq!(
            rewritten_prefix_tokens(&calls, turn, "chat"),
            140_000,
            "bug: the re-ask was credited, or the next call measured against the earlier turn"
        );
    }

    /// A compacted prompt is shorter than the earlier prefix: its rewrite is
    /// free, and the call after it is measured against what it cached, not
    /// against the longer prompt before the compaction.
    #[test]
    fn a_compacted_prompt_resets_the_prefix() {
        let turn = ConversationTurnId::new();
        let calls = [
            cached_call(turn, "chat", 61_000, 5_000),
            cached_call(turn, "chat", SYSTEM_AND_TOOLS, 20_000),
            earlier_turn_call(),
        ];
        assert_eq!(
            rewritten_prefix_tokens(&calls, turn, "chat"),
            20_000,
            "bug: the call after a compaction was measured against the pre-compaction prefix"
        );
    }

    /// A call of the turn sorted behind an earlier turn's call (a shared
    /// timestamp, an overlapping turn) is still walked: the cold first call's
    /// rewrite stays free instead of the walk stopping before it.
    #[test]
    fn a_turn_call_sorted_behind_an_earlier_turn_is_still_credited() {
        let turn = ConversationTurnId::new();
        let calls = [
            cached_call(turn, "chat", EARLIER_PREFIX + 700, 8_300),
            earlier_turn_call(),
            cached_call(
                turn,
                "chat",
                SYSTEM_AND_TOOLS,
                EARLIER_PREFIX + 700 - SYSTEM_AND_TOOLS,
            ),
        ];
        assert_eq!(
            rewritten_prefix_tokens(&calls, turn, "chat"),
            EARLIER_PREFIX - SYSTEM_AND_TOOLS,
            "bug: the walk stopped at the earlier turn's call and lost the turn's first call"
        );
    }

    /// The discount only removes cache writes: however large, the turn still
    /// pays its fresh input and its output.
    #[test]
    fn the_discount_never_charges_below_fresh_input_and_output() {
        let usage = TokenUsage::new(10_000, 300, 10_300).with_cache(Some(4_000), Some(5_000));
        assert_eq!(
            quota_tokens_for_turn(Some(&usage), None, 1_000_000, "question", "reply"),
            1_000 + 300,
            "bug: the cache-write discount took off more than the turn's cache writes"
        );
    }
}
