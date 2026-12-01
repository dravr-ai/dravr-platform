// ABOUTME: Commitment sweep — counts due athlete commitments against real activity data and reports the verdict
// ABOUTME: Hourly background tick; labels met/partial/missed, defers on stale data, holds on a closed delivery route
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Commitment sweep
//!
//! The athlete says "three easy runs this week", the agent confirms it through
//! a tool call, and this is the half that checks. Every tick does two passes
//! over [`CommitmentRepository`]:
//!
//! 1. **Sweep** — open commitments whose window has closed. Count the matching
//!    activities the athlete actually recorded, then label the row met, partial
//!    or missed. Partial is a first-class verdict: two of three is the most
//!    common real result and the only one worth a conversation.
//! 2. **Report** — labeled verdicts that have not reached the athlete yet, one
//!    per athlete per day, handed to a [`CommitmentReporter`] that owns the
//!    channel policy.
//!
//! Two guards decide when *not* to speak, because the failure that destroys
//! trust here is telling someone they missed a run they actually did:
//!
//! - **Freshness.** The activity cache is warmed write-through by chat and tool
//!   fetches. An athlete who promised something and then never opened the app
//!   has an empty window that means "we do not know", not "they did nothing".
//!   A shortfall is only labeled once a successful fetch has covered the
//!   window's end — otherwise the row defers, an [`ActivityRefresher`]
//!   fetches the window from the athlete's connected providers inside the
//!   tick, and the next tick reads the warmed cache. The refresh is awaited,
//!   never spawned, so it ends with the tick that asked for it, under that
//!   tick's ledger lease and panic catch: a detached task outliving the tick
//!   is what an instance billed for CPU only while it serves a request
//!   (ADR-037) leaves stalled and loses with the instance. Each refresh is bounded by
//!   [`ActivityRefresher::refresh_timeout`] and the tick by
//!   [`TICK_REFRESH_BUDGET`], so one slow athlete cannot stall the batch. A
//!   row whose data never catches up (a dead provider connection, say)
//!   expires unlabeled after [`SWEEP_STALENESS_SECS`] rather than guessing.
//! - **Cadence.** One verdict per athlete per [`REPORT_CADENCE_SECS`]. A message
//!   for every missed commitment is a reason to mute the agent; the value is in
//!   being noticed, not in being scolded.
//!
//! The sweep never composes athlete-facing prose. It hands the reporter a
//! [`Commitment`] whose numbers came from the evaluator, and the reporter builds
//! the message from counts and the sanitized sport slug. An activity titled with
//! an injection payload can move a number; it can never author a sentence the
//! athlete receives.

use std::env;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::{self, Instant};

use crate::periodic::spawn_periodic;
use crate::provider_notice::under_ai_consent;
use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{Activity, SportType, TenantId};
use pierre_database::repositories::SweptVerdict;
use pierre_database::RepositoryRegistry;
use pierre_memory::commitments::{Commitment, CommitmentOutcome};
use pierre_providers::ai_scope;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use pierre_providers::registry::global_registry;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// Env var controlling how often the sweep scans for due commitments.
pub const COMMITMENT_SWEEP_INTERVAL_ENV_VAR: &str = "PIERRE_COMMITMENT_SWEEP_INTERVAL_SECS";

/// Default scan cadence — hourly. A commitment window is days long, so an
/// hourly tick is timely without being chatty.
const DEFAULT_COMMITMENT_SWEEP_INTERVAL_SECS: u64 = 3600;

/// How many rows each pass processes per tick.
pub const DEFAULT_BATCH_SIZE: i64 = 50;

/// Upper bound on activities pulled for one window. A window is at most 30 days,
/// so this never truncates a real working set.
const ACTIVITY_SCAN_LIMIT: i64 = 200;

