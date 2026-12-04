// ABOUTME: The landing ledger's runner — records each landed workout before the write returns, then runs it in a request
// ABOUTME: Cloud Tasks delivers each landing to /internal/landings/{id}/run; in-process it runs on the tracker; a sweep re-hands lapsed rows

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Durable landings (carnet#1352).
//!
//! A live write that lands a workout hands it to the
//! [`SessionLandedRouter`]'s `record_landing`, which writes it to
//! `session_landing_jobs` before the write returns ([`LandingJobs::record`]).
//! The reaction — the routines that run after an activity, the coach's post,
//! the per-session digest — then runs where something waits for it:
//!
//! - **Cloud Tasks runner**: a task named for the row posts to
//!   `/internal/landings/{id}/run`, and the reaction runs inside that request
//!   ([`run_landing_job`]), so an instance running it is one Cloud Run keeps
//!   up, with CPU, under `cpu_idle`.
//! - **In-process runner** (local, tests): the run is spawned on the
//!   drain-tracked turns tracker, which shutdown awaits.
//!
//! What the athlete's human coaches built to run after an activity
//! (carnet#1906) is not part of the leased run. It starts once the row is
//! finished, in the same request, and is guarded by its routines' own claims
//! alone: a landing that runs twice costs no second coach turn, and a run
//! that dies during that step is not run again, as a coach's firing a gate
//! held is not.
//!
//! Either way the row is claimed under a lease, deleted once the reaction ran,
//! and found again by [`sweep_landing_jobs`] when its run died: the sweep
//! re-enqueues it under the next sequence (Cloud Tasks) or runs it
//! (in-process). A row handed out past [`MAX_LANDING_ENQUEUES`], or claimed
//! past [`MAX_LANDING_ATTEMPTS`], is dropped at ERROR. Re-running a landing is
//! safe: the landing post is claimed once per ride, and the digest returns
//! each held notification once.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_database::repositories::{
    JobLease, LandingClaim, OverdueLandingRow, SessionLandingJobRepository, SessionLandingJobRow,
};
use pierre_services::live_activities::{LandedSession, LandingRecord};
use pierre_services::periodic::spawn_periodic;
use serde_json::json;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::cloud_tasks::TaskCreated;
use crate::services::session_landed::SessionLandedRouter;
use crate::services::turn_lifecycle::InFlightTurns;
use crate::services::turn_runner::{sequenced_task_id, CloudTasksRunner, TurnRunner};

/// Runs a landing row is claimed for before it is dropped. A landing's
/// reaction logs its own failures and never fails the run, so a second claim
/// means the instance running the first died.
pub const MAX_LANDING_ATTEMPTS: i64 = 3;

/// Times the sweep hands a row out again before it is dropped: a row queued
/// this often and never claimed is waiting on a fix, not on luck.
pub const MAX_LANDING_ENQUEUES: i64 = 10;

/// How long a row may sit unclaimed, or lapsed, before the sweep hands it out
/// again: past the queue's own first retries, so a delivery still on its way
/// is not doubled.
const ENQUEUE_GRACE: Duration = Duration::from_mins(5);

/// How often the sweep runs. Spaced like [`ENQUEUE_GRACE`], so a row the
/// sweep re-enqueued is not re-enqueued again before its task had a chance.
const SWEEP_INTERVAL: Duration = Duration::from_mins(5);

/// Rows one sweep handles.
const SWEEP_BATCH: i64 = 20;

/// Slack added to the turn watchdog for a landing's lease: the athlete's
/// reaction is one turn's worth of work, plus the digest.
///
/// The lease covers the athlete's side alone. What their coaches built to
/// run after an activity is one turn for each routine it fires, so it runs
/// once the row is finished, outside the lease
/// ([`SessionLandedRouter::land_for_coaches`]).
const LEASE_MARGIN: Duration = Duration::from_mins(1);

/// The landing ledger and where its runs start.
pub struct LandingJobs {
    /// The landing ledger, shared with the repository registry.
    repo: Arc<dyn SessionLandingJobRepository>,
    /// The server's one turn runner, shared with every route that enqueues
    /// on it.
    runner: Arc<TurnRunner>,
    /// The server's in-flight tracker, shared with the shutdown drain that
    /// awaits an in-process run.
    turns: Arc<InFlightTurns>,
    lease: Duration,
}

impl fmt::Debug for LandingJobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LandingJobs")
            .field("runner", &self.runner)
            .field("lease", &self.lease)
            .finish_non_exhaustive()
    }
}

