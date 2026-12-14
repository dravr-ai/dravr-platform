// ABOUTME: Intervals.icu calendar rendering — a PlannedSession into the EventEx body, steps into the workout text DSL
// ABOUTME: Pure functions and wire shapes; the calendar-write methods call event_body, and sport_of_type reads an intervals.icu type back
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Intervals.icu calendar rendering
//!
//! Everything between a provider-agnostic [`PlannedSession`] and the JSON
//! Intervals.icu accepts on `POST /events` and `PUT /events/{id}`: the event
//! category and `type`, the `external_id`, `moving_time`, and the description
//! — agent prose first (escaped so it cannot be read as steps), then the
//! steps in Intervals.icu's workout text DSL (`- Warm-up 10m Z2`, `4x`
//! repeat headers), with targets resolved through [`RelativeIntensity`] so a
//! zone stays a zone and the athlete's own thresholds apply on the calendar.
//! The DSL is parsed server-side on every write and cannot be disabled, which
//! is why prose is escaped rather than trusted.

use dravr_cageux::models::sport_alias::resolve_sport_type;
use dravr_tronc::date_pattern;
use dravr_tronc::dates::{CivilDate, CivilDateTime, Pattern};
use serde::Deserialize;
use serde_json::json;

use crate::errors::{AppError, AppResult};
use crate::intervals_icu_provider::{parse_local_dt, QUERY_DATETIME_FORMAT};
use crate::models::periodization::ThresholdBasis;
use crate::models::{
    CalendarEventRef, CompletedSession, ImportedActivity, PlannedSession, PlannedSessionKind,
    RelativeIntensity, SportType, WorkoutStep,
};

/// The wall clock a manual activity starts at, as Intervals.icu reads
/// `start_date_local`: [`QUERY_DATETIME_FORMAT`], no offset, whole seconds.
const LOCAL_START_PATTERN: Pattern<CivilDateTime> =
    date_pattern!(CivilDateTime, QUERY_DATETIME_FORMAT);

/// Map a [`SportType`] to the Intervals.icu calendar event `type` string
/// (Intervals.icu uses Strava's activity-type vocabulary). Anything without a
/// named type goes out as the generic `Workout`.
pub(crate) fn intervals_event_type(sport: &SportType) -> &'static str {
    match sport {
        SportType::Ride => "Ride",
        SportType::VirtualRide => "VirtualRide",
        SportType::EbikeRide => "EBikeRide",
        SportType::MountainBike => "MountainBikeRide",
        SportType::GravelRide => "GravelRide",
        SportType::Run => "Run",
        SportType::VirtualRun => "VirtualRun",
        SportType::TrailRunning => "TrailRun",
        SportType::Swim => "Swim",
        SportType::Walk => "Walk",
        SportType::Hike => "Hike",
        SportType::Yoga => "Yoga",
        SportType::StrengthTraining => "WeightTraining",
        SportType::Crossfit => "Crossfit",
        SportType::Rowing => "Rowing",
        SportType::CrossCountrySkiing => "NordicSki",
        SportType::AlpineSkiing => "AlpineSki",
        _ => "Workout",
    }
}

/// The [`SportType`] an Intervals.icu `type` names, on an activity or a
/// planned event alike: intervals.icu names both from one vocabulary, so Dravr
/// reads both through this one table (carnet#2070). It is the inverse of
/// [`intervals_event_type`], so a session Dravr wrote reads back as the sport
/// it was written for. A type outside it reads through the shared activity
/// vocabulary, then through cageux's alias table for a lowercase or aliased
/// label ("cycling"), and stays its own label when neither knows it. A type
/// left unstated is a generic workout, the type [`intervals_event_type`]
/// writes for a sport it has no name for.
pub(crate) fn sport_of_type(intervals_type: Option<&str>) -> SportType {
    match intervals_type.map_or_default(str::trim) {
        "Ride" => SportType::Ride,
        "VirtualRide" => SportType::VirtualRide,
        "EBikeRide" => SportType::EbikeRide,
        "MountainBikeRide" => SportType::MountainBike,
        "GravelRide" => SportType::GravelRide,
        "Run" => SportType::Run,
        "VirtualRun" => SportType::VirtualRun,
        "TrailRun" => SportType::TrailRunning,
        "Swim" => SportType::Swim,
        "Walk" => SportType::Walk,
        "Hike" => SportType::Hike,
        "Yoga" => SportType::Yoga,
        "WeightTraining" => SportType::StrengthTraining,
        "Rowing" => SportType::Rowing,
        "NordicSki" => SportType::CrossCountrySkiing,
        "AlpineSki" => SportType::AlpineSkiing,
        "Workout" | "" => SportType::Workout,
        other => match SportType::from_provider_string(other, None) {
            SportType::Other(_) => {
                resolve_sport_type(other).unwrap_or_else(|| SportType::Other(other.to_owned()))
            }
            known => known,
        },
    }
}

