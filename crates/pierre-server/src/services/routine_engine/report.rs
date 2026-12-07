// ABOUTME: What the engine reports about a firing: routine.fired, routine.empty, routine.held and routine.skipped, and its run
// ABOUTME: One place for the event fields, shared by a delivered wake and a landing

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::models::{Routine, RoutineKind};
use pierre_database::repositories::NewRoutineRun;
use pierre_services::break_nudge_events::{self, QuietMorning};
use tracing::{info, warn};

use super::HoldReason;
use crate::mcp::resources::ServerContext;
use crate::services::platform_post::PostSurface;

/// Report an unusual-break morning that was skipped: nothing to work from,
/// or standing by. Like every event of that routine, it names no person.
pub(super) fn report_nudge_skipped() {
    break_nudge_events::quiet(QuietMorning::Skipped);
}

/// Report a routine whose turn ran: where, whether its reply grounded, and
/// how many athletes it listed (a brief's) or covered (a roster routine's);
/// 0 for any other. No athlete is named.
pub(super) fn report_fired(routine: &Routine, surface: PostSurface, grounded: bool, items: usize) {
    if routine.kind == RoutineKind::BaselineNudge {
        // Its events name no person: the athlete was told only they see it.
        break_nudge_events::told(&surface.destination());
        return;
    }
    info!(
        target: "notify",
        event = "routine.fired",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        kind = routine.kind.as_str(),
        destination = %surface.destination(),
        grounded,
        items,
        scope = routine.scope.as_str(),
        "routine fired"
    );
}

/// Report a detector routine that ran and found nothing to report.
pub(super) fn report_empty(routine: &Routine) {
    if routine.kind == RoutineKind::BaselineNudge {
        break_nudge_events::quiet(QuietMorning::Empty);
        return;
    }
    info!(
        target: "notify",
        event = "routine.empty",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        kind = routine.kind.as_str(),
        scope = routine.scope.as_str(),
        "routine found nothing to report"
    );
}

/// Record a firing's run — what it did and whom it listed — so the Routines
/// screen can say it ran and a later Handled counts as acted on. Logged when
/// it fails: the firing itself already happened.
pub(super) async fn record_run(resources: &ServerContext, run: &NewRoutineRun<'_>) {
    if let Err(e) = resources.common.repos.routine_runs.record_run(run).await {
        warn!(routine_id = %run.routine.id, error = %e, "routine run not recorded");
    }
}

/// Report a slot that posted nothing, and why.
pub(super) fn report_held(routine: &Routine, reason: HoldReason) {
    if routine.kind == RoutineKind::BaselineNudge {
        break_nudge_events::quiet(QuietMorning::Held(reason.as_str()));
        return;
    }
    info!(
        target: "notify",
        event = "routine.held",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        kind = routine.kind.as_str(),
        reason = reason.as_str(),
        scope = routine.scope.as_str(),
        "routine held"
    );
}

/// Why a slot ran no turn: there was nothing to work from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SkipCause {
    /// Its owner has nothing for it to read yet.
    NoData,
    /// It is about its owner's athletes and could read none of them. One
    /// cause for everything on an athlete's side, so the event cannot tell
    /// an athlete who stopped sharing from one who left or has no data.
    NothingReadable,
    /// Nothing it reads arrived since its last post (carnet#2021).
    NothingNew,
}

impl SkipCause {
    /// The cause as `routine.skipped` names it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::NoData => "no_data",
            Self::NothingReadable => "nothing_readable",
            Self::NothingNew => "nothing_new",
        }
    }
}

/// Report a slot that ran no turn because there was nothing to work from.
/// No athlete is named.
pub(super) fn report_skipped(routine: &Routine, cause: SkipCause) {
    if routine.kind == RoutineKind::BaselineNudge {
        report_nudge_skipped();
        return;
    }
    info!(
        target: "notify",
        event = "routine.skipped",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        kind = routine.kind.as_str(),
        reason = cause.as_str(),
        scope = routine.scope.as_str(),
        "routine skipped"
    );
}
