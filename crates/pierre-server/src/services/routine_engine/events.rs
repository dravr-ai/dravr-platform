// ABOUTME: A landing on the engine: the routines an activity fires, then the built-in reaction to the workout
// ABOUTME: Nothing is queued for an event: a gate that catches a firing skips it, and each fires once per activity

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Routines an activity fires (carnet#1795, carnet#1793).
//!
//! A live write that lands a workout reaches [`RoutineEngine::activity_landed`]
//! through the server's landing sink. One landing runs, in this order:
//!
//! 1. **The landing itself.** The athlete's first data is the first-sync
//!    post's moment, and a workout older than
//!    [`LANDED_FRESH_FOR`] is a reconnect catching up: neither fires
//!    anything. Nor does a landing for an account that is not active.
//! 2. **The routines the athlete built** to run after an activity, oldest
//!    first, each whose filter lets the workout through. Each claims the
//!    activity first, so it runs once however often the activity lands.
//!    Quiet hours and a conversation the athlete is in then skip one, and so
//!    does the daily cap, each releasing the claim; past them it runs its
//!    instruction read-only. A post it stores replaces the per-session
//!    digest as the reaction's does, under the same `activity_landed.digest`
//!    setting.
//! 3. **The built-in reaction.** It stands down when one of those routines
//!    posted for this activity: what the athlete asked for replaces the
//!    generic reaction. It stands down too when one of them had already
//!    claimed this activity: the landing came twice, and the first one
//!    decided the reaction. A routine that was held, withheld or had nothing
//!    to report leaves the reaction to run under its own rules: no coach thread
//!    sends the landing to the digest, a cadence of `off` holds it, quiet
//!    hours and a conversation skip it, and the daily cap does not apply.
//!
//! Nothing here defers. A scheduled firing has a slot to wait inside; a
//! landing is its own moment, so no wake is ever queued for one, and the
//! 00:00–05:00 rule, which exists to avoid waking a sleeping server, does not
//! apply: the server is already up.
//!
//! Each firing that reached an outcome is reported and recorded as a
//! scheduled one is (`routine.fired`, `routine.held`, `routine.empty`, a run
//! whose slot is the landing's instant), so the Routines list can say when a
//! routine last ran.

use std::sync::Arc;

use dravr_tronc::dates::{Timestamp, Zone};
use pierre_config::activity_landed::LandingDigest;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ActivityFilter, LeftOut, Routine, RoutineKind, RoutineScope, RoutineState, RoutineTrigger,
    RunOutcome, TenantId, TriggerKind,
};
use pierre_database::repositories::{NewBuiltinRoutine, NewRoutineRun, NextFiring};
use pierre_services::live_activities::LandedSession;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::report::{
    record_run, report_empty, report_fired, report_held, report_skipped, SkipCause,
};
use super::{HoldReason, RoutineEngine, WakeOutcome};
use crate::mcp::resources::ServerContext;
use crate::services::activity_landed_post::{
    active_zone, cadence_is_off, landing_digest, run_landing, Landed, LandingGround, SkipReason,
    LANDED_FRESH_FOR,
};
use crate::services::check_in_post::RoutinePoster;
use crate::services::custom_routine::{run_custom_routine, CustomRun, LandedFiring};
use crate::services::post_delivery::PostAthlete;
use crate::services::routine_change_offer::{self, ChangeOffer};
use crate::services::routine_claim::{ClaimRefusal, RoutineClaim};
use crate::services::routine_gates::{gate, Gate, Recipient};

/// What one landing came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingReport {
    /// What the built-in reaction did.
    pub reaction: Landed,
    /// Each routine the athlete built that the activity fired, oldest first,
    /// and what its firing did.
    pub routines: Vec<(Uuid, WakeOutcome)>,
    /// The digest mode resolved for the athlete when one of those routines
    /// stored a post for this activity; `None` when none did.
    pub routine_post: Option<LandingDigest>,
}

impl LandingReport {
    /// A landing nothing fired for: the reaction was skipped for `reason`.
    const fn skipped(reason: SkipReason) -> Self {
        Self {
            reaction: Landed::Skipped(reason),
            routines: Vec::new(),
            routine_post: None,
        }
    }

