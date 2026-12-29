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
//!    sends the landing to the digest, a cadence of `off` holds it, another
//!    unprompted post that already covered the workout skips it
//!    ([`activity_landed_post::covered`]), quiet hours and a conversation skip
//!    it, and the daily cap does not apply.
//!
//! What the athlete's human coaches asked to be told (carnet#1906) is no part
//! of that landing. It is a step of its own
//! ([`RoutineEngine::coaches_landed`]), which the landing's caller runs once
//! the athlete's side is settled: their report is final and their digest is
//! sent. Each routine a coach built about this athlete, or about their
//! roster, to run after an activity fires there. Nothing it does, a failure
//! included, can change the athlete's reaction, their digest or the landing's
//! outcome.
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

use dravr_tronc::dates::civil_clock::resolve_zone;
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_config::activity_landed::LandingDigest;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ActivityFilter, LeftOut, Routine, RoutineKind, RoutineScope, RoutineState, RoutineTrigger,
    RunOutcome, TenantId, TriggerKind,
};
use pierre_core::models::{ReactionChoice, User, UserStatus};
use pierre_database::repositories::{NewBuiltinRoutine, NewRoutineRun, NextFiring, WhoseActivity};
use pierre_services::coach_roster::session_shown_to_coach;
use pierre_services::coach_sharing::sharing_coaches;
use pierre_services::coached_athlete::{reach_athlete, CoachedAthleteAccess};
use pierre_services::live_activities::LandedSession;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use super::report::{
    record_run, report_empty, report_fired, report_held, report_skipped, SkipCause,
};
use super::{HoldReason, RoutineEngine, WakeOutcome};
use crate::mcp::resources::ServerContext;
use crate::services::activity_landed_post::{
    self, active_zone, landing_digest, run_landing, Landed, LandingGround, SkipReason,
    LANDED_FRESH_FOR,
};
use crate::services::check_in_post::RoutinePoster;
use crate::services::coach_routine::{run_coach_landing, CoachLanding};
use crate::services::custom_routine::{run_custom_routine, CustomRun, LandedFiring};
use crate::services::landing_read::{read_session, SessionRead};
use crate::services::lead_offer::offer_when_due;
use crate::services::post_delivery::{Destination, PostAthlete};
use crate::services::routine_change_offer::{self, ChangeOffer};
use crate::services::routine_claim::{ClaimRefusal, RoutineClaim};
use crate::services::routine_gates::{gate, Gate, Recipient, SilentSince};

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

