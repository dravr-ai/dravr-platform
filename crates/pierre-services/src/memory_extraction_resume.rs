// ABOUTME: Re-runs the post-turn learning jobs (facts, owed advice) an instance died owing — claimed from the ledger, run, finished
// ABOUTME: One periodic sweep per instance; a row survives a failed run and is dropped only when its payload can never run
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Memory extraction resume.
//!
//! A turn records the learning it owes — its facts, and the advice its reply
//! gave when the payload says so — in `memory_extraction_jobs` before
//! spawning it (see [`crate::memory_extraction`]). When the instance running
//! that spawn is taken down first — the Cloud Run idle scaledown reads the
//! instance as idle from the moment the reply is flushed — or its CPU is
//! throttled once the turn's request ends (carnet#1352), the row is left with
//! a lease that lapses. This sweep is what takes such a row: it claims
//! what is stale, runs each extraction through the same
//! [`run_extraction_job`] body the turn would have, and deletes the row on
//! success. A run that fails keeps its row; the claim already counted the
//! attempt and set a fresh lease, so the next sweep after that lease retries
//! it, and the ledger's attempt cap stops one that keeps dying.
//!
//! The one row this sweep drops without running is a payload that does not
//! parse. Nothing will ever be able to run it, and leaving it would have the
//! sweep re-claim it every lease until the cap for no gain.

use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use futures_util::future::join_all;
use pierre_contremaitre::harness_config_registry::HarnessConfigRegistry;
use pierre_core::errors::AppResult;
use pierre_database::repositories::{ExtractionJobClaim, JobLease, MemoryExtractionJobRow};
use pierre_database::RepositoryRegistry;
use pierre_llm::ChatProvider;
use tracing::{info, warn};
use uuid::Uuid;

use crate::advice_capture::AdviceCaptureStrategy;
use crate::llm_usage_recorder::{usage_payer, LlmUsageSink};
use crate::memory_dedup::DedupConfig;
use crate::memory_extraction::{
    keep_extraction_lease, run_extraction_job, AdviceSink, ExtractionJobPayload,
    ExtractionJobRunner, SpawnedExtractionRequest, EXTRACTION_JOB_LEASE,
};
use crate::periodic::spawn_periodic;

/// How often each instance sweeps. An extraction is one LLM call, so a
/// minute is the granularity at which a lost one is worth noticing; the
/// worker ledger keeps the schedule across instances.
pub const RESUME_INTERVAL: Duration = Duration::from_mins(1);

/// A row younger than this is one its own spawn is still running: the
/// record is written, then the run queues for a permit and makes its call.
/// Only a row older than this AND past its lease is presumed abandoned.
const QUEUED_GRACE: Duration = Duration::from_mins(2);

/// Runs a job gets before the ledger stops offering it, counting the turn's
/// own spawn. Three is two retries: an extraction that dies three times is
/// failing on its content, not on the instance.
const MAX_ATTEMPTS: i64 = 3;

/// Rows one sweep takes. Bounded by the extraction permits — a sweep that
/// claimed more than fit in flight would hold rows it could not start
/// before their lease lapsed.
const SWEEP_BATCH: i64 = 20;

/// How long a row stays in the run ledger. The screen reads a week; the rest
/// answers "when did it last run" after a long quiet spell, and bounds a table
/// that takes one insert per turn.
const RUN_RETENTION: Duration = Duration::from_hours(24 * 30);

