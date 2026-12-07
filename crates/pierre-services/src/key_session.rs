// ABOUTME: Whether a session that just landed is worth a reaction: a race, hard, long, or off its plan (carnet#2022)
// ABOUTME: A copy of dravr_cageux::key_session (cageux v0.64.0) held until the platform's cageux pin reaches it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Key sessions (carnet#2022).
//!
//! LIMITATION(registre#2038): `key_session`, `usual_session_seconds` and their cut-offs are a copy of
//! `dravr_cageux::key_session`, released in cageux v0.64.0, kept byte for byte until the
//! platform's cageux pin reaches it; a cut-off changes in cageux first.
//!
//! A reaction to every synced workout costs as much as a reply and draws few:
//! the agent speaks up only about a session worth a word. [`key_session`]
//! says whether one is, and why, checking in this order:
//!
//! 1. **A race**: the provider or the athlete tagged it one
//!    ([`ActivityTag::Race`]).
//! 2. **Hard**: an intensity factor of at least [`HARD_INTENSITY_FACTOR`], or
//!    a structured workout ([`ActivityTag::Workout`]). 0.85 is where Allen and
//!    Coggan's typical session intensity factors pass from endurance-paced
//!    riding (0.75–0.85) to tempo riding and intervals (0.85–0.95) — Allen &
//!    Coggan, *Training and Racing with a Power Meter*, 3rd ed. (2019).
//! 3. **Long**: at least [`LONG_SESSION_FLOOR_SECONDS`], or
//!    [`LONG_SESSION_RATIO`] times the athlete's usual session
//!    ([`usual_session_seconds`]).
//! 4. **Off its plan**: more than [`OFF_PLAN_TOLERANCE`] away from the
//!    duration planned for it, or an aerobic decoupling above
//!    [`DECOUPLING_DRIFT_PERCENT`]. 5 % is the line Friel draws between an
//!    aerobic base that holds over a steady effort and one still building —
//!    Friel, *The Cyclist's Training Bible*, 5th ed. (2018).
//!
//! The long and off-plan cut-offs are Dravr's product rules, not published
//! thresholds. The caller reads what the session summary does not carry: the
//! intensity factor, the athlete's recent sessions, the plan's duration for
//! the day, and the decoupling when the session's streams were read.

use serde::{Deserialize, Serialize};

use pierre_core::models::{Activity, ActivityTag};

/// The intensity factor from which a session counts as hard.
pub const HARD_INTENSITY_FACTOR: f64 = 0.85;

/// How long a session must last to count as long whatever the athlete's
/// usual: 90 minutes.
pub const LONG_SESSION_FLOOR_SECONDS: f64 = 90.0 * 60.0;

/// How many times the athlete's usual session a session must last to count
/// as long.
pub const LONG_SESSION_RATIO: f64 = 1.5;

/// How far, as a share of the planned duration, a session may run from it
/// and still count as on plan.
pub const OFF_PLAN_TOLERANCE: f64 = 0.10;

/// The aerobic decoupling, in percent, above which a session counts as off
/// its plan.
pub const DECOUPLING_DRIFT_PERCENT: f64 = 5.0;

/// The fewest recent sessions an athlete's usual session is read from.
pub const MIN_SESSIONS_FOR_USUAL: usize = 3;

/// Why a session is worth a reaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeyReason {
    /// Tagged a race.
    Race,
    /// An intensity factor of at least [`HARD_INTENSITY_FACTOR`], or a
    /// structured workout.
    Hard,
    /// Longer than [`LONG_SESSION_FLOOR_SECONDS`] or [`LONG_SESSION_RATIO`]
    /// times the athlete's usual session.
    Long,
    /// Further than [`OFF_PLAN_TOLERANCE`] from its planned duration, or
    /// decoupled above [`DECOUPLING_DRIFT_PERCENT`].
    OffPlan,
}

impl KeyReason {
    /// The reason as a stable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Race => "race",
            Self::Hard => "hard",
            Self::Long => "long",
            Self::OffPlan => "off_plan",
        }
    }
}

/// What a session is judged on beside its own summary. Each field is `None`
/// when the caller could not read it; a missing reading never makes a session
/// key.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SessionContext {
    /// The athlete's usual session over the recent weeks, without this one,
    /// in seconds ([`usual_session_seconds`]).
    pub usual_session_seconds: Option<f64>,
    /// The session's intensity factor. Without one, the intensity factor the
    /// provider recorded with the activity is read.
    pub intensity_factor: Option<f64>,
    /// The duration the plan held for the session, in seconds.
    pub planned_seconds: Option<f64>,
    /// The session's aerobic decoupling, in percent.
    pub decoupling_percent: Option<f64>,
}

/// Why `activity` is worth a reaction, or `None` when it is not a key
/// session.
#[must_use]
pub fn key_session(activity: &Activity, context: &SessionContext) -> Option<KeyReason> {
    let tags = activity.merged_tags();
    if tags.contains(&ActivityTag::Race) {
        return Some(KeyReason::Race);
    }
    let intensity = context
        .intensity_factor
        .or_else(|| activity.intensity_factor().map(f64::from));
    if intensity.is_some_and(|factor| factor >= HARD_INTENSITY_FACTOR)
        || tags.contains(&ActivityTag::Workout)
    {
        return Some(KeyReason::Hard);
    }
    let seconds = session_seconds(activity);
    let longer_than_usual = context
        .usual_session_seconds
        .is_some_and(|usual| usual > 0.0 && seconds >= LONG_SESSION_RATIO * usual);
    if seconds >= LONG_SESSION_FLOOR_SECONDS || longer_than_usual {
        return Some(KeyReason::Long);
    }
    let off_duration = context.planned_seconds.is_some_and(|planned| {
        planned > 0.0 && (seconds - planned).abs() / planned > OFF_PLAN_TOLERANCE
    });
    let drifted = context
        .decoupling_percent
        .is_some_and(|percent| percent > DECOUPLING_DRIFT_PERCENT);
    (off_duration || drifted).then_some(KeyReason::OffPlan)
}

