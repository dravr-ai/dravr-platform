// ABOUTME: Works the Garmin push inbox — runs each stored batch through the ingest, retries with backoff, sweeps leftovers
// ABOUTME: Also the server side of the ingest: Garmin deregistration, one-shot activity-file downloads, landed notices

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The Garmin push inbox worker.
//!
//! Where turns run on Cloud Tasks (carnet#1352), a stored batch is parked due
//! now and enqueued; Cloud Tasks delivers `/internal/garmin/pushes/{id}/run`
//! and the batch runs inside that request ([`run_delivered_push`]), so the
//! instance holds CPU for the whole ingest. A run that fails, or that has
//! records which must wait (an activity file whose summary has not arrived, a
//! spent download budget), hands the row back with an exponential backoff and
//! enqueues the next delivery for that moment. The sweep
//! ([`process_garmin_inbox`], every [`SWEEP_INTERVAL`], and the 3-hourly
//! admin reconcile) only re-enqueues rows whose delivery is overdue, counting
//! each enqueue; a row enqueued past [`MAX_PUSH_ENQUEUES`] is marked `failed`.
//!
//! In-process (locally and in tests) a stored batch is run once by the
//! instance that received it, under the lease the route wrote with it, and
//! the sweep claims and runs the rows whose lease lapsed, whether handed
//! back or left by an instance that died.
//!
//! After [`MAX_ATTEMPTS`] runs a row is marked `failed`; the backoff spreads
//! those runs over about four hours, inside the 24 hours an activity file's
//! URL lives. Processed rows lose their payload at once and are deleted
//! after [`PROCESSED_RETENTION`].
//!
//! A workout a batch lands is recorded in the landing ledger before the
//! batch settles, and runs as its own delivery
//! ([`crate::services::session_landing_jobs`]): the batch's lease is shorter
//! than a landing's turn.
//!
//! Nothing here asks Garmin for data: the Starter tier allows no pull. The
//! only calls are the one-shot activity-file download a push offers and,
//! through the grant withdrawal chokepoint, nothing at all (a deregistered
//! athlete has no grant left to revoke). A deregistered athlete the grant
//! served alone is told to sign in again (`GrantWithdrawal`).
//!
//! The grant feeds Garmin's pushes beside the usr/pwd session the athlete
//! may hold (carnet#1494), so the worker is also where it is found dead: a
//! download whose token path hands back no token (a refresh Garmin refused,
//! nothing left to refresh with), and a permission change withdrawing what
//! the grant exists for, flag the `garmin` connection
//! ([`flag_needs_reauth`]), which the card reads as "Reconnect" and the
//! athlete is told once. The daily grant check (`grant_refresh`)
//! flags the same way a grant that no push put to the test.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth_providers::GARMIN;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::http_client::{api_client, SharedHttpError};
use pierre_core::models::PERMISSION_WITHDRAWN;
use pierre_database::repositories::{
    GarminPushInboxRepository, GarminPushInboxRow, InboxClaim, JobLease, PushedDataRepository,
    INBOX_PENDING,
};
use pierre_providers::http_client::read_capped;
use pierre_providers::request_budget::GARMIN_ACTIVITY_FILES;
use pierre_services::backoff::doubling_backoff;
use pierre_services::garmin_push::shares_activities;
use pierre_services::garmin_push::{
    ingest_batch, parse_envelope, ActivityFile, BatchOutcome, GarminOwner, GarminPushHost, Retry,
    SummaryType,
};
use pierre_services::live_activities::LandedSession;
use pierre_services::oauth_flow::{OAuthService, WithdrawnGrant};
use pierre_services::periodic::spawn_periodic;
use pierre_tool_runtime::protocol::grant_withdrawal::GrantWithdrawal;
use pierre_tool_runtime::protocol::reauth_notice::flag_needs_reauth;
use pierre_tool_runtime::protocol::AuthService;
use pierre_tool_runtime::runtime::{SessionLandedSink, ToolRuntime};
use reqwest::{StatusCode, Url};
use secrecy::ExposeSecret;
use serde_json::json;
use tracing::{error, info, warn};