/// Event category for a training session.
const EVENT_CATEGORY_WORKOUT: &str = "WORKOUT";

/// Event category for a note pinned to the calendar.
const EVENT_CATEGORY_NOTE: &str = "NOTE";

/// Which target family the step DSL resolves a zone against for a sport.
///
/// Intervals.icu resolves `Z2` against the athlete's own power zones, `Z2 HR`
/// against their heart-rate zones and `Z2 Pace` against their pace zones, so a
/// relative zone stays relative — the athlete's thresholds apply underneath,
/// and an FTP retest never invalidates a pushed session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetFamily {
    /// Power, for every cycling discipline.
    Power,
    /// Pace, for running and swimming.
    Pace,
    /// Heart rate, for everything else.
    HeartRate,
}

fn target_family(sport: &SportType) -> TargetFamily {
    match sport {
        SportType::Ride
        | SportType::VirtualRide
        | SportType::EbikeRide
        | SportType::MountainBike
        | SportType::GravelRide => TargetFamily::Power,
        SportType::Run | SportType::VirtualRun | SportType::TrailRunning | SportType::Swim => {
            TargetFamily::Pace
        }
        _ => TargetFamily::HeartRate,
    }
}

fn zone_target(n: u8, family: TargetFamily) -> String {
    match family {
        TargetFamily::Power => format!("Z{n}"),
        TargetFamily::Pace => format!("Z{n} Pace"),
        TargetFamily::HeartRate => format!("Z{n} HR"),
    }
}

/// The threshold a percent band with no named basis is of: the sport's own
/// target family, the way a bare zone is.
const fn family_basis(family: TargetFamily) -> ThresholdBasis {
    match family {
        TargetFamily::Power => ThresholdBasis::Ftp,
        TargetFamily::Pace => ThresholdBasis::Pace,
        TargetFamily::HeartRate => ThresholdBasis::HeartRate,
    }
}

/// A percentage band in the DSL's own spelling, suffixed with the threshold
/// it is of. The workout-builder text reads a bare `88-93%` as a percent of
/// FTP, `95-100% LTHR` as a percent of threshold heart rate (`% HR` alone is
/// a percent of maximum heart rate) and
/// `90-95% Pace` as a percent of threshold pace, read as speed so a higher
/// percent is faster — the reading [`ThresholdBasis::Pace`] states. Source:
/// the Intervals.icu "Workout Builder Syntax Quick Guide"
/// (forum.intervals.icu/t/123701) and "Workout builder"
/// (forum.intervals.icu/t/1163).
///
/// The bases the parametric families added go out only where the DSL has a
/// native form that resolves against the athlete's own Intervals.icu data:
/// `% HR` (of maximum heart rate) and `% MMP <duration>` (of best power for
/// the duration). A MAP band goes out as `% MMP 5m`, best five-minute power
/// standing in for maximal aerobic power — the research note's "cheapest
/// existing export" for MAP-anchored reps, and a number Intervals.icu holds,
/// not one Dravr computed. CP, CS, vVO2max and heart-rate reserve have no
/// native form; converting them would push Dravr's own default ratios into
/// a payload that carries none today, so they go out open (founders' open
/// decision on pushing new bases: convert only at high anchor confidence,
/// and no stored anchor carries a confidence yet).
fn percent_target(low: u16, high: u16, basis: ThresholdBasis) -> Option<String> {
    let band = if low == high {
        format!("{low}%")
    } else {
        format!("{low}-{high}%")
    };
    match basis {
        ThresholdBasis::Ftp => Some(band),
        ThresholdBasis::Pace => Some(format!("{band} Pace")),
        ThresholdBasis::HeartRate => Some(format!("{band} LTHR")),
        ThresholdBasis::MaxHeartRate => Some(format!("{band} HR")),
        ThresholdBasis::Map => Some(format!("{band} MMP 5m")),
        ThresholdBasis::Mmp { seconds } if seconds % 60 == 0 => {
            Some(format!("{band} MMP {}m", seconds / 60))
        }
        ThresholdBasis::Mmp { seconds } => Some(format!("{band} MMP {seconds}s")),
        ThresholdBasis::CriticalPower
        | ThresholdBasis::CriticalSpeed
        | ThresholdBasis::VVo2max
        | ThresholdBasis::HeartRateReserve => None,
    }
}