impl LandingJobs {
    /// The ledger in `repo`, run through `runner` (spawned on `turns` when it
    /// is in-process), each run leased for the turn watchdog plus a minute.
    #[must_use]
    pub fn new(
        repo: Arc<dyn SessionLandingJobRepository>,
        runner: Arc<TurnRunner>,
        turns: Arc<InFlightTurns>,
        turn_watchdog: Duration,
    ) -> Self {
        Self {
            repo,
            runner,
            turns,
            lease: landing_lease(turn_watchdog),
        }
    }

    /// The runner the landing runs are started through.
    #[must_use]
    pub(crate) fn runner(&self) -> &TurnRunner {
        &self.runner
    }

    /// The tracker an in-process run is spawned on.
    #[must_use]
    pub(crate) fn turns(&self) -> &InFlightTurns {
        &self.turns
    }

    /// Record `session`, landed for `user_id` in `tenant_id`, due now.
    pub(crate) async fn record(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        session: &LandedSession,
    ) -> Recorded {
        let payload = match serde_json::to_string(&LandingRecord::from(session)) {
            Ok(payload) => payload,
            Err(e) => {
                warn!(user_id = %user_id, error = %e, "landed session could not be serialised");
                return Recorded::Failed;
            }
        };
        let now_ms = Timestamp::now().epoch_millis();
        let row = SessionLandingJobRow {
            id: Uuid::new_v4().to_string(),
            tenant_id,
            user_id,
            provider: session.provider.clone(),
            activity_id: session.activity_id.clone(),
            payload,
            created_at_ms: now_ms,
            leased_until_ms: now_ms,
            lease_token: None,
            attempts: 0,
            enqueue_seq: 0,
        };
        recorded(self.repo.record_landing(&row).await, row.id, user_id)
    }

    fn lease_ms(&self) -> i64 {
        duration_ms(self.lease)
    }
}

/// What recording a landing did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Recorded {
    /// A new row, under this id: start its run.
    New(String),
    /// The same landing is already on file, and its own run handles it.
    Already,
    /// Nothing could record it: the caller runs it unrecorded.
    Failed,
}

/// What a record outcome means for the landing.
fn recorded(outcome: AppResult<bool>, id: String, user_id: Uuid) -> Recorded {
    match outcome {
        Ok(true) => Recorded::New(id),
        Ok(false) => Recorded::Already,
        Err(e) => {
            warn!(
                user_id = %user_id,
                error = %e,
                "landed session could not be recorded; it runs unrecorded"
            );
            Recorded::Failed
        }
    }
}

/// The lease a landing run holds: the turn watchdog plus [`LEASE_MARGIN`].
fn landing_lease(turn_watchdog: Duration) -> Duration {
    turn_watchdog.saturating_add(LEASE_MARGIN)
}

fn duration_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The delivery route's path for the row `id`.
fn landing_path(id: &str) -> String {
    format!("/internal/landings/{id}/run")
}

/// The task id of the `seq`th enqueue of the row `id`.
fn landing_task_id(id: &str, seq: i64) -> String {
    sequenced_task_id(&format!("landing-{id}"), seq)
}

/// Enqueue the `seq`th delivery of the row `id` of `tenant_id`. A refusal is
/// logged and left for the sweep.
pub(crate) async fn enqueue_landing(
    runner: &CloudTasksRunner,
    tenant_id: TenantId,
    id: &str,
    seq: i64,
) -> bool {
    let created = runner
        .enqueue_internal(
            &landing_task_id(id, seq),
            &landing_path(id),
            json!({ "tenant_id": tenant_id.to_string() }),
            None,
        )
        .await;
    match created {
        Ok(TaskCreated::Created | TaskCreated::AlreadyQueued) => {
            info!(landing_id = %id, seq, "landed session enqueued on Cloud Tasks");
            true
        }
        Err(e) => {
            warn!(
                landing_id = %id,
                seq,
                error = %e,
                "Cloud Tasks refused the landed session; the sweep enqueues it again"
            );
            false
        }
    }
}

/// How one delivery of a landing ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandingRun {
    /// The reaction ran and the row is gone.
    Ran,
    /// A live run holds the row: ask again later.
    Held,
    /// Nothing to run: the row ran already, or was dropped.
    Gone,
}

impl LandingRun {
    /// Stable label for the delivery's answer and logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ran => "ran",
            Self::Held => "held",
            Self::Gone => "gone",
        }
    }
}

