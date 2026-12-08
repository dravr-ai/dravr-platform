// ABOUTME: Runs one post-turn learning job — the turn's facts, then the advice it owes — for the turn's spawn and the resume sweep alike
// ABOUTME: One permit covers both LLM calls; the advice write is fenced on the job's lease, narrowing a double run's window
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::fmt;
use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_database::repositories::{
    HarnessMemoryRepository, JobLease, MemoryExtractionJobRepository, PlaybookRepository,
};
use pierre_llm::stage::LlmStage;
use pierre_llm::ChatProvider;
use tokio::task::JoinHandle;
use tracing::{debug, error};
use uuid::Uuid;

use super::ledger::{
    finish_extraction_job, keep_extraction_lease, record_extraction_job, record_extraction_run,
};
use super::{
    extract_and_count, ExtractionJobPayload, SpawnedExtractionRequest, EXTRACTION_JOB_LEASE,
    EXTRACTION_PERMITS,
};
use crate::advice_capture::{capture_and_persist, AdviceCaptureStrategy, CapturedTurn};
use crate::llm_usage_recorder::LlmUsageSink;
use crate::memory_dedup::DedupConfig;

/// Where a job's advice step files what it captures, and how it captures it.
#[derive(Clone)]
pub struct AdviceSink {
    /// The playbook store the pending advice is written to.
    pub playbooks: Arc<dyn PlaybookRepository>,
    /// How a finished turn is read for advice.
    pub strategy: Arc<dyn AdviceCaptureStrategy>,
}

impl fmt::Debug for AdviceSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdviceSink").finish_non_exhaustive()
    }
}

/// Everything a learning job runs against, whoever runs it: the turn that
/// owes it or the resume sweep that took its row over.
#[derive(Clone)]
pub struct ExtractionJobRunner {
    /// Where the extracted facts are written.
    pub memory_repo: Arc<dyn HarnessMemoryRepository>,
    /// The job and run ledger.
    pub jobs: Arc<dyn MemoryExtractionJobRepository>,
    /// Where each LLM call's `llm_usage` row is written.
    pub usage: LlmUsageSink,
    /// The provider the job runs on is the athlete's own key: a turn's job
    /// runs on the turn's provider, theirs when they brought one; the resume
    /// sweep runs on the platform's.
    pub byo_key: bool,
    /// The de-dup tunables the facts are written under.
    pub dedup: DedupConfig,
    /// The memory-extraction system prompt.
    pub system_prompt: String,
    /// Where the advice step files what it captures.
    pub advice: AdviceSink,
}

impl fmt::Debug for ExtractionJobRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtractionJobRunner")
            .field("dedup", &self.dedup)
            .finish_non_exhaustive()
    }
}

impl ExtractionJobPayload {
    /// The turn as the advice step reads it, filed under `tenant_id` — the
    /// job's facts tenant, where the athlete's own data lives — and given at
    /// `observed_at`.
    pub(crate) fn captured_turn(
        &self,
        tenant_id: TenantId,
        observed_at: Timestamp,
    ) -> CapturedTurn {
        CapturedTurn {
            tenant_id: tenant_id.to_string(),
            user_id: self.user_id.clone(),
            agent_slug: self.agent_id.clone(),
            user_message: self.user_message.clone(),
            assistant_reply: self.assistant_reply.clone(),
            source_msg_id: self.source_msg_id.clone(),
            transport_policy: self.transport_policy,
            ai_consent_sources: self.ai_consent_sources.clone(),
            observed_at,
        }
    }
}

