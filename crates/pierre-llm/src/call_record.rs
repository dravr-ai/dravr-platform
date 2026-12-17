// ABOUTME: What one recorded LLM call is — the per-call metric, its sink trait, and the recorded completion
// ABOUTME: Shared by the tool loops and by every LLM call the platform makes outside them; announces each call
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Per-call usage recording.
//!
//! The tool loops measure one record per provider completion and hand it to
//! an [`LlmCallRecorder`]; so does every LLM call the platform makes outside
//! them — language classification, memory extraction, the claim judge, a
//! re-ask — through [`complete_recorded`]. Keeping the vocabulary here, below
//! every crate that makes such a call, means one recorder serves them all and
//! the billing pipeline can depend on the shape of a call without depending on
//! how the call was made.
//!
//! The same chokepoint announces the call: one `embacle.call_completed` notify
//! event per call it is handed, recorded or not, carrying the model that
//! answered, the tokens with their cache split and the call's place in its
//! turn. Every path that bills a call therefore shows up in the completion
//! count, with no path left to announce its own calls (carnet#1194).

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::llm::{
    is_rejected_before_usage, ChatRequest, ChatResponse, LlmProvider, TokenUsage,
};
use pierre_core::tokens::{estimate_chat_tokens, estimate_prompt_tokens};
use tracing::info;

use crate::account_ledger::account_is_out;
use crate::served_tier::observe_served_tier;

/// Decide the `(prompt_tokens, completion_tokens, estimated)` triple for one
/// recorded call.
///
/// A provider that reports its own usage is believed outright. When it reports
/// none — every CLI runner does, Copilot ACP included — the counts come from
/// the text that actually crossed the wire:
///
/// - **both sides present**: a completed call; estimate both.
/// - **prompt only**: the leg *failed*. The completion is genuinely absent, but
///   the prompt was assembled, sent, and paid for before the error. Recording a
///   zero here prices that abandoned work at nothing, which bends COGS downward
///   exactly when the system is misbehaving — a timed-out ACP turn has pushed
///   the whole 40-55K-token prefix upstream by the time it fails. A call the
///   provider *refused* — a spent credit, a rate limit, an auth failure — billed
///   nothing, and [`emit_failed_call_record`] never estimates one.
/// - **neither**: nothing is known. A fabricated count would be worse than an
///   honest zero, so the row stays zero and is not marked estimated.
#[must_use]
pub fn recorded_token_counts(
    usage: Option<&TokenUsage>,
    prompt_text: Option<&str>,
    completion_text: Option<&str>,
) -> (i64, i64, bool) {
    usage.map_or_else(
        || match (prompt_text, completion_text) {
            (Some(p), Some(c)) => {
                let (est_p, est_c) = estimate_chat_tokens(p, c);
                (i64::from(est_p), i64::from(est_c), true)
            }
            (Some(p), None) => (i64::from(estimate_prompt_tokens(p)), 0, true),
            _ => (0, 0, false),
        },
        |u| {
            (
                i64::from(u.prompt_tokens),
                i64::from(u.completion_tokens),
                false,
            )
        },
    )
}