use crate::mcp::resources::ServerContext;
use crate::routes::webhooks::{report_sync, stamp_last_sync};
use crate::services::activity_upload::MAX_UPLOAD_BYTES;
use crate::services::cloud_tasks::TaskCreated;
use crate::services::turn_runner::{sequenced_task_id, CloudTasksRunner};
use dravr_tronc::dates::Elapsed;

/// How long one run holds a row before the sweep may take it.
const GARMIN_PUSH_LEASE: Duration = Duration::from_mins(10);

/// How often the sweep looks for rows to run and rows to delete.
const SWEEP_INTERVAL: Duration = Duration::from_mins(1);

/// Runs a row is offered before it is marked `failed`.
const MAX_ATTEMPTS: i64 = 8;

/// The wait before the second run; each later run waits twice the last.
const FIRST_BACKOFF: Duration = Duration::from_mins(1);

/// Rows one sweep claims.
const SWEEP_BATCH: i64 = 20;

/// How long a processed row's bookkeeping is kept.
const PROCESSED_RETENTION: Duration = Duration::from_hours(24);

/// How long a pending row's delivery may be late before the Cloud Tasks
/// sweep enqueues it again: past the queue's own first retries, so a
/// delivery still on its way is rarely doubled.
const ENQUEUE_GRACE: Duration = Duration::from_mins(5);

/// Enqueues a row may take before it is marked `failed`: up to
/// [`MAX_ATTEMPTS`] − 1 from its backoff retries, the rest from the sweep.
/// A row enqueued this often and never run is waiting on a fix, not on luck.
const MAX_PUSH_ENQUEUES: i64 = 20;

// The backoff retries alone never spend a row's enqueues.
const _: () = assert!(MAX_PUSH_ENQUEUES > MAX_ATTEMPTS);

/// How long a downloaded activity file is kept waiting for its samples to
/// land: past every retry of its batch (about four hours) with a margin.
const KEPT_FILE_RETENTION: Duration = Duration::from_hours(24);

/// [`GARMIN_PUSH_LEASE`] in milliseconds.
pub(super) fn lease_ms() -> i64 {
    duration_ms(GARMIN_PUSH_LEASE)
}

fn duration_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The wait before the run after `attempts` runs: [`FIRST_BACKOFF`] doubled
/// per run before the last. It has no ceiling of its own, because a row is
/// marked `failed` after [`MAX_ATTEMPTS`] runs.
fn backoff_ms(attempts: i64) -> i64 {
    let earlier_failures = attempts.saturating_sub(1);
    duration_ms(doubling_backoff(
        FIRST_BACKOFF,
        Duration::MAX,
        earlier_failures,
    ))
}

/// The delivery route's path for the row `id`.
fn push_path(id: &str) -> String {
    format!("/internal/garmin/pushes/{id}/run")
}

/// The task id of the `seq`th enqueue of the row `id`.
fn push_task_id(id: &str, seq: i64) -> String {
    sequenced_task_id(&format!("garmin-push-{id}"), seq)
}

/// Enqueue the `seq`th delivery of the row `id`, delivered now or at `at`.
/// A refusal is logged and left for the sweep; `true` when the queue holds
/// the task.
pub(super) async fn enqueue_push(
    runner: &CloudTasksRunner,
    id: &str,
    seq: i64,
    at: Option<Timestamp>,
) -> bool {
    match runner
        .enqueue_internal(&push_task_id(id, seq), &push_path(id), json!({}), at)
        .await
    {
        Ok(TaskCreated::Created | TaskCreated::AlreadyQueued) => {
            info!(inbox_id = %id, seq, "Garmin push enqueued on Cloud Tasks");
            true
        }
        Err(e) => {
            warn!(
                inbox_id = %id,
                seq,
                error = %e,
                "Cloud Tasks refused the Garmin push; the sweep enqueues it again"
            );
            false
        }
    }
}

/// Count one more enqueue of the pending row `id` and enqueue it under that
/// sequence, delivered at `at_ms` (now when `None`); mark it `failed` once
/// it was enqueued past [`MAX_PUSH_ENQUEUES`]. `true` when it was enqueued.
async fn requeue_push(
    inbox: &dyn GarminPushInboxRepository,
    runner: &CloudTasksRunner,
    id: &str,
    at_ms: Option<i64>,
) -> bool {
    let Some(seq) = next_push_seq(inbox, id).await else {
        return false;
    };
    if seq > MAX_PUSH_ENQUEUES {
        give_up_unclaimable(inbox, id, seq).await;
        return false;
    }
    let at = at_ms.and_then(|ms| Timestamp::from_epoch_millis(ms).ok());
    enqueue_push(runner, id, seq, at).await
}

