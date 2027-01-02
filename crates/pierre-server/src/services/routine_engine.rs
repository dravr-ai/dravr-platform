// ABOUTME: The one engine that decides when the platform speaks first: wakes, gates, and fires each routine
// ABOUTME: Silence, quiet hours, mid-conversation deferral and the daily cap live here once; PlatformPost decides how

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The routine engine (ADR-036, carnet#1790).
//!
//! Every post nobody asked for goes through here: the engine decides *when*,
//! and `PlatformPost` keeps deciding *how*. A routine fires on a schedule or
//! when an activity lands: its owner's own, or an athlete's for a routine
//! their coach built about them.
//!
//! ## A scheduled routine
//!
//! Its next firing is queued as a wake ([`crate::services::routine_waker`]);
//! when the wake is delivered the engine runs the gates below, in this order,
//! and only then the routine's action:
//!
//! 1. **The routine itself.** A wake acts only while it still names the
//!    routine's next firing: a schedule changed or paused since it was queued
//!    makes it stale, and a slot from before the recipient moved zones is
//!    rescheduled instead of fired. Past its window
//!    ([`RoutineKind::window`]) the slot is skipped, never sent late.
//! 2. **Silence** (carnet#2020). Once the recipient has written nothing of
//!    their own for [`SILENCE_SLOWS_AFTER`], what the platform starts on its
//!    own goes out only while no unprompted post has reached them since,
//!    until [`SILENCE_PAUSES_AFTER`], and what they
//!    asked for goes on, the first of it preceded by a reminder that it will
//!    pause. Past [`SILENCE_PAUSES_AFTER`] nothing goes out. A firing silence
//!    catches is held, never deferred: the recipient's next turn ends it.
//! 3. **Quiet hours.** The rule that holds a coach push holds a routine: the
//!    firing waits half an hour, for as long as its window lasts.
//! 4. **Not mid-conversation.** When the recipient wrote anything in the last
//!    [`CONVERSATION_QUIET`], on any surface of their own, the firing waits
//!    [`DEFER_STEP`], at most [`MAX_DEFERRALS`] times, and is then dropped as
//!    `routine.held`.
//! 5. **The daily cap.** An athlete receives at most [`ATHLETE_DAILY_CAP`]
//!    unprompted posts a local day, counted across every sender that posts
//!    through `PlatformPost`, except a coach's routine an athlete's activity
//!    fired. Over it, the firing is held.
//!
//! Two kinds read before gates 2 to 5: the unusual-break routine, which has
//! nothing to say most mornings (the `nudge` child module), and the
//! commitment verdict, which has something to say only once a window has
//! closed (the `verdict` child module). The daily cap never holds a verdict.
//!
//! A coaching group's weekly digest (the `group` child module) fires on the
//! group's own clock, not its owner's (the `clock` child module), and passes
//! none of gates 2 to 5: it speaks to a room and to its managers, and its
//! Monday daytime window is what keeps it out of the night.
//!
//! The gates themselves live in [`crate::services::routine_gates`], and what
//! each does to a firing is the kind's policy
//! ([`RoutineKind::gates`]).
//!
//! ## A routine an activity fires
//!
//! The reaction to a landed workout and the routines people build to run
//! after an activity fire at the landing ([`RoutineEngine::land`], in the
//! `events` child module). Nothing is queued for them: a gate that catches
//! one skips it.
//!
//! The channel's own window — `WhatsApp`'s and Messenger's 24 hours — is the
//! last gate, applied where the post is delivered: a closed DM is held and
//! the post lands in the app (`messaging.proactive_held`).
//!
//! A routine's turn may suggest, never act: it runs read-only
//! ([`crate::services::platform_post::PostAccess::SuggestOnly`]).
//!
//! The engine also runs the platform's own scheduled jobs ([`SystemJob`]) on
//! the same waker, so no sender keeps a timer of its own.
//!
//! ## Reconcile
//!
//! A wake Cloud Tasks lost, or one never queued because the API refused it,
//! is queued again by [`RoutineEngine::reconcile`]: at every start and from
//! the 3-hourly capture cron. Wakes are named by what they fire and when, so
//! re-queuing a pending one queues nothing new.

use std::fmt;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use pierre_core::errors::AppResult;
use pierre_core::models::{
    LeftOut, Routine, RoutineKind, RoutineScope, RunOutcome, Schedule, TenantId, TriggerKind,
    WhenCaught,
};
use pierre_database::repositories::{NewRoutineRun, NextFiring};
#[cfg(feature = "client-notifications")]
use pierre_providers::registry::global_registry;
#[cfg(feature = "client-notifications")]
use pierre_services::athlete_notices::ask_unsynced_sessions;
#[cfg(feature = "client-notifications")]
use pierre_services::notification_digest_scheduler;
#[cfg(feature = "client-notifications")]
use pierre_services::own_plan_notice::{settle_own_plan_change, settle_own_plan_changes};
use pierre_services::user_routines::RoutineScheduler;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::{config_adapter_resolver, AdapterResolver};
use crate::services::check_in_post::{run_check_in, CheckInRun, RoutinePoster};
use crate::services::coach_digest::silence::keep_plans_at_default;
use crate::services::coach_routine::run_coach_routine;
use crate::services::cohort_reminder::remind_alpha_cohort;
use crate::services::custom_routine::{run_custom_routine, CustomRun};
use crate::services::morning_brief::{run_morning_brief, BriefRun};
use crate::services::platform_post::{PlatformPost, PostSurface};
use crate::services::post_delivery::PostAthlete;
use crate::services::reply_overage_jobs::{reconcile_extra_replies, ExtrasRuntime};
use crate::services::routine_change_offer::{self, ChangeOffer};
use crate::services::routine_gates::{gate, Gate, Recipient, SilentSince};
use crate::services::routine_waker::{
    CloudTasksWaker, InProcessWaker, RoutineWaker, SystemJob, Wake,
};
use crate::services::silence_reminder;

/// The clock a routine's schedule is read on: its owner's, or its group's.
mod clock;
/// A landing: the routines an activity fires, and the reaction to it.
mod events;
/// A coaching group's weekly digest firing.
#[cfg(feature = "client-groups")]
mod group;
/// The in-process waker's loop.
mod in_process;
/// The unusual-break routine's firing: the reading before the gates.
mod nudge;
/// Queuing every pending wake again.
mod reconcile;
/// The events and the run a firing reports.
mod report;
/// The commitment verdict's firing: the look before the gates.
mod verdict;

use clock::Clock;
pub use events::LandingReport;
pub use in_process::run_in_process_wakes;
pub use reconcile::reschedule_check_in;
use report::{record_run, report_empty, report_fired, report_held, report_skipped, SkipCause};

/// How long after the recipient's last message a routine waits before it
/// speaks: a post never lands in a conversation the recipient is in.
///
/// It is also how recently they must have written for a landing to count as
/// mid-conversation.
pub const CONVERSATION_QUIET: Elapsed = Elapsed::minutes(30);

/// How long a recipient may write nothing of their own before silence slows
/// what reaches them (carnet#2020).
///
/// Until [`SILENCE_PAUSES_AFTER`], the platform's own posts go out only while
/// no unprompted post has reached them since, and the posts they asked for
/// remind them, once, that they will pause.
pub const SILENCE_SLOWS_AFTER: Elapsed = Elapsed::days(7);

/// How long a recipient may write nothing of their own before every
/// unprompted post to them pauses, until their next turn (carnet#2020).
pub const SILENCE_PAUSES_AFTER: Elapsed = Elapsed::days(14);

/// How long a held-back firing waits before it tries again.
pub const DEFER_STEP: Elapsed = Elapsed::minutes(30);

/// How many times a firing waits for a conversation to end before it is
/// dropped as `routine.held`.
pub const MAX_DEFERRALS: u32 = 3;

/// The most unprompted posts an athlete receives in one local day, across
/// every sender that posts through `PlatformPost`. The posts of a coach's
/// routine an athlete's activity fired are not counted.
///
/// Three, so a check-in, a brief and one landing reaction fit a morning: the
/// reaction is exempt from the cap but counts toward it, and at two it crowded
/// out the brief its athlete had set up (carnet#1998).
pub const ATHLETE_DAILY_CAP: u32 = 3;

/// Why a firing was held: nothing was posted for this slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldReason {
    /// The slot's window passed before the firing could go out.
    WindowPassed,
    /// The recipient's quiet hours covered the rest of the window.
    QuietHours,
    /// The recipient was still mid-conversation after every deferral.
    MidConversation,
    /// The recipient already had their daily cap of unprompted posts.
    DailyCap,
    /// The recipient has written nothing for [`SILENCE_SLOWS_AFTER`] and an
    /// unprompted post, of any kind, already reached them in their second
    /// silent week: a post the platform starts on its own waits for them.
    SilentWeek,
    /// The recipient has written nothing for [`SILENCE_PAUSES_AFTER`]:
    /// nothing unprompted reaches them until they write.
    SilentTwoWeeks,
    /// The routine's last three turns were all withheld: it rests a week
    /// after the last of them (carnet#2021).
    Resting,
    /// Nothing could be attempted (no instruction, no thread) inside the window.
    Unattempted,
    /// A detector found something to tell and no sync of the recipient's
    /// data covered their local midnight before the window closed: what it
    /// read may be sessions still to arrive, so it said nothing.
    DataNotFresh,
}

