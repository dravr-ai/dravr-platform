// ABOUTME: The unusual-break routine's firing: its reading first, then the gates only for a morning with something to say
// ABOUTME: A quiet morning leaves one rolling run and no deferral; a finding the gates catch gives its break's claim back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The unusual-break routine on the engine (carnet#1793, ADR-036).
//!
//! Every other scheduled routine passes the gates and then acts. This one
//! reads first ([`read_morning`]): most mornings it has nothing to say, and
//! a detector with nothing to say must not wait three half hours for a
//! conversation to end, nor be recorded as held. Only a morning with a
//! finding meets quiet hours, the conversation rule and the daily cap.
//!
//! - **Quiet**: one rolling run (`empty` or `skipped`) replaces the
//!   routine's earlier quiet runs, `routine.empty` is reported for a usual
//!   morning, and the routine moves to its next slot.
//! - **Wait**: no sync covers the athlete's local midnight. The firing waits
//!   [`super::DEFER_STEP`] for the refresh it asked for, at most
//!   [`super::MAX_DEFERRALS`] times, then is held as `data_not_fresh`;
//!   tomorrow reads again.
//! - **Speak**: the break is already claimed. A gate that defers or holds
//!   the firing releases the claim, so the retry, or tomorrow's firing, can
//!   tell the same break. A finding the cap holds today is still unusual
//!   tomorrow unless a session arrived.
//!   The grant and the sharing are read again before the message is
//!   written: a routine turned off meanwhile ends the wake as stale, and an
//!   athlete who began sharing with a human coach gets a quiet, skipped
//!   morning.

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{LeftOut, RoutineKind, RunOutcome, TriggerKind, WhenCaught};
use pierre_database::repositories::NewRoutineRun;
use tracing::warn;

use super::report::{record_run, report_empty, report_fired, report_nudge_skipped};
use super::{Firing, HoldReason, RoutineEngine, WakeOutcome};
use crate::mcp::resources::ServerContext;
use crate::services::baseline_nudge::{read_morning, run_baseline_nudge, NudgeRun, Reading};
use crate::services::routine_gates::{gate, Gate, Recipient};

impl RoutineEngine {
    /// Fire the unusual-break routine of `firing`, whose slot is open, at
    /// `now`: read, and only with a finding pass the gates and speak.
    pub(super) async fn fire_nudge(
        &self,
        resources: &Arc<ServerContext>,
        firing: &Firing<'_>,
        now: Timestamp,
    ) -> AppResult<WakeOutcome> {
        let routine = firing.routine;
        let finding = match Box::pin(read_morning(resources, routine, &firing.zone, now)).await {
            Reading::Speak(finding) => *finding,
            Reading::Quiet(outcome) => {
                return self.stay_quiet(resources, firing, now, outcome).await
            }
            Reading::Wait => {
                return self
                    .defer(resources, firing, now, HoldReason::DataNotFresh)
                    .await;
            }
        };
        let who = Recipient {
            tenant_id: routine.tenant_id,
            user_id: routine.owner_user_id,
            zone: &firing.zone,
            destinations: &[],
        };
        let policy = RoutineKind::BaselineNudge.gates(TriggerKind::Schedule);
        let caught = match gate(resources, routine, who, policy, now).await {
            // A finding the platform starts on its own is never owed the
            // reminder: only what its recipient asked for is.
            Ok(Gate::Open { .. }) => None,
            Ok(Gate::Caught { reason, then }) => Some((reason, then)),
            Err(e) => {
                finding.claim.release().await;
                return Err(e);
            }
        };
        if let Some((reason, then)) = caught {
            // The break stays owed: the retry, or tomorrow, tells it.
            finding.claim.release().await;
            return match then {
                WhenCaught::Defer => self.defer(resources, firing, now, reason).await,
                WhenCaught::Skip => self.hold(resources, firing, now, reason).await,
            };
        }
        let resolver = self.resolver.as_ref();
        match run_baseline_nudge(resources, resolver, routine, finding, now).await {
            NudgeRun::Posted(surface) => {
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
                self.advance(resources, firing, now, true).await?;
                Ok(WakeOutcome::Posted(surface))
            }
            NudgeRun::Unattempted => {
                self.defer(resources, firing, now, HoldReason::Unattempted)
                    .await
            }
            // Turned off while the firing ran: the pause already unscheduled
            // the row, and nothing is recorded for a consent withdrawn.
            NudgeRun::Withdrawn => Ok(WakeOutcome::Stale),
            // The athlete began sharing with a human coach while the firing
            // ran: the morning is recorded as any standing-by morning is.
            NudgeRun::StandingBy => {
                self.stay_quiet(resources, firing, now, RunOutcome::Skipped)
                    .await
            }
        }
    }

    /// Record a morning with nothing to say as the routine's one quiet run,
    /// and move it to its next slot.
    async fn stay_quiet(
        &self,
        resources: &ServerContext,
        firing: &Firing<'_>,
        now: Timestamp,
        outcome: RunOutcome,
    ) -> AppResult<WakeOutcome> {
        let routine = firing.routine;
        let quiet = NewRoutineRun {
            routine,
            slot: firing.slot,
            ran_at: now,
            outcome,
            items: &[],
            left_out: LeftOut::default(),
        };
        let recorded = resources
            .common
            .repos
            .routine_runs
            .record_quiet_run(&quiet)
            .await;
        if let Err(e) = recorded {
            warn!(routine_id = %routine.id, error = %e, "routine quiet run not recorded");
        }
        self.advance(resources, firing, now, false).await?;
        Ok(if outcome == RunOutcome::Empty {
            report_empty(routine);
            WakeOutcome::Empty
        } else {
            report_nudge_skipped();
            WakeOutcome::Skipped
        })
    }
}
