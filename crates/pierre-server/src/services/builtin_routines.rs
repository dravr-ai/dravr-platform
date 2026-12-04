// ABOUTME: Pausing and resuming a built-in routine through the setting it encodes: the brief's change, the check-in's cadence
// ABOUTME: One path for the Routines list in Settings and for the tools an outside AI tool calls over MCP

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Built-in routines, paused and resumed (carnet#1793, carnet#1794).
//!
//! The check-in and a human coach's morning brief are listed beside what
//! their owner built, and neither is a row the routines service changes: the
//! brief is changed by its own path ([`change_brief`]), and the check-in is
//! its cadence, so pausing it sets the cadence to `off` and resuming it is
//! choosing a cadence again, which this does not do
//! ([`BuiltinChange::UseCheckInCadence`]).
//!
//! `PATCH` and `DELETE /api/routines/{id}` and the `set_routine_state` tool
//! all reach a built-in through [`BuiltinRoutines::set_paused`] here, so a
//! pause made from an AI tool its owner connected does what a pause in
//! Settings does, and its event says where it came from.

use async_trait::async_trait;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{CheckInCadence, Routine, RoutineKind, RoutineState};
use pierre_services::user_routines::{BuiltinChange, BuiltinRoutines, ChangeOrigin};
use tracing::info;

use crate::mcp::resources::ServerContext;
use crate::routes::check_in::store_cadence;
use crate::routes::coach_brief::{change_brief, BriefChange};

#[async_trait]
impl BuiltinRoutines for ServerContext {
    async fn set_paused(
        &self,
        routine: &Routine,
        paused: bool,
        origin: ChangeOrigin,
    ) -> AppResult<BuiltinChange> {
        let asked = if paused {
            RoutineState::Paused
        } else {
            RoutineState::Active
        };
        match routine.kind {
            RoutineKind::MorningBrief | RoutineKind::CheckIn if routine.state == asked => {
                Ok(BuiltinChange::Done(Box::new(routine.clone())))
            }
            RoutineKind::MorningBrief => {
                let change = BriefChange {
                    paused: Some(paused),
                    hour: None,
                    reasons_off: None,
                    muted: None,
                };
                let changed = change_brief(self, routine, &change, origin).await?;
                Ok(BuiltinChange::Done(Box::new(changed)))
            }
            RoutineKind::CheckIn if paused => {
                let off = pause_check_in(self, routine, origin).await?;
                Ok(BuiltinChange::Done(Box::new(off)))
            }
            RoutineKind::CheckIn => Ok(BuiltinChange::UseCheckInCadence),
            // None is a built-in its owner pauses: what they built and the
            // unusual-break routine are changed by the routines service, and
            // the reaction to a synced workout, a group's digest and a
            // commitment verdict are never found for their owner.
            RoutineKind::Custom
            | RoutineKind::ActivityLanded
            | RoutineKind::BaselineNudge
            | RoutineKind::GroupDigest
            | RoutineKind::CommitmentVerdict => Err(AppError::not_found("Routine")),
        }
    }
}

/// Pause the check-in `routine` by setting its cadence to `off`. The routine
/// as it now stands.
async fn pause_check_in(
    resources: &ServerContext,
    routine: &Routine,
    origin: ChangeOrigin,
) -> AppResult<Routine> {
    store_cadence(
        resources,
        routine.tenant_id,
        routine.owner_user_id,
        CheckInCadence::Off,
    )
    .await?;
    info!(
        target: "notify",
        event = "routine.paused",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        kind = routine.kind.as_str(),
        paused = true,
        via = origin.via(),
        "routine paused or resumed"
    );
    resources
        .common
        .repos
        .routines
        .routine(routine.tenant_id, routine.id)
        .await?
        .ok_or_else(|| AppError::not_found("Routine"))
}
