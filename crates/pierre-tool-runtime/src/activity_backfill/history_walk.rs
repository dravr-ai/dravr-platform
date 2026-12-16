// ABOUTME: The history walk: one durable job per athlete and source that pages their whole history into the store
// ABOUTME: Session first, 36 months a step, then its API grant below what it reached; ends at the floor, then says so once

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! History walks (carnet#1482).
//!
//! An athlete who connects a provider has years behind them that no chat
//! turn should wait on. A walk copies them once, newest first, into the
//! activity store: a [`BackfillJobKind::HistoryWalk`] job, recorded before it
//! runs, leased while it runs, resumed by the sweep if its instance dies.
//!
//! **Which source.** The first live, pageable source of
//! [`walk_source`]'s one order: the usr/pwd session before the grant (D2),
//! since one session read covers three years where an API pages two hundred
//! activities, even while a grant is alive (carnet#1482). The source is read
//! exactly as named ([`crate::protocol::AuthService::create_exact_provider`]),
//! never resolved to the backend the live-read plan serves, and a session
//! stays after the walk (B1): the next walk reads it again. A push is never
//! walked.
//!
//! **Two phases, one row.** Once the session finds nothing more, a live API
//! grant beside it ([`walk_hand_off`]) pages strictly below the oldest row
//! the session itself stored: what the service never listed is still the
//! API's, and a deep page an old live read left under the grant's key never
//! makes it skip the years above that page. A grant whose own rows an older
//! capture stored is paged from the head of its list instead, once, which
//! rewrites them ([`hand_off_below`]). The hand-off is written on the
//! row before the API is asked anything ([`WalkHandOff`]), so a restart or a
//! budget pause resumes the API phase. The row keeps the session's key and
//! stays owed through both phases, so every reader of the walk sees one walk
//! until its very end, its progress covering both. A session walked alone
//! while no grant stood beside it is reopened for the API phase when one
//! connects ([`start_history_walk`]); its end was told, so the API phase
//! tells only what it brings in, and nothing when that is nothing.
//!
//! **A purge of the grant mid-phase.** No purge takes a running step's
//! lease, and the step records nothing on the row once the purge took its
//! phase: each of its row writes requires an owed row. It writes its page
//! only while its row is still owed under its lease, and takes back what a
//! purge of the key it writes under reached when it reads, after the write,
//! that one landed during it, reading again a few times in process when
//! that check fails. A check that stays unreadable through those reads
//! takes nothing back and fails the step: a purge that committed just
//! before such an outage, its delete run before the write landed, leaves
//! the page the write landed in the store ([`owed_write`]).
//!
//! - A purge of one athlete's grant (a disconnect, a revocation) keeps the
//!   row owed a reopen, still the walk of the pair ([`PairWalk::Purged`]),
//!   so no walk of the grant starts beside the step on any instance. Once no
//!   step holds the lease the walk is resolved ([`resolve_purged_walk`]) —
//!   by the step that stopped ([`AfterStep::AskAgain`]), by a reconnect, or
//!   by the resume sweep when the step died or ended on a write that failed
//!   — and reopened below the session's own rows when a grant is live.
//! - The admin's whole-provider purge deletes data, never tokens, so the
//!   terminated provider's grants still stand. It settles the row as its
//!   session walked alone, owed nothing, a row it finds already owed a
//!   reopen included: neither the step that stops nor the resume sweep
//!   resolves it, since both act only on a row still owed a reopen. The next
//!   ask for the walk (a connect, a first sync, a depth miss, the seed)
//!   treats it as any session walked alone while that grant stands: it
//!   reopens the phase once no step holds the lease, or, with the session
//!   lapsed, starts a walk of the grant under the grant's own key.
//!
//! A running step renews its lease, so one step pages the grant at a time
//! across instances; only a step whose renewals fail can see its lease lapse
//! mid-request, and then a reopened step may page beside it for the rest of
//! that one request, whose write to the row is refused.
//!
//! **One step per run.** A run reads one step below the row's cursor
//! (`before_ts`), writes it through the activity store, and records the step
//! on the row ([`JobProgress`]): the months it covered, the rows it landed,
//! the seconds a month took. The row is then released and the resume sweep
//! runs the next step, so no run outlives its lease and a dead instance
//! costs one step.
//!
//! - A session step reads [`SCIOTTE_WALK_STEP_MONTHS`] in one request,
//!   bounded by [`SCIOTTE_STEP_TIMEOUT`], under the service's own deadline.
//! - An API step reads a year at a time, [`API_WALK_PAGE`] activities a
//!   page. A budget refusal pauses the walk: the claim is handed back with
//!   its cursor and its attempt, and the sweep resumes it in a later window.
//!
//! **Where it ends (B3).** At the floor: a Strava account's creation, which
//! the first API step reads from the athlete's profile, and never below
//! [`WHOLE_ACCOUNT_AFTER`]. Before it, a session step that finds nothing ends
//! the session's phase (and the walk, with no grant beside it), and an API
//! walk ends after two consecutive empty years. The row is then kept as
//! [`pierre_database::repositories::BackfillJobState::Walked`], which a later
//! depth ask reads as done, and the athlete is told once, in their personal
//! thread, how far back their history now reaches (B4).
//!
//! A step below the head whose capture fell short of its window lands what
//! it read and reads on below it ([`land`]); one that read nothing below its
//! cursor on every attempt there reached the start of the history, and the
//! walk ends there as at any empty step. A walk that still ends
//! incomplete is resumed from its cursor when asked again, a day after a
//! failing end at the soonest ([`resume`]).
//!
//! A session walked beside a push-fed grant (Garmin) also copies the year of
//! wellness before the grant once its activities are in ([`wellness`]).

use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_database::repositories::{
    BackfillJobKind, JobFloor, JobLease, JobProgressStep, ReopenFrom, WalkHandOff,
};
use pierre_providers::ai_scope;
use pierre_providers::core::ActivityQueryParams;
use pierre_providers::CoreFitnessProvider;
use pierre_services::training_history_read::{
    history_sources_for, history_store_keys, holds_older_capture, walk_across_pair, walk_hand_off,
    walk_source, HistorySourceRole, PairWalk,
};
use tokio::time;
use tracing::{info, instrument, warn};
use uuid::Uuid;

use land::StepSpan;

use super::{
    coverage, keep_backfill_lease, lease_ms, now_ms, pause::paused_by, provider_tenant_id_str,
    reauth::end_refused_walk, spawn_activity_backfill, ActivityBackfillJob, MAX_BACKFILL_ATTEMPTS,
};
use crate::implementations::data_helpers::historical_backfill_fetch_limit;
use crate::protocol::types::auth_required_provider;
use crate::protocol::UniversalExecutor;
use crate::runtime::{HistoryWalkCompletion, ToolRuntime, WalkTrigger};

/// What a step does with what it read, a capture short of its window included
mod land;
/// The walk a history an older capture read is owed, asked by the resume sweep
pub(crate) mod recapture;
/// The daily load of the older days a walk rewrote, scored again as it ends
mod rescore;
/// An incomplete walk asked again: resumed from its cursor, after its back-off
mod resume;
/// What a walk copies on top of the activities: the wellness before a push grant
mod wellness;

/// The hard floor of every walk, in unix seconds: 2000-01-01T00:00:00Z,
/// older than any account a walk reads. A walk whose source names no floor
/// of its own ends before it, at the first empty step.
pub(crate) const WHOLE_ACCOUNT_AFTER: i64 = 946_684_800;

/// Months one session step reads in one request. Three years of a busy
/// athlete is a few hundred list rows, which the service reads well inside
/// its request deadline with the detail pass off.
pub(crate) const SCIOTTE_WALK_STEP_MONTHS: i64 = 36;

/// How long one session step may take: under the service's own
/// 320 s request deadline, so the step fails here, cleanly, before the
/// service gives up on it.
const SCIOTTE_STEP_TIMEOUT: StdDuration = StdDuration::from_secs(300);

/// Months one API window spans.
const API_WALK_STEP_MONTHS: i64 = 12;

/// Activities one API page asks for: Strava's largest page.
const API_WALK_PAGE: usize = 200;

/// Consecutive empty API windows that end a walk: after two empty years, or
/// at its floor (the account's creation, or [`WHOLE_ACCOUNT_AFTER`]),
/// whichever comes first — a floor the walk knows does not keep it paging a
/// gap of empty years above it.
const EMPTY_WINDOWS_ENDING_A_WALK: u32 = 2;

/// The mean Gregorian month in seconds (365.2425 days / 12): how a step's
/// span is counted in the months the row reports.
const SECS_PER_MONTH: i64 = 2_629_746;

/// Start a walk of `provider`'s history for the user.
///
/// It reads the provider's first live, pageable source ([`walk_source`]).
/// Returns whether a walk was started; `false` when the user holds no such
/// source, or a walk of it is already owed, running, or reached the end of
/// the history, under its key or any other of its provider's
/// ([`walk_across_pair`]): a session's walk in its API phase is the grant's
/// walk too. One that reached the end holds all there is, while the capture
/// that read it is still current: after a capture bump the history is walked
/// once more, from the head. A new source the athlete connects is a source of
/// its own, walked on its first ask. The
/// one exception is a session walked alone while no API grant stood beside
/// it: once one does, the walk is reopened for the grant's phase below what
/// the session reached ([`walk_hand_off`]). A walk that ended incomplete is
/// resumed from where it stopped rather than started over
/// ([`resume::resume_incomplete`]).
pub async fn start_history_walk(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    trigger: WalkTrigger,
) -> bool {
    let Some(source) = walk_source(runtime.repos(), user_id, tenant_id, provider).await else {
        info!(user_id = %user_id, provider, ?trigger, "History walk: no live source to walk");
        return false;
    };
    if let Some(answered) =
        walk_of_pair(runtime, user_id, tenant_id, &source.backend, trigger).await
    {
        return answered;
    }
    let limit = match source.role {
        HistorySourceRole::Session => historical_backfill_fetch_limit(),
        HistorySourceRole::Grant | HistorySourceRole::Pushed => API_WALK_PAGE,
    };
    let started = spawn_activity_backfill(ActivityBackfillJob {
        resources: Arc::clone(runtime),
        user_id,
        tenant_id,
        tenant_id_str: provider_tenant_id_str(tenant_id),
        provider_name: source.backend.clone(),
        query_params: ActivityQueryParams {
            after: Some(WHOLE_ACCOUNT_AFTER),
            limit: Some(limit),
            ..ActivityQueryParams::default()
        },
        // No conversation asked: the athlete's personal thread hears the end.
        pierre_conversation_id: None,
        kind: BackfillJobKind::HistoryWalk,
        turn_id: None,
        asked_message_id: None,
        walk_sport: None,
    })
    .await;
    info!(
        user_id = %user_id,
        backend = %source.backend,
        ?trigger,
        started,
        "History walk: asked"
    );
    started
}

/// Owe again, from its cursor, the walk of `backend` that ended incomplete
/// ([`resume::resume_incomplete`]), when no other walk of the pair stands
/// beside it ([`walk_across_pair`]); whether it is owed again. Nothing else
/// is asked: a connection with no walk, or one owed, walked or purged, is
/// left as it stands, and no fresh walk is started. A session's head refresh
/// asks it (`activity_backfill::after_refresh`), so a session walk no
/// connect, first sync or depth miss asks again still resumes once its
/// back-off is over.
pub(crate) async fn resume_incomplete_walk(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
    trigger: WalkTrigger,
) -> bool {
    match walk_across_pair(runtime.repos(), user_id, tenant_id, backend).await {
        Ok(PairWalk::Open) => {
            resume::resume_incomplete(runtime, user_id, tenant_id, backend, trigger).await
                == Some(true)
        }
        Ok(_) => false,
        Err(e) => {
            warn!(user_id = %user_id, backend, error = %e, ?trigger, "History walk: the ledger could not be read; no incomplete walk is resumed");
            false
        }
    }
}

/// What a walk of the pair already filed answers an ask to walk `backend`
/// with ([`walk_across_pair`]); `None` when none stands in its way and a
/// walk starts, save the walk under `backend` that ended incomplete, which is
/// resumed from its cursor ([`resume::resume_incomplete`]). One owed under
/// any key is that walk; one that walked
/// `backend` to the end holds all there is, save the API phase a session
/// walked alone owes a grant that connected since. One a purge left owed a
/// reopen is resolved here once no step holds it ([`resolve_purged_walk`]),
/// and stands in the way of any other walk until then.
async fn walk_of_pair(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
    trigger: WalkTrigger,
) -> Option<bool> {
    match walk_across_pair(runtime.repos(), user_id, tenant_id, backend).await {
        Ok(PairWalk::Open) => {
            resume::resume_incomplete(runtime, user_id, tenant_id, backend, trigger).await
        }
        Ok(PairWalk::Walked) => {
            Some(reopen_for_grant(runtime, user_id, tenant_id, backend, trigger).await)
        }
        Ok(PairWalk::Owed { key }) => {
            info!(user_id = %user_id, backend, key, ?trigger, "History walk: a walk of the pair is already owed");
            Some(false)
        }
        Ok(PairWalk::Purged { key }) => {
            Some(resolve_purged_walk(runtime, user_id, tenant_id, &key, trigger).await)
        }
        Ok(PairWalk::WalkedThrough) => Some(false),
        // A duplicate ask under the source's own key is refused by its row.
        Err(e) => {
            warn!(user_id = %user_id, backend, error = %e, "History walk: the ledger could not be read");
            None
        }
    }
}

/// Owe a walk `backend`'s session ended alone the API phase of the grant now
/// live beside it ([`walk_hand_off`]); the resume sweep runs it. `false` when
/// no grant stands beside the session, the walk already ran that phase, a
/// step still holds its lease, or the ledger could not be read or written.
///
/// The phase starts where every hand-off does ([`hand_off_below`]).
async fn reopen_for_grant(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
    trigger: WalkTrigger,
) -> bool {
    let below = hand_off_below(runtime, user_id, tenant_id, backend, 0).await;
    let Ok(Some(hand_off)) = below else {
        return false;
    };
    let walk = (backend, ReopenFrom::WalkedAlone);
    reopen(runtime, (user_id, tenant_id), walk, &hand_off, trigger).await
}

/// Write `hand_off` on the walk filed under `backend`, when it is still in
/// the state `from` names ([`reopen_for_grant`], [`resolve_purged_walk`]).
async fn reopen(
    runtime: &Arc<dyn ToolRuntime>,
    (user_id, tenant_id): (Uuid, TenantId),
    (backend, from): (&str, ReopenFrom),
    hand_off: &WalkHandOff,
    trigger: WalkTrigger,
) -> bool {
    match runtime
        .repos()
        .activity_backfill_jobs
        .reopen_history_walk(
            user_id,
            tenant_id,
            backend,
            from,
            hand_off,
            Timestamp::now().epoch_millis(),
        )
        .await
    {
        Ok(reopened) => {
            info!(
                user_id = %user_id,
                backend,
                grant = %hand_off.backend,
                ?trigger,
                reopened,
                "History walk: a walked session owes its grant's phase"
            );
            reopened
        }
        Err(e) => {
            warn!(user_id = %user_id, backend, error = %e, "History walk: the walked row could not be reopened for the grant");
            false
        }
    }
}

/// Resolve the walk filed under `key` whose API phase a purge took
/// ([`PairWalk::Purged`]), once no step holds its lease.
///
/// It is reopened below its session's own rows through the grant now live
/// beside it, as a walked session is ([`reopen_for_grant`]), or kept as
/// walked when none is, which the next ask for the walk reopens once a grant
/// is live. Both write only a row still owed a reopen: one a whole-provider
/// purge settled meanwhile is left as its session walked alone. Returns
/// whether the walk was reopened; `false` too while a step still holds the
/// lease, or when the store or the ledger could not be read or written — the
/// resume sweep, which asks again for every such row whose lease lapsed,
/// retries it.
pub(crate) async fn resolve_purged_walk(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    key: &str,
    trigger: WalkTrigger,
) -> bool {
    match hand_off_below(runtime, user_id, tenant_id, key, 0).await {
        Ok(Some(hand_off)) => {
            let walk = (key, ReopenFrom::PhasePurged);
            reopen(runtime, (user_id, tenant_id), walk, &hand_off, trigger).await
        }
        Ok(None) => {
            let settled = runtime
                .repos()
                .activity_backfill_jobs
                .settle_purged_history_walk(user_id, tenant_id, key, now_ms())
                .await;
            match settled {
                Ok(settled) => {
                    info!(user_id = %user_id, key, ?trigger, settled, "History walk: a purged phase has no grant to reopen through; the session reads as walked alone");
                }
                Err(e) => {
                    warn!(user_id = %user_id, key, error = %e, "History walk: a purged phase could not be settled");
                }
            }
            false
        }
        Err(()) => false,
    }
}

/// Where the walk of `backend` goes on once its session found nothing more
/// ([`WalkHandOff`]): the live API grant beside it ([`walk_hand_off`]),
/// below the oldest activity the session itself stored, under `backend`'s
/// own key. Never below a page under the grant's key: an old live read may
/// have left one deep page there, and paging below it would skip every year
/// above it.
///
/// From the head of the grant's list (`before_ts` unset) when an older
/// capture stored the grant's own rows ([`holds_older_capture`]): those above
/// the session's oldest activity are served beside the session's copies, and
/// only the grant's own read rewrites them (carnet#2118). Its first step
/// stamps the grant's current capture, so no later hand-off reads them again.
/// `Ok(None)` when `backend` is no session or no such grant is live; `Err`
/// when the store could not be read, so the hand-off is tried again rather
/// than paging the API from the head.
async fn hand_off_below(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
    rows_landed: i64,
) -> Result<Option<WalkHandOff>, ()> {
    let repos = runtime.repos();
    let Some(grant) = walk_hand_off(repos, user_id, tenant_id, backend).await else {
        return Ok(None);
    };
    let before_ts = match holds_older_capture(repos, user_id, tenant_id, &grant.backend).await {
        Ok(true) => None,
        Ok(false) => oldest_stored(runtime, user_id, tenant_id, &[backend])
            .await?
            .map(Timestamp::epoch_seconds),
        Err(e) => {
            warn!(user_id = %user_id, grant = %grant.backend, error = %e, "History walk: the grant's coverage record could not be read");
            return Err(());
        }
    };
    Ok(Some(WalkHandOff {
        backend: grant.backend,
        before_ts,
        units_done: before_ts.map_or(0, |before| {
            months_between(Timestamp::now().epoch_seconds(), before)
        }),
        rows_landed,
        fetch_limit: i64::try_from(API_WALK_PAGE).unwrap_or(i64::MAX),
    }))
}

/// The start of the oldest activity stored under any of `keys`; `Err`
/// (logged) when a key could not be read.
async fn oldest_stored(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    keys: &[&str],
) -> Result<Option<Timestamp>, ()> {
    let cache = &runtime.repos().activity_cache;
    let mut oldest: Option<Timestamp> = None;
    for &key in keys {
        match cache.oldest_activity_start(user_id, &tenant_id, key).await {
            Ok(start) => oldest = oldest.into_iter().chain(start).min(),
            Err(e) => {
                warn!(user_id = %user_id, key, error = %e, "History walk: the oldest stored activity could not be read");
                return Err(());
            }
        }
    }
    Ok(oldest)
}

/// What one step of a walk came to.
#[derive(Debug)]
enum Step {
    /// Rows landed and more history lies below `step.before_ts`.
    Walked(JobProgressStep),
    /// The walk reached the end of the history with this last step.
    Ended(JobProgressStep),
    /// A request budget refused the step: the walk resumes later, from the
    /// same cursor, once the refusing window ends (unix ms), or a lease from
    /// now when the refusal named no end ([`paused_by`]).
    Paused(i64),
    /// The source's credential is dead.
    AuthRequired,
    /// A transient failure: nothing of the step is recorded.
    Failed,
    /// A step below the head read nothing below its cursor and fell short of
    /// its window, at the oldest row the walk stored ([`land::read_nothing`],
    /// [`land::land`]): a failure while attempts at that cursor remain, the
    /// start of the athlete's history once they are spent.
    FellShort(JobProgressStep),
    /// The step's row was no longer its own when it came to write, or a
    /// purge of its key landed while it wrote: nothing of its page that a
    /// purge reached is in the store ([`owed_write`]).
    Stopped,
    /// The step's row went while it wrote, with no purge of its key
    /// attested: its page stays and warmed the training-history rollup, and
    /// there is no row to record it on ([`owed_write`]).
    Kept,
}

/// What is left to do once a step settled its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub(super) enum AfterStep {
    /// Nothing: the row says what comes next.
    Settled,
    /// The step's row was no longer its own: a purge took the phase it read
    /// from under it ([`WalkTrigger::PhaseReset`]), or another runner took
    /// the lease. The step gave its lease up and recorded nothing; the walk
    /// is asked for again ([`ask_again`]) once the run released its key, so
    /// a phase a purge left owed a reopen is resolved at once rather than on
    /// the sweep's next pass.
    AskAgain,
}

