// ABOUTME: The gate policy of each routine kind on each trigger: what quiet hours, a live conversation and the daily cap do to a firing
// ABOUTME: One table read by the engine, so a scheduled routine waits where a routine fired by an activity is skipped

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Per-kind gate policy (ADR-036, carnet#1795).
//!
//! Every unprompted post passes the same three gates: the recipient's quiet
//! hours, whether they are mid-conversation, and their daily cap. What a gate
//! does to a firing it catches depends on what fired it:
//!
//! | Kind (trigger) | Quiet hours | Mid-conversation | Read | Daily cap |
//! |---|---|---|---|---|
//! | check-in, morning brief, custom, unusual breaks (schedule) | wait | wait | any surface | held |
//! | the landing reaction (activity) | skip | skip | where it would land | exempt |
//! | custom (activity) | skip | skip | where it would land | held |
//!
//! A scheduled firing has a slot it can wait inside. A firing an activity
//! caused has none: the moment is the landing, so a caught one is skipped and
//! nothing is queued for it.

use super::RoutineKind;

/// What a gate does to a firing it catches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenCaught {
    /// The firing waits and tries again, for as long as its window lasts.
    Defer,
    /// The firing is dropped: nothing is posted for it and nothing is queued.
    Skip,
}

/// Where "the recipient is writing" is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationReach {
    /// Anything they wrote, on any surface of their own.
    AnySurface,
    /// Only the conversations the post could land in.
    Destinations,
}

/// Whether the recipient's daily cap can hold the firing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DailyCap {
    /// Past the cap, nothing is posted.
    Held,
    /// The firing posts whatever the day already held.
    Exempt,
}

/// What each gate does to one firing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatePolicy {
    /// What the recipient's quiet hours do.
    pub quiet_hours: WhenCaught,
    /// What a conversation the recipient is in does.
    pub conversation: WhenCaught,
    /// Where that conversation is looked for.
    pub reach: ConversationReach,
    /// Whether the daily cap applies.
    pub cap: DailyCap,
}

/// What makes a routine fire, without the trigger's own settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriggerKind {
    /// Weekdays at an hour of the recipient's clock.
    Schedule,
    /// An activity landing for the recipient.
    ActivityLanded,
}

impl TriggerKind {
    /// Every trigger kind.
    pub const ALL: [Self; 2] = [Self::Schedule, Self::ActivityLanded];

    /// The stored spelling. Persisted: rows carry it, so it never changes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::ActivityLanded => "activity_landed",
        }
    }

    /// Read the stored spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl RoutineKind {
    /// What the gates do to a firing of this kind caused by `trigger`.
    #[must_use]
    pub const fn gates(self, trigger: TriggerKind) -> GatePolicy {
        match trigger {
            TriggerKind::Schedule => GatePolicy {
                quiet_hours: WhenCaught::Defer,
                conversation: WhenCaught::Defer,
                reach: ConversationReach::AnySurface,
                cap: DailyCap::Held,
            },
            TriggerKind::ActivityLanded => GatePolicy {
                quiet_hours: WhenCaught::Skip,
                conversation: WhenCaught::Skip,
                reach: ConversationReach::Destinations,
                // The reaction's own frequency is an admin setting, one post
                // a day or one per ride; a person's routines share the day's
                // cap, or three of them would each post for every ride.
                cap: match self {
                    Self::ActivityLanded => DailyCap::Exempt,
                    Self::CheckIn | Self::MorningBrief | Self::Custom | Self::BaselineNudge => {
                        DailyCap::Held
                    }
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_routine_skips_where_a_scheduled_one_waits() {
        for kind in [
            RoutineKind::CheckIn,
            RoutineKind::MorningBrief,
            RoutineKind::Custom,
        ] {
            let scheduled = kind.gates(TriggerKind::Schedule);
            assert_eq!(
                (scheduled.quiet_hours, scheduled.conversation),
                (WhenCaught::Defer, WhenCaught::Defer),
                "bug: a scheduled {kind} no longer waits for quiet hours or a conversation to end"
            );
            assert_eq!(
                (scheduled.reach, scheduled.cap),
                (ConversationReach::AnySurface, DailyCap::Held),
                "bug: a scheduled {kind} reads a narrower conversation, or passes the daily cap"
            );
        }
        let built = RoutineKind::Custom.gates(TriggerKind::ActivityLanded);
        let reaction = RoutineKind::ActivityLanded.gates(TriggerKind::ActivityLanded);
        for (name, policy) in [
            ("a person's event routine", built),
            ("the reaction", reaction),
        ] {
            assert_eq!(
                (policy.quiet_hours, policy.conversation, policy.reach),
                (
                    WhenCaught::Skip,
                    WhenCaught::Skip,
                    ConversationReach::Destinations
                ),
                "bug: {name} waits where it must be skipped, or reads every surface"
            );
        }
        assert_eq!(
            (built.cap, reaction.cap),
            (DailyCap::Held, DailyCap::Exempt),
            "bug: a person's event routine passes the daily cap, or the reaction is held by it"
        );
    }

    #[test]
    fn a_baseline_nudge_waits_like_a_scheduled_routine_and_is_held_by_the_cap() {
        let policy = RoutineKind::BaselineNudge.gates(TriggerKind::Schedule);
        assert_eq!(
            (policy.quiet_hours, policy.conversation, policy.reach),
            (
                WhenCaught::Defer,
                WhenCaught::Defer,
                ConversationReach::AnySurface
            ),
            "bug: an unusual-break finding no longer waits for quiet hours or a conversation to end"
        );
        assert_eq!(
            policy.cap,
            DailyCap::Held,
            "bug: an unusual-break finding passes the day's cap of unprompted posts"
        );
    }

    #[test]
    fn a_stored_trigger_kind_reads_back() {
        for kind in TriggerKind::ALL {
            assert_eq!(
                TriggerKind::parse(kind.as_str()),
                Some(kind),
                "bug: a stored trigger kind does not read back"
            );
        }
        // Persisted: rows written by this and earlier binaries carry them.
        assert_eq!(
            (
                TriggerKind::parse("schedule"),
                TriggerKind::parse("activity_landed"),
                TriggerKind::parse("event")
            ),
            (
                Some(TriggerKind::Schedule),
                Some(TriggerKind::ActivityLanded),
                None
            ),
            "bug: a stored trigger spelling moved, or an unknown one was read as known"
        );
    }
}