/// Per-LLM-call metric handed to a [`LlmCallRecorder`]. One record
/// corresponds to one invocation of the provider's completion API, inside a
/// tool loop or through [`complete_recorded`].
#[derive(Debug, Clone)]
pub struct LlmCallRecord {
    /// Provider name (e.g. `"gemini"`, `"groq"`, `"claude_code"`).
    pub provider: String,
    /// Model identifier used for this call.
    pub model: String,
    /// Prompt tokens reported by the provider, 0 if unavailable.
    pub prompt_tokens: i64,
    /// Completion tokens reported by the provider, 0 if unavailable.
    pub completion_tokens: i64,
    /// Prompt tokens served from the provider's context cache. Zero
    /// when the provider does not report cache hits.
    pub cached_tokens: i64,
    /// Prompt tokens written INTO the provider's context cache by this
    /// call. Billed at a premium by Anthropic (1.25x input), so folding
    /// these into the fresh-prompt count understates the bill. Zero when
    /// the provider does not break cache writes out.
    pub cached_write_tokens: i64,
    /// The part of `cached_write_tokens` written to a 1-hour cache entry
    /// (Anthropic `usage.cache_creation.ephemeral_1h_input_tokens`), billed
    /// at 2x input rather than the 5-minute 1.25x. Zero when the provider
    /// reports no TTL split.
    pub cached_write_1h_tokens: i64,
    /// Reasoning / "thought" tokens reported apart from the completion
    /// count. Billed at the output rate. Zero when the provider does not
    /// report them separately.
    pub reasoning_tokens: i64,
    /// Wall-clock latency of the provider call (milliseconds).
    pub latency_ms: i64,
    /// Whether the provider returned a non-error response.
    pub success: bool,
    /// 1-based position of this call within the owning `turn_id`, assigned
    /// by the tool loop so the persister can preserve call order; `None` for
    /// a call made outside it.
    pub call_sequence: Option<i64>,
    /// True when token counts were estimated from character length
    /// because the provider returned no usage (CLI runners — Claude
    /// Code, Copilot, Cursor — do this). Persisters append an
    /// `"_estimated"` suffix to `call_type` so billing can flag the row.
    pub token_counts_estimated: bool,
    /// Names of MCP tools dispatched by this LLM call's response. Empty
    /// when the LLM returned a plain-text answer with no tool calls.
    pub tools_called: Vec<String>,
}

impl LlmCallRecord {
    /// True when this record accounts for nothing at all.
    ///
    /// A record reaches the sink for a real LLM invocation, so every one of
    /// them cost something. All counts zero with [`Self::token_counts_estimated`]
    /// unset means the provider reported no usage **and** no text reached the
    /// estimator — the row lands priced at zero and, because it carries no
    /// `_estimated` suffix, reads downstream as a measured zero rather than a
    /// missing measurement.
    ///
    /// That is not hypothetical. 163 of 454 real `chat`/`messaging` rows
    /// between March and June 2026 were written this way, so a COGS query over
    /// that window reads about a third of production LLM calls as free. The
    /// two fixes that closed it — character-based estimation on the success
    /// path, then the prompt-only arm on the error paths — each landed for its
    /// own reason, and nothing asserted the invariant they jointly restored.
    /// A third provider path that reports no usage and passes no text would
    /// reintroduce it in silence.
    #[must_use]
    pub const fn is_unaccounted(&self) -> bool {
        !self.token_counts_estimated
            && self.prompt_tokens == 0
            && self.completion_tokens == 0
            && self.reasoning_tokens == 0
    }
}

/// Sink that receives one [`LlmCallRecord`] per LLM call.
///
/// Implementations persist the record (typically to `llm_usage`) so
/// the per-turn endpoint can surface one entry per call in its
/// `llm_calls` array.
///
/// The call that made the LLM call awaits the record, so the row is written
/// inside the request or delivery that paid for the call rather than after it
/// answers, where a Cloud Run instance with `cpu_idle` has no CPU for it and
/// may be reaped (carnet#1352). Implementations log a failure and return;
/// they never fail the call they record.
#[async_trait]
pub trait LlmCallRecorder: Send + Sync {
    /// Record a completed LLM call.
    async fn record(&self, record: LlmCallRecord);
}

/// Every field a recorder needs to capture a single LLM call.
///
/// Taken by [`emit_call_record_with_text`] so the call sites don't carry a
/// nine/eleven-arg positional signature.
pub struct CallRecordInputs<'a> {
    /// Optional recorder; `None` short-circuits the call (no row written).
    pub recorder: Option<&'a Arc<dyn LlmCallRecorder>>,
    /// Provider name (e.g. `"groq"`, `"gemini"`).
    pub provider: &'a str,
    /// Model identifier as reported by the provider.
    pub model: &'a str,
    /// Provider the call was configured to go to: the chain's head, which a
    /// fallback leaves behind. The completion event carries it beside
    /// [`Self::provider`] so a fallback reads as the difference between the two.
    pub configured_provider: &'a str,
    /// Model the call asked for; [`Self::model`] is the one that answered.
    pub configured_model: &'a str,
    /// Token-usage payload reported by the provider; `None` when the provider
    /// emits no usage and the caller will fall back to text-based estimation.
    pub usage: Option<&'a TokenUsage>,
    /// End-to-end call latency in milliseconds.
    pub latency_ms: i64,
    /// `true` when the call completed without a provider-side error.
    pub success: bool,
    /// 1-based turn-local position of the call.
    pub call_sequence: Option<i64>,
    /// Tool function names invoked during the call.
    pub tools_called: Vec<String>,
}

