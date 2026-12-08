// ABOUTME: Outcome evaluator — the reinforcement loop that labels due advice from real data and updates playbooks
// ABOUTME: Hybrid labeler (deterministic data heuristics + LLM judge for ambiguous cases); a background scheduler
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Outcome evaluator (P4 of coaching playbook memory)
//!
//! A background scheduler scans pending advice whose observation window has
//! closed, reads the athlete's own activity/health data over that window, and
//! labels whether the recommendation worked — then folds the label into the
//! matching playbook's reinforcement counters. Labeling is **hybrid**:
//! deterministic data rules decide the clear cases for free, and an LLM judge
//! resolves only the ambiguous ones (a small near-threshold delta).
//!
//! Three outcomes per advice: `Labeled` (recorded + advice marked labeled),
//! `Expire` (window closed with no usable data — never reinforces), and `Retry`
//! (a transient read error — left pending for the next tick).
//!
//! ## What the judge may see
//!
//! The judge is a model, so every read an evaluation makes runs as a read for
//! a model ([`ai_scope::for_model`]) on a platform job: the activities are
//! filtered by each provider's terms, each recovery reading by its data
//! source's terms before readings are merged per day, and the training
//! history is the series recomputed from the permitted activities whenever
//! anything in the window is withheld ([`history_rows_for_model`]) — never
//! the persisted rollup, which sums every stored session (carnet#734).

use std::env;
use std::sync::Arc;
use std::time::Duration;

use crate::llm_usage_recorder::{background_charge, LlmUsageSink, UsageRepoCallRecorder};
use crate::memory_tier::MemoryReach;
use crate::periodic::spawn_periodic;
use crate::provider_notice::under_ai_consent;
use crate::stored_health::{self, SourceFilter};
use crate::training_history_read::{history_rows_for_model, HistoryHandles};
use dravr_cageux::config::intelligence::AlgorithmConfig;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::cageux_config::CageuxConfigRegistry;
use pierre_contremaitre::registry::PromptRegistry;
use pierre_core::ai_policy::ProviderTerms;
use pierre_core::constants::oauth_providers::union_consent_sources;
use pierre_core::models::{
    Activity, ConversationTurnId, Merged, SportType, StoredRecoveryMetrics, TenantId,
};
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_database::repositories::RecordedOutcome;
use pierre_database::RepositoryRegistry;
use pierre_llm::call_record::LlmCallRecorder;
use pierre_llm::judge::{ask_for_json, judge_request};
use pierre_llm::stage::LlmStage;
use pierre_llm::ChatProvider;
use pierre_memory::playbooks::{LabelSource, OutcomeLabel, OutcomeMetric, PendingAdvice};
use pierre_providers::ai_scope;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use serde::Deserialize;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// Env var controlling how often the evaluator scans for due advice.
pub const OUTCOME_EVAL_INTERVAL_ENV_VAR: &str = "PIERRE_OUTCOME_EVAL_INTERVAL_SECS";
/// Default scan cadence — hourly. Outcomes resolve on a day scale, so an hourly
/// sweep is timely without being chatty.
const DEFAULT_OUTCOME_EVAL_INTERVAL_SECS: u64 = 3600;
/// How many due advice rows to process per tick.
const EVAL_BATCH_SIZE: i64 = 50;
/// Grace horizon past `due_by` after which advice that keeps failing to read its
/// window data is expired rather than retried forever. Without this backstop a
/// permanently-failing row would re-`Retry` every tick and, because the scan is
/// oldest-first and capped at `EVAL_BATCH_SIZE`, head-of-line block newer advice.
const RETRY_STALENESS_SECS: i64 = 7 * 24 * 3600;
/// Upper bound on activities pulled for one window — a window is days, so this
/// never truncates a real working set.
const ACTIVITY_SCAN_LIMIT: i64 = 200;

/// HRV dead-band in milliseconds: a smaller change is "no clear movement" and is
/// escalated to the LLM judge rather than called a success or failure.
const HRV_DEAD_BAND_MS: f64 = 3.0;
/// TSB (form) dead-band in TSS points.
const TSB_DEAD_BAND: f64 = 3.0;

/// What to do with one piece of due advice after evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdviceResolution {
    /// Labeled — record the outcome and mark the advice labeled.
    Labeled(OutcomeLabel, LabelSource),
    /// Window closed with no usable data — mark expired (never reinforces).
    Expire,
    /// Transient read failure — leave pending for the next tick.
    Retry,
}

/// Verdict shape returned by the LLM judge.
#[derive(Debug, Deserialize)]
struct JudgeVerdict {
    verdict: String,
}

/// The pure labelling rules (unit-tested without a DB or LLM).
mod labels;
pub use labels::{
    activity_completed_label, consistency_label, delta_label, peak_atl_ctl_ratio,
    ramp_within_label, DeltaVerdict,
};

// ---- Async evaluation (reads the data layer; may call the LLM judge) ----

/// What one sweep evaluates with: the data, the judge, and what governs what
/// the judge may see.
#[derive(Clone, Copy)]
struct SweepInputs<'a> {
    repos: &'a RepositoryRegistry,
    chat_provider: Option<&'a ChatProvider>,
    /// Instructions for the LLM judge — the `outcome_judge` system prompt,
    /// invoked only for ambiguous (near-threshold) cases, with a short data
    /// summary as the user message.
    judge_prompt: &'a str,
    /// Each provider's terms: what of the athlete's data the judge may see.
    terms: &'a dyn ProviderTerms,
    /// The training-load configuration a recomputed history is scored by.
    algorithms: &'a AlgorithmConfig,
    /// Where the judge's `llm_usage` rows go.
    usage: &'a LlmUsageSink,
}

