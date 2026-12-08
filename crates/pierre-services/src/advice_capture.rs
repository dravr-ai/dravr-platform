// ABOUTME: Advice capture — turns an agent's concrete recommendation into a PendingAdvice awaiting its outcome
// ABOUTME: Strategy pattern (v1 = heuristic-gated LLM extraction); runs as a step of the turn's recorded learning job
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Advice capture (P3 of coaching playbook memory)
//!
//! When the agent makes a concrete, checkable recommendation, we record a
//! [`PendingAdvice`] so the outcome evaluator can later label whether it worked
//! and reinforce the matching playbook. Capture is a swappable
//! [`AdviceCaptureStrategy`]; v1 ships [`HeuristicGatedLlmExtraction`] — a cheap
//! keyword/length gate followed by a bounded LLM extraction. The two alternative
//! strategies (an explicit `record_recommendation` tool, and every-turn
//! extraction) are documented in `DRAVR-BACKLOG.md` and implement the same trait.
//!
//! Capture is a step of the turn's recorded learning job: the turn's row in
//! `memory_extraction_jobs` carries `capture_advice`, and the one job that
//! extracts the turn's facts captures its advice after them (see
//! [`crate::memory_extraction`]). It runs after the reply reached the athlete
//! and never fails a turn; a provider that could not be called fails the
//! job, whose row the resume sweep runs again (carnet#1352). An instance that
//! is throttled or taken down once the turn's request ends therefore delays
//! the advice, never loses it.
//!
//! The extraction prompt is compiled in here for v1. Promoting it to a
//! dravr-contremaitre hot-reloadable prompt is a tracked follow-up.

use pierre_core::transport::TransportPolicy;
use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_cageux::periodization::load_ratios::ATL_CTL_RAMP_CEILING;
use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::registry::PromptRegistry;
use pierre_core::errors::{AppError, AppResult};
use pierre_database::repositories::PlaybookRepository;
use pierre_llm::call_record::{complete_recorded, LlmCallRecorder};
use pierre_llm::stage::LlmStage;
use pierre_llm::{ChatMessage, ChatProvider, ChatRequest};
use pierre_memory::playbooks::{
    sanitize_sport_slug, AdviceStatus, Band, Intervention, InterventionKind, MetricBaseline,
    OutcomeMetric, PendingAdvice, TriggerKind, TriggerPattern,
};
use serde::Deserialize;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// Minimum reply length (bytes) before the gate even considers running the
/// extractor — greetings and one-liners are never recommendations.
const MIN_REPLY_LEN: usize = 40;

/// Clamp range for the model-provided observation window, in days.
const MIN_WINDOW_DAYS: u8 = 1;
const MAX_WINDOW_DAYS: u8 = 30;

/// English + French cues the recommendation gate scans for. The platform is
/// French-first, so both are covered; the list is deliberately broad — the LLM
/// extraction is the real filter, this only screens out obvious non-advice.
const RECOMMENDATION_CUES: &[&str] = &[
    // English
    "recommend",
    "suggest",
    "try ",
    "let's",
    "should",
    "add ",
    "aim for",
    "focus on",
    "i'd ",
    "go for",
    "this week",
    "tomorrow",
    "next week",
    "keep ",
    "start ",
    // French
    "recommande",
    "suggère",
    "essaie",
    "essaye",
    "devrais",
    "ajoute",
    "vise ",
    "concentre",
    "demain",
    "cette semaine",
    "semaine prochaine",
    "commence",
    "garde",
];

/// Owned, `Clone` snapshot of a finished turn for the capture step.
///
/// `agent_slug`/`tenant_id`/`user_id` scope the resulting playbook; the two
/// message texts feed the extractor.
#[derive(Debug, Clone)]
pub struct CapturedTurn {
    /// Tenant that owns the conversation (and will own the playbook).
    pub tenant_id: String,
    /// User the advice was given to.
    pub user_id: String,
    /// Agent persona slug, or `None` for an agent-agnostic playbook.
    pub agent_slug: Option<String>,
    /// The user message that started the turn.
    pub user_message: String,
    /// The assistant reply that completed the turn.
    pub assistant_reply: String,
    /// The assistant message id, for advice provenance.
    pub source_msg_id: Option<String>,
    /// The assistant reply's stamp (carnet#769): advice captured from it
    /// carries it.
    pub transport_policy: TransportPolicy,
    /// The AI-consent keys of what the reply was drawn from (carnet#1157):
    /// advice captured from it names them.
    pub ai_consent_sources: Vec<String>,
    /// When the turn gave the advice: the baseline and the observation
    /// window start here, not whenever a throttled or resumed run reaches the
    /// capture.
    pub observed_at: Timestamp,
}