/// How long `activity` lasted, in seconds: its moving time, else its elapsed
/// time.
#[must_use]
pub fn session_seconds(activity: &Activity) -> f64 {
    activity
        .moving_time_seconds()
        .unwrap_or_else(|| activity.duration_seconds()) as f64
}

/// The athlete's usual session, in seconds: the median of `durations`, the
/// lengths of their recent sessions. `None` with fewer than
/// [`MIN_SESSIONS_FOR_USUAL`] sessions that lasted at all.
#[must_use]
pub fn usual_session_seconds(durations: &[f64]) -> Option<f64> {
    let mut lasted: Vec<f64> = durations
        .iter()
        .copied()
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .collect();
    if lasted.len() < MIN_SESSIONS_FOR_USUAL {
        return None;
    }
    lasted.sort_by(f64::total_cmp);
    let middle = lasted.len() / 2;
    Some(if lasted.len().is_multiple_of(2) {
        f64::midpoint(lasted[middle - 1], lasted[middle])
    } else {
        lasted[middle]
    })
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;

    use super::*;
    use pierre_core::models::{ActivityBuilder, SportType};

    /// A ride of `minutes` with `workout_type`.
    fn ride(minutes: u64, workout_type: Option<u32>) -> Activity {
        let mut builder = ActivityBuilder::new(
            "ride".to_owned(),
            "Ride".to_owned(),
            SportType::Ride,
            Timestamp::now(),
            minutes * 60,
            "strava".to_owned(),
        );
        if let Some(code) = workout_type {
            builder = builder.workout_type(code);
        }
        builder.build()
    }

    #[test]
    fn a_race_is_key_whatever_else_it_was() {
        assert_eq!(
            key_session(&ride(20, Some(11)), &SessionContext::default()),
            Some(KeyReason::Race),
            "bug: a short race was not a key session"
        );
    }

    #[test]
    fn a_hard_or_structured_session_is_key() {
        let hard = SessionContext {
            intensity_factor: Some(HARD_INTENSITY_FACTOR),
            ..SessionContext::default()
        };
        assert_eq!(
            key_session(&ride(45, None), &hard),
            Some(KeyReason::Hard),
            "bug: an intensity factor at the hard line was not hard"
        );
        let easy = SessionContext {
            intensity_factor: Some(HARD_INTENSITY_FACTOR - 0.01),
            ..SessionContext::default()
        };
        assert_eq!(
            key_session(&ride(45, None), &easy),
            None,
            "bug: an endurance-paced 45 minutes was a key session"
        );
        assert_eq!(
            key_session(&ride(45, Some(12)), &SessionContext::default()),
            Some(KeyReason::Hard),
            "bug: a structured workout was not a key session"
        );
    }

    #[test]
    fn a_session_is_long_past_ninety_minutes_or_half_again_the_usual() {
        assert_eq!(
            key_session(&ride(90, None), &SessionContext::default()),
            Some(KeyReason::Long),
            "bug: ninety minutes was not long"
        );
        let usual_forty = SessionContext {
            usual_session_seconds: Some(40.0 * 60.0),
            ..SessionContext::default()
        };
        assert_eq!(
            key_session(&ride(60, None), &usual_forty),
            Some(KeyReason::Long),
            "bug: an hour against a usual forty minutes was not long"
        );
        assert_eq!(
            key_session(&ride(59, None), &usual_forty),
            None,
            "bug: under half again the usual session was long"
        );
    }

    #[test]
    fn a_session_far_from_its_plan_or_drifting_is_off_plan() {
        let planned_hour = SessionContext {
            planned_seconds: Some(60.0 * 60.0),
            ..SessionContext::default()
        };
        assert_eq!(
            key_session(&ride(50, None), &planned_hour),
            Some(KeyReason::OffPlan),
            "bug: fifty minutes for a planned hour was on plan"
        );
        assert_eq!(
            key_session(&ride(55, None), &planned_hour),
            None,
            "bug: fifty-five minutes for a planned hour was off plan"
        );
        let drifted = SessionContext {
            decoupling_percent: Some(DECOUPLING_DRIFT_PERCENT + 0.5),
            ..SessionContext::default()
        };
        assert_eq!(
            key_session(&ride(50, None), &drifted),
            Some(KeyReason::OffPlan),
            "bug: a session decoupling past the line was on plan"
        );
    }

    #[test]
    fn the_usual_session_is_the_median_of_enough_sessions_that_lasted() {
        assert_eq!(
            usual_session_seconds(&[1800.0, 3600.0]),
            None,
            "bug: two sessions gave a usual session"
        );
        assert_eq!(
            usual_session_seconds(&[3600.0, 1800.0, 2400.0, 0.0]),
            Some(2400.0),
            "bug: the usual session is not the median of the sessions that lasted"
        );
        assert_eq!(
            usual_session_seconds(&[1800.0, 2400.0, 3000.0, 3600.0]),
            Some(2700.0),
            "bug: an even count did not average the two middle sessions"
        );
    }
}
