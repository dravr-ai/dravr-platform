// ABOUTME: A routine its owner built with the agent: the instruction it runs, its stored settings, and its validated draft
// ABOUTME: One validation for the card that confirms a routine and the settings that change it, on either trigger

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Routines people build with the agent (carnet#1793).
//!
//! A custom routine is a stored instruction on a trigger: weekdays at an
//! hour, or an activity landing ([`RoutineTrigger`]). [`CustomDraft`] is the
//! one place a request for one is validated.

use dravr_tronc::dates::Timestamp;
use serde::{Deserialize, Serialize};

use super::event::ActivityFilter;
#[cfg(doc)]
use super::event::EVENT_MIN_MINUTES;
use super::{
    RoutineScope, RoutineTrigger, Schedule, Weekdays, DEFAULT_TITLE_CHARS, INSTRUCTION_CHARS,
    NO_WAKE_BEFORE_HOUR, TITLE_MAX_CHARS,
};

/// What a routine built with the agent runs when it fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomRoutine {
    /// The instruction its owner agreed with the agent, run as written.
    pub instruction: String,
    /// What its owner calls it.
    pub title: String,
    /// Its job is to ask its owner a question: a reply that asks one is
    /// posted whether or not the turn read any data.
    pub asks: bool,
    /// Push its owner's phone when the reply lands in the app.
    pub push: bool,
    /// Where the count of its unanswered posts starts, and what its owner
    /// said when asked whether to change it.
    pub review: Review,
}

/// Where the count of a routine's unanswered posts starts, and what its
/// owner said when the platform offered to change it (carnet#1793).
///
/// Kept on the routine, so it goes with the routine: deleted with it,
/// exported with it. No tally of posts is stored here; the count is worked
/// out from the routine's runs each time it is about to fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Review {
    /// Posts are counted after this instant, in epoch milliseconds: when its
    /// owner last changed, paused or resumed it, or when the last offer was
    /// made. Absent on a routine nobody touched since it was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    /// An offer was made at `since_ms` and has no answer yet.
    #[serde(default, skip_serializing_if = "is_false")]
    pub open: bool,
    /// Offers made and left unanswered since its owner last touched it.
    #[serde(default, skip_serializing_if = "is_default")]
    pub offers: u8,
    /// Its owner pressed Keep: a change is never offered for it again.
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep: bool,
}

impl Review {
    /// Whether nothing was ever recorded: such a review is left out of the
    /// stored settings.
    #[must_use]
    pub fn is_untouched(&self) -> bool {
        *self == Self::default()
    }

    /// The instant posts are counted after; `None` counts every post.
    #[must_use]
    pub fn since(&self) -> Option<Timestamp> {
        self.since_ms
            .and_then(|ms| Timestamp::from_epoch_millis(ms).ok())
    }

    /// The review of a routine its owner changed, paused or resumed at `at`:
    /// the count starts over and no offer waits. A Keep is kept: it holds
    /// for the life of the routine, whatever is edited later.
    #[must_use]
    pub fn restarted(self, at: Timestamp) -> Self {
        Self {
            since_ms: Some(at.epoch_millis()),
            open: false,
            offers: 0,
            keep: self.keep,
        }
    }

    /// The review once an offer was made at `at`: it waits for an answer,
    /// and the next one needs as many unanswered posts again.
    #[must_use]
    pub fn offered(self, at: Timestamp) -> Self {
        Self {
            since_ms: Some(at.epoch_millis()),
            open: true,
            offers: self.offers.saturating_add(1),
            keep: self.keep,
        }
    }

    /// The review once the waiting offer was answered or lapsed: nothing
    /// waits. The count and the offers made stay as they were.
    #[must_use]
    pub const fn closed(self) -> Self {
        Self {
            open: false,
            ..self
        }
    }

    /// The review once its owner pressed Keep.
    #[must_use]
    pub const fn kept(self) -> Self {
        Self {
            open: false,
            keep: true,
            ..self
        }
    }
}

/// The stored `settings` of a routine built with the agent, as JSON. `asks`
/// and `push` are left out at their defaults (no, yes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomSettings {
    /// What its owner calls it.
    pub title: String,
    /// Whether its job is to ask its owner a question.
    #[serde(default, skip_serializing_if = "is_false")]
    pub asks: bool,
    /// Whether a reply landing in the app pushes its owner's phone.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub push: bool,
    /// Which landed activities fire it, for a routine that fires when an
    /// activity lands; absent on a scheduled one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<ActivityFilter>,
    /// Where the count of its unanswered posts starts and what its owner
    /// answered; left out until something is recorded. A binary from before
    /// change offers ignores it.
    #[serde(default, skip_serializing_if = "Review::is_untouched")]
    pub review: Review,
}