/// Claim and re-run every extraction whose spawn is presumed dead.
///
/// Returns how many extractions this pass ran to the end. A claimed row
/// whose run fails is left leased for the next sweep after its lease; a row
/// whose payload does not parse is finished, with a warning, because no
/// sweep could ever run it.
///
/// The claimed rows run concurrently: each is one LLM call, and the process-
/// wide permit bound in [`run_extraction_job`] is what keeps a full batch
/// from racing the provider. Sequential runs would let a slow provider walk
/// the batch past its own lease.
///
/// A row owing advice captures it with `advice_strategy` into the
/// registry's playbooks.
///
/// # Errors
///
/// The ledger could not be claimed against. A failed run is logged, never
/// propagated: one bad extraction does not stop the rest of the pass.
pub async fn resume_extraction_jobs(
    repos: &RepositoryRegistry,
    chat_provider: &ChatProvider,
    dedup: DedupConfig,
    system_prompt: &str,
    advice_strategy: Arc<dyn AdviceCaptureStrategy>,
) -> AppResult<usize> {
    let now_ms = Timestamp::now().epoch_millis();
    let claim = ExtractionJobClaim {
        now_ms,
        queued_older_than_ms: millis(QUEUED_GRACE),
        lease_ms: millis(EXTRACTION_JOB_LEASE),
        max_attempts: MAX_ATTEMPTS,
        limit: SWEEP_BATCH,
    };
    reap_exhausted_jobs(repos, now_ms).await;
    prune_run_ledger(repos, now_ms).await;
    let claimed = repos
        .memory_extraction_jobs
        .claim_stale_extraction_jobs(claim)
        .await?;
    let runner = ExtractionJobRunner {
        memory_repo: Arc::clone(&repos.memory),
        jobs: Arc::clone(&repos.memory_extraction_jobs),
        usage: LlmUsageSink::new(Arc::clone(&repos.llm_usage)),
        // The sweep runs on the platform's provider, whoever's turn owed it.
        byo_key: false,
        dedup,
        system_prompt: system_prompt.to_owned(),
        advice: AdviceSink {
            playbooks: Arc::clone(&repos.playbooks),
            strategy: advice_strategy,
        },
    };
    let runs = claimed
        .into_iter()
        .map(|row| resume_one(repos, &runner, chat_provider, row));
    Ok(join_all(runs).await.into_iter().filter(|ran| *ran).count())
}

/// Drop the rows past the attempt cap whose last runner died too: nothing
/// claims them again, so they would only ever accumulate.
async fn reap_exhausted_jobs(repos: &RepositoryRegistry, now_ms: i64) {
    match repos
        .memory_extraction_jobs
        .reap_exhausted_extraction_jobs(now_ms, MAX_ATTEMPTS)
        .await
    {
        Ok(0) => {}
        Ok(reaped) => warn!(
            reaped,
            "memory extraction resume: dropped jobs past the attempt cap whose last runner died; those turns' facts and advice are lost"
        ),
        Err(e) => {
            warn!(error = %e, "memory extraction resume: exhausted jobs could not be reaped");
        }
    }
}

/// Drop the run rows past their retention.
async fn prune_run_ledger(repos: &RepositoryRegistry, now_ms: i64) {
    let before_ms = now_ms.saturating_sub(millis(RUN_RETENTION));
    if let Err(e) = repos
        .memory_extraction_jobs
        .prune_extraction_runs(before_ms)
        .await
    {
        warn!(error = %e, "memory extraction resume: the run ledger could not be pruned");
    }
}

/// Run one claimed row; `true` when the job landed.
async fn resume_one(
    repos: &RepositoryRegistry,
    runner: &ExtractionJobRunner,
    chat_provider: &ChatProvider,
    row: MemoryExtractionJobRow,
) -> bool {
    let Some(payload) = parse_payload(&row) else {
        finish(runner, lease_of(&row).as_ref()).await;
        return false;
    };
    info!(
        job_id = %row.id,
        attempts = row.attempts,
        "resuming a memory extraction its instance left behind"
    );
    let job = SpawnedExtractionRequest {
        tenant_id: row.tenant_id,
        // A row recorded before the column existed bills under the tenant its
        // facts are stamped under, as every extraction did then.
        usage_tenant_id: row.usage_tenant_id.unwrap_or(row.tenant_id),
        // The row records no payer: read it now, as the turn did.
        payer_user_id: match Uuid::parse_str(&payload.user_id) {
            Ok(athlete) => usage_payer(repos, athlete).await,
            Err(_) => None,
        },
        payload,
        recorded_at: recorded_at(&row),
    };
    // The claim leased the row; keep it leased while the run is alive, as
    // the turn's own run does.
    let lease = lease_of(&row);
    let renewal = keep_extraction_lease(Arc::clone(&runner.jobs), lease.clone());
    let run = run_extraction_job(runner, chat_provider, &job, lease.as_ref()).await;
    drop(renewal);
    match run {
        Ok(()) => {
            finish(runner, lease.as_ref()).await;
            true
        }
        Err(e) => {
            warn!(
                job_id = %row.id,
                attempts = row.attempts,
                error = %e,
                "resumed memory extraction failed; its row waits for the lease to lapse"
            );
            false
        }
    }
}