/// Render a step's `target_zone` as an Intervals.icu target, or `None` when
/// the step has no target the workout-builder text can state. A label
/// outside [`RelativeIntensity`]'s grammar is prose; the step then goes out
/// as a timed step with no target rather than a wrong one.
///
/// A percent band keeps the threshold it names whatever the sport: `88-93%
/// FTP` on a run is a power target, not a pace one. Only a band that names
/// no threshold takes the sport's family.
fn dsl_target(target_zone: &str, family: TargetFamily) -> Option<String> {
    match RelativeIntensity::parse(target_zone)? {
        RelativeIntensity::Zone(n) => Some(zone_target(n, family)),
        RelativeIntensity::HeartRateZone(n) => Some(zone_target(n, TargetFamily::HeartRate)),
        RelativeIntensity::SweetSpot => match family {
            TargetFamily::Power => percent_target(88, 94, ThresholdBasis::Ftp),
            other => Some(zone_target(3, other)),
        },
        RelativeIntensity::Percent {
            low,
            high,
            threshold,
        } => percent_target(low, high, threshold.unwrap_or_else(|| family_basis(family))),
        // The workout-builder text has no perceived-exertion target: its
        // targets are power, heart rate and pace (percent, absolute or zone),
        // and neither syntax guide names an RPE form. An RPE step therefore
        // goes out timed and untargeted, the way a prose label does, and the
        // athlete still reads the step's label and note. No lactate target
        // either: a lactate band is a test-and-adjust cue read the same way.
        RelativeIntensity::Rpe(_) | RelativeIntensity::Lactate { .. } => None,
    }
}

/// A step's extent in DSL units: a distance when the step has one (`mtr`, not
/// `m` — in this DSL `m` is minutes), otherwise its duration.
fn dsl_extent(step: &WorkoutStep) -> String {
    if let Some(distance) = step.distance_meters {
        if distance >= 1000.0 {
            let km = format!("{:.2}", distance / 1000.0);
            return format!("{}km", km.trim_end_matches('0').trim_end_matches('.'));
        }
        return format!("{}mtr", distance.round() as u32);
    }
    let minutes = step.duration_seconds / 60;
    let seconds = step.duration_seconds % 60;
    match (minutes, seconds) {
        (0, s) => format!("{s}s"),
        (m, 0) => format!("{m}m"),
        (m, s) => format!("{m}m{s}s"),
    }
}

/// One DSL step line: the label is the cue Intervals.icu shows on the device,
/// then the extent, then the target when the zone label resolves to one.
fn dsl_step_line(step: &WorkoutStep, family: TargetFamily) -> String {
    let mut line = format!("- {} {}", step.label.trim(), dsl_extent(step));
    if let Some(target) = dsl_target(&step.target_zone, family) {
        line.push(' ');
        line.push_str(&target);
    }
    line
}

/// Render the steps as DSL text. Consecutive steps sharing a `repeat` above
/// one and the same `repeat_group` form one `{n}x` block (the DSL's repeat
/// header groups the lines that follow it until a blank line), so a 4×(8 min
/// on / 4 min off) set renders as a single four-repeat block rather than
/// eight lines, while 3×(1 min on / 1 min off) straight into 3×(30 s on /
/// 30 s off) — two sets with the same count, told apart by their group —
/// renders as two blocks rather than one four-step set.
fn render_steps(steps: &[WorkoutStep], family: TargetFamily) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut open_set: Option<(u32, Option<u32>)> = None;
    for step in steps {
        let line = dsl_step_line(step, family);
        if step.repeat > 1 {
            let set = (step.repeat, step.repeat_group);
            if open_set != Some(set) {
                if !out.is_empty() {
                    out.push(String::new());
                }
                out.push(format!("{}x", step.repeat));
                open_set = Some(set);
            }
        } else if open_set.take().is_some() {
            out.push(String::new());
        }
        out.push(line);
    }
    out.join("\n")
}