/// How long a commitment may keep deferring before it is closed unlabeled.
///
/// The due scan is oldest-first and batch-capped, so without a backstop a row
/// whose data never arrives would head-of-line block every newer commitment.
/// A deferring row asks an [`ActivityRefresher`] to fetch its window on every
/// tick, so reaching this horizon means days of refreshes that produced no
/// fresh data — typically a dead provider connection — and closing out
/// unlabeled is then honest, not impatient.
pub const SWEEP_STALENESS_SECS: i64 = 7 * 24 * 3600;

/// How long one athlete's refresh may run inside a tick unless its
/// [`ActivityRefresher`] says otherwise.
///
/// A refresh walks every provider the athlete has connected, and a session
/// read signs in as the athlete, so a healthy one takes seconds and a stuck
/// one can hang for as long as the provider lets it. Past this the refresh is
/// dropped (its in-flight slot is released with it), the row stays deferred,
/// and the next athlete's turn comes. It sits above the session-read client's
/// own 330 s bound on one list read, so a slow but healthy browser-session
/// read finishes instead of being cut on every tick until its commitment
/// expires unlabeled; [`TICK_REFRESH_BUDGET`] still bounds the tick as a whole.
pub const DEFAULT_REFRESH_TIMEOUT: Duration = Duration::from_secs(360);

/// How much time one tick may spend on refreshes in all.
///
/// The tick holds its ledger lease for 15 minutes (`periodic::TICK_LEASE`),
/// and a batch of [`DEFAULT_BATCH_SIZE`] cold athletes at
/// [`DEFAULT_REFRESH_TIMEOUT`] each would outlast it, letting a second
/// instance start the same tick. Once this is spent, the remaining
/// deferrals defer without a refresh and are refreshed on a later tick: the
/// due scan is oldest-first, so each tick works further down the queue.
pub const TICK_REFRESH_BUDGET: Duration = Duration::from_mins(10);

/// How long a labeled verdict may wait for a delivery route before it is
/// dropped. "You missed two runs" is worth saying on Monday and embarrassing a
/// fortnight later.
pub const REPORT_STALENESS_SECS: i64 = 7 * 24 * 3600;

/// Minimum gap between two commitment verdicts reaching the same athlete.
pub const REPORT_CADENCE_SECS: i64 = 24 * 3600;

/// What a sweep concluded from the counted sessions.
///
/// Pure and total. A zero target cannot reach here through the tool, which
/// clamps to at least one, but if a corrupt row ever carries one it reads as met
/// — telling an athlete they failed a promise that asked for nothing is the one
/// outcome this feature must never produce.
#[must_use]
pub fn commitment_outcome(completed: u32, target: u32) -> CommitmentOutcome {
    if target == 0 || completed >= target {
        CommitmentOutcome::Met
    } else if completed == 0 {
        CommitmentOutcome::Missed
    } else {
        CommitmentOutcome::Partial
    }
}

/// How many workouts `activities` holds, of the sport `want` names when it
/// names one.
///
/// An athlete with two providers connected, or a connection and an imported
/// export, holds the same run cached once per copy; counting rows would report
/// three runs for a week that held two. The copies are merged into one session
/// each by [`merge_duplicates`], the one duplicate-workout merge every reader
/// shares, before the sport is read off the session that stands for them: a
/// copy the athlete relabelled must not count as a second workout of the other
/// sport.
fn count_sessions(activities: Vec<Activity>, want: Option<&SportType>) -> u32 {
    let (sessions, _) = merge_duplicates(activities, &DedupConfig::from_env());
    let counted = sessions
        .iter()
        .filter(|session| want.is_none_or(|sport| session.sport_type() == sport))
        .count();
    u32::try_from(counted).unwrap_or(u32::MAX)
}

/// Whether the activity cache is fresh enough to read a shortfall as real.
///
/// `last_sync` is the most recent successful activity fetch across every
/// provider — the later of the cache's write-through stamp and the
/// fetch-freshness mark, so a fetch that truthfully found nothing counts. A
/// fetch that predates the window's close means the athlete may well have done
/// the work and we simply have not fetched it.
#[must_use]
pub fn data_covers_window(last_sync: Option<Timestamp>, window_end: Timestamp) -> bool {
    last_sync.is_some_and(|synced| synced >= window_end)
}