/// Pluggable mechanism for turning a finished turn into zero or more
/// [`PendingAdvice`] records. Implementations must be cheap to call on every
/// turn (gate first, spend LLM tokens only when warranted).
#[async_trait]
pub trait AdviceCaptureStrategy: Send + Sync {
    /// Extract any checkable recommendations from `turn`. An empty vec when
    /// there is nothing to capture, including a reply the extractor answered
    /// with something unparseable. Every LLM call it makes is handed to
    /// `recorder`.
    ///
    /// # Errors
    ///
    /// The provider could not be called: the capture can still be run, so
    /// the job that owes it keeps its row for the resume sweep.
    async fn capture(
        &self,
        turn: &CapturedTurn,
        provider: &ChatProvider,
        recorder: Option<&Arc<dyn LlmCallRecorder>>,
    ) -> AppResult<Vec<PendingAdvice>>;
}

/// v1 strategy: a cheap heuristic gate, then a bounded LLM extraction.
///
/// Catches advice the model did not self-tag while spending tokens only on
/// turns that look like recommendations.
///
/// Holds the prompt registry rather than the prompt text: the extraction
/// instructions are the `advice_extraction` system prompt, read on every
/// capture so a catalogue edit reaches the next turn without a deploy.
#[derive(Clone, Debug)]
pub struct HeuristicGatedLlmExtraction {
    /// Shared with every other prompt reader in the process; the registry is
    /// mutated in place by the contremaitre sync.
    prompt_registry: Arc<PromptRegistry>,
}

impl HeuristicGatedLlmExtraction {
    /// Build the strategy over the process-wide prompt registry.
    #[must_use]
    pub const fn new(prompt_registry: Arc<PromptRegistry>) -> Self {
        Self { prompt_registry }
    }
}

/// Raw advice shape returned by the extraction LLM (all stringly-typed; mapped
/// to the domain enums via `parse_lenient`).
#[derive(Debug, Deserialize)]
struct RawAdvice {
    trigger_kind: String,
    trigger_sport: Option<String>,
    trigger_magnitude: String,
    intervention_kind: String,
    intervention_magnitude: Option<i32>,
    outcome_metric: String,
    outcome_sport: Option<String>,
    window_days: u8,
}

/// Cheap, imperfect gate: is this reply worth an extraction call?
///
/// The LLM is the real filter (it returns `[]` when there is no actionable
/// advice), so this only screens out the obvious non-recommendations (greetings,
/// data dumps, questions). Covers both English and French cues since the
/// platform is French-first.
#[must_use]
pub fn looks_like_recommendation(reply: &str) -> bool {
    if reply.trim().len() < MIN_REPLY_LEN {
        return false;
    }
    let lower = reply.to_lowercase();
    RECOMMENDATION_CUES.iter().any(|cue| lower.contains(cue))
}

/// Map a raw extracted advice into a typed [`PendingAdvice`].
///
/// The baseline, the observation window and the creation stamp all start at
/// `turn.observed_at`, the moment the advice was given.
///
/// Returns `None` when it is too malformed to act on. Pure so it can be
/// unit-tested without an LLM.
#[must_use]
pub fn raw_to_pending(raw: &RawAdvicePublic, turn: &CapturedTurn) -> Option<PendingAdvice> {
    let now = turn.observed_at;
    let window_days = raw.window_days.clamp(MIN_WINDOW_DAYS, MAX_WINDOW_DAYS);
    let trigger = TriggerPattern {
        kind: TriggerKind::parse_lenient(&raw.trigger_kind),
        sport: sanitize_sport_slug(raw.trigger_sport.as_deref()),
        magnitude: Band::parse_lenient(&raw.trigger_magnitude),
    };
    let intervention = Intervention {
        kind: InterventionKind::parse_lenient(&raw.intervention_kind),
        magnitude: raw.intervention_magnitude,
    };
    let outcome_metric = metric_from_raw(
        &raw.outcome_metric,
        window_days,
        sanitize_sport_slug(raw.outcome_sport.as_deref()),
    );
    let due_by = now + Elapsed::days(i64::from(window_days));
    Some(PendingAdvice {
        id: Uuid::new_v4().to_string(),
        tenant_id: turn.tenant_id.clone(),
        user_id: turn.user_id.clone(),
        agent_slug: turn.agent_slug.clone(),
        playbook_id: None,
        trigger,
        intervention,
        outcome_metric,
        baseline: MetricBaseline { captured_at: now },
        due_by,
        status: AdviceStatus::Pending,
        label: None,
        label_source: None,
        source_msg_id: turn.source_msg_id.clone(),
        created_at: now,
        transport_policy: turn.transport_policy,
        ai_consent_sources: turn.ai_consent_sources.clone(),
    })
}