/// Count one more enqueue of the pending row `id`; `None` when it is gone,
/// settled, or the count could not be written.
async fn next_push_seq(inbox: &dyn GarminPushInboxRepository, id: &str) -> Option<i64> {
    match inbox.bump_push_enqueue(id).await {
        Ok(seq) => seq,
        Err(e) => {
            warn!(inbox_id = %id, error = %e, "Garmin push's enqueue could not be counted");
            None
        }
    }
}

/// Mark `failed` the row `id`, enqueued `seq` times without a run that
/// settled it.
async fn give_up_unclaimable(inbox: &dyn GarminPushInboxRepository, id: &str, seq: i64) {
    error!(
        inbox_id = %id,
        seq,
        max_enqueues = MAX_PUSH_ENQUEUES,
        "Garmin push enqueued past its ceiling without a run that settled it; its records are not stored"
    );
    let why = "enqueued past its ceiling without a run that settled it";
    if let Err(e) = inbox
        .give_up_unclaimable_push(id, why, Timestamp::now().epoch_millis())
        .await
    {
        warn!(inbox_id = %id, error = %e, "unclaimable Garmin push could not be marked failed");
    }
}

/// How one delivery of a pushed batch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PushDelivery {
    /// The batch ran and its row is settled or handed back.
    Ran,
    /// A live run holds the row, or its backoff is not over: ask again.
    Held,
    /// Nothing to run: the row is settled, gone, or spent.
    Settled,
}

impl PushDelivery {
    /// Stable label for the delivery's answer.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Ran => "ran",
            Self::Held => "held",
            Self::Settled => "settled",
        }
    }
}

/// Claim the row `id` and run it inside the request Cloud Tasks delivered.
///
/// # Errors
///
/// Returns the inbox's error when the claim cannot be made; the delivery
/// answers 500 and Cloud Tasks retries it.
pub(super) async fn run_delivered_push(
    resources: &Arc<ServerContext>,
    id: &str,
) -> AppResult<PushDelivery> {
    let inbox = resources.common.repos.garmin_push_inbox.as_ref();
    let now_ms = Timestamp::now().epoch_millis();
    let Some(row) = inbox
        .claim_push(id, now_ms, lease_ms(), MAX_ATTEMPTS)
        .await?
    else {
        let held = inbox.get_push(id).await?.is_some_and(|row| {
            row.status == INBOX_PENDING
                && row.attempts < MAX_ATTEMPTS
                && row.leased_until_ms > now_ms
        });
        return Ok(if held {
            PushDelivery::Held
        } else {
            PushDelivery::Settled
        });
    };
    let token = row
        .lease_token
        .clone()
        .ok_or_else(|| AppError::internal("a claimed Garmin push carries no lease token"))?;
    let lease = JobLease {
        id: row.id.clone(),
        token,
    };
    process_push(resources, row, lease).await;
    Ok(PushDelivery::Ran)
}

/// Run one leased row through the ingest and settle it: `done`, handed back
/// with a backoff, or `failed` after its last attempt. Never fails: every
/// outcome is written to the row or logged.
pub(super) async fn process_push(
    resources: &Arc<ServerContext>,
    row: GarminPushInboxRow,
    lease: JobLease,
) {
    let result = run(resources, &row).await;
    let settled = settle(
        resources.common.repos.garmin_push_inbox.as_ref(),
        resources
            .common
            .turn_runner
            .cloud_tasks()
            .map(AsRef::as_ref),
        &row,
        &lease,
        result,
    )
    .await;
    match settled {
        Ok(true) => {}
        Ok(false) => warn!(
            inbox_id = %row.id,
            "Garmin push: another run took the row while this one ran; its outcome stands"
        ),
        Err(e) => error!(
            inbox_id = %row.id,
            error = %e,
            "Garmin push outcome could not be recorded; the sweep runs the row again"
        ),
    }
}