/// Counted outcome of a single sweep tick — exposed for tests and metrics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepOutcome {
    /// Due commitments examined this tick.
    pub scanned: usize,
    /// Commitments that got a verdict.
    pub labeled: usize,
    /// Commitments left open because the activity data had not caught up.
    pub deferred: usize,
    /// Commitments closed without a verdict, or verdicts dropped as stale.
    pub expired: usize,
    /// Verdicts delivered to an athlete.
    pub reported: usize,
    /// Verdicts held back by the cadence cap or a closed delivery route.
    pub held: usize,
    /// Activity refreshes this tick ran for athletes whose data had not
    /// caught up with a closed window.
    pub refreshes: usize,
    /// Refreshes cut short by their timeout, or not run because the tick's
    /// [`TICK_REFRESH_BUDGET`] was spent. Each row stays deferred.
    pub refreshes_cut: usize,
    /// Per-row failures — each is logged and skipped, never fatal to the tick.
    pub errors: usize,
}

/// Delivers a commitment verdict back to the athlete.
///
/// Implemented in `pierre-server`, where the messaging rail and the push stack
/// both live; this crate cannot reach either. The implementation owns the
/// per-channel policy — Telegram and Slack take an unsolicited message any
/// time, `WhatsApp` and `Messenger` only inside their re-engagement window —
/// composes the message from the commitment's counts, never from stored text.
#[async_trait]
pub trait CommitmentReporter: Send + Sync {
    /// Deliver the verdict. Returns the route label it went out by
    /// (`"telegram"`, `"push"`, ...) or `None` when no route was open, in which
    /// case the sweep holds the verdict and retries on the next tick.
    async fn report(&self, commitment: &Commitment) -> Option<String>;
}

/// Refreshes an athlete's activity data when the sweep finds their cache has
/// not caught up with a closed commitment window.
///
/// Implemented in `pierre-server`, where the provider fetch machinery lives;
/// this crate can read the activity cache but cannot reach a provider. The
/// implementation fetches the window from **every** provider the athlete has
/// connected through the same authenticated path a chat turn uses, runs no
/// second refresh while one runs, and writes through to the cache — the warmed cache
/// (and its fetch-freshness mark) is what lets a later tick label the row
/// instead of deferring it into expiry.
#[async_trait]
pub trait ActivityRefresher: Send + Sync {
    /// Refresh the athlete's activity data covering the window that starts at
    /// `window_start`, returning once the fetch is done. Returns `true` when
    /// this call ran the refresh, `false` when one was already in flight for
    /// the athlete.
    ///
    /// The sweep drops the future at [`Self::refresh_timeout`], so whatever
    /// the refresh holds (its in-flight slot above all) must be released on
    /// drop.
    async fn refresh_window(
        &self,
        user_id: Uuid,
        tenant_id: &TenantId,
        window_start: Timestamp,
    ) -> bool;

    /// The longest one refresh may run inside a tick — the implementation
    /// knows how slow its providers can be.
    fn refresh_timeout(&self) -> Duration {
        DEFAULT_REFRESH_TIMEOUT
    }
}

/// The refresher a tick runs, and when its refresh time is spent.
struct RefreshPass<'tick> {
    refresher: &'tick dyn ActivityRefresher,
    deadline: Instant,
}