/// Claim the row `id` of `tenant_id` and run its reaction through `router`,
/// awaited: the caller is the request the landing runs inside.
///
/// # Errors
///
/// Returns the ledger's error when the claim or the finish cannot be written;
/// the delivery answers 500 and Cloud Tasks retries it.
pub async fn run_landing_job(
    router: &SessionLandedRouter,
    tenant_id: TenantId,
    id: &str,
) -> AppResult<LandingRun> {
    let jobs = router.jobs();
    let now_ms = Timestamp::now().epoch_millis();
    let claim = jobs
        .repo
        .claim_landing(tenant_id, id, now_ms, jobs.lease_ms(), MAX_LANDING_ATTEMPTS)
        .await?;
    let row = match claim {
        LandingClaim::Claimed(row) => row,
        LandingClaim::Held => return Ok(LandingRun::Held),
        LandingClaim::Missing => return Ok(LandingRun::Gone),
        LandingClaim::Exhausted => {
            give_up(jobs.repo.as_ref(), tenant_id, id, "its runs are spent").await;
            return Ok(LandingRun::Gone);
        }
    };
    let token = row
        .lease_token
        .clone()
        .ok_or_else(|| AppError::internal("a claimed landing carries no lease token"))?;
    let lease = JobLease {
        id: row.id.clone(),
        token,
    };
    let session = match parse_payload(&row.payload) {
        Ok(session) => session,
        Err(e) => {
            error!(landing_id = %id, error = %e, "landed session row no longer parses; dropped");
            give_up(
                jobs.repo.as_ref(),
                tenant_id,
                id,
                "its payload does not parse",
            )
            .await;
            return Ok(LandingRun::Gone);
        }
    };
    router.land(row.user_id, tenant_id, &session).await;
    if !jobs.repo.finish_landing(tenant_id, &lease).await? {
        warn!(
            landing_id = %id,
            "landed session: another run took the row while this one ran"
        );
    }
    // The athlete's landing is finished and its row gone. What their coaches
    // asked for runs now, in this request and outside the lease.
    router
        .land_for_coaches(row.user_id, tenant_id, &session)
        .await;
    Ok(LandingRun::Ran)
}

fn parse_payload(payload: &str) -> AppResult<LandedSession> {
    let record: LandingRecord = serde_json::from_str(payload)
        .map_err(|e| AppError::internal(format!("landing payload: {e}")))?;
    LandedSession::try_from(record)
}

/// Drop the row `id` of `tenant_id` at ERROR: the landing is lost.
async fn give_up(repo: &dyn SessionLandingJobRepository, tenant_id: TenantId, id: &str, why: &str) {
    error!(
        landing_id = %id,
        tenant_id = %tenant_id,
        reason = why,
        "landed session given up on; the athlete gets no reaction to this workout"
    );
    if let Err(e) = repo.drop_landing(tenant_id, id).await {
        warn!(landing_id = %id, error = %e, "landed session could not be dropped");
    }
}

/// What one sweep did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LandingSweep {
    /// Rows handed to Cloud Tasks again.
    pub enqueued: usize,
    /// Rows run in this process.
    pub ran: usize,
    /// Rows given up on.
    pub dropped: usize,
}

/// One sweep over every tenant's overdue rows: re-enqueue each on Cloud
/// Tasks under its next sequence, or run it in this process; drop a row past
/// its attempts or its enqueues.
///
/// # Errors
///
/// Returns the ledger's error when the overdue rows cannot be listed; a row
/// that fails on its own is logged and the sweep goes on.
pub async fn sweep_landing_jobs(router: &SessionLandedRouter) -> AppResult<LandingSweep> {
    let jobs = router.jobs();
    let due_by_ms = Timestamp::now()
        .epoch_millis()
        .saturating_sub(duration_ms(ENQUEUE_GRACE));
    let rows = jobs
        .repo
        .list_overdue_landings(AdminScope::AllTenants, due_by_ms, SWEEP_BATCH)
        .await?;
    let mut sweep = LandingSweep::default();
    for row in rows {
        let handled = if row.attempts >= MAX_LANDING_ATTEMPTS {
            give_up(
                jobs.repo.as_ref(),
                row.tenant_id,
                &row.id,
                "its runs are spent",
            )
            .await;
            Swept::Dropped
        } else if let Some(runner) = jobs.runner().cloud_tasks() {
            requeue_landing(jobs, runner, &row).await
        } else {
            run_in_process(router, &row).await
        };
        sweep.count(handled);
    }
    Ok(sweep)
}

/// What the sweep did with one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Swept {
    Enqueued,
    Ran,
    Dropped,
    Left,
}