/// Write a run's outcome to its row. A row handed back is enqueued again for
/// its backoff's end when `runner` delivers through Cloud Tasks.
async fn settle(
    inbox: &dyn GarminPushInboxRepository,
    runner: Option<&CloudTasksRunner>,
    row: &GarminPushInboxRow,
    lease: &JobLease,
    result: AppResult<BatchOutcome>,
) -> AppResult<bool> {
    let now_ms = Timestamp::now().epoch_millis();
    match result {
        Ok(outcome) if outcome.retry.is_none() => {
            info!(
                inbox_id = %row.id,
                summary_type = %row.summary_type,
                stored = outcome.stored,
                skipped = outcome.skipped,
                unowned = outcome.unowned,
                unreadable = outcome.unreadable,
                "Garmin push processed"
            );
            inbox.finish_push(lease, now_ms, None).await
        }
        Ok(BatchOutcome {
            retry: Some(Retry::Wait(why)),
            ..
        }) if row.attempts >= MAX_ATTEMPTS => {
            warn!(
                inbox_id = %row.id,
                summary_type = %row.summary_type,
                reason = %why,
                "Garmin push settled with records still waiting on a push that never came"
            );
            inbox.finish_push(lease, now_ms, Some(&why)).await
        }
        Ok(outcome) => {
            let why = outcome
                .retry
                .as_ref()
                .map_or_default(Retry::reason)
                .to_owned();
            hand_back(inbox, runner, lease, row, &why, now_ms).await
        }
        Err(e) => hand_back(inbox, runner, lease, row, &e.to_string(), now_ms).await,
    }
}

/// Hand a row back for a later run, or mark it `failed` after its last. On
/// Cloud Tasks the next run is enqueued for the backoff's end, so no idle
/// timer has to notice it.
async fn hand_back(
    inbox: &dyn GarminPushInboxRepository,
    runner: Option<&CloudTasksRunner>,
    lease: &JobLease,
    row: &GarminPushInboxRow,
    why: &str,
    now_ms: i64,
) -> AppResult<bool> {
    let attempts = row.attempts;
    if attempts >= MAX_ATTEMPTS {
        error!(
            inbox_id = %row.id,
            summary_type = %row.summary_type,
            attempts,
            reason = %why,
            "Garmin push failed for the last time; its records are not stored"
        );
        return inbox.fail_push(lease, why, now_ms).await;
    }
    let retry_at = now_ms.saturating_add(backoff_ms(attempts));
    warn!(
        inbox_id = %row.id,
        summary_type = %row.summary_type,
        attempts,
        reason = %why,
        "Garmin push handed back for another run"
    );
    let handed = inbox.retry_push(lease, why, retry_at).await?;
    if let (true, Some(runner)) = (handed, runner) {
        requeue_push(inbox, runner, &row.id, Some(retry_at)).await;
    }
    Ok(handed)
}

/// Parse a stored row and ingest it.
async fn run(resources: &Arc<ServerContext>, row: &GarminPushInboxRow) -> AppResult<BatchOutcome> {
    let (kind, records) = parse_envelope(row.payload.as_bytes())
        .map_err(|e| AppError::internal(format!("stored Garmin push no longer parses: {e:?}")))?;
    let received_at = Timestamp::from_epoch_millis(row.received_at_ms)
        .ok()
        .unwrap_or_else(Timestamp::now);
    let host = ServerHost {
        resources: Arc::clone(resources),
    };
    ingest_batch(
        &resources.common.repos,
        resources.common.live_activities.as_ref(),
        resources.common.provider_purge.as_ref(),
        &host,
        kind,
        records,
        received_at,
    )
    .await
}

