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

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{LeftOut, RunOutcome};
use pierre_database::repositories::NewRoutineRun;

use super::report::{record_run, report_fired};
use super::{Firing, RoutineEngine, WakeOutcome};
use crate::mcp::resources::ServerContext;

impl RoutineEngine {
    /// Fire the group digest of `firing`, whose slot is open, at `now`.
    #[cfg(feature = "client-groups")]
    pub(super) async fn fire_group_digest(
        &self,
        resources: &Arc<ServerContext>,
        firing: &Firing<'_>,
        now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        use crate::services::group_digest_routine::{run_group_digest, GroupDigestRun};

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

    /// A build without groups runs no group routine: the wake is stale.
    #[cfg(not(feature = "client-groups"))]
    pub(super) async fn fire_group_digest(
        &self,
        _resources: &Arc<ServerContext>,
        _firing: &Firing<'_>,
        _now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        Ok(WakeOutcome::Stale)
    }
}