/// Public mirror of the LLM's raw advice shape so the pure mapping
/// ([`raw_to_pending`]) is unit-testable from an external test crate.
#[derive(Debug, Clone)]
pub struct RawAdvicePublic {
    /// Trigger-kind slug.
    pub trigger_kind: String,
    /// Optional trigger sport slug.
    pub trigger_sport: Option<String>,
    /// Trigger magnitude slug.
    pub trigger_magnitude: String,
    /// Intervention-kind slug.
    pub intervention_kind: String,
    /// Optional intervention magnitude.
    pub intervention_magnitude: Option<i32>,
    /// Outcome-metric slug.
    pub outcome_metric: String,
    /// Optional outcome sport slug (for `activity_completed`).
    pub outcome_sport: Option<String>,
    /// Observation window in days (clamped on use).
    pub window_days: u8,
}

impl From<RawAdvice> for RawAdvicePublic {
    fn from(r: RawAdvice) -> Self {
        Self {
            trigger_kind: r.trigger_kind,
            trigger_sport: r.trigger_sport,
            trigger_magnitude: r.trigger_magnitude,
            intervention_kind: r.intervention_kind,
            intervention_magnitude: r.intervention_magnitude,
            outcome_metric: r.outcome_metric,
            outcome_sport: r.outcome_sport,
            window_days: r.window_days,
        }
    }
}

/// Map an outcome-metric slug + window + sport to a typed [`OutcomeMetric`].
/// Unknown slugs fall back to `ActivityCompleted` — the simplest, always-valid
/// adherence signal.
fn metric_from_raw(kind: &str, window_days: u8, sport: Option<String>) -> OutcomeMetric {
    match kind {
        "hrv_delta" => OutcomeMetric::HrvDelta { window_days },
        "tsb_delta" => OutcomeMetric::TsbDelta { window_days },
        "consistency" => OutcomeMetric::Consistency { window_days },
        "ramp_rate_within" => {
            // The model does not (and cannot) name a ceiling, so the metric
            // takes cageux's `ATL_CTL_RAMP_CEILING`, the `FormBand::DeepFatigue`
            // boundary in ratio form (its doc derives it). The metric stores
            // the ceiling as `f32`, so the cast narrows it to the nearest
            // `f32`, the same value an `f32` literal of it holds.
            #[allow(clippy::cast_possible_truncation)]
            let ceiling = ATL_CTL_RAMP_CEILING as f32;
            OutcomeMetric::RampRateWithin { ceiling }
        }
        _ => OutcomeMetric::ActivityCompleted { window_days, sport },
    }
}

#[async_trait]
impl AdviceCaptureStrategy for HeuristicGatedLlmExtraction {
    async fn capture(
        &self,
        turn: &CapturedTurn,
        provider: &ChatProvider,
        recorder: Option<&Arc<dyn LlmCallRecorder>>,
    ) -> AppResult<Vec<PendingAdvice>> {
        if !looks_like_recommendation(&turn.assistant_reply) {
            debug!("advice capture: reply not recommendation-like; gate skipped LLM");
            return Ok(Vec::new());
        }
        let extraction_prompt = self.prompt_registry.advice_extraction_prompt();
        let raw = run_advice_extraction(provider, extraction_prompt.trim(), turn, recorder).await?;
        Ok(raw
            .into_iter()
            .filter_map(|r| raw_to_pending(&RawAdvicePublic::from(r), turn))
            .collect())
    }
}