/// Everything one advice evaluation needs, bundled so each per-metric helper
/// takes a single argument (and keeps argument counts in check). `tenant_id` is
/// `Copy`, so the training read can take it by value.
struct EvalCtx<'a> {
    inputs: SweepInputs<'a>,
    user_id: Uuid,
    tenant_id: TenantId,
    advice: &'a PendingAdvice,
}

impl EvalCtx<'_> {
    fn start(&self) -> Timestamp {
        self.advice.created_at
    }
    fn end(&self) -> Timestamp {
        self.advice.due_by
    }
    fn repos(&self) -> &RepositoryRegistry {
        self.inputs.repos
    }

    /// The athlete's workouts over the window, as the judge may see them: the
    /// stored copies the provider terms let it see, each workout's copies
    /// merged into one session ([`merge_duplicates`]) so a ride held live and
    /// in the athlete's export is judged once. `None` on a read failure.
    async fn window_activities(&self) -> Option<Vec<Activity>> {
        match self
            .repos()
            .activity_cache
            .get_cached_activities(
                self.user_id,
                &self.tenant_id,
                None,
                self.start(),
                self.end(),
                ACTIVITY_SCAN_LIMIT,
            )
            .await
        {
            Ok(acts) => Some(
                merge_duplicates(
                    ai_scope::filter_activities(self.inputs.terms, acts),
                    &DedupConfig::from_env(),
                )
                .0,
            ),
            Err(e) => {
                warn!(error = %e, "activity read failed; will retry");
                None
            }
        }
    }

    /// The athlete's recovery days over the window, each row governed by its
    /// data source's provider terms and then merged into one record per
    /// date, ordered by date. `None` when the readings or the athlete's data
    /// sources cannot be read: a reading whose provider cannot be named never
    /// reaches the judge.
    async fn window_recovery(&self) -> Option<Vec<Merged<StoredRecoveryMetrics>>> {
        stored_health::merged_recovery(
            self.repos(),
            self.inputs.terms,
            self.user_id,
            &self.tenant_id,
            (self.start(), self.end()),
            SourceFilter::All,
            stored_health::as_stored,
        )
        .await
        .inspect_err(|e| warn!(error = %e, "recovery read failed; will retry"))
        .ok()
        .map(|read| read.records)
    }
}

/// Parse the advice's stringified ids back to the `Uuid` + `TenantId` the data
/// repos require. `None` (with a warning) when malformed — the caller expires.
fn parse_advice_ids(advice: &PendingAdvice) -> Option<(Uuid, TenantId)> {
    if let (Ok(uid), Ok(tid)) = (
        Uuid::parse_str(&advice.user_id),
        TenantId::parse_str(&advice.tenant_id),
    ) {
        Some((uid, tid))
    } else {
        warn!(advice_id = %advice.id, "advice has non-UUID tenant/user; expiring");
        None
    }
}

/// Evaluate one piece of due advice against the athlete's data, dispatching on
/// the outcome metric.
///
/// Every read runs as a read for a model on a platform job: the judge is a
/// model, and its verdict only reaches the athlete's own surfaces.
async fn evaluate_advice(advice: &PendingAdvice, inputs: SweepInputs<'_>) -> AdviceResolution {
    let Some((user_id, tenant_id)) = parse_advice_ids(advice) else {
        return AdviceResolution::Expire;
    };
    let ctx = EvalCtx {
        inputs,
        user_id,
        tenant_id,
        advice,
    };
    // Boxed: the history recompute makes the evaluation future large, and
    // every caller up to the scheduler would otherwise carry it inline.
    // The judge reads under the athlete's AI consents (carnet#726).
    Box::pin(ai_scope::serve_over(
        Transport::PlatformJob,
        ai_scope::for_model(under_ai_consent(
            ctx.inputs.repos,
            ctx.tenant_id.as_uuid(),
            ctx.user_id,
            evaluate_metric(&ctx),
        )),
    ))
    .await
}

/// Dispatch one evaluation on its outcome metric.
async fn evaluate_metric(ctx: &EvalCtx<'_>) -> AdviceResolution {
    match &ctx.advice.outcome_metric {
        OutcomeMetric::ActivityCompleted { sport, .. } => {
            eval_activity_completed(ctx, sport.as_deref()).await
        }
        OutcomeMetric::HrvDelta { .. } => eval_hrv(ctx).await,
        OutcomeMetric::TsbDelta { .. } | OutcomeMetric::RampRateWithin { .. } => {
            eval_training(ctx).await
        }
        OutcomeMetric::Consistency { window_days } => eval_consistency(ctx, *window_days).await,
    }
}

/// Adherence: did a matching activity land in the window?
async fn eval_activity_completed(ctx: &EvalCtx<'_>, sport: Option<&str>) -> AdviceResolution {
    let Some(acts) = ctx.window_activities().await else {
        return AdviceResolution::Retry;
    };
    let any = !acts.is_empty();
    let matched = sport.map_or(any, |slug| {
        let want = SportType::from_internal_string(slug);
        acts.iter().any(|a| a.sport_type() == &want)
    });
    resolve_data(activity_completed_label(matched, any))
}

