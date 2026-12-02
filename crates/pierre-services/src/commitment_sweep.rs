// ABOUTME: Commitment sweep — counts one athlete's due commitments against real activity data and reports the verdict
// ABOUTME: Run by the routine engine each morning; labels met/partial/missed, waits on stale data, holds on a closed route
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Commitment sweep
//!
//! The athlete says "three easy runs this week", the agent confirms it through
//! a tool call, and this is the half that checks. The routine engine decides
//! when (ADR-036, carnet#1795): an athlete with a commitment still open or
//! labeled has a verdict routine that fires once a day, in the morning of
//! their own zone, and runs one [`athlete_pass`] over
//! [`CommitmentRepository`](pierre_database::repositories::CommitmentRepository).
//! A pass does two things:
//!
//! 1. **Sweep** — the athlete's open commitments whose window has closed.
//!    Count the matching activities they actually recorded, then label the
//!    row met, partial or missed. Partial is a first-class verdict: two of
//!    three is the most common real result and the only one worth a
//!    conversation.
//! 2. **Report** — at most one labeled verdict that has not reached the
//!    athlete yet, handed to a [`CommitmentReporter`] that owns the channel
//!    policy.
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
//!   pass, and the pass answers [`Next::AwaitData`]: the engine tries again
//!   half an hour later, and the next morning after that. The refresh is
//!   awaited, never spawned, so it ends with the request that asked for it:
//!   a detached task outliving it is what an instance billed for CPU only
//!   while it serves a request (ADR-037) leaves stalled and loses with the
//!   instance. Each refresh is bounded by
//!   [`ActivityRefresher::refresh_timeout`] and the pass by
//!   [`PASS_REFRESH_BUDGET`]. A row whose data never catches up (a dead
//!   provider connection, say) expires unlabeled after
//!   [`SWEEP_STALENESS_SECS`] rather than guessing.
//! - **One a day.** One verdict per athlete per local day, kept by the day's
//!   claim ([`VerdictDay`]): the claim a routine's post takes, so a wake
//!   delivered twice sends one message and the verdict counts as one of the
//!   athlete's unprompted posts that day. A message for every missed
//!   commitment is a reason to mute the agent; the value is in being
//!   noticed, not in being scolded.
//!
//! The sweep never composes athlete-facing prose. It hands the reporter a
//! [`Commitment`] whose numbers came from the evaluator, and the reporter builds
//! the message from counts and the sanitized sport slug. An activity titled with
//! an injection payload can move a number; it can never author a sentence the
//! athlete receives. No model turn runs.

use std::time::Duration;

use tokio::time::{self, Instant};

use crate::provider_notice::under_ai_consent;
use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{Activity, PostPurpose, SportType, TenantId};
use pierre_database::repositories::SweptVerdict;
use pierre_database::RepositoryRegistry;
use pierre_memory::commitments::{Commitment, CommitmentOutcome};
use pierre_providers::ai_scope;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use pierre_providers::registry::global_registry;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// How many of one athlete's rows each half of a pass reads. An athlete holds
/// a handful of commitments at most; the bound keeps one corrupt account from
/// sizing a pass.
const ATHLETE_SCAN_LIMIT: i64 = 50;

/// Upper bound on activities pulled for one window. A window is at most 30 days,
/// so this never truncates a real working set.
const ACTIVITY_SCAN_LIMIT: i64 = 200;

/// How long a commitment may keep deferring before it is closed unlabeled.
///
/// Without a backstop a row whose data never arrives would keep its athlete's
/// verdict routine firing for ever. A deferring row asks an
/// [`ActivityRefresher`] to fetch its window on every pass, so reaching this
/// horizon means days of refreshes that produced no fresh data — typically a
/// dead provider connection — and closing out unlabeled is then honest, not
/// impatient.
pub const SWEEP_STALENESS_SECS: i64 = 7 * 24 * 3600;

/// How long one athlete's refresh may run inside a pass unless its
/// [`ActivityRefresher`] says otherwise.
///
/// A refresh walks every provider the athlete has connected, and a session
/// read signs in as the athlete, so a healthy one takes seconds and a stuck
/// one can hang for as long as the provider lets it. Past this the refresh is
/// dropped (its in-flight slot is released with it) and the row stays
/// deferred. It sits above the session-read client's own 330 s bound on one
/// list read, so a slow but healthy browser-session read finishes instead of
/// being cut on every pass until its commitment expires unlabeled;
/// [`PASS_REFRESH_BUDGET`] still bounds the pass as a whole.
pub const DEFAULT_REFRESH_TIMEOUT: Duration = Duration::from_secs(360);

/// How much time one pass may spend on refreshes in all.
///
/// A pass runs inside the request that delivered its routine's wake. One
/// refresh warms every window of the athlete at once, so a second deferring
/// commitment of theirs normally finds a refresh already done; once this is
/// spent, whatever still defers does so without a refresh and is refreshed
/// by the next pass.
pub const PASS_REFRESH_BUDGET: Duration = Duration::from_mins(10);

