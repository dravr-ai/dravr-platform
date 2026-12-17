// ABOUTME: Timing, attribution and logging helpers shared by the tool loops
// ABOUTME: Names who served a call, measures latency, and logs each iteration's wire shape and response
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Telemetry for the tool loops in [`crate::tool_execution`].
//!
//! Kept apart from the loops so they read as control flow: what a loop does on
//! each iteration is there, and how an iteration is timed, attributed and
//! logged is here.

use std::time::Instant;

use pierre_core::errors::AppError;
use pierre_llm::account_ledger::account_is_out;
use pierre_llm::call_record::{emit_call_record_with_text, CallRecordInputs};
use pierre_llm::served_tier::ServedTier;
use pierre_llm::{ChatMessage, ChatProvider, ChatResponseWithTools, MessageRole};
use serde_json::Value;
use tracing::{info, warn};

use crate::tool_loop_io::{ToolLoopParams, ToolSearchCount};

/// Log target of the wire-shape line, which a log-based metric selects on.
const WIRE_SHAPE_LOG_TARGET: &str = "pierre_tool_runtime::tool_execution";

/// The most tools a search that names no limit returns: Anthropic's default.
const DEFAULT_TOOL_SEARCH_LIMIT: u64 = 5;

/// Name of the provider to attribute a completed call to.
///
/// The tier the chain observer reported, or — when nothing was reported,
/// because the provider is not a chain — the provider that was invoked.
pub(crate) fn served_provider_name(
    served: Option<ServedTier>,
    invoked: &'static str,
) -> &'static str {
    served.map_or(invoked, |tier| tier.provider)
}

/// Sum an optional per-call token count into a running optional total.
///
/// `None` means the provider reported nothing, which is not the same as a
/// measured zero, so the total stays `None` until some call reports a figure.
pub(crate) const fn accumulate_optional(total: Option<u32>, next: Option<u32>) -> Option<u32> {
    match (total, next) {
        (None, None) => None,
        (Some(t), None) => Some(t),
        (None, Some(n)) => Some(n),
        (Some(t), Some(n)) => Some(t.saturating_add(n)),
    }
}

/// Hand one loop call's record to the optional sink, with no text to estimate
/// from: the provider reported its own usage, or nothing can be known.
///
/// Centralises token extraction so the three tool-loop variants share the
/// same recording contract.
pub(crate) async fn emit_call_record(inputs: CallRecordInputs<'_>) {
    emit_call_record_with_text(inputs, None, None).await;
}

/// Convert an [`Instant`] elapsed time into milliseconds, saturating
/// at `i64::MAX` for pathologically long calls.
pub(crate) fn millis_elapsed(start: Instant) -> i64 {
    let ms = start.elapsed().as_millis();
    i64::try_from(ms).unwrap_or(i64::MAX)
}

/// Log the SHAPE of the message vector handed to the provider — roles, counts
/// and size, never content.
///
/// This exists because the platform spent months unable to answer "did the
/// block we injected actually reach the model?". `copilot_headless` keeps only
/// the FIRST system message and silently filters every other one out of
/// history, and the platform was emitting five: the compaction replay, the
/// same-turn splice, the turn-1 activity pre-load, the Stage 12b refresh and
/// the guardian planner. Four were discarded on every turn. Nothing logged it,
/// so the loss was invisible — the agent still looked grounded whenever it
/// chose to call `get_activities` itself, which is the same observable outcome.
///
/// `system_message_count` is the field that would have shown `5` on the first
/// turn after Stage 12b shipped, eleven days before anyone noticed. The
/// existing counters (`message_count` here and `msg_count` in prompt assembly)
/// count the vector without saying what is IN it, which is exactly the gap.
///
/// Deliberately NOT a `notify` event: this is diagnostic telemetry read from
/// Cloud Logging, and routing it through the notify pipeline would couple it to
/// the `dravr-contremaitre` event catalogue for no admin benefit.
pub(crate) fn log_wire_shape(dispatch_path: &'static str, llm_messages: &[ChatMessage]) {
    let mut system_message_count = 0_usize;
    let mut user_message_count = 0_usize;
    let mut assistant_message_count = 0_usize;
    let mut tool_message_count = 0_usize;
    let mut total_chars = 0_usize;

    for message in llm_messages {
        total_chars += message.content.len();
        match message.role {
            MessageRole::System => system_message_count += 1,
            MessageRole::User => user_message_count += 1,
            MessageRole::Assistant => assistant_message_count += 1,
            MessageRole::Tool => tool_message_count += 1,
        }
    }

    // The target is spelled out because the `dravr-wire-shape-multi-system`
    // log metric (dravr-chantier infra/environments/dev/wire_shape_monitoring.tf) selects on
    // it: the default target is this module's path, which moves whenever the
    // function does and leaves the alert matching nothing.
    info!(
        target: WIRE_SHAPE_LOG_TARGET,
        dispatch_path,
        system_message_count,
        user_message_count,
        assistant_message_count,
        tool_message_count,
        message_count = llm_messages.len(),
        total_chars,
        "wire shape at the provider boundary"
    );
}

