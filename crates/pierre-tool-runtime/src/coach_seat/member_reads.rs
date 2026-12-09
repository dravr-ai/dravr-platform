// ABOUTME: What a chat turn read of members other than its caller, as the write refusals and the listing ask it
// ABOUTME: Beyond the room's own view, anyone at all, or several, from the provenance the turn accumulates
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_providers::ai_scope::Provenance;
use uuid::Uuid;

use super::read_another_member;
use crate::tool_data::WriteKind;

/// What a turn read of other members, as the write refusals ask it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemberReads {
    /// It read another member wider than its room's own view
    /// ([`read_another_member`](super::read_another_member)).
    pub beyond_room: bool,
    /// It drew on another member at all, the room's own view included
    /// ([`Provenance::members_drawn_on`] names one other than the caller):
    /// what refuses fact extraction and every write that stores free text
    /// a later prompt reads ([`WriteKind::FreeText`]), since room-visible
    /// data relaxes only own-account writes (carnet#1511 calls 16 and 24).
    pub any: bool,
    /// It drew on two or more members other than the caller, on one the
    /// caller did not read as their coach, or on members no row names (a
    /// replayed legacy row, carnet#1511 A8): a free-text write onto any
    /// athlete the caller may name then draws on another, and none is taken
    /// ([`drew_on_others_than`](super::drew_on_others_than), carnet#1511
    /// call 24).
    pub several: bool,
}

impl MemberReads {
    /// What `provenance` read, for `caller`.
    #[must_use]
    pub fn of(provenance: Option<&Provenance>, caller: Uuid) -> Self {
        let Some(provenance) = provenance else {
            return Self::default();
        };
        let others: Vec<Uuid> = provenance
            .members_drawn_on()
            .into_iter()
            .filter(|member| *member != caller)
            .collect();
        // A lone member read other than through the caller's coach view (a
        // group-mate's activities, a clubmate's quoted words) is no athlete
        // the caller may name: naming them fails the coaching gates, naming
        // anyone else draws on them.
        let lone_is_coached = match others.as_slice() {
            [lone] => provenance.members_drawn_on_as_coach(caller).contains(lone),
            _ => false,
        };
        Self {
            beyond_room: read_another_member(Some(provenance), caller),
            any: !others.is_empty(),
            several: provenance.drew_on_unknown_member()
                || others.len() > 1
                || (others.len() == 1 && !lone_is_coached),
        }
    }

    /// Every read made: what a turn whose caller cannot be read is taken to
    /// have read, so nothing is offered that a read would refuse.
    #[must_use]
    pub const fn every_read() -> Self {
        Self {
            beyond_room: true,
            any: true,
            several: true,
        }
    }

    /// Whether a write that names an athlete may still be taken after these
    /// reads, for some athlete.
    ///
    /// A structured one always. Free text while at most one other member
    /// was drawn on: a write onto that one member is taken, and dispatch
    /// refuses one naming anyone else, saying why
    /// ([`after_member_read_athlete_refusal`](super::after_member_read_athlete_refusal)).
    #[must_use]
    pub(crate) const fn takes_a_named_write(self, kind: WriteKind) -> bool {
        match kind {
            WriteKind::Structured => true,
            WriteKind::FreeText => !self.several,
        }
    }

    /// Whether a write of `kind` to the caller's own account is refused
    /// after these reads, `None` for a call that writes nothing there.
    ///
    /// Free text a later prompt reads is refused once the topic drew on any
    /// other member, as fact extraction is; a structured value only once it
    /// read one wider than the room's own view (carnet#1511 calls 16, 24).
    #[must_use]
    pub(crate) fn refuses(self, kind: Option<WriteKind>) -> bool {
        match kind {
            None => false,
            Some(WriteKind::FreeText) => self.any,
            Some(WriteKind::Structured) => self.beyond_room,
        }
    }
}