/// Run one owed learning job to the end, inside the process-wide bound.
///
/// Waits for a permit when `MAX_CONCURRENT_EXTRACTIONS` runs are already in
/// flight, then extracts and persists the turn's facts and, when the payload
/// owes it, captures and files the reply's advice. One permit covers both
/// calls. This is the one body both the turn-spawned run and the resume sweep
/// execute, so a job runs the same way whichever instance picks it up.
///
/// The advice step runs only once every fact landed: a run that lost a fact
/// keeps its row, and the retry captures the advice with it. Its write is
/// fenced on `lease`, renewed just before the advice is filed: a run whose
/// row another claim had already taken over by then files nothing. The fence
/// narrows the window, it does not exclude: a claim that takes the row
/// between the renewal and the write still lets both runs file, and only
/// the in-flight dedup on insert keeps identical advice to one row. `None`
/// (an unrecorded run) is never fenced.
///
/// # Errors
///
/// A provider that could not be called, a persistence failure, or a closed
/// semaphore (shutdown), in either step. Every one leaves the job runnable,
/// so the caller must keep the row for the sweep rather than finish it.
///
/// Each call writes its own `llm_usage` row through the runner's sink, typed
/// [`LlmStage::MemoryExtraction`] or [`LlmStage::AdviceCapture`], keyed on
/// the payload's turn, billed under the job's usage tenant and charged as
/// background work to the seat paying for the athlete's usage.
pub async fn run_extraction_job(
    runner: &ExtractionJobRunner,
    chat_provider: &ChatProvider,
    job: &SpawnedExtractionRequest,
    lease: Option<&JobLease>,
) -> AppResult<()> {
    let permit = EXTRACTION_PERMITS.acquire().await.map_err(|_| {
        AppError::resource_unavailable(
            "memory extraction permits are closed; the process is shutting down",
        )
    })?;
    let payer = job.payer_user_id;
    let recorder = job.payload.recorder(
        &runner.usage,
        job.usage_tenant_id,
        LlmStage::MemoryExtraction,
        payer,
        runner.byo_key,
    );
    let result = extract_and_count(
        runner.memory_repo.as_ref(),
        chat_provider,
        &runner.system_prompt,
        &job.payload.as_request(job.tenant_id, &recorder),
        runner.dedup,
    )
    .await;
    let advice = match &result {
        Ok(run) if run.lost_writes == 0 && job.payload.capture_advice => {
            Some(capture_owed_advice(runner, chat_provider, job, lease, payer).await)
        }
        _ => None,
    };
    let advice_failed = matches!(advice, Some(Err(_)));
    record_extraction_run(runner.jobs.as_ref(), job.tenant_id, &result, advice_failed).await;
    let outcome = result?.owed()?;
    let advice_persisted = advice.transpose()?.unwrap_or(0);
    debug!(
        raw = outcome.raw_count,
        persisted = outcome.persisted.len(),
        advice_persisted,
        "memory extraction job complete"
    );
    drop(permit);
    Ok(())
}

/// The job's advice step: capture the reply's advice and file it while the
/// job's `lease` still holds, its call charged to `payer`.
async fn capture_owed_advice(
    runner: &ExtractionJobRunner,
    chat_provider: &ChatProvider,
    job: &SpawnedExtractionRequest,
    lease: Option<&JobLease>,
    payer: Option<Uuid>,
) -> AppResult<usize> {
    let turn = job.payload.captured_turn(job.tenant_id, job.recorded_at);
    let recorder = job.payload.recorder(
        &runner.usage,
        job.usage_tenant_id,
        LlmStage::AdviceCapture,
        payer,
        runner.byo_key,
    );
    let jobs = runner.jobs.as_ref();
    let fence = async move {
        let Some(lease) = lease else {
            return Ok(true);
        };
        let lease_ms = i64::try_from(EXTRACTION_JOB_LEASE.as_millis()).unwrap_or(i64::MAX);
        let until = Timestamp::now().epoch_millis().saturating_add(lease_ms);
        jobs.renew_extraction_job_lease(lease, until).await
    };
    capture_and_persist(
        runner.advice.playbooks.as_ref(),
        runner.advice.strategy.as_ref(),
        chat_provider,
        &turn,
        &recorder,
        fence,
    )
    .await
}

