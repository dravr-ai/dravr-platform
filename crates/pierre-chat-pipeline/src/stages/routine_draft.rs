// ABOUTME: Lifts the model's dravr-routine fence out of a reply: the routine it proposes, as key: value lines
// ABOUTME: Pure parsing; a value it cannot read refuses the whole block, nothing is guessed or rounded

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The routine block (carnet#1793).
//!
//! A reply that proposes a routine closes on a fenced block the model writes:
//!
//! ````text
//! ```dravr-routine
//! title: Sunday week review
//! days: sun
//! hour: 18
//! do: Review my last seven days and tell me the one thing to focus on.
//! ask: no
//! ```
//! ````
//!
//! A routine that runs after an activity, not on a schedule, says so in place
//! of its days and hour:
//!
//! ````text
//! ```dravr-routine
//! title: Fuelling check
//! on: activity
//! sport: ride
//! min: 90
//! do: Tell me whether I fuelled enough for this ride.
//! ```
//! ````
//!
//! One routine is not built from an instruction: the unusual-break routine,
//! whose card the platform words itself. A block asks for that card with a
//! single line, and an hour when its owner named one:
//!
//! ````text
//! ```dravr-routine
//! watch: breaks
//! hour: 9
//! ```
//! ````
//!
//! The body is `key: value` lines, never JSON, so a quote or an apostrophe in
//! an instruction cannot break it. Post-processing lifts every such fence out
//! of the reply, on every surface: the first one is read, the others are only
//! stripped. What is read here is a proposal and nothing more: the card stage
//! ([`crate::routine_card`]) decides whether it becomes a card, and only its
//! owner's Confirm makes it a routine.
//!
//! ## What is read
//!
//! - `ref`: `r1`, `r2`… as the turn's routines message names the owner's
//!   routines; a block that carries one proposes a change to that routine.
//! - `days`: `mon`…`sun`, the full English and French names, `daily`,
//!   `weekdays`, `weekends`; separated by spaces or commas.
//! - `hour`: a whole hour, as `7`, `07`, `7h`, `07:00`, `7am` or `7pm`. A
//!   half hour is refused, never rounded.
//! - `on`: `activity` (or `activité`): the routine runs after each activity
//!   its owner syncs. A block that carries it with `days` or `hour` is
//!   refused: a routine fires on one or the other.
//! - `sport`: `run`, `ride` or `swim`, the family names (`running`,
//!   `cycling`, `swimming`) or French `course`, `vélo`, `natation`.
//! - `min`: the shortest activity, in whole minutes: `90`, `90min`, `1h` or
//!   `1h30`. Whether a routine may ask for that many is the draft's rule.
//! - `do`: the instruction. A later line that opens with no key continues it.
//! - `title`, `ask` (`yes` / `no`).
//! - `scope`: whom it is about: `me`, `athlete` (or `athlète`), or `roster`
//!   (or `all`, `tous`) for every athlete its owner coaches.
//! - `athlete`: the name of the athlete a routine with `scope: athlete` is
//!   about, as its owner said it. The card stage matches it against their
//!   roster; nothing here knows who anyone is.
//! - `watch`: `breaks` (or French `pauses`), and nothing else. A block that
//!   carries it asks for the unusual-break card: only its `hour` is read
//!   beside it, and every other key is ignored, because that card's words
//!   are the platform's and never the model's.
//!
//! Keys are case-insensitive, the first occurrence of one wins, surrounding
//! quotes are trimmed, and a key this binary does not know is ignored.

use dravr_tronc::dates::Weekday;
use pierre_core::models::{RoutineScope, SportFamily, Weekdays};
use pierre_core::untrusted::ROSTER_NAME_MAX_CHARS;

use super::viz_blocks::next_fence;

/// Info string that marks a fenced block as a routine the model proposes.
pub(crate) const FENCE_INFO: &str = "dravr-routine";

/// The routine a block proposes, as far as it says: each field it wrote.
///
/// What it left out is completed by the card stage, from the routine it
/// refers to or the card waiting in the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct RawRoutineBlock {
    /// The routine it changes: `3` for `r3`. `None` on a new routine.
    pub reference: Option<usize>,
    /// The days it fires on.
    pub days: Option<Weekdays>,
    /// The hour it fires at, 0 to 23; whether a routine may fire then is the
    /// draft's rule, not the parser's.
    pub hour: Option<u32>,
    /// It runs after each activity its owner syncs, not on a schedule.
    pub on_activity: bool,
    /// The sport of the activities that fire it; `None` reads as any.
    pub sport: Option<SportFamily>,
    /// The shortest activity that fires it, in minutes; whether a routine
    /// may ask for that many is the draft's rule, not the parser's.
    pub min_minutes: Option<u32>,
    /// What it runs.
    pub instruction: Option<String>,
    /// What its owner calls it.
    pub title: Option<String>,
    /// Whom it is about; `None` reads as its owner, or as the athlete of
    /// the thread it is drafted in.
    pub scope: Option<RoutineScope>,
    /// The athlete it is about, by the name its owner used.
    pub athlete: Option<String>,
    /// Whether its job is to ask its owner a question.
    pub asks: Option<bool>,
    /// It asks for the unusual-break routine's card. Only `hour` is read
    /// beside it.
    pub watches_breaks: bool,
}