// serde hands `skip_serializing_if` a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(flag: &bool) -> bool {
    !*flag
}

// serde hands `skip_serializing_if` a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_true(flag: &bool) -> bool {
    *flag
}

const fn yes() -> bool {
    true
}

/// Whether `value` is its type's default, which the stored settings leave
/// out. serde hands `skip_serializing_if` a reference.
fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// Why a routine its owner asked for cannot be one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DraftRefusal {
    /// It names no day of the week.
    NoDay,
    /// Its hour is before [`NO_WAKE_BEFORE_HOUR`] or past 23.
    HourOutOfRange,
    /// Its instruction is shorter than [`INSTRUCTION_CHARS`] allows.
    InstructionTooShort,
    /// Its instruction is longer than [`INSTRUCTION_CHARS`] allows.
    InstructionTooLong,
    /// Its instruction or title carries a control character or a code fence:
    /// neither is something a person asks for, and a fence could close the
    /// block a model wrote the routine in.
    NotPlainText,
    /// Its title is longer than [`TITLE_MAX_CHARS`].
    TitleTooLong,
    /// It is about someone else, and its owner reads nobody else's data:
    /// they coach no group, or their coach access is off.
    ScopeUnavailable,
    /// It is about someone else and is built to ask a question: only a
    /// routine about its owner may post ungrounded.
    AsksAboutOthers,
    /// Its activity filter names a sport with no family of its own, or a
    /// shortest activity outside [`EVENT_MIN_MINUTES`].
    FilterOutOfRange,
    /// It asks for both a schedule and an activity trigger, or for the
    /// setting of the trigger it does not have: a routine fires on one, set
    /// when it is created.
    TriggerMixed,
}

/// A routine as its owner may ask for one: validated once, used by the card
/// that confirms it and by the settings that change it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomDraft {
    trigger: RoutineTrigger,
    instruction: String,
    title: String,
    scope: RoutineScope,
    asks: bool,
    push: bool,
}

impl CustomDraft {
    /// The routine that runs `instruction` on `days` at `hour` of its owner's
    /// clock, titled `title` or, with none, by the start of its instruction.
    /// It pushes its owner's phone until [`Self::pushing`] says otherwise.
    ///
    /// # Errors
    ///
    /// The first rule the request breaks: an hour outside
    /// [`NO_WAKE_BEFORE_HOUR`] to 23, no day, an instruction outside
    /// [`INSTRUCTION_CHARS`] once its whitespace is collapsed, text carrying a
    /// control character or a code fence, a title past [`TITLE_MAX_CHARS`],
    /// or a routine about someone else that is built to ask a question.
    pub fn try_new(
        days: Weekdays,
        hour: u32,
        instruction: &str,
        title: Option<&str>,
        scope: RoutineScope,
        asks: bool,
    ) -> Result<Self, DraftRefusal> {
        if !(NO_WAKE_BEFORE_HOUR..24).contains(&hour) {
            return Err(DraftRefusal::HourOutOfRange);
        }
        let schedule = Schedule::try_new(days, hour).ok_or(DraftRefusal::NoDay)?;
        Self::worded(
            RoutineTrigger::Schedule(schedule),
            instruction,
            title,
            scope,
            asks,
        )
    }

    /// The routine that runs `instruction` each time an activity `filter`
    /// lets through lands for its owner, titled as [`Self::try_new`] titles
    /// one.
    ///
    /// # Errors
    ///
    /// The first rule the request breaks, as [`Self::try_new`] names them for
    /// the instruction and the title, and a routine about someone else that
    /// asks a question. An activity fires a routine about its owner, about
    /// one athlete or about the roster alike.
    pub fn try_after_activity(
        filter: ActivityFilter,
        instruction: &str,
        title: Option<&str>,
        scope: RoutineScope,
        asks: bool,
    ) -> Result<Self, DraftRefusal> {
        Self::worded(
            RoutineTrigger::ActivityLanded(filter),
            instruction,
            title,
            scope,
            asks,
        )
    }

