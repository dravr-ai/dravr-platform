// ABOUTME: The grant behind the unusual-break routine: proof that its owner turned it on and has not turned it off
// ABOUTME: Built only from an active routine row of that kind, so nothing can be read for it without one

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's own break baseline grant (carnet#1793, carnet#1797).
//!
//! Learning someone's pattern to flag a deviation is profiling (Law 25 art.
//! 8.1), so the unusual-break routine reads nothing until its owner turns it
//! on from its card. The routine row is the switch: an active row is the
//! grant, a paused or deleted one is its withdrawal.
//!
//! [`BaselineGrant`] is that fact as a value. Its one constructor answers
//! `Some` only for an active row of the kind, and the reader of the athlete's
//! training days takes a `&BaselineGrant`: no code path can ask for a reading
//! without a row that grants it.

use uuid::Uuid;

use super::{Routine, RoutineKind, RoutineScope, RoutineState};
use crate::models::TenantId;

/// The purpose the unusual-break routine's consent receipts are filed under.
/// Persisted: rows carry it, so it never changes.
pub const BREAK_BASELINE_PURPOSE: &str = "break_baseline";

/// Proof that an athlete turned the unusual-break routine on and has not
/// turned it off: their active routine row of that kind, read at this moment.
///
/// It is not `Clone` and holds no data of its own beyond whose it is: a
/// firing reads its row, builds one, and drops it when it ends, so a grant
/// never outlives the read that proved it.
#[derive(Debug, PartialEq, Eq)]
pub struct BaselineGrant {
    routine_id: Uuid,
    tenant_id: TenantId,
    athlete: Uuid,
}

impl BaselineGrant {
    /// The grant `routine` is; `None` unless it is an active unusual-break
    /// routine about its owner.
    #[must_use]
    pub fn of(routine: &Routine) -> Option<Self> {
        let granted = routine.kind == RoutineKind::BaselineNudge
            && routine.scope == RoutineScope::Me
            && routine.state == RoutineState::Active;
        granted.then_some(Self {
            routine_id: routine.id,
            tenant_id: routine.tenant_id,
            athlete: routine.owner_user_id,
        })
    }

    /// The routine row that grants it.
    #[must_use]
    pub const fn routine_id(&self) -> Uuid {
        self.routine_id
    }

    /// The tenant the routine, and so the read, lives in.
    #[must_use]
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// The athlete who granted it, and the only one it reads.
    #[must_use]
    pub const fn athlete(&self) -> Uuid {
        self.athlete
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BriefSettings, RoutineTrigger, Schedule, Weekdays};

    fn row(kind: RoutineKind, state: RoutineState, scope: RoutineScope) -> Routine {
        Routine {
            id: Uuid::new_v4(),
            tenant_id: TenantId::generate(),
            owner_user_id: Uuid::new_v4(),
            kind,
            scope,
            trigger: Schedule::try_new(Weekdays::EVERY_DAY, 9).map(RoutineTrigger::Schedule),
            state,
            next_slot: None,
            next_fire: None,
            deferrals: 0,
            last_fired_at: None,
            brief: BriefSettings::default(),
            subject: None,
            group: None,
            custom: None,
        }
    }

    #[test]
    fn only_an_active_row_of_the_kind_is_a_grant() {
        let active = row(
            RoutineKind::BaselineNudge,
            RoutineState::Active,
            RoutineScope::Me,
        );
        let grant = BaselineGrant::of(&active).expect("bug: an active row grants nothing");
        assert_eq!(
            (grant.routine_id(), grant.tenant_id(), grant.athlete()),
            (active.id, active.tenant_id, active.owner_user_id),
            "bug: the grant names another row, tenant or athlete than the one that gave it"
        );
        let paused = row(
            RoutineKind::BaselineNudge,
            RoutineState::Paused,
            RoutineScope::Me,
        );
        assert_eq!(
            BaselineGrant::of(&paused),
            None,
            "bug: a paused routine, which is a withdrawn consent, still grants a read"
        );
        for kind in RoutineKind::ALL {
            if kind == RoutineKind::BaselineNudge {
                continue;
            }
            assert_eq!(
                BaselineGrant::of(&row(kind, RoutineState::Active, RoutineScope::Me)),
                None,
                "bug: a routine of kind {kind} was read as a grant of the break baseline"
            );
        }
        assert_eq!(
            BaselineGrant::of(&row(
                RoutineKind::BaselineNudge,
                RoutineState::Active,
                RoutineScope::Roster
            )),
            None,
            "bug: a row about someone else was read as an athlete's own grant"
        );
    }
}