/// The line of a block that could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unreadable {
    /// `days` names something that is no day.
    Days,
    /// `hour` is no whole hour of a day.
    Hour,
    /// `scope` names nobody a routine can be about, or `athlete` is longer
    /// than a roster name can be.
    Scope,
    /// `ask` is neither yes nor no.
    Ask,
    /// `ref` is no routine reference.
    Reference,
    /// `on`, `sport` or `min` says something no activity trigger is.
    Event,
    /// It asks for an activity trigger and for days or an hour.
    Mixed,
    /// `watch` names something Dravr does not watch.
    Watch,
}

/// A reply with its routine fences lifted out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LiftedRoutine {
    /// The reply without any `dravr-routine` fence, trimmed when one was cut.
    pub text: String,
    /// What the first fence proposes, or the line of it that could not be
    /// read; `None` when the reply carried no fence.
    pub block: Option<Result<RawRoutineBlock, Unreadable>>,
}

/// Lift every `dravr-routine` fence out of `reply`: the text without them,
/// and what the first one proposes.
pub(crate) fn lift_routine_block(reply: &str) -> LiftedRoutine {
    let untouched = || LiftedRoutine {
        text: reply.to_owned(),
        block: None,
    };
    if !reply.contains(FENCE_INFO) {
        return untouched();
    }
    let mut text = String::with_capacity(reply.len());
    let mut block = None;
    let mut rest = reply;
    while let Some(fence) = next_fence(rest, FENCE_INFO) {
        text.push_str(&rest[..fence.start]);
        if block.is_none() {
            block = Some(parse_body(fence.body));
        }
        rest = &rest[fence.end..];
    }
    if block.is_none() {
        return untouched();
    }
    text.push_str(rest);
    LiftedRoutine {
        text: text.trim().to_owned(),
        block,
    }
}

/// The keys a block may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Reference,
    Days,
    Hour,
    On,
    Sport,
    Min,
    Instruction,
    Title,
    Scope,
    Athlete,
    Ask,
    Watch,
}

impl Key {
    fn parse(word: &str) -> Option<Self> {
        Some(match word.to_ascii_lowercase().as_str() {
            "ref" => Self::Reference,
            "days" => Self::Days,
            "hour" => Self::Hour,
            "on" => Self::On,
            "sport" => Self::Sport,
            "min" => Self::Min,
            "do" => Self::Instruction,
            "title" => Self::Title,
            "scope" => Self::Scope,
            "athlete" => Self::Athlete,
            "ask" => Self::Ask,
            "watch" => Self::Watch,
            _ => return None,
        })
    }
}