/// Call the extraction LLM and parse its response into raw advice records.
///
/// The call runs on the [`LlmStage::AdviceCapture`] model when `provider` is
/// the platform's head, and its usage goes to `recorder`.
async fn run_advice_extraction(
    provider: &ChatProvider,
    extraction_prompt: &str,
    turn: &CapturedTurn,
    recorder: Option<&Arc<dyn LlmCallRecorder>>,
) -> Result<Vec<RawAdvice>, AppError> {
    let user_payload = format!(
        "User turn:\n{}\n\nCoach reply:\n{}\n\nReturn the JSON array only.",
        turn.user_message, turn.assistant_reply
    );
    let request = provider.routed(
        LlmStage::AdviceCapture,
        ChatRequest::new(vec![
            ChatMessage::system(extraction_prompt),
            ChatMessage::user(&user_payload),
        ])
        .with_temperature(0.1),
    );
    let response = complete_recorded(provider, &request, recorder)
        .await
        .map_err(|e| AppError::external_service("advice-extractor", format!("LLM: {e}")))?;
    Ok(parse_raw_advice(&response.content))
}

/// Lenient JSON-array parse: raw array, then a fenced block, then the first
/// `[`..last `]` span. Unparseable input yields an empty vec, never an error —
/// the same forgiving contract memory extraction uses.
fn parse_raw_advice(response: &str) -> Vec<RawAdvice> {
    if let Ok(parsed) = serde_json::from_str::<Vec<RawAdvice>>(response) {
        return parsed;
    }
    if let Some(start) = response.find("```json") {
        let after = &response[start + "```json".len()..];
        if let Some(end) = after.find("```") {
            if let Ok(parsed) = serde_json::from_str::<Vec<RawAdvice>>(after[..end].trim()) {
                return parsed;
            }
        }
    }
    if let (Some(s), Some(e)) = (response.find('['), response.rfind(']')) {
        if s <= e {
            if let Ok(parsed) = serde_json::from_str::<Vec<RawAdvice>>(&response[s..=e]) {
                return parsed;
            }
        }
    }
    warn!(
        length = response.len(),
        "advice extractor returned non-JSON; ignoring"
    );
    Vec::new()
}

/// Capture `turn`'s advice and persist it, if `fence` still allows it.
///
/// `fence` is awaited after the capture's LLM call and before any write: it
/// answers whether this run still holds the job that owes the advice. A run
/// throttled past its lease can find that the resume sweep claimed the row
/// and is running the same capture; it then writes nothing, so the advice is
/// not filed twice. Returns how many advice rows were persisted.
///
/// Each insert is idempotent on an identical in-flight advice, so a retried
/// job that captures the same advice again files it once.
///
/// # Errors
///
/// The provider could not be called, the fence could not be checked, or an
/// advice could not be written. Every one leaves the advice owed, so the job
/// keeps its row for the resume sweep.
pub(crate) async fn capture_and_persist(
    playbooks: &dyn PlaybookRepository,
    strategy: &dyn AdviceCaptureStrategy,
    provider: &ChatProvider,
    turn: &CapturedTurn,
    recorder: &Arc<dyn LlmCallRecorder>,
    fence: impl Future<Output = AppResult<bool>>,
) -> AppResult<usize> {
    let advice = strategy.capture(turn, provider, Some(recorder)).await?;
    if advice.is_empty() {
        return Ok(0);
    }
    if !fence.await? {
        info!(
            count = advice.len(),
            "advice capture lost its job to another run; that run files the advice"
        );
        return Ok(0);
    }
    persist_advice(playbooks, turn, &advice).await
}

