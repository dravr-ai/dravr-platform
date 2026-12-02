// ABOUTME: The clock a routine's schedule is read on: its owner's own, or its coaching group's for a group routine
// ABOUTME: One resolver for the wake and the reconcile, so a slot is computed and checked on the same zone, hour and window

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A routine's clock (ADR-036, carnet#1795).
//!
//! A person's routine fires on its owner's zone, at the hour it stores, and
//! stays open for its kind's window. A coaching group's routine fires on the
//! group's own clock: the zone the group reads its week in, the hour that
//! zone opens its slot at, and the daytime window after it.

use dravr_tronc::dates::civil_clock::resolve_zone;
use dravr_tronc::dates::{Elapsed, Zone};
use pierre_core::errors::AppResult;
use pierre_core::models::{Routine, RoutineScope, Schedule, UserStatus};

use super::RoutineEngine;
use crate::mcp::resources::ServerContext;

/// The clock one routine's schedule is read on.
pub(super) struct Clock {
    /// The zone its slots are computed in.
    pub(super) zone: Zone,
    /// When it fires on that zone.
    pub(super) schedule: Schedule,
    /// How long after its slot a firing may still go out.
    pub(super) window: Elapsed,
    /// Whether the recipient can be spoken to now: an owner whose account
    /// is active. A group that is gone has no clock at all.
    pub(super) live: bool,
}

impl RoutineEngine {
    /// The clock `routine` fires on; `None` for a routine with no schedule
    /// (paused, or fired by an activity) or whose recipient is gone.
    ///
    /// # Errors
    ///
    /// A database error when the owner, or the group and its members, cannot
    /// be read.
    pub(super) async fn clock_of(
        resources: &ServerContext,
        routine: &Routine,
    ) -> AppResult<Option<Clock>> {
        let Some(schedule) = routine.schedule() else {
            return Ok(None);
        };
        if routine.scope == RoutineScope::Group {
            return group_clock(resources, routine, schedule).await;
        }
        let repos = &resources.common.repos;
        let Some(user) = repos.users.get_global(routine.owner_user_id).await? else {
            return Ok(None);
        };
        Ok(Some(Clock {
            zone: resolve_zone(user.timezone.as_deref()),
            schedule,
            window: routine.kind.window(),
            live: user.user_status == UserStatus::Active,
        }))
    }
}

/// The clock of a group's routine: the stored days, at the hour and for the
/// window the group's own zone gives. A suspended owner does not silence a
/// group, so their account is not read.
#[cfg(feature = "client-groups")]
async fn group_clock(
    resources: &ServerContext,
    routine: &Routine,
    stored: Schedule,
) -> AppResult<Option<Clock>> {
    use crate::services::group_digest_routine;

    let Some(clock) = group_digest_routine::group_clock(resources, routine).await? else {
        return Ok(None);
    };
    Ok(
        Schedule::try_new(stored.days(), clock.hour).map(|schedule| Clock {
            zone: clock.zone,
            schedule,
            window: clock.window,
            live: true,
        }),
    )
}

/// A build without groups runs no group routine.
#[cfg(not(feature = "client-groups"))]
async fn group_clock(
    _resources: &ServerContext,
    _routine: &Routine,
    _stored: Schedule,
) -> AppResult<Option<Clock>> {
    Ok(None)
}
