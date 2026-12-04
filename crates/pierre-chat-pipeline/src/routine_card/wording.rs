// ABOUTME: The routine card's words: its summary, its days phrase, and the line that replaces a refused draft
// ABOUTME: Every sentence is a catalogue string rendered in the owner's language; nothing here decides anything

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{Weekday, Zone};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_ROUTINES_CARD_ASKS, KEY_ROUTINES_CARD_EVENT_NOTE,
    KEY_ROUTINES_CARD_EVENT_NOTE_ATHLETE, KEY_ROUTINES_CARD_EVENT_NOTE_ROSTER,
    KEY_ROUTINES_CARD_HEADING_CHANGE, KEY_ROUTINES_CARD_HEADING_CREATE, KEY_ROUTINES_CARD_PENDING,
    KEY_ROUTINES_CARD_READS_NOTE, KEY_ROUTINES_CARD_REFUSED_COACH_ASK,
    KEY_ROUTINES_CARD_REFUSED_DAYS, KEY_ROUTINES_CARD_REFUSED_EVENT,
    KEY_ROUTINES_CARD_REFUSED_HOUR, KEY_ROUTINES_CARD_REFUSED_INSTRUCTION,
    KEY_ROUTINES_CARD_REFUSED_MIXED, KEY_ROUTINES_CARD_REFUSED_SCOPE,
    KEY_ROUTINES_CARD_REFUSED_TITLE, KEY_ROUTINES_CARD_WHAT, KEY_ROUTINES_CARD_WHEN,
    KEY_ROUTINES_CARD_WHEN_EVENT, KEY_ROUTINES_CARD_WHERE, KEY_ROUTINES_CARD_WHERE_ATHLETE,
    KEY_ROUTINES_CARD_WHERE_ROSTER_EVENT, KEY_ROUTINES_CARD_WHO_ATHLETE, KEY_ROUTINES_CARD_WHO_ME,
    KEY_ROUTINES_CARD_WHO_ROSTER, KEY_ROUTINES_CARD_WHO_ROSTER_EVENT, KEY_ROUTINES_DAYS_EVERY_DAY,
    KEY_ROUTINES_DAYS_FRI, KEY_ROUTINES_DAYS_MON, KEY_ROUTINES_DAYS_SAT, KEY_ROUTINES_DAYS_SUN,
    KEY_ROUTINES_DAYS_THU, KEY_ROUTINES_DAYS_TUE, KEY_ROUTINES_DAYS_WED,
    KEY_ROUTINES_DAYS_WEEKDAYS, KEY_ROUTINES_DAYS_WEEKENDS, KEY_ROUTINES_EVENT_ANY,
    KEY_ROUTINES_EVENT_ANY_ATHLETE, KEY_ROUTINES_EVENT_ANY_MIN, KEY_ROUTINES_EVENT_CYCLING,
    KEY_ROUTINES_EVENT_CYCLING_ATHLETE, KEY_ROUTINES_EVENT_CYCLING_MIN, KEY_ROUTINES_EVENT_RUNNING,
    KEY_ROUTINES_EVENT_RUNNING_ATHLETE, KEY_ROUTINES_EVENT_RUNNING_MIN,
    KEY_ROUTINES_EVENT_SWIMMING, KEY_ROUTINES_EVENT_SWIMMING_ATHLETE,
    KEY_ROUTINES_EVENT_SWIMMING_MIN,
};
use pierre_core::models::{
    ActivityFilter, DraftRefusal, RoutineScope, SportFamily, Weekdays, EVENT_MIN_MINUTES,
    INSTRUCTION_CHARS, ROSTER_ROUTINE_ATHLETES, TITLE_MAX_CHARS,
};
use pierre_core::untrusted::{display_line, ROSTER_NAME_MAX_CHARS};

use super::{Offer, ParkedDraft};
use crate::stages::routine_draft::{WEEKDAYS, WEEKEND};