/// Recovery: did HRV improve over the window?
async fn eval_hrv(ctx: &EvalCtx<'_>) -> AdviceResolution {
    // One record per date across the athlete's sources, ordered by date, so
    // a day two providers both reported counts once.
    let Some(recs) = ctx.window_recovery().await else {
        return AdviceResolution::Retry;
    };
    // HRV is captured sporadically, so the earliest/latest record in the window
    // may carry no HRV. Take the first and last records that actually have a
    // value so a boundary `None` cannot discard a computable mid-window delta.
    let before = recs.iter().find_map(|m| m.record.daily_hrv());
    let after = recs.iter().rev().find_map(|m| m.record.daily_hrv());
    let verdict = delta_label(before, after, true, HRV_DEAD_BAND_MS);
    self_or_judge(ctx, verdict, "HRV (ms)", before, after).await
}

/// Consistency: did the athlete hold a reasonable session cadence?
async fn eval_consistency(ctx: &EvalCtx<'_>, window_days: u8) -> AdviceResolution {
    let Some(acts) = ctx.window_activities().await else {
        return AdviceResolution::Retry;
    };
    // ~2 sessions per week target over the window.
    let expected = ((f64::from(window_days) / 7.0) * 2.0).round();
    let count = u32::try_from(acts.len()).unwrap_or(u32::MAX);
    let verdict = consistency_label(count, expected_as_u32(expected));
    self_or_judge(
        ctx,
        verdict,
        "sessions",
        Some(f64::from(count)),
        Some(expected),
    )
    .await
}

/// TSB delta / peak ATL:CTL: read training-history rows over the window.
///
/// The rows the judge may read: the persisted rollup when nothing in the
/// window is withheld, else the series recomputed from the permitted sessions.
async fn eval_training(ctx: &EvalCtx<'_>) -> AdviceResolution {
    let from = ctx.start().utc_date();
    let to = ctx.end().utc_date();
    let sources = HistoryHandles {
        repos: ctx.repos(),
        terms: ctx.inputs.terms,
        algorithms: ctx.inputs.algorithms,
    };
    let hist = match history_rows_for_model(sources, ctx.tenant_id, ctx.user_id, from, to).await {
        Ok(h) => h,
        Err(e) => {
            warn!(error = %e, "training-history read failed; will retry");
            return AdviceResolution::Retry;
        }
    };
    match &ctx.advice.outcome_metric {
        OutcomeMetric::TsbDelta { .. } => {
            let before = hist.first().map(|d| d.tsb);
            let after = hist.last().map(|d| d.tsb);
            let verdict = delta_label(before, after, true, TSB_DEAD_BAND);
            self_or_judge(ctx, verdict, "TSB", before, after).await
        }
        OutcomeMetric::RampRateWithin { ceiling } => {
            // The ceiling is an EMA ATL/CTL ratio, so the window is judged
            // on its peak ratio, never on the CTL ramp rate in points.
            let peak = peak_atl_ctl_ratio(hist.iter().map(|d| (d.atl, d.ctl)));
            resolve_data(peak.map(|r| ramp_within_label(r, f64::from(*ceiling))))
        }
        // Unreachable: this fn is only dispatched for the two training metrics.
        _ => AdviceResolution::Expire,
    }
}

/// Clamp a small non-negative `f64` session target to `u32`.
fn expected_as_u32(expected: f64) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        expected.max(0.0) as u32
    }
}

/// Map a heuristic label (`None` => no data) to a resolution; data-sourced.
fn resolve_data(label: Option<OutcomeLabel>) -> AdviceResolution {
    label.map_or(AdviceResolution::Expire, |l| {
        AdviceResolution::Labeled(l, LabelSource::DataHeuristic)
    })
}

/// Resolve a delta verdict: a clear verdict is data-sourced; an ambiguous one is
/// escalated to the LLM judge (falling back to the heuristic when no provider).
async fn self_or_judge(
    ctx: &EvalCtx<'_>,
    verdict: DeltaVerdict,
    metric_label: &str,
    before: Option<f64>,
    after: Option<f64>,
) -> AdviceResolution {
    let Some(tentative) = verdict.label else {
        return AdviceResolution::Expire;
    };
    if !verdict.ambiguous {
        return AdviceResolution::Labeled(tentative, LabelSource::DataHeuristic);
    }
    run_judge(ctx, metric_label, before, after).await.map_or(
        AdviceResolution::Labeled(tentative, LabelSource::DataHeuristic),
        |label| AdviceResolution::Labeled(label, LabelSource::LlmJudge),
    )
}