impl HoldReason {
    /// The reason as `routine.held` reports it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WindowPassed => "window_passed",
            Self::QuietHours => "quiet_hours",
            Self::MidConversation => "mid_conversation",
            Self::DailyCap => "daily_cap",
            Self::SilentWeek => "silent_7d",
            Self::SilentTwoWeeks => "silent_14d",
            Self::Resting => "resting",
            Self::Unattempted => "unattempted",
            Self::DataNotFresh => "data_not_fresh",
        }
    }
}

/// What a delivered wake did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeOutcome {
    /// The routine's reply grounded and was stored on that surface.
    Posted(PostSurface),
    /// The routine's turn ran on that surface and its reply was withheld.
    Withheld(PostSurface),
    /// The firing waits until then.
    Deferred(Timestamp),
    /// Nothing was posted for the slot, for that reason.
    Held(HoldReason),
    /// A detector routine found nothing to report, so posted nothing (a
    /// coach's brief with nobody to list, a routine built with the agent
    /// whose condition was not met). It moved on to its next slot.
    Empty,
    /// The routine had nothing to say this slot: no data, its slot already
    /// claimed, an account no longer active. It moved on to its next slot.
    Skipped,
    /// The wake no longer names the routine's next firing; nothing ran.
    Stale,
    /// A system job ran.
    Ran,
}