/// How long a labeled verdict may wait for a delivery route before it is
/// dropped. "You missed two runs" is worth saying on Monday and embarrassing a
/// fortnight later.
pub const REPORT_STALENESS_SECS: i64 = 7 * 24 * 3600;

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

/// Counted outcome of one athlete's pass — exposed for tests and metrics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepOutcome {
    /// Due commitments examined this pass.
    pub scanned: usize,
    /// Commitments that got a verdict.
    pub labeled: usize,
    /// Commitments left open because the activity data had not caught up.
    pub deferred: usize,
    /// Commitments closed without a verdict, or verdicts dropped as stale.
    pub expired: usize,
    /// Verdicts delivered to an athlete.
    pub reported: usize,
    /// Verdicts held back: the day already had its verdict, or no delivery
    /// route was open.
    pub held: usize,
    /// Activity refreshes this pass ran because the athlete's data had not
    /// caught up with a closed window.
    pub refreshes: usize,
    /// Refreshes cut short by their timeout, or not run because the pass's
    /// [`PASS_REFRESH_BUDGET`] was spent. Each row stays deferred.
    pub refreshes_cut: usize,
    /// Per-row failures — each is logged and skipped, never fatal to the pass.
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
    /// case the sweep holds the verdict and a later pass retries.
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
/// (and its fetch-freshness mark) is what lets a later pass label the row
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

    /// The longest one refresh may run inside a pass — the implementation
    /// knows how slow its providers can be.
    fn refresh_timeout(&self) -> Duration {
        DEFAULT_REFRESH_TIMEOUT
    }
}

/// The refresher a pass runs, and when its refresh time is spent.
struct RefreshPass<'pass> {
    refresher: &'pass dyn ActivityRefresher,
    deadline: Instant,
}

impl RefreshPass<'_> {
    /// Refresh the athlete's window inside the pass, bounded by the
    /// refresher's timeout and what is left of the pass's budget.
    async fn run(
        &self,
        commitment: &Commitment,
        user_id: Uuid,
        tenant_id: &TenantId,
        outcome: &mut SweepOutcome,
    ) {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            debug!(commitment_id = %commitment.id, "pass refresh budget spent; refreshing on a later pass");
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

/// The local day one verdict may be delivered in.
#[derive(Debug, Clone, Copy)]
pub struct VerdictDay<'day> {
    /// The athlete's local midnight: a claim taken before it was an earlier
    /// day's.
    pub since: Timestamp,
    /// What the day's claim is filed under: the verdict routine's id.
    pub subject: &'day str,
}

/// What a pass leaves for the engine to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// A verdict went out by this route (`"telegram"`, `"push"`, ...).
    Reported {
        /// The route label the reporter answered.
        route: String,
    },
    /// A due commitment's data has not caught up with its window, and
    /// nothing was said: worth another pass once the refresh has landed.
    AwaitData,
    /// A verdict is ready and no route was open for it.
    AwaitRoute,
    /// Nothing more can be said now. `next_due` is the earliest window end
    /// among the athlete's open commitments; `None` when only verdicts
    /// waiting for another day remain.
    NothingDue {
        /// When the next open commitment's window closes.
        next_due: Option<Timestamp>,
    },
    /// Nothing is left open or labeled for this athlete.
    Done,
}

/// What one athlete's pass did, and what is left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AthletePass {
    /// What was counted, labeled, delivered and held.
    pub outcome: SweepOutcome,
    /// What the engine does with the athlete's routine next.
    pub next: Next,
}

/// Label `user_id`'s due commitments, then deliver at most one verdict under
/// the day's claim.
///
/// `now` is a parameter rather than a `Timestamp::now()` call so a test can
/// place a window in the past without sleeping.
///
/// # Errors
///
/// Returns an error only when a read of the athlete's commitments or the
/// day's claim fails. Per-row failures increment [`SweepOutcome::errors`]
/// and the pass continues.
pub async fn athlete_pass(
    repos: &RepositoryRegistry,
    reporter: Option<&dyn CommitmentReporter>,
    refresher: Option<&dyn ActivityRefresher>,
    tenant_id: TenantId,
    user_id: Uuid,
    day: VerdictDay<'_>,
    now: Timestamp,
) -> AppResult<AthletePass> {
    let mut outcome = SweepOutcome::default();
    let refresh = refresher.map(|refresher| RefreshPass {
        refresher,
        deadline: Instant::now() + PASS_REFRESH_BUDGET,
    });
    let (tenant, user) = (tenant_id.to_string(), user_id.to_string());
    let due = repos
        .commitments
        .due_commitments_of(&tenant, &user, now.epoch_seconds(), ATHLETE_SCAN_LIMIT)
        .await?;
    outcome.scanned = due.len();
    for commitment in &due {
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
                    repos,
                    refresh.as_ref(),
                    commitment,
                    user_id,
                    &tenant_id,
                    now,
                    &mut outcome,
                ),
            ),
        )
        .await;
    }
    let athlete = Athlete { tenant_id, user_id };
    let told = deliver_labeled(repos, reporter, athlete, day, now, &mut outcome).await?;
    let next = match told {
        Told::Reported(route) => Next::Reported { route },
        Told::NoRoute => Next::AwaitRoute,
        Told::Nothing | Told::DayTaken if outcome.deferred > 0 => Next::AwaitData,
        Told::DayTaken => Next::NothingDue { next_due: None },
        Told::Nothing => {
            let left = repos
                .commitments
                .unfinished_commitments(&tenant, &user)
                .await?;
            match left.next_window_end {
                None if !left.labeled => Next::Done,
                next_due => Next::NothingDue { next_due },
            }
        }
    };
    Ok(AthletePass { outcome, next })
}