    /// The draft firing on `trigger`, once its words and its scope pass.
    fn worded(
        trigger: RoutineTrigger,
        instruction: &str,
        title: Option<&str>,
        scope: RoutineScope,
        asks: bool,
    ) -> Result<Self, DraftRefusal> {
        let instruction = plain_text(instruction)?;
        let length = instruction.chars().count();
        if length < *INSTRUCTION_CHARS.start() {
            return Err(DraftRefusal::InstructionTooShort);
        }
        if length > *INSTRUCTION_CHARS.end() {
            return Err(DraftRefusal::InstructionTooLong);
        }
        let title = match title.map(plain_text).transpose()? {
            Some(title) if !title.is_empty() => title,
            _ => instruction.chars().take(DEFAULT_TITLE_CHARS).collect(),
        };
        if title.chars().count() > TITLE_MAX_CHARS {
            return Err(DraftRefusal::TitleTooLong);
        }
        if scope != RoutineScope::Me && asks {
            return Err(DraftRefusal::AsksAboutOthers);
        }
        Ok(Self {
            trigger,
            instruction,
            title,
            scope,
            asks,
            push: true,
        })
    }

    /// The same routine, pushing its owner's phone or not.
    #[must_use]
    pub const fn pushing(mut self, push: bool) -> Self {
        self.push = push;
        self
    }

    /// What makes it fire.
    #[must_use]
    pub const fn trigger(&self) -> RoutineTrigger {
        self.trigger
    }

    /// What it runs, with its whitespace collapsed.
    #[must_use]
    pub fn instruction(&self) -> &str {
        &self.instruction
    }

    /// Whom it speaks about.
    #[must_use]
    pub const fn scope(&self) -> RoutineScope {
        self.scope
    }

    /// Its title, whether it asks a question, whether it pushes and, for a
    /// routine that fires when an activity lands, its filter, as the
    /// routine's row stores them. Its review is untouched: a draft is a
    /// routine nobody was asked about yet, and a change carries the stored
    /// one over itself.
    #[must_use]
    pub fn settings(&self) -> CustomSettings {
        CustomSettings {
            title: self.title.clone(),
            asks: self.asks,
            push: self.push,
            on: self.trigger.filter(),
            review: Review::default(),
        }
    }
}