/// What one reconcile did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconcileOutcome {
    /// Active routines read.
    pub routines: usize,
    /// Wakes queued (routines and system jobs).
    pub queued: usize,
    /// Routines or wakes that failed; logged, and retried on the next reconcile.
    pub errors: usize,
}

/// The routine engine.
pub struct RoutineEngine {
    /// Weak handle to the composition root, for the reason
    /// [`crate::services::platform_post::PipelinePlatformPost`] gives.
    ctx: Weak<ServerContext>,
    /// Runs a routine's turn through the chat pipeline. Shared with the
    /// other platform-post senders installed beside the engine.
    post: Arc<dyn PlatformPost>,
    /// Resolves a DM's channel to its adapter and config: the shared
    /// resolver `config_adapter_resolver` hands every DM-delivering sender.
    resolver: Arc<dyn AdapterResolver>,
    /// Queues each next firing. Shared with whoever drains it: Cloud Tasks'
    /// client, or the in-process loop's channel.
    waker: Arc<dyn RoutineWaker>,
}

impl fmt::Debug for RoutineEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoutineEngine")
            .field("ctx", &self.ctx)
            .finish_non_exhaustive()
    }
}

/// The routine a wake fired, and the moment it fired for.
struct Firing<'routine> {
    routine: &'routine Routine,
    /// The zone its schedule is read on: its owner's, or its group's.
    zone: Zone,
    /// The schedule on that zone.
    schedule: Schedule,
    /// How long after its slot the firing may still go out.
    window: Elapsed,
    /// The schedule slot.
    slot: Timestamp,
    /// The firing the wake named: the slot, or a deferral of it.
    fire_at: Timestamp,
}

impl RoutineEngine {
    /// An engine over the composition root, posting through `post`,
    /// delivering DM posts through the adapters `resolver` builds, and
    /// queuing next firings on `waker`.
    #[must_use]
    pub fn new(
        ctx: Weak<ServerContext>,
        post: Arc<dyn PlatformPost>,
        resolver: Arc<dyn AdapterResolver>,
        waker: Arc<dyn RoutineWaker>,
    ) -> Self {
        Self {
            ctx,
            post,
            resolver,
            waker,
        }
    }

    /// The composition root, while it is up.
    #[cfg(feature = "client-chat")]
    pub(crate) fn resources(&self) -> Option<Arc<ServerContext>> {
        self.ctx.upgrade()
    }

    /// What resolves a DM's channel to its adapter.
    #[cfg(feature = "client-chat")]
    pub(crate) fn resolver(&self) -> &dyn AdapterResolver {
        self.resolver.as_ref()
    }

    /// Run the wake at `now`.
    ///
    /// # Errors
    ///
    /// Returns a database error when the routine or its recipient cannot be
    /// read; the delivery answers an error and Cloud Tasks retries it.
    pub async fn handle(&self, wake: Wake, now: Timestamp) -> AppResult<WakeOutcome> {
        let Some(fire_at) = wake.fire_at() else {
            return Ok(WakeOutcome::Stale);
        };
        match wake {
            Wake::Routine {
                tenant_id,
                routine_id,
                ..
            } => {
                self.fire(TenantId::from_uuid(tenant_id), routine_id, fire_at, now)
                    .await
            }
            Wake::OwnPlanQuiet {
                tenant_id,
                athlete_id,
                ..
            } => {
                let athlete = (TenantId::from_uuid(tenant_id), athlete_id);
                // Never before the end of the quiet time, however early the
                // queue delivers.
                self.tell_own_plan_change(athlete, now.max(fire_at)).await
            }
            Wake::System { job, .. } => Ok(self.run_system(job, fire_at, now).await),
        }
    }