    /// Whether the per-session digest still goes after this landing: always,
    /// unless a stored post replaced it.
    ///
    /// The reaction's post and the post of a routine the athlete built
    /// replace it alike, under `activity_landed.digest`; a routine that was
    /// held, silent or withheld replaces nothing.
    #[must_use]
    pub fn sends_digest(&self) -> bool {
        self.reaction.sends_digest() && self.routine_post != Some(LandingDigest::ReplaceDigest)
    }
}

/// What the routines an athlete built did at one landing.
#[derive(Default)]
struct Built {
    /// Each routine the activity fired, oldest first, and what it did.
    outcomes: Vec<(Uuid, WakeOutcome)>,
    /// One of them posted for this activity, or had already claimed it at an
    /// earlier landing of the same activity: the reaction stands down.
    replaces_reaction: bool,
}

/// One landing, as everything it fires reads it.
struct Landing<'a> {
    resources: &'a ServerContext,
    session: &'a LandedSession,
    /// The athlete's own clock.
    zone: &'a Zone,
    now: Timestamp,
}

impl RoutineEngine {
    /// Run `session`'s landing on the server's in-flight turn tracker, so a
    /// shutdown drain awaits its posts and a panic in one is logged.
    pub(crate) async fn activity_landed(
        self: &Arc<Self>,
        athlete: PostAthlete,
        session: LandedSession,
    ) -> LandingReport {
        let Some(resources) = self.ctx.upgrade() else {
            return LandingReport::skipped(SkipReason::ShuttingDown);
        };
        let tracker = resources.common.turns.tracker();
        drop(resources);
        let engine = Arc::clone(self);
        let handle = tracker.spawn(async move {
            engine
                .land(
                    athlete.user_id,
                    athlete.tenant_id,
                    session,
                    Timestamp::now(),
                )
                .await
        });
        match handle.await {
            Ok(report) => report,
            Err(e) => {
                error!(error = %e, "Landing: the tracked landing did not finish");
                LandingReport::skipped(SkipReason::NothingAttempted)
            }
        }
    }

    /// Run one landing at `now`: the routines `session` fires for `user_id`,
    /// then the built-in reaction.
    ///
    /// Exposed, beside [`Self::activity_landed`], so integration tests drive
    /// one landing at the instant they choose.
    pub async fn land(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        session: LandedSession,
        now: Timestamp,
    ) -> LandingReport {
        let athlete = PostAthlete { user_id, tenant_id };
        let report = self.fire_landing(athlete, &session, now).await;
        if !report.routines.is_empty() {
            let posted = report
                .routines
                .iter()
                .filter(|(_, outcome)| matches!(outcome, WakeOutcome::Posted(_)))
                .count();
            info!(
                user_id = %athlete.user_id,
                provider = %session.provider,
                activity_id = %session.activity_id,
                fired = report.routines.len(),
                posted,
                "Landing: the athlete's own routines ran for this activity"
            );
        }
        match report.reaction {
            Landed::Skipped(reason) => info!(
                user_id = %athlete.user_id,
                provider = %session.provider,
                activity_id = %session.activity_id,
                reason = reason.as_str(),
                "Landing post skipped"
            ),
            Landed::Digest => info!(
                user_id = %athlete.user_id,
                "Landing post: no coach thread; the landing goes to the digest"
            ),
            Landed::Posted(..) | Landed::Withheld => {}
        }
        report
    }

    async fn fire_landing(
        &self,
        athlete: PostAthlete,
        session: &LandedSession,
        now: Timestamp,
    ) -> LandingReport {
        let Some(resources) = self.ctx.upgrade() else {
            return LandingReport::skipped(SkipReason::ShuttingDown);
        };
        if session.first_in_store {
            return LandingReport::skipped(SkipReason::FirstData);
        }
        if now - session.start > LANDED_FRESH_FOR {
            return LandingReport::skipped(SkipReason::Stale);
        }
        let Some(zone) = active_zone(&resources, athlete).await else {
            return LandingReport::skipped(SkipReason::Inactive);
        };
        let landing = Landing {
            resources: &resources,
            session,
            zone: &zone,
            now,
        };
        let ground = LandingGround::read(&resources, athlete, now).await;
        let built = self.fire_built_routines(&landing, athlete, &ground).await;
        let reaction = self
            .react(&landing, athlete, ground, built.replaces_reaction)
            .await;
        let posted = built
            .outcomes
            .iter()
            .any(|(_, outcome)| matches!(outcome, WakeOutcome::Posted(_)));
        let routine_post = if posted {
            Some(landing_digest(&resources, athlete).await)
        } else {
            None
        };
        LandingReport {
            reaction,
            routines: built.outcomes,
            routine_post,
        }
    }