/// Run one step of the walk `job` is, and settle its row; a walk the ledger
/// could not record walks to its end in this run instead.
#[instrument(
    skip_all,
    name = "history_walk",
    fields(user_id = %job.user_id, tenant_id = %job.tenant_id, provider = %job.provider_name)
)]
pub(super) async fn run_history_walk(
    job: &ActivityBackfillJob,
    recorded: Option<(JobLease, i64)>,
) -> AfterStep {
    let executor =
        UniversalExecutor::new(job.resources.clone()).with_scopes(OAuthScope::self_grant());
    let Some((lease, attempts)) = recorded else {
        walk_unrecorded(job, &executor).await;
        return AfterStep::Settled;
    };
    let renewal = keep_backfill_lease(job, &lease);
    let attempt_started_at = Timestamp::now();
    let step = walk_step(job, &executor, &job.query_params, Some(&lease)).await;
    let kept = settle_step(job, &lease, attempts, step, attempt_started_at).await;
    drop(renewal);
    if kept {
        return AfterStep::Settled;
    }
    // The lease ends now, renewed to no time at all: a lease another runner
    // took is not this token's, and is left alone.
    log_write(
        "the row is no longer this step's; giving its lease up",
        job.resources
            .repos()
            .activity_backfill_jobs
            .renew_backfill_job_lease(&lease, 0)
            .await,
        job,
    );
    AfterStep::AskAgain
}