    /// Tell the human coaches of `athlete`, under their tenant, what they
    /// changed on their own plan, when it has been left alone long enough.
    async fn tell_own_plan_change(
        &self,
        athlete: (TenantId, Uuid),
        now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        let Some(resources) = self.ctx.upgrade() else {
            return Ok(WakeOutcome::Stale);
        };
        let told = settle_one_plan_change(&resources, athlete, now).await?;
        Ok(if told > 0 {
            WakeOutcome::Ran
        } else {
            WakeOutcome::Stale
        })
    }

    /// Fire `routine_id` for the firing at `fire_at`, at `now`.
    async fn fire(
        &self,
        tenant_id: TenantId,
        routine_id: Uuid,
        fire_at: Timestamp,
        now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        let Some(resources) = self.ctx.upgrade() else {
            return Ok(WakeOutcome::Stale);
        };
        let repos = &resources.common.repos;
        let Some(routine) = repos.routines.routine(tenant_id, routine_id).await? else {
            return Ok(WakeOutcome::Stale);
        };
        let Some(slot) = routine.next_slot else {
            return Ok(WakeOutcome::Stale);
        };
        if routine.next_fire != Some(fire_at) {
            return Ok(WakeOutcome::Stale);
        }
        let Some(clock) = Self::clock_of(&resources, &routine).await? else {
            return Ok(WakeOutcome::Stale);
        };
        if !clock.schedule.holds_slot(&clock.zone, slot) {
            // The recipient, or the group, moved zones since the slot was
            // computed.
            info!(routine_id = %routine.id, "Routine rescheduled: its clock changed");
            self.reconcile_with_fresh_slot(&resources, &routine, now)
                .await?;
            return Ok(WakeOutcome::Stale);
        }
        let Clock {
            zone,
            schedule,
            window,
            live,
        } = clock;
        let firing = Firing {
            routine: &routine,
            zone,
            schedule,
            window,
            slot,
            fire_at,
        };
        if !live {
            self.advance(&resources, &firing, now, false).await?;
            return Ok(WakeOutcome::Skipped);
        }
        if now >= slot + firing.window {
            return self
                .hold(&resources, &firing, now, HoldReason::WindowPassed)
                .await;
        }
        if routine.kind == RoutineKind::BaselineNudge {
            // It reads before the gates: only a morning with something to
            // say waits for a quiet moment.
            // Boxed: the read behind it is as large as a routine's turn.
            return Box::pin(self.fire_nudge(&resources, &firing, now)).await;
        }
        if routine.kind == RoutineKind::CommitmentVerdict {
            // It looks before the gates too: a morning with nothing due
            // sleeps, and only one with something to say waits its turn.
            return Box::pin(self.fire_verdict(&resources, &firing, now)).await;
        }
        let who = Recipient {
            tenant_id: routine.tenant_id,
            user_id: routine.owner_user_id,
            zone: &firing.zone,
            destinations: &[],
        };
        let policy = routine.kind.gates(TriggerKind::Schedule);
        match gate(&resources, &routine, who, policy, now).await? {
            Gate::Open { remind } => {
                if let Some(since) = remind {
                    self.remind_silent(&resources, &routine, since, now).await;
                }
                self.act(&resources, &firing, now).await
            }
            Gate::Caught {
                reason,
                then: WhenCaught::Defer,
            } => self.defer(&resources, &firing, now, reason).await,
            Gate::Caught {
                reason,
                then: WhenCaught::Skip,
            } => self.hold(&resources, &firing, now, reason).await,
        }
    }

    /// Remind `routine`'s recipient, once for the silent spell `since` names,
    /// that what they asked for pauses in a week unless they reply
    /// (carnet#2020). Best-effort: the firing goes on whatever it did.
    async fn remind_silent(
        &self,
        resources: &ServerContext,
        routine: &Routine,
        since: SilentSince,
        now: Timestamp,
    ) {
        let person = PostAthlete {
            user_id: routine.owner_user_id,
            tenant_id: routine.tenant_id,
        };
        silence_reminder::remind(resources, self.resolver.as_ref(), person, since, now).await;
    }