    /// Fire each routine `athlete` built that the landing's activity passes,
    /// oldest first.
    ///
    /// They live in the athlete's home tenant, whatever tenant the activity
    /// landed in. Unreadable routines (logged) fire nothing: the reaction
    /// still runs.
    async fn fire_built_routines(
        &self,
        landing: &Landing<'_>,
        athlete: PostAthlete,
        ground: &LandingGround,
    ) -> Built {
        let repos = &landing.resources.common.repos;
        let home = match repos.tenants.first_for_user(athlete.user_id).await {
            Ok(home) => home.unwrap_or(athlete.tenant_id),
            Err(e) => {
                warn!(error = %e, "Landing: the athlete's home tenant is unreadable; no routine fired");
                return Built::default();
            }
        };
        let routines = match repos.routines.event_routines(home, athlete.user_id).await {
            Ok(routines) => routines,
            Err(e) => {
                warn!(error = %e, "Landing: the athlete's event routines are unreadable; none fired");
                return Built::default();
            }
        };
        let session = landing.session;
        let fires = |routine: &&Routine| {
            routine.kind == RoutineKind::Custom
                && routine
                    .trigger
                    .and_then(RoutineTrigger::filter)
                    .is_some_and(|filter| filter.matches(&session.sport, session.moving))
        };
        let due: Vec<&Routine> = routines.iter().filter(fires).collect();
        if due.is_empty() {
            return Built::default();
        }
        // Where a routine's post would land is read in the tenant it lives in.
        let at_home;
        let ground = if home == athlete.tenant_id {
            ground
        } else {
            let owner = PostAthlete {
                user_id: athlete.user_id,
                tenant_id: home,
            };
            at_home = LandingGround::read(landing.resources, owner, landing.now).await;
            &at_home
        };
        let destinations = ground.destinations();
        let mut built = Built::default();
        for routine in due {
            let (outcome, claimed_before) = self.fire_built(landing, routine, &destinations).await;
            built.replaces_reaction |= claimed_before || matches!(outcome, WakeOutcome::Posted(_));
            built.outcomes.push((routine.id, outcome));
        }
        built
    }