/// Ask the LLM judge to resolve an ambiguous case. Returns `None` when there is
/// no provider or the call fails.
///
/// The judge runs on the [`LlmStage::OutcomeEvaluation`] model when the
/// provider is the platform's head, and writes an `llm_usage` row for the
/// advice's athlete. An evaluation answers no turn — it is a sweep's own unit
/// of work, the way a direct MCP tool call is — so its row is keyed on a turn
/// id minted for it.
async fn run_judge(
    ctx: &EvalCtx<'_>,
    metric_label: &str,
    before: Option<f64>,
    after: Option<f64>,
) -> Option<OutcomeLabel> {
    let provider = ctx.inputs.chat_provider?;
    // The judge reads the advice: never advice drawn from data whose AI
    // consent the athlete has withdrawn, nor from data kept out of the
    // agent's memory (carnet#1157, #1158). The heuristic's label stands.
    if !ai_scope::admit_consent_sources(&ctx.advice.ai_consent_sources, true) {
        return None;
    }
    // The advice is the raw material of the agent's playbooks, its memory
    // (T3): it reaches the judge only under the athlete's `sensitive_t3`
    // (JF 2026-11-25, "Gate on tier consent", carnet#1544), the scope above
    // carrying their consents.
    if !MemoryReach::now().reads_memory() {
        return None;
    }
    let summary = format!(
        "Recommendation: a '{}' intervention for a '{}' trigger. Observed {metric_label}: {} -> {} over the window. Did it work?",
        ctx.advice.intervention.kind.as_str(),
        ctx.advice.trigger.kind.as_str(),
        before.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1}")),
        after.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1}")),
    );
    let request = provider.routed(
        LlmStage::OutcomeEvaluation,
        judge_request(ctx.inputs.judge_prompt, &summary, 0.0),
    );
    let call_type = LlmStage::OutcomeEvaluation.call_type();
    let recorder: Arc<dyn LlmCallRecorder> = Arc::new(UsageRepoCallRecorder::new(
        ctx.inputs.usage.clone(),
        ctx.tenant_id.to_string(),
        ctx.user_id.to_string(),
        None,
        ConversationTurnId::new(),
        call_type,
        background_charge(ctx.inputs.repos, ctx.user_id, call_type).await,
    ));
    match ask_for_json::<JudgeVerdict>(provider, &request, Some(&recorder)).await {
        Ok(v) => Some(OutcomeLabel::parse_lenient(&v.verdict)),
        Err(e) => {
            warn!(error = %e, "outcome LLM judge failed; falling back to heuristic");
            None
        }
    }
}

// ---- Scheduler ----

/// Spawn the background outcome evaluator.
///
/// A [`spawn_periodic`] loop whose schedule
/// lives in the worker ledger, so a restart resumes it; each tick scans due
/// advice, evaluates it, and records the outcome. Best-effort — every error
/// is logged, never propagated. Needs the shared [`ChatProvider`] singleton for
/// the LLM judge; without it, ambiguous cases fall back to the data heuristic.
/// `provider_terms` (the provider registry) governs what the judge may see,
/// and `cageux` scores a history recomputed without withheld sessions.
pub fn spawn_outcome_evaluator(
    repos: Arc<RepositoryRegistry>,
    chat_provider: Option<Arc<ChatProvider>>,
    prompt_registry: Arc<PromptRegistry>,
    provider_terms: Arc<dyn ProviderTerms>,
    cageux: Arc<CageuxConfigRegistry>,
) {
    let interval_secs = env::var(OUTCOME_EVAL_INTERVAL_ENV_VAR)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(DEFAULT_OUTCOME_EVAL_INTERVAL_SECS);
    let ledger = Arc::clone(&repos.worker_runs);
    let usage = LlmUsageSink::new(Arc::clone(&repos.llm_usage));
    spawn_periodic(
        "outcome evaluator",
        Duration::from_secs(interval_secs),
        ledger,
        move || {
            let repos = Arc::clone(&repos);
            let chat_provider = chat_provider.clone();
            // Read per sweep, not once at spawn: the judge instructions
            // hot-reload from the catalogue like every other system prompt.
            let judge_prompt = prompt_registry.outcome_judge_prompt();
            let provider_terms = Arc::clone(&provider_terms);
            let config = cageux.current();
            let usage = usage.clone();
            async move {
                run_one_sweep(SweepInputs {
                    repos: &repos,
                    chat_provider: chat_provider.as_deref(),
                    judge_prompt: judge_prompt.trim(),
                    terms: provider_terms.as_ref(),
                    algorithms: &config.algorithms,
                    usage: &usage,
                })
                .await;
                Ok(())
            }
        },
    );
}

/// One scan-and-label sweep over the currently-due advice.
async fn run_one_sweep(inputs: SweepInputs<'_>) {
    let now = Timestamp::now().epoch_seconds();
    let due = match inputs
        .repos
        .playbooks
        .due_pending_advice(now, EVAL_BATCH_SIZE)
        .await
    {
        Ok(d) => d,
        Err(e) => {
            warn!(error = %e, "outcome evaluator: due-advice scan failed");
            return;
        }
    };
    let mut labeled = 0_usize;
    for advice in &due {
        if process_one_advice(advice, inputs).await {
            labeled += 1;
        }
    }
    if labeled > 0 {
        debug!(
            labeled,
            scanned = due.len(),
            "outcome evaluator sweep complete"
        );
    }
}

/// Resolve and persist one piece of advice. Returns `true` when it was labeled.
async fn process_one_advice(advice: &PendingAdvice, inputs: SweepInputs<'_>) -> bool {
    let repos = inputs.repos;
    // The label is derived from the athlete's data over the window: the
    // playbook it reinforces is as strict as that data and the advice
    // (carnet#769), and names the consents of both (carnet#1157).
    let observed = ai_scope::Provenance::new();
    let resolution = ai_scope::tracking(observed.clone(), evaluate_advice(advice, inputs)).await;
    match resolution {
        AdviceResolution::Labeled(label, source) => {
            let derived = Derivation {
                transport_policy: advice.transport_policy.strictest(observed.policy()),
                ai_consent_sources: union_consent_sources(
                    &advice.ai_consent_sources,
                    &observed.consent_sources(),
                ),
            };
            record_and_mark(repos, advice, label, source, &derived).await
        }
        AdviceResolution::Expire => {
            expire_advice(repos, advice).await;
            false
        }
        AdviceResolution::Retry => {
            // Expire a row that has kept failing well past its window so a
            // permanent read failure cannot head-of-line block the oldest-first
            // scan forever; a normal transient failure just waits for next tick.
            if Timestamp::now().epoch_seconds() - advice.due_by.epoch_seconds()
                > RETRY_STALENESS_SECS
            {
                expire_advice(repos, advice).await;
            }
            false
        }
    }
}