impl RefreshPass<'_> {
    /// Refresh the athlete's window inside the tick, bounded by the
    /// refresher's timeout and what is left of the tick's budget.
    async fn run(
        &self,
        commitment: &Commitment,
        user_id: Uuid,
        tenant_id: &TenantId,
        outcome: &mut SweepOutcome,
    ) {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            debug!(commitment_id = %commitment.id, "tick refresh budget spent; refreshing on a later tick");
            outcome.refreshes_cut += 1;
            return;
        }
        let refresh = self
            .refresher
            .refresh_window(user_id, tenant_id, commitment.window_start);
        match time::timeout(self.refresher.refresh_timeout().min(left), refresh).await {
            Ok(true) => outcome.refreshes += 1,
            Ok(false) => {}
            Err(_) => {
                warn!(commitment_id = %commitment.id, "commitment refresh timed out; the row stays deferred");
                outcome.refreshes_cut += 1;
            }
        }
    }
}

/// Run one sweep + report pass.
///
/// `now` is a parameter rather than a `Timestamp::now()` call so a test can place a
/// window in the past without sleeping.
///
/// # Errors
/// Returns an error only when a scan itself fails. Per-row failures increment
/// [`SweepOutcome::errors`] and the pass continues.
pub async fn tick(
    repos: &RepositoryRegistry,
    reporter: Option<&dyn CommitmentReporter>,
    refresher: Option<&dyn ActivityRefresher>,
    now: Timestamp,
    batch_size: i64,
) -> AppResult<SweepOutcome> {
    let mut outcome = SweepOutcome::default();
    let refresh = refresher.map(|refresher| RefreshPass {
        refresher,
        deadline: Instant::now() + TICK_REFRESH_BUDGET,
    });
    sweep_due(repos, refresh.as_ref(), now, batch_size, &mut outcome).await?;
    report_labeled(repos, reporter, now, batch_size, &mut outcome).await?;
    Ok(outcome)
}

/// Pass 1 — count due commitments and record their verdicts.
async fn sweep_due(
    repos: &RepositoryRegistry,
    refresh: Option<&RefreshPass<'_>>,
    now: Timestamp,
    batch_size: i64,
    outcome: &mut SweepOutcome,
) -> AppResult<()> {
    let due = repos
        .commitments
        .due_commitments(now.epoch_seconds(), batch_size)
        .await?;
    outcome.scanned = due.len();

    for commitment in &due {
        let Some((user_id, tenant_id)) = parse_ids(commitment) else {
            close_out(repos, commitment, outcome).await;
            continue;
        };
        // The verdict is derived from the sessions its window holds: it is
        // stamped with what that count read (carnet#769).
        // Under the athlete's AI consents (carnet#726).
        ai_scope::tracking(
            ai_scope::Provenance::new(),
            under_ai_consent(
                repos,
                tenant_id.as_uuid(),
                user_id,
                sweep_one(
                    repos, refresh, commitment, user_id, &tenant_id, now, outcome,
                ),
            ),
        )
        .await;
    }
    Ok(())
}

/// Count the matching sessions inside a commitment's window.
///
/// `None` on a read failure, which the caller treats as "try again next tick"
/// rather than as zero — an unreadable cache is not evidence of anything.
async fn count_matching_sessions(
    repos: &RepositoryRegistry,
    commitment: &Commitment,
    user_id: Uuid,
    tenant_id: &TenantId,
) -> Option<u32> {
    let activities = repos
        .activity_cache
        .get_cached_activities(
            user_id,
            tenant_id,
            None,
            commitment.window_start,
            commitment.window_end,
            ACTIVITY_SCAN_LIMIT,
        )
        .await
        .inspect_err(|e| {
            warn!(commitment_id = %commitment.id, error = %e, "activity read failed; will retry");
        })
        .ok()?;
    // A background sweep has no transport gate, so every session is kept; the
    // filter marks the running derivation when one is first-party-only.
    let activities = ai_scope::filter_activities(global_registry().as_ref(), activities);

    let want = commitment
        .sport
        .as_deref()
        .map(SportType::from_internal_string);
    Some(count_sessions(activities, want.as_ref()))
}

