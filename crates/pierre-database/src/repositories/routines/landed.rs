// ABOUTME: The routines an activity fires: its owner's own for their activity, a coach's about an athlete for that athlete's
// ABOUTME: One tenant-scoped read by owner; whose activity it was picks the scopes that answer

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use uuid::Uuid;

/// Whose activity landed, for the owner whose routines are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhoseActivity {
    /// The owner's own: it fires the routines about them, and never one
    /// about an athlete of theirs.
    Own,
    /// An athlete's: it fires the owner's routines about that athlete and
    /// the ones about their roster, and never one about the owner.
    Athlete(Uuid),
}

impl WhoseActivity {
    /// The `$3` of [`EVENT_ROUTINES_SQL`]: the athlete as `scope_ref` holds
    /// them, or the empty text for the owner's own activity.
    pub(crate) fn scope_ref(self) -> String {
        match self {
            Self::Own => String::new(),
            Self::Athlete(athlete) => athlete.to_string(),
        }
    }
}

/// The active routines of the owner `$2` in the tenant `$1` that an activity
/// fires. `$3` is [`WhoseActivity::scope_ref`]: empty, only the routines about
/// the owner answer; an athlete, only the ones about that athlete or about
/// the roster. A group's routine never does.
pub(crate) const EVENT_ROUTINES_SQL: &str = concat!(
    "SELECT ",
    routine_columns!(),
    " FROM routines WHERE tenant_id = $1 AND owner_user_id = $2 AND state = 'active' \
     AND trigger_kind = 'activity_landed' \
     AND ((scope = 'me' AND $3 = '') OR (scope = 'athlete' AND scope_ref = $3) \
          OR (scope = 'roster' AND $3 <> '')) \
     ORDER BY created_at_ms, id"
);
