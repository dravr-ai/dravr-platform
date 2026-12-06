// ABOUTME: A planned session's calendar title: from its structure alone, or free text cut short at a word boundary
// ABOUTME: Compiled for every provider set: the neutral calendars title with it, and so does a plan push to any calendar

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Session titles
//!
//! A calendar title is the session's gist. Zwift copies it and Strava shows it
//! after its own prefix ("Zwift - Intervals icu: …"), so the detail rides the
//! session's description and the title stays short.
//!
//! - `neutral_title` names a session by its sport, planned length and main
//!   set (`Ride 1 h 30 · 4×8 min`), never by anything a coach or agent wrote.
//!   The neutral calendars (Wahoo, Garmin) title every session with it
//!   (`neutral_session` explains why).
//! - [`structured_title`] is the same title, only for a session whose steps
//!   carry a main set.
//! - [`short_title`] cuts free text to [`MAX_TITLE_CHARS`] at a word boundary.

use crate::models::{PlannedSession, SportType, WorkoutStep};

/// Longest title Dravr gives a workout it writes from free text: the title a
/// plan day states, or the text a title is derived from.
pub const MAX_TITLE_CHARS: usize = 30;

/// Characters a cut title does not end on: separators that read as a sentence
/// broken off once the words after them are gone.
const DANGLING: &[char] = &[',', ';', ':', '-', '–', '—', '(', '/'];

/// The sport as a title starts with it.
fn sport_label(sport: &SportType) -> &'static str {
    match sport {
        SportType::Ride => "Ride",
        SportType::VirtualRide => "Indoor ride",
        SportType::MountainBike => "MTB ride",
        SportType::GravelRide => "Gravel ride",
        SportType::EbikeRide => "E-bike ride",
        SportType::Run => "Run",
        SportType::VirtualRun => "Treadmill run",
        SportType::TrailRunning => "Trail run",
        SportType::Swim => "Swim",
        SportType::Walk => "Walk",
        SportType::Hike => "Hike",
        SportType::Rowing => "Row",
        SportType::StrengthTraining | SportType::Crossfit => "Strength",
        SportType::Yoga => "Yoga",
        SportType::CrossCountrySkiing | SportType::BackcountrySkiing => "Ski",
        _ => "Workout",
    }
}

/// A duration as a title shows it: `45 min`, `2 h`, `1 h 30`.
fn format_duration(seconds: u64) -> String {
    let minutes = seconds.div_ceil(60);
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m:02}"),
    }
}

/// A step's extent as a title shows it: `8 min`, `30 s`, `400 m`, `2 km`.
/// A distance of zero is no distance, as it is to the calendars, so the step
/// shows its time.
pub(crate) fn format_extent(step: &WorkoutStep) -> String {
    if let Some(distance) = step.distance_meters.filter(|meters| *meters > 0.0) {
        if distance >= 1000.0 {
            let km = format!("{:.1}", distance / 1000.0);
            return format!("{} km", km.trim_end_matches('0').trim_end_matches('.'));
        }
        return format!("{} m", distance.round());
    }
    if step.duration_seconds < 60 {
        return format!("{} s", step.duration_seconds);
    }
    let minutes = step.duration_seconds / 60;
    match step.duration_seconds % 60 {
        0 => format!("{minutes} min"),
        s => format!("{minutes} min {s:02}"),
    }
}

/// The session's planned length: its steps when it has them, else its
/// stated duration.
pub(crate) fn session_seconds(session: &PlannedSession) -> Option<u64> {
    let steps = WorkoutStep::total_seconds(&session.steps);
    if steps > 0 {
        return Some(steps);
    }
    session
        .duration_seconds
        .filter(|seconds| *seconds > 0)
        .map(u64::from)
}

/// The session's main set as a title shows it (`4×8 min`): the first
/// repeated step's count and extent.
fn main_set(session: &PlannedSession) -> Option<String> {
    session
        .steps
        .iter()
        .find(|step| step.repeat > 1)
        .map(|step| format!("{}×{}", step.repeat, format_extent(step)))
}

/// The title a neutral calendar shows for a session, generated from
/// structure alone: sport, duration and main set (`Ride 1 h 30 · 4×8 min`).
#[must_use]
pub(crate) fn neutral_title(session: &PlannedSession) -> String {
    let mut title = sport_label(&session.sport).to_owned();
    if let Some(seconds) = session_seconds(session) {
        title.push(' ');
        title.push_str(&format_duration(seconds));
    }
    if let Some(set) = main_set(session) {
        title.push_str(" · ");
        title.push_str(&set);
    }
    title
}

/// The structure title of a session with a main set (`Ride 1 h 30 · 4×8 min`).
///
/// A main set is a repeated step. A session without one gets `None`: a steady
/// session's structure names only its sport and length, which says less than
/// the words it was written in.
#[must_use]
pub fn structured_title(session: &PlannedSession) -> Option<String> {
    main_set(session).map(|_| neutral_title(session))
}

