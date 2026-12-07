// ABOUTME: A routine — when Dravr speaks first: what it does, for whom, on which trigger, and its next slot
// ABOUTME: Pure schedule math on the recipient's own clock: weekdays plus an hour, never between 00:00 and 05:00

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Routines (ADR-036, carnet#1790).
//!
//! A routine is everything that makes the platform speak without being asked:
//! a trigger, the action it runs and who it is for. Built-in routines — the
//! check-in the athlete chose a cadence for — and routines people build with
//! the agent are the same object, so one engine decides *when* every one of
//! them fires and `PlatformPost` keeps deciding *how*.
//!
//! A routine fires on a schedule or when an activity lands
//! ([`RoutineTrigger`]): its owner's own for a routine about them, an
//! athlete's for one a coach built about that athlete or about their roster.
//! Which gates hold a firing, and how, depends on both
//! its kind and its trigger ([`RoutineKind::gates`]).
//!
//! A scheduled routine fires on chosen weekdays at one hour of the
//! recipient's own wall clock. Nothing fires between midnight and
//! [`NO_WAKE_BEFORE_HOUR`]: a routine set for 02:00 fires at 05:00. Hours,
//! never minutes: routines due in the same hour share one wake of the
//! server, which is what keeps a scale-to-zero environment cheap.

use std::fmt;
use std::ops::RangeInclusive;

use dravr_tronc::dates::{CivilDate, Elapsed, LocalResolution, Timestamp, Weekday, Zone};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::check_in::{CheckInCadence, CHECK_IN_HOUR, CHECK_IN_WINDOW_HOURS};
use super::TenantId;

/// The grant behind the unusual-break routine.
mod baseline;
/// A routine its owner built with the agent, and the draft that validates one.
mod custom;
/// Which landed activities fire a routine.
mod event;
/// What the gates do to each kind's firing.
mod policy;

pub use baseline::{BaselineGrant, BREAK_BASELINE_PURPOSE};
pub use custom::{CustomDraft, CustomRoutine, CustomSettings, DraftRefusal, Review};
pub use event::{ActivityFilter, EVENT_MIN_MINUTES};
pub use policy::{ConversationReach, DailyCap, GatePolicy, Silence, TriggerKind, WhenCaught};

/// The first local hour a routine may fire at. A schedule set earlier fires
/// at this hour instead: nobody is woken by a coach between midnight and 05:00.
pub const NO_WAKE_BEFORE_HOUR: u32 = 5;

/// How far ahead a schedule is searched for its next slot. Two weeks covers a
/// weekly schedule across any clock change.
const SEARCH_DAYS: i64 = 15;

/// The local hour a coach's morning brief fires at until they change it.
///
/// The brief carries the day's check-ins and the proposals they raised
/// (carnet#1856, whose default is 08:30), so it fires at the first whole
/// hour after the check-in's own [`CHECK_IN_HOUR`]: routines fire on hours,
/// never minutes.
pub const MORNING_BRIEF_HOUR: u32 = 9;

/// How long after its slot a morning brief may still go out: a brief that
/// could not go out by mid-morning is no longer a morning brief.
const MORNING_BRIEF_WINDOW_HOURS: u32 = 3;

/// The local hour the unusual-break routine checks at until its owner
/// changes it.
///
/// The first whole hour after the check-in's own [`CHECK_IN_HOUR`], so the
/// two never race for the same minute and the check-in keeps the first place
/// under the daily cap.
pub const BASELINE_NUDGE_HOUR: u32 = 9;

/// How long after its slot the unusual-break routine may still speak: a
/// morning's count told in the afternoon is no longer that morning's.
const BASELINE_NUDGE_WINDOW_HOURS: u32 = 3;

/// The local hour an athlete's commitment verdict goes out at (carnet#1795).
///
/// A commitment's window closes at the end of the athlete's local day, so
/// this is the first civil morning after it; and it is the first whole hour
/// after the check-in's own [`CHECK_IN_HOUR`], so the two never race for the
/// same minute and the check-in's turn has usually just read the athlete's
/// data.
pub const COMMITMENT_VERDICT_HOUR: u32 = 9;

/// How long after its slot a commitment verdict may still go out: past the
/// morning it waits for the next one.
const COMMITMENT_VERDICT_WINDOW_HOURS: u32 = 3;

/// The local hour a group's weekly digest lands at on Monday, in the group's
/// own zone (carnet#1795).
pub const GROUP_DIGEST_HOUR: u32 = 8;

/// How long after its Monday slot a group's weekly digest may still go out:
/// until 20:00, so nothing is posted in the evening or at night. A Monday
/// missed past it is not made up later that week.
const GROUP_DIGEST_WINDOW_HOURS: u32 = 12;

/// How long after its slot a routine built with the agent may still go out.
/// Shorter than a built-in's: one set for 23:00 and held back by quiet hours
/// is dropped before 01:00 instead of posting in the middle of the night.
const CUSTOM_WINDOW_HOURS: u32 = 2;

/// The most routines built with the agent one owner may have active at once.
/// Paused ones and the built-in kinds do not count.
pub const MAX_ACTIVE_CUSTOM_ROUTINES: u32 = 3;

/// The most athletes one firing of a routine about its owner's roster reads.
///
/// The cap the roster overview a coach's agent reads already holds. The
/// roster's own order puts those longest without a session first, so the cut
/// keeps them.
pub const ROSTER_ROUTINE_ATHLETES: usize = 40;

/// How long a routine's instruction may be, in characters once its
/// whitespace is collapsed: long enough to say what to do, short enough to be
/// shown in full on the card its owner confirms.
pub const INSTRUCTION_CHARS: RangeInclusive<usize> = 10..=500;

/// The longest title a routine carries, in characters.
pub const TITLE_MAX_CHARS: usize = 60;

/// How much of its instruction names a routine nobody titled.
const DEFAULT_TITLE_CHARS: usize = 40;

/// What a routine does when it fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineKind {
    /// The coach's check-in on the cadence the athlete chose (carnet#831).
    CheckIn,
    /// A coach's morning brief of the athletes their To handle queue holds
    /// (carnet#1791).
    MorningBrief,
    /// A routine its owner built with the agent: a stored instruction run as
    /// a read-only turn (carnet#1793).
    Custom,
    /// The reaction to a workout a live sync just landed, one per athlete
    /// (carnet#1486): fired by the landing, never on a schedule.
    ActivityLanded,
    /// The unusual-break routine of an athlete with no human coach
    /// (carnet#1793): every morning it scores their current break against
    /// their own pattern and tells them, once per break, when it is longer
    /// than any before it. It exists only once its owner turned it on from
    /// its card, and its active row is their consent ([`BaselineGrant`]).
    BaselineNudge,
    /// A coaching group's weekly digest (carnet#1795): one per group
    /// ([`RoutineScope::Group`]), on Monday in the group's own zone. Its
    /// text is written by the platform from the members' week, never by a
    /// model turn; the engine decides only when.
    GroupDigest,
    /// The verdict on an athlete's commitments (carnet#1795): every morning
    /// while they hold one still open or labeled, their due commitments are
    /// counted against what they recorded and at most one verdict is sent.
    /// Its text is written by the platform from the counts, never by a model
    /// turn. It exists from the athlete's first commitment and rests,
    /// paused, while they hold none.
    CommitmentVerdict,
}