/// Resolve the walk of the pair the step that stopped ran for
/// ([`AfterStep::AskAgain`]), when a purge of its grant left it owed a
/// reopen ([`PairWalk::Purged`]): reopened through a grant connected
/// meanwhile, or kept as walked ([`resolve_purged_walk`]).
///
/// Nothing else is asked. A row a whole-provider purge settled as walked,
/// or removed, owes no reopen, and starting the walk again here would page
/// the terminated provider through a grant its purge left standing; one
/// another runner holds is that runner's.
pub(super) async fn ask_again(job: &ActivityBackfillJob) {
    let (user_id, provider) = (job.user_id, job.provider_name.as_str());
    match walk_across_pair(job.resources.repos(), user_id, job.tenant_id, provider).await {
        Ok(PairWalk::Purged { key }) => {
            let trigger = WalkTrigger::PhaseReset;
            resolve_purged_walk(&job.resources, user_id, job.tenant_id, &key, trigger).await;
        }
        Ok(walk) => {
            info!(user_id = %user_id, provider, ?walk, "History walk: the stopped step's walk owes no reopen; nothing asked");
        }
        Err(e) => {
            warn!(user_id = %user_id, provider, error = %e, "History walk: the ledger could not be read; the resume sweep resolves a purged walk");
        }
    }
}