/// Mark one piece of advice expired (tenant-scoped); log-and-swallow on error.
async fn expire_advice(repos: &RepositoryRegistry, advice: &PendingAdvice) {
    if let Err(e) = repos
        .playbooks
        .mark_advice_expired(&advice.tenant_id, &advice.id)
        .await
    {
        error!(error = %e, "failed to mark advice expired");
    }
}

/// What a labelled outcome was derived from: the advice and the window its
/// label read.
struct Derivation {
    /// The stricter of the advice's stamp and the window's (carnet#769).
    transport_policy: TransportPolicy,
    /// The consent keys of both (carnet#1157).
    ai_consent_sources: Vec<String>,
}

/// Atomically record an outcome into its playbook and mark the advice labeled.
///
/// Uses the one-transaction repository path
/// ([`pierre_database::repositories::PlaybookRepository::record_outcome_and_label`]),
/// then emits the `playbook.outcome_labeled` notify event on success. Returns
/// `true` only when the outcome was durably recorded.
async fn record_and_mark(
    repos: &RepositoryRegistry,
    advice: &PendingAdvice,
    label: OutcomeLabel,
    source: LabelSource,
    derived: &Derivation,
) -> bool {
    let outcome = RecordedOutcome {
        tenant_id: &advice.tenant_id,
        user_id: &advice.user_id,
        agent_slug: advice.agent_slug.as_deref(),
        trigger: &advice.trigger,
        intervention: &advice.intervention,
        outcome_metric: &advice.outcome_metric,
        label,
        at: Timestamp::now(),
        transport_policy: derived.transport_policy,
        ai_consent_sources: &derived.ai_consent_sources,
    };
    match repos
        .playbooks
        .record_outcome_and_label(&outcome, &advice.id, source)
        .await
    {
        Ok(_playbook_id) => {
            info!(
                target: "notify",
                event = "playbook.outcome_labeled",
                tenant_id = %advice.tenant_id,
                user_id = %advice.user_id,
                label = label.as_str(),
                source = source.as_str(),
                "labeled coaching advice outcome"
            );
            true
        }
        Err(e) => {
            error!(error = %e, "failed to record and label playbook outcome");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_database::repositories::WellnessWriteMode;
    use pierre_test_support::numbers::mentions_number;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use dravr_tronc::dates::Elapsed;
    use embacle::types::{
        ChatStream as EmbacleChatStream, LlmProvider as EmbacleLlmProvider, RunnerError, TokenUsage,
    };
    use pierre_core::constants::oauth_providers::{
        sensitive_display_name, NoticeKind, GARMIN, SENSITIVE_T3, WHOOP,
    };
    use pierre_core::errors::AppError;
    use pierre_llm::config::LlmProviderType;
    use pierre_llm::stage::{StageModels, COPILOT_SDK_BACKGROUND_MODEL};
    use pierre_llm::{ChatRequest, ChatResponse, ChatStream, EmbacleProvider, LlmCapabilities};
    use pierre_memory::playbooks::{
        AdviceStatus, Band, Intervention, InterventionKind, MetricBaseline, TriggerKind,
        TriggerPattern,
    };
    use tokio::time::sleep;

    use super::*;
    use crate::provider_notice::grant_consent;
    use crate::training_history_read::tests::{athlete, noon, relayed, Athlete, NolioTerms, RELAY};
    use pierre_core::models::{DataSource, DeviceType};
    use pierre_llm::LlmProvider;

    /// A judge that records every user message it is asked about.
    struct RecordingJudge {
        asked: Arc<Mutex<Vec<String>>>,
        models: Vec<String>,
    }

    impl RecordingJudge {
        fn wired() -> (ChatProvider, Arc<Mutex<Vec<String>>>) {
            let asked = Arc::new(Mutex::new(Vec::new()));
            let judge = Self {
                asked: Arc::clone(&asked),
                models: vec!["recording-judge".to_owned()],
            };
            (ChatProvider::Custom(Arc::new(judge)), asked)
        }
    }

    #[async_trait]
    impl LlmProvider for RecordingJudge {
        fn name(&self) -> &'static str {
            "recording-judge"
        }
        fn display_name(&self) -> &'static str {
            "Recording Judge"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            "recording-judge"
        }
        fn available_models(&self) -> &[String] {
            &self.models
        }
        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
            let mut asked = self.asked.lock().unwrap();
            asked.extend(request.messages.iter().map(|m| m.content.clone()));
            Ok(ChatResponse {
                replay_blocks: None,
                content: r#"{"verdict":"neutral"}"#.to_owned(),
                model: "recording-judge".to_owned(),
                usage: None,
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }
        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            Err(AppError::internal("the outcome judge never streams"))
        }
        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// Advice given seven days ago whose window closes now.
    fn advice(fx: &Athlete, outcome_metric: OutcomeMetric) -> PendingAdvice {
        let now = Timestamp::now();
        PendingAdvice {
            id: Uuid::new_v4().to_string(),
            tenant_id: fx.tenant.to_string(),
            user_id: fx.user_id.to_string(),
            agent_slug: None,
            playbook_id: None,
            trigger: TriggerPattern {
                kind: TriggerKind::LoadRamp,
                sport: None,
                magnitude: Band::Moderate,
            },
            intervention: Intervention {
                kind: InterventionKind::EasyBlock,
                magnitude: Some(3),
            },
            outcome_metric,
            baseline: MetricBaseline {
                captured_at: now - Elapsed::days(7),
            },
            due_by: now,
            status: AdviceStatus::Pending,
            label: None,
            label_source: None,
            source_msg_id: None,
            created_at: now - Elapsed::days(7),
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: Vec::new(),
        }
    }

    /// The athlete gives `sensitive_t3`: the advice is the agent's memory
    /// (T3), which the judge reads only under it (carnet#1544).
    async fn allow_memory(fx: &Athlete) {
        let brand = sensitive_display_name(SENSITIVE_T3).unwrap();
        let repos = fx.db.repositories();
        grant_consent(
            repos,
            fx.tenant.as_uuid(),
            fx.user_id,
            SENSITIVE_T3,
            NoticeKind::AiConsent,
            brand,
        )
        .await
        .unwrap();
    }

    /// Evaluate `advice` under the Nolio terms, returning what the judge read.
    async fn judge_reads(fx: &Athlete, advice: &PendingAdvice) -> (AdviceResolution, Vec<String>) {
        let (judge, asked) = RecordingJudge::wired();
        let algorithms = AlgorithmConfig::default();
        let usage = LlmUsageSink::new(Arc::clone(&fx.db.repositories().llm_usage));
        let inputs = SweepInputs {
            repos: fx.db.repositories(),
            chat_provider: Some(&judge),
            judge_prompt: "Label the outcome.",
            terms: &NolioTerms,
            algorithms: &algorithms,
            usage: &usage,
        };
        let resolution = evaluate_advice(advice, inputs).await;
        let asked = asked.lock().unwrap().clone();
        (resolution, asked)
    }

    #[tokio::test]
    async fn the_judge_never_counts_a_session_the_terms_withhold() {
        let fx = athlete().await;
        allow_memory(&fx).await;
        fx.cache(&[
            relayed("g", "Garmin tempo", "garmin", noon(3)),
            relayed("z", "Secret zepp ride", "zepp", noon(2)),
        ])
        .await;

        let advice = advice(&fx, OutcomeMetric::Consistency { window_days: 7 });
        let (resolution, asked) = judge_reads(&fx, &advice).await;

        // Two sessions meet the two-a-week target outright; the one the judge
        // may see is short of it, so the case is ambiguous and reaches it.
        assert_eq!(
            resolution,
            AdviceResolution::Labeled(OutcomeLabel::Neutral, LabelSource::LlmJudge)
        );
        let summary = asked.last().expect("the judge was asked");
        assert!(
            summary.contains("sessions: 1.0 -> 2.0"),
            "only the permitted session is counted: {summary}"
        );
        assert!(asked.iter().all(|m| !m.contains("zepp")));
    }

    #[tokio::test]
    async fn the_judge_counts_a_ride_held_live_and_in_the_export_once() {
        let fx = athlete().await;
        allow_memory(&fx).await;
        fx.cache_strava_twins(3).await;

        let advice = advice(&fx, OutcomeMetric::Consistency { window_days: 7 });
        let (resolution, asked) = judge_reads(&fx, &advice).await;

        // Two copies would meet the two-a-week target outright; one workout
        // is short of it, so the case is ambiguous and reaches the judge.
        assert_eq!(
            resolution,
            AdviceResolution::Labeled(OutcomeLabel::Neutral, LabelSource::LlmJudge)
        );
        let summary = asked.last().expect("the judge was asked");
        assert!(
            summary.contains("sessions: 1.0 -> 2.0"),
            "the capture and the export are one session: {summary}"
        );
    }

    #[tokio::test]
    async fn the_judge_never_reads_a_rollup_that_summed_a_withheld_session() {
        let control = athlete().await;
        allow_memory(&control).await;
        control.cache_garmin_history(200).await;
        let to = Timestamp::now().utc_date();
        control
            .persist_rollup(to - Elapsed::days(7), to, 42.0)
            .await;
        let advice_for = |fx: &Athlete| advice(fx, OutcomeMetric::TsbDelta { window_days: 7 });
        let (_, asked) = judge_reads(&control, &advice_for(&control)).await;
        assert!(
            asked.iter().any(|m| m.contains("TSB: 42.0 -> 42.0")),
            "with nothing withheld the judge reads the stored rollup: {asked:?}"
        );

        let fx = athlete().await;
        allow_memory(&fx).await;
        fx.cache_garmin_history(200).await;
        fx.persist_rollup(to - Elapsed::days(7), to, 42.0).await;
        fx.cache(&[relayed("z", "Secret zepp ride", "zepp", noon(2))])
            .await;
        let (_, asked) = judge_reads(&fx, &advice_for(&fx)).await;
        assert!(
            asked.iter().all(|m| !mentions_number(m, "42.0")),
            "the stored rollup counted the zepp session; the judge must not read it: {asked:?}"
        );
    }

    /// Advice the evaluator may need the judge for (one session against a
    /// two-a-week target), drawn from a WHOOP-derived reply.
    async fn whoop_advice(fx: &Athlete) -> PendingAdvice {
        fx.cache(&[relayed("g", "Garmin tempo", "garmin", noon(3))])
            .await;
        let mut advice = advice(fx, OutcomeMetric::Consistency { window_days: 7 });
        advice.ai_consent_sources = vec![WHOOP.to_owned()];
        advice
    }

    // carnet#1157: the judge is a model, and the advice it reads is derived
    // from WHOOP data; it reads it only under the athlete's WHOOP consent.
    #[tokio::test]
    async fn the_judge_never_reads_advice_naming_a_consent_the_athlete_withheld() {
        let fx = athlete().await;
        allow_memory(&fx).await;
        let advice = whoop_advice(&fx).await;
        let (resolution, asked) = judge_reads(&fx, &advice).await;
        assert_eq!(
            resolution,
            AdviceResolution::Labeled(OutcomeLabel::Neutral, LabelSource::DataHeuristic),
            "without the WHOOP consent the heuristic's label stands"
        );
        assert!(asked.is_empty(), "the judge was never asked: {asked:?}");

        grant_consent(
            fx.db.repositories(),
            fx.tenant.as_uuid(),
            fx.user_id,
            WHOOP,
            NoticeKind::AiConsent,
            "WHOOP",
        )
        .await
        .unwrap();
        let (resolution, asked) = judge_reads(&fx, &advice).await;
        assert_eq!(
            resolution,
            AdviceResolution::Labeled(OutcomeLabel::Neutral, LabelSource::LlmJudge)
        );
        assert!(!asked.is_empty(), "with the consent the judge reads it");
    }

    // carnet#1544: the advice is the agent's memory (T3), so without the
    // athlete's `sensitive_t3` the judge is never asked and the heuristic's
    // label stands; with it, the same case reaches the judge.
    #[tokio::test]
    async fn the_judge_reads_the_advice_only_under_sensitive_t3() {
        let fx = athlete().await;
        fx.cache(&[relayed("g", "Garmin tempo", "garmin", noon(3))])
            .await;
        let advice = advice(&fx, OutcomeMetric::Consistency { window_days: 7 });
        let (resolution, asked) = judge_reads(&fx, &advice).await;
        assert_eq!(
            resolution,
            AdviceResolution::Labeled(OutcomeLabel::Neutral, LabelSource::DataHeuristic),
            "bug: without sensitive_t3 the heuristic's label must stand"
        );
        assert!(
            asked.is_empty(),
            "bug: the judge read the advice: {asked:?}"
        );

        allow_memory(&fx).await;
        let (resolution, asked) = judge_reads(&fx, &advice).await;
        assert_eq!(
            resolution,
            AdviceResolution::Labeled(OutcomeLabel::Neutral, LabelSource::LlmJudge)
        );
        assert!(!asked.is_empty(), "with sensitive_t3 the judge reads it");
    }

    // carnet#1157: the playbook an outcome reinforces names the consents of
    // the advice it was labelled from and of the window its label read.
    #[tokio::test]
    async fn a_labelled_playbook_names_the_consents_of_its_advice_and_window() {
        let fx = athlete().await;
        let advice = whoop_advice(&fx).await;
        let algorithms = AlgorithmConfig::default();
        let usage = LlmUsageSink::new(Arc::clone(&fx.db.repositories().llm_usage));
        let inputs = SweepInputs {
            repos: fx.db.repositories(),
            chat_provider: None,
            judge_prompt: "Label the outcome.",
            terms: &NolioTerms,
            algorithms: &algorithms,
            usage: &usage,
        };
        assert!(process_one_advice(&advice, inputs).await, "labelled");
        let playbooks = fx
            .db
            .repositories()
            .playbooks
            .list_all_user_playbooks(
                &fx.tenant.to_string(),
                &fx.user_id.to_string(),
                10,
                TransportPolicy::FirstPartyOnly,
            )
            .await
            .unwrap();
        assert_eq!(playbooks.len(), 1);
        assert_eq!(
            playbooks[0].ai_consent_sources,
            vec![GARMIN.to_owned(), WHOOP.to_owned()],
            "the WHOOP advice, labelled over a window holding a Garmin session"
        );
    }

    impl Athlete {
        /// A data source relaying `source` through the Nolio account.
        async fn relay_source(&self, source: &str) -> String {
            self.db
                .repositories()
                .data_sources
                .upsert_data_source(
                    &self.tenant,
                    &DataSource {
                        id: String::new(),
                        user_id: self.user_id.to_string(),
                        provider: RELAY.to_owned(),
                        device_model: None,
                        software_version: None,
                        source: Some(source.to_owned()),
                        device_type: DeviceType::Watch,
                        original_source_name: None,
                    },
                )
                .await
                .unwrap()
        }

        /// A recovery reading `days_ago` from `data_source_id` carrying `hrv_ms`.
        async fn recovery(&self, data_source_id: &str, days_ago: i64, hrv_ms: f64) {
            let at = noon(days_ago);
            let reading = StoredRecoveryMetrics {
                id: Uuid::new_v4().to_string(),
                user_id: self.user_id.to_string(),
                data_source_id: data_source_id.to_owned(),
                date: at.utc_date(),
                recovery_score: None,
                readiness_score: None,
                hrv_ms: Some(hrv_ms),
                hrv_rmssd: None,
                resting_heart_rate: None,
                stress_score: None,
                body_battery: None,
                spo2: None,
                respiratory_rate: None,
                skin_temp_deviation: None,
                daily_strain: None,
                athlete_note: None,
                source_name: RELAY.to_owned(),
                recorded_at: at,
            };
            self.db
                .repositories()
                .recovery
                .upsert_recovery_metrics(
                    &self.tenant,
                    &reading,
                    WellnessWriteMode::FullDay,
                    Timestamp::now(),
                )
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn the_judge_never_reads_hrv_from_a_source_the_terms_withhold() {
        let fx = athlete().await;
        allow_memory(&fx).await;
        let garmin = fx.relay_source("garmin").await;
        let zepp = fx.relay_source("zepp").await;
        // The zepp readings bracket the window, so a merge of every source
        // would take its first and last HRV for the delta.
        fx.recovery(&zepp, 6, 91.0).await;
        fx.recovery(&garmin, 5, 60.0).await;
        fx.recovery(&garmin, 2, 61.0).await;
        fx.recovery(&zepp, 1, 92.0).await;

        let advice = advice(&fx, OutcomeMetric::HrvDelta { window_days: 7 });
        let (resolution, asked) = judge_reads(&fx, &advice).await;

        assert_eq!(
            resolution,
            AdviceResolution::Labeled(OutcomeLabel::Neutral, LabelSource::LlmJudge)
        );
        assert!(
            asked.iter().any(|m| m.contains("HRV (ms): 60.0 -> 61.0")),
            "the judge reads the permitted source's HRV: {asked:?}"
        );
        assert!(
            asked
                .iter()
                .all(|m| !mentions_number(m, "91.0") && !mentions_number(m, "92.0")),
            "a zepp reading never reaches the judge: {asked:?}"
        );
    }

    /// A `copilot_sdk`-named judge that labels every case neutral and
    /// remembers the model each call asked for.
    struct SdkJudge {
        requested: Arc<Mutex<Vec<Option<String>>>>,
        models: Vec<String>,
    }

    #[async_trait]
    impl EmbacleLlmProvider for SdkJudge {
        fn name(&self) -> &'static str {
            "copilot_sdk"
        }
        fn display_name(&self) -> &'static str {
            "Copilot SDK judge (scripted)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &str {
            &self.models[0]
        }
        fn available_models(&self) -> &[String] {
            &self.models
        }
        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, RunnerError> {
            self.requested.lock().unwrap().push(request.model.clone());
            Ok(ChatResponse {
                replay_blocks: None,
                content: r#"{"verdict":"neutral"}"#.to_owned(),
                model: request
                    .model
                    .clone()
                    .unwrap_or_else(|| self.models[0].clone()),
                usage: Some(TokenUsage::new(300, 8, 308)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }
        async fn complete_stream(
            &self,
            _request: &ChatRequest,
        ) -> Result<EmbacleChatStream, RunnerError> {
            Err(RunnerError::internal("the outcome judge never streams"))
        }
        async fn health_check(&self) -> Result<bool, RunnerError> {
            Ok(true)
        }
    }

    /// The judge is a background stage: on a `copilot_sdk` head it runs on the
    /// stage model, and its call is billed to the advice's athlete as an
    /// `outcome_eval` row instead of costing nothing on paper.
    #[tokio::test]
    async fn the_judge_runs_on_its_stage_model_and_bills_its_own_row() {
        let fx = athlete().await;
        allow_memory(&fx).await;
        fx.cache(&[
            relayed("g", "Garmin tempo", "garmin", noon(3)),
            relayed("z", "Secret zepp ride", "zepp", noon(2)),
        ])
        .await;
        let advice = advice(&fx, OutcomeMetric::Consistency { window_days: 7 });
        let requested = Arc::new(Mutex::new(Vec::new()));
        let judge = ChatProvider::Embacle(
            EmbacleProvider::from_runner(
                Box::new(SdkJudge {
                    requested: Arc::clone(&requested),
                    models: vec![
                        "claude-sonnet-5.5".to_owned(),
                        COPILOT_SDK_BACKGROUND_MODEL.to_owned(),
                    ],
                }),
                "Copilot SDK judge (scripted)",
            )
            .with_stage_models(StageModels::resolve(
                Some(LlmProviderType::CopilotSdk),
                |_| None,
            )),
        );
        let algorithms = AlgorithmConfig::default();
        let usage = LlmUsageSink::new(Arc::clone(&fx.db.repositories().llm_usage));
        let inputs = SweepInputs {
            repos: fx.db.repositories(),
            chat_provider: Some(&judge),
            judge_prompt: "Label the outcome.",
            terms: &NolioTerms,
            algorithms: &algorithms,
            usage: &usage,
        };

        let resolution = evaluate_advice(&advice, inputs).await;

        assert_eq!(
            resolution,
            AdviceResolution::Labeled(OutcomeLabel::Neutral, LabelSource::LlmJudge)
        );
        assert_eq!(
            *requested.lock().unwrap(),
            vec![Some(COPILOT_SDK_BACKGROUND_MODEL.to_owned())]
        );
        let mut rows = Vec::new();
        for _ in 0..100 {
            rows = fx
                .db
                .repositories()
                .llm_usage
                .get_recent_llm_calls_admin(None, 10)
                .await
                .unwrap();
            if !rows.is_empty() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(rows.len(), 1, "one judged case, one row: {rows:?}");
        let row = &rows[0];
        // A persisted value: the type the cost dashboards group these rows by.
        assert_eq!(row.call_type, "outcome_eval");
        assert_eq!(row.model, COPILOT_SDK_BACKGROUND_MODEL);
        assert_eq!(row.user_id, fx.user_id.to_string());
        assert_eq!(row.tenant_id, fx.tenant.to_string());
        assert_eq!(
            row.conversation_id, None,
            "an evaluation answers no conversation"
        );
    }
}