impl RoutineKind {
    /// Every kind.
    pub const ALL: [Self; 7] = [
        Self::CheckIn,
        Self::MorningBrief,
        Self::Custom,
        Self::ActivityLanded,
        Self::BaselineNudge,
        Self::GroupDigest,
        Self::CommitmentVerdict,
    ];

    /// The stored spelling. Persisted: rows carry it, so it never changes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CheckIn => "check_in",
            Self::MorningBrief => "morning_brief",
            Self::Custom => "custom",
            Self::ActivityLanded => "activity_landed",
            Self::BaselineNudge => "baseline_nudge",
            Self::GroupDigest => "group_digest",
            Self::CommitmentVerdict => "commitment_verdict",
        }
    }

    /// Read the stored spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// How long after its slot a firing may still go out. Past it the slot is
    /// skipped rather than sent late: a morning check-in is never an evening one.
    /// The landing reaction has no slot and so no time after one: it fires at
    /// the landing or not at all.
    #[must_use]
    pub fn window(self) -> Elapsed {
        match self {
            Self::CheckIn => Elapsed::hours(i64::from(CHECK_IN_WINDOW_HOURS)),
            Self::MorningBrief => Elapsed::hours(i64::from(MORNING_BRIEF_WINDOW_HOURS)),
            Self::Custom => Elapsed::hours(i64::from(CUSTOM_WINDOW_HOURS)),
            Self::ActivityLanded => Elapsed::ZERO,
            Self::BaselineNudge => Elapsed::hours(i64::from(BASELINE_NUDGE_WINDOW_HOURS)),
            Self::GroupDigest => Elapsed::hours(i64::from(GROUP_DIGEST_WINDOW_HOURS)),
            Self::CommitmentVerdict => Elapsed::hours(i64::from(COMMITMENT_VERDICT_WINDOW_HOURS)),
        }
    }

    /// Whether its owner sees it among their routines.
    ///
    /// The landing reaction is not listed: it has no control of its own, the
    /// check-in cadence and the admin setting decide it. Nor is a group's
    /// weekly digest: the group's digest mode is its control. Nor is the
    /// commitment verdict: making and retracting a commitment are its
    /// controls, and a pause would be one the athlete does not have today.
    #[must_use]
    pub const fn listed_to_owner(self) -> bool {
        match self {
            Self::CheckIn | Self::MorningBrief | Self::Custom | Self::BaselineNudge => true,
            Self::ActivityLanded | Self::GroupDigest | Self::CommitmentVerdict => false,
        }
    }

    /// Where it sits in its owner's list of routines: the built-ins in one
    /// fixed order, whenever each was created, then what the owner built.
    #[must_use]
    pub const fn list_rank(self) -> u8 {
        match self {
            Self::CheckIn => 0,
            Self::MorningBrief => 1,
            Self::ActivityLanded => 2,
            Self::BaselineNudge => 3,
            Self::GroupDigest => 4,
            Self::CommitmentVerdict => 5,
            Self::Custom => 6,
        }
    }

    /// Whether it exists for an AI tool its owner connected from outside
    /// Dravr (carnet#1794): listed there, found there, its runs read there.
    ///
    /// A kind its owner is not shown ([`Self::listed_to_owner`]) is not
    /// served either. Nor is the unusual-break routine: its card told the
    /// athlete that only they see it, and listing it would tell an outside
    /// model's provider that they turned the profiling on. One of these is
    /// answered for exactly as an id that is nobody's.
    #[must_use]
    pub const fn served_outside(self) -> bool {
        match self {
            Self::CheckIn | Self::MorningBrief | Self::Custom => true,
            Self::BaselineNudge
            | Self::ActivityLanded
            | Self::GroupDigest
            | Self::CommitmentVerdict => false,
        }
    }
}