/// What to do with a commitment whose count came in under its target.
enum Shortfall {
    /// The cache has caught up past the window, so the shortfall is real.
    Believable,
    /// The data has not caught up yet — try again next tick.
    Defer,
    /// It never caught up and the row is past the staleness horizon.
    GiveUp,
    /// The freshness read itself failed.
    Unreadable,
}

/// Decide whether an under-target count is evidence or ignorance.
async fn classify_shortfall(
    repos: &RepositoryRegistry,
    commitment: &Commitment,
    user_id: Uuid,
    tenant_id: &TenantId,
    now: Timestamp,
) -> Shortfall {
    let last_sync = match repos
        .activity_cache
        .latest_activity_sync_any(user_id, tenant_id)
        .await
    {
        Ok(sync) => sync,
        Err(e) => {
            warn!(commitment_id = %commitment.id, error = %e, "sync freshness read failed; will retry");
            return Shortfall::Unreadable;
        }
    };
    if data_covers_window(last_sync, commitment.window_end) {
        Shortfall::Believable
    } else if now.epoch_seconds() - commitment.window_end.epoch_seconds() > SWEEP_STALENESS_SECS {
        Shortfall::GiveUp
    } else {
        Shortfall::Defer
    }
}

/// Write the verdict and announce it.
async fn write_verdict(
    repos: &RepositoryRegistry,
    commitment: &Commitment,
    completed: u32,
    now: Timestamp,
    outcome: &mut SweepOutcome,
) {
    let verdict = commitment_outcome(completed, commitment.target_sessions);
    let written = repos
        .commitments
        .record_commitment_verdict(&SweptVerdict {
            tenant_id: &commitment.tenant_id,
            commitment_id: &commitment.id,
            outcome: verdict,
            completed_sessions: completed,
            at: now,
            transport_policy: ai_scope::derived_policy(),
            ai_consent_sources: &ai_scope::derived_consent_sources(),
        })
        .await;

    match written {
        Ok(true) => {
            outcome.labeled += 1;
            info!(
                target: "notify",
                event = "commitment.swept",
                tenant_id = %commitment.tenant_id,
                user_id = %commitment.user_id,
                outcome = verdict.as_str(),
                completed = completed,
                target_sessions = commitment.target_sessions,
                "counted a due athlete commitment"
            );
        }
        // Another tick already claimed the row — the conditional UPDATE is what
        // makes that a no-op instead of a double count.
        Ok(false) => debug!(commitment_id = %commitment.id, "commitment already swept"),
        Err(e) => {
            error!(commitment_id = %commitment.id, error = %e, "failed to record commitment verdict");
            outcome.errors += 1;
        }
    }
}

/// Count one commitment and write its verdict, or leave it open to retry.
async fn sweep_one(
    repos: &RepositoryRegistry,
    refresh: Option<&RefreshPass<'_>>,
    commitment: &Commitment,
    user_id: Uuid,
    tenant_id: &TenantId,
    now: Timestamp,
    outcome: &mut SweepOutcome,
) {
    let Some(completed) = count_matching_sessions(repos, commitment, user_id, tenant_id).await
    else {
        outcome.errors += 1;
        return;
    };

    // A met target needs no freshness guard: the sessions are already here. Only
    // a shortfall has to be distinguished from a cache that has not caught up.
    if completed < commitment.target_sessions {
        match classify_shortfall(repos, commitment, user_id, tenant_id, now).await {
            Shortfall::Believable => {}
            Shortfall::Defer => {
                outcome.deferred += 1;
                // Nothing else warms the cache for an athlete who never opens
                // a chat — fetch the window so the next tick can label
                // instead of deferring into expiry.
                if let Some(refresh) = refresh {
                    refresh.run(commitment, user_id, tenant_id, outcome).await;
                }
                return;
            }
            Shortfall::GiveUp => {
                debug!(commitment_id = %commitment.id, "commitment data never caught up; expiring");
                close_out(repos, commitment, outcome).await;
                return;
            }
            Shortfall::Unreadable => {
                outcome.errors += 1;
                return;
            }
        }
    }

    write_verdict(repos, commitment, completed, now, outcome).await;
}

