// ABOUTME: Render a plan's days and weeks as the calendar sessions a provider receives — title, notes, duration and steps
// ABOUTME: Deterministic and model-free: a day's own title, else its structure, else its first clause; week notes from the focus
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Rendering for the plan push: one [`PlannedDay`] becomes one
//! [`PlannedSession`], one plan week's focus one week note. The parent module
//! diffs what this renders against the ledger and the calendar.

use dravr_cageux::models::sport_alias::resolve_sport_type;
use dravr_tronc::dates::CivilDate;
use pierre_core::models::{
    CalendarKey, PlannedSession, PlannedSessionKind, RelativeIntensity, SportType, WorkoutStep,
};
use pierre_memory::training_plans::{parse_plan_date, PlanWeek, PlannedDay};
use pierre_providers::session_title::{short_title, structured_title};
use uuid::Uuid;

use crate::plan_fueling::FuelingDisclosure;

/// Longest title a week note gets on the calendar. A plan day's title is
/// held to [`pierre_providers::session_title::MAX_TITLE_CHARS`].
const MAX_WEEK_NOTE_TITLE_CHARS: usize = 60;

/// Sport for a plan day's free-text sport label.
///
/// Coaches write sports the way they say them, in French or English. The
/// words are read by the one alias table the activity filters read too
/// ([`resolve_sport_type`]), then the canonical snake-case names
/// [`SportType::from_internal_string`] knows. An unknown label is kept as
/// [`SportType::Other`] so the provider files it as a generic workout
/// rather than guessing a discipline.
#[must_use]
pub fn plan_sport(label: &str) -> SportType {
    resolve_sport_type(label).unwrap_or_else(|| {
        SportType::from_internal_string(&label.trim().to_lowercase().replace(' ', "_"))
    })
}

/// Truncate to `max` characters, marking the cut with an ellipsis.
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The first clause of the agent's prescription: its words up to the first
/// sentence break, colon, line break or spaced dash.
fn first_clause(workout: &str) -> &str {
    let clause = workout
        .split(['.', ';', ':', '\n'])
        .next()
        .unwrap_or_default();
    let clause = clause.split(" — ").next().unwrap_or(clause);
    clause.split(" – ").next().unwrap_or(clause).trim()
}

/// The calendar title of a plan day: the session's gist, because Zwift
/// copies the title and Strava shows it after its own prefix ("Zwift -
/// Intervals icu: …"), while the detail rides the entry's notes.
///
/// In order: the title the agent gave the day; else, for a session whose
/// steps carry a main set, the title its structure gives
/// ([`structured_title`], `Ride 1 h 30 · 4×8 min`), never cut because a cut
/// would drop part of the structure; else the first clause of the
/// prescription; else the sport. A written title or clause goes through
/// [`short_title`]: trimmed, and cut between words to 30 characters with no
/// ellipsis. The save already holds a title to that bound, so a saved title
/// goes out as written.
fn day_title(day: &PlannedDay, session: &PlannedSession) -> String {
    if let Some(title) = day
        .title
        .as_deref()
        .map(short_title)
        .filter(|title| !title.is_empty())
    {
        return title;
    }
    if let Some(title) = structured_title(session) {
        return title;
    }
    let clause = short_title(first_clause(&day.workout));
    if clause.is_empty() {
        return session.sport.display_name().to_owned();
    }
    clause
}