impl fmt::Display for RoutineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whom a routine speaks to and about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineScope {
    /// Its owner, about themselves.
    Me,
    /// Its owner (a coach), about one athlete they coach: the routine's
    /// [`Routine::subject`].
    Athlete,
    /// Its owner (a coach), about every athlete they coach.
    Roster,
    /// A coaching group: the routine's [`Routine::group`]. It speaks to the
    /// group, on the group's own clock; its owner is the group's.
    Group,
}

impl RoutineScope {
    /// Every scope.
    pub const ALL: [Self; 4] = [Self::Me, Self::Athlete, Self::Roster, Self::Group];

    /// The stored spelling. Persisted: rows carry it, so it never changes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Me => "me",
            Self::Athlete => "athlete",
            Self::Roster => "roster",
            Self::Group => "group",
        }
    }

    /// Read the stored spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.as_str() == value)
    }
}

/// Whether a routine fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineState {
    /// It fires on its trigger.
    Active,
    /// It does not fire until resumed. A check-in set to `off` is paused.
    Paused,
}

impl RoutineState {
    /// The stored spelling. Persisted: rows carry it, so it never changes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
        }
    }

    /// Read the stored spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Active, Self::Paused]
            .into_iter()
            .find(|state| state.as_str() == value)
    }
}

/// A set of weekdays, stored as a bit mask: bit 0 is Monday, bit 6 Sunday.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Weekdays(u8);

impl Weekdays {
    /// Every day of the week.
    pub const EVERY_DAY: Self = Self(0b111_1111);

    /// No day: a schedule over it never fires.
    pub const NONE: Self = Self(0);

    /// The set holding exactly `days`.
    #[must_use]
    pub fn of(days: &[Weekday]) -> Self {
        Self(
            days.iter()
                .fold(0, |mask, day| mask | (1 << day.num_days_from_monday())),
        )
    }

    /// The set a stored mask names, or `None` for bits past Sunday.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !Self::EVERY_DAY.0 == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    /// The stored mask.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether `day` is in the set.
    #[must_use]
    pub const fn contains(self, day: Weekday) -> bool {
        self.0 & (1 << day.num_days_from_monday()) != 0
    }

    /// Whether the set holds no day.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The days a check-in cadence posts on.
    #[must_use]
    pub fn of_cadence(cadence: CheckInCadence) -> Self {
        Self::of(
            &[
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
                Weekday::Sat,
                Weekday::Sun,
            ]
            .into_iter()
            .filter(|day| cadence.posts_on(*day))
            .collect::<Vec<_>>(),
        )
    }
}

/// When a scheduled routine fires: chosen weekdays at one hour of the
/// recipient's own clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Schedule {
    days: Weekdays,
    hour: u32,
}

impl Schedule {
    /// A schedule over `days` at `hour` (0–23). `None` for an hour past 23 or
    /// an empty set of days: a schedule that can never fire is not one.
    #[must_use]
    pub const fn try_new(days: Weekdays, hour: u32) -> Option<Self> {
        if hour < 24 && !days.is_empty() {
            Some(Self { days, hour })
        } else {
            None
        }
    }