/// One inbox sweep. Returns how many rows were enqueued or ran.
///
/// It gives up on exhausted rows; enqueues again the rows whose Cloud Tasks
/// delivery is overdue, or, in-process, runs the rows whose lease lapsed;
/// and deletes processed rows past their retention.
///
/// # Errors
///
/// Returns the inbox's error when the overdue rows cannot be listed or
/// claimed; the other steps log their failure and the sweep goes on.
pub async fn process_garmin_inbox(resources: &Arc<ServerContext>) -> AppResult<usize> {
    let inbox = Arc::clone(&resources.common.repos.garmin_push_inbox);
    let now_ms = Timestamp::now().epoch_millis();
    give_up_exhausted(inbox.as_ref(), now_ms).await;
    let handled = match resources.common.turn_runner.cloud_tasks() {
        Some(runner) => requeue_overdue(inbox.as_ref(), runner, now_ms).await?,
        None => run_lapsed(resources, inbox.as_ref(), now_ms).await?,
    };
    delete_processed(inbox.as_ref(), now_ms).await;
    drop_stale_files(
        resources.common.repos.pushed_data.as_ref(),
        Timestamp::now(),
    )
    .await;
    Ok(handled)
}

/// Enqueue again every pending row whose delivery is more than
/// [`ENQUEUE_GRACE`] late. Returns how many were enqueued.
async fn requeue_overdue(
    inbox: &dyn GarminPushInboxRepository,
    runner: &CloudTasksRunner,
    now_ms: i64,
) -> AppResult<usize> {
    let due_by_ms = now_ms.saturating_sub(duration_ms(ENQUEUE_GRACE));
    let ids = inbox
        .list_overdue_pushes(due_by_ms, MAX_ATTEMPTS, SWEEP_BATCH)
        .await?;
    let mut enqueued = 0;
    for id in ids {
        if requeue_push(inbox, runner, &id, None).await {
            enqueued += 1;
        }
    }
    Ok(enqueued)
}

/// Claim and run, in this process, the rows whose lease lapsed. Returns how
/// many ran.
async fn run_lapsed(
    resources: &Arc<ServerContext>,
    inbox: &dyn GarminPushInboxRepository,
    now_ms: i64,
) -> AppResult<usize> {
    let rows = inbox
        .claim_due_pushes(InboxClaim {
            now_ms,
            lease_ms: lease_ms(),
            max_attempts: MAX_ATTEMPTS,
            limit: SWEEP_BATCH,
        })
        .await?;
    let ran = rows.len();
    for row in rows {
        // The claim wrote a token on every row it returned.
        let Some(token) = row.lease_token.clone() else {
            continue;
        };
        let lease = JobLease {
            id: row.id.clone(),
            token,
        };
        process_push(resources, row, lease).await;
    }
    Ok(ran)
}

/// Mark `failed` the rows past the attempt cap whose last run died.
async fn give_up_exhausted(inbox: &dyn GarminPushInboxRepository, now_ms: i64) {
    match inbox.give_up_exhausted_pushes(now_ms, MAX_ATTEMPTS).await {
        Ok(0) => {}
        Ok(given_up) => error!(
            given_up,
            "Garmin pushes whose last run died are marked failed; their records are not stored"
        ),
        Err(e) => warn!(error = %e, "Garmin inbox: exhausted rows could not be given up"),
    }
}

/// Delete the rows processed before the retention window.
async fn delete_processed(inbox: &dyn GarminPushInboxRepository, now_ms: i64) {
    let cutoff = now_ms.saturating_sub(duration_ms(PROCESSED_RETENTION));
    if let Err(e) = inbox.delete_processed_pushes(cutoff).await {
        warn!(error = %e, "Garmin inbox: processed rows could not be deleted");
    }
}

/// Delete the activity files kept longer than [`KEPT_FILE_RETENTION`]: their
/// batch has run its last attempt by then, so nothing will decode them.
async fn drop_stale_files(pushed: &dyn PushedDataRepository, now: Timestamp) {
    let Ok(retention) = Elapsed::from_std(KEPT_FILE_RETENTION) else {
        return;
    };
    match pushed.drop_files_fetched_before(now - retention).await {
        Ok(0) => {}
        Ok(dropped) => warn!(
            dropped,
            "Garmin activity files kept past their batch's last run are deleted unstored"
        ),
        Err(e) => warn!(error = %e, "Garmin inbox: stale kept files could not be deleted"),
    }
}

