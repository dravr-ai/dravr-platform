// ABOUTME: One firing of a coach's routine by an athlete's activity: about that athlete, in the coach's thread about them
// ABOUTME: The engine showed the coach may read the activity and took the claims; here the read is recorded and the turn runs

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An athlete's activity fires a coach's routine (carnet#1906).
//!
//! The routine engine decided everything before [`run_coach_landing`] is
//! called: that the coach reaches the athlete now and may be shown this
//! activity, that the routine has not already answered it, that neither
//! quiet hours nor a conversation holds the coach, and that the routine has
//! not run for this athlete today. A firing that fails the first of those
//! leaves nothing behind, so nothing here is reached for an activity the
//! coach may not see.
//!
//! The firing is about the one athlete whose activity landed, for a routine
//! about one athlete and for one about the roster alike. It runs as a
//! scheduled routine about one athlete does: the read goes on the athlete's
//! record first, the turn runs read-only in the coach's thread about them,
//! where every tool reads that athlete under what they share at that moment,
//! and a stored reply is also sent on the coach's open DM.
//!
//! The prompt names the workout by its start on the athlete's clock and by
//! its sport. It carries no id and no service name: the turn finds the
//! workout among what the coach may read of the athlete.

use std::sync::Arc;

use dravr_tronc::dates::civil_clock::LOCAL_MINUTE;
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_chat_pipeline::hooks::ClosingCard;
use pierre_core::models::Routine;
use pierre_services::coached_athlete::CoachedAthleteAccess;
use pierre_services::live_activities::LandedSession;
use tracing::warn;

use super::{as_the_coach_sees, Firing};
use crate::mcp::resources::ServerContext;
use crate::services::check_in_post::RoutinePoster;
use crate::services::custom_routine::{settle, CustomRun};
use crate::services::routine_claim::RoutineClaim;

/// The athlete's activity that fired a coach's routine, the coach's reach of
/// the athlete, and the routine's claims on the firing.
pub(crate) struct CoachLanding<'a> {
    /// The landing.
    pub session: &'a LandedSession,
    /// The coach's reach of the athlete, read at this landing.
    pub access: &'a CoachedAthleteAccess,
    /// The athlete's own clock, which the workout's start is worded on.
    pub athlete_zone: &'a Zone,
    /// The routine's claim on that activity.
    pub activity: RoutineClaim<'a>,
    /// The routine's claim on its day about that athlete.
    pub day: RoutineClaim<'a>,
}

/// The workout that fired a coach's routine, as its prompt names it.
pub(super) struct Workout {
    /// Its start on the athlete's clock, to the minute.
    pub start: String,
    /// Its sport, in the platform's own words.
    pub sport: &'static str,
}

/// Fire `routine` for the athlete's activity `landed` names, at `now` on its
/// owner's clock `zone`.
///
/// The activity's claim is marked posted when the reply was stored. Both
/// claims are released when nothing could be attempted, and the day is kept
/// once a turn ran, whatever it answered.
pub(crate) async fn run_coach_landing<'a>(
    resources: &'a Arc<ServerContext>,
    poster: RoutinePoster<'a>,
    routine: &'a Routine,
    zone: &'a Zone,
    now: Timestamp,
    landed: CoachLanding<'a>,
    closing: Option<&'a ClosingCard>,
) -> CustomRun {
    let Some(custom) = routine.custom.as_ref() else {
        warn!(routine_id = %routine.id, "Coach routine: it carries no instruction; nothing runs it");
        return unattempted(landed).await;
    };
    let firing = Firing {
        resources,
        poster,
        routine,
        custom,
        zone,
        now,
        closing,
    };
    firing.about_landed(landed).await
}

/// End a firing nothing could be attempted for: both claims are released,
/// for a later landing of the activity, or a later activity that day.
async fn unattempted(landed: CoachLanding<'_>) -> CustomRun {
    landed.activity.release().await;
    landed.day.release().await;
    CustomRun::Unattempted
}

impl Firing<'_> {
    /// Fire the routine about the athlete whose activity landed.
    ///
    /// Nothing runs while the coach owes the Terms ([`Firing::destination`]).
    /// The coach's thread about them is found first, since it touches only
    /// what is the coach's. The read then goes on the athlete's record, and
    /// only a read that was recorded is made: so the record is written when
    /// a turn runs and at no other time.
    async fn about_landed(&self, landed: CoachLanding<'_>) -> CustomRun {
        let Some(destination) = self.destination().await else {
            return unattempted(landed).await;
        };
        let access = landed.access;
        let Some(thread) = self.thread_about(access).await else {
            return unattempted(landed).await;
        };
        if !self.record_read(access).await {
            self.leave_thread(access, &thread, false).await;
            return unattempted(landed).await;
        }
        let workout = Workout {
            start: landed
                .athlete_zone
                .format_with(landed.session.start, &LOCAL_MINUTE),
            sport: landed.session.sport.display_name(),
        };
        let outcome = self
            .post_about(access, &thread, destination, Some(&workout))
            .await;
        let stored = outcome.is_some_and(|(_, end)| end.stored());
        self.leave_thread(access, &thread, stored).await;
        if outcome.is_none() {
            landed.day.release().await;
        }
        as_the_coach_sees(settle(landed.activity, outcome, self.now).await)
    }
}