    /// The weekdays it fires on.
    #[must_use]
    pub const fn days(self) -> Weekdays {
        self.days
    }

    /// The hour it was set for, before [`Self::firing_hour`] moves an early
    /// one: what its owner sees and edits.
    #[must_use]
    pub const fn hour(self) -> u32 {
        self.hour
    }

    /// The check-in's schedule for `cadence`: its days at
    /// [`CHECK_IN_HOUR`]. `None` for [`CheckInCadence::Off`].
    #[must_use]
    pub fn of_check_in(cadence: CheckInCadence) -> Option<Self> {
        Self::try_new(Weekdays::of_cadence(cadence), CHECK_IN_HOUR)
    }

    /// The hour it fires at: the hour it was set for, moved to
    /// [`NO_WAKE_BEFORE_HOUR`] when earlier.
    #[must_use]
    pub const fn firing_hour(self) -> u32 {
        if self.hour < NO_WAKE_BEFORE_HOUR {
            NO_WAKE_BEFORE_HOUR
        } else {
            self.hour
        }
    }

    /// The slot on `date` of `zone`'s calendar, when the schedule fires that
    /// day. A firing hour the clocks skip (a spring change at that hour) has
    /// no slot that day; one they show twice fires at the first.
    #[must_use]
    pub fn slot_on(self, zone: &Zone, date: CivilDate) -> Option<Timestamp> {
        if !self.days.contains(date.weekday()) {
            return None;
        }
        match zone.resolve(date.and_hms(self.firing_hour(), 0, 0).ok()?) {
            LocalResolution::Single(at) | LocalResolution::Ambiguous(at, _) => Some(at),
            LocalResolution::None => None,
        }
    }

    /// The first slot strictly after `after`, on `zone`'s clock.
    #[must_use]
    pub fn next_after(self, zone: &Zone, after: Timestamp) -> Option<Timestamp> {
        let today = zone.date_at(after);
        (0..SEARCH_DAYS)
            .filter_map(|offset| today.checked_add_days(offset))
            .filter_map(|date| self.slot_on(zone, date))
            .find(|slot| *slot > after)
    }

    /// The slot a firing at `now` belongs to: the latest slot still open at
    /// `now` (it began no more than `window` ago), else the next one.
    #[must_use]
    pub fn current_or_next(
        self,
        zone: &Zone,
        now: Timestamp,
        window: Elapsed,
    ) -> Option<Timestamp> {
        let open_since = now - window;
        self.next_after(zone, open_since)
            .filter(|slot| *slot <= now)
            .or_else(|| self.next_after(zone, now))
    }

    /// Whether `slot` is one of this schedule's slots on `zone`'s clock. A
    /// slot computed before the recipient moved zones is not.
    #[must_use]
    pub fn holds_slot(self, zone: &Zone, slot: Timestamp) -> bool {
        self.slot_on(zone, zone.date_at(slot)) == Some(slot)
    }
}

/// What makes a routine fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineTrigger {
    /// Weekdays at an hour of the recipient's clock.
    Schedule(Schedule),
    /// An activity landing for the recipient that the filter lets through.
    ActivityLanded(ActivityFilter),
}

impl RoutineTrigger {
    /// Which kind of trigger it is.
    #[must_use]
    pub const fn kind(self) -> TriggerKind {
        match self {
            Self::Schedule(_) => TriggerKind::Schedule,
            Self::ActivityLanded(_) => TriggerKind::ActivityLanded,
        }
    }

    /// The schedule it fires on; `None` for a routine an activity fires.
    #[must_use]
    pub const fn schedule(self) -> Option<Schedule> {
        match self {
            Self::Schedule(schedule) => Some(schedule),
            Self::ActivityLanded(_) => None,
        }
    }

    /// The landed activities that fire it; `None` for a scheduled routine.
    #[must_use]
    pub const fn filter(self) -> Option<ActivityFilter> {
        match self {
            Self::Schedule(_) => None,
            Self::ActivityLanded(filter) => Some(filter),
        }
    }
}