/// Emit a structured log marking the start of one tool-loop iteration.
///
/// Records the iteration index, the call's sequence number within the turn
/// and the provider/model the call asks, so an admin can tie the call to
/// its eventual `llm_usage` row by `turn_id` + `call_sequence`. An iteration
/// re-asked on the turn's model is two calls, so the two numbers diverge.
pub(crate) fn log_iteration_start(
    iteration: usize,
    call_sequence: i64,
    params: &ToolLoopParams<'_>,
    model: &str,
    message_count: usize,
) {
    info!(
        iteration,
        call_sequence,
        provider = params.provider.name(),
        model,
        message_count,
        "tool loop iteration: dispatching to provider"
    );
}

/// Emit a structured log summarizing the provider's response for one
/// tool-loop iteration.
///
/// The line names the provider and model that answered this call: an
/// iteration re-asked on a cheaper model would otherwise inherit the turn's
/// `model` from the `chat.turn` span, and twelve Haiku calls read as Opus
/// (carnet#1194). The cache split rides along so the line and the
/// `LLM call cost` line for the same `call_sequence` agree without a back-solve.
pub(crate) fn log_iteration_response(
    iteration: usize,
    call_sequence: Option<i64>,
    provider: &str,
    latency_ms: i64,
    response: &ChatResponseWithTools,
) {
    let usage = response.usage.as_ref();
    info!(
        iteration,
        call_sequence,
        provider,
        model = %response.model,
        latency_ms,
        content_len = response.content.as_deref().map_or(0, str::len),
        function_calls = response.function_calls.as_ref().map_or(0, Vec::len),
        prompt_tokens = usage.map_or(0, |u| u.prompt_tokens),
        completion_tokens = usage.map_or(0, |u| u.completion_tokens),
        cached_read_tokens = usage.and_then(|u| u.cached_read_tokens).unwrap_or(0),
        cached_write_tokens = usage.and_then(|u| u.cached_write_tokens).unwrap_or(0),
        "tool loop iteration: provider response received"
    );
    log_tool_searches(iteration, call_sequence, response);
}

/// One tool search a provider ran inside a call, read off its replay blocks.
#[derive(Debug, PartialEq, Eq)]
struct ToolSearch<'blocks> {
    /// What the model searched for: the regex variant's `pattern`, or the
    /// BM25 variant's `query`.
    pattern: Option<&'blocks str>,
    /// The result cap the model asked for; absent, the provider returns five.
    limit: Option<u64>,
    /// The tools the search loaded, in the order the provider returned them.
    found: Vec<&'blocks str>,
    /// The provider's error code when the search failed (a malformed regex).
    error_code: Option<&'blocks str>,
}

/// Log each tool search `response` ran: what the model looked for and which
/// tools it got back.
///
/// Anthropic runs its tool search inside the call, and the exchange comes
/// back only on the response's replay blocks: a `server_tool_use` holding the
/// model's pattern, then the `tool_search_tool_result` naming the tools it
/// loaded, five unless the model asked for more. A model whose broad pattern
/// missed the tool it needed answers that it has no such tool, and without
/// this line nothing records what it searched for: on 2026-12-01 an agent
/// built a plan over six turns, never loaded `save_training_plan`, and its
/// searches could not be recovered from the logs (carnet#1922).
fn log_tool_searches(
    iteration: usize,
    call_sequence: Option<i64>,
    response: &ChatResponseWithTools,
) {
    let Some(blocks) = response.replay_blocks.as_deref() else {
        return;
    };
    for search in tool_searches(blocks) {
        info!(
            iteration,
            call_sequence,
            pattern = search.pattern,
            limit = search.limit,
            found = %search.found.join(","),
            found_count = search.found.len(),
            error_code = search.error_code,
            "tool loop iteration: tool search ran"
        );
    }
}