/// The line that replaces a card `refusal` denies, quoting the bound the
/// draft enforces where it has one.
pub(super) fn refusal_line(
    strings: &MessagingStringsRegistry,
    locale: &str,
    refusal: DraftRefusal,
) -> String {
    match refusal {
        DraftRefusal::NoDay => strings.get(KEY_ROUTINES_CARD_REFUSED_DAYS, locale),
        DraftRefusal::HourOutOfRange => strings.get(KEY_ROUTINES_CARD_REFUSED_HOUR, locale),
        DraftRefusal::InstructionTooShort
        | DraftRefusal::InstructionTooLong
        | DraftRefusal::NotPlainText => strings.render(
            KEY_ROUTINES_CARD_REFUSED_INSTRUCTION,
            locale,
            &[
                &INSTRUCTION_CHARS.start().to_string(),
                &INSTRUCTION_CHARS.end().to_string(),
            ],
        ),
        DraftRefusal::ScopeUnavailable => strings.get(KEY_ROUTINES_CARD_REFUSED_SCOPE, locale),
        DraftRefusal::TitleTooLong => strings.render(
            KEY_ROUTINES_CARD_REFUSED_TITLE,
            locale,
            &[&TITLE_MAX_CHARS.to_string()],
        ),
        DraftRefusal::FilterOutOfRange => strings.render(
            KEY_ROUTINES_CARD_REFUSED_EVENT,
            locale,
            &[
                &EVENT_MIN_MINUTES.start().to_string(),
                &EVENT_MIN_MINUTES.end().to_string(),
            ],
        ),
        DraftRefusal::TriggerMixed => strings.get(KEY_ROUTINES_CARD_REFUSED_MIXED, locale),
        DraftRefusal::AsksAboutOthers => strings.get(KEY_ROUTINES_CARD_REFUSED_COACH_ASK, locale),
    }
}

/// How `filter` reads in a sentence: "after every ride of 90 minutes or
/// more". One whole string per sport, with or without a shortest time, so no
/// language has to agree an article with a sport's name.
///
/// A phrase without a shortest time says whose activity it is: "you sync"
/// for a routine about its owner, "they sync" for one about someone else
/// (`scope`).
pub(super) fn event_phrase(
    strings: &MessagingStringsRegistry,
    locale: &str,
    filter: ActivityFilter,
    scope: RoutineScope,
) -> String {
    let own = scope == RoutineScope::Me;
    let (plain, timed) = match filter.sport() {
        Some(SportFamily::Running) if own => {
            (KEY_ROUTINES_EVENT_RUNNING, KEY_ROUTINES_EVENT_RUNNING_MIN)
        }
        Some(SportFamily::Running) => (
            KEY_ROUTINES_EVENT_RUNNING_ATHLETE,
            KEY_ROUTINES_EVENT_RUNNING_MIN,
        ),
        Some(SportFamily::Cycling) if own => {
            (KEY_ROUTINES_EVENT_CYCLING, KEY_ROUTINES_EVENT_CYCLING_MIN)
        }
        Some(SportFamily::Cycling) => (
            KEY_ROUTINES_EVENT_CYCLING_ATHLETE,
            KEY_ROUTINES_EVENT_CYCLING_MIN,
        ),
        Some(SportFamily::Swimming) if own => {
            (KEY_ROUTINES_EVENT_SWIMMING, KEY_ROUTINES_EVENT_SWIMMING_MIN)
        }
        Some(SportFamily::Swimming) => (
            KEY_ROUTINES_EVENT_SWIMMING_ATHLETE,
            KEY_ROUTINES_EVENT_SWIMMING_MIN,
        ),
        // A filter never holds the family of sports with none of their own.
        Some(SportFamily::Other) | None if own => {
            (KEY_ROUTINES_EVENT_ANY, KEY_ROUTINES_EVENT_ANY_MIN)
        }
        Some(SportFamily::Other) | None => {
            (KEY_ROUTINES_EVENT_ANY_ATHLETE, KEY_ROUTINES_EVENT_ANY_MIN)
        }
    };
    filter.min_minutes().map_or_else(
        || strings.get(plain, locale),
        |minutes| strings.render(timed, locale, &[&minutes.to_string()]),
    )
}