/// `text` trimmed and cut to at most [`MAX_TITLE_CHARS`] characters.
///
/// The cut falls after the last whole word that fits and adds no ellipsis:
/// a title cut between words reads as a title, where an ellipsis would read
/// as a sentence broken off. Separators the cut leaves at the end (a comma,
/// a dash, an open parenthesis) are dropped. A first word longer than the
/// limit is cut at the limit, the one case a word is split.
#[must_use]
pub fn short_title(text: &str) -> String {
    let text = text.trim();
    let Some((end, next)) = text.char_indices().nth(MAX_TITLE_CHARS) else {
        return text.to_owned();
    };
    let head = &text[..end];
    let words = if next.is_whitespace() {
        head
    } else {
        head.rfind(char::is_whitespace)
            .map_or("", |space| &head[..space])
    };
    let words = words.trim_end_matches(|c: char| c.is_whitespace() || DANGLING.contains(&c));
    if words.is_empty() {
        head.to_owned()
    } else {
        words.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::PlannedSessionKind;
    use dravr_tronc::dates::CivilDate;

    fn step(minutes: u32, repeat: u32) -> WorkoutStep {
        WorkoutStep {
            label: "s".to_owned(),
            duration_seconds: minutes * 60,
            distance_meters: None,
            target_zone: "Z3".to_owned(),
            repeat,
            repeat_group: (repeat > 1).then_some(1),
            note: None,
        }
    }

    fn session(steps: Vec<WorkoutStep>) -> PlannedSession {
        PlannedSession {
            external_id: "k".to_owned(),
            kind: PlannedSessionKind::Workout,
            date: CivilDate::from_ymd(2026, 10, 8).ok().unwrap_or_default(),
            sport: SportType::Run,
            name: "Coach's words".to_owned(),
            duration_seconds: None,
            notes: String::new(),
            steps,
            credit_dravr: false,
        }
    }

    #[test]
    fn the_title_names_sport_length_and_main_set() {
        let session = session(vec![step(15, 1), step(3, 5)]);
        assert_eq!(neutral_title(&session), "Run 30 min · 5×3 min");
    }

    #[test]
    fn a_structured_title_needs_a_main_set() {
        let intervals = session(vec![step(15, 1), step(3, 5)]);
        assert_eq!(
            structured_title(&intervals).as_deref(),
            Some("Run 30 min · 5×3 min"),
            "bug: a session with a repeated step is not titled by its structure"
        );
        let steady = session(vec![step(45, 1)]);
        assert_eq!(
            structured_title(&steady),
            None,
            "bug: a steady session with no main set got a structure title"
        );
        assert_eq!(
            structured_title(&session(Vec::new())),
            None,
            "bug: a session with no steps got a structure title"
        );
    }

    #[test]
    fn a_step_shows_its_distance_and_falls_back_to_its_time_when_the_distance_is_zero() {
        let mut lengths = step(0, 1);
        lengths.distance_meters = Some(400.0);
        assert_eq!(format_extent(&lengths), "400 m");
        lengths.distance_meters = Some(2500.0);
        assert_eq!(format_extent(&lengths), "2.5 km");
        let mut timed = step(8, 1);
        timed.distance_meters = Some(0.0);
        assert_eq!(
            format_extent(&timed),
            "8 min",
            "a zero distance is no distance"
        );
    }

    #[test]
    fn a_short_title_is_kept_as_written() {
        assert_eq!(
            short_title("  Endurance 2h Z2 "),
            "Endurance 2h Z2",
            "bug: a short title is not kept as written, trimmed"
        );
        let thirty = "2h endurance, low HR on climbs";
        assert_eq!(
            thirty.chars().count(),
            MAX_TITLE_CHARS,
            "premise: the text is exactly at the limit"
        );
        assert_eq!(
            short_title(thirty),
            thirty,
            "bug: a title at the limit was cut"
        );
    }

    #[test]
    fn a_long_title_is_cut_between_words_with_no_ellipsis() {
        let cut = short_title("Zwift 1 h en endurance facile avec 5 sprints de 12 s");
        assert_eq!(
            cut, "Zwift 1 h en endurance facile",
            "bug: a long title is not cut after its last whole word"
        );
        // The 31st character is a space: every word before it fits.
        assert_eq!(
            short_title("Zwift 1 h en endurance facile, puis 5 sprints"),
            "Zwift 1 h en endurance facile",
            "bug: a cut on a space keeps the dangling comma before it"
        );
        assert_eq!(
            short_title("Trail technique — montées 55 min"),
            "Trail technique — montées 55",
            "bug: a word the limit splits is not dropped whole"
        );
        assert_eq!(
            short_title("Sortie longue au train régulier — 4 h"),
            "Sortie longue au train",
            "bug: a cut word is not dropped whole"
        );
        assert_eq!(
            short_title("Endurance fondamentale sur route (vallonné)"),
            "Endurance fondamentale sur",
            "bug: a cut keeps part of the word the limit falls in"
        );
    }

    #[test]
    fn a_title_with_no_space_to_cut_at_is_cut_at_the_limit() {
        let word = "é".repeat(80);
        let cut = short_title(&word);
        assert_eq!(
            cut.chars().count(),
            MAX_TITLE_CHARS,
            "bug: a word past the limit is not cut at the limit"
        );
        assert!(!cut.ends_with('…'), "bug: a cut title carries an ellipsis");
    }
}