/// One routine, as the engine reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routine {
    /// The routine's id.
    pub id: Uuid,
    /// The owner's tenant.
    pub tenant_id: TenantId,
    /// Who it belongs to; for [`RoutineScope::Me`], also whom it speaks to.
    pub owner_user_id: Uuid,
    /// What it does.
    pub kind: RoutineKind,
    /// Whom it speaks about.
    pub scope: RoutineScope,
    /// What makes it fire; `None` for a paused routine that has no schedule
    /// (a check-in set to `off`). A routine an activity fires never has a
    /// next slot or a next firing.
    pub trigger: Option<RoutineTrigger>,
    /// Whether it fires.
    pub state: RoutineState,
    /// The schedule slot it fires for next, once the engine scheduled it.
    pub next_slot: Option<Timestamp>,
    /// When it fires next: the slot, or later while a firing is deferred.
    pub next_fire: Option<Timestamp>,
    /// How many times the pending firing was deferred because the recipient
    /// was mid-conversation.
    pub deferrals: u32,
    /// When it last fired.
    pub last_fired_at: Option<Timestamp>,
    /// What a morning brief leaves out; empty for every other kind.
    pub brief: BriefSettings,
    /// The athlete an [`RoutineScope::Athlete`] routine is about; `None`
    /// otherwise.
    pub subject: Option<Uuid>,
    /// The coaching group a [`RoutineScope::Group`] routine belongs to;
    /// `None` otherwise.
    pub group: Option<Uuid>,
    /// What a routine built with the agent runs; `None` for a built-in kind.
    pub custom: Option<CustomRoutine>,
}

/// What a coach's morning brief leaves out: the attention reasons it does not
/// check, and the athletes it does not list. Stored on the routine as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BriefSettings {
    /// Attention reasons (their stored spelling, `nothing_received`, ...) the
    /// brief does not check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons_off: Vec<String>,
    /// Athletes the brief does not list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub muted: Vec<Uuid>,
}

impl BriefSettings {
    /// Whether the brief checks reasons of the stored spelling `reason`.
    #[must_use]
    pub fn checks(&self, reason: &str) -> bool {
        !self.reasons_off.iter().any(|off| off == reason)
    }

    /// Whether the brief lists `athlete`.
    #[must_use]
    pub fn lists(&self, athlete: Uuid) -> bool {
        !self.muted.contains(&athlete)
    }
}

/// What one firing of a routine did, as its run records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// It posted, and its reply was stored.
    Posted,
    /// Its turn ran and its reply was withheld.
    Withheld,
    /// It found nothing to say and posted nothing.
    Empty,
    /// A gate held it: nothing was posted for the slot.
    Held,
    /// It had nothing to run on (no data, a closed account) and moved on.
    Skipped,
}

impl RunOutcome {
    /// Every outcome.
    pub const ALL: [Self; 5] = [
        Self::Posted,
        Self::Withheld,
        Self::Empty,
        Self::Held,
        Self::Skipped,
    ];

    /// The stored spelling. Persisted: rows carry it, so it never changes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Posted => "posted",
            Self::Withheld => "withheld",
            Self::Empty => "empty",
            Self::Held => "held",
            Self::Skipped => "skipped",
        }
    }

    /// Read the stored spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|outcome| outcome.as_str() == value)
    }
}

/// One firing of a routine, as the Routines screen reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineRun {
    /// The schedule slot it fired for.
    pub slot: Timestamp,
    /// When it ran.
    pub ran_at: Timestamp,
    /// What it did.
    pub outcome: RunOutcome,
    /// How many items it listed (a morning brief's athletes); 0 otherwise.
    pub items: u32,
    /// Whom it could not judge (a morning brief's); none otherwise.
    pub left_out: LeftOut,
}

/// The athletes a morning brief could not judge: never listed, always named
/// as a count, so a missing signal never reads as all fine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LeftOut {
    /// They don't share with the coach, or the coach-read gate refused them.
    pub not_sharing: u32,
    /// They share, and nothing of their training could be read.
    pub unreadable: u32,
    /// Their missed sessions were not checked: a calendar could not be read
    /// (carnet#1792). They may still be listed for another reason.
    pub missed_unreadable: u32,
    /// Their missed sessions were not checked: they switched the check off
    /// for this coach. They may still be listed for another reason.
    pub missed_off: u32,
}

impl LeftOut {
    /// How many athletes' missed sessions went unchecked, whatever the
    /// reason: the one figure a coach is shown, so an athlete who switched
    /// the check off reads as one whose calendar could not be read.
    #[must_use]
    pub const fn missed_unchecked(&self) -> u32 {
        self.missed_unreadable.saturating_add(self.missed_off)
    }
}