impl fmt::Debug for CallRecordInputs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallRecordInputs")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("configured_provider", &self.configured_provider)
            .field("configured_model", &self.configured_model)
            .field("usage", &self.usage)
            .field("latency_ms", &self.latency_ms)
            .field("success", &self.success)
            .field("call_sequence", &self.call_sequence)
            .field("tools_called", &self.tools_called)
            .finish_non_exhaustive()
    }
}

/// Announce one LLM call and hand its [`LlmCallRecord`] to the optional sink,
/// estimating its tokens.
///
/// When the provider returns no usage, the counts are estimated from the
/// character length of the prompt and completion text, so CLI runners
/// (Claude Code, Copilot, Cursor, etc.) produce non-zero usage rows instead
/// of silently dropping. Also the path for an LLM call made outside the tool
/// loop, such as the turn's language classification.
///
/// The `embacle.call_completed` event is emitted whether or not a recorder is
/// installed: a one-shot run with no row to write is still a call an admin
/// counts.
pub async fn emit_call_record_with_text(
    inputs: CallRecordInputs<'_>,
    prompt_text: Option<&str>,
    completion_text: Option<&str>,
) {
    let CallRecordInputs {
        recorder,
        provider,
        model,
        configured_provider,
        configured_model,
        usage,
        latency_ms,
        success,
        call_sequence,
        tools_called,
    } = inputs;
    let (prompt_tokens, completion_tokens, estimated) =
        recorded_token_counts(usage, prompt_text, completion_text);
    // Every cache and reasoning count is read off the same `usage` the prompt
    // and completion counts come from, so one call can never report two
    // figures that disagree about the same turn. A provider that reports
    // nothing leaves these `None`, which prices identically to a measured
    // zero -- the distinction survives on the wire, not in the billed cost.
    let cached_tokens = usage
        .and_then(|u| u.cached_read_tokens)
        .map_or(0, i64::from);
    let cached_write_tokens = usage
        .and_then(|u| u.cached_write_tokens)
        .map_or(0, i64::from);
    let cached_write_1h_tokens = usage
        .and_then(|u| u.cached_write_1h_tokens)
        .map_or(0, i64::from);
    let reasoning_tokens = usage.and_then(|u| u.reasoning_tokens).map_or(0, i64::from);
    // How many times the provider sampled the prompt to answer this one call:
    // 2 when Anthropic's server-side tool search ran inside it, which bills
    // the prompt twice. 0 when the provider does not say.
    let model_requests = usage.and_then(|u| u.model_requests).map_or(0, i64::from);
    // notify: one completion event per LLM call, from the one place every
    // billed call passes through, so calls per turn, latency and the token
    // split are measurable wherever the call was made: the API and text tool
    // loops, the headless runner and its retry, language classification, a
    // judge. A loop announcing its own calls would leave every other path
    // uncounted and the cost rows outnumbering the completions (carnet#1194).
    // `ok = false` lets the routing rule amplify failures past the sample
    // rate; the tokens on a failed call are the prompt it sent, estimated,
    // or none on a call the provider refused (`emit_failed_call_record`).
    // `tenant_id`, `user_id`, `turn_id` and `conversation_id` come from the
    // enclosing `chat.turn` span.
    info!(
        target: "notify",
        event = "embacle.call_completed",
        provider,
        model,
        configured_provider,
        configured_model,
        latency_ms,
        ok = success,
        prompt_tokens,
        completion_tokens,
        cached_read_tokens = cached_tokens,
        cached_write_tokens,
        cached_write_1h_tokens,
        reasoning_tokens,
        model_requests,
        token_counts_estimated = estimated,
        call_sequence,
        "LLM call {}",
        if success { "completed" } else { "failed" }
    );
    let Some(recorder) = recorder else {
        return;
    };
    recorder
        .record(LlmCallRecord {
            provider: provider.to_owned(),
            model: model.to_owned(),
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            cached_write_tokens,
            cached_write_1h_tokens,
            reasoning_tokens,
            latency_ms,
            success,
            call_sequence,
            token_counts_estimated: estimated,
            tools_called,
        })
        .await;
}