/// Pass 2 — deliver verdicts that have not reached their athlete yet.
async fn report_labeled(
    repos: &RepositoryRegistry,
    reporter: Option<&dyn CommitmentReporter>,
    now: Timestamp,
    batch_size: i64,
    outcome: &mut SweepOutcome,
) -> AppResult<()> {
    let pending = repos.commitments.unreported_commitments(batch_size).await?;
    if pending.is_empty() {
        return Ok(());
    }

    // Without a reporter installed (a build with no messaging rail) the sweep
    // still labels and still ages verdicts out, so the queue cannot grow without
    // bound while nothing can deliver.
    let Some(reporter) = reporter else {
        for commitment in &pending {
            age_out_or_hold(repos, commitment, now, outcome).await;
        }
        return Ok(());
    };

    // One verdict per athlete per tick as well as per day — two commitments
    // closing the same hour must not arrive as two messages.
    let mut spoken_to: Vec<String> = Vec::new();

    for commitment in &pending {
        if is_verdict_stale(commitment, now) {
            close_out(repos, commitment, outcome).await;
            continue;
        }
        if spoken_to.contains(&commitment.user_id) {
            outcome.held += 1;
            continue;
        }
        if deliver_one(repos, reporter, commitment, now, outcome).await {
            // Recorded the moment the message goes out, not after the mark
            // lands: the athlete has now heard from us whatever the write does
            // next, and a failed mark must not let the next row message them
            // again inside the same tick.
            spoken_to.push(commitment.user_id.clone());
        }
    }
    Ok(())
}

/// Close out a verdict too old to be worth saying, or leave it queued.
async fn age_out_or_hold(
    repos: &RepositoryRegistry,
    commitment: &Commitment,
    now: Timestamp,
    outcome: &mut SweepOutcome,
) {
    if is_verdict_stale(commitment, now) {
        close_out(repos, commitment, outcome).await;
    } else {
        outcome.held += 1;
    }
}

/// Try to deliver one verdict. Returns whether a message actually went out.
async fn deliver_one(
    repos: &RepositoryRegistry,
    reporter: &dyn CommitmentReporter,
    commitment: &Commitment,
    now: Timestamp,
    outcome: &mut SweepOutcome,
) -> bool {
    match cadence_allows(repos, commitment, now).await {
        Ok(true) => {}
        Ok(false) => {
            outcome.held += 1;
            return false;
        }
        Err(e) => {
            warn!(commitment_id = %commitment.id, error = %e, "cadence read failed; holding verdict");
            outcome.errors += 1;
            return false;
        }
    }

    let Some(route) = reporter.report(commitment).await else {
        // No open route today — hold the verdict rather than burning it. The
        // Meta channels both close outside their re-engagement window, and both
        // reopen the moment the athlete speaks again.
        outcome.held += 1;
        return false;
    };

    mark_and_announce(repos, commitment, &route, now, outcome).await;
    true
}

/// Record that the verdict was delivered, and say so on the notify channel.
///
/// Send-then-mark is deliberately at-least-once. Marking first would make a
/// failed send a verdict the athlete never hears and the sweep never retries;
/// this way the rare failed mark costs a repeat rather than a silence.
async fn mark_and_announce(
    repos: &RepositoryRegistry,
    commitment: &Commitment,
    route: &str,
    now: Timestamp,
    outcome: &mut SweepOutcome,
) {
    match repos
        .commitments
        .mark_commitment_reported(&commitment.tenant_id, &commitment.id, now)
        .await
    {
        Ok(true) => {
            outcome.reported += 1;
            info!(
                target: "notify",
                event = "commitment.reported",
                tenant_id = %commitment.tenant_id,
                user_id = %commitment.user_id,
                outcome = commitment.outcome.map_or("unknown", CommitmentOutcome::as_str),
                route = %route,
                "delivered a commitment verdict"
            );
        }
        Ok(false) => debug!(commitment_id = %commitment.id, "commitment verdict already reported"),
        Err(e) => {
            error!(commitment_id = %commitment.id, error = %e, "failed to mark commitment reported");
            outcome.errors += 1;
        }
    }
}