    /// Run the routine's action, record its run, then move it to its next
    /// slot.
    async fn act(
        &self,
        resources: &Arc<ServerContext>,
        firing: &Firing<'_>,
        now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        let routine = firing.routine;
        let mut listed = Vec::new();
        let mut left_out = LeftOut::default();
        // The athletes a roster routine's post was written from.
        let mut covered = 0;
        // Why the slot ran no turn, when there was nothing to work from.
        let mut skipped = None;
        let poster = RoutinePoster {
            post: self.post.as_ref(),
            resolver: self.resolver.as_ref(),
        };
        let outcome = match routine.kind {
            RoutineKind::CheckIn => {
                let athlete = PostAthlete {
                    user_id: routine.owner_user_id,
                    tenant_id: routine.tenant_id,
                };
                let push_until = firing.slot + firing.window;
                match run_check_in(resources, poster, athlete, &firing.zone, now, push_until).await
                {
                    CheckInRun::Posted(surface) => WakeOutcome::Posted(surface),
                    CheckInRun::Withheld(surface) => WakeOutcome::Withheld(surface),
                    CheckInRun::Unattempted => {
                        return self
                            .defer(resources, firing, now, HoldReason::Unattempted)
                            .await;
                    }
                    CheckInRun::NoData => {
                        skipped = Some(SkipCause::NoData);
                        WakeOutcome::Skipped
                    }
                    CheckInRun::NothingNew => {
                        skipped = Some(SkipCause::NothingNew);
                        WakeOutcome::Skipped
                    }
                    CheckInRun::Off
                    | CheckInRun::NotTraining
                    | CheckInRun::Answered
                    | CheckInRun::AlreadyClaimed => WakeOutcome::Skipped,
                }
            }
            RoutineKind::MorningBrief => {
                // Boxed: the roster read behind it would otherwise size every wake's
                // future past what a caller should hold on its stack.
                let brief = Box::pin(run_morning_brief(
                    resources,
                    poster,
                    routine,
                    &firing.zone,
                    now,
                ));
                match brief.await {
                    BriefRun::Posted {
                        surface,
                        items,
                        left_out: counted,
                    } => {
                        listed = items;
                        left_out = counted;
                        WakeOutcome::Posted(surface)
                    }
                    BriefRun::Withheld {
                        surface,
                        left_out: counted,
                    } => {
                        left_out = counted;
                        WakeOutcome::Withheld(surface)
                    }
                    BriefRun::Empty(counted) => {
                        left_out = counted;
                        WakeOutcome::Empty
                    }
                    BriefRun::Unattempted => {
                        return self
                            .defer(resources, firing, now, HoldReason::Unattempted)
                            .await;
                    }
                    BriefRun::NotACoach | BriefRun::AlreadyClaimed => WakeOutcome::Skipped,
                }
            }
            RoutineKind::Custom => {
                let (run, read, counted) =
                    fire_custom(resources, poster, routine, &firing.zone, now).await;
                covered = read;
                left_out = counted;
                match run {
                    CustomRun::Posted(surface) => WakeOutcome::Posted(surface),
                    CustomRun::Withheld(surface) => WakeOutcome::Withheld(surface),
                    CustomRun::Silent => WakeOutcome::Empty,
                    CustomRun::Unattempted => {
                        return self
                            .defer(resources, firing, now, HoldReason::Unattempted)
                            .await;
                    }
                    CustomRun::NoData => {
                        skipped = Some(SkipCause::NoData);
                        WakeOutcome::Skipped
                    }
                    CustomRun::NothingReadable => {
                        skipped = Some(SkipCause::NothingReadable);
                        WakeOutcome::Skipped
                    }
                    CustomRun::AlreadyClaimed => WakeOutcome::Skipped,
                }
            }
            // Templated: it reports and records its own run.
            #[cfg(feature = "client-groups")]
            RoutineKind::GroupDigest => {
                return self.fire_group_digest(resources, firing, now).await
            }
            // A build without groups runs no group routine.
            #[cfg(not(feature = "client-groups"))]
            RoutineKind::GroupDigest => return Ok(WakeOutcome::Stale),
            // The reaction to a landed workout fires at the landing; it has
            // no schedule, so no wake names it. The unusual-break routine
            // and the commitment verdict read before the gates, so their
            // firing never reaches here.
            RoutineKind::ActivityLanded
            | RoutineKind::BaselineNudge
            | RoutineKind::CommitmentVerdict => return Ok(WakeOutcome::Stale),
        };
        let fired = matches!(outcome, WakeOutcome::Posted(_) | WakeOutcome::Withheld(_));
        match outcome {
            WakeOutcome::Posted(surface) | WakeOutcome::Withheld(surface) => {
                let grounded = matches!(outcome, WakeOutcome::Posted(_));
                report_fired(routine, surface, grounded, listed.len().max(covered));
            }
            WakeOutcome::Empty => report_empty(routine),
            _ => {}
        }
        if let Some(cause) = skipped {
            report_skipped(routine, cause);
        }
        let run = match outcome {
            WakeOutcome::Posted(_) => RunOutcome::Posted,
            WakeOutcome::Withheld(_) => RunOutcome::Withheld,
            WakeOutcome::Empty => RunOutcome::Empty,
            _ => RunOutcome::Skipped,
        };
        let ran = NewRoutineRun {
            routine,
            slot: firing.slot,
            ran_at: now,
            outcome: run,
            items: &listed,
            left_out,
        };
        record_run(resources, &ran).await;
        self.advance(resources, firing, now, fired).await?;
        Ok(outcome)
    }