    /// Fire one routine its owner built, for the landing's activity: its
    /// claim on the activity, the gates, then its instruction, its report
    /// and its run.
    ///
    /// Answers what it did, and whether it had already claimed this activity
    /// at an earlier landing.
    async fn fire_built(
        &self,
        landing: &Landing<'_>,
        routine: &Routine,
        destinations: &[&str],
    ) -> (WakeOutcome, bool) {
        let Landing {
            resources,
            session,
            zone,
            now,
        } = *landing;
        // The claim comes before the gates. The same activity can land twice
        // within seconds, on two replicas: by the second landing the routine's
        // own first post may have filled the day's cap, and a gate that held
        // the routine there would hide that it already answered this activity.
        let claim = match RoutineClaim::activity(resources, routine, session, now).await {
            Ok(claim) => claim,
            // It already ran for this activity, or is running for it: the
            // landing came twice. Nothing new happened, so nothing is
            // recorded over that run.
            Err(ClaimRefusal::AlreadyClaimed) => return (WakeOutcome::Skipped, true),
            Err(ClaimRefusal::Failed) => {
                let outcome = held(resources, routine, HoldReason::Unattempted, now).await;
                return (outcome, false);
            }
        };
        let who = Recipient {
            tenant_id: routine.tenant_id,
            user_id: routine.owner_user_id,
            zone,
            destinations,
        };
        let policy = routine.kind.gates(TriggerKind::ActivityLanded);
        // Whatever the policy would do with a scheduled firing, a caught
        // landing is skipped: there is no later moment to fire it at. Its
        // claim is released, so nothing of a held firing is left behind: the
        // reaction runs under its own rules, and the routine is owed again
        // should this activity land once the gate is open.
        match gate(resources, who, policy, now).await {
            Ok(Gate::Open) => {}
            Ok(Gate::Caught { reason, .. }) => {
                claim.release().await;
                return (held(resources, routine, reason, now).await, false);
            }
            Err(e) => {
                claim.release().await;
                warn!(error = %e, routine_id = %routine.id, "Landing: a routine's gates are unreadable; it did not fire");
                return (WakeOutcome::Skipped, false);
            }
        }
        let poster = RoutinePoster {
            post: self.post.as_ref(),
            resolver: self.resolver.as_ref(),
        };
        let fired = LandedFiring { session, claim };
        // Past its gates, its post may end on the offer to change it.
        let offer = Box::pin(routine_change_offer::due(resources, routine, now)).await;
        let closing = offer.as_ref().map(ChangeOffer::card);
        let run =
            run_custom_routine(resources, poster, routine, zone, now, Some(fired), closing).await;
        let stored = matches!(run, CustomRun::Posted(_));
        routine_change_offer::settle(resources, routine, offer, stored, now).await;
        let outcome = match run {
            CustomRun::Posted(surface) => WakeOutcome::Posted(surface),
            CustomRun::Withheld(surface) => WakeOutcome::Withheld(surface),
            CustomRun::Silent => WakeOutcome::Empty,
            // The claim was taken above, so only a scheduled firing answers this.
            CustomRun::AlreadyClaimed => return (WakeOutcome::Skipped, true),
            CustomRun::Unattempted => {
                let outcome = held(resources, routine, HoldReason::Unattempted, now).await;
                return (outcome, false);
            }
            CustomRun::NoData => {
                report_skipped(routine, SkipCause::NoData);
                WakeOutcome::Skipped
            }
            CustomRun::NothingReadable => {
                report_skipped(routine, SkipCause::NothingReadable);
                WakeOutcome::Skipped
            }
        };
        let recorded = match outcome {
            WakeOutcome::Posted(surface) => {
                report_fired(routine, surface, true, 0);
                RunOutcome::Posted
            }
            WakeOutcome::Withheld(surface) => {
                report_fired(routine, surface, false, 0);
                RunOutcome::Withheld
            }
            WakeOutcome::Empty => {
                report_empty(routine);
                RunOutcome::Empty
            }
            _ => RunOutcome::Skipped,
        };
        ran(resources, routine, recorded, now).await;
        (outcome, false)
    }

    /// The built-in reaction to the landing's workout, under its own rules.
    async fn react(
        &self,
        landing: &Landing<'_>,
        athlete: PostAthlete,
        ground: LandingGround,
        superseded: bool,
    ) -> Landed {
        let Landing { resources, now, .. } = *landing;
        let routine = match reaction_routine(resources, athlete, now).await {
            Ok(routine) => routine,
            Err(e) => {
                warn!(error = %e, "Landing post: the reaction's routine is unreadable; nothing posted");
                return Landed::Skipped(SkipReason::NothingAttempted);
            }
        };
        if !ground.has_coach_thread() {
            return Landed::Digest;
        }
        if routine.state == RoutineState::Paused {
            return Landed::Skipped(SkipReason::Paused);
        }
        if superseded {
            return Landed::Skipped(SkipReason::Superseded);
        }
        if cadence_is_off(resources, athlete).await {
            return Landed::Skipped(SkipReason::CadenceOff);
        }
        self.gate_and_react(landing, athlete, ground, &routine)
            .await
    }