/// Whether this athlete has heard from the sweep too recently to hear again.
async fn cadence_allows(
    repos: &RepositoryRegistry,
    commitment: &Commitment,
    now: Timestamp,
) -> AppResult<bool> {
    let last = repos
        .commitments
        .last_commitment_report(&commitment.tenant_id, &commitment.user_id)
        .await?;
    Ok(last.is_none_or(|at| now.epoch_seconds() - at.epoch_seconds() >= REPORT_CADENCE_SECS))
}

/// Whether a labeled verdict has aged past the point of being worth saying.
fn is_verdict_stale(commitment: &Commitment, now: Timestamp) -> bool {
    commitment
        .swept_at
        .is_some_and(|at| now.epoch_seconds() - at.epoch_seconds() > REPORT_STALENESS_SECS)
}

/// Close a commitment out without a verdict reaching the athlete.
async fn close_out(
    repos: &RepositoryRegistry,
    commitment: &Commitment,
    outcome: &mut SweepOutcome,
) {
    match repos
        .commitments
        .expire_commitment(&commitment.tenant_id, &commitment.id)
        .await
    {
        Ok(_) => outcome.expired += 1,
        Err(e) => {
            error!(commitment_id = %commitment.id, error = %e, "failed to expire commitment");
            outcome.errors += 1;
        }
    }
}

/// Recover the typed ids a data read needs. A row whose ids are not UUIDs can
/// never be swept, so it is closed out rather than retried forever.
fn parse_ids(commitment: &Commitment) -> Option<(Uuid, TenantId)> {
    if let (Ok(user_id), Ok(tenant_id)) = (
        Uuid::parse_str(&commitment.user_id),
        TenantId::parse_str(&commitment.tenant_id),
    ) {
        Some((user_id, tenant_id))
    } else {
        warn!(commitment_id = %commitment.id, "commitment has non-UUID tenant/user; expiring");
        None
    }
}