/// Start the inbox sweep on the shared periodic-worker ledger.
pub fn start_garmin_push_worker(resources: &Arc<ServerContext>) {
    let ledger = Arc::clone(&resources.common.repos.worker_runs);
    let resources = Arc::clone(resources);
    spawn_periodic("garmin push inbox", SWEEP_INTERVAL, ledger, move || {
        let resources = Arc::clone(&resources);
        async move {
            let handled = process_garmin_inbox(&resources).await?;
            if handled > 0 {
                info!(handled, "Garmin inbox sweep enqueued or ran stored pushes");
            }
            Ok(())
        }
    });
}

/// An activity-file download error, without the URL reqwest names in it:
/// the callback URL carries the one-shot download token, which must reach
/// neither a log line nor the inbox row's `last_error`.
fn file_error(what: &str, e: impl Into<SharedHttpError>) -> AppError {
    let why = match e.into() {
        SharedHttpError::Reqwest(e) => e.without_url().to_string(),
        // A middleware's own error is not shown: it may quote the request.
        SharedHttpError::Middleware(_) => "the HTTP middleware refused the request".to_owned(),
    };
    AppError::new(
        ErrorCode::ExternalServiceUnavailable,
        format!("Garmin activity file {what}: {why}"),
    )
}

/// The reason recorded on a Garmin connection the worker found dead.
pub(super) const GRANT_REFUSED: &str = "grant_refused";

/// Flag `owner`'s Garmin connection, found dead by an attempt that began at
/// `attempt_started_at`, for `reason`. The flag's notice claim keeps it to
/// one notice per transition however many paths saw the same dead grant; a
/// flag that cannot be written is logged and the caller's outcome stands.
pub(super) async fn flag_garmin(
    runtime: &Arc<dyn ToolRuntime>,
    owner: GarminOwner,
    reason: &str,
    attempt_started_at: Timestamp,
) {
    if let Err(e) = flag_needs_reauth(
        runtime,
        owner.user_id,
        owner.tenant_id,
        GARMIN,
        reason,
        attempt_started_at,
    )
    .await
    {
        warn!(
            user_id = %owner.user_id,
            reason,
            error = %e,
            "Garmin grant found dead, but its connection could not be flagged"
        );
    }
}

/// The server side of the ingest.
struct ServerHost {
    resources: Arc<ServerContext>,
}

impl ServerHost {
    /// Flag `owner`'s Garmin connection when the permissions Garmin last
    /// reported leave out the activity export: the grant then delivers no
    /// activity, so the card asks for a reconnect, which grants it again. A
    /// later report that grants the export again re-arms a connection this
    /// flagged, and only that flag: a refused grant stays flagged. A grant
    /// whose permissions cannot be read is left as it is.
    async fn flag_if_activities_withdrawn(&self, owner: GarminOwner) {
        let attempt_started_at = Timestamp::now();
        let grants = match self
            .resources
            .common
            .repos
            .provider_connections
            .provider_grants(owner.user_id, owner.tenant_id, GARMIN)
            .await
        {
            Ok(grants) => grants,
            Err(e) => {
                warn!(
                    user_id = %owner.user_id,
                    error = %e,
                    "Garmin permission change: the recorded permissions could not be read"
                );
                return;
            }
        };
        if shares_activities(grants.as_deref()) {
            self.rearm_if_activities_restored(owner).await;
            return;
        }
        let resources: Arc<ServerContext> = Arc::clone(&self.resources);
        let runtime: Arc<dyn ToolRuntime> = resources;
        // A connection already flagged keeps the reason it was flagged for:
        // that flag is a dead token, the stronger state, and a reconnect
        // answers both. A later refresh that proves the token alive may then
        // clear it with the withdrawal unrecorded.
        flag_garmin(&runtime, owner, PERMISSION_WITHDRAWN, attempt_started_at).await;
    }

    /// Re-arm `owner`'s Garmin connection when its flag was the activity
    /// permission the athlete has now granted again ([`PERMISSION_WITHDRAWN`]).
    async fn rearm_if_activities_restored(&self, owner: GarminOwner) {
        match self
            .resources
            .common
            .repos
            .provider_connections
            .mark_active_if_flagged_for(
                owner.user_id,
                owner.tenant_id,
                GARMIN,
                PERMISSION_WITHDRAWN,
            )
            .await
        {
            Ok(true) => info!(
                user_id = %owner.user_id,
                "Garmin permission change: the activity export is granted again; connection re-armed"
            ),
            Ok(false) => {}
            Err(e) => warn!(
                user_id = %owner.user_id,
                error = %e,
                "Garmin permission change: the restored connection could not be re-armed"
            ),
        }
    }

