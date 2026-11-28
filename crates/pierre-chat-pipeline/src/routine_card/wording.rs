// ABOUTME: The routine card's words: its summary, its days phrase, and the line that replaces a refused draft
// ABOUTME: Every sentence is a catalogue string rendered in the owner's language; nothing here decides anything

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{Weekday, Zone};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_ROUTINES_CARD_ASKS, KEY_ROUTINES_CARD_HEADING_CHANGE,
    KEY_ROUTINES_CARD_HEADING_CREATE, KEY_ROUTINES_CARD_PENDING, KEY_ROUTINES_CARD_REFUSED_DAYS,
    KEY_ROUTINES_CARD_REFUSED_HOUR, KEY_ROUTINES_CARD_REFUSED_INSTRUCTION,
    KEY_ROUTINES_CARD_REFUSED_SCOPE, KEY_ROUTINES_CARD_REFUSED_TITLE, KEY_ROUTINES_CARD_WHAT,
    KEY_ROUTINES_CARD_WHEN, KEY_ROUTINES_CARD_WHERE, KEY_ROUTINES_CARD_WHO_ME,
    KEY_ROUTINES_DAYS_EVERY_DAY, KEY_ROUTINES_DAYS_FRI, KEY_ROUTINES_DAYS_MON,
    KEY_ROUTINES_DAYS_SAT, KEY_ROUTINES_DAYS_SUN, KEY_ROUTINES_DAYS_THU, KEY_ROUTINES_DAYS_TUE,
    KEY_ROUTINES_DAYS_WED, KEY_ROUTINES_DAYS_WEEKDAYS, KEY_ROUTINES_DAYS_WEEKENDS,
};
use pierre_core::models::{DraftRefusal, Weekdays, INSTRUCTION_CHARS, TITLE_MAX_CHARS};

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
    }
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
/// that nothing runs until it is confirmed. The instruction is printed in
/// full: it is what its owner agrees to.
pub(super) fn summary(
    strings: &MessagingStringsRegistry,
    locale: &str,
    draft: &ParkedDraft,
    zone: &Zone,
) -> String {
    let heading = match draft.offer() {
        Offer::Create => KEY_ROUTINES_CARD_HEADING_CREATE,
        Offer::Change => KEY_ROUTINES_CARD_HEADING_CHANGE,
    };
    let mut lines = vec![
        strings.render(heading, locale, &[&draft.title]),
        strings.render(
            KEY_ROUTINES_CARD_WHEN,
            locale,
            &[
                &days_phrase(strings, locale, draft.weekdays()),
                &clock(draft.hour),
                zone.name(),
            ],
        ),
        strings.get(KEY_ROUTINES_CARD_WHO_ME, locale),
        strings.render(KEY_ROUTINES_CARD_WHAT, locale, &[&draft.instruction]),
        strings.get(KEY_ROUTINES_CARD_WHERE, locale),
    ];
    if draft.asks {
        lines.push(strings.get(KEY_ROUTINES_CARD_ASKS, locale));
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
            instruction: "Ask me how my legs feel.".to_owned(),
            title: "Legs check".to_owned(),
            asks,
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
}