/// Count the matching sessions inside a commitment's window.
///
/// `None` on a read failure, which the caller treats as "try again on a later pass"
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
    /// The data has not caught up yet — try again on a later pass.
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
        // Another pass already claimed the row — the conditional UPDATE is what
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
                // a chat — fetch the window so the next pass can label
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

/// The athlete one pass is for.
#[derive(Debug, Clone, Copy)]
struct Athlete {
    tenant_id: TenantId,
    user_id: Uuid,
}

/// What the report half of a pass did.
enum Told {
    /// A verdict went out by this route.
    Reported(String),
    /// A verdict is ready and no route was open, or no reporter exists.
    NoRoute,
    /// A verdict is ready and the day already had its one.
    DayTaken,
    /// No verdict is waiting.
    Nothing,
}

/// Deliver the oldest verdict that has not reached the athlete yet, under
/// the day's claim, dropping first those too old to be worth saying.
///
/// One verdict a day: every other one waits for another morning. The claim
/// is taken before the send, marked posted after it, and released when no
/// route was open, so a later pass of the same day may try again.
async fn deliver_labeled(
    repos: &RepositoryRegistry,
    reporter: Option<&dyn CommitmentReporter>,
    athlete: Athlete,
    day: VerdictDay<'_>,
    now: Timestamp,
    outcome: &mut SweepOutcome,
) -> AppResult<Told> {
    let pending = repos
        .commitments
        .unreported_commitments_of(
            &athlete.tenant_id.to_string(),
            &athlete.user_id.to_string(),
            ATHLETE_SCAN_LIMIT,
        )
        .await?;
    let mut waiting = Vec::with_capacity(pending.len());
    for commitment in &pending {
        if is_verdict_stale(commitment, now) {
            close_out(repos, commitment, outcome).await;
        } else {
            waiting.push(commitment);
        }
    }
    let Some(first) = waiting.first() else {
        return Ok(Told::Nothing);
    };
    outcome.held += waiting.len() - 1;
    // Without a reporter (a build with no messaging rail) the pass still
    // labels and still ages verdicts out, so the queue cannot grow without
    // bound while nothing can deliver.
    let Some(reporter) = reporter else {
        outcome.held += 1;
        return Ok(Told::NoRoute);
    };
    let claims = &repos.platform_post_claims;
    let purpose = PostPurpose::Routine.as_str();
    let claimed = claims
        .claim_platform_post_since(
            athlete.tenant_id,
            athlete.user_id,
            purpose,
            day.subject,
            day.since,
            now,
        )
        .await?;
    let Some(lease) = claimed else {
        outcome.held += 1;
        return Ok(Told::DayTaken);
    };
    let Some(route) = reporter.report(first).await else {
        // No open route now — hold the verdict rather than burning it. The
        // Meta channels both close outside their re-engagement window, and
        // both reopen the moment the athlete speaks again.
        outcome.held += 1;
        let released = claims
            .release_platform_post(
                athlete.tenant_id,
                athlete.user_id,
                purpose,
                day.subject,
                &lease,
            )
            .await;
        if let Err(e) = released {
            warn!(commitment_id = %first.id, error = %e, "the day's claim of a verdict nothing delivered was not released");
        }
        return Ok(Told::NoRoute);
    };
    mark_and_announce(repos, first, &route, now, outcome).await;
    // Marked posted: the verdict is one of the athlete's unprompted posts of
    // the day.
    let marked = claims
        .mark_platform_post_posted(
            athlete.tenant_id,
            athlete.user_id,
            purpose,
            day.subject,
            &lease,
            now,
        )
        .await;
    if let Err(e) = marked {
        warn!(commitment_id = %first.id, error = %e, "the day's claim of a delivered verdict was not marked posted");
    }
    Ok(Told::Reported(route))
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

/// Close out the due commitments filed under ids that are not UUIDs.
///
/// Such ids name no athlete a pass can read, so the row can never be counted
/// and is closed rather than left open for ever. How many were closed.
///
/// # Errors
///
/// Returns an error when the due commitments cannot be read.
pub async fn close_unsweepable(
    repos: &RepositoryRegistry,
    tenant: &str,
    user: &str,
    now: Timestamp,
) -> AppResult<usize> {
    let due = repos
        .commitments
        .due_commitments_of(tenant, user, now.epoch_seconds(), ATHLETE_SCAN_LIMIT)
        .await?;
    let mut outcome = SweepOutcome::default();
    for commitment in &due {
        warn!(commitment_id = %commitment.id, "commitment has non-UUID tenant/user; expiring");
        close_out(repos, commitment, &mut outcome).await;
    }
    Ok(outcome.expired)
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