    /// The callback URL, when it points at the Garmin API this server is
    /// configured for — the provider registry's, where every other Garmin
    /// call goes: the owner's bearer token is sent to it, so a URL a push
    /// names on any other origin is refused.
    fn trusted_callback(&self, callback_url: &str) -> AppResult<Url> {
        let garmin = self
            .resources
            .provider_registry()
            .default_config(GARMIN)
            .ok_or_else(|| AppError::internal("Garmin is not registered in this build"))?;
        let base = Url::parse(&garmin.api_base_url)
            .map_err(|e| AppError::internal(format!("Garmin API base URL does not parse: {e}")))?;
        let url = Url::parse(callback_url)
            .map_err(|_| AppError::invalid_input("Garmin activity file URL does not parse"))?;
        if url.origin() != base.origin() {
            return Err(AppError::invalid_input(
                "Garmin activity file URL is not on the Garmin API's origin",
            ));
        }
        Ok(url)
    }
}

#[async_trait]
impl GarminPushHost for ServerHost {
    async fn deregister(&self, owner: GarminOwner, received_at: Timestamp) -> AppResult<()> {
        // Only the Garmin API connection is withdrawn: the athlete removed
        // Dravr's API access in Garmin Connect, which says nothing about the
        // usr/pwd connection the platform's pair-wide disconnect would end too.
        // The grant goes through the withdrawal chokepoint, as a Strava
        // deauthorization and a seat reclaim do (carnet#1494): its rows and
        // what it contributed are deleted, a session beside it keeps serving,
        // and an athlete it served alone is told to sign in again. A push
        // runs again for hours when it fails, so it is held to the grant of
        // when it was received: one the athlete made since stays.
        let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(&self.resources);
        let withdrawal = GrantWithdrawal::new(
            OAuthService::new(
                self.resources.data(),
                Arc::clone(&self.resources.common.config),
            ),
            runtime,
        );
        // The chokepoint emits `provider.disconnected` (provider, user,
        // tenant and the `provider_revoked` reason) when it cleared the
        // grant, and nothing when a repeated deregistration found none, so
        // this path emits no event of its own (carnet#1838).
        withdrawal
            .withdraw(
                owner.user_id,
                GARMIN,
                owner.tenant_id,
                &WithdrawnGrant::HeldAt(received_at),
            )
            .await?;
        info!(
            user_id = %owner.user_id,
            tenant_id = %owner.tenant_id,
            "Garmin deregistered the athlete; any Garmin API connection held when it did, and its data, are deleted"
        );
        Ok(())
    }

    async fn fetch_activity_file(
        &self,
        owner: GarminOwner,
        callback_url: &str,
    ) -> AppResult<ActivityFile> {
        let url = self.trusted_callback(callback_url)?;
        let client_id = self
            .resources
            .common
            .config
            .oauth
            .garmin
            .client_id
            .clone()
            .unwrap_or_default();
        if let Some(budget) = self
            .resources
            .data()
            .provider_registry()
            .request_budget(&client_id, None)
        {
            if let Err(e) = budget.admit(GARMIN_ACTIVITY_FILES).await {
                if e.code == ErrorCode::ExternalRateLimited {
                    let wait = e.retry_after_secs().unwrap_or(60);
                    return Ok(ActivityFile::RateLimited(Duration::from_secs(wait)));
                }
                return Err(e);
            }
        }
        let resources: Arc<ServerContext> = Arc::clone(&self.resources);
        let runtime: Arc<dyn ToolRuntime> = resources;
        let tenant = owner.tenant_id.to_string();
        let attempt_started_at = Timestamp::now();
        // A token path that hands back no token is a grant nothing can renew:
        // flagged, and the error still returned so the batch retries. A
        // failure that is not that verdict (a store hiccup, a refresh that
        // failed without a refusal) flags nothing.
        let Some(token) = AuthService::new(Arc::clone(&runtime))
            .get_valid_token(owner.user_id, GARMIN, Some(&tenant))
            .await
            .map_err(|e| AppError::new(ErrorCode::ExternalAuthFailed, e.to_string()))?
        else {
            flag_garmin(&runtime, owner, GRANT_REFUSED, attempt_started_at).await;
            return Err(AppError::new(
                ErrorCode::ExternalAuthFailed,
                "no Garmin token to fetch the activity file with",
            ));
        };
        let response = api_client()
            .get(url)
            .bearer_auth(token.access_token.expose_secret())
            .send()
            .await
            .map_err(|e| file_error("request failed", e))?;
        match response.status() {
            StatusCode::GONE | StatusCode::NOT_FOUND => Ok(ActivityFile::Gone),
            StatusCode::TOO_MANY_REQUESTS => Ok(ActivityFile::RateLimited(Duration::from_secs(60))),
            status if status.is_success() => Ok(read_capped(response, MAX_UPLOAD_BYTES)
                .await
                .map_err(|e| file_error("body could not be read", e))?
                .map_or(ActivityFile::TooLarge, ActivityFile::Bytes)),
            status => Err(AppError::new(
                ErrorCode::ExternalServiceUnavailable,
                format!("Garmin activity file answered {status}"),
            )),
        }
    }

