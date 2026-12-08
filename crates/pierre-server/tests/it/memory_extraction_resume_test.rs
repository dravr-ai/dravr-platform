// ABOUTME: A turn's memory extraction is a ledger row before it is a task, and the resume sweep runs the rows a dead instance left
// ABOUTME: Pins record-then-finish on the turn path, a failed run keeping its row, a stale row landing its facts and owed advice, an unreadable payload being dropped
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#461: the post-turn extraction used to be a detached `tokio::spawn`,
//! so an instance scaled to zero after the reply was flushed took the facts
//! the turn owed with it. Now the turn records the extraction in
//! `memory_extraction_jobs` before spawning it and deletes the row when it
//! lands; a row whose lease lapsed is claimed by the resume sweep on
//! whichever instance is alive and run through the same body.
//!
//! carnet#1352: the turn's advice capture rides the same job, so a row that
//! owes advice lands it through the sweep too, and a run that lost its row
//! to another claim files none.
//!
//! These drive the real `spawn_extract_for_turn` and `resume_extraction_jobs`
//! against the real ledger and a scripted extractor, and assert the row and
//! fact state each path leaves behind — never just that a call returned.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use pierre_core::transport::TransportPolicy;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use futures_util::stream;
use pierre_contremaitre::registry::PromptRegistry;
use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk, TokenUsage,
};
use pierre_core::models::TenantId;
use pierre_database::repositories::{
    ExtractionJobClaim, ExtractionRunRecord, ExtractionRunStats, JobLease,
    MemoryExtractionJobRepository, MemoryExtractionJobRow,
};
use pierre_database::RepositoryRegistry;
use pierre_llm::ChatProvider;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_memory::playbooks::PendingAdvice;
use pierre_memory::{FactKind, FactSource};
use pierre_services::advice_capture::{AdviceCaptureStrategy, HeuristicGatedLlmExtraction};
use pierre_services::llm_usage_recorder::LlmUsageSink;
use pierre_services::memory_dedup::DedupConfig;
use pierre_services::memory_extraction::{
    run_extraction_job, spawn_extract_for_turn, AdviceSink, ExtractionJobPayload,
    ExtractionJobRunner, SpawnedExtractionRequest, EXTRACTION_JOB_LEASE,
};
use pierre_services::memory_extraction_resume::resume_extraction_jobs;
use uuid::Uuid;

use common::{create_test_server_resources, create_test_user};

const CONFIG: DedupConfig = DedupConfig {
    candidate_limit: 50,
};

const MINUTE_MS: i64 = 60_000;

/// The goal the scripted extractor answers with, in the extractor's JSON.
const EXTRACTED_GOAL: &str = "un ultra de 26 km au Mont Albert";
const GOAL_REPLY: &str = r#"[{"kind":"goal","predicate_code":"training_for","object":"un ultra de 26 km au Mont Albert","confidence":0.8,"stated_by":"user","evidence":"le même ultra au Mont Albert"}]"#;

/// One advice the advice extractor answers with, in its JSON.
const ONE_ADVICE: &str = r#"[{"trigger_kind":"hrv_drop","trigger_sport":null,"trigger_magnitude":"moderate","intervention_kind":"add_rest_day","intervention_magnitude":null,"outcome_metric":"hrv_delta","outcome_sport":null,"window_days":7}]"#;

/// A reply past the advice capture's recommendation gate.
const RECOMMENDATION: &str =
    "Je te recommande une journée de repos demain pour laisser ta VFC remonter.";

/// An extractor that answers each call from its script, in order, and then
/// with a fixed array — or refuses every call — and counts how many times it
/// was asked. A `None` in the script refuses that one call.
struct ScriptedExtractor {
    script: Mutex<VecDeque<Option<String>>>,
    reply: Option<String>,
    calls: AtomicUsize,
    seen: Mutex<String>,
}