/// How `days` read in a sentence: every day, on weekdays, on weekends, or
/// the days by name.
pub(super) fn days_phrase(
    strings: &MessagingStringsRegistry,
    locale: &str,
    days: Weekdays,
) -> String {
    const NAMED: [(Weekday, &str); 7] = [
        (Weekday::Mon, KEY_ROUTINES_DAYS_MON),
        (Weekday::Tue, KEY_ROUTINES_DAYS_TUE),
        (Weekday::Wed, KEY_ROUTINES_DAYS_WED),
        (Weekday::Thu, KEY_ROUTINES_DAYS_THU),
        (Weekday::Fri, KEY_ROUTINES_DAYS_FRI),
        (Weekday::Sat, KEY_ROUTINES_DAYS_SAT),
        (Weekday::Sun, KEY_ROUTINES_DAYS_SUN),
    ];
    if days == Weekdays::EVERY_DAY {
        return strings.get(KEY_ROUTINES_DAYS_EVERY_DAY, locale);
    }
    if days == Weekdays::of(&WEEKDAYS) {
        return strings.get(KEY_ROUTINES_DAYS_WEEKDAYS, locale);
    }
    if days == Weekdays::of(&WEEKEND) {
        return strings.get(KEY_ROUTINES_DAYS_WEEKENDS, locale);
    }
    NAMED
        .iter()
        .filter(|(day, _)| days.contains(*day))
        .map(|(_, key)| strings.get(key, locale))
        .collect::<Vec<_>>()
        .join(", ")
}

/// An hour of the day as a card writes it: `07:00`.
pub(super) fn clock(hour: u32) -> String {
    format!("{hour:02}:00")
}