/// Render one plan day as a calendar session, or `None` for a rest day or a
/// day whose date is not a plan date.
///
/// A day with `steps` is the structured case: the steps go out as they are
/// and the session lasts as long as they add up to, which is what lets the
/// provider build the workout and compute its planned load. A day without
/// them gets one structured step only when the agent stated an intensity
/// Dravr can express as a target; the sport name is the cue because a cue
/// drawn from the prose could carry a "2h" the provider's parser would read
/// as a duration.
///
/// `fueling` decides whether the note carries the day's fuelling rates or the
/// statement that a clinician sets them.
#[must_use]
pub fn plan_day_session(
    user_id: Uuid,
    day: &PlannedDay,
    ordinal: usize,
    fueling: &FuelingDisclosure,
) -> Option<PlannedSession> {
    if day.is_rest() {
        return None;
    }
    let date = parse_plan_date(&day.date)?;
    let sport = plan_sport(&day.sport);
    let intensity = day.intensity.trim();
    let mut notes = day.workout.trim().to_owned();
    if !intensity.is_empty() {
        if !notes.is_empty() {
            notes.push('\n');
        }
        notes.push_str(intensity);
    }
    // The fuelling line rides the note because that is the field every
    // provider calendar renders. A protocol the agent prescribed and the
    // athlete cannot see on the day is the same as no protocol at all — and
    // for an athlete whose clinician sets the amounts, the line says so in
    // place of the rates.
    if let Some(protocol) = day.fueling.as_ref() {
        if !notes.is_empty() {
            notes.push('\n');
        }
        notes.push_str(&fueling.clause(protocol));
    }
    let (duration_seconds, steps) = if day.steps.is_empty() {
        let duration_seconds = day
            .duration_min
            .filter(|minutes| *minutes > 0)
            .map(|minutes| minutes.saturating_mul(60));
        let steps = match (duration_seconds, RelativeIntensity::parse(intensity)) {
            (Some(seconds), Some(_)) => vec![WorkoutStep {
                label: sport.display_name().to_owned(),
                duration_seconds: seconds,
                distance_meters: None,
                target_zone: intensity.to_owned(),
                repeat: 1,
                repeat_group: None,
                note: None,
            }],
            _ => Vec::new(),
        };
        (duration_seconds, steps)
    } else {
        // The save bounds a day at 24 hours, so the total fits; saturating
        // is the honest answer for a row that somehow does not.
        let total = u32::try_from(WorkoutStep::total_seconds(&day.steps)).unwrap_or(u32::MAX);
        (Some(total), day.steps.clone())
    };
    let mut session = PlannedSession {
        external_id: CalendarKey::plan_day(user_id, date, ordinal),
        kind: PlannedSessionKind::Workout,
        date,
        sport,
        name: String::new(),
        duration_seconds,
        notes,
        steps,
        credit_dravr: false,
    };
    // A structure title reads the session's steps and length, so the title
    // is chosen once the session holds them.
    session.name = day_title(day, &session);
    Some(session)
}

/// Render a plan week's focus as a week note, or `None` when the week has
/// no focus to pin.
#[must_use]
pub fn week_note_session(
    user_id: Uuid,
    week: &PlanWeek,
    week_start: CivilDate,
) -> Option<PlannedSession> {
    let focus = week.focus.trim();
    if focus.is_empty() {
        return None;
    }
    let mut notes = focus.to_owned();
    let reason = week.adjustment_reason.trim();
    if !reason.is_empty() {
        notes.push('\n');
        notes.push_str(reason);
    }
    Some(PlannedSession {
        external_id: CalendarKey::plan_week_note(user_id, week_start),
        kind: PlannedSessionKind::WeekNote,
        date: week_start,
        sport: SportType::Workout,
        name: truncate_chars(focus, MAX_WEEK_NOTE_TITLE_CHARS),
        duration_seconds: None,
        notes,
        steps: Vec::new(),
        credit_dravr: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_coach_editors_one_tap_sports_file_as_their_discipline() {
        assert_eq!(
            plan_sport("strength"),
            SportType::StrengthTraining,
            "bug: the Strength chip's word files as strength training"
        );
        assert_eq!(
            plan_sport("crossfit"),
            SportType::Crossfit,
            "bug: the CrossFit chip's word files as CrossFit"
        );
        assert_eq!(
            plan_sport("yoga"),
            SportType::Yoga,
            "bug: the Yoga chip's word files as yoga"
        );
        // Mobility has no discipline of its own on any calendar.
        assert_eq!(
            plan_sport("mobility"),
            SportType::Workout,
            "bug: the Mobility chip's word files as a generic workout"
        );
        assert_eq!(
            plan_sport("Étirements"),
            SportType::Workout,
            "bug: the French word for stretching, capitalised, files as a generic workout"
        );
        assert_eq!(
            plan_sport("stretching"),
            SportType::Workout,
            "bug: stretching files as a generic workout"
        );
    }
}