/// Each tool search `response` ran, counted: how many tools it could return
/// and how many it did. What the tool loop keeps of the searches it logs
/// ([`crate::tool_loop_io::ToolDiscovery`]).
pub(crate) fn tool_search_counts(response: &ChatResponseWithTools) -> Vec<ToolSearchCount> {
    response
        .replay_blocks
        .as_deref()
        .map_or_default(tool_searches)
        .into_iter()
        .map(|search| ToolSearchCount {
            limit: search.limit.unwrap_or(DEFAULT_TOOL_SEARCH_LIMIT),
            found: search.found.len(),
            failed: search.error_code.is_some(),
        })
        .collect()
}

/// The tool searches among `blocks`, each paired with its result by the
/// call's id.
fn tool_searches(blocks: &[Value]) -> Vec<ToolSearch<'_>> {
    blocks
        .iter()
        .filter(|block| {
            text(block, "type") == Some("server_tool_use")
                && text(block, "name").is_some_and(|name| name.starts_with("tool_search_tool"))
        })
        .map(|call| {
            let input = call.get("input");
            let id = text(call, "id");
            let content = blocks
                .iter()
                .find(|block| {
                    text(block, "type") == Some("tool_search_tool_result")
                        && id.is_some()
                        && text(block, "tool_use_id") == id
                })
                .and_then(|result| result.get("content"));
            ToolSearch {
                pattern: input
                    .and_then(|input| text(input, "pattern").or_else(|| text(input, "query"))),
                limit: input
                    .and_then(|input| input.get("limit"))
                    .and_then(Value::as_u64),
                found: content
                    .and_then(|content| content.get("tool_references"))
                    .and_then(Value::as_array)
                    .map_or_default(|references| {
                        references
                            .iter()
                            .filter_map(|reference| text(reference, "tool_name"))
                            .collect()
                    }),
                error_code: content.and_then(|content| text(content, "error_code")),
            }
        })
        .collect()
}

/// The string at `key` in a replay block, when there is one.
fn text<'block>(block: &'block Value, key: &str) -> Option<&'block str> {
    block.get(key).and_then(Value::as_str)
}

/// Record a tool loop leaving the chain's head for its tail.
///
/// The tool loops converse with the head alone (the headless loop through its
/// turn provider, the API loop through
/// [`ChatProvider::complete_with_tools_on_head`]), so this hop happens outside
/// embacle's chain walk and the lines embacle and the chain's observer write
/// for one are never written. Both are reproduced here:
///
/// - the `warn!` starts with `fallback: ` and carries the error's message, as
///   embacle's own chain line does, so a quota answer from the head is counted
///   by the tier-quota alert and labelled with the tier named in it
///   (`LLM provider rate limited or out of quota: anthropic#2: …`);
/// - the notify event is the one the chain's observer writes, so a head that
///   fails every tool turn is visible to the chain-fallthrough alert. An
///   account that is out emits none: `llm.account_empty` announced it once.
///
/// `tool_loop` names the loop that failed (`api`, `headless`).
pub(crate) fn note_tool_loop_fallback(
    from: &ChatProvider,
    to: &ChatProvider,
    error: &AppError,
    tool_loop: &'static str,
) {
    warn!(
        tool_loop,
        tier = from.name(),
        primary = from.name(),
        secondary = to.name(),
        code = ?error.code,
        error = %error.message,
        "fallback: tool loop head failed, re-running the turn on the chain's tail"
    );
    if account_is_out(error) {
        return;
    }
    info!(
        target: "notify",
        event = "embacle.fallback_triggered",
        from_provider = from.name(),
        to_provider = to.name(),
        reason = ?error.code,
        tool_loop,
        "Runtime LLM fallback engaged on a tool loop head fault"
    );
}