/// How one line of a block reads.
enum Line<'a> {
    /// A key this binary knows, and what follows its colon.
    Keyed(Key, &'a str),
    /// A line shaped like a key this binary does not know: ignored.
    UnknownKey,
    /// Anything else: more of the instruction, when one is being written.
    Words(&'a str),
}

/// Read `line` as a `key: value` line. A key is one word of ASCII letters,
/// `_` or `-` standing at the start of the line; anything else before the
/// colon, or no colon at all, makes the line words.
fn read_line(line: &str) -> Line<'_> {
    let Some((word, value)) = line.split_once(':') else {
        return Line::Words(line);
    };
    let word = word.trim();
    let is_key = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c == '_' || c == '-');
    if !is_key {
        return Line::Words(line);
    }
    Key::parse(word).map_or(Line::UnknownKey, |key| Line::Keyed(key, value.trim()))
}

/// The proposal the body of one fence writes, or the first line of it that
/// cannot be read.
fn parse_body(body: &str) -> Result<RawRoutineBlock, Unreadable> {
    if let Some(watching) = watch_block(body) {
        return watching;
    }
    let mut block = RawRoutineBlock::default();
    let mut seen: Vec<Key> = Vec::new();
    // Whether the line just read belongs to the instruction, so that words
    // under it continue it.
    let mut writing_instruction = false;
    for line in body.lines().map(str::trim).filter(|line| !line.is_empty()) {
        match read_line(line) {
            Line::Keyed(key, value) => {
                let first = !seen.contains(&key);
                writing_instruction = first && key == Key::Instruction;
                if !first {
                    continue;
                }
                seen.push(key);
                let value = unquoted(value);
                if !value.is_empty() {
                    set(&mut block, key, value)?;
                }
            }
            Line::UnknownKey => writing_instruction = false,
            Line::Words(words) => {
                if writing_instruction {
                    let instruction = block.instruction.get_or_insert_with(String::new);
                    if !instruction.is_empty() {
                        instruction.push(' ');
                    }
                    instruction.push_str(words);
                }
            }
        }
    }
    if block.on_activity && (block.days.is_some() || block.hour.is_some()) {
        return Err(Unreadable::Mixed);
    }
    Ok(block)
}

/// The block `body` writes when it carries a `watch` line: the request for
/// the unusual-break card, with its hour when it names one. `None` for a
/// body with no such line.
///
/// Every key but the first `watch` and the first `hour` is ignored, whatever
/// it says: the card is worded by the platform, so nothing else a model
/// wrote can reach it.
fn watch_block(body: &str) -> Option<Result<RawRoutineBlock, Unreadable>> {
    let keyed = |wanted: Key| {
        body.lines()
            .map(str::trim)
            .find_map(|line| match read_line(line) {
                Line::Keyed(key, value) if key == wanted => Some(unquoted(value)),
                _ => None,
            })
    };
    let watched = keyed(Key::Watch)?;
    if !matches!(watched.to_lowercase().as_str(), "breaks" | "pauses") {
        return Some(Err(Unreadable::Watch));
    }
    let asked_hour = match keyed(Key::Hour).filter(|value| !value.is_empty()) {
        Some(value) => {
            let Some(read) = hour(value) else {
                return Some(Err(Unreadable::Hour));
            };
            Some(read)
        }
        None => None,
    };
    Some(Ok(RawRoutineBlock {
        hour: asked_hour,
        watches_breaks: true,
        ..RawRoutineBlock::default()
    }))
}