impl Routine {
    /// The schedule it fires on, when it is active and scheduled.
    #[must_use]
    pub fn schedule(&self) -> Option<Schedule> {
        match (self.state, self.trigger) {
            (RoutineState::Active, Some(trigger)) => trigger.schedule(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    fn montreal() -> Result<Zone, Box<dyn Error>> {
        Ok(Zone::from_name("America/Montreal")?)
    }

    fn local(
        zone: &Zone,
        y: i32,
        m: u32,
        d: u32,
        h: u32,
        min: u32,
    ) -> Result<Timestamp, Box<dyn Error>> {
        let civil = CivilDate::from_ymd(y, m, d)?.and_hms(h, min, 0)?;
        match zone.resolve(civil) {
            LocalResolution::Single(at) => Ok(at),
            other => Err(format!("ambiguous test instant: {other:?}").into()),
        }
    }

    #[test]
    fn stored_spellings_read_back() {
        for kind in RoutineKind::ALL {
            assert_eq!(
                RoutineKind::parse(kind.as_str()),
                Some(kind),
                "bug: a stored kind does not read back"
            );
        }
        for scope in RoutineScope::ALL {
            assert_eq!(
                RoutineScope::parse(scope.as_str()),
                Some(scope),
                "bug: a stored scope does not read back"
            );
        }
        for state in [RoutineState::Active, RoutineState::Paused] {
            assert_eq!(
                RoutineState::parse(state.as_str()),
                Some(state),
                "bug: a stored state does not read back"
            );
        }
        for outcome in RunOutcome::ALL {
            assert_eq!(
                RunOutcome::parse(outcome.as_str()),
                Some(outcome),
                "bug: a stored run outcome does not read back"
            );
        }
        assert_eq!(
            RoutineKind::parse("cron"),
            None,
            "bug: an unknown kind was read as a known one"
        );
        assert_eq!(
            RunOutcome::parse("deferred"),
            None,
            "bug: an unknown run outcome was read as a known one"
        );
    }

    #[test]
    fn a_custom_routine_and_an_athlete_scope_read_back_their_stored_spellings() {
        // Persisted values: rows already carry these two spellings.
        assert_eq!(
            RoutineKind::parse("custom"),
            Some(RoutineKind::Custom),
            "bug: a row of kind `custom` no longer reads as a routine built with the agent"
        );
        assert_eq!(
            RoutineScope::parse("athlete"),
            Some(RoutineScope::Athlete),
            "bug: a row of scope `athlete` no longer reads as one athlete's"
        );
        assert_eq!(
            (RoutineKind::Custom.as_str(), RoutineScope::Athlete.as_str()),
            ("custom", "athlete"),
            "bug: a stored spelling changed under rows that carry it"
        );
    }

    #[test]
    fn the_baseline_nudge_reads_back_its_stored_spelling() {
        // Persisted: rows carry this spelling, and dravr-contremaitre's
        // routine events name it.
        assert_eq!(
            RoutineKind::parse("baseline_nudge"),
            Some(RoutineKind::BaselineNudge),
            "bug: a row of kind `baseline_nudge` no longer reads as the unusual-break routine"
        );
        assert_eq!(
            RoutineKind::BaselineNudge.as_str(),
            "baseline_nudge",
            "bug: the stored spelling changed under rows that carry it"
        );
        assert!(
            RoutineKind::BaselineNudge.listed_to_owner(),
            "bug: the unusual-break routine is hidden from the owner who must be able to stop it"
        );
    }

    #[test]
    fn a_group_digest_reads_back_its_stored_spellings_and_stays_out_of_the_list() {
        // Persisted: rows carry both spellings, and dravr-contremaitre's
        // routine events name them.
        assert_eq!(
            (
                RoutineKind::parse("group_digest"),
                RoutineScope::parse("group")
            ),
            (Some(RoutineKind::GroupDigest), Some(RoutineScope::Group)),
            "bug: a group's digest row no longer reads as one"
        );
        assert_eq!(
            (
                RoutineKind::GroupDigest.as_str(),
                RoutineScope::Group.as_str()
            ),
            ("group_digest", "group"),
            "bug: a stored spelling changed under rows that carry it"
        );
        assert!(
            !RoutineKind::GroupDigest.listed_to_owner(),
            "bug: a group's digest is listed among its owner's routines, with a pause the group's digest mode does not know"
        );
    }

    #[test]
    fn a_commitment_verdict_reads_back_its_stored_spelling_and_stays_out_of_the_list() {
        // Persisted: rows carry this spelling, and dravr-contremaitre's
        // routine events name it.
        assert_eq!(
            RoutineKind::parse("commitment_verdict"),
            Some(RoutineKind::CommitmentVerdict),
            "bug: a verdict row no longer reads as one"
        );
        assert_eq!(
            RoutineKind::CommitmentVerdict.as_str(),
            "commitment_verdict",
            "bug: the stored spelling changed under rows that carry it"
        );
        assert!(
            !RoutineKind::CommitmentVerdict.listed_to_owner(),
            "bug: the verdict routine is listed, with a pause the athlete does not have"
        );
    }

    #[test]
    fn an_outside_tool_is_served_what_its_owner_built_and_the_two_plain_built_ins() {
        let served: Vec<RoutineKind> = RoutineKind::ALL
            .into_iter()
            .filter(|kind| kind.served_outside())
            .collect();
        assert_eq!(
            served,
            [
                RoutineKind::CheckIn,
                RoutineKind::MorningBrief,
                RoutineKind::Custom
            ],
            "bug: a kind reached an outside AI tool that its owner was told only they see, or \
             one they control was hidden from it"
        );
        for kind in RoutineKind::ALL {
            assert!(
                kind.listed_to_owner() || !kind.served_outside(),
                "bug: {kind} is served to an outside tool though its owner is never shown it"
            );
        }
    }

    #[test]
    fn a_commitment_verdict_is_a_morning_matter() -> TestResult {
        let zone = montreal()?;
        let daily =
            Schedule::try_new(Weekdays::EVERY_DAY, COMMITMENT_VERDICT_HOUR).ok_or("no schedule")?;
        let window = RoutineKind::CommitmentVerdict.window();
        assert_eq!(
            daily.current_or_next(&zone, local(&zone, 2026, 11, 24, 11, 59)?, window),
            Some(local(&zone, 2026, 11, 24, 9, 0)?),
            "bug: a 09:00 verdict is no longer open at 11:59"
        );
        assert_eq!(
            daily.current_or_next(&zone, local(&zone, 2026, 11, 24, 12, 0)?, window),
            Some(local(&zone, 2026, 11, 25, 9, 0)?),
            "bug: a 09:00 verdict is still open at noon"
        );
        Ok(())
    }

    #[test]
    fn a_group_digest_due_at_eight_on_monday_is_open_until_twenty() -> TestResult {
        let zone = montreal()?;
        let monday = Schedule::try_new(Weekdays::of(&[Weekday::Mon]), GROUP_DIGEST_HOUR)
            .ok_or("no schedule")?;
        let window = RoutineKind::GroupDigest.window();
        // Monday 2026-11-30.
        let slot = local(&zone, 2026, 11, 30, 8, 0)?;
        assert_eq!(
            monday.current_or_next(&zone, local(&zone, 2026, 11, 30, 19, 59)?, window),
            Some(slot),
            "bug: a Monday digest is no longer open at 19:59"
        );
        assert_eq!(
            monday.current_or_next(&zone, local(&zone, 2026, 11, 30, 20, 0)?, window),
            Some(local(&zone, 2026, 12, 7, 8, 0)?),
            "bug: a Monday digest is still open at 20:00, or is caught up later that week"
        );
        assert_eq!(
            monday.current_or_next(&zone, local(&zone, 2026, 12, 1, 10, 0)?, window),
            Some(local(&zone, 2026, 12, 7, 8, 0)?),
            "bug: a Tuesday morning makes up a missed Monday"
        );
        Ok(())
    }

    #[test]
    fn a_custom_routine_set_late_is_dropped_two_hours_after_its_slot() -> TestResult {
        let zone = montreal()?;
        let late = Schedule::try_new(Weekdays::EVERY_DAY, 23).ok_or("no schedule")?;
        let window = RoutineKind::Custom.window();
        let before_one = local(&zone, 2026, 11, 25, 0, 59)?;
        assert_eq!(
            late.current_or_next(&zone, before_one, window),
            Some(local(&zone, 2026, 11, 24, 23, 0)?),
            "bug: a 23:00 routine is no longer open at 00:59"
        );
        let at_one = local(&zone, 2026, 11, 25, 1, 0)?;
        assert_eq!(
            late.current_or_next(&zone, at_one, window),
            Some(local(&zone, 2026, 11, 25, 23, 0)?),
            "bug: a 23:00 routine is still open at 01:00"
        );
        Ok(())
    }

    #[test]
    fn weekdays_round_trip_their_mask_and_refuse_bits_past_sunday() {
        let mwf = Weekdays::of(&[Weekday::Mon, Weekday::Wed, Weekday::Fri]);
        assert_eq!(
            mwf.bits(),
            0b001_0101,
            "bug: Monday is not bit 0 or Sunday not bit 6"
        );
        assert_eq!(
            Weekdays::from_bits(mwf.bits()),
            Some(mwf),
            "bug: a stored mask does not read back"
        );
        assert!(
            mwf.contains(Weekday::Wed) && !mwf.contains(Weekday::Tue),
            "bug: membership does not follow the mask"
        );
        assert_eq!(
            Weekdays::from_bits(0b1000_0000),
            None,
            "bug: a bit past Sunday was read as a day"
        );
        assert_eq!(
            Weekdays::of_cadence(CheckInCadence::Daily),
            Weekdays::EVERY_DAY,
            "bug: a daily cadence misses a day"
        );
        assert_eq!(
            Weekdays::of_cadence(CheckInCadence::ThreePerWeek),
            mwf,
            "bug: three a week is not Monday-Wednesday-Friday"
        );
        assert_eq!(
            Weekdays::of_cadence(CheckInCadence::Off),
            Weekdays::NONE,
            "bug: `off` posts on a day"
        );
    }

    #[test]
    fn a_schedule_that_can_never_fire_is_refused() {
        assert_eq!(
            Schedule::try_new(Weekdays::NONE, 8),
            None,
            "bug: a schedule with no day was built"
        );
        assert_eq!(
            Schedule::try_new(Weekdays::EVERY_DAY, 24),
            None,
            "bug: a schedule at hour 24 was built"
        );
        assert_eq!(
            Schedule::of_check_in(CheckInCadence::Off),
            None,
            "bug: `off` has a check-in schedule"
        );
    }

    #[test]
    fn nothing_fires_between_midnight_and_five() -> TestResult {
        let zone = montreal()?;
        for hour in 0..NO_WAKE_BEFORE_HOUR {
            let schedule = Schedule::try_new(Weekdays::EVERY_DAY, hour).ok_or("no schedule")?;
            let after = local(&zone, 2026, 11, 24, 12, 0)?;
            let next = schedule.next_after(&zone, after).ok_or("no next slot")?;
            assert_eq!(
                next,
                local(&zone, 2026, 11, 25, 5, 0)?,
                "bug: a routine set for {hour}:00 fires before 05:00"
            );
        }
        let seven = Schedule::try_new(Weekdays::EVERY_DAY, 7).ok_or("no schedule")?;
        assert_eq!(
            seven.firing_hour(),
            7,
            "bug: an hour past the quiet window was moved"
        );
        Ok(())
    }

    #[test]
    fn the_next_slot_is_on_the_recipients_own_clock_and_weekdays() -> TestResult {
        let zone = montreal()?;
        let monday_check_in = Schedule::of_check_in(CheckInCadence::Weekly).ok_or("no schedule")?;
        // Tuesday 2026-11-24, noon: the next Monday is 2026-11-30.
        let after = local(&zone, 2026, 11, 24, 12, 0)?;
        assert_eq!(
            monday_check_in.next_after(&zone, after),
            Some(local(&zone, 2026, 11, 30, 8, 0)?),
            "bug: the next slot is not the next Monday at 08:00 local"
        );
        // Strictly after: a firing at the slot looks for the following one.
        let slot = local(&zone, 2026, 11, 30, 8, 0)?;
        assert_eq!(
            monday_check_in.next_after(&zone, slot),
            Some(local(&zone, 2026, 12, 7, 8, 0)?),
            "bug: the slot itself was returned as the one after it"
        );
        Ok(())
    }

    #[test]
    fn a_slot_still_inside_its_window_is_current_and_one_past_it_is_not() -> TestResult {
        let zone = montreal()?;
        let daily = Schedule::of_check_in(CheckInCadence::Daily).ok_or("no schedule")?;
        let window = RoutineKind::CheckIn.window();
        let at_nine = local(&zone, 2026, 11, 24, 9, 30)?;
        assert_eq!(
            daily.current_or_next(&zone, at_nine, window),
            Some(local(&zone, 2026, 11, 24, 8, 0)?),
            "bug: a slot still inside its window is not the current one"
        );
        let at_noon = local(&zone, 2026, 11, 24, 12, 0)?;
        assert_eq!(
            daily.current_or_next(&zone, at_noon, window),
            Some(local(&zone, 2026, 11, 25, 8, 0)?),
            "bug: a slot past its window is still current"
        );
        Ok(())
    }

    #[test]
    fn a_slot_from_before_a_zone_move_is_not_held() -> TestResult {
        let montreal = montreal()?;
        let paris = Zone::from_name("Europe/Paris")?;
        let daily = Schedule::of_check_in(CheckInCadence::Daily).ok_or("no schedule")?;
        let slot = local(&montreal, 2026, 11, 24, 8, 0)?;
        assert!(
            daily.holds_slot(&montreal, slot),
            "bug: a slot computed on the recipient's clock is not held"
        );
        assert!(
            !daily.holds_slot(&paris, slot),
            "bug: a slot from the zone the recipient left is still held"
        );
        Ok(())
    }

    #[test]
    fn a_routine_set_inside_the_skipped_spring_hour_fires_at_five() -> TestResult {
        // 2026-03-08: Montreal skips 02:00–03:00; a 02:00 routine fires at 05:00 anyway.
        let zone = montreal()?;
        let two = Schedule::try_new(Weekdays::EVERY_DAY, 2).ok_or("no schedule")?;
        let date = CivilDate::from_ymd(2026, 3, 8)?;
        assert_eq!(
            two.slot_on(&zone, date),
            Some(local(&zone, 2026, 3, 8, 5, 0)?),
            "bug: the spring change dropped a slot that fires at 05:00"
        );
        Ok(())
    }
}