/// Record a turn's learning job, then run it on a spawned task.
///
/// Records the job in the ledger, then spawns a tokio task that runs it
/// against the supplied [`ChatProvider`] (the platform's shared singleton, so
/// this task reuses the warm `copilot --acp` subprocess instead of spawning a
/// fresh one per extraction), persists the resulting facts and any owed
/// advice, and deletes the row. Logs and swallows every error — learning
/// never blocks a turn — but a failed run leaves its row on file, so the
/// resume sweep retries it once the lease lapses. This is the canonical entry
/// point used by the messaging dispatch path after a turn has been persisted.
///
/// The row is written before the task exists, so a turn that has returned
/// has its learning on file whatever happens to this instance next: an
/// instance whose CPU is throttled once the request ends, or that is taken
/// down, delays the job until a sweep takes it, never loses it. A row that
/// could not be written is logged and the run happens unrecorded, exactly as
/// it did before the ledger existed.
///
/// With `chat_provider: None` nothing can run the job, here or in the sweep,
/// so the row is recorded and finished at once rather than left for a sweep
/// that could never take it.
///
/// The returned [`JoinHandle`] completes when the spawned run has settled.
/// The turn path discards it — the run is fire-and-forget by design and a
/// panic in it is printed by the default hook — while a test awaits it to
/// observe the ledger after the run.
pub async fn spawn_extract_for_turn(
    runner: ExtractionJobRunner,
    chat_provider: Option<Arc<ChatProvider>>,
    req: SpawnedExtractionRequest,
) -> JoinHandle<()> {
    let job_id = record_extraction_job(runner.jobs.as_ref(), &req).await;
    tokio::spawn(async move {
        // Singleton-only — no per-call ChatProvider::from_chain() fallback.
        // If the singleton wasn't wired (test fixture without it, or
        // production startup failed to build it), skip cleanly instead of
        // spawning a fresh `copilot --acp` subprocess per extraction.
        let Some(provider) = &chat_provider else {
            debug!("memory extraction skipped: no chat_provider singleton wired");
            finish_extraction_job(runner.jobs.as_ref(), job_id.as_ref()).await;
            return;
        };
        // The row stays leased exactly as long as the run is alive.
        let renewal = keep_extraction_lease(Arc::clone(&runner.jobs), job_id.clone());
        let run = run_extraction_job(&runner, provider, &req, job_id.as_ref()).await;
        drop(renewal);
        match run {
            Ok(()) => finish_extraction_job(runner.jobs.as_ref(), job_id.as_ref()).await,
            Err(e) => error!(
                error = %e,
                job_id = job_id.as_ref().map_or("unrecorded", |lease| lease.id.as_str()),
                "background learning job failed; its row waits for the resume sweep"
            ),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use pierre_core::transport::TransportPolicy;
    use pierre_memory::FactSource;

    fn payload() -> ExtractionJobPayload {
        ExtractionJobPayload {
            user_id: "athlete-1".to_owned(),
            agent_id: Some("coach".to_owned()),
            user_message: "My HRV dropped again.".to_owned(),
            assistant_reply: "Take an easy day tomorrow.".to_owned(),
            source_msg_id: Some("m-1".to_owned()),
            pillar: None,
            source: FactSource::Conversation,
            force_kind: None,
            plan_was_saved: false,
            transport_policy: TransportPolicy::FirstPartyOnly,
            conversation_id: Some("conv-1".to_owned()),
            turn_id: None,
            ai_consent_sources: vec!["whoop".to_owned()],
            consent_withheld: None,
            capture_advice: true,
        }
    }

    // A row recorded before advice rode the job had its advice captured apart
    // from it; reading it back must not capture that advice a second time.
    #[test]
    fn a_row_recorded_before_the_flag_owes_no_advice() {
        let mut json = serde_json::to_value(payload()).unwrap();
        json.as_object_mut().unwrap().remove("capture_advice");

        let parsed: ExtractionJobPayload = serde_json::from_value(json).unwrap();

        assert!(
            !parsed.capture_advice,
            "a payload without the flag owes no advice"
        );
    }

    #[test]
    fn a_row_owing_advice_reads_back_owing_it() {
        let json = serde_json::to_string(&payload()).unwrap();

        let parsed: ExtractionJobPayload = serde_json::from_str(&json).unwrap();

        assert_eq!(
            parsed,
            payload(),
            "a payload owing advice round-trips unchanged"
        );
    }

    #[test]
    fn the_captured_turn_is_the_job_turn_under_the_facts_tenant() {
        let tenant = TenantId::generate();
        let at = Timestamp::now();

        let turn = payload().captured_turn(tenant, at);

        assert_eq!(
            turn.tenant_id,
            tenant.to_string(),
            "the turn is captured under the facts' tenant"
        );
        assert_eq!(turn.user_id, "athlete-1", "the turn keeps the job's user");
        assert_eq!(
            turn.agent_slug.as_deref(),
            Some("coach"),
            "the turn keeps the job's agent"
        );
        assert_eq!(
            turn.user_message, "My HRV dropped again.",
            "the turn keeps the athlete's message"
        );
        assert_eq!(
            turn.assistant_reply, "Take an easy day tomorrow.",
            "the turn keeps the agent's reply"
        );
        assert_eq!(
            turn.source_msg_id.as_deref(),
            Some("m-1"),
            "the turn keeps the reply's source message"
        );
        assert_eq!(
            turn.transport_policy,
            TransportPolicy::FirstPartyOnly,
            "the turn keeps the job's transport policy"
        );
        assert_eq!(
            turn.ai_consent_sources,
            vec!["whoop".to_owned()],
            "the turn keeps the job's AI consent sources"
        );
        assert_eq!(
            turn.observed_at, at,
            "the turn is observed at the given instant"
        );
    }
}