/// Write `value` to the field `key` names.
fn set(block: &mut RawRoutineBlock, key: Key, value: &str) -> Result<(), Unreadable> {
    match key {
        Key::Reference => block.reference = Some(reference(value).ok_or(Unreadable::Reference)?),
        Key::Days => block.days = Some(days(value).ok_or(Unreadable::Days)?),
        Key::Hour => block.hour = Some(hour(value).ok_or(Unreadable::Hour)?),
        Key::On => {
            if !matches!(
                value.to_lowercase().as_str(),
                "activity" | "activité" | "activite"
            ) {
                return Err(Unreadable::Event);
            }
            block.on_activity = true;
        }
        Key::Sport => block.sport = Some(sport(value).ok_or(Unreadable::Event)?),
        Key::Min => block.min_minutes = Some(minutes(value).ok_or(Unreadable::Event)?),
        Key::Instruction => block.instruction = Some(value.to_owned()),
        Key::Title => block.title = Some(value.to_owned()),
        Key::Scope => block.scope = Some(scope(value).ok_or(Unreadable::Scope)?),
        Key::Athlete => {
            if value.chars().count() > ROSTER_NAME_MAX_CHARS {
                return Err(Unreadable::Scope);
            }
            block.athlete = Some(value.to_owned());
        }
        Key::Ask => block.asks = Some(yes_or_no(value).ok_or(Unreadable::Ask)?),
        // Read whole by `watch_block`, before any other line.
        Key::Watch => {}
    }
    Ok(())
}

/// Whom `value` says a routine is about: a scope's own name, French
/// `athlète`, or `all` / `tous` for the whole roster.
///
/// A coaching group is not one of them: a group's routines are the
/// platform's own, and nobody drafts one.
fn scope(value: &str) -> Option<RoutineScope> {
    match value.to_lowercase().as_str() {
        "athlète" => Some(RoutineScope::Athlete),
        "all" | "tous" => Some(RoutineScope::Roster),
        named => RoutineScope::parse(named).filter(|scope| *scope != RoutineScope::Group),
    }
}

/// `value` without one pair of surrounding quotes.
fn unquoted(value: &str) -> &str {
    const PAIRS: [(char, char); 4] = [('"', '"'), ('\'', '\''), ('«', '»'), ('“', '”')];
    let value = value.trim();
    PAIRS
        .iter()
        .find_map(|(open, close)| value.strip_prefix(*open)?.strip_suffix(*close))
        .map_or(value, str::trim)
}

/// `r<n>` as the routines message writes a reference: `n`, from 1.
fn reference(value: &str) -> Option<usize> {
    let digits = value.strip_prefix(['r', 'R'])?;
    if digits.is_empty() || digits.len() > 2 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n >= 1)
}

fn yes_or_no(value: &str) -> Option<bool> {
    match value.to_lowercase().as_str() {
        "yes" | "oui" | "true" => Some(true),
        "no" | "non" | "false" => Some(false),
        _ => None,
    }
}

/// Monday to Friday.
pub(crate) const WEEKDAYS: [Weekday; 5] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
];

/// Saturday and Sunday.
pub(crate) const WEEKEND: [Weekday; 2] = [Weekday::Sat, Weekday::Sun];

/// The days `value` names; `None` when a word of it is no day, or it names
/// none.
fn days(value: &str) -> Option<Weekdays> {
    let mut named: Vec<Weekday> = Vec::new();
    let lowered = value.to_lowercase();
    let words = lowered
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|word| !word.is_empty() && !matches!(*word, "and" | "et" | "&"));
    for word in words {
        match word {
            "daily" | "everyday" => return Some(Weekdays::EVERY_DAY),
            "weekdays" | "weekday" => named.extend(WEEKDAYS),
            "weekends" | "weekend" | "week-end" | "week-ends" => named.extend(WEEKEND),
            day => named.push(weekday(day)?),
        }
    }
    (!named.is_empty()).then(|| Weekdays::of(&named))
}

/// The weekday `word` names: its three-letter form, or its English or French
/// name, singular or plural.
fn weekday(word: &str) -> Option<Weekday> {
    const NAMES: [(Weekday, [&str; 4]); 7] = [
        (Weekday::Mon, ["mon", "monday", "lun", "lundi"]),
        (Weekday::Tue, ["tue", "tuesday", "mar", "mardi"]),
        (Weekday::Wed, ["wed", "wednesday", "mer", "mercredi"]),
        (Weekday::Thu, ["thu", "thursday", "jeu", "jeudi"]),
        (Weekday::Fri, ["fri", "friday", "ven", "vendredi"]),
        (Weekday::Sat, ["sat", "saturday", "sam", "samedi"]),
        (Weekday::Sun, ["sun", "sunday", "dim", "dimanche"]),
    ];
    let word = word.trim_end_matches('.');
    let singular = word.strip_suffix('s').unwrap_or(word);
    NAMES
        .iter()
        .find(|(_, names)| names.contains(&word) || names.contains(&singular))
        .map(|(day, _)| *day)
}