/// What `step` does to the walk's row; `false` when a write found the row no
/// longer this step's.
async fn settle_step(
    job: &ActivityBackfillJob,
    lease: &JobLease,
    attempts: i64,
    step: Step,
    attempt_started_at: Timestamp,
) -> bool {
    let ledger = &job.resources.repos().activity_backfill_jobs;
    // A step that fell short on its last attempt at the same cursor (a
    // landed step starts the attempts over) reached the start of the
    // history: what its source lists ends there.
    let step = match step {
        Step::FellShort(step) if attempts >= MAX_BACKFILL_ATTEMPTS => {
            info!(user_id = %job.user_id, provider = %job.provider_name, before = step.before_ts, attempts, "History walk: a step fell short at its cursor on its last attempt; the walk reached the start of the athlete's history");
            Step::Ended(step)
        }
        step => step,
    };
    match step {
        // The coverage follows the row: a step whose phase a purge reset
        // claims no depth for what it read.
        Step::Walked(step) => {
            let written = ledger.record_job_progress(lease, step).await;
            if matches!(written, Ok(true)) {
                coverage::record_walk(job, step.before_ts, false).await;
            }
            log_write("a step landed; the next reads below it", written, job)
        }
        Step::Ended(step) => settle_end(job, lease, attempts, step).await,
        Step::Paused(until_ms) => log_write(
            "a request budget refused the step; it resumes in a later window",
            ledger
                .release_backfill_job_claim(lease, Some(until_ms))
                .await,
            job,
        ),
        Step::AuthRequired => log_write(
            "the source's credential is dead; the walk ends incomplete",
            end_refused_walk(job, lease, attempt_started_at).await,
            job,
        ),
        // Stamped: a re-ask waits out its back-off ([`resume`]).
        Step::Failed if attempts >= MAX_BACKFILL_ATTEMPTS => log_write(
            "failed on its last attempt; the walk ends incomplete",
            ledger.fail_history_walk(lease, now_ms()).await,
            job,
        ),
        // Given back with its retry due a lease from now, as a failed live
        // read's is: the sweep waits as long as it did while the lease ran
        // out, and a step whose phase a purge reset meanwhile hears so.
        Step::Failed | Step::FellShort(_) => log_write(
            "a step failed; the sweep retries it a lease from now",
            ledger
                .release_backfill_job_lease(lease, now_ms().saturating_add(lease_ms()))
                .await,
            job,
        ),
        Step::Stopped => log_write(
            "the step's row was taken; nothing of its page a purge reached stays",
            Ok(false),
            job,
        ),
        Step::Kept => log_write(
            "the step's row went with no purge of its key; its page stays, recorded on no row",
            Ok(false),
            job,
        ),
    }
}