/// Log what one landing did: the athlete's own routines it fired, and why the
/// built-in reaction did not post.
fn log_landing(athlete: PostAthlete, session: &LandedSession, report: &LandingReport) {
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

    /// Run the coaches' step of `session`'s landing on the server's
    /// in-flight turn tracker, so a shutdown drain awaits its posts.
    ///
    /// Called once the athlete's own landing is settled. It answers nothing:
    /// a failure here, a panic in a coach's turn included, is logged and
    /// leaves the athlete's landing as it was reported.
    pub(crate) async fn coaches_landed(
        self: &Arc<Self>,
        athlete: PostAthlete,
        session: LandedSession,
    ) {
        let Some(resources) = self.ctx.upgrade() else {
            return;
        };
        let tracker = resources.common.turns.tracker();
        drop(resources);
        let engine = Arc::clone(self);
        let handle = tracker.spawn(async move {
            engine
                .land_for_coaches(
                    athlete.user_id,
                    athlete.tenant_id,
                    session,
                    Timestamp::now(),
                )
                .await;
        });
        if let Err(e) = handle.await {
            error!(error = %e, "Landing: the coaches' step did not finish; the athlete's landing stands");
        }
    }

    /// Fire, at `now`, what the human coaches of `user_id` built to run
    /// after an activity of theirs, for the landing of `session`.
    ///
    /// The landings that fire nothing for the athlete fire nothing here: their
    /// first data, a workout older than [`LANDED_FRESH_FOR`], an account that
    /// is not active.
    ///
    /// Exposed, beside [`Self::coaches_landed`], so integration tests drive
    /// the step at the instant they choose.
    pub async fn land_for_coaches(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        session: LandedSession,
        now: Timestamp,
    ) {
        let athlete = PostAthlete { user_id, tenant_id };
        let Some(resources) = self.ctx.upgrade() else {
            return;
        };
        if session.first_in_store || now - session.start > LANDED_FRESH_FOR {
            return;
        }
        let Some(zone) = active_zone(&resources, athlete).await else {
            return;
        };
        let landing = Landing {
            resources: &resources,
            session: &session,
            zone: &zone,
            now,
        };
        // Boxed: a coach's firing reads their thread and runs a turn of its
        // own.
        Box::pin(self.fire_coach_routines(&resources, &landing, athlete)).await;
    }

    /// Run one landing at `now`: the routines `session` fires for `user_id`,
    /// then the built-in reaction, then the one-time offer to switch who
    /// leads when it is due ([`offer_when_due`]).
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
        log_landing(athlete, &session, &report);
        self.offer_lead(athlete, &session, now).await;
        report
    }

    /// Offer `athlete` a better lead after a landing, if that is due. An
    /// athlete's first data is the first-sync post's, which offers after
    /// itself.
    async fn offer_lead(&self, athlete: PostAthlete, session: &LandedSession, now: Timestamp) {
        if session.first_in_store {
            return;
        }
        if let Some(resources) = self.ctx.upgrade() {
            Box::pin(offer_when_due(
                &resources,
                self.resolver.as_ref(),
                athlete,
                now,
            ))
            .await;
        }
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
        // An athlete who owes the Terms gets no post (carnet#1081): neither
        // their routines nor the reaction claims or reads anything.
        if ground.destination.withheld() {
            debug!(user_id = %athlete.user_id, "Landing: the athlete owes the Terms; nothing posted");
            return LandingReport::skipped(SkipReason::NothingAttempted);
        }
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
        let own = repos
            .routines
            .event_routines(home, athlete.user_id, WhoseActivity::Own);
        let routines = match own.await {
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
                    .is_some_and(|filter| filter.matches(&session.sport, session.lasted))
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
        match gate(resources, routine, who, policy, now).await {
            Ok(Gate::Open { remind }) => {
                if let Some(since) = remind {
                    self.remind_silent(resources, routine, since, now).await;
                }
            }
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

    /// Fire what each human coach `athlete` shares their training with built
    /// to run after an activity of theirs.
    ///
    /// The coaches are the ones the athlete shares with now, in whichever
    /// tenant their group lives, who still hold coach access
    /// ([`sharing_coaches`]). Each coach's routines are read in the coach's
    /// home tenant, by owner, so no coach's routine is found through another.
    async fn fire_coach_routines(
        &self,
        resources: &Arc<ServerContext>,
        landing: &Landing<'_>,
        athlete: PostAthlete,
    ) {
        let mut seen = Vec::new();
        for sharing in sharing_coaches(&resources.common.repos, athlete.user_id).await {
            // A coach of two of the athlete's groups is one coach.
            if seen.contains(&sharing.coach.id) {
                continue;
            }
            seen.push(sharing.coach.id);
            self.fire_for_coach(resources, landing, athlete, &sharing.coach)
                .await;
        }
    }

    /// Fire `coach`'s routines the landing's activity passes, oldest first.
    ///
    /// Nothing is claimed, recorded or reported until the coach is shown to
    /// reach the athlete now and to be allowed this activity
    /// ([`coach_reads`]). An activity the coach may not see must leave them
    /// nothing: a run stamped with the landing's time would tell them the
    /// athlete just trained.
    async fn fire_for_coach(
        &self,
        resources: &Arc<ServerContext>,
        landing: &Landing<'_>,
        athlete: PostAthlete,
        coach: &User,
    ) {
        if coach.user_status != UserStatus::Active {
            return;
        }
        let repos = &resources.common.repos;
        let routines = match coach_event_routines(resources, coach.id, athlete.user_id).await {
            Ok(routines) => routines,
            Err(e) => {
                warn!(error = %e, "Landing: a coach's event routines are unreadable; none fired");
                return;
            }
        };
        let session = landing.session;
        let due: Vec<&Routine> = routines
            .iter()
            .filter(|routine| fires_about(routine, athlete.user_id, session))
            .collect();
        let Some(first) = due.first() else {
            return;
        };
        // Where the post could land: the coach's thread about the athlete,
        // and the DM a stored reply is also sent on. Nowhere while the coach
        // owes the Terms (carnet#1081): then nothing of the athlete is read.
        let owner = PostAthlete {
            user_id: coach.id,
            tenant_id: first.tenant_id,
        };
        let destination = Destination::resolve(resources, owner, landing.now).await;
        if destination.withheld() {
            debug!(user_id = %coach.id, "Landing: the coach owes the Terms; their routines are withheld");
            return;
        }
        let Some(access) = coach_reads(resources, coach.id, athlete, session).await else {
            return;
        };
        let zone = resolve_zone(coach.timezone.as_deref());
        let thread = repos
            .chat
            .subject_conversation(&coach.id.to_string(), owner.tenant_id, athlete.user_id)
            .await
            .inspect_err(
                |e| warn!(error = %e, "Landing: a coach's thread about the athlete is unreadable"),
            )
            .ok()
            .flatten()
            .map(|thread| thread.id);
        let mut destinations: Vec<&str> = thread.iter().map(String::as_str).collect();
        destinations.extend(destination.dm_conversation_id());
        let about = About {
            access: &access,
            zone: &zone,
            destinations: &destinations,
        };
        for routine in due {
            self.fire_coach(resources, landing, routine, &about).await;
        }
    }

    /// Fire one routine a coach built, for the landing's activity.
    ///
    /// In order: its claim on the activity, the coach's gates, its day about
    /// the athlete `about` names, then its turn, its report and its run.
    ///
    /// The day's cap does not hold it ([`GatePolicy::uncapped`]): it runs
    /// once a day for each athlete instead. The day is claimed after the
    /// gates, so a firing they held does not use it up, and a held firing is
    /// final for that activity. An activity that lands once the routine has
    /// run for the athlete that day fires nothing and records nothing.
    ///
    /// [`GatePolicy::uncapped`]: pierre_core::models::GatePolicy::uncapped
    async fn fire_coach(
        &self,
        resources: &Arc<ServerContext>,
        landing: &Landing<'_>,
        routine: &Routine,
        about: &About<'_>,
    ) {
        let Landing { session, now, .. } = *landing;
        let Some((claim, day, remind)) = coach_claims(resources, landing, routine, about).await
        else {
            return;
        };
        if let Some(since) = remind {
            self.remind_silent(resources, routine, since, now).await;
        }
        let poster = RoutinePoster {
            post: self.post.as_ref(),
            resolver: self.resolver.as_ref(),
        };
        let fired = CoachLanding {
            session,
            access: about.access,
            athlete_zone: landing.zone,
            activity: claim,
            day,
        };
        let offer = Box::pin(routine_change_offer::due(resources, routine, now)).await;
        let closing = offer.as_ref().map(ChangeOffer::card);
        let run =
            run_coach_landing(resources, poster, routine, about.zone, now, fired, closing).await;
        let stored = matches!(run, CustomRun::Posted(_));
        routine_change_offer::settle(resources, routine, offer, stored, now).await;
        match run {
            CustomRun::Posted(surface) => {
                report_fired(routine, surface, true, 0);
                ran(resources, routine, RunOutcome::Posted, now).await;
            }
            CustomRun::Silent => {
                report_empty(routine);
                ran(resources, routine, RunOutcome::Empty, now).await;
            }
            // Nothing could be attempted and its claims were released. The
            // other ends are not a coach firing's: the engine took its
            // claims, and a reply withheld from a coach ends as nothing to
            // report.
            CustomRun::Unattempted
            | CustomRun::AlreadyClaimed
            | CustomRun::Withheld(_)
            | CustomRun::NoData
            | CustomRun::NothingReadable => {
                held(resources, routine, HoldReason::Unattempted, now).await;
            }
        }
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
        let Some(choice) = reaction_choice(resources, athlete).await else {
            return Landed::Skipped(SkipReason::NothingAttempted);
        };
        if choice == ReactionChoice::Off {
            activity_landed_post::report_choice_skipped(athlete, SkipReason::ReactionsOff);
            return Landed::Skipped(SkipReason::ReactionsOff);
        }
        match activity_landed_post::covered(resources, athlete, landing.session, now).await {
            Ok(false) => {}
            Ok(true) => return Landed::Skipped(SkipReason::Covered),
            Err(e) => {
                warn!(error = %e, "Landing post: the athlete's recent posts are unreadable; nothing posted");
                return Landed::Skipped(SkipReason::NothingAttempted);
            }
        }
        // What the light reaction is written from, and whether the workout
        // is a key session (carnet#2022). A workout not stored, or one the
        // athlete's provider terms or AI consents keep from the agent, gets
        // no reaction.
        // Boxed: the read and its scopes would otherwise size every landing's
        // future past what a caller should hold on its stack.
        let Some(read) = Box::pin(read_session(
            resources,
            athlete,
            landing.session,
            landing.zone,
            now,
        ))
        .await
        else {
            return Landed::Skipped(SkipReason::NothingAttempted);
        };
        if choice == ReactionChoice::Key && read.key.is_none() {
            activity_landed_post::report_choice_skipped(athlete, SkipReason::NotKey);
            return Landed::Skipped(SkipReason::NotKey);
        }
        self.gate_and_react(landing, athlete, ground, &routine, &read)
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
        read: &SessionRead,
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
        match gate(resources, routine, who, policy, now).await {
            // The reaction is the platform's own initiative: never owed the
            // reminder.
            Ok(Gate::Open { .. }) => {}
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
            (session, read),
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

/// The athlete a coach's firing is about, and the coach it posts to.
struct About<'a> {
    /// The coach's reach of the athlete, read at this landing.
    access: &'a CoachedAthleteAccess,
    /// The coach's own clock: their quiet hours and their day.
    zone: &'a Zone,
    /// The coach's conversations the post could land in.
    destinations: &'a [&'a str],
}

/// The active routines `coach` holds that an activity of `athlete`'s fires.
///
/// Read in the coach's home tenant: the ones about that athlete and the ones
/// about their roster. None for a coach with no home tenant.
async fn coach_event_routines(
    resources: &ServerContext,
    coach: Uuid,
    athlete: Uuid,
) -> AppResult<Vec<Routine>> {
    let repos = &resources.common.repos;
    let Some(home) = repos.tenants.first_for_user(coach).await? else {
        return Ok(Vec::new());
    };
    repos
        .routines
        .event_routines(home, coach, WhoseActivity::Athlete(athlete))
        .await
}

/// Whether `session`, an activity of `athlete`'s, fires a coach's `routine`.
///
/// It does when the routine is about that athlete or about the roster, and
/// its filter lets the workout through.
fn fires_about(routine: &Routine, athlete: Uuid, session: &LandedSession) -> bool {
    let about_them = match routine.scope {
        RoutineScope::Athlete => routine.subject == Some(athlete),
        RoutineScope::Roster => true,
        RoutineScope::Me | RoutineScope::Group => false,
    };
    about_them
        && routine.kind == RoutineKind::Custom
        && routine
            .trigger
            .and_then(RoutineTrigger::filter)
            .is_some_and(|filter| filter.matches(&session.sport, session.lasted))
}

/// The two claims a coach's firing runs under: on the activity, then on the
/// routine's day about the athlete. `None` when it does not run.
///
/// Between the two the coach's gates are asked. What stops the firing
/// decides what is left: a landing that came twice, or an activity after the
/// routine already ran for the athlete that day, leaves nothing new; a gate
/// that caught it, or a claim that could not be taken, is recorded as held.
/// Whatever stops it, no claim is left on the activity. Past the gates, it
/// also answers the reminder its coach is owed, when they are in their
/// second silent week ([`Gate::Open`]).
async fn coach_claims<'a>(
    resources: &'a ServerContext,
    landing: &Landing<'_>,
    routine: &Routine,
    about: &About<'_>,
) -> Option<(RoutineClaim<'a>, RoutineClaim<'a>, Option<SilentSince>)> {
    let Landing { session, now, .. } = *landing;
    let claim = match RoutineClaim::activity_about(resources, routine, session, now).await {
        Ok(claim) => claim,
        // The landing came twice: the first one answered it.
        Err(ClaimRefusal::AlreadyClaimed) => return None,
        Err(ClaimRefusal::Failed) => {
            held(resources, routine, HoldReason::Unattempted, now).await;
            return None;
        }
    };
    let remind = match coach_gates(resources, routine, about, now).await {
        Ok(remind) => remind,
        Err(stopped) => {
            claim.release().await;
            if let Stopped::Caught(reason) = stopped {
                held(resources, routine, reason, now).await;
            }
            return None;
        }
    };
    let athlete = about.access.athlete_user_id;
    match RoutineClaim::day_about(resources, routine, athlete, about.zone, now).await {
        Ok(day) => Some((claim, day, remind)),
        Err(refusal) => {
            claim.release().await;
            if refusal == ClaimRefusal::Failed {
                held(resources, routine, HoldReason::Unattempted, now).await;
            }
            None
        }
    }
}

/// The athlete's choice of which workouts get a reaction. `None` (logged)
/// when it is unreadable: the post is held, since `off` may be what it says.
async fn reaction_choice(
    resources: &ServerContext,
    athlete: PostAthlete,
) -> Option<ReactionChoice> {
    match resources
        .common
        .repos
        .reaction_preferences
        .get_reactions(athlete.user_id)
        .await
    {
        Ok(choice) => Some(choice),
        Err(e) => {
            warn!(error = %e, "Landing post: the athlete's reactions choice is unreadable; holding the post");
            None
        }
    }
}

/// What stopped a coach's firing at the gates.
enum Stopped {
    /// A gate caught it.
    Caught(HoldReason),
    /// The gates could not be read (logged).
    Unreadable,
}

/// What stops a coach's firing at the gates; `Ok` with the reminder the coach
/// is owed, if any, when they are open.
async fn coach_gates(
    resources: &ServerContext,
    routine: &Routine,
    about: &About<'_>,
    now: Timestamp,
) -> Result<Option<SilentSince>, Stopped> {
    let who = Recipient {
        tenant_id: routine.tenant_id,
        user_id: routine.owner_user_id,
        zone: about.zone,
        destinations: about.destinations,
    };
    let policy = routine.kind.gates(TriggerKind::ActivityLanded).uncapped();
    match gate(resources, routine, who, policy, now).await {
        Ok(Gate::Open { remind }) => Ok(remind),
        Ok(Gate::Caught { reason, .. }) => Err(Stopped::Caught(reason)),
        Err(e) => {
            warn!(error = %e, routine_id = %routine.id, "Landing: a coach routine's gates are unreadable; it did not fire");
            Err(Stopped::Unreadable)
        }
    }
}

/// The coach's reach of `athlete` right now, when they may also be shown the
/// landing's activity; `None` otherwise, whatever the cause.
///
/// The gates are the ones every coach read asks ([`reach_athlete`]: coach
/// access, a live membership, the athlete's sharing, one home tenant), then
/// the one for this activity ([`session_shown_to_coach`]: in the cache, and
/// from no service whose AI use the athlete withheld, relayed or not). A
/// refusal is logged for whoever runs the server and reaches nothing a coach
/// reads: no run, no claim, no event. An unreadable gate refuses.
async fn coach_reads(
    resources: &ServerContext,
    coach: Uuid,
    athlete: PostAthlete,
    session: &LandedSession,
) -> Option<CoachedAthleteAccess> {
    let repos = &resources.common.repos;
    let access = reach_athlete(repos, coach, athlete.user_id)
        .await
        .inspect_err(|e| warn!(error = %e, "Landing: the coach gates are unreadable; a coach's routines fire nothing"))
        .ok()?
        .inspect_err(|refused| debug!(reason = refused.reason(), "Landing: a coach cannot read the athlete now; their routines fire nothing"))
        .ok()?;
    let shown = session_shown_to_coach(
        repos,
        athlete.user_id,
        access.tenant,
        &athlete.tenant_id,
        (&session.provider, &session.activity_id),
    )
    .await
    .inspect_err(|e| warn!(error = %e, "Landing: the landed activity is unreadable; a coach's routines fire nothing"))
    .unwrap_or(false);
    shown.then_some(access)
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