/// The card's summary: what would run, when, for whom, where it posts, and
/// that nothing runs until it is confirmed.
///
/// The instruction is printed in full: it is what its owner agrees to. A
/// routine an activity fires says
/// after which activities in place of its days and hour, and that it runs
/// once per activity and stays quiet when its owner is busy.
///
/// A routine about someone else names them (`athlete`, the roster name of
/// the athlete it is about), says where it posts, and that it reads only
/// what each athlete shares when it runs. It says nothing of what anyone
/// shares now. One an activity fires is about one athlete at each firing,
/// the roster's included, posts in its owner's thread about them, and runs
/// at most once a day for each.
pub(super) fn summary(
    strings: &MessagingStringsRegistry,
    locale: &str,
    draft: &ParkedDraft,
    athlete: Option<&str>,
    zone: &Zone,
) -> String {
    let athlete = display_line(athlete.unwrap_or_default(), ROSTER_NAME_MAX_CHARS);
    let (who, place) = match draft.scope {
        // A draft is never a group's ([`ParkedDraft::about`] makes none).
        RoutineScope::Me | RoutineScope::Group => (
            strings.get(KEY_ROUTINES_CARD_WHO_ME, locale),
            strings.get(KEY_ROUTINES_CARD_WHERE, locale),
        ),
        RoutineScope::Athlete => (
            strings.render(KEY_ROUTINES_CARD_WHO_ATHLETE, locale, &[&athlete]),
            strings.render(KEY_ROUTINES_CARD_WHERE_ATHLETE, locale, &[&athlete]),
        ),
        RoutineScope::Roster if draft.event.is_some() => (
            strings.get(KEY_ROUTINES_CARD_WHO_ROSTER_EVENT, locale),
            strings.get(KEY_ROUTINES_CARD_WHERE_ROSTER_EVENT, locale),
        ),
        RoutineScope::Roster => (
            strings.render(
                KEY_ROUTINES_CARD_WHO_ROSTER,
                locale,
                &[&ROSTER_ROUTINE_ATHLETES.to_string()],
            ),
            strings.get(KEY_ROUTINES_CARD_WHERE, locale),
        ),
    };
    let heading = match draft.offer() {
        Offer::Create => KEY_ROUTINES_CARD_HEADING_CREATE,
        Offer::Change => KEY_ROUTINES_CARD_HEADING_CHANGE,
    };
    let when = draft.event.map_or_else(
        || {
            strings.render(
                KEY_ROUTINES_CARD_WHEN,
                locale,
                &[
                    &days_phrase(strings, locale, draft.weekdays()),
                    &clock(draft.hour),
                    zone.name(),
                ],
            )
        },
        |filter| {
            strings.render(
                KEY_ROUTINES_CARD_WHEN_EVENT,
                locale,
                &[&event_phrase(strings, locale, filter, draft.scope)],
            )
        },
    );
    let mut lines = vec![
        strings.render(heading, locale, &[&draft.title]),
        when,
        who,
        strings.render(KEY_ROUTINES_CARD_WHAT, locale, &[&draft.instruction]),
        place,
    ];
    if draft.scope != RoutineScope::Me {
        lines.push(strings.get(KEY_ROUTINES_CARD_READS_NOTE, locale));
    }
    if draft.asks {
        lines.push(strings.get(KEY_ROUTINES_CARD_ASKS, locale));
    }
    if draft.event.is_some() {
        let note = match draft.scope {
            RoutineScope::Me | RoutineScope::Group => KEY_ROUTINES_CARD_EVENT_NOTE,
            RoutineScope::Athlete => KEY_ROUTINES_CARD_EVENT_NOTE_ATHLETE,
            RoutineScope::Roster => KEY_ROUTINES_CARD_EVENT_NOTE_ROSTER,
        };
        lines.push(strings.get(note, locale));
    }
    lines.push(strings.get(KEY_ROUTINES_CARD_PENDING, locale));
    lines.retain(|line| !line.trim().is_empty());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use pierre_core::models::SUPPORTED_LOCALES;
    use uuid::Uuid;

    use super::super::Cue;
    use super::*;

    /// A registry holding each key's own name as its words, with its
    /// placeholders after it, so a test reads which key rendered and with
    /// what.
    fn strings() -> MessagingStringsRegistry {
        let registry = MessagingStringsRegistry::new();
        let keyed = [
            (KEY_ROUTINES_CARD_HEADING_CREATE, "create {0}"),
            (KEY_ROUTINES_CARD_HEADING_CHANGE, "change {0}"),
            (KEY_ROUTINES_CARD_WHEN, "when {0} at {1} ({2})"),
            (KEY_ROUTINES_CARD_WHO_ME, "who me"),
            (KEY_ROUTINES_CARD_WHO_ATHLETE, "who {0}"),
            (KEY_ROUTINES_CARD_WHO_ROSTER, "who roster up to {0}"),
            (KEY_ROUTINES_CARD_WHERE_ATHLETE, "where thread {0}"),
            (KEY_ROUTINES_CARD_READS_NOTE, "reads note"),
            (KEY_ROUTINES_CARD_WHAT, "what {0}"),
            (KEY_ROUTINES_CARD_WHERE, "where"),
            (KEY_ROUTINES_CARD_ASKS, "asks"),
            (KEY_ROUTINES_CARD_PENDING, "pending"),
            (KEY_ROUTINES_DAYS_EVERY_DAY, "every day"),
            (KEY_ROUTINES_DAYS_WEEKDAYS, "weekdays"),
            (KEY_ROUTINES_DAYS_WEEKENDS, "weekends"),
            (KEY_ROUTINES_DAYS_MON, "Mon"),
            (KEY_ROUTINES_DAYS_WED, "Wed"),
            (KEY_ROUTINES_DAYS_SUN, "Sun"),
            (KEY_ROUTINES_CARD_REFUSED_INSTRUCTION, "between {0} and {1}"),
            (KEY_ROUTINES_CARD_REFUSED_TITLE, "title at most {0}"),
            (KEY_ROUTINES_CARD_WHEN_EVENT, "when {0}"),
            (KEY_ROUTINES_CARD_EVENT_NOTE, "once per activity"),
            (KEY_ROUTINES_CARD_REFUSED_EVENT, "minutes {0} to {1}"),
            (KEY_ROUTINES_CARD_REFUSED_MIXED, "one trigger"),
            (KEY_ROUTINES_EVENT_ANY, "after any"),
            (KEY_ROUTINES_EVENT_ANY_MIN, "after any of {0}"),
            (KEY_ROUTINES_EVENT_RUNNING, "after a run"),
            (KEY_ROUTINES_EVENT_RUNNING_MIN, "after a run of {0}"),
            (KEY_ROUTINES_EVENT_CYCLING, "after a ride"),
            (KEY_ROUTINES_EVENT_CYCLING_MIN, "after a ride of {0}"),
            (KEY_ROUTINES_EVENT_SWIMMING, "after a swim"),
            (KEY_ROUTINES_EVENT_SWIMMING_MIN, "after a swim of {0}"),
            (KEY_ROUTINES_EVENT_ANY_ATHLETE, "after any of theirs"),
            (KEY_ROUTINES_EVENT_RUNNING_ATHLETE, "after a run of theirs"),
            (KEY_ROUTINES_EVENT_CYCLING_ATHLETE, "after a ride of theirs"),
            (
                KEY_ROUTINES_EVENT_SWIMMING_ATHLETE,
                "after a swim of theirs",
            ),
            (KEY_ROUTINES_CARD_EVENT_NOTE_ATHLETE, "once a day"),
            (KEY_ROUTINES_CARD_EVENT_NOTE_ROSTER, "once a day each"),
            (KEY_ROUTINES_CARD_WHO_ROSTER_EVENT, "who any athlete"),
            (
                KEY_ROUTINES_CARD_WHERE_ROSTER_EVENT,
                "where thread of that athlete",
            ),
        ];
        for locale in SUPPORTED_LOCALES {
            for (key, words) in keyed {
                registry.update(key, locale, words.to_owned(), String::new());
            }
        }
        registry
    }

    fn draft(days: Weekdays, routine_id: Option<Uuid>, asks: bool) -> ParkedDraft {
        ParkedDraft {
            conversation_id: "c1".to_owned(),
            routine_id,
            days: days.bits(),
            hour: 7,
            event: None,
            instruction: "Ask me how my legs feel.".to_owned(),
            title: "Legs check".to_owned(),
            asks,
            scope: RoutineScope::Me,
            subject: None,
            cue: Cue::Asked,
        }
    }

    #[test]
    fn the_summary_says_when_who_what_where_and_that_nothing_runs_yet() {
        let strings = strings();
        let zone = Zone::from_name("America/Toronto").expect("bug: a real zone was refused");
        let created = summary(
            &strings,
            "en",
            &draft(Weekdays::of(&[Weekday::Mon, Weekday::Wed]), None, true),
            None,
            &zone,
        );
        assert_eq!(
            created,
            "create Legs check\nwhen Mon, Wed at 07:00 (America/Toronto)\nwho me\n\
             what Ask me how my legs feel.\nwhere\nasks\npending",
            "bug: a card to create a routine does not read when, who, what, where, in that order, \
             with its owner's zone and the question line"
        );
        let changed = summary(
            &strings,
            "en",
            &draft(Weekdays::EVERY_DAY, Some(Uuid::nil()), false),
            None,
            &zone,
        );
        assert!(
            changed.starts_with("change Legs check\nwhen every day at 07:00"),
            "bug: a card that changes a routine is headed as a new one: {changed}"
        );
        assert!(
            !changed.contains("asks"),
            "bug: a routine that asks nothing is said to always post"
        );
    }

    #[test]
    fn a_week_of_working_days_and_a_weekend_are_named_as_such() {
        let strings = strings();
        assert_eq!(
            days_phrase(&strings, "en", Weekdays::of(&WEEKDAYS)),
            "weekdays",
            "bug: Monday to Friday is not read as weekdays"
        );
        assert_eq!(
            days_phrase(&strings, "en", Weekdays::of(&WEEKEND)),
            "weekends",
            "bug: Saturday and Sunday are not read as the weekend"
        );
        assert_eq!(
            days_phrase(&strings, "en", Weekdays::of(&[Weekday::Sun, Weekday::Mon])),
            "Mon, Sun",
            "bug: named days are not listed Monday first"
        );
    }

    #[test]
    fn an_instruction_refusal_and_a_title_refusal_each_quote_their_own_bounds() {
        let strings = strings();
        assert_eq!(
            refusal_line(&strings, "en", DraftRefusal::InstructionTooShort),
            "between 10 and 500",
            "bug: the refusal does not quote the bounds the draft enforces"
        );
        assert_eq!(
            refusal_line(&strings, "en", DraftRefusal::TitleTooLong),
            "title at most 60",
            "bug: a title that is too long is not answered with its own line and bound"
        );
    }

    fn filter(sport: Option<SportFamily>, min_minutes: Option<u32>) -> ActivityFilter {
        ActivityFilter::try_new(sport, min_minutes).expect("bug: a filter in range was refused")
    }

    #[test]
    fn an_event_card_says_after_which_activities_and_that_it_runs_once_each() {
        let strings = strings();
        let zone = Zone::from_name("America/Toronto").expect("bug: a real zone was refused");
        let fuelling = ParkedDraft {
            days: 0,
            hour: 0,
            event: Some(filter(Some(SportFamily::Cycling), Some(90))),
            ..draft(Weekdays::NONE, None, false)
        };
        assert_eq!(
            summary(&strings, "en", &fuelling, None, &zone),
            "create Legs check\nwhen after a ride of 90\nwho me\n\
             what Ask me how my legs feel.\nwhere\nonce per activity\npending",
            "bug: a card for a routine after an activity names a day, an hour or a zone, \
             or does not say it runs once per activity"
        );
    }

    #[test]
    fn each_sport_has_its_own_phrase_with_and_without_a_shortest_time() {
        let strings = strings();
        let cases = [
            (None, None, "after any"),
            (None, Some(45), "after any of 45"),
            (Some(SportFamily::Running), None, "after a run"),
            (Some(SportFamily::Running), Some(30), "after a run of 30"),
            (Some(SportFamily::Cycling), None, "after a ride"),
            (Some(SportFamily::Swimming), Some(20), "after a swim of 20"),
        ];
        for (sport, minutes, phrase) in cases {
            assert_eq!(
                event_phrase(&strings, "en", filter(sport, minutes), RoutineScope::Me),
                phrase,
                "bug: a filter on {sport:?} of {minutes:?} minutes reads as another one"
            );
        }
    }

    #[test]
    fn a_phrase_about_someone_else_never_says_you_sync() {
        let strings = strings();
        let cases = [
            (None, None, "after any of theirs"),
            (None, Some(45), "after any of 45"),
            (Some(SportFamily::Running), None, "after a run of theirs"),
            (Some(SportFamily::Cycling), None, "after a ride of theirs"),
            (Some(SportFamily::Cycling), Some(90), "after a ride of 90"),
            (Some(SportFamily::Swimming), None, "after a swim of theirs"),
        ];
        for scope in [RoutineScope::Athlete, RoutineScope::Roster] {
            for (sport, minutes, phrase) in cases {
                assert_eq!(
                    event_phrase(&strings, "en", filter(sport, minutes), scope),
                    phrase,
                    "bug: a routine about {scope:?} on {sport:?} of {minutes:?} minutes is \
                     worded as its owner's own activity"
                );
            }
        }
    }

    #[test]
    fn an_event_card_about_athletes_says_whose_activity_where_and_once_a_day() {
        let strings = strings();
        let zone = Zone::from_name("America/Toronto").expect("bug: a real zone was refused");
        let event = Some(filter(Some(SportFamily::Cycling), None));
        let about_alex = ParkedDraft {
            days: 0,
            hour: 0,
            event,
            scope: RoutineScope::Athlete,
            subject: Some(Uuid::from_u128(7)),
            ..draft(Weekdays::NONE, None, false)
        };
        assert_eq!(
            summary(&strings, "en", &about_alex, Some("Alex"), &zone),
            "create Legs check\nwhen after a ride of theirs\nwho Alex\n\
             what Ask me how my legs feel.\nwhere thread Alex\nreads note\nonce a day\npending",
            "bug: a card about one athlete that their activity fires does not say whose \
             activity, where it posts, or that it runs at most once a day"
        );
        let about_roster = ParkedDraft {
            days: 0,
            hour: 0,
            event,
            scope: RoutineScope::Roster,
            ..draft(Weekdays::NONE, None, false)
        };
        assert_eq!(
            summary(&strings, "en", &about_roster, None, &zone),
            "create Legs check\nwhen after a ride of theirs\nwho any athlete\n\
             what Ask me how my legs feel.\nwhere thread of that athlete\nreads note\n\
             once a day each\npending",
            "bug: a card about the roster that an activity fires reads as a scheduled roster \
             routine, or does not say it runs once a day for each athlete"
        );
    }

    #[test]
    fn a_filter_refusal_quotes_the_minutes_a_routine_may_ask_for() {
        let strings = strings();
        assert_eq!(
            refusal_line(&strings, "en", DraftRefusal::FilterOutOfRange),
            "minutes 10 to 600",
            "bug: the event refusal does not quote the bounds the filter enforces"
        );
        assert_eq!(
            refusal_line(&strings, "en", DraftRefusal::TriggerMixed),
            "one trigger",
            "bug: a routine on two triggers is not answered with its own line"
        );
    }

    #[test]
    fn a_card_about_athletes_says_who_where_and_that_it_reads_what_they_share_then() {
        let strings = strings();
        let zone = Zone::from_name("America/Toronto").expect("bug: a real zone was refused");
        let about_alex = ParkedDraft {
            scope: RoutineScope::Athlete,
            subject: Some(Uuid::from_u128(7)),
            ..draft(Weekdays::of(&[Weekday::Mon]), None, false)
        };
        assert_eq!(
            summary(&strings, "en", &about_alex, Some("Alex\nTremblay"), &zone),
            "create Legs check\nwhen Mon at 07:00 (America/Toronto)\nwho Alex Tremblay\n\
             what Ask me how my legs feel.\nwhere thread Alex Tremblay\nreads note\npending",
            "bug: a card about one athlete does not name them on one line, say where it posts \
             and that it reads what they share when it runs"
        );
        let about_roster = ParkedDraft {
            scope: RoutineScope::Roster,
            ..draft(Weekdays::of(&[Weekday::Mon]), None, false)
        };
        let card = summary(&strings, "en", &about_roster, None, &zone);
        assert!(
            card.contains("\nwho roster up to 40\n") && card.contains("\nwhere\nreads note\n"),
            "bug: a card about the roster does not say how many athletes it reads, or where it \
             posts: {card}"
        );
        let own = summary(
            &strings,
            "en",
            &draft(Weekdays::EVERY_DAY, None, false),
            None,
            &zone,
        );
        assert!(
            !own.contains("reads note"),
            "bug: a card about its owner speaks of what athletes share"
        );
    }
}