/// `text` on one line, its runs of whitespace collapsed to single spaces.
///
/// # Errors
///
/// [`DraftRefusal::NotPlainText`] when it carries a control character other
/// than whitespace, or three backticks in a row.
fn plain_text(text: &str) -> Result<String, DraftRefusal> {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().any(char::is_control) || collapsed.contains("```") {
        return Err(DraftRefusal::NotPlainText);
    }
    Ok(collapsed)
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;
    use crate::models::SportFamily;

    type TestResult = Result<(), Box<dyn Error>>;

    fn draft(hour: u32, days: Weekdays, instruction: &str) -> Result<CustomDraft, DraftRefusal> {
        CustomDraft::try_new(days, hour, instruction, None, RoutineScope::Me, false)
    }

    const INSTRUCTION: &str = "Ask me how my legs feel this morning.";

    #[test]
    fn a_draft_outside_five_to_twenty_three_or_with_no_day_is_refused() {
        for hour in [4, 24] {
            assert_eq!(
                draft(hour, Weekdays::EVERY_DAY, INSTRUCTION),
                Err(DraftRefusal::HourOutOfRange),
                "bug: a routine was accepted at {hour}:00"
            );
        }
        for hour in [5, 23] {
            let accepted = draft(hour, Weekdays::EVERY_DAY, INSTRUCTION);
            assert_eq!(
                accepted.map(|draft| draft.trigger()),
                Ok(RoutineTrigger::Schedule(
                    Schedule::try_new(Weekdays::EVERY_DAY, hour)
                        .expect("bug: a whole hour is no schedule")
                )),
                "bug: a routine at {hour}:00 was refused or moved"
            );
        }
        assert_eq!(
            draft(7, Weekdays::NONE, INSTRUCTION),
            Err(DraftRefusal::NoDay),
            "bug: a routine with no day was accepted"
        );
    }

    #[test]
    fn an_instruction_is_kept_at_its_bounds_and_refused_past_them() {
        let of = |chars: usize| "é".repeat(chars);
        assert_eq!(
            draft(7, Weekdays::EVERY_DAY, &of(9)),
            Err(DraftRefusal::InstructionTooShort),
            "bug: a 9-character instruction was accepted"
        );
        assert_eq!(
            draft(7, Weekdays::EVERY_DAY, &of(501)),
            Err(DraftRefusal::InstructionTooLong),
            "bug: a 501-character instruction was accepted"
        );
        for chars in [10, 500] {
            let kept = draft(7, Weekdays::EVERY_DAY, &of(chars));
            assert_eq!(
                kept.map(|draft| draft.instruction().chars().count()),
                Ok(chars),
                "bug: a {chars}-character instruction was refused or cut"
            );
        }
        // Counted once whitespace is collapsed: padding buys no length.
        assert_eq!(
            draft(7, Weekdays::EVERY_DAY, "  a  b \n c   d  "),
            Err(DraftRefusal::InstructionTooShort),
            "bug: whitespace counted toward an instruction's length"
        );
    }

    #[test]
    fn an_instruction_that_is_not_plain_text_is_refused() {
        for text in [
            "Ask me how I slept ``` and stop.",
            "Ask me how I slept\u{1b}[2J tonight.",
        ] {
            assert_eq!(
                draft(7, Weekdays::EVERY_DAY, text),
                Err(DraftRefusal::NotPlainText),
                "bug: an instruction carrying a fence or a control character was accepted"
            );
        }
        let lines = draft(7, Weekdays::EVERY_DAY, "Ask me how I slept,\nthen stop.");
        assert_eq!(
            lines.as_ref().map(CustomDraft::instruction),
            Ok("Ask me how I slept, then stop."),
            "bug: a line break was not collapsed to a space"
        );
    }

    #[test]
    fn a_draft_is_titled_by_its_owner_or_by_the_start_of_its_instruction() {
        let long = "Review my last seven days and tell me the one thing to focus on.";
        let untitled = draft(18, Weekdays::EVERY_DAY, long).map(|draft| draft.settings());
        assert_eq!(
            untitled.map(|settings| settings.title),
            Ok("Review my last seven days and tell me th".to_owned()),
            "bug: an untitled routine is not named by its first 40 characters"
        );
        let titled = |title: &str| {
            CustomDraft::try_new(
                Weekdays::EVERY_DAY,
                18,
                long,
                Some(title),
                RoutineScope::Me,
                true,
            )
            .map(|draft| draft.settings())
        };
        assert_eq!(
            titled(&"t".repeat(60)).map(|settings| settings.title.chars().count()),
            Ok(60),
            "bug: a 60-character title was refused or cut"
        );
        assert_eq!(
            titled(&"t".repeat(61)),
            Err(DraftRefusal::TitleTooLong),
            "bug: a 61-character title was accepted"
        );
    }

    #[test]
    fn a_routine_about_an_athlete_is_a_draft_and_one_that_asks_is_not() {
        for scope in [RoutineScope::Athlete, RoutineScope::Roster] {
            let reports =
                CustomDraft::try_new(Weekdays::EVERY_DAY, 7, INSTRUCTION, None, scope, false);
            assert_eq!(
                reports.map(|draft| draft.scope()),
                Ok(scope),
                "bug: a routine about someone else was refused or lost its scope: {scope:?}"
            );
            assert_eq!(
                CustomDraft::try_new(Weekdays::EVERY_DAY, 7, INSTRUCTION, None, scope, true),
                Err(DraftRefusal::AsksAboutOthers),
                "bug: a routine about someone else may ask a question: {scope:?}"
            );
        }
        let own = CustomDraft::try_new(
            Weekdays::EVERY_DAY,
            7,
            INSTRUCTION,
            None,
            RoutineScope::Me,
            true,
        );
        assert_eq!(
            own.map(|draft| draft.settings().asks),
            Ok(true),
            "bug: a routine about its owner may no longer ask a question"
        );
    }

    #[test]
    fn an_activity_fires_a_routine_about_an_athlete_or_the_roster_that_reports() {
        let filter = ActivityFilter::try_new(Some(SportFamily::Cycling), Some(90))
            .expect("bug: a ride of 90 minutes or more was refused as a filter");
        for scope in [RoutineScope::Athlete, RoutineScope::Roster] {
            let reports = CustomDraft::try_after_activity(filter, INSTRUCTION, None, scope, false);
            assert_eq!(
                reports.map(|draft| (draft.scope(), draft.trigger())),
                Ok((scope, RoutineTrigger::ActivityLanded(filter))),
                "bug: a routine about someone else that follows an activity was refused, or \
                 lost its scope or its filter: {scope:?}"
            );
            assert_eq!(
                CustomDraft::try_after_activity(filter, INSTRUCTION, None, scope, true),
                Err(DraftRefusal::AsksAboutOthers),
                "bug: a routine about someone else that follows an activity may ask a \
                 question: {scope:?}"
            );
        }
    }

    #[test]
    fn stored_settings_leave_out_the_defaults_and_read_them_back() -> TestResult {
        let quiet = draft(7, Weekdays::EVERY_DAY, INSTRUCTION)
            .map_err(|refusal| format!("{refusal:?}"))?
            .settings();
        let stored = serde_json::to_string(&quiet)?;
        assert!(
            !stored.contains("asks") && !stored.contains("push"),
            "bug: a default was written to the row: {stored}"
        );
        let read: CustomSettings = serde_json::from_str(&stored)?;
        assert_eq!(
            (read.asks, read.push),
            (false, true),
            "bug: an absent flag does not read back as its default"
        );
        let silent = CustomSettings {
            asks: true,
            push: false,
            ..quiet
        };
        let read: CustomSettings = serde_json::from_str(&serde_json::to_string(&silent)?)?;
        assert_eq!(
            read, silent,
            "bug: a routine that asks and does not push reads back otherwise"
        );
        Ok(())
    }

    #[test]
    fn settings_without_a_review_read_as_untouched_and_write_none() -> TestResult {
        // A row written before change offers: no `review` key at all.
        let read: CustomSettings = serde_json::from_str(r#"{"title":"Legs check","asks":true}"#)?;
        assert!(
            read.review.is_untouched(),
            "bug: a row with no review reads back with one: {:?}",
            read.review
        );
        assert_eq!(
            read.review.since(),
            None,
            "bug: an untouched review starts its count somewhere"
        );
        let stored = serde_json::to_string(&read)?;
        assert!(
            !stored.contains("review"),
            "bug: an untouched review was written to the row: {stored}"
        );
        Ok(())
    }

    #[test]
    fn a_review_survives_the_settings_round_trip() -> TestResult {
        let at = Timestamp::from_epoch_millis(1_800_000_000_000)?;
        let offered = Review::default().offered(at).offered(at);
        let settings = CustomSettings {
            review: offered.kept(),
            ..draft(7, Weekdays::EVERY_DAY, INSTRUCTION)
                .map_err(|refusal| format!("{refusal:?}"))?
                .settings()
        };
        let read: CustomSettings = serde_json::from_str(&serde_json::to_string(&settings)?)?;
        assert_eq!(
            read.review,
            Review {
                since_ms: Some(1_800_000_000_000),
                open: false,
                offers: 2,
                keep: true,
            },
            "bug: a review does not read back as it was stored"
        );
        assert_eq!(
            read.review.since(),
            Some(at),
            "bug: a stored review does not start its count where it was told to"
        );
        // An edit restarts the count and forgets the offers, never the Keep.
        let later = Timestamp::from_epoch_millis(1_800_000_600_000)?;
        assert_eq!(
            read.review.restarted(later),
            Review {
                since_ms: Some(1_800_000_600_000),
                open: false,
                offers: 0,
                keep: true,
            },
            "bug: an edit kept the offers made, or lost the Keep"
        );
        assert!(
            offered.open && !offered.closed().open && offered.closed().offers == 2,
            "bug: a closed offer still waits, or its count was lost"
        );
        Ok(())
    }

    #[test]
    fn a_draft_after_an_activity_carries_its_filter_and_no_schedule() {
        let filter = ActivityFilter::try_new(Some(SportFamily::Cycling), Some(90))
            .expect("bug: a ride of 90 minutes or more was refused as a filter");
        let event =
            CustomDraft::try_after_activity(filter, INSTRUCTION, None, RoutineScope::Me, false)
                .expect("bug: a routine after an activity was refused");
        assert_eq!(
            event.trigger(),
            RoutineTrigger::ActivityLanded(filter),
            "bug: a routine after an activity does not fire on its filter"
        );
        assert_eq!(
            event.settings().on,
            Some(filter),
            "bug: the filter is not written to the routine's settings"
        );
        let scheduled = draft(7, Weekdays::EVERY_DAY, INSTRUCTION)
            .expect("bug: a daily 07:00 routine was refused");
        assert_eq!(
            scheduled.settings().on,
            None,
            "bug: a scheduled routine stores an activity filter"
        );
        assert_eq!(
            CustomDraft::try_after_activity(filter, "too short", None, RoutineScope::Me, false),
            Err(DraftRefusal::InstructionTooShort),
            "bug: a routine after an activity skipped the instruction's bounds"
        );
    }
}