/// Record a tool loop passing over a chain head inside its quota cooldown.
///
/// Mirrors what embacle's chain does for the same skip: an info line with no
/// `error` field (embacle's reads "fallback: provider passed over, trying
/// next"), so the tier-quota alert, which counts a refusal by its error text,
/// does not count it again — it was counted when the window started — and no
/// "Runtime LLM fallback engaged" event (nothing failed: the head was not
/// asked). The turn's provider attribution already names the tier that
/// served it.
pub(crate) fn note_tool_loop_cooldown_skip(
    from: &ChatProvider,
    to: &ChatProvider,
    tool_loop: &'static str,
) {
    let remaining_secs = from
        .quota_cooldowns()
        .and_then(|book| book.remaining(from.name()))
        .map_or(0, |left| left.as_secs());
    info!(
        tool_loop,
        tier = from.name(),
        next = to.name(),
        remaining_secs,
        "tool loop: chain head is in a quota cooldown; the turn goes to the chain's tail"
    );
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use embacle::types::{
        ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider as EmbacleLlmProvider,
        RunnerError,
    };
    use pierre_core::errors::ErrorCode;
    use pierre_llm::{EmbacleProvider, TokenUsage};
    use pierre_test_support::log_capture::capture_events_while;
    use serde_json::json;

    use super::*;

    /// A tier that is never asked: the hop's lines read only its name.
    struct Named(&'static str);

    #[async_trait]
    impl EmbacleLlmProvider for Named {
        fn name(&self) -> &'static str {
            self.0
        }

        fn display_name(&self) -> &str {
            self.0
        }

        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::SYSTEM_MESSAGES
        }

        fn default_model(&self) -> &str {
            self.0
        }

        fn available_models(&self) -> &[String] {
            &[]
        }

        async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, RunnerError> {
            Err(RunnerError::internal("not asked in this test"))
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, RunnerError> {
            Err(RunnerError::internal("not asked in this test"))
        }

        async fn health_check(&self) -> Result<bool, RunnerError> {
            Ok(true)
        }
    }

    /// A head that fails a tool turn pages the chain-fallthrough alert; one
    /// whose account is out was announced by `llm.account_empty`, so its hop
    /// is logged and not announced again (carnet#2152).
    #[test]
    fn a_hop_past_an_empty_account_is_logged_and_not_announced() {
        let tier =
            |name| ChatProvider::Embacle(EmbacleProvider::from_runner(Box::new(Named(name)), name));
        let (head, tail) = (tier("anthropic"), tier("anthropic#2"));
        let hop = |error: &AppError| {
            let ((), events) = capture_events_while(|| {
                note_tool_loop_fallback(&head, &tail, error, "api");
            });
            let logged = events
                .iter()
                .filter(|event| event.message().is_some_and(|m| m.starts_with("fallback: ")))
                .count();
            let announced = events
                .iter()
                .filter(|event| event.field("event") == Some("embacle.fallback_triggered"))
                .count();
            (logged, announced)
        };
        assert_eq!(
            hop(&AppError::new(
                ErrorCode::ExternalRateLimited,
                "LLM provider rate limited or out of quota: anthropic: 429 Too Many Requests",
            )),
            (1, 1),
            "a pace limit is logged and announced"
        );
        assert_eq!(
            hop(&AppError::new(
                ErrorCode::ExternalRateLimited,
                "LLM provider rate limited or out of quota: anthropic: Your credit balance is too low",
            )),
            (1, 0),
            "an empty account is logged only"
        );
    }

    /// An iteration re-asked on a cheaper model is logged under that model
    /// and the tier that answered, with its sequence and cache split, rather
    /// than inheriting the turn's model from the span (carnet#1194).
    #[test]
    fn the_iteration_line_names_the_model_that_answered() {
        let response = ChatResponseWithTools {
            replay_blocks: None,
            content: Some("done".to_owned()),
            function_calls: None,
            model: "claude-haiku-5-5".to_owned(),
            usage: Some(
                TokenUsage::new(82_235, 6_398, 88_633).with_cache(Some(73_065), Some(9_170)),
            ),
            finish_reason: None,
            warnings: None,
        };
        let ((), events) = capture_events_while(|| {
            log_iteration_response(3, Some(6), "anthropic", 1_200, &response);
        });
        let lines: Vec<_> = events
            .into_iter()
            .filter(|event| {
                event.message() == Some("tool loop iteration: provider response received")
            })
            .collect();
        assert_eq!(lines.len(), 1, "one line per iteration: {lines:?}");
        let line = lines.first().expect("one iteration line"); // Safe: asserted above
        let field = |name: &str| line.field(name);
        assert_eq!(field("iteration"), Some("3"));
        assert_eq!(field("call_sequence"), Some("6"));
        assert_eq!(field("provider"), Some("anthropic"));
        assert_eq!(field("model"), Some("claude-haiku-5-5"));
        assert_eq!(field("latency_ms"), Some("1200"));
        assert_eq!(field("prompt_tokens"), Some("82235"));
        assert_eq!(field("completion_tokens"), Some("6398"));
        assert_eq!(field("cached_read_tokens"), Some("73065"));
        assert_eq!(field("cached_write_tokens"), Some("9170"));
    }

    /// The blocks Anthropic returns for one call that searched twice: a hit
    /// on a broad pattern with an explicit limit, then a malformed regex.
    fn two_searches() -> Vec<Value> {
        vec![
            json!({"type": "server_tool_use", "id": "srvtoolu_1",
                "name": "tool_search_tool_regex", "input": {"pattern": "plan", "limit": 3}}),
            json!({"type": "tool_search_tool_result", "tool_use_id": "srvtoolu_1",
                "content": {"type": "tool_search_tool_search_result", "tool_references": [
                    {"type": "tool_reference", "tool_name": "push_training_plan"},
                    {"type": "tool_reference", "tool_name": "recommend_plan_flavour"}]}}),
            json!({"type": "server_tool_use", "id": "srvtoolu_2",
                "name": "tool_search_tool_regex", "input": {"pattern": "(save"}}),
            json!({"type": "tool_search_tool_result", "tool_use_id": "srvtoolu_2",
                "content": {"type": "tool_search_tool_result_error",
                    "error_code": "invalid_tool_input"}}),
        ]
    }

    /// Each search is read with its own result, paired by id: the pattern,
    /// the cap the model asked for, the tools it got and a failure's code.
    #[test]
    fn each_search_is_paired_with_its_own_result() {
        let blocks = two_searches();
        assert_eq!(
            tool_searches(&blocks),
            vec![
                ToolSearch {
                    pattern: Some("plan"),
                    limit: Some(3),
                    found: vec!["push_training_plan", "recommend_plan_flavour"],
                    error_code: None,
                },
                ToolSearch {
                    pattern: Some("(save"),
                    limit: None,
                    found: Vec::new(),
                    error_code: Some("invalid_tool_input"),
                },
            ]
        );
    }

    /// What the loop keeps of each search: its cap, the default five when the
    /// model named none, how many tools came back, and whether it failed.
    #[test]
    fn each_search_is_counted_against_its_own_limit() {
        let response = ChatResponseWithTools {
            replay_blocks: Some(two_searches()),
            content: None,
            function_calls: None,
            model: "claude-sonnet-5-5".to_owned(),
            usage: None,
            finish_reason: None,
            warnings: None,
        };
        assert_eq!(
            tool_search_counts(&response),
            vec![
                ToolSearchCount {
                    limit: 3,
                    found: 2,
                    failed: false,
                },
                ToolSearchCount {
                    limit: DEFAULT_TOOL_SEARCH_LIMIT,
                    found: 0,
                    failed: true,
                },
            ],
            "bug: a search is not counted against its own limit, or the default one"
        );
        let plain = ChatResponseWithTools {
            replay_blocks: None,
            ..response
        };
        assert_eq!(
            tool_search_counts(&plain),
            Vec::new(),
            "bug: a response that ran no search is counted as having run one"
        );
    }

    /// A response that ran searches logs one line per search beside its
    /// iteration line, naming what was looked for and what came back; one
    /// that ran none logs no search line (carnet#1922).
    #[test]
    fn a_search_logs_what_it_looked_for_and_what_it_found() {
        let response = |replay_blocks| ChatResponseWithTools {
            replay_blocks,
            content: Some("I can't do that with the tools I have.".to_owned()),
            function_calls: None,
            model: "claude-sonnet-5-5".to_owned(),
            usage: None,
            finish_reason: None,
            warnings: None,
        };
        let searched = response(Some(two_searches()));
        let ((), events) = capture_events_while(|| {
            log_iteration_response(0, Some(1), "anthropic", 900, &searched);
        });
        let lines: Vec<_> = events
            .into_iter()
            .filter(|event| event.message() == Some("tool loop iteration: tool search ran"))
            .collect();
        assert_eq!(lines.len(), 2, "one line per search: {lines:?}");
        let first = lines.first().expect("first search line"); // Safe: asserted above
        assert_eq!(first.field("pattern"), Some("plan"));
        assert_eq!(first.field("limit"), Some("3"));
        assert_eq!(
            first.field("found"),
            Some("push_training_plan,recommend_plan_flavour")
        );
        assert_eq!(first.field("found_count"), Some("2"));
        assert_eq!(first.field("call_sequence"), Some("1"));
        let second = lines.get(1).expect("second search line"); // Safe: asserted above
        assert_eq!(second.field("error_code"), Some("invalid_tool_input"));
        assert_eq!(second.field("found_count"), Some("0"));

        let plain = response(None);
        let ((), events) = capture_events_while(|| {
            log_iteration_response(0, Some(1), "anthropic", 900, &plain);
        });
        assert!(
            events
                .iter()
                .all(|event| event.message() != Some("tool loop iteration: tool search ran")),
            "a response that searched nothing logs no search line"
        );
    }
}