/// Keep a prose line from being read as DSL: a leading `-` starts a step and
/// a trailing `{n}x` opens a repeat block, and Intervals.icu parses the
/// description on every write with no way to opt out. The prose keeps its
/// words; only the two markers change shape.
fn escape_prose_line(line: &str) -> String {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix('-') {
        return format!("– {}", rest.trim_start());
    }
    let ends_with_repeat = trimmed
        .strip_suffix('x')
        .map(|head| head.chars().rev().take_while(char::is_ascii_digit).count())
        .is_some_and(|digits| digits > 0);
    if ends_with_repeat {
        return format!("{trimmed}.");
    }
    line.to_owned()
}

/// The event description: the agent's prose first (session notes, then each
/// step's cue as `label: note`), a blank line, then the step DSL. Either half
/// may be absent; a prose-only session is a timed entry the athlete reads, a
/// steps-only one is pure structure.
pub(crate) fn render_description(session: &PlannedSession) -> String {
    let mut prose: Vec<String> = session
        .notes
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(escape_prose_line)
        .collect();
    for step in &session.steps {
        if let Some(note) = step.note.as_deref().map(str::trim) {
            if !note.is_empty() {
                prose.push(escape_prose_line(&format!("{}: {note}", step.label.trim())));
            }
        }
    }
    let steps = render_steps(&session.steps, target_family(&session.sport));
    match (prose.is_empty(), steps.is_empty()) {
        (true, true) => String::new(),
        (false, true) => prose.join("\n"),
        (true, false) => steps,
        (false, false) => format!("{}\n\n{steps}", prose.join("\n")),
    }
}

/// What a workout's title ends with when the athlete credits Dravr on it
/// (carnet#2019). Zwift copies the event name, and Strava shows it.
const DRAVR_CREDIT_SUFFIX: &str = " · Dravr";

/// The event name for a workout: its title, with Dravr's credit appended when
/// the session carries it. Week notes never carry it.
fn workout_name(session: &PlannedSession) -> String {
    if session.credit_dravr {
        format!("{}{DRAVR_CREDIT_SUFFIX}", session.name)
    } else {
        session.name.clone()
    }
}

/// The `EventEx` body Intervals.icu expects for a session.
pub(crate) fn event_body(session: &PlannedSession) -> serde_json::Value {
    let start_date_local = format!("{}T00:00:00", session.date);
    match session.kind {
        PlannedSessionKind::Workout => {
            let mut body = json!({
                "category": EVENT_CATEGORY_WORKOUT,
                "start_date_local": start_date_local,
                "type": intervals_event_type(&session.sport),
                "name": workout_name(session),
                "description": render_description(session),
                "external_id": session.external_id,
            });
            if let Some(seconds) = session.duration_seconds {
                body["moving_time"] = json!(seconds);
            }
            body
        }
        PlannedSessionKind::WeekNote => json!({
            "category": EVENT_CATEGORY_NOTE,
            "start_date_local": start_date_local,
            "name": session.name,
            "description": render_description(session),
            "external_id": session.external_id,
            "for_week": true,
        }),
    }
}

/// The manual-activity body that records `session` as done, paired with its
/// planned event `event_id` (carnet#2013).
///
/// It starts at midnight on the session's day: a person stated the day, not
/// the time. `external_id` makes a second record of the session update the
/// first through the bulk endpoint's upsert.
pub(crate) fn completed_activity_body(
    session: &CompletedSession,
    event_id: i64,
) -> serde_json::Value {
    let mut body = json!({
        "start_date_local": format!("{}T00:00:00", session.date),
        "type": intervals_event_type(&session.sport),
        "name": session.name,
        "moving_time": session.duration_seconds,
        "elapsed_time": session.duration_seconds,
        "paired_event_id": event_id,
        "external_id": session.record_key(),
    });
    if let Some(rpe) = session.rpe {
        body["icu_rpe"] = json!(rpe);
    }
    if let Some(description) = &session.description {
        body["description"] = json!(description);
    }
    body
}