/// File each of `turn`'s captured `advice`; the count filed.
///
/// # Errors
///
/// Any advice could not be written: the others are kept, and the retry's
/// identical inserts are no-ops.
async fn persist_advice(
    playbooks: &dyn PlaybookRepository,
    turn: &CapturedTurn,
    advice: &[PendingAdvice],
) -> AppResult<usize> {
    let mut persisted = 0_usize;
    let mut lost = 0_usize;
    for a in advice {
        match playbooks.insert_pending_advice(a).await {
            Ok(()) => persisted += 1,
            Err(e) => {
                error!(error = %e, "failed to persist pending advice");
                lost += 1;
            }
        }
    }
    if persisted > 0 {
        info!(
            target: "notify",
            event = "playbook.advice_captured",
            tenant_id = %turn.tenant_id,
            user_id = %turn.user_id,
            count = persisted,
            "captured coaching advice as pending"
        );
    }
    if lost > 0 {
        return Err(AppError::database(format!(
            "{lost} of {} captured advice could not be written",
            advice.len()
        )));
    }
    Ok(persisted)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures_util::stream;
    use pierre_core::llm::{
        ChatRequest as CoreChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider,
        StreamChunk, TokenUsage,
    };
    use pierre_core::models::{ConversationTurnId, UsageAttribution};
    use pierre_database::RepositoryRegistry;
    use pierre_test_support::db::create_test_db;

    use crate::llm_usage_recorder::{LlmUsageSink, UsageRepoCallRecorder};

    /// A provider that answers every call with `reply`, or refuses it when
    /// `reply` is `None`, and counts the calls it was asked for.
    struct Scripted {
        reply: Option<&'static str>,
        calls: AtomicUsize,
    }

    impl Scripted {
        fn provider(reply: Option<&'static str>) -> (ChatProvider, Arc<Self>) {
            let scripted = Arc::new(Self {
                reply,
                calls: AtomicUsize::new(0),
            });
            (
                ChatProvider::Custom(Arc::<Self>::clone(&scripted)),
                scripted,
            )
        }

        fn answer(&self) -> AppResult<String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.reply
                .map(ToOwned::to_owned)
                .ok_or_else(|| AppError::external_service("scripted", "unreachable"))
        }
    }

    #[async_trait]
    impl LlmProvider for Scripted {
        fn name(&self) -> &'static str {
            "scripted"
        }
        fn display_name(&self) -> &'static str {
            "Scripted (advice capture unit test)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            "scripted"
        }
        fn available_models(&self) -> &[String] {
            &[]
        }
        async fn complete(&self, _request: &CoreChatRequest) -> AppResult<ChatResponse> {
            Ok(ChatResponse {
                replay_blocks: None,
                content: self.answer()?,
                model: "scripted".to_owned(),
                usage: Some(TokenUsage::new(1, 1, 2)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }
        async fn complete_stream(&self, _request: &CoreChatRequest) -> AppResult<ChatStream> {
            let chunk = StreamChunk {
                delta: self.answer()?,
                is_final: true,
                finish_reason: Some("stop".to_owned()),
            };
            Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
        }
        async fn health_check(&self) -> AppResult<bool> {
            Ok(true)
        }
    }

    /// One advice the extractor answers with, in its JSON.
    const ONE_ADVICE: &str = r#"[{"trigger_kind":"hrv_drop","trigger_sport":null,"trigger_magnitude":"moderate","intervention_kind":"add_rest_day","intervention_magnitude":null,"outcome_metric":"hrv_delta","outcome_sport":null,"window_days":7}]"#;

    /// A reply past the recommendation gate.
    const RECOMMENDATION: &str =
        "I'd suggest you add one easy rest day this week to let your HRV come back up.";

    fn turn(reply: &str, observed_at: Timestamp) -> CapturedTurn {
        CapturedTurn {
            tenant_id: Uuid::new_v4().to_string(),
            user_id: Uuid::new_v4().to_string(),
            agent_slug: Some("coach".to_owned()),
            user_message: "My HRV dropped again.".to_owned(),
            assistant_reply: reply.to_owned(),
            source_msg_id: Some("m-1".to_owned()),
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: Vec::new(),
            observed_at,
        }
    }

    fn strategy() -> HeuristicGatedLlmExtraction {
        HeuristicGatedLlmExtraction::new(Arc::new(PromptRegistry::new()))
    }

    /// A recorder no test reads: the capture's billing is pinned by the
    /// side-call usage suite.
    fn recorder(repos: &RepositoryRegistry) -> Arc<dyn LlmCallRecorder> {
        Arc::new(UsageRepoCallRecorder::new(
            LlmUsageSink::new(Arc::clone(&repos.llm_usage)),
            Uuid::new_v4().to_string(),
            Uuid::new_v4().to_string(),
            None,
            ConversationTurnId::new(),
            LlmStage::AdviceCapture.call_type(),
            UsageAttribution::background(LlmStage::AdviceCapture.call_type(), None),
        ))
    }

    /// The pending advice on file for `turn`'s athlete, whatever its window.
    async fn advice_of(
        playbooks: &dyn PlaybookRepository,
        turn: &CapturedTurn,
    ) -> Vec<PendingAdvice> {
        let far_future = Timestamp::now() + Elapsed::days(365);
        playbooks
            .due_pending_advice(far_future.epoch_seconds(), 1000)
            .await
            .unwrap()
            .into_iter()
            .filter(|a| a.user_id == turn.user_id)
            .collect()
    }

    #[tokio::test]
    async fn a_held_fence_files_the_captured_advice_under_the_turn() {
        let db = create_test_db().await.unwrap();
        let repos = db.repositories();
        let (provider, _) = Scripted::provider(Some(ONE_ADVICE));
        let turn = turn(RECOMMENDATION, Timestamp::now());

        let filed = capture_and_persist(
            repos.playbooks.as_ref(),
            &strategy(),
            &provider,
            &turn,
            &recorder(repos),
            async { Ok(true) },
        )
        .await
        .unwrap();

        assert_eq!(filed, 1, "one captured advice is filed under a held fence");
        let advice = advice_of(repos.playbooks.as_ref(), &turn).await;
        assert_eq!(advice.len(), 1, "{advice:?}");
        assert_eq!(
            advice[0].tenant_id, turn.tenant_id,
            "the advice is filed under the turn's tenant"
        );
        assert_eq!(
            advice[0].source_msg_id.as_deref(),
            Some("m-1"),
            "the advice keeps the turn's source message"
        );
    }

    // carnet#1352: a run throttled past its lease finds the sweep holding its
    // row and running the same capture; filing it too would file it twice.
    #[tokio::test]
    async fn a_refusing_fence_files_nothing() {
        let db = create_test_db().await.unwrap();
        let repos = db.repositories();
        let (provider, scripted) = Scripted::provider(Some(ONE_ADVICE));
        let turn = turn(RECOMMENDATION, Timestamp::now());

        let filed = capture_and_persist(
            repos.playbooks.as_ref(),
            &strategy(),
            &provider,
            &turn,
            &recorder(repos),
            async { Ok(false) },
        )
        .await
        .unwrap();

        assert_eq!(filed, 0, "a refusing fence files nothing");
        assert_eq!(scripted.calls.load(Ordering::SeqCst), 1, "the capture ran");
        assert_eq!(
            advice_of(repos.playbooks.as_ref(), &turn).await,
            Vec::new(),
            "no advice is stored when the fence refuses"
        );
    }

    // The provider failing used to log and capture nothing, so the advice was
    // lost; it is now the job's error, and the job keeps its row.
    #[tokio::test]
    async fn an_unreachable_provider_is_an_error_the_job_retries() {
        let db = create_test_db().await.unwrap();
        let repos = db.repositories();
        let (provider, _) = Scripted::provider(None);
        let turn = turn(RECOMMENDATION, Timestamp::now());

        let filed = capture_and_persist(
            repos.playbooks.as_ref(),
            &strategy(),
            &provider,
            &turn,
            &recorder(repos),
            async { Ok(true) },
        )
        .await;

        assert!(filed.is_err(), "{filed:?}");
        assert_eq!(
            advice_of(repos.playbooks.as_ref(), &turn).await,
            Vec::new(),
            "a failed capture stores no advice"
        );
    }

    #[tokio::test]
    async fn a_reply_that_is_no_recommendation_costs_no_call() {
        let db = create_test_db().await.unwrap();
        let repos = db.repositories();
        let (provider, scripted) = Scripted::provider(Some(ONE_ADVICE));
        let turn = turn("Nice work!", Timestamp::now());

        let filed = capture_and_persist(
            repos.playbooks.as_ref(),
            &strategy(),
            &provider,
            &turn,
            &recorder(repos),
            async { Ok(true) },
        )
        .await
        .unwrap();

        assert_eq!(filed, 0, "a reply with no recommendation files nothing");
        assert_eq!(
            scripted.calls.load(Ordering::SeqCst),
            0,
            "a reply with no recommendation makes no provider call"
        );
    }

    // A run that reaches the capture an hour after the turn (throttled, or
    // resumed by the sweep) anchors the advice on the turn, not on the run.
    #[test]
    fn the_window_starts_when_the_advice_was_given() {
        let given = Timestamp::now() - Elapsed::hours(1);
        let raw = RawAdvicePublic {
            trigger_kind: "hrv_drop".to_owned(),
            trigger_sport: None,
            trigger_magnitude: "moderate".to_owned(),
            intervention_kind: "add_rest_day".to_owned(),
            intervention_magnitude: None,
            outcome_metric: "hrv_delta".to_owned(),
            outcome_sport: None,
            window_days: 7,
        };

        let advice = raw_to_pending(&raw, &turn(RECOMMENDATION, given)).unwrap();

        assert_eq!(
            advice.baseline.captured_at, given,
            "the baseline is anchored on the turn, not the run"
        );
        assert_eq!(
            advice.created_at, given,
            "the advice is created at the turn's instant"
        );
        assert_eq!(
            advice.due_by,
            given + Elapsed::days(7),
            "the window runs its days from the turn's instant"
        );
    }
}