/// What a source's last `step` does to the walk's row: hand it off to the
/// API grant beside the session, or end it. `false` when the row is no longer
/// this step's.
async fn settle_end(
    job: &ActivityBackfillJob,
    lease: &JobLease,
    attempts: i64,
    step: JobProgressStep,
) -> bool {
    let (runtime, user_id, tenant_id) = (&job.resources, job.user_id, job.tenant_id);
    let landed = step.rows_landed;
    match hand_off_below(runtime, user_id, tenant_id, &job.provider_name, landed).await {
        Ok(Some(hand_off)) => hand_off_to_grant(job, lease, step, &hand_off).await,
        Ok(None) => end_walk(job, lease, attempts, step).await,
        Err(()) => log_write(
            "the store could not be read for the hand-off; the sweep retries the step",
            Ok(true),
            job,
        ),
    }
}

/// Move the walk to its API phase once the session's last `step` found
/// nothing more: the row reads the grant from now on, from where `hand_off`
/// says, and what the session reached is recorded as its coverage.
/// `false` when the row is no longer this step's.
async fn hand_off_to_grant(
    job: &ActivityBackfillJob,
    lease: &JobLease,
    step: JobProgressStep,
    hand_off: &WalkHandOff,
) -> bool {
    let written = job
        .resources
        .repos()
        .activity_backfill_jobs
        .hand_off_history_walk(lease, hand_off)
        .await;
    if matches!(written, Ok(true)) {
        coverage::record_walk(job, step.before_ts, false).await;
    }
    let what = if hand_off.before_ts.is_some() {
        "the session found nothing more; the grant pages below its oldest row"
    } else {
        "the session found nothing more; the grant pages from the head of its list"
    };
    log_write(what, written, job)
}