/// The manual-activity body that imports `activity`, a recording another
/// of the athlete's services holds, with its figures (carnet#2104), paired
/// with the planned event `event_id` when it completes one.
///
/// It starts at the wall clock the recording started at. `external_id`
/// names the source and its id, so a second import of the recording updates
/// the first through the bulk endpoint's upsert, and the activity, read back,
/// keeps that source's terms. A figure the source did not measure is left
/// out, never sent as zero.
pub(crate) fn imported_activity_body(
    activity: &ImportedActivity,
    event_id: Option<i64>,
) -> serde_json::Value {
    let mut body = json!({
        "start_date_local": activity.start_local.format_with(&LOCAL_START_PATTERN),
        "type": intervals_event_type(&activity.sport),
        "name": activity.name,
        "elapsed_time": activity.elapsed_seconds,
        "moving_time": activity.moving_seconds.unwrap_or(activity.elapsed_seconds),
        "external_id": activity.record_key(),
    });
    let figures = [
        ("distance", activity.distance_meters.map(|v| json!(v))),
        (
            "total_elevation_gain",
            activity.elevation_gain_meters.map(|v| json!(v)),
        ),
        (
            "average_heartrate",
            activity.average_heart_rate.map(|v| json!(v)),
        ),
        ("max_heartrate", activity.max_heart_rate.map(|v| json!(v))),
        (
            "icu_average_watts",
            activity.average_power.map(|v| json!(v)),
        ),
        (
            "icu_weighted_avg_watts",
            activity.normalized_power.map(|v| json!(v)),
        ),
        (
            "average_cadence",
            activity.average_cadence.map(|v| json!(v)),
        ),
        ("average_speed", activity.average_speed.map(|v| json!(v))),
        ("max_speed", activity.max_speed.map(|v| json!(v))),
        ("calories", activity.calories.map(|v| json!(v))),
        ("trainer", activity.trainer.map(|v| json!(v))),
        (
            "device_name",
            activity.device_name.as_ref().map(|v| json!(v)),
        ),
        ("paired_event_id", event_id.map(|v| json!(v))),
    ];
    for (key, value) in figures {
        if let Some(value) = value {
            body[key] = value;
        }
    }
    body
}

/// The fields of an activity the manual-activity create returns that a
/// record of a completed session or an import reads back.
#[derive(Debug, Deserialize)]
pub(crate) struct RecordedActivity {
    /// The activity's id (`i…`).
    pub id: String,
    /// The planned event intervals.icu paired it with, when it did.
    #[serde(default)]
    pub paired_event_id: Option<i64>,
    /// The key the create was given, which an import's answer is matched by.
    #[serde(default)]
    pub external_id: Option<String>,
}

/// An Intervals.icu event id as it appears in a URL path. Provider ids are the
/// integers the create call returned; anything else never came from this
/// provider and must not be interpolated into a path.
pub(crate) fn event_id_segment(provider_event_id: &str) -> AppResult<i64> {
    provider_event_id.trim().parse::<i64>().map_err(|_| {
        AppError::invalid_input(format!(
            "'{provider_event_id}' is not an intervals.icu event id"
        ))
    })
}

/// Minimal shape of the Intervals.icu calendar event create response — we
/// only need the generated event id to record against the ledger row.
#[derive(Debug, Deserialize)]
pub(crate) struct CreatedEvent {
    pub id: i64,
}

/// Shape of the `PUT /events/bulk-delete` response.
#[derive(Debug, Deserialize)]
pub(crate) struct DeleteEventsResponse {
    #[serde(rename = "eventsDeleted", default)]
    pub events_deleted: u64,
}

/// Calendar event row from Intervals.icu (`/api/v1/athlete/{id}/events`).
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct IntervalsIcuEvent {
    /// Event id.
    pub id: i64,
    /// Event date (`YYYY-MM-DD` for races, full ISO 8601 for sessions).
    pub start_date_local: String,
    /// The writer's own key for the event, when one was set (Dravr sets
    /// [`PlannedSession::external_id`] on every event it writes).
    #[serde(default)]
    pub external_id: Option<String>,
    /// When the event last changed, as Intervals.icu reports it.
    #[serde(default)]
    pub updated: Option<String>,
}

