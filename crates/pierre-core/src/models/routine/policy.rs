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
//! | a group's weekly digest (schedule) | pass | pass | not read | exempt |
//! | a commitment verdict (schedule) | wait | wait | any surface | exempt |
//!
//! A group's digest speaks to a room and to its managers, not to one person:
//! a room has no quiet hours and somebody is always writing in it, and each
//! manager's copy goes through the notification service under their own
//! preferences. Its Monday daytime window is what keeps it out of the night.
//!
//! A commitment verdict is one the athlete asked to be held to, and at most
//! one arrives a day: the cap never holds it, or a verdict behind a check-in
//! and a landing reaction would slip a day at a time toward its expiry. It
//! still counts as one of the day's unprompted posts.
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
    /// What the recipient's quiet hours do; `None` when they are not read:
    /// the gate does not apply to the firing.
    pub quiet_hours: Option<WhenCaught>,
    /// What a conversation the recipient is in does; `None` when none is
    /// looked for.
    pub conversation: Option<WhenCaught>,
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

impl GatePolicy {
    /// This policy for a firing the day's cap never holds.
    ///
    /// A routine a coach built about their athletes, fired by an athlete's
    /// activity, is held to once a day by its own claim, for each athlete:
    /// the cap that keeps a person's own routines to a few posts a day would
    /// let the first athletes to train silence the rest.
    #[must_use]
    pub const fn uncapped(self) -> Self {
        Self {
            cap: DailyCap::Exempt,
            ..self
        }
    }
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
            TriggerKind::Schedule => match self {
                // It is not one person's post: no gate of its owner applies,
                // and it counts toward nobody's day.
                Self::GroupDigest => GatePolicy {
                    quiet_hours: None,
                    conversation: None,
                    reach: ConversationReach::AnySurface,
                    cap: DailyCap::Exempt,
                },
                Self::CommitmentVerdict => GatePolicy {
                    quiet_hours: Some(WhenCaught::Defer),
                    conversation: Some(WhenCaught::Defer),
                    reach: ConversationReach::AnySurface,
                    cap: DailyCap::Exempt,
                },
                Self::CheckIn
                | Self::MorningBrief
                | Self::Custom
                | Self::ActivityLanded
                | Self::BaselineNudge => GatePolicy {
                    quiet_hours: Some(WhenCaught::Defer),
                    conversation: Some(WhenCaught::Defer),
                    reach: ConversationReach::AnySurface,
                    cap: DailyCap::Held,
                },
            },
            TriggerKind::ActivityLanded => GatePolicy {
                quiet_hours: Some(WhenCaught::Skip),
                conversation: Some(WhenCaught::Skip),
                reach: ConversationReach::Destinations,
                // The reaction's own frequency is an admin setting, one post
                // a day or one per ride; a person's routines share the day's
                // cap, or three of them would each post for every ride.
                cap: match self {
                    Self::ActivityLanded => DailyCap::Exempt,
                    Self::CheckIn
                    | Self::MorningBrief
                    | Self::Custom
                    | Self::BaselineNudge
                    | Self::GroupDigest
                    | Self::CommitmentVerdict => DailyCap::Held,
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_uncapped_policy_keeps_its_other_gates() {
        let own = RoutineKind::Custom.gates(TriggerKind::ActivityLanded);
        assert_eq!(
            own.cap,
            DailyCap::Held,
            "bug: a person's own event routine no longer shares the day's cap"
        );
        let about_athletes = own.uncapped();
        assert_eq!(
            about_athletes.cap,
            DailyCap::Exempt,
            "bug: an uncapped policy is still held by the cap"
        );
        assert_eq!(
            (
                about_athletes.quiet_hours,
                about_athletes.conversation,
                about_athletes.reach
            ),
            (own.quiet_hours, own.conversation, own.reach),
            "bug: lifting the cap changed quiet hours or the conversation rule"
        );
    }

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
                (Some(WhenCaught::Defer), Some(WhenCaught::Defer)),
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
                    Some(WhenCaught::Skip),
                    Some(WhenCaught::Skip),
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
                Some(WhenCaught::Defer),
                Some(WhenCaught::Defer),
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
    fn a_commitment_verdict_waits_for_a_quiet_moment_and_passes_the_cap() {
        let policy = RoutineKind::CommitmentVerdict.gates(TriggerKind::Schedule);
        assert_eq!(
            (policy.quiet_hours, policy.conversation, policy.reach),
            (
                Some(WhenCaught::Defer),
                Some(WhenCaught::Defer),
                ConversationReach::AnySurface
            ),
            "bug: a verdict no longer waits for quiet hours or a conversation to end"
        );
        assert_eq!(
            policy.cap,
            DailyCap::Exempt,
            "bug: the daily cap holds a verdict the athlete asked to be held to"
        );
    }

    #[test]
    fn no_gate_of_its_owner_holds_a_groups_digest() {
        let policy = RoutineKind::GroupDigest.gates(TriggerKind::Schedule);
        assert_eq!(
            (policy.quiet_hours, policy.conversation, policy.cap),
            (None, None, DailyCap::Exempt),
            "bug: a group's digest is held by its owner's quiet hours, conversation or daily cap"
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