impl ScriptedExtractor {
    fn answering(reply: &str) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(VecDeque::new()),
            reply: Some(reply.to_owned()),
            calls: AtomicUsize::new(0),
            seen: Mutex::new(String::new()),
        })
    }

    fn failing() -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(VecDeque::new()),
            reply: None,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(String::new()),
        })
    }

    /// Answers `script` call by call, then refuses every further call.
    fn scripted(script: &[Option<&str>]) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.iter().map(|r| r.map(ToOwned::to_owned)).collect()),
            reply: None,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(String::new()),
        })
    }

    fn answer(&self, request: &ChatRequest) -> Result<String, AppError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.seen.lock().unwrap() = serde_json::to_string(&request.messages).unwrap_or_default();
        let next = self.script.lock().unwrap().pop_front();
        next.unwrap_or_else(|| self.reply.clone()).ok_or_else(|| {
            AppError::external_service("scripted-extractor", "the provider is unreachable")
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn provider(self: &Arc<Self>) -> ChatProvider {
        ChatProvider::Custom(Arc::<Self>::clone(self))
    }
}

#[async_trait]
impl LlmProvider for ScriptedExtractor {
    fn name(&self) -> &'static str {
        "scripted-extractor"
    }
    fn display_name(&self) -> &'static str {
        "Scripted extractor (resume test)"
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
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
        Ok(ChatResponse {
            replay_blocks: None,
            content: self.answer(request)?,
            model: "scripted".to_owned(),
            usage: Some(TokenUsage::new(1, 1, 2)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }
    async fn complete_stream(&self, request: &ChatRequest) -> Result<ChatStream, AppError> {
        let chunk = StreamChunk {
            delta: self.answer(request)?,
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        };
        Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
    }
    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// The real ledger, with every record it is asked for and every finish that
/// deleted a row kept, so a test can see a row that was written and then
/// deleted inside one call.
struct WatchedLedger {
    inner: Arc<dyn MemoryExtractionJobRepository>,
    recorded: Mutex<Vec<MemoryExtractionJobRow>>,
    finished: Mutex<Vec<String>>,
}

#[async_trait]
impl MemoryExtractionJobRepository for WatchedLedger {
    async fn record_extraction_job(&self, row: &MemoryExtractionJobRow) -> AppResult<()> {
        self.recorded.lock().unwrap().push(row.clone());
        self.inner.record_extraction_job(row).await
    }
    async fn claim_stale_extraction_jobs(
        &self,
        claim: ExtractionJobClaim,
    ) -> AppResult<Vec<MemoryExtractionJobRow>> {
        self.inner.claim_stale_extraction_jobs(claim).await
    }
    async fn renew_extraction_job_lease(
        &self,
        lease: &JobLease,
        leased_until_ms: i64,
    ) -> AppResult<bool> {
        self.inner
            .renew_extraction_job_lease(lease, leased_until_ms)
            .await
    }
    async fn finish_extraction_job(&self, lease: &JobLease) -> AppResult<bool> {
        let finished = self.inner.finish_extraction_job(lease).await?;
        if finished {
            self.finished.lock().unwrap().push(lease.id.clone());
        }
        Ok(finished)
    }

    async fn reap_exhausted_extraction_jobs(
        &self,
        now_ms: i64,
        max_attempts: i64,
    ) -> AppResult<u64> {
        self.inner
            .reap_exhausted_extraction_jobs(now_ms, max_attempts)
            .await
    }

    async fn record_extraction_run(&self, run: &ExtractionRunRecord) -> AppResult<()> {
        self.inner.record_extraction_run(run).await
    }

    async fn prune_extraction_runs(&self, before_ms: i64) -> AppResult<u64> {
        self.inner.prune_extraction_runs(before_ms).await
    }

    async fn extraction_run_stats(
        &self,
        scope: AdminScope,
        now_ms: i64,
        owed_since_ms: i64,
    ) -> AppResult<ExtractionRunStats> {
        self.inner
            .extraction_run_stats(scope, now_ms, owed_since_ms)
            .await
    }
}

/// A user with a tenant, and the registry the turn and the sweep share.
struct Fixture {
    repos: Arc<RepositoryRegistry>,
    tenant_id: TenantId,
    user: String,
    resources: Arc<ServerContext>,
}

async fn fixture() -> Fixture {
    let resources = create_test_server_resources()
        .await
        .expect("server resources");
    let (user_id, _email) = create_test_user(&resources.agent.database)
        .await
        .expect("test user");
    let repos = Arc::clone(resources.agent.database.repositories());
    let tenant_id = repos
        .tenants
        .list_for_user(user_id)
        .await
        .expect("tenants")
        .first()
        .expect("the test user has a tenant")
        .id;
    Fixture {
        repos,
        tenant_id,
        user: user_id.to_string(),
        resources,
    }
}

fn payload_for(user: &str, user_message: &str) -> ExtractionJobPayload {
    ExtractionJobPayload {
        user_id: user.to_owned(),
        agent_id: None,
        user_message: user_message.to_owned(),
        assistant_reply: "Bien reçu.".to_owned(),
        source_msg_id: Some("m-resumed".to_owned()),
        pillar: None,
        source: FactSource::Conversation,
        force_kind: None,
        plan_was_saved: false,
        transport_policy: TransportPolicy::AnyTransport,
        conversation_id: None,
        turn_id: None,
        ai_consent_sources: Vec::new(),
        consent_withheld: None,
        capture_advice: false,
    }
}

/// [`payload_for`], with a reply that is advice the job owes capturing.
fn advice_payload_for(user: &str) -> ExtractionJobPayload {
    ExtractionJobPayload {
        // A named agent, so identical in-flight advice dedups on insert.
        agent_id: Some("coach".to_owned()),
        assistant_reply: RECOMMENDATION.to_owned(),
        capture_advice: true,
        ..payload_for(user, "ma VFC a encore baissé")
    }
}

/// The advice strategy the turn path and the sweep both run.
fn advice_strategy() -> Arc<dyn AdviceCaptureStrategy> {
    Arc::new(HeuristicGatedLlmExtraction::new(Arc::new(
        PromptRegistry::new(),
    )))
}

/// A job runner over `repos`, its ledger `jobs`.
fn runner(
    repos: &RepositoryRegistry,
    jobs: Arc<dyn MemoryExtractionJobRepository>,
) -> ExtractionJobRunner {
    ExtractionJobRunner {
        memory_repo: Arc::clone(&repos.memory),
        jobs,
        usage: LlmUsageSink::new(Arc::clone(&repos.llm_usage)),
        dedup: CONFIG,
        system_prompt: "SYSTEM".to_owned(),
        advice: AdviceSink {
            playbooks: Arc::clone(&repos.playbooks),
            strategy: advice_strategy(),
        },
        byo_key: false,
    }
}

/// The turn's request for `payload`, under the fixture's tenant.
fn request(fx: &Fixture, payload: ExtractionJobPayload) -> SpawnedExtractionRequest {
    SpawnedExtractionRequest {
        tenant_id: fx.tenant_id,
        usage_tenant_id: fx.tenant_id,
        payer_user_id: None,
        payload,
        recorded_at: Timestamp::now(),
    }
}

/// The pending advice on file for `user`, whatever its window.
async fn advice_of(repos: &RepositoryRegistry, user: &str) -> Vec<PendingAdvice> {
    let far_future = Timestamp::now().epoch_seconds() + 365 * 24 * 3600;
    repos
        .playbooks
        .due_pending_advice(far_future, 1000)
        .await
        .expect("advice listed")
        .into_iter()
        .filter(|a| a.user_id == user)
        .collect()
}

/// Run the sweep once against `extractor`.
async fn sweep(fx: &Fixture, extractor: &Arc<ScriptedExtractor>) -> usize {
    resume_extraction_jobs(
        &fx.repos,
        &extractor.provider(),
        CONFIG,
        "SYSTEM",
        advice_strategy(),
    )
    .await
    .expect("the sweep runs")
}

/// A row the sweep must consider abandoned: recorded ten minutes ago, its
/// spawn's lease lapsed, one attempt on record.
fn stale_row(tenant_id: TenantId, payload: String, now: i64) -> MemoryExtractionJobRow {
    MemoryExtractionJobRow {
        id: Uuid::new_v4().to_string(),
        tenant_id,
        usage_tenant_id: Some(tenant_id),
        payload,
        created_at_ms: now - 10 * MINUTE_MS,
        leased_until_ms: now - MINUTE_MS,
        attempts: 1,
        lease_token: Some(Uuid::new_v4().to_string()),
    }
}

/// Every row the ledger still holds, whatever its age or lease, as a probe
/// claim at a far-future instant sees it. The probe itself counts an attempt
/// and sets a lease, so a test reads it once, at the end.
async fn every_row(repos: &RepositoryRegistry, now: i64) -> Vec<MemoryExtractionJobRow> {
    repos
        .memory_extraction_jobs
        .claim_stale_extraction_jobs(ExtractionJobClaim {
            now_ms: now + 60 * MINUTE_MS,
            queued_older_than_ms: 0,
            lease_ms: MINUTE_MS,
            max_attempts: i64::MAX,
            limit: 100,
        })
        .await
        .expect("probe claim")
}

/// Rows claimable right now with the sweep's own gates — empty while a row
/// is leased.
async fn claimable_now(repos: &RepositoryRegistry, now: i64) -> Vec<MemoryExtractionJobRow> {
    repos
        .memory_extraction_jobs
        .claim_stale_extraction_jobs(ExtractionJobClaim {
            now_ms: now,
            queued_older_than_ms: 2 * MINUTE_MS,
            lease_ms: 5 * MINUTE_MS,
            max_attempts: 3,
            limit: 100,
        })
        .await
        .expect("claim now")
}

fn now_ms() -> i64 {
    Timestamp::now().epoch_millis()
}

// ---------------------------------------------------------------------------
// The turn path
// ---------------------------------------------------------------------------

/// No provider is wired: nothing here or in any sweep could run the
/// extraction, so the row is recorded and then finished rather than left for
/// a sweep to burn attempts on.
#[tokio::test]
async fn a_turn_without_a_provider_records_its_job_then_finishes_it() {
    let fx = Box::pin(fixture()).await;
    let ledger = Arc::new(WatchedLedger {
        inner: Arc::clone(&fx.repos.memory_extraction_jobs),
        recorded: Mutex::new(Vec::new()),
        finished: Mutex::new(Vec::new()),
    });
    let payload = payload_for(&fx.user, "je vise un ultra");
    let before = now_ms();

    let run = spawn_extract_for_turn(
        runner(&fx.repos, Arc::<WatchedLedger>::clone(&ledger)),
        None,
        request(&fx, payload.clone()),
    )
    .await;
    // The row is written before the spawn returns.
    let written_by = now_ms();
    run.await.expect("the spawned run settles");

    let recorded = ledger.recorded.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1, "one job row per turn: {recorded:?}");
    let row = &recorded[0];
    assert_eq!(row.tenant_id, fx.tenant_id);
    assert_eq!(row.usage_tenant_id, Some(fx.tenant_id));
    assert_eq!(row.attempts, 1, "the turn's own spawn is the first attempt");
    assert!(
        row.created_at_ms >= before,
        "recorded at the turn, not before it"
    );
    // The row is stamped with the turn's instant and leased from when it is
    // written, a clock read later: the lease ends one lease after a moment
    // between the turn's instant and `written_by`.
    let lease_ms = i64::try_from(EXTRACTION_JOB_LEASE.as_millis()).unwrap();
    assert!(
        (row.created_at_ms + lease_ms..=written_by + lease_ms).contains(&row.leased_until_ms),
        "the spawn holds the row for the extraction lease from when it wrote it: \
         leased until {}, turn at {}, written by {written_by}",
        row.leased_until_ms,
        row.created_at_ms
    );
    let stored: ExtractionJobPayload =
        serde_json::from_str(&row.payload).expect("the payload is the request, as JSON");
    assert_eq!(stored, payload, "the payload round-trips whole");

    let finished = ledger.finished.lock().unwrap().clone();
    assert_eq!(
        finished,
        vec![row.id.clone()],
        "the row a skipped run recorded is finished, not left to a sweep"
    );
    assert!(
        every_row(&fx.repos, before).await.is_empty(),
        "nothing remains on the ledger"
    );
    drop(fx.resources);
}

/// The provider is wired but refuses the call: the run fails, and the row it
/// recorded stays leased for the sweep to retry after the lease.
#[tokio::test]
async fn a_turn_whose_run_fails_leaves_its_row_for_the_sweep() {
    let fx = Box::pin(fixture()).await;
    let extractor = ScriptedExtractor::failing();
    let now = now_ms();

    let run = spawn_extract_for_turn(
        runner(&fx.repos, Arc::clone(&fx.repos.memory_extraction_jobs)),
        Some(Arc::new(extractor.provider())),
        request(&fx, payload_for(&fx.user, "je vise un ultra")),
    )
    .await;
    run.await.expect("the spawned run settles");

    assert_eq!(extractor.calls(), 1, "the turn's spawn made its one call");
    assert!(
        claimable_now(&fx.repos, now).await.is_empty(),
        "the row is fresh and leased by its own spawn: no sweep may take it yet"
    );
    let left = every_row(&fx.repos, now).await;
    assert_eq!(left.len(), 1, "the failed run left its row: {left:?}");
    assert_eq!(left[0].tenant_id, fx.tenant_id);
    assert_eq!(
        left[0].attempts, 2,
        "the turn's attempt, plus the probe's own claim"
    );
    let stored: ExtractionJobPayload = serde_json::from_str(&left[0].payload).unwrap();
    assert_eq!(stored.user_id, fx.user);
    drop(fx.resources);
}

// ---------------------------------------------------------------------------
// The resume sweep
// ---------------------------------------------------------------------------

/// A row whose instance died: the sweep claims it, runs the same extraction
/// the turn would have, lands the facts under the row's tenant and user with
/// the payload's provenance, and deletes the row.
#[tokio::test]
async fn a_stale_row_is_resumed_and_its_facts_land() {
    let fx = Box::pin(fixture()).await;
    let now = now_ms();
    let payload = payload_for(&fx.user, "je vise toujours le même ultra au Mont Albert");
    let row = stale_row(fx.tenant_id, serde_json::to_string(&payload).unwrap(), now);
    fx.repos
        .memory_extraction_jobs
        .record_extraction_job(&row)
        .await
        .unwrap();
    let extractor = ScriptedExtractor::answering(GOAL_REPLY);

    let ran = resume_extraction_jobs(
        &fx.repos,
        &extractor.provider(),
        CONFIG,
        "SYSTEM",
        advice_strategy(),
    )
    .await
    .expect("the sweep runs");

    assert_eq!(ran, 1, "the one stale row ran to the end");
    assert_eq!(extractor.calls(), 1);
    let prompt = extractor.seen.lock().unwrap().clone();
    assert!(
        prompt.contains("je vise toujours le même ultra au Mont Albert"),
        "the resumed run extracts the recorded turn, not some other text: {prompt}"
    );

    let facts = fx
        .repos
        .memory
        .list_user_facts(
            fx.tenant_id,
            &fx.user,
            None,
            Some(FactKind::Goal),
            50,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .expect("facts listed");
    assert_eq!(facts.len(), 1, "the goal landed once: {facts:?}");
    assert_eq!(facts[0].object, EXTRACTED_GOAL);
    assert_eq!(facts[0].user_id, fx.user);
    assert_eq!(facts[0].tenant_id, fx.tenant_id.to_string());
    assert_eq!(facts[0].source, FactSource::Conversation);
    assert_eq!(
        facts[0].source_msg_id.as_deref(),
        Some("m-resumed"),
        "provenance comes from the row's payload"
    );

    assert!(
        every_row(&fx.repos, now).await.is_empty(),
        "a landed extraction's row is deleted"
    );
    drop(fx.resources);
}

/// The sweep claimed the row but the provider refused: the row survives,
/// with the sweep's attempt counted and its lease set, so the next sweep
/// after the lease retries it and the cap eventually stops it.
#[tokio::test]
async fn a_resumed_run_that_fails_keeps_its_row_claimed() {
    let fx = Box::pin(fixture()).await;
    let now = now_ms();
    let payload = payload_for(&fx.user, "je vise un ultra");
    let row = stale_row(fx.tenant_id, serde_json::to_string(&payload).unwrap(), now);
    fx.repos
        .memory_extraction_jobs
        .record_extraction_job(&row)
        .await
        .unwrap();
    let extractor = ScriptedExtractor::failing();

    let ran = resume_extraction_jobs(
        &fx.repos,
        &extractor.provider(),
        CONFIG,
        "SYSTEM",
        advice_strategy(),
    )
    .await
    .expect("a failed run is logged, never propagated");

    assert_eq!(ran, 0, "nothing landed");
    assert_eq!(extractor.calls(), 1, "the sweep did try");
    assert!(
        claimable_now(&fx.repos, now).await.is_empty(),
        "the sweep's claim leased the row; a sibling sweep in the same minute takes nothing"
    );
    let left = every_row(&fx.repos, now).await;
    assert_eq!(left.len(), 1, "the row survives the failed run: {left:?}");
    assert_eq!(left[0].id, row.id);
    assert_eq!(
        left[0].attempts, 3,
        "the turn's attempt, the sweep's claim, and the probe's"
    );
    let facts = fx
        .repos
        .memory
        .list_user_facts(
            fx.tenant_id,
            &fx.user,
            None,
            None,
            50,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap();
    assert!(facts.is_empty(), "a failed run persists nothing: {facts:?}");
    drop(fx.resources);
}

/// A row nothing could ever run is dropped, with no call made, rather than
/// re-claimed every lease until the cap.
#[tokio::test]
async fn an_unreadable_payload_is_finished_without_a_run() {
    let fx = Box::pin(fixture()).await;
    let now = now_ms();
    let unreadable = stale_row(fx.tenant_id, "not the payload shape".to_owned(), now);
    let readable = stale_row(
        fx.tenant_id,
        serde_json::to_string(&payload_for(&fx.user, "je vise un ultra au Mont Albert")).unwrap(),
        now,
    );
    for row in [&unreadable, &readable] {
        fx.repos
            .memory_extraction_jobs
            .record_extraction_job(row)
            .await
            .unwrap();
    }
    let extractor = ScriptedExtractor::answering(GOAL_REPLY);

    let ran = resume_extraction_jobs(
        &fx.repos,
        &extractor.provider(),
        CONFIG,
        "SYSTEM",
        advice_strategy(),
    )
    .await
    .expect("the sweep runs");

    assert_eq!(ran, 1, "only the readable row ran");
    assert_eq!(
        extractor.calls(),
        1,
        "the unreadable row cost no provider call"
    );
    assert!(
        every_row(&fx.repos, now).await.is_empty(),
        "both rows are gone: one landed, one could never run"
    );
    drop(fx.resources);
}

/// A row recorded moments ago belongs to its own spawn, which is still
/// queued for a permit or mid-call: the sweep leaves it alone.
#[tokio::test]
async fn a_fresh_row_is_left_to_its_own_spawn() {
    let fx = Box::pin(fixture()).await;
    let now = now_ms();
    let fresh = MemoryExtractionJobRow {
        id: Uuid::new_v4().to_string(),
        tenant_id: fx.tenant_id,
        usage_tenant_id: Some(fx.tenant_id),
        payload: serde_json::to_string(&payload_for(&fx.user, "je vise un ultra")).unwrap(),
        created_at_ms: now,
        leased_until_ms: now + 5 * MINUTE_MS,
        attempts: 1,
        lease_token: Some(Uuid::new_v4().to_string()),
    };
    fx.repos
        .memory_extraction_jobs
        .record_extraction_job(&fresh)
        .await
        .unwrap();
    let extractor = ScriptedExtractor::answering(GOAL_REPLY);

    let ran = resume_extraction_jobs(
        &fx.repos,
        &extractor.provider(),
        CONFIG,
        "SYSTEM",
        advice_strategy(),
    )
    .await
    .expect("the sweep runs");

    assert_eq!(ran, 0);
    assert_eq!(
        extractor.calls(),
        0,
        "a fresh row is not the sweep's to run"
    );
    let left = every_row(&fx.repos, now).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, fresh.id);
    assert_eq!(
        left[0].attempts, 2,
        "the spawn's attempt and the probe's; the sweep counted none"
    );
    drop(fx.resources);
}

/// What the run ledger says about the fixture's tenant after one run answering `extractor`.
async fn ledger_after_one_run(extractor: &Arc<ScriptedExtractor>) -> ExtractionRunStats {
    let fx = Box::pin(fixture()).await;
    let run = spawn_extract_for_turn(
        runner(&fx.repos, Arc::clone(&fx.repos.memory_extraction_jobs)),
        Some(Arc::new(extractor.provider())),
        request(&fx, payload_for(&fx.user, "je vise un ultra")),
    )
    .await;
    run.await.expect("the spawned run settles");
    let now = now_ms();
    fx.repos
        .memory_extraction_jobs
        .extraction_run_stats(fx.tenant_id.into(), now, now)
        .await
        .expect("the ledger reads")
}

#[tokio::test]
async fn a_run_that_finds_nothing_is_recorded_as_a_run() {
    // This is the case user_facts cannot show: nothing written, worker healthy.
    let stats = ledger_after_one_run(&ScriptedExtractor::answering("[]")).await;
    assert_eq!(
        (
            stats.last_24h.persisted,
            stats.last_24h.empty,
            stats.last_24h.failed
        ),
        (0, 1, 0),
        "bug: an empty extraction must be on the ledger"
    );
    assert!(stats.last_run_at_ms.is_some(), "bug: the run has a time");
    assert_eq!(stats.last_failure_at_ms, None, "bug: nothing failed");
}

#[tokio::test]
async fn a_run_that_fails_is_recorded_as_failed() {
    let stats = ledger_after_one_run(&ScriptedExtractor::failing()).await;
    assert_eq!(
        (
            stats.last_24h.persisted,
            stats.last_24h.empty,
            stats.last_24h.failed
        ),
        (0, 0, 1),
        "bug: a provider failure must be on the ledger"
    );
    assert!(
        stats.last_failure_at_ms.is_some(),
        "bug: the failure has a time"
    );
}

#[tokio::test]
async fn a_run_that_writes_facts_is_recorded_with_their_count() {
    let stats = ledger_after_one_run(&ScriptedExtractor::answering(GOAL_REPLY)).await;
    assert_eq!(
        (stats.last_24h.persisted, stats.last_24h.facts_persisted),
        (1, 1),
        "bug: a run that wrote a fact must say so"
    );
}

// ---------------------------------------------------------------------------
// The advice the job owes (carnet#1352)
// ---------------------------------------------------------------------------

/// A row owing advice whose instance died (or sat throttled past its lease):
/// the sweep runs both steps, the advice lands under the row's tenant with
/// the reply's provenance and the turn's instant as its baseline, and the row
/// is deleted.
#[tokio::test]
async fn a_stale_row_owing_advice_resumes_and_its_advice_lands() {
    let fx = Box::pin(fixture()).await;
    let now = now_ms();
    let row = stale_row(
        fx.tenant_id,
        serde_json::to_string(&advice_payload_for(&fx.user)).unwrap(),
        now,
    );
    fx.repos
        .memory_extraction_jobs
        .record_extraction_job(&row)
        .await
        .unwrap();
    let extractor = ScriptedExtractor::scripted(&[Some("[]"), Some(ONE_ADVICE)]);

    let ran = sweep(&fx, &extractor).await;

    assert_eq!(ran, 1, "the row ran to the end");
    assert_eq!(extractor.calls(), 2, "the extraction, then the capture");
    let advice = advice_of(&fx.repos, &fx.user).await;
    assert_eq!(advice.len(), 1, "one advice landed: {advice:?}");
    assert_eq!(
        advice[0].tenant_id,
        fx.tenant_id.to_string(),
        "the advice lands under the row's tenant"
    );
    assert_eq!(
        advice[0].agent_slug.as_deref(),
        Some("coach"),
        "the advice keeps the reply's agent"
    );
    assert_eq!(
        advice[0].source_msg_id.as_deref(),
        Some("m-resumed"),
        "the advice keeps the reply's source message"
    );
    assert_eq!(
        advice[0].baseline.captured_at.epoch_seconds(),
        row.created_at_ms / 1000,
        "the baseline is the turn's instant, not the sweep's"
    );
    assert!(
        every_row(&fx.repos, now).await.is_empty(),
        "a landed job's row is deleted"
    );
    drop(fx.resources);
}

/// The facts land but the capture's provider refuses: the job is failed,
/// its row kept for the next sweep, which runs both steps again and files
/// the advice once.
#[tokio::test]
async fn an_advice_step_that_fails_keeps_the_row_and_records_a_failed_run() {
    let fx = Box::pin(fixture()).await;
    let now = now_ms();
    let row = MemoryExtractionJobRow {
        // No attempt yet, so the probe below leaves the second sweep one.
        attempts: 0,
        ..stale_row(
            fx.tenant_id,
            serde_json::to_string(&advice_payload_for(&fx.user)).unwrap(),
            now,
        )
    };
    fx.repos
        .memory_extraction_jobs
        .record_extraction_job(&row)
        .await
        .unwrap();
    let extractor = ScriptedExtractor::scripted(&[Some("[]"), None, Some("[]"), Some(ONE_ADVICE)]);

    let first = sweep(&fx, &extractor).await;

    assert_eq!(first, 0, "the job did not land");
    assert_eq!(extractor.calls(), 2, "both steps ran");
    assert_eq!(
        advice_of(&fx.repos, &fx.user).await,
        Vec::new(),
        "a failed advice step files no advice"
    );
    let stats = fx
        .repos
        .memory_extraction_jobs
        .extraction_run_stats(fx.tenant_id.into(), now_ms(), 0)
        .await
        .unwrap();
    assert_eq!(
        (stats.last_24h.failed, stats.last_24h.empty),
        (1, 0),
        "a job whose advice is still owed is a failed run: {stats:?}"
    );

    // Let the sweep's lease lapse: take the row's current token and set its
    // lease in the past, as the clock would after five minutes.
    let left = every_row(&fx.repos, now).await;
    assert_eq!(left.len(), 1, "the row survives: {left:?}");
    let lapsed = fx
        .repos
        .memory_extraction_jobs
        .renew_extraction_job_lease(
            &JobLease {
                id: left[0].id.clone(),
                token: left[0].lease_token.clone().unwrap(),
            },
            now_ms() - MINUTE_MS,
        )
        .await
        .unwrap();
    assert!(lapsed, "the row's lease is set into the past");

    let second = sweep(&fx, &extractor).await;

    assert_eq!(second, 1, "the retry landed");
    assert_eq!(extractor.calls(), 4, "the retry ran both steps");
    let advice = advice_of(&fx.repos, &fx.user).await;
    assert_eq!(advice.len(), 1, "filed once: {advice:?}");
    assert!(
        every_row(&fx.repos, now).await.is_empty(),
        "the retried job's row is deleted once its advice landed"
    );
    drop(fx.resources);
}

/// A job with no agent files its advice with a NULL agent. A run that
/// filed the advice and died before finishing its row is run again by the
/// sweep, and the identical in-flight advice must still dedup: a plain
/// `agent_slug = $4` never matches NULL, so the retry filed it twice.
#[tokio::test]
async fn a_retried_job_with_no_agent_files_its_advice_once() {
    let fx = Box::pin(fixture()).await;
    let now = now_ms();
    let payload = serde_json::to_string(&ExtractionJobPayload {
        agent_id: None,
        ..advice_payload_for(&fx.user)
    })
    .unwrap();
    let extractor =
        ScriptedExtractor::scripted(&[Some("[]"), Some(ONE_ADVICE), Some("[]"), Some(ONE_ADVICE)]);

    // The first run files the advice. Recording the same job again stands
    // for the row its instance never got to finish.
    for attempt in 1..=2 {
        fx.repos
            .memory_extraction_jobs
            .record_extraction_job(&stale_row(fx.tenant_id, payload.clone(), now))
            .await
            .unwrap();
        assert_eq!(sweep(&fx, &extractor).await, 1, "run {attempt} landed");
    }

    assert_eq!(extractor.calls(), 4, "both runs ran both steps");
    let advice = advice_of(&fx.repos, &fx.user).await;
    assert_eq!(
        advice.len(),
        1,
        "bug: a retried job with no agent filed its advice twice: {advice:?}"
    );
    assert_eq!(advice[0].agent_slug, None, "filed with no agent");
    drop(fx.resources);
}

/// `cpu_idle` throttles the turn's own run once its request ends; past the
/// lease the sweep claims the row and runs the job beside it. The stalled
/// run, reaching its capture with a lease it no longer holds, files nothing:
/// exactly one set of advice lands, the claim's.
#[tokio::test]
async fn a_run_that_lost_its_lease_persists_no_advice() {
    let fx = Box::pin(fixture()).await;
    let now = now_ms();
    let row = stale_row(
        fx.tenant_id,
        serde_json::to_string(&advice_payload_for(&fx.user)).unwrap(),
        now,
    );
    fx.repos
        .memory_extraction_jobs
        .record_extraction_job(&row)
        .await
        .unwrap();
    let turn_lease = JobLease {
        id: row.id.clone(),
        token: row.lease_token.clone().unwrap(),
    };
    // The sweep claims the row out from under the turn's run.
    let claimed = claimable_now(&fx.repos, now).await;
    assert_eq!(claimed.len(), 1, "the sweep claims the stale row");
    let sweep_lease = JobLease {
        id: claimed[0].id.clone(),
        token: claimed[0].lease_token.clone().unwrap(),
    };
    assert_ne!(
        sweep_lease.token, turn_lease.token,
        "the sweep's claim replaces the turn's lease token"
    );
    let job = SpawnedExtractionRequest {
        recorded_at: Timestamp::from_epoch_millis(row.created_at_ms).unwrap(),
        ..request(&fx, advice_payload_for(&fx.user))
    };
    let jobs = Arc::clone(&fx.repos.memory_extraction_jobs);
    let extractor =
        ScriptedExtractor::scripted(&[Some("[]"), Some(ONE_ADVICE), Some("[]"), Some(ONE_ADVICE)]);

    run_extraction_job(
        &runner(&fx.repos, Arc::clone(&jobs)),
        &extractor.provider(),
        &job,
        Some(&turn_lease),
    )
    .await
    .expect("the stalled run ends cleanly");

    assert_eq!(extractor.calls(), 2, "the stalled run made both calls");
    assert_eq!(
        advice_of(&fx.repos, &fx.user).await,
        Vec::new(),
        "and filed nothing: the row is no longer its own"
    );

    run_extraction_job(
        &runner(&fx.repos, jobs),
        &extractor.provider(),
        &job,
        Some(&sweep_lease),
    )
    .await
    .expect("the claim's run lands");

    let advice = advice_of(&fx.repos, &fx.user).await;
    assert_eq!(advice.len(), 1, "exactly one set landed: {advice:?}");
    drop(fx.resources);
}

/// No provider: the row owing advice is recorded with the flag and the
/// turn's instant, then finished at once; nothing is captured.
#[tokio::test]
async fn a_turn_without_a_provider_owing_advice_finishes_its_row() {
    let fx = Box::pin(fixture()).await;
    let ledger = Arc::new(WatchedLedger {
        inner: Arc::clone(&fx.repos.memory_extraction_jobs),
        recorded: Mutex::new(Vec::new()),
        finished: Mutex::new(Vec::new()),
    });
    let payload = advice_payload_for(&fx.user);
    let req = request(&fx, payload.clone());
    let recorded_at = req.recorded_at;

    let run = spawn_extract_for_turn(
        runner(&fx.repos, Arc::<WatchedLedger>::clone(&ledger)),
        None,
        req,
    )
    .await;
    run.await.expect("the spawned run settles");

    let recorded = ledger.recorded.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(
        recorded[0].created_at_ms,
        recorded_at.epoch_millis(),
        "the row carries the turn's instant"
    );
    let stored: ExtractionJobPayload = serde_json::from_str(&recorded[0].payload).unwrap();
    assert!(stored.capture_advice, "the row says the advice is owed");
    assert_eq!(
        stored, payload,
        "the row stores the turn's payload unchanged"
    );
    assert_eq!(
        ledger.finished.lock().unwrap().clone(),
        vec![recorded[0].id.clone()],
        "the row is finished at once when no provider is configured"
    );
    assert_eq!(
        advice_of(&fx.repos, &fx.user).await,
        Vec::new(),
        "nothing is captured without a provider"
    );
    drop(fx.resources);
}