    /// Hold the firing back [`DEFER_STEP`] for `reason`, or drop it as held
    /// when that would leave its window — or, while the recipient is
    /// mid-conversation or their data has not caught up, when it already
    /// waited [`MAX_DEFERRALS`] times.
    async fn defer(
        &self,
        resources: &ServerContext,
        firing: &Firing<'_>,
        now: Timestamp,
        reason: HoldReason,
    ) -> AppResult<WakeOutcome> {
        let routine = firing.routine;
        let counted = matches!(
            reason,
            HoldReason::MidConversation | HoldReason::DataNotFresh
        );
        let deferrals = routine.deferrals + u32::from(counted);
        let until = firing.fire_at.max(now) + DEFER_STEP;
        if (counted && deferrals > MAX_DEFERRALS) || until >= firing.slot + firing.window {
            return self.hold(resources, firing, now, reason).await;
        }
        let next = NextFiring {
            slot: Some(firing.slot),
            fire: Some(until),
            deferrals,
        };
        if resources
            .common
            .repos
            .routines
            .schedule_routine(
                routine.tenant_id,
                routine.id,
                Some(firing.fire_at),
                next,
                now,
            )
            .await?
        {
            info!(
                routine_id = %routine.id,
                kind = routine.kind.as_str(),
                reason = reason.as_str(),
                deferrals,
                "routine deferred"
            );
            self.queue_logged(Wake::routine(
                routine.tenant_id.as_uuid(),
                routine.id,
                until,
            ))
            .await;
        }
        Ok(WakeOutcome::Deferred(until))
    }

    /// Drop the slot as held for `reason` and move to the next one.
    async fn hold(
        &self,
        resources: &ServerContext,
        firing: &Firing<'_>,
        now: Timestamp,
        reason: HoldReason,
    ) -> AppResult<WakeOutcome> {
        report_held(firing.routine, reason);
        let held = NewRoutineRun {
            routine: firing.routine,
            slot: firing.slot,
            ran_at: now,
            outcome: RunOutcome::Held,
            items: &[],
            left_out: LeftOut::default(),
        };
        record_run(resources, &held).await;
        self.advance(resources, firing, now, false).await?;
        Ok(WakeOutcome::Held(reason))
    }

    /// Move the routine to its first slot after this one, recording that it
    /// fired when `fired`, and queue that slot's wake.
    async fn advance(
        &self,
        resources: &ServerContext,
        firing: &Firing<'_>,
        now: Timestamp,
        fired: bool,
    ) -> AppResult<()> {
        self.advance_after(resources, firing, now.max(firing.slot), now, fired)
            .await
    }

    /// Move the routine to its first slot after `after`, at `now`, recording
    /// that it fired when `fired`, and queue that slot's wake.
    async fn advance_after(
        &self,
        resources: &ServerContext,
        firing: &Firing<'_>,
        after: Timestamp,
        now: Timestamp,
        fired: bool,
    ) -> AppResult<()> {
        let routine = firing.routine;
        let slot = firing.schedule.next_after(&firing.zone, after);
        let next = NextFiring {
            slot,
            fire: slot,
            deferrals: 0,
        };
        let repo = &resources.common.repos.routines;
        let expected = Some(firing.fire_at);
        let moved = if fired {
            repo.record_routine_fired(routine.tenant_id, routine.id, expected, now, next)
                .await?
        } else {
            repo.schedule_routine(routine.tenant_id, routine.id, expected, next, now)
                .await?
        };
        if let (true, Some(slot)) = (moved, slot) {
            self.queue_logged(Wake::routine(routine.tenant_id.as_uuid(), routine.id, slot))
                .await;
        }
        Ok(())
    }