/// The payload a row carries, or `None` — logged — when it cannot be read.
fn parse_payload(row: &MemoryExtractionJobRow) -> Option<ExtractionJobPayload> {
    match serde_json::from_str(&row.payload) {
        Ok(payload) => Some(payload),
        Err(e) => {
            warn!(
                job_id = %row.id,
                error = %e,
                "recorded extraction payload does not parse; dropping the job, nothing could ever run it"
            );
            None
        }
    }
}

/// The instant the turn recorded `row`, which anchors the advice the resumed
/// job captures where the turn would have anchored it. A stamp outside the
/// representable range — never written by [`crate::memory_extraction`] —
/// reads as now, the anchor a run on the turn's own instance would use.
fn recorded_at(row: &MemoryExtractionJobRow) -> Timestamp {
    Timestamp::from_epoch_millis(row.created_at_ms).unwrap_or_else(|e| {
        warn!(job_id = %row.id, error = %e, "job row's creation stamp is out of range; anchoring its advice now");
        Timestamp::now()
    })
}

/// The lease this sweep's claim holds on `row`; `None` for a row the claim
/// returned without a token, which it cannot renew or finish.
fn lease_of(row: &MemoryExtractionJobRow) -> Option<JobLease> {
    row.lease_token.as_ref().map(|token| JobLease {
        id: row.id.clone(),
        token: token.clone(),
    })
}

/// Delete a row nothing is owed on any more, if this claim still holds it.
async fn finish(runner: &ExtractionJobRunner, lease: Option<&JobLease>) {
    let Some(lease) = lease else {
        return;
    };
    if let Err(e) = runner.jobs.finish_extraction_job(lease).await {
        warn!(job_id = %lease.id, error = %e, "extraction job could not be finished; the sweep will see it again after its lease");
    }
}

/// Start the resume sweep for the life of the process.
///
/// One pass every [`RESUME_INTERVAL`], scheduled through the worker ledger so
/// a fresh instance picks up where the last one stopped rather than waiting a
/// full interval. The de-dup cap is read from the harness config on every
/// pass, exactly as a turn reads it, so a change through contremaitre reaches
/// the next resumed extraction without a deploy.
///
/// Without a chat provider nothing could run an extraction, so no sweep is
/// started: the rows would be claimed, fail, and burn their attempts for
/// nothing. The turn path finishes its own rows in that configuration.
///
/// A job owing advice captures it with `advice_strategy` — the strategy the
/// turn path uses, so a resumed job captures what the turn would have.
pub fn start_memory_extraction_resume(
    repos: Arc<RepositoryRegistry>,
    chat_provider: Option<Arc<ChatProvider>>,
    harness_config: Arc<HarnessConfigRegistry>,
    system_prompt: String,
    advice_strategy: Arc<dyn AdviceCaptureStrategy>,
) {
    let Some(chat_provider) = chat_provider else {
        info!(
            "memory extraction resume not started: no chat provider is wired, so no owed extraction could run"
        );
        return;
    };
    let ledger = Arc::clone(&repos.worker_runs);
    spawn_periodic(
        "memory extraction resume",
        RESUME_INTERVAL,
        ledger,
        move || {
            let repos = Arc::clone(&repos);
            let chat_provider = Arc::clone(&chat_provider);
            let harness_config = Arc::clone(&harness_config);
            let system_prompt = system_prompt.clone();
            let advice_strategy = Arc::clone(&advice_strategy);
            async move {
                let dedup = DedupConfig {
                    candidate_limit: usize::try_from(
                        harness_config.current_memory().dedup_candidate_limit,
                    )
                    .unwrap_or(usize::MAX),
                };
                let ran = resume_extraction_jobs(
                    &repos,
                    &chat_provider,
                    dedup,
                    &system_prompt,
                    advice_strategy,
                )
                .await?;
                if ran > 0 {
                    info!(
                        ran,
                        "resume sweep ran the memory extractions turns still owed"
                    );
                }
                Ok(())
            }
        },
    );
}

/// A duration as the ledger's unit, saturating rather than wrapping.
fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}