    /// Run the reaction's gates and, past them, its turn, reporting and
    /// recording what `routine`, the reaction's own, did.
    async fn gate_and_react(
        &self,
        landing: &Landing<'_>,
        athlete: PostAthlete,
        ground: LandingGround,
        routine: &Routine,
    ) -> Landed {
        let Landing {
            resources,
            session,
            zone,
            now,
        } = *landing;
        let destinations = ground.destinations();
        let who = Recipient {
            tenant_id: athlete.tenant_id,
            user_id: athlete.user_id,
            zone,
            destinations: &destinations,
        };
        let policy = routine.kind.gates(TriggerKind::ActivityLanded);
        match gate(resources, who, policy, now).await {
            Ok(Gate::Open) => {}
            Ok(Gate::Caught { reason, .. }) => {
                held(resources, routine, reason, now).await;
                return Landed::Skipped(SkipReason::caught_by(reason));
            }
            Err(e) => {
                warn!(error = %e, "Landing post: the gates are unreadable; nothing posted");
                return Landed::Skipped(SkipReason::NothingAttempted);
            }
        }
        let poster = RoutinePoster {
            post: self.post.as_ref(),
            resolver: self.resolver.as_ref(),
        };
        let run = run_landing(
            resources,
            poster,
            athlete,
            zone,
            ground.destination,
            session,
            now,
        )
        .await;
        if let Some(surface) = run.surface {
            let grounded = matches!(run.landed, Landed::Posted(..));
            report_fired(routine, surface, grounded, 0);
            let recorded = if grounded {
                RunOutcome::Posted
            } else {
                RunOutcome::Withheld
            };
            ran(resources, routine, recorded, now).await;
        }
        run.landed
    }
}

/// `athlete`'s reaction routine in the tenant the activity landed in, created
/// on their first landing: it applies to athletes who never chose a cadence,
/// so no sweep could know whom to create it for.
async fn reaction_routine(
    resources: &ServerContext,
    athlete: PostAthlete,
    now: Timestamp,
) -> AppResult<Routine> {
    let repo = &resources.common.repos.routines;
    let stored = || {
        repo.builtin_routine(
            athlete.tenant_id,
            athlete.user_id,
            RoutineKind::ActivityLanded,
        )
    };
    if let Some(routine) = stored().await? {
        return Ok(routine);
    }
    let created = repo
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id: athlete.tenant_id,
            owner: athlete.user_id,
            kind: RoutineKind::ActivityLanded,
            scope: RoutineScope::Me,
            trigger: RoutineTrigger::ActivityLanded(ActivityFilter::default()),
            at: now,
        })
        .await?;
    if created {
        info!(user_id = %athlete.user_id, "Routines: an athlete's landing reaction was created");
    }
    stored()
        .await?
        .ok_or_else(|| AppError::internal("the landing reaction's routine was not created"))
}

/// Report and record a firing a gate caught, or that nothing could be
/// attempted for: nothing was posted for this activity.
async fn held(
    resources: &ServerContext,
    routine: &Routine,
    reason: HoldReason,
    now: Timestamp,
) -> WakeOutcome {
    report_held(routine, reason);
    record_run(
        resources,
        &NewRoutineRun {
            routine,
            slot: now,
            ran_at: now,
            outcome: RunOutcome::Held,
            items: &[],
            left_out: LeftOut::default(),
        },
    )
    .await;
    WakeOutcome::Held(reason)
}

/// Record the run of a firing that reached `outcome` at `now`, the landing's
/// instant standing for its slot, and stamp the routine as fired when its
/// turn ran.
///
/// Logged when the stamp fails: the firing itself already happened.
async fn ran(resources: &ServerContext, routine: &Routine, outcome: RunOutcome, now: Timestamp) {
    record_run(
        resources,
        &NewRoutineRun {
            routine,
            slot: now,
            ran_at: now,
            outcome,
            items: &[],
            left_out: LeftOut::default(),
        },
    )
    .await;
    if !matches!(outcome, RunOutcome::Posted | RunOutcome::Withheld) {
        return;
    }
    // A routine an activity fires has no next firing to move: the stamp
    // alone is written, under the guard that it still has none.
    let stamped = resources
        .common
        .repos
        .routines
        .record_routine_fired(
            routine.tenant_id,
            routine.id,
            routine.next_fire,
            now,
            NextFiring::default(),
        )
        .await;
    if let Err(e) = stamped {
        warn!(routine_id = %routine.id, error = %e, "Landing: the routine's last firing was not stamped");
    }
}