/// End the walk on its last `step`: the wellness before a push grant first,
/// then the daily load of the older days the walk rewrote, the row kept as
/// walked, the coverage, and the one message. A wellness copy that failed
/// with attempts left, or that a session-read cap paused, leaves the row to
/// the sweep, which re-runs the last step and copies again
/// ([`wellness::copy_or_wait`]); so does a rescore that failed
/// ([`rescore::rescore_or_wait`]). `false` when the row is no longer this
/// step's.
async fn end_walk(
    job: &ActivityBackfillJob,
    lease: &JobLease,
    attempts: i64,
    step: JobProgressStep,
) -> bool {
    if let Some(kept) = wellness::copy_or_wait(job, lease, attempts).await {
        return kept;
    }
    if let Some(kept) = rescore::rescore_or_wait(job, attempts).await {
        return kept;
    }
    let ended = job
        .resources
        .repos()
        .activity_backfill_jobs
        .end_history_walk(lease, step)
        .await;
    let landed = match ended {
        Ok(Some(progress)) => progress.rows_landed,
        other => {
            return log_write(
                "reached the end of the history",
                other.map(|ended| ended.is_some()),
                job,
            );
        }
    };
    log_write("reached the end of the history", Ok(true), job);
    coverage::record_walk(job, step.before_ts, true).await;
    announce_walked(job, landed).await;
    true
}

/// Log how writing a step's settlement to the row went: `Ok(false)` is a
/// row this lease no longer holds, which returns `false`. A write that
/// failed keeps the row the step's: its lease lapses and the sweep retries.
fn log_write(what: &str, written: AppResult<bool>, job: &ActivityBackfillJob) -> bool {
    let (user_id, provider) = (job.user_id, job.provider_name.as_str());
    match written {
        Ok(true) => {
            info!(user_id = %user_id, provider, what, "History walk: step settled");
            true
        }
        Ok(false) => {
            warn!(user_id = %user_id, provider, what, "History walk: the row is no longer this run's");
            false
        }
        Err(e) => {
            warn!(user_id = %user_id, provider, what, error = %e, "History walk: the row could not be written");
            true
        }
    }
}

/// Walk to the end in this run, for a walk whose row could not be written:
/// the cursor is kept in memory, and a step that pauses or fails stops the
/// walk until the next ask.
async fn walk_unrecorded(job: &ActivityBackfillJob, executor: &UniversalExecutor) {
    let mut window = job.query_params.clone();
    let mut landed: i64 = 0;
    let mut grant_phase: Option<ActivityBackfillJob> = None;
    loop {
        let phase = grant_phase.as_ref().unwrap_or(job);
        match walk_step(phase, executor, &window, None).await {
            Step::Walked(step) => {
                landed = landed.saturating_add(step.rows_landed);
                window.before = Some(step.before_ts);
                if let Some(floor) = step.floor {
                    window.after = Some(floor.after_ts);
                }
            }
            Step::Ended(step) => {
                landed = landed.saturating_add(step.rows_landed);
                let below = hand_off_below(
                    &phase.resources,
                    phase.user_id,
                    phase.tenant_id,
                    &phase.provider_name,
                    0,
                )
                .await;
                if let Ok(Some(hand_off)) = below {
                    coverage::record_walk(phase, step.before_ts, false).await;
                    window = ActivityQueryParams {
                        before: hand_off.before_ts,
                        after: None,
                        limit: Some(API_WALK_PAGE),
                        offset: None,
                    };
                    grant_phase = Some(phase_reading(job, hand_off.backend, window.clone()));
                    continue;
                }
                // The activities are all in; a wellness copy left unfinished
                // is not announced as walked, and the next ask copies again.
                let copied = wellness::copy_unrecorded(phase).await;
                rescore::rescore(phase).await;
                coverage::record_walk(phase, step.before_ts, true).await;
                if copied {
                    announce_walked(phase, landed).await;
                }
                return;
            }
            other => {
                warn!(user_id = %job.user_id, provider = %phase.provider_name, step = ?other, "History walk: an unrecorded walk stopped; the next ask walks again");
                return;
            }
        }
    }
}