/// The whole hour `value` names, 0 to 23; `None` for anything else, a half
/// hour included.
fn hour(value: &str) -> Option<u32> {
    let lowered = value.to_lowercase().replace(' ', "");
    let afternoon = lowered
        .strip_suffix("pm")
        .map_or((lowered.as_str(), None), |clock| (clock, Some(true)));
    let (clock, half_day) = lowered
        .strip_suffix("am")
        .map_or(afternoon, |clock| (clock, Some(false)));
    let (hours, minutes) = clock.split_once([':', 'h']).unwrap_or((clock, ""));
    if !(minutes.is_empty() || minutes == "00") {
        return None;
    }
    if hours.is_empty() || hours.len() > 2 || !hours.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: u32 = hours.parse().ok()?;
    match half_day {
        None => (hours < 24).then_some(hours),
        Some(afternoon) => {
            if !(1..=12).contains(&hours) {
                return None;
            }
            Some(hours % 12 + 12 * u32::from(afternoon))
        }
    }
}

/// The sport family `value` names: `run`, `ride` or `swim`, a family's own
/// name, or its French word.
fn sport(value: &str) -> Option<SportFamily> {
    Some(match value.to_lowercase().as_str() {
        "run" | "running" | "course" => SportFamily::Running,
        "ride" | "cycling" | "bike" | "vélo" | "velo" => SportFamily::Cycling,
        "swim" | "swimming" | "natation" => SportFamily::Swimming,
        _ => return None,
    })
}

