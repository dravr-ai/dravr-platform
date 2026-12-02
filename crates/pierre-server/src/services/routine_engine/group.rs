// ABOUTME: A coaching group's weekly digest firing: the engine opens the Monday slot, the digest writes and sends itself
// ABOUTME: Reports routine.fired when it reached the group's chat or its managers, and moves the routine to next Monday

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The group weekly digest on the engine (carnet#1795, ADR-036).
//!
//! The engine owns only when: the Monday slot on the group's own clock, its
//! daytime window, the reconcile. No gate of the group's owner applies
//! ([`pierre_core::models::RoutineKind::gates`]). What is sent, and to whom,
//! is [`crate::services::group_digest_routine`]'s; the week's claim in the
//! delivery ledger is what makes a wake delivered twice send one digest.
//!
//! A firing that finds its week leased and not closed does not give the
//! week up: the delivery holding it is still reading, or died before it
//! posted anything, so the firing waits for the lease to lapse and sends
//! then, the same Monday while the window is open. A week already closed
//! stays quiet.

use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::AppResult;
use pierre_core::models::{LeftOut, RunOutcome};
use pierre_database::repositories::{NewRoutineRun, NextFiring};
use tracing::info;

use super::report::{record_run, report_fired};
use super::{Firing, HoldReason, RoutineEngine, WakeOutcome};
use crate::mcp::resources::ServerContext;
use crate::services::group_digest_routine::{run_group_digest, GroupDigestRun};
use crate::services::routine_waker::Wake;

/// The least a firing waits before it tries a leased week again.
const LEASE_RETRY_MARGIN: Elapsed = Elapsed::seconds(1);

impl RoutineEngine {
    /// Fire the group digest of `firing`, whose slot is open, at `now`.
    pub(super) async fn fire_group_digest(
        &self,
        resources: &Arc<ServerContext>,
        firing: &Firing<'_>,
        now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        let routine = firing.routine;
        // Boxed: the members' snapshots behind it are as large as a turn.
        let run = Box::pin(run_group_digest(
            resources,
            &self.resolver,
            routine,
            firing.slot,
            now,
        ))
        .await?;
        let (outcome, recorded) = match run {
            GroupDigestRun::Sent(surface) => {
                // Written from the members' week by the platform itself:
                // grounded by construction.
                report_fired(routine, surface, true, 0);
                (WakeOutcome::Posted(surface), RunOutcome::Posted)
            }
            GroupDigestRun::Quiet => (WakeOutcome::Skipped, RunOutcome::Skipped),
            GroupDigestRun::Leased(until) => {
                return self.retry_after_lease(resources, firing, until, now).await
            }
            // Its routine was paused, which unscheduled it.
            GroupDigestRun::Gone => return Ok(WakeOutcome::Stale),
        };
        let ran = NewRoutineRun {
            routine,
            slot: firing.slot,
            ran_at: now,
            outcome: recorded,
            items: &[],
            left_out: LeftOut::default(),
        };
        record_run(resources, &ran).await;
        let fired = recorded == RunOutcome::Posted;
        self.advance(resources, firing, now, fired).await?;
        Ok(outcome)
    }

    /// Fire again at `until`, when the lease another delivery holds on the
    /// week lapses: that delivery is still reading the members' week, or
    /// died before it posted, and the week is then this firing's to send.
    /// A lease that outlasts the Monday window ends the week as any slot
    /// whose window passed.
    async fn retry_after_lease(
        &self,
        resources: &ServerContext,
        firing: &Firing<'_>,
        until: Timestamp,
        now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        let routine = firing.routine;
        // Never the firing's own instant: a wake named for it would be this
        // one again.
        let retry = until.max(now).max(firing.fire_at + LEASE_RETRY_MARGIN);
        if retry >= firing.slot + firing.window {
            return self
                .hold(resources, firing, now, HoldReason::WindowPassed)
                .await;
        }
        let next = NextFiring {
            slot: Some(firing.slot),
            fire: Some(retry),
            deferrals: routine.deferrals,
        };
        let moved = resources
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
            .await?;
        if moved {
            info!(routine_id = %routine.id, "group digest: its week is leased; firing again when the lease lapses");
            self.queue_logged(Wake::routine(
                routine.tenant_id.as_uuid(),
                routine.id,
                retry,
            ))
            .await;
        }
        Ok(WakeOutcome::Deferred(retry))
    }
}