/// Announce one failed LLM call and, unless the provider refused it, hand its
/// record to the optional sink with its prompt estimated.
///
/// A call that failed after `prompt_text` was sent is charged for that prompt
/// ([`recorded_token_counts`]). One the provider refused before doing any work
/// ([`is_rejected_before_usage`]) billed nothing: an estimated row for it
/// invented $0.139 a call while the chain's head had no credit (carnet#2083).
/// It is still announced (`ok = false`, no tokens) and logged, so a failing
/// tier stays visible; only the cost row is not written. An account that is
/// out ([`account_is_out`]) is logged only, or every re-ask would post the same
/// failure: `llm.account_empty` announces a platform account once, and a
/// tenant's own key is that tenant's to refill, told by the error they get.
pub async fn emit_failed_call_record(
    inputs: CallRecordInputs<'_>,
    error: &AppError,
    prompt_text: &str,
) {
    if is_rejected_before_usage(error) {
        info!(
            provider = inputs.provider,
            model = inputs.model,
            error_code = ?error.code,
            "LLM call refused by the provider before any usage: no cost row written"
        );
        if account_is_out(error) {
            return;
        }
        emit_call_record_with_text(
            CallRecordInputs {
                recorder: None,
                ..inputs
            },
            None,
            None,
        )
        .await;
        return;
    }
    emit_call_record_with_text(inputs, Some(prompt_text), None).await;
}

/// One completion, its usage handed to `recorder`.
///
/// The path for an LLM call made outside the tool loops, so each writes its
/// own `llm_usage` row under the recorder's `call_type` instead of costing
/// nothing on paper. The row names the chain tier that answered rather than
/// the head the chain is named after, and a call that failed still records
/// the prompt it sent, estimated: that prompt was billed before the error
/// came back, unless the provider refused the call
/// ([`emit_failed_call_record`]). The call is announced whether or not a recorder is handed in;
/// only the row needs one.
///
/// # Errors
///
/// The provider's error, unchanged, once it is recorded.
pub async fn complete_recorded<P: LlmProvider + ?Sized>(
    provider: &P,
    request: &ChatRequest,
    recorder: Option<&Arc<dyn LlmCallRecorder>>,
) -> AppResult<ChatResponse> {
    let started = Instant::now();
    let (outcome, served) = observe_served_tier(provider.complete(request)).await;
    let latency_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let prompt = prompt_text(request);
    let provider_name = served.map_or_else(|| provider.name(), |tier| tier.provider);
    let requested_model = request
        .model
        .as_deref()
        .unwrap_or_else(|| provider.default_model());
    match &outcome {
        Ok(reply) => {
            emit_call_record_with_text(
                CallRecordInputs {
                    recorder,
                    provider: provider_name,
                    model: reply.model.as_str(),
                    configured_provider: provider.name(),
                    configured_model: requested_model,
                    usage: reply.usage.as_ref(),
                    latency_ms,
                    success: true,
                    call_sequence: None,
                    tools_called: Vec::new(),
                },
                Some(&prompt),
                Some(reply.content.as_str()),
            )
            .await;
        }
        Err(error) => {
            emit_failed_call_record(
                CallRecordInputs {
                    recorder,
                    provider: provider_name,
                    model: requested_model,
                    configured_provider: provider.name(),
                    configured_model: requested_model,
                    usage: None,
                    latency_ms,
                    success: false,
                    call_sequence: None,
                    tools_called: Vec::new(),
                },
                error,
                &prompt,
            )
            .await;
        }
    }
    outcome
}