/// The whole minutes `value` names: `90`, `90min`, `1h` or `1h30`; `None`
/// for anything else.
fn minutes(value: &str) -> Option<u32> {
    let digits = |text: &str, most: usize| -> Option<u32> {
        let whole =
            !text.is_empty() && text.len() <= most && text.bytes().all(|b| b.is_ascii_digit());
        if whole {
            text.parse().ok()
        } else {
            None
        }
    };
    let lowered = value.to_lowercase().replace(' ', "");
    let clock = ["minutes", "mins", "min", "m"]
        .iter()
        .find_map(|unit| lowered.strip_suffix(unit))
        .unwrap_or(&lowered);
    let Some((hours, rest)) = clock.split_once('h') else {
        return digits(clock, 4);
    };
    let hours = digits(hours, 2)?;
    let rest = if rest.is_empty() {
        0
    } else {
        digits(rest, 2).filter(|minutes| *minutes < 60)?
    };
    Some(hours * 60 + rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fenced(body: &str) -> String {
        format!("I can check in with you every Sunday.\n\n```dravr-routine\n{body}\n```")
    }

    fn read(body: &str) -> RawRoutineBlock {
        lift_routine_block(&fenced(body))
            .block
            .expect("bug: a fenced block was not found")
            .expect("bug: a readable block was refused")
    }

    fn refused(body: &str) -> Unreadable {
        lift_routine_block(&fenced(body))
            .block
            .expect("bug: a fenced block was not found")
            .expect_err("bug: an unreadable block was read")
    }

    #[test]
    fn a_block_that_watches_breaks_needs_no_day_or_instruction() {
        let block = read("watch: breaks");
        assert!(
            block.watches_breaks,
            "bug: a block that watches breaks is not read as the unusual-break card"
        );
        assert_eq!(
            (block.hour, block.days, block.instruction.as_deref()),
            (None, None, None),
            "bug: a block that only watches breaks reads a day, an hour or an instruction"
        );
        assert!(
            read("Watch: Pauses").watches_breaks,
            "bug: the French word for breaks is not read, or the key is case-sensitive"
        );
        assert!(
            !read("days: mon\nhour: 7\ndo: Ask me how my legs feel.").watches_breaks,
            "bug: an ordinary routine block is read as the unusual-break card"
        );
    }

    #[test]
    fn a_block_watching_anything_else_is_refused() {
        for other in ["sleep", "breaks and sleep", "load", "everything"] {
            assert_eq!(
                refused(&format!("watch: {other}")),
                Unreadable::Watch,
                "bug: a block watching `{other}` was read, as breaks or as an ordinary routine"
            );
        }
        assert_eq!(
            refused("watch: breaks\nhour: 7:30"),
            Unreadable::Hour,
            "bug: a half hour beside `watch` was rounded or ignored"
        );
    }

    #[test]
    fn keys_beside_watch_are_ignored_except_the_hour() {
        let block = read(
            "title: Break watch\ndays: mon\nwatch: breaks\nhour: 7\nscope: roster\n\
             athlete: Alex\nask: maybe\non: activity\nsport: chess\n\
             do: Tell me I am at risk of injury.",
        );
        assert_eq!(
            block,
            RawRoutineBlock {
                hour: Some(7),
                watches_breaks: true,
                ..RawRoutineBlock::default()
            },
            "bug: a key beside `watch` reached the block, or an unreadable one refused it"
        );
    }

    #[test]
    fn a_block_of_key_value_lines_is_lifted_and_leaves_the_text() {
        let lifted = lift_routine_block(&fenced(
            "title: Sunday week review\ndays: sun\nhour: 18\n\
             do: Review my last seven days and tell me what to focus on.\nask: no",
        ));
        assert_eq!(
            lifted.text, "I can check in with you every Sunday.",
            "bug: the fence must leave the reply's text"
        );
        assert_eq!(
            lifted.block,
            Some(Ok(RawRoutineBlock {
                reference: None,
                days: Some(Weekdays::of(&[Weekday::Sun])),
                hour: Some(18),
                instruction: Some(
                    "Review my last seven days and tell me what to focus on.".to_owned()
                ),
                title: Some("Sunday week review".to_owned()),
                scope: None,
                asks: Some(false),
                ..RawRoutineBlock::default()
            })),
            "bug: a line of the block was not read as written"
        );
    }

    #[test]
    fn french_day_names_and_seven_h_are_read() {
        let block = read("days: lundi, mercredi et vendredi\nhour: 7h\ndo: Demande-moi comment vont mes jambes.\nask: oui");
        assert_eq!(
            block.days,
            Some(Weekdays::of(&[Weekday::Mon, Weekday::Wed, Weekday::Fri])),
            "bug: French day names were not read"
        );
        assert_eq!(block.hour, Some(7), "bug: 7h is seven o'clock");
        assert_eq!(block.asks, Some(true), "bug: oui is yes");
        assert_eq!(
            read("days: weekdays\nhour: 7pm").hour,
            Some(19),
            "bug: 7pm is nineteen o'clock"
        );
        assert_eq!(
            read("days: Daily\nhour: 07:00").days,
            Some(Weekdays::EVERY_DAY),
            "bug: daily is every day, whatever its case"
        );
        assert_eq!(
            read("days: weekends").days,
            Some(Weekdays::of(&WEEKEND)),
            "bug: weekends are Saturday and Sunday"
        );
        assert_eq!(
            read("hour: 12am").hour,
            Some(0),
            "bug: 12am is midnight, which the draft then refuses as too early"
        );
    }

    #[test]
    fn a_block_names_an_athlete_and_a_scope() {
        let block = read(
            "scope: athlete\nathlete: \"Alex Tremblay\"\ndays: mon\nhour: 7\n\
             do: Summarise Alex's last seven days for me.",
        );
        assert_eq!(
            (block.scope, block.athlete.as_deref()),
            (Some(RoutineScope::Athlete), Some("Alex Tremblay")),
            "bug: the scope or the athlete's name was not read as written"
        );
        let own = read("days: mon\nhour: 7\ndo: Review my last seven days.");
        assert_eq!(
            (own.scope, own.athlete),
            (None, None),
            "bug: a block that names nobody was given a scope or an athlete"
        );
        let kept = "é".repeat(ROSTER_NAME_MAX_CHARS);
        assert_eq!(
            read(&format!("scope: athlete\nathlete: {kept}")).athlete,
            Some(kept),
            "bug: a name as long as a roster name can be was refused or cut"
        );
        let long = "é".repeat(ROSTER_NAME_MAX_CHARS + 1);
        assert_eq!(
            refused(&format!("scope: athlete\nathlete: {long}")),
            Unreadable::Scope,
            "bug: a name longer than any roster name was read"
        );
        assert_eq!(
            refused("scope: everyone\ndays: mon\nhour: 7"),
            Unreadable::Scope,
            "bug: a scope that names nobody was read"
        );
    }

    #[test]
    fn the_french_athlete_and_tous_are_read() {
        for (written, about) in [
            ("athlète", RoutineScope::Athlete),
            ("Athlete", RoutineScope::Athlete),
            ("tous", RoutineScope::Roster),
            ("all", RoutineScope::Roster),
            ("roster", RoutineScope::Roster),
            ("me", RoutineScope::Me),
        ] {
            assert_eq!(
                read(&format!("scope: {written}\ndays: mon\nhour: 7")).scope,
                Some(about),
                "bug: scope « {written} » was not read"
            );
        }
    }

    #[test]
    fn a_half_hour_is_refused_never_rounded() {
        for written in ["6:30", "6h30", "6.5", "six", "24", "13pm", "0am", ""] {
            let body = format!("days: mon\nhour: {written}\ndo: Ask me how I slept.");
            if written.is_empty() {
                assert_eq!(
                    read(&body).hour,
                    None,
                    "bug: an hour left empty is an hour left out"
                );
            } else {
                assert_eq!(
                    refused(&body),
                    Unreadable::Hour,
                    "bug: {written:?} was read as a whole hour"
                );
            }
        }
    }

    #[test]
    fn an_unknown_day_refuses_the_block() {
        assert_eq!(
            refused("days: mon someday\nhour: 7\ndo: Ask me how I slept."),
            Unreadable::Days,
            "bug: a word that is no day was skipped, so the routine would fire on a guess"
        );
        assert_eq!(
            refused("days: ,\nhour: 7"),
            Unreadable::Days,
            "bug: a days line naming no day was read"
        );
        assert_eq!(
            refused("ask: maybe"),
            Unreadable::Ask,
            "bug: an ask that is neither yes nor no was read"
        );
        assert_eq!(
            refused("scope: everyone"),
            Unreadable::Scope,
            "bug: a scope that names nobody was read"
        );
        assert_eq!(
            refused("ref: the-sunday-one"),
            Unreadable::Reference,
            "bug: a reference that is no r<n> was read"
        );
    }

    #[test]
    fn a_second_block_is_stripped_and_ignored() {
        let reply = "One.\n```dravr-routine\ndays: mon\nhour: 7\n```\nTwo.\n```dravr-routine\ndays: sun\nhour: 20\n```";
        let lifted = lift_routine_block(reply);
        assert_eq!(
            lifted.text, "One.\n\nTwo.",
            "bug: every fence must be stripped"
        );
        let block = lifted
            .block
            .expect("bug: no block was found")
            .expect("bug: the first block was refused");
        assert_eq!(
            (block.days, block.hour),
            (Some(Weekdays::of(&[Weekday::Mon])), Some(7)),
            "bug: one card per reply is the first block's"
        );
    }

    #[test]
    fn a_fence_inside_another_fence_is_not_opened() {
        let reply = "Here:\n```text\n```dravr-routine\ndays: mon\nhour: 7\n```\n```";
        let lifted = lift_routine_block(reply);
        assert_eq!(
            lifted.block, None,
            "bug: a dravr-routine mention inside another fence must not open one"
        );
        assert_eq!(
            lifted.text, reply,
            "bug: a reply with no block of its own must pass through unchanged"
        );
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let block = read(
            "zone: Europe/Paris\nDAYS: sat\nhour: 9\ndays: sun\ndo: \"Tell me how the ride went.\"\n\
             Keep it to two lines.\ncolour: blue\nand never mind this.\nref: r2",
        );
        assert_eq!(
            block.days,
            Some(Weekdays::of(&[Weekday::Sat])),
            "bug: keys are case-insensitive and the first occurrence wins"
        );
        assert_eq!(
            block.instruction.as_deref(),
            Some("Tell me how the ride went. Keep it to two lines."),
            "bug: a line with no key continues the instruction, up to the next key"
        );
        assert_eq!(block.reference, Some(2), "bug: r2 is the second routine");
        assert_eq!(
            read("do: «Demande-moi l'heure du coucher.»")
                .instruction
                .as_deref(),
            Some("Demande-moi l'heure du coucher."),
            "bug: surrounding quotes are trimmed and an apostrophe is kept"
        );
    }

    #[test]
    fn a_block_with_on_activity_needs_no_day_or_hour() {
        let block = read(
            "title: Fuelling check\non: activity\nsport: ride\nmin: 90\n\
             do: Tell me whether I fuelled enough for this ride.",
        );
        assert_eq!(
            block,
            RawRoutineBlock {
                on_activity: true,
                sport: Some(SportFamily::Cycling),
                min_minutes: Some(90),
                instruction: Some("Tell me whether I fuelled enough for this ride.".to_owned()),
                title: Some("Fuelling check".to_owned()),
                ..RawRoutineBlock::default()
            },
            "bug: a routine after an activity was not read with its sport and shortest time, \
             or was given a day or an hour it never wrote"
        );
        let any = read("on: activité\ndo: Dis-moi comment s'est passée cette séance.");
        assert_eq!(
            (any.on_activity, any.sport, any.min_minutes),
            (true, None, None),
            "bug: the French spelling of the trigger was not read, or a filter was invented"
        );
        assert_eq!(
            read("on: activity\nsport: natation\ndo: Tell me my average pace.").sport,
            Some(SportFamily::Swimming),
            "bug: a French sport name was not read"
        );
    }

    #[test]
    fn a_block_with_both_a_day_and_on_activity_is_refused() {
        for body in [
            "on: activity\ndays: mon\ndo: Tell me how the ride went.",
            "hour: 7\non: activity\ndo: Tell me how the ride went.",
        ] {
            assert_eq!(
                refused(body),
                Unreadable::Mixed,
                "bug: a block on both a schedule and an activity was read as one of them"
            );
        }
        for body in [
            "on: schedule\ndo: Tell me how the ride went.",
            "on: activity\nsport: golf\ndo: Tell me how the round went.",
            "on: activity\nmin: a while\ndo: Tell me how the ride went.",
            "on: activity\nmin: 1h75\ndo: Tell me how the ride went.",
        ] {
            assert_eq!(
                refused(body),
                Unreadable::Event,
                "bug: an activity trigger nobody can read was guessed at: {body}"
            );
        }
    }

    #[test]
    fn ninety_min_and_one_h_thirty_read_as_ninety_minutes() {
        for written in ["90", "90min", "90 min", "1h30", "1H30", "1h30min"] {
            assert_eq!(
                minutes(written),
                Some(90),
                "bug: {written:?} was not read as ninety minutes"
            );
        }
        assert_eq!(
            minutes("1h"),
            Some(60),
            "bug: one hour is not sixty minutes"
        );
        assert_eq!(
            minutes("5"),
            Some(5),
            "bug: the parser judged a range that is the draft's rule"
        );
        for written in ["", "h", "1.5h", "ninety", "-90"] {
            assert_eq!(
                minutes(written),
                None,
                "bug: {written:?} was read as a number of minutes"
            );
        }
    }
}
