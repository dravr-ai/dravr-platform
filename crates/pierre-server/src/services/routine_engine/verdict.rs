// ABOUTME: The commitment verdict's firing: a morning with nothing due sleeps without a gate, one with something to say meets them
// ABOUTME: Maps what the athlete's pass left to do onto the engine: posted, a wait for data or a route, a sleep, or a rest

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The commitment verdict on the engine (carnet#1795, ADR-036).
//!
//! The engine owns only when. Like the unusual-break routine, this one looks
//! before the gates: a morning on which no window has closed and no verdict
//! waits has nothing to say, so it must not wait three half hours for a
//! conversation to end, nor be recorded as held.
//!
//! - **Nothing unfinished**: the routine rests, paused, until the athlete
//!   makes another commitment. The pause is refused when one arrived
//!   meanwhile.
//! - **Nothing due yet**: the routine sleeps until the first morning after
//!   the next window closes, so a week-long commitment costs one wake, not
//!   seven.
//! - **Something to count or say**: quiet hours and a conversation the
//!   athlete is in make the firing wait, as for any scheduled routine; the
//!   daily cap never holds it ([`RoutineKind::gates`]). Then one pass of the
//!   sweep runs ([`run_commitment_verdict`]):
//!   - a verdict went out: `routine.fired`; the next morning is the next
//!     verdict's, or the routine rests at once when nothing is left;
//!   - the athlete's data has not caught up with a closed window: the firing
//!     waits [`super::DEFER_STEP`] for the refresh the pass ran, at most
//!     [`super::MAX_DEFERRALS`] times, then is held as `data_not_fresh`;
//!     tomorrow reads again;
//!   - no route was open: the firing waits to the end of its window, then is
//!     held as `unattempted`; tomorrow tries again.

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{LeftOut, RoutineKind, RunOutcome, TriggerKind, WhenCaught};
use pierre_database::repositories::NewRoutineRun;
use pierre_services::commitment_sweep::Next;

use super::report::{record_run, report_fired};
use super::{Firing, HoldReason, RoutineEngine, WakeOutcome};
use crate::mcp::resources::ServerContext;
use crate::services::commitment_verdict::{run_commitment_verdict, verdict_surface};
use crate::services::routine_gates::{gate, Gate, Recipient};

impl RoutineEngine {
    /// Fire the commitment verdict of `firing`, whose slot is open, at `now`.
    pub(super) async fn fire_verdict(
        &self,
        resources: &Arc<ServerContext>,
        firing: &Firing<'_>,
        now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        let routine = firing.routine;
        let left = resources
            .common
            .repos
            .commitments
            .unfinished_commitments(
                &routine.tenant_id.to_string(),
                &routine.owner_user_id.to_string(),
            )
            .await?;
        if !left.labeled {
            match left.next_window_end {
                None => return self.rest(resources, firing, now).await,
                Some(closes) if closes > now => {
                    return self.sleep_until(resources, firing, now, Some(closes)).await
                }
                Some(_) => {}
            }
        }
        let who = Recipient {
            tenant_id: routine.tenant_id,
            user_id: routine.owner_user_id,
            zone: &firing.zone,
            destinations: &[],
        };
        let policy = RoutineKind::CommitmentVerdict.gates(TriggerKind::Schedule);
        match gate(resources, routine, who, policy, now).await? {
            Gate::Caught { reason, then } => {
                return match then {
                    WhenCaught::Defer => self.defer(resources, firing, now, reason).await,
                    WhenCaught::Skip => self.hold(resources, firing, now, reason).await,
                };
            }
            Gate::Open { remind } => {
                if let Some(since) = remind {
                    self.remind_silent(resources, routine, since, now).await;
                }
            }
        }
        // Boxed: the provider refresh behind it is as large as a turn.
        let pass = Box::pin(run_commitment_verdict(
            resources,
            &self.resolver,
            routine,
            &firing.zone,
            now,
        ))
        .await?;
        match pass.next {
            Next::Reported { route } => self.told(resources, firing, now, &route).await,
            Next::AwaitData => {
                self.defer(resources, firing, now, HoldReason::DataNotFresh)
                    .await
            }
            Next::AwaitRoute => {
                self.defer(resources, firing, now, HoldReason::Unattempted)
                    .await
            }
            Next::NothingDue { next_due } => {
                self.sleep_until(resources, firing, now, next_due).await
            }
            Next::Done => self.rest(resources, firing, now).await,
        }
    }

    /// Report and record the verdict that went out by `route`, then rest the
    /// routine when nothing else is left, or move it to the next morning.
    async fn told(
        &self,
        resources: &ServerContext,
        firing: &Firing<'_>,
        now: Timestamp,
        route: &str,
    ) -> AppResult<WakeOutcome> {
        let routine = firing.routine;
        let surface = verdict_surface(route);
        // Written from counts the platform read itself: grounded by
        // construction.
        report_fired(routine, surface, true, 0);
        let ran = NewRoutineRun {
            routine,
            slot: firing.slot,
            ran_at: now,
            outcome: RunOutcome::Posted,
            items: &[],
            left_out: LeftOut::default(),
        };
        record_run(resources, &ran).await;
        // Told, and nothing else left: the routine rests at once, not after
        // one more wake.
        let rested = resources
            .common
            .repos
            .routines
            .rest_commitment_verdict(routine.tenant_id, routine.id, routine.owner_user_id, now)
            .await?;
        if !rested {
            self.advance(resources, firing, now, true).await?;
        }
        Ok(WakeOutcome::Posted(surface))
    }

    /// Move the routine to its first slot after `not_before` (the next one
    /// when `None`, or when that is already past): nothing is due until then.
    async fn sleep_until(
        &self,
        resources: &ServerContext,
        firing: &Firing<'_>,
        now: Timestamp,
        not_before: Option<Timestamp>,
    ) -> AppResult<WakeOutcome> {
        let after = not_before.map_or(now, |closes| closes.max(now));
        self.advance_after(resources, firing, after.max(firing.slot), now, false)
            .await?;
        Ok(WakeOutcome::Skipped)
    }

    /// Rest the routine: its athlete holds nothing open or labeled. When a
    /// commitment arrived meanwhile the pause is refused and the routine
    /// moves to its next slot instead.
    async fn rest(
        &self,
        resources: &ServerContext,
        firing: &Firing<'_>,
        now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        let routine = firing.routine;
        let rested = resources
            .common
            .repos
            .routines
            .rest_commitment_verdict(routine.tenant_id, routine.id, routine.owner_user_id, now)
            .await?;
        if !rested {
            self.advance(resources, firing, now, false).await?;
        }
        Ok(WakeOutcome::Skipped)
    }
}