/// Every message of `request`, as the text the token estimator reads when the
/// provider reports no usage.
fn prompt_text(request: &ChatRequest) -> String {
    request
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::mem;
    use std::sync::{Mutex, PoisonError};

    use pierre_core::errors::ErrorCode;

    use pierre_test_support::log_capture::capture_events;

    use super::*;

    /// The fields of every `embacle.call_completed` event recording
    /// `inputs` emits, in order.
    async fn completions_of(
        inputs: CallRecordInputs<'_>,
        prompt_text: Option<&str>,
    ) -> Vec<HashMap<String, String>> {
        let (log, _guard) = capture_events();
        emit_call_record_with_text(inputs, prompt_text, None).await;
        log.drain()
            .into_iter()
            .filter(|event| event.field("event") == Some("embacle.call_completed"))
            .map(|event| event.fields)
            .collect()
    }

    fn the_one_line(lines: &[HashMap<String, String>]) -> &HashMap<String, String> {
        assert_eq!(lines.len(), 1, "one completion event per call: {lines:?}");
        lines.first().expect("one completion event") // Safe: asserted above
    }

    /// A call that answered is announced with the model that answered, the
    /// tier it was configured for, its tokens with the cache split and its
    /// place in the turn, whether or not a recorder is installed (carnet#1194).
    #[tokio::test]
    async fn a_recorded_call_announces_the_model_that_answered_and_its_tokens() {
        let usage = TokenUsage::new(70_000, 1_000, 71_000)
            .with_cache(Some(62_000), Some(7_000))
            .with_cache_write_1h(Some(5_000))
            .with_model_requests(Some(2));
        let lines = completions_of(
            CallRecordInputs {
                recorder: None,
                provider: "anthropic#2",
                model: "claude-haiku-5-5",
                configured_provider: "anthropic",
                configured_model: "claude-opus-5-5",
                usage: Some(&usage),
                latency_ms: 900,
                success: true,
                call_sequence: Some(3),
                tools_called: Vec::new(),
            },
            None,
        )
        .await;
        let line = the_one_line(&lines);
        let field = |name: &str| line.get(name).map(String::as_str);
        assert_eq!(field("message"), Some("LLM call completed"));
        assert_eq!(field("provider"), Some("anthropic#2"));
        assert_eq!(field("model"), Some("claude-haiku-5-5"));
        assert_eq!(field("configured_provider"), Some("anthropic"));
        assert_eq!(field("configured_model"), Some("claude-opus-5-5"));
        assert_eq!(field("ok"), Some("true"));
        assert_eq!(field("latency_ms"), Some("900"));
        assert_eq!(field("prompt_tokens"), Some("70000"));
        assert_eq!(field("completion_tokens"), Some("1000"));
        assert_eq!(field("cached_read_tokens"), Some("62000"));
        assert_eq!(field("cached_write_tokens"), Some("7000"));
        assert_eq!(field("cached_write_1h_tokens"), Some("5000"));
        assert_eq!(field("model_requests"), Some("2"));
        assert_eq!(field("call_sequence"), Some("3"));
        assert_eq!(field("token_counts_estimated"), Some("false"));
    }

    /// A call that failed is announced too, `ok = false`, charged for the
    /// prompt it sent as an estimate; made outside a loop, it carries no
    /// sequence.
    #[tokio::test]
    async fn a_failed_call_announces_the_prompt_it_sent_as_estimated() {
        let prompt = "word ".repeat(400);
        let lines = completions_of(
            CallRecordInputs {
                recorder: None,
                provider: "copilot_sdk",
                model: "claude-sonnet-5",
                configured_provider: "copilot_sdk",
                configured_model: "claude-sonnet-5",
                usage: None,
                latency_ms: 12_000,
                success: false,
                call_sequence: None,
                tools_called: Vec::new(),
            },
            Some(&prompt),
        )
        .await;
        let line = the_one_line(&lines);
        let field = |name: &str| line.get(name).map(String::as_str);
        assert_eq!(field("message"), Some("LLM call failed"));
        assert_eq!(field("ok"), Some("false"));
        assert_eq!(field("token_counts_estimated"), Some("true"));
        assert_eq!(field("completion_tokens"), Some("0"));
        assert_ne!(field("prompt_tokens"), Some("0"));
        assert_eq!(field("call_sequence"), None);
    }

    /// A sink keeping every row it is handed.
    #[derive(Default)]
    struct Rows(Mutex<Vec<LlmCallRecord>>);

    #[async_trait]
    impl LlmCallRecorder for Rows {
        async fn record(&self, record: LlmCallRecord) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(record);
        }
    }

    impl Rows {
        fn taken(&self) -> Vec<LlmCallRecord> {
            mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    /// The rows and completion events one failed call with `error` leaves.
    async fn failed_with(error: &AppError) -> (Vec<LlmCallRecord>, Vec<HashMap<String, String>>) {
        let rows = Arc::new(Rows::default());
        let recorder: Arc<dyn LlmCallRecorder> = Arc::<Rows>::clone(&rows);
        let prompt = "word ".repeat(400);
        let (log, _guard) = capture_events();
        emit_failed_call_record(
            CallRecordInputs {
                recorder: Some(&recorder),
                provider: "anthropic",
                model: "claude-sonnet-5",
                configured_provider: "anthropic",
                configured_model: "claude-sonnet-5",
                usage: None,
                latency_ms: 300,
                success: false,
                call_sequence: Some(1),
                tools_called: Vec::new(),
            },
            error,
            &prompt,
        )
        .await;
        let events = log
            .drain()
            .into_iter()
            .filter(|event| event.field("event") == Some("embacle.call_completed"))
            .map(|event| event.fields)
            .collect();
        (rows.taken(), events)
    }

    /// The 12-09 shape: the chain's head had no credit, the vendor refused
    /// every call and billed nothing, yet each wrote an estimated cost row
    /// (carnet#2083). A refused call is announced and writes no row.
    #[tokio::test]
    async fn a_call_the_provider_refused_writes_no_cost_row() {
        let refusals = [
            AppError::invalid_input(
                "Provider rejected the request: Your credit balance is too low",
            ),
            AppError::new(
                ErrorCode::ExternalRateLimited,
                "LLM provider rate limited or out of quota: 402",
            ),
            AppError::auth_invalid("invalid x-api-key"),
        ];
        for error in &refusals {
            let (rows, events) = failed_with(error).await;
            assert!(
                rows.is_empty(),
                "bug: a call refused with {:?} wrote a cost row: {rows:?}",
                error.code
            );
            let line = the_one_line(&events);
            assert_eq!(
                line.get("ok").map(String::as_str),
                Some("false"),
                "bug: a refused call is not announced as failed"
            );
            assert_eq!(
                line.get("prompt_tokens").map(String::as_str),
                Some("0"),
                "bug: a refused call is announced as having spent its prompt"
            );
        }
    }

    /// An account that is out is announced once, by `llm.account_empty`: the
    /// call it refused is logged, with no failed-call event and no row
    /// (carnet#2152).
    #[tokio::test]
    async fn a_call_an_empty_account_refused_is_not_announced_as_failed() {
        let spent = AppError::new(
            ErrorCode::ExternalRateLimited,
            "LLM provider rate limited or out of quota: anthropic: Your credit balance is too low",
        );
        let (rows, events) = failed_with(&spent).await;
        assert!(
            rows.is_empty(),
            "bug: an empty account's refusal wrote a cost row: {rows:?}"
        );
        assert!(
            events.is_empty(),
            "bug: an empty account's refusal is announced as a failed call: {events:?}"
        );
    }

    /// A call that failed after its prompt went out — a timeout, a vendor
    /// fault — still costs that prompt, estimated.
    #[tokio::test]
    async fn a_call_that_failed_after_sending_keeps_its_estimated_row() {
        let failures = [
            AppError::new(
                ErrorCode::ResourceUnavailable,
                "LLM provider timed out: 120s",
            ),
            AppError::external_service("LLM provider", "502 bad gateway"),
        ];
        for error in &failures {
            let (rows, events) = failed_with(error).await;
            assert_eq!(
                rows.len(),
                1,
                "bug: a call failed with {:?} wrote no row",
                error.code
            );
            let row = rows.first().expect("one row"); // Safe: asserted above
            assert!(
                row.token_counts_estimated,
                "bug: the failed leg's prompt is not estimated"
            );
            assert!(
                row.prompt_tokens > 0,
                "bug: the failed leg's prompt is priced at nothing"
            );
            assert!(!row.success, "bug: the failed leg's row reads as a success");
            assert_eq!(
                the_one_line(&events).get("ok").map(String::as_str),
                Some("false"),
                "bug: the failed leg is not announced as failed"
            );
        }
    }
}