/// `job` reading `backend` over `window`: the walk's API phase.
fn phase_reading(
    job: &ActivityBackfillJob,
    backend: String,
    window: ActivityQueryParams,
) -> ActivityBackfillJob {
    ActivityBackfillJob {
        resources: Arc::clone(&job.resources),
        user_id: job.user_id,
        tenant_id: job.tenant_id,
        tenant_id_str: job.tenant_id_str.clone(),
        provider_name: backend,
        query_params: window,
        pierre_conversation_id: None,
        kind: BackfillJobKind::HistoryWalk,
        turn_id: None,
        asked_message_id: None,
        walk_sport: None,
    }
}

/// What the walked source is to the athlete.
fn source_role(backend: &str) -> HistorySourceRole {
    history_sources_for(backend)
        .into_iter()
        .find(|(source, _)| *source == backend)
        .map_or(HistorySourceRole::Grant, |(_, role)| role)
}

/// Read and write one step of the walk below `window.before` (now, for the
/// first step), down to no lower than `window.after`, the floor, for the
/// row `lease` holds (none for a walk the ledger could not record).
async fn walk_step(
    job: &ActivityBackfillJob,
    executor: &UniversalExecutor,
    window: &ActivityQueryParams,
    lease: Option<&JobLease>,
) -> Step {
    let floor = window
        .after
        .unwrap_or(WHOLE_ACCOUNT_AFTER)
        .max(WHOLE_ACCOUNT_AFTER);
    let top = window
        .before
        .unwrap_or_else(|| Timestamp::now().epoch_seconds());
    if top <= floor {
        // A step resumed at the floor: the history is all in.
        return Step::Ended(no_step(top));
    }
    let tenant = job.tenant_id_str.as_deref();
    let provider = match executor
        .auth_service
        .create_exact_provider(&job.provider_name, job.user_id, tenant)
        .await
    {
        Ok(provider) => provider,
        Err(response) => {
            let auth_required = auth_required_provider(&response).is_some();
            warn!(user_id = %job.user_id, provider = %job.provider_name, error = ?response.error, auth_required, "History walk: the source could not be authenticated");
            return if auth_required {
                Step::AuthRequired
            } else {
                Step::Failed
            };
        }
    };
    let role = source_role(&job.provider_name);
    let cursor = Cursor {
        top,
        floor,
        first: window.before.is_none(),
        // The head, or an API phase whose floor is still to learn (a
        // hand-off clears it): the grant's profile names it.
        learn_floor: window.before.is_none() || window.after.is_none(),
        limit: match role {
            HistorySourceRole::Session => window.limit.unwrap_or(API_WALK_PAGE),
            HistorySourceRole::Grant | HistorySourceRole::Pushed => API_WALK_PAGE,
        },
    };
    match role {
        HistorySourceRole::Session => {
            session_step(job, executor, provider.as_ref(), cursor, lease).await
        }
        HistorySourceRole::Grant => api_step(job, executor, provider.as_ref(), cursor, lease).await,
        HistorySourceRole::Pushed => {
            warn!(user_id = %job.user_id, provider = %job.provider_name, "History walk: a push holds no history to page");
            Step::Failed
        }
    }
}

/// Where a step starts.
#[derive(Debug, Clone, Copy)]
struct Cursor {
    /// The newest instant the step reads (unix seconds).
    top: i64,
    /// The oldest instant the walk reads to.
    floor: i64,
    /// Whether this is the walk's first step, which reads the list head.
    first: bool,
    /// Whether the step reads the athlete's profile for the walk's floor:
    /// on the head, and on an API phase's first step below the session.
    learn_floor: bool,
    /// Activities one request asks for.
    limit: usize,
}

impl Cursor {
    /// The `before` this step's first request names: none on the first step,
    /// which reads the head of the list.
    fn before(self) -> Option<i64> {
        (!self.first).then_some(self.top)
    }
}

/// A step that read nothing and moved nothing, ending at `before_ts`.
const fn no_step(before_ts: i64) -> JobProgressStep {
    JobProgressStep {
        before_ts,
        units_done: 0,
        rows_landed: 0,
        secs_per_unit: None,
        floor: None,
    }
}

/// Whole months between two instants.
fn months_between(top: i64, bottom: i64) -> i64 {
    top.saturating_sub(bottom).max(0) / SECS_PER_MONTH
}

/// One session step: [`SCIOTTE_WALK_STEP_MONTHS`] below the cursor in one
/// request. Finding nothing there ends the walk, unless the capture fell
/// short of its window ([`land::read_nothing`]).
async fn session_step(
    job: &ActivityBackfillJob,
    executor: &UniversalExecutor,
    provider: &dyn CoreFitnessProvider,
    cursor: Cursor,
    lease: Option<&JobLease>,
) -> Step {
    let bottom = cursor
        .top
        .saturating_sub(SCIOTTE_WALK_STEP_MONTHS * SECS_PER_MONTH)
        .max(cursor.floor);
    let read = ActivityQueryParams {
        after: Some(bottom),
        before: cursor.before(),
        limit: Some(cursor.limit),
        offset: None,
    };
    let started = Instant::now();
    let Ok(fetched) = time::timeout(
        SCIOTTE_STEP_TIMEOUT,
        ai_scope::unfiltered(provider.get_activities_with_params(&read)),
    )
    .await
    else {
        warn!(user_id = %job.user_id, provider = %job.provider_name, "History walk: a session step outlived its timeout");
        return Step::Failed;
    };
    let activities = match fetched {
        Ok(activities) => activities,
        Err(e) => return failed_read(job, &e),
    };
    if activities.is_empty() {
        return land::read_nothing(job, provider, cursor, bottom).await;
    }
    let span = StepSpan {
        read: &read,
        top: cursor.top,
        bottom,
        cursor,
        started,
        lease,
    };
    land::land(job, executor, provider, activities, span).await
}