impl LandingSweep {
    fn count(&mut self, swept: Swept) {
        match swept {
            Swept::Enqueued => self.enqueued += 1,
            Swept::Ran => self.ran += 1,
            Swept::Dropped => self.dropped += 1,
            Swept::Left => {}
        }
    }
}

/// Enqueue the overdue `row` again under its next sequence, or drop it once
/// it was enqueued past [`MAX_LANDING_ENQUEUES`].
async fn requeue_landing(
    jobs: &LandingJobs,
    runner: &CloudTasksRunner,
    row: &OverdueLandingRow,
) -> Swept {
    let seq = match jobs.repo.bump_landing_enqueue(row.tenant_id, &row.id).await {
        Ok(Some(seq)) => seq,
        Ok(None) => return Swept::Left,
        Err(e) => {
            warn!(landing_id = %row.id, error = %e, "landed session's enqueue could not be counted");
            return Swept::Left;
        }
    };
    if seq > MAX_LANDING_ENQUEUES {
        let why = "it was enqueued past its ceiling and never claimed";
        give_up(jobs.repo.as_ref(), row.tenant_id, &row.id, why).await;
        return Swept::Dropped;
    }
    if enqueue_landing(runner, row.tenant_id, &row.id, seq).await {
        Swept::Enqueued
    } else {
        Swept::Left
    }
}

/// Run the overdue `row` in this process, where no queue delivers it.
async fn run_in_process(router: &SessionLandedRouter, row: &OverdueLandingRow) -> Swept {
    match run_landing_job(router, row.tenant_id, &row.id).await {
        Ok(LandingRun::Ran) => Swept::Ran,
        Ok(LandingRun::Held | LandingRun::Gone) => Swept::Left,
        Err(e) => {
            warn!(landing_id = %row.id, error = %e, "landed session sweep run failed");
            Swept::Left
        }
    }
}

/// Start the landing sweep on the shared periodic-worker ledger.
pub fn start_landing_sweeper(resources: &Arc<ServerContext>) {
    let ledger = Arc::clone(&resources.common.repos.worker_runs);
    let router = Arc::clone(&resources.mcp.session_landed);
    spawn_periodic("session landing jobs", SWEEP_INTERVAL, ledger, move || {
        let router = Arc::clone(&router);
        async move {
            let sweep = sweep_landing_jobs(&router).await?;
            if sweep != LandingSweep::default() {
                info!(
                    enqueued = sweep.enqueued,
                    ran = sweep.ran,
                    dropped = sweep.dropped,
                    "landed session sweep"
                );
            }
            Ok(())
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_landing_is_leased_for_a_whole_turn_and_a_minute() {
        assert_eq!(
            landing_lease(Duration::from_mins(16)),
            Duration::from_mins(17),
            "bug: a landing's lease can lapse while its turn is still inside the watchdog"
        );
    }

    #[test]
    fn a_landing_task_is_named_for_its_row_and_sequence() {
        let first = landing_task_id("row-1", 0);
        assert!(
            first.ends_with("-landing-row-1-e0"),
            "bug: the task is not named for its row and sequence: {first}"
        );
        assert_ne!(
            first,
            landing_task_id("row-1", 1),
            "bug: a re-enqueue reuses a name the queue may have spent"
        );
        assert_eq!(
            landing_path("row-1"),
            "/internal/landings/row-1/run",
            "bug: the task is not delivered to the landing route"
        );
    }

    #[test]
    fn a_record_outcome_decides_whether_the_landing_runs() {
        let user = Uuid::new_v4();
        assert_eq!(
            recorded(Ok(true), "id".to_owned(), user),
            Recorded::New("id".to_owned()),
            "bug: a recorded landing is never started"
        );
        assert_eq!(
            recorded(Ok(false), "id".to_owned(), user),
            Recorded::Already,
            "bug: a landing already on file is run twice"
        );
        assert_eq!(
            recorded(Err(AppError::database("down")), "id".to_owned(), user),
            Recorded::Failed,
            "bug: a landing nothing could record is lost instead of run"
        );
    }

    #[test]
    fn a_landing_run_answers_with_its_label() {
        assert_eq!(
            LandingRun::Ran.as_str(),
            "ran",
            "bug: a run landing is labelled wrong"
        );
        assert_eq!(
            LandingRun::Held.as_str(),
            "held",
            "bug: a held landing is labelled wrong"
        );
        assert_eq!(
            LandingRun::Gone.as_str(),
            "gone",
            "bug: a gone landing is labelled wrong"
        );
    }
}