impl IntervalsIcuEvent {
    /// The identity-and-freshness view a reconcile needs.
    ///
    /// # Errors
    ///
    /// Returns an error when `start_date_local` does not begin with a civil
    /// date — an event the calendar cannot place on a day cannot be reconciled.
    pub(crate) fn calendar_event_ref(self) -> AppResult<CalendarEventRef> {
        let day = self.start_date_local.get(..10).unwrap_or_default();
        let date = CivilDate::parse_from_str(day, "%Y-%m-%d").map_err(|e| {
            AppError::external_service(
                "intervals_icu",
                format!(
                    "event {} has no civil date in '{}': {e}",
                    self.id, self.start_date_local
                ),
            )
        })?;
        Ok(CalendarEventRef {
            provider_event_id: self.id.to_string(),
            external_id: self.external_id,
            date,
            updated_at: self.updated.as_deref().and_then(parse_local_dt),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn powerwatts() -> ImportedActivity {
        ImportedActivity {
            source: "strava".to_owned(),
            source_activity_id: "16273849".to_owned(),
            start_local: CivilDate::from_ymd(2026, 12, 3)
                .and_then(|day| day.and_hms(18, 5, 0))
                .unwrap_or_default(),
            sport: SportType::VirtualRide,
            name: "PowerWatts".to_owned(),
            elapsed_seconds: 3_720,
            moving_seconds: Some(3_600),
            distance_meters: Some(31_400.0),
            elevation_gain_meters: None,
            average_heart_rate: Some(142),
            max_heart_rate: Some(171),
            average_power: Some(198),
            normalized_power: Some(214),
            average_cadence: Some(88),
            average_speed: Some(8.7),
            max_speed: None,
            calories: Some(720),
            trainer: Some(true),
            device_name: Some("Garmin Edge 840".to_owned()),
            planned_event_id: None,
        }
    }

    #[test]
    fn an_import_carries_the_recordings_figures_under_intervals_keys() {
        let body = imported_activity_body(&powerwatts(), Some(501));
        assert_eq!(
            body["start_date_local"], "2026-12-03T18:05:00",
            "bug: the start moved"
        );
        assert_eq!(
            body["type"], "VirtualRide",
            "bug: the sport went out as another type"
        );
        assert_eq!(body["name"], "PowerWatts", "bug: the title changed");
        assert_eq!(body["elapsed_time"], 3_720, "bug: the elapsed time changed");
        assert_eq!(body["moving_time"], 3_600, "bug: the moving time changed");
        assert_eq!(body["distance"], 31_400.0, "bug: the distance changed");
        assert_eq!(
            body["average_heartrate"], 142,
            "bug: the average heart rate changed"
        );
        assert_eq!(
            body["max_heartrate"], 171,
            "bug: the max heart rate changed"
        );
        assert_eq!(
            body["icu_average_watts"], 198,
            "average power goes under the key intervals reads"
        );
        assert_eq!(
            body["icu_weighted_avg_watts"], 214,
            "bug: normalized power did not go under the key intervals reads"
        );
        assert_eq!(body["average_cadence"], 88, "bug: the cadence changed");
        assert_eq!(body["calories"], 720, "bug: the calories changed");
        assert_eq!(body["trainer"], true, "bug: the trainer flag was lost");
        assert_eq!(
            body["device_name"], "Garmin Edge 840",
            "bug: a Garmin recording lost the device that keeps it under Garmin's terms"
        );
        assert_eq!(
            body["paired_event_id"], 501,
            "bug: the import named another session"
        );
        assert_eq!(
            body["external_id"], "dravr:import:strava:16273849",
            "bug: the key does not name the source and its recording"
        );
        for unmeasured in ["total_elevation_gain", "max_speed"] {
            assert!(
                body.get(unmeasured).is_none(),
                "bug: {unmeasured}, never measured, went out: {body}"
            );
        }
    }

    #[test]
    fn an_unpaired_import_with_no_moving_time_moves_for_all_of_it() {
        let mut ride = powerwatts();
        ride.moving_seconds = None;
        let body = imported_activity_body(&ride, None);
        assert_eq!(
            body["moving_time"], 3_720,
            "bug: no moving time read as none moving"
        );
        assert!(
            body.get("paired_event_id").is_none(),
            "bug: an unpaired import named an event"
        );
    }

    #[test]
    fn a_new_basis_goes_out_only_in_a_form_the_dsl_resolves() {
        let power = |label: &str| dsl_target(label, TargetFamily::Power);
        assert_eq!(power("90-95% HRmax").as_deref(), Some("90-95% HR"));
        assert_eq!(power("100-110% MAP").as_deref(), Some("100-110% MMP 5m"));
        assert_eq!(power("95% MMP 5m").as_deref(), Some("95% MMP 5m"));
        assert_eq!(power("120% MMP 30s").as_deref(), Some("120% MMP 30s"));
        for open in [
            "105% CP",
            "95-100% CS",
            "100% vVO2max",
            "70% HRR",
            "2.0 mmol/L",
        ] {
            assert_eq!(power(open), None, "{open} goes out untargeted");
        }
        assert_eq!(
            power("95-100% threshold HR").as_deref(),
            Some("95-100% LTHR"),
            "threshold heart rate keeps its own suffix"
        );
    }

    #[test]
    fn every_sport_dravr_writes_reads_back_as_itself() {
        for sport in [
            SportType::Ride,
            SportType::VirtualRide,
            SportType::EbikeRide,
            SportType::MountainBike,
            SportType::GravelRide,
            SportType::Run,
            SportType::VirtualRun,
            SportType::TrailRunning,
            SportType::Swim,
            SportType::Walk,
            SportType::Hike,
            SportType::Yoga,
            SportType::StrengthTraining,
            SportType::Rowing,
            SportType::CrossCountrySkiing,
            SportType::AlpineSkiing,
            SportType::Workout,
        ] {
            assert_eq!(
                sport_of_type(Some(intervals_event_type(&sport))),
                sport,
                "bug: {sport:?} written to intervals.icu reads back as another sport"
            );
        }
    }

    #[test]
    fn a_type_dravr_never_writes_reads_through_the_activity_vocabulary() {
        assert_eq!(
            sport_of_type(Some("Canoeing")),
            SportType::Canoeing,
            "bug: a type the shared vocabulary knows did not read through it"
        );
        assert_eq!(
            sport_of_type(Some("Velomobile")),
            SportType::Other("Velomobile".to_owned()),
            "bug: a type no table knows must stay its own label"
        );
        assert_eq!(
            sport_of_type(Some(" Ride ")),
            SportType::Ride,
            "bug: a padded type must read as its trimmed name"
        );
        assert_eq!(
            sport_of_type(None),
            SportType::Workout,
            "bug: an unstated type must read as a generic workout"
        );
        assert_eq!(
            sport_of_type(Some("")),
            SportType::Workout,
            "bug: an empty type must read as a generic workout"
        );
    }

    fn titled(kind: PlannedSessionKind, credit_dravr: bool) -> PlannedSession {
        PlannedSession {
            external_id: "dravr:rx:k".to_owned(),
            kind,
            date: CivilDate::from_ymd(2026, 12, 7).ok().unwrap_or_default(),
            sport: SportType::VirtualRide,
            name: "Endurance 1h + sprints".to_owned(),
            duration_seconds: Some(3600),
            notes: String::new(),
            steps: Vec::new(),
            credit_dravr,
        }
    }

    #[test]
    fn a_credited_workout_ends_its_name_with_dravr() {
        let body = event_body(&titled(PlannedSessionKind::Workout, true));
        assert_eq!(
            body["name"], "Endurance 1h + sprints · Dravr",
            "bug: a credited workout's name does not end with the credit"
        );
    }

    #[test]
    fn an_uncredited_workout_keeps_its_title_as_written() {
        let body = event_body(&titled(PlannedSessionKind::Workout, false));
        assert_eq!(
            body["name"], "Endurance 1h + sprints",
            "bug: an uncredited workout's name was changed"
        );
    }

    #[test]
    fn a_week_note_never_carries_the_credit() {
        let body = event_body(&titled(PlannedSessionKind::WeekNote, true));
        assert_eq!(
            body["name"], "Endurance 1h + sprints",
            "bug: a week note carries the credit"
        );
    }
}
