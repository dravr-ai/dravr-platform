// ABOUTME: Past calendar sessions their calendar did not pair that an activity of their sport did on another source
// ABOUTME: The missed-session rule over the athlete's activities, less those the calendar holds; names sessions, never figures

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Sessions done on another source
//!
//! A planned session stays unpaired on its calendar when what the athlete
//! did never reaches it: `CrossFit` logged on Strava, a `PowerWatts` ride
//! that syncs only to Strava. Dravr's missed-session check counts it done
//! all the same, by an activity of its sport on the day or a day either side
//! ([`missed_sessions::judge`], carnet#2012). This module gives the same
//! verdict to the agent reading the calendar (`get_planned_workouts`), so it
//! can offer to record those sessions done there (`record_session_done`)
//! instead of asking the coach to name each one (carnet#2069).
//!
//! - **Only what the calendar does not hold.** A workout any recording of
//!   which came from the calendar's own provider is left out: the calendar
//!   already has it, and a record would put a second activity beside it.
//!   Dravr's own records read back from the calendar are such recordings.
//! - **The session, never the activity.** An entry names the session (its
//!   calendar, id and day) and the services that hold what did it, by the
//!   names the athlete knows them. No figure or title of the activity
//!   reaches it.
//! - **Through the gates in force.** The activities are read as every read
//!   of the call is: an outside client, a group chat, or an athlete who keeps
//!   a source from AI gets none of that source's workouts, so no entry rests
//!   on them.
//! - **Every entry rests on a real workout.** Each one is an activity of the
//!   session's sport within a day of it that the read found and the calendar
//!   holds no recording of. A read that missed the calendar's own copy (cut
//!   at its limit, or that source kept from AI) can list a session the
//!   calendar left unpaired beside it; `record_session_done` then refuses
//!   the record, since it finds that activity on the calendar.
//!
//! The signal behind an entry can come from Strava. Phil accepted that on
//! 2026-12-10 for the record it leads to, as he did for the missed-session
//! check (the 2026-08-16 legal read's R6 advised against a coach-visible
//! Strava-derived verdict). The record carries only the session's own title,
//! sport, day and planned duration, and what a person states (D3 of the
//! dravr-vault plan `2026-12-06 Cross-Source Session Completion`).

use std::collections::BTreeMap;
use std::sync::Arc;

use dravr_tronc::dates::CivilDate;
use pierre_core::errors::AppResult;
use pierre_core::models::{PlannedWorkout, TenantId};
use pierre_providers::backend_resolver;
use pierre_services::athlete_clock;
use pierre_services::missed_sessions::{self, DoneActivity, Pairing, PlannedSession};
use serde::Serialize;
use uuid::Uuid;

use crate::runtime::ToolRuntime;
use crate::session_days::{self, HeldActivity};

/// The most activities one read takes: a year of several a week. The read
/// is newest first, so one cut short can only leave the oldest sessions
/// unlisted.
const ACTIVITY_LIMIT: i64 = 1_000;

/// A past session its calendar did not pair that an activity of its sport
/// did, on a source that calendar does not hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DoneElsewhere {
    /// The calendar the session is on, by the name the athlete knows it.
    pub provider: String,
    /// The session's `provider_workout_id` on that calendar.
    pub provider_workout_id: String,
    /// The day it was planned for.
    pub date: CivilDate,
    /// The services that hold the activity that did it, by the names the
    /// athlete knows them: never the calendar itself.
    pub done_on: Vec<String>,
}

/// The sessions of `workouts` done on a source their calendar does not hold,
/// oldest first, for the athlete `who` names, as of their `today`.
///
/// Reads the athlete's activities only when a past session is unpaired, and
/// through whatever gates the caller runs it under.
///
/// # Errors
///
/// Returns the repository error from the activity read.
pub(crate) async fn find(
    resources: &Arc<dyn ToolRuntime>,
    who: (Uuid, TenantId),
    workouts: &[PlannedWorkout],
    today: CivilDate,
) -> AppResult<Vec<DoneElsewhere>> {
    let past: Vec<&PlannedWorkout> = workouts
        .iter()
        .filter(|workout| workout.date() <= today)
        .collect();
    if past
        .iter()
        .all(|workout| workout.completed_activity_id().is_some())
    {
        return Ok(Vec::new());
    }
    let (Some(first), Some(last)) = (
        past.iter().map(|workout| workout.date()).min(),
        past.iter().map(|workout| workout.date()).max(),
    ) else {
        return Ok(Vec::new());
    };
    let zone = athlete_clock::athlete_zone(resources.repos(), who.0).await;
    let read =
        session_days::read_held_activities(resources, who, &zone, (first, last), ACTIVITY_LIMIT)
            .await?;
    Ok(judged(&past, &read.activities, today))
}