    /// Run `job` for its run at `run`, then queue its next run.
    async fn run_system(&self, job: SystemJob, run: Timestamp, now: Timestamp) -> WakeOutcome {
        let Some(resources) = self.ctx.upgrade() else {
            return WakeOutcome::Stale;
        };
        match job {
            SystemJob::PersonaDigest => run_persona_digest(&resources).await,
            SystemJob::SessionSync => run_session_sync(&resources).await,
            SystemJob::OwnPlanChanges => run_own_plan_changes(&resources, now).await,
            SystemJob::CoachDefault => {
                Box::pin(keep_plans_at_default(&resources, now)).await;
            }
            SystemJob::CohortReminder => {
                Box::pin(remind_alpha_cohort(&resources, self.resolver.as_ref(), now)).await;
            }
            SystemJob::ReplyOverage => {
                let runtime = ExtrasRuntime::of(&resources);
                if let Err(e) = Box::pin(reconcile_extra_replies(&runtime)).await {
                    warn!(error = %e, "Routines: the extra replies reconcile failed");
                }
            }
        }
        let next = job.next_after(run.max(now - job.catch_up()));
        self.queue_logged(Wake::system(job, next)).await;
        WakeOutcome::Ran
    }

    /// Queue `wake`, logging a refusal: the next reconcile queues it again.
    async fn queue_logged(&self, wake: Wake) {
        if let Err(e) = self.waker.queue(wake).await {
            warn!(error = %e, task = %wake.task_id(), "Routines: the next wake was not queued; the reconcile retries");
        }
    }
}

/// Fire `routine`, built with the agent, on its schedule: what the firing
/// did, how many athletes its post was written from, and whom it left out.
///
/// A routine about its owner reads their own data; one about an athlete or
/// the roster reads them under their consents. Its post ends on the offer to
/// change it when its recipient left its last posts unanswered
/// ([`routine_change_offer`]).
async fn fire_custom(
    resources: &Arc<ServerContext>,
    poster: RoutinePoster<'_>,
    routine: &Routine,
    zone: &Zone,
    now: Timestamp,
) -> (CustomRun, usize, LeftOut) {
    // Boxed: its reads would otherwise size every wake's future.
    let offer = Box::pin(routine_change_offer::due(resources, routine, now)).await;
    let closing = offer.as_ref().map(ChangeOffer::card);
    let (run, covered, left_out) = if routine.scope == RoutineScope::Me {
        let run = run_custom_routine(resources, poster, routine, zone, now, None, closing).await;
        (run, 0, LeftOut::default())
    } else {
        // Boxed: the roster read behind it is as large as the brief's.
        let coach = Box::pin(run_coach_routine(
            resources, poster, routine, zone, now, closing,
        ))
        .await;
        (coach.run, coach.covered, coach.left_out)
    };
    let stored = matches!(run, CustomRun::Posted(_));
    routine_change_offer::settle(resources, routine, offer, stored, now).await;
    (run, covered, left_out)
}

/// The engine queues the wake of a routine whose owner just created or
/// changed it, so its first firing does not wait for the next reconcile.
#[async_trait]
impl RoutineScheduler for RoutineEngine {
    async fn wake_at(&self, tenant_id: TenantId, routine_id: Uuid, fire: Timestamp) {
        self.queue_logged(Wake::routine(tenant_id.as_uuid(), routine_id, fire))
            .await;
    }

    async fn own_plan_quiet_at(&self, tenant_id: TenantId, athlete: Uuid, quiet_at: Timestamp) {
        self.queue_logged(Wake::own_plan_quiet(tenant_id.as_uuid(), athlete, quiet_at))
            .await;
    }
}

/// Run the persona digest: the notifications an armed persona policy held
/// back, returned on each athlete's cadence. Inert while the policy is in
/// shadow mode — nothing is held, so nothing is returned.
#[cfg(feature = "client-notifications")]
async fn run_persona_digest(resources: &ServerContext) {
    let Some(service) = resources.common.notification_service.as_ref() else {
        debug!("Persona digest: no notification service; nothing to return");
        return;
    };
    if let Err(e) = notification_digest_scheduler::tick(
        &resources.common.repos,
        service,
        &resources.mcp.messaging_strings_registry,
    )
    .await
    {
        warn!(error = %e, "Persona digest: the run failed; the next run returns what this one held");
    }
}

/// Without push notifications compiled in nothing is held, so there is no
/// digest to return.
#[cfg(not(feature = "client-notifications"))]
async fn run_persona_digest(_resources: &ServerContext) {
    debug!("Persona digest: push notifications are not compiled in; nothing to return");
}