    async fn landed(&self, owner: GarminOwner, kind: SummaryType, landed: Option<LandedSession>) {
        if kind == SummaryType::UserPermissionsChange {
            self.flag_if_activities_withdrawn(owner).await;
            return;
        }
        if kind == SummaryType::Deregistrations {
            return;
        }
        let tenant = owner.tenant_id.to_string();
        stamp_last_sync(&self.resources, owner.user_id, &tenant, GARMIN).await;
        report_sync(&self.resources, owner.user_id, &tenant, GARMIN, true).await;
        // The push lands a workout through the same sink every live write
        // hands its landing to: recorded before the batch settles, and run
        // as its own delivery (carnet#1352).
        if let Some(session) = landed {
            self.resources
                .mcp
                .session_landed
                .record_landing(owner.user_id, owner.tenant_id, session)
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_file_download_never_names_its_tokened_url() {
        // Port 9 on loopback refuses at once; the error reqwest returns
        // names the URL, token and all, until it is stripped.
        let failure = api_client()
            .get("http://127.0.0.1:9/wellness-api/rest/activityFile?id=1&token=one-shot-secret")
            .send()
            .await
            .expect_err("nothing listens on the discard port");
        assert!(
            failure.to_string().contains("one-shot-secret"),
            "the raw reqwest error names the URL, so the strip below is tested"
        );
        let error = file_error("request failed", failure);
        assert!(
            !error.to_string().contains("one-shot-secret"),
            "the download token never reaches the error"
        );
        assert!(
            !error.to_string().contains("activityFile"),
            "the callback URL never reaches the error"
        );
    }

    #[test]
    fn a_push_task_is_named_for_its_row_and_sequence() {
        let first = push_task_id("row-1", 0);
        assert!(
            first.ends_with("-garmin-push-row-1-e0"),
            "bug: the task is not named for its row and sequence: {first}"
        );
        assert_ne!(
            first,
            push_task_id("row-1", 1),
            "bug: a re-enqueue reuses a name the queue may have spent"
        );
        assert_eq!(
            push_path("row-1"),
            "/internal/garmin/pushes/row-1/run",
            "bug: the task is not delivered to the push route"
        );
    }

    #[test]
    fn the_backoff_doubles_and_the_runs_fit_inside_a_file_urls_day() {
        assert_eq!(
            backoff_ms(1),
            60_000,
            "the second run waits the first backoff"
        );
        assert_eq!(
            backoff_ms(2),
            120_000,
            "each later run waits twice the last"
        );
        assert_eq!(
            backoff_ms(3),
            240_000,
            "each later run waits twice the last"
        );
        let total: i64 = (1..MAX_ATTEMPTS).map(backoff_ms).sum();
        assert!(
            total < duration_ms(Duration::from_hours(24)),
            "every retry lands inside the 24 hours a callback URL lives"
        );
        assert!(
            total < duration_ms(KEPT_FILE_RETENTION),
            "a kept file outlives every retry of its batch"
        );
    }
}