/// Spawn the background sweep loop.
///
/// Fire-and-forget, like every sibling scheduler: the task owns its own error
/// handling, a panicking tick is caught so the daemon survives it, and the
/// worker ledger decides when the next tick is due, so a restart resumes the
/// cadence instead of restarting it.
pub fn spawn_commitment_sweep(
    repos: Arc<RepositoryRegistry>,
    reporter: Option<Arc<dyn CommitmentReporter>>,
    refresher: Option<Arc<dyn ActivityRefresher>>,
) {
    let interval_secs = env::var(COMMITMENT_SWEEP_INTERVAL_ENV_VAR)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_COMMITMENT_SWEEP_INTERVAL_SECS);

    debug!(interval_secs, "starting commitment sweep");

    let ledger = Arc::clone(&repos.worker_runs);
    spawn_periodic(
        "commitment sweep",
        Duration::from_secs(interval_secs),
        ledger,
        move || {
            let repos = Arc::clone(&repos);
            let reporter = reporter.clone();
            let refresher = refresher.clone();
            async move {
                let outcome = tick(
                    &repos,
                    reporter.as_deref(),
                    refresher.as_deref(),
                    Timestamp::now(),
                    DEFAULT_BATCH_SIZE,
                )
                .await?;
                if outcome.labeled > 0 || outcome.reported > 0 {
                    debug!(
                        scanned = outcome.scanned,
                        labeled = outcome.labeled,
                        deferred = outcome.deferred,
                        expired = outcome.expired,
                        reported = outcome.reported,
                        held = outcome.held,
                        refreshes = outcome.refreshes,
                        refreshes_cut = outcome.refreshes_cut,
                        errors = outcome.errors,
                        "commitment sweep tick complete"
                    );
                }
                Ok(())
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Elapsed;
    use pierre_core::constants::oauth_providers::{GARMIN, SCIOTTE, STRAVA, STRAVA_ARCHIVE};
    use pierre_core::models::ActivityBuilder;

    use super::*;

    fn morning() -> Timestamp {
        Timestamp::parse_from_rfc3339("2026-08-10T07:00:00Z").unwrap()
    }

    fn row(id: &str, sport: SportType, start: Timestamp, provider: &str, source: &str) -> Activity {
        ActivityBuilder::new(id, "Session", sport, start, 2_700, provider)
            .source(source)
            .distance_meters(10_000.0)
            .build()
    }

    #[test]
    fn distinct_sessions_count_each() {
        let rows = vec![
            row("1", SportType::Run, morning(), STRAVA, STRAVA),
            row(
                "2",
                SportType::Run,
                morning() + Elapsed::days(2),
                STRAVA,
                STRAVA,
            ),
            row(
                "3",
                SportType::Run,
                morning() + Elapsed::days(4),
                STRAVA,
                STRAVA,
            ),
        ];
        assert_eq!(count_sessions(rows, None), 3, "three runs on three days");
        assert_eq!(
            count_sessions(Vec::new(), None),
            0,
            "an empty window counts nothing"
        );
    }

    #[test]
    fn two_providers_recording_one_run_count_once() {
        let rows = vec![
            row("s1", SportType::Run, morning(), STRAVA, STRAVA),
            row(
                "g1",
                SportType::Run,
                morning() + Elapsed::seconds(45),
                GARMIN,
                GARMIN,
            ),
        ];
        assert_eq!(count_sessions(rows, None), 1, "one run, two recordings");
    }

    #[test]
    fn a_double_day_still_counts_twice() {
        let rows = vec![
            row("1", SportType::Run, morning(), STRAVA, STRAVA),
            row(
                "2",
                SportType::Run,
                morning() + Elapsed::hours(11),
                STRAVA,
                STRAVA,
            ),
        ];
        assert_eq!(count_sessions(rows, None), 2, "two runs eleven hours apart");
    }

    /// The ride the usr/pwd capture read date-only (midnight UTC of the
    /// athlete's day) and the export holds at its real evening start, past
    /// midnight UTC, relabelled on Strava since: one workout, of the sport
    /// the export (which stands for it) names.
    #[test]
    fn a_date_only_capture_and_its_export_are_one_session() {
        let day = Timestamp::parse_from_rfc3339("2026-08-10T00:00:00Z").unwrap();
        let rows = vec![
            row("16012345678", SportType::VirtualRide, day, SCIOTTE, STRAVA),
            row(
                "16012345678",
                SportType::Ride,
                day + Elapsed::hours(25) + Elapsed::minutes(30),
                STRAVA_ARCHIVE,
                STRAVA,
            ),
        ];
        assert_eq!(
            count_sessions(rows.clone(), None),
            1,
            "one ride, two copies"
        );
        assert_eq!(
            count_sessions(rows.clone(), Some(&SportType::Ride)),
            1,
            "the export's sport names the ride"
        );
        assert_eq!(
            count_sessions(rows, Some(&SportType::VirtualRide)),
            0,
            "the capture's label is not a second workout"
        );
    }

    #[test]
    fn a_garmin_activity_read_by_the_api_and_the_capture_is_one_session() {
        let rows = vec![
            row("19876543210", SportType::Ride, morning(), GARMIN, GARMIN),
            row("19876543210", SportType::Ride, morning(), SCIOTTE, GARMIN),
        ];
        assert_eq!(
            count_sessions(rows, Some(&SportType::Ride)),
            1,
            "one ride, whatever its copies are labelled"
        );
    }
}