/// One API step: a year at a time below the cursor, until a window lands
/// rows, the floor is reached, or two consecutive windows hold nothing.
/// The first step learns the floor from the athlete's profile.
async fn api_step(
    job: &ActivityBackfillJob,
    executor: &UniversalExecutor,
    provider: &dyn CoreFitnessProvider,
    mut cursor: Cursor,
    lease: Option<&JobLease>,
) -> Step {
    let learned = if cursor.learn_floor {
        match account_floor(job, provider).await {
            Ok(learned) => learned,
            Err(until_ms) => return Step::Paused(until_ms),
        }
    } else {
        None
    };
    if let Some(floor) = learned {
        cursor.floor = floor.after_ts.max(cursor.floor);
    }
    let started = Instant::now();
    let walk_top = cursor.top;
    let mut empty_windows = 0;
    loop {
        let bottom = cursor
            .top
            .saturating_sub(API_WALK_STEP_MONTHS * SECS_PER_MONTH)
            .max(cursor.floor);
        let read = ActivityQueryParams {
            after: Some(bottom),
            before: cursor.before(),
            limit: Some(cursor.limit),
            offset: None,
        };
        let activities =
            match ai_scope::unfiltered(provider.get_activities_with_params(&read)).await {
                Ok(activities) => activities,
                Err(e) => return failed_read(job, &e),
            };
        if !activities.is_empty() {
            let span = StepSpan {
                read: &read,
                top: walk_top,
                bottom,
                cursor,
                started,
                lease,
            };
            return with_floor(
                land::land(job, executor, provider, activities, span).await,
                learned,
            );
        }
        empty_windows += 1;
        cursor.top = bottom;
        cursor.first = false;
        if bottom <= cursor.floor || empty_windows >= EMPTY_WINDOWS_ENDING_A_WALK {
            let mut step = no_step(bottom);
            step.units_done = months_between(walk_top, bottom);
            step.floor = learned;
            return Step::Ended(step);
        }
    }
}

/// `step` carrying the floor the walk learned on it.
fn with_floor(step: Step, learned: Option<JobFloor>) -> Step {
    match step {
        Step::Walked(mut step) => {
            step.floor = learned;
            Step::Walked(step)
        }
        Step::Ended(mut step) => {
            step.floor = learned;
            Step::Ended(step)
        }
        other => other,
    }
}

/// The floor the athlete's profile names: a Strava account's creation, and
/// the months from now down to it; [`WHOLE_ACCOUNT_AFTER`] with no length
/// when it names none, so the walk ends on its empty years and the profile
/// is not read again. `Ok(None)` when the profile cannot be read for any
/// reason but a spent budget, which is `Err` with the instant the refusing
/// window ends ([`paused_by`]).
async fn account_floor(
    job: &ActivityBackfillJob,
    provider: &dyn CoreFitnessProvider,
) -> Result<Option<JobFloor>, i64> {
    match ai_scope::unfiltered(provider.get_athlete()).await {
        Ok(athlete) => {
            let created = athlete
                .created_at
                .map(|created| created.epoch_seconds().max(WHOLE_ACCOUNT_AFTER));
            Ok(Some(JobFloor {
                after_ts: created.unwrap_or(WHOLE_ACCOUNT_AFTER),
                units_total: created
                    .map(|after_ts| months_between(Timestamp::now().epoch_seconds(), after_ts)),
            }))
        }
        Err(e) => paused_by(&e).map_or_else(
            || {
                warn!(user_id = %job.user_id, provider = %job.provider_name, error = %e, "History walk: the athlete's profile could not be read; walking to the empty years");
                Ok(None)
            },
            Err,
        ),
    }
}

/// A read that failed: a spent request budget (a session-read cap
/// included), a dead credential, or a transient failure.
fn failed_read(job: &ActivityBackfillJob, error: &AppError) -> Step {
    if let Some(until_ms) = paused_by(error) {
        return Step::Paused(until_ms);
    }
    let auth_required = error.provider_auth_required_provider().is_some();
    warn!(user_id = %job.user_id, provider = %job.provider_name, error = %error, auth_required, "History walk: a step's read failed");
    if auth_required {
        Step::AuthRequired
    } else {
        Step::Failed
    }
}

/// Tell the athlete the walk reached the end of their history, naming the
/// oldest year any of its history keys now holds and the `landed`
/// activities the walk wrote. A walk that brought nothing in says nothing.
async fn announce_walked(job: &ActivityBackfillJob, landed: i64) {
    let Some(notifier) = job.resources.backfill_notifier() else {
        return;
    };
    let count = usize::try_from(landed).unwrap_or(0);
    if count == 0 {
        info!(user_id = %job.user_id, provider = %job.provider_name, "History walk: ended with nothing new; nothing to announce");
        return;
    }
    let Ok(Some(oldest)) = oldest_stored(
        &job.resources,
        job.user_id,
        job.tenant_id,
        &history_store_keys(&job.provider_name),
    )
    .await
    else {
        return;
    };
    info!(
        user_id = %job.user_id,
        provider = %job.provider_name,
        oldest_year = oldest.utc_date().year(),
        count,
        "History walk: reached the end of the history"
    );
    notifier
        .push_history_walk_complete(HistoryWalkCompletion {
            user_id: job.user_id,
            tenant_id: job.tenant_id,
            provider: &job.provider_name,
            oldest,
            activity_count: count,
        })
        .await;
}