/// Each unpaired session of `past` that an activity of `held` did, the
/// calendar holding no recording of it, judged calendar by calendar, oldest
/// first.
///
/// Every past session of a calendar is judged by the missed-session rule,
/// each calendar on its own since each takes its own record: a session its
/// calendar paired first takes one activity of its sport on its day, so the
/// copy of what it paired never does for another session. The calendar's own
/// recordings are tried first, so a session takes the one the calendar holds
/// before another source's. An unpaired session whose match the calendar
/// holds is the calendar's to pair, never a record's. When Dravr holds no
/// copy from the calendar, a paired session may take another workout of its
/// day, which leaves a neighbour unlisted rather than offered on its copy.
fn judged(past: &[&PlannedWorkout], held: &[HeldActivity], today: CivilDate) -> Vec<DoneElsewhere> {
    let mut by_calendar: BTreeMap<&str, Vec<&PlannedWorkout>> = BTreeMap::new();
    for workout in past {
        by_calendar
            .entry(workout.provider())
            .or_default()
            .push(workout);
    }
    let mut found: Vec<DoneElsewhere> = by_calendar
        .into_iter()
        .flat_map(|(backend, workouts)| {
            let mut tried: Vec<&HeldActivity> = held.iter().collect();
            tried.sort_by_key(|activity| !activity.held_by.contains(backend));
            let activities: Vec<DoneActivity> = tried
                .iter()
                .map(|activity| activity.activity.clone())
                .collect();
            let sessions: Vec<PlannedSession> = workouts
                .iter()
                .map(|workout| PlannedSession {
                    date: workout.date(),
                    sport: workout.sport_type().clone(),
                    pairing: Pairing::Provider {
                        provider: backend.to_owned(),
                        completed: workout.completed_activity_id().is_some(),
                    },
                })
                .collect();
            missed_sessions::judge(&sessions, &activities, today)
                .into_iter()
                .zip(workouts)
                .filter(|(_, workout)| workout.completed_activity_id().is_none())
                .filter_map(|(judged, workout)| {
                    let activity = tried.get(judged.activity?)?;
                    if activity.held_by.contains(backend) {
                        return None;
                    }
                    // Both backends of a mirror pair (`sciotte` and
                    // `strava`) name one service: each is named once.
                    let mut done_on: Vec<String> = activity
                        .held_by
                        .iter()
                        .map(|source| backend_resolver::user_facing_name(source).to_owned())
                        .collect();
                    done_on.sort();
                    done_on.dedup();
                    Some(DoneElsewhere {
                        provider: backend_resolver::user_facing_name(backend).to_owned(),
                        provider_workout_id: workout.provider_workout_id().to_owned(),
                        date: workout.date(),
                        done_on,
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect();
    found.sort_by_key(|entry| entry.date);
    found
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use pierre_core::models::{PlannedWorkoutBuilder, SportType};

    use super::*;

    fn day(d: u32) -> CivilDate {
        CivilDate::from_ymd(2026, 12, d).expect("a real day")
    }

    fn session(backend: &str, id: &str, d: u32, sport: SportType) -> PlannedWorkout {
        PlannedWorkoutBuilder::new(backend, id, day(d), sport, "Session").build()
    }

    /// A session its calendar paired with the activity `paired`.
    fn paired(backend: &str, id: &str, d: u32, sport: SportType, paired: &str) -> PlannedWorkout {
        PlannedWorkoutBuilder::new(backend, id, day(d), sport, "Session")
            .completed_activity_id(paired.to_owned())
            .build()
    }

    fn held(d: u32, sport: SportType, by: &[&str]) -> HeldActivity {
        HeldActivity {
            activity: DoneActivity {
                date: day(d),
                sport,
            },
            held_by: by.iter().map(|b| (*b).to_owned()).collect::<BTreeSet<_>>(),
        }
    }

    fn ids(found: &[DoneElsewhere]) -> Vec<&str> {
        found
            .iter()
            .map(|entry| entry.provider_workout_id.as_str())
            .collect()
    }

    #[test]
    fn a_session_done_on_strava_alone_is_listed() {
        let crossfit = session("intervals_icu", "11", 1, SportType::Crossfit);
        let found = judged(
            &[&crossfit],
            &[held(1, SportType::Crossfit, &["strava"])],
            day(10),
        );
        assert_eq!(
            found,
            vec![DoneElsewhere {
                provider: backend_resolver::user_facing_name("intervals_icu").to_owned(),
                provider_workout_id: "11".to_owned(),
                date: day(1),
                done_on: vec![backend_resolver::user_facing_name("strava").to_owned()],
            }],
            "bug: a session only Strava recorded is not offered, or its source is not named"
        );
    }

    #[test]
    fn a_workout_the_calendar_holds_is_never_a_reason() {
        let ride = session("intervals_icu", "12", 2, SportType::Ride);
        let found = judged(
            &[&ride],
            &[held(2, SportType::Ride, &["intervals_icu", "strava"])],
            day(10),
        );
        assert!(
            found.is_empty(),
            "bug: a workout already on the calendar would be recorded a second time"
        );
    }

    #[test]
    fn the_rule_is_the_missed_session_check_s() {
        let moved = session("intervals_icu", "13", 3, SportType::Ride);
        let other_sport = session("intervals_icu", "14", 5, SportType::Run);
        let found = judged(
            &[&moved, &other_sport],
            &[
                held(4, SportType::Ride, &["strava"]),
                held(5, SportType::Swim, &["strava"]),
            ],
            day(10),
        );
        assert_eq!(
            ids(&found),
            ["13"],
            "bug: a day-moved session must match and another sport must not"
        );
    }

    #[test]
    fn one_workout_does_for_one_session() {
        let first = session("intervals_icu", "15", 6, SportType::Crossfit);
        let second = session("intervals_icu", "16", 6, SportType::Crossfit);
        let found = judged(
            &[&first, &second],
            &[held(6, SportType::Crossfit, &["strava"])],
            day(10),
        );
        assert_eq!(found.len(), 1, "bug: one workout listed two sessions");
    }

    #[test]
    fn each_calendar_leaves_out_only_its_own_recordings() {
        let on_intervals = session("intervals_icu", "17", 7, SportType::Ride);
        let on_peaks = session("trainingpeaks", "1:18", 7, SportType::Ride);
        let found = judged(
            &[&on_intervals, &on_peaks],
            &[held(7, SportType::Ride, &["intervals_icu"])],
            day(10),
        );
        assert_eq!(
            ids(&found),
            ["1:18"],
            "bug: a ride intervals.icu holds is a reason on TrainingPeaks, never on intervals.icu"
        );
    }

    #[test]
    fn the_copy_of_what_the_calendar_paired_never_does_for_another_session() {
        // Dravr holds no copy from the calendar: the morning ride it paired
        // reaches Dravr from Strava alone. It is the morning's, never the
        // evening session's.
        let morning = paired("intervals_icu", "19", 8, SportType::Ride, "i801");
        let evening = session("intervals_icu", "20", 8, SportType::Ride);
        let found = judged(
            &[&morning, &evening],
            &[held(8, SportType::Ride, &["strava"])],
            day(10),
        );
        assert!(
            found.is_empty(),
            "bug: a paired session's own ride was offered for another session: {found:?}"
        );
    }

    #[test]
    fn a_paired_session_takes_the_calendars_recording_before_another_sources() {
        // The outdoor ride the calendar paired, and a PowerWatts ride only
        // Strava holds: the paired session takes its own, so the PowerWatts
        // ride does the unpaired session.
        let outdoor = paired("intervals_icu", "21", 9, SportType::Ride, "i901");
        let powerwatts = session("intervals_icu", "22", 9, SportType::Ride);
        let found = judged(
            &[&outdoor, &powerwatts],
            &[
                held(9, SportType::Ride, &["strava"]),
                held(9, SportType::Ride, &["garmin", "intervals_icu"]),
            ],
            day(10),
        );
        assert_eq!(
            ids(&found),
            ["22"],
            "bug: the paired session took the Strava-only ride its unpaired neighbour did"
        );
        assert_eq!(
            found[0].done_on,
            [backend_resolver::user_facing_name("strava")],
            "bug: the source of the ride that did it is not named"
        );
    }

    #[test]
    fn a_service_reached_through_both_its_backends_is_named_once() {
        // The Strava mirror stamps its recordings `sciotte`, the Strava API
        // `strava`: both are Strava to the athlete.
        let crossfit = session("intervals_icu", "23", 1, SportType::Crossfit);
        let found = judged(
            &[&crossfit],
            &[held(1, SportType::Crossfit, &["sciotte", "strava"])],
            day(10),
        );
        assert_eq!(
            found,
            vec![DoneElsewhere {
                provider: backend_resolver::user_facing_name("intervals_icu").to_owned(),
                provider_workout_id: "23".to_owned(),
                date: day(1),
                done_on: vec![backend_resolver::user_facing_name("strava").to_owned()],
            }],
            "bug: a service holding the workout through two backends is named twice"
        );
    }
}