/// Tell one athlete's human coaches of their own plan change; how many were
/// told.
#[cfg(feature = "client-notifications")]
async fn settle_one_plan_change(
    resources: &ServerContext,
    athlete: (TenantId, Uuid),
    now: Timestamp,
) -> AppResult<usize> {
    settle_own_plan_change(
        &resources.common.repos,
        resources.common.notification_service.as_ref(),
        athlete,
        now,
    )
    .await
}

/// Without push notifications compiled in there is no coach to tell.
#[cfg(not(feature = "client-notifications"))]
async fn settle_one_plan_change(
    _resources: &ServerContext,
    _athlete: (TenantId, Uuid),
    _now: Timestamp,
) -> AppResult<usize> {
    debug!("Own plan notice: push notifications are not compiled in; no one to tell");
    Ok(0)
}

/// Tell the coaches of every athlete whose own plan change was never told:
/// its wake was lost (carnet#2216). Best-effort.
#[cfg(feature = "client-notifications")]
async fn run_own_plan_changes(resources: &ServerContext, now: Timestamp) {
    let swept = settle_own_plan_changes(
        &resources.common.repos,
        resources.common.notification_service.as_ref(),
        now,
    )
    .await;
    match swept {
        Ok(0) => {}
        Ok(told) => info!(told, "Own plan notice: coaches told by the hourly sweep"),
        Err(e) => {
            warn!(error = %e, "Own plan notice: the sweep failed; the next one tells what this one did not");
        }
    }
}

/// Without push notifications compiled in there is no coach to tell.
#[cfg(not(feature = "client-notifications"))]
async fn run_own_plan_changes(_resources: &ServerContext, _now: Timestamp) {
    debug!("Own plan notice: push notifications are not compiled in; no one to tell");
}

/// Run the evening question: ask each athlete once whose planned session of
/// today left nothing synced by the evening of their own day (carnet#1858).
/// Best-effort: the claim makes a second pass for the same day send nothing.
#[cfg(feature = "client-notifications")]
async fn run_session_sync(resources: &ServerContext) {
    let sweep = ask_unsynced_sessions(
        &resources.common.repos,
        &global_registry(),
        resources.common.notification_service.as_ref(),
        Timestamp::now(),
    )
    .await;
    if sweep.asked > 0 {
        info!(
            candidates = sweep.candidates,
            asked = sweep.asked,
            "Session sync: athletes asked about a session that never synced"
        );
    }
}

/// Without push notifications compiled in there is no question to ask.
#[cfg(not(feature = "client-notifications"))]
async fn run_session_sync(_resources: &ServerContext) {
    debug!("Session sync: push notifications are not compiled in; nothing to ask");
}

/// Build the engine over the composition root and install it on the
/// context's slot, beside the platform post it fires through.
///
/// It is installed on the landing sink every live write reports to as well,
/// so the routines an activity fires and the reaction to a synced workout
/// (carnet#1486) run on it.
///
/// Where turns run on Cloud Tasks, wakes are Cloud Tasks tasks on the same
/// queue; elsewhere the process holds them as timers. Either way the engine
/// reconciles once at start, so whatever a lost wake left unqueued is queued
/// again — on scale-to-zero that is every cold start. A second install is a
/// startup logic bug, logged not fatal.
pub fn install_routine_engine(
    resources: &Arc<ServerContext>,
    post: Arc<dyn PlatformPost>,
) -> Arc<RoutineEngine> {
    let resolver = config_adapter_resolver(
        Arc::clone(&resources.common.repos),
        Arc::clone(&resources.mcp.channel_adapters),
    );
    let (waker, in_process) = resources.common.turn_runner.cloud_tasks().map_or_else(
        || {
            let (local, receiver) = InProcessWaker::channel();
            let waker: Arc<dyn RoutineWaker> = Arc::new(local);
            (waker, Some(receiver))
        },
        |runner| {
            let waker: Arc<dyn RoutineWaker> = Arc::new(CloudTasksWaker::over(Arc::clone(runner)));
            (waker, None)
        },
    );
    let engine = Arc::new(RoutineEngine::new(
        Arc::downgrade(resources),
        post,
        resolver,
        waker,
    ));
    if let Some(receiver) = in_process {
        run_in_process_wakes(Arc::clone(&engine), receiver);
    }
    if resources.mcp.routines.set(Arc::clone(&engine)).is_err() {
        warn!("Routine engine already installed; skipping");
    }
    if !resources.mcp.session_landed.install(Arc::clone(&engine)) {
        warn!("Routine engine already installed on the landing sink; skipping");
    }
    let reconciling = Arc::clone(&engine);
    tokio::spawn(async move {
        if let Err(e) = reconciling.reconcile(Timestamp::now()).await {
            warn!(error = %e, "Routines: the start-up reconcile failed; the cron retries");
        }
    });
    engine
}
