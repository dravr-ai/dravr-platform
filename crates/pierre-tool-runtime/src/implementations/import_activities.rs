// ABOUTME: import_activities — a coach or athlete imports the athlete's Strava recordings onto their calendar (intervals.icu) as new activities
// ABOUTME: Lists the recordings the calendar does not hold, then writes the confirmed ones with Strava's summary figures, paired with their session

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Importing Strava recordings onto the calendar
//!
//! An athlete whose recordings reach Strava but not their coaching calendar
//! shows nothing done there: a `CrossFit` class logged on a phone, a
//! `PowerWatts` ride that syncs only to Strava. `record_session_done` covers
//! a session the calendar planned, with what a person states. This tool
//! covers the rest (carnet#2104): it writes each Strava recording the
//! calendar does not hold as a new activity there.
//!
//! **It sends Strava's figures to the calendar.** Phil decided on 2026-12-14
//! that the import carries every summary figure Strava gave (start, sport,
//! title, elapsed and moving time, distance, climbing, heart rate, power,
//! cadence, speed, calories, the trainer flag), knowing Strava API Policy
//! §5.16 bars passing Strava data on to a third party. It lifts D3 of the
//! dravr-vault plan `2026-12-06 Cross-Source Session Completion` for this
//! write alone. What reaches the calendar still answers to Strava's terms on
//! the way back: the copy's key names Strava, so the calendar's read gives it
//! Strava as its source, and the first-party transport and AI-consent gates
//! hold over it as over the original.
//!
//! - **Two calls, the coach confirming between.** A call naming no
//!   `activity_ids` lists what it would import and writes nothing. The call
//!   naming the confirmed ids writes them, all in one request.
//! - **Only what the calendar does not hold.** A recording that
//!   `merge_duplicates` reads as the same session as one of the calendar's
//!   activities is left out: the calendar's own copy, an earlier import of
//!   it, or Dravr's record of the session it did. Two Strava rows of one
//!   session are listed once.
//! - **Paired with its session.** A recording completes the calendar's
//!   unpaired planned session of its sport that day, the first in time when
//!   several do. A day on which the calendar holds an unpaired recording of
//!   that sport pairs nothing: that session is the calendar's to pair. The
//!   sessions Dravr pushed itself are not in the calendar's planned read, so
//!   an import never pairs one.
//! - **Through the gates in force, and only on Dravr's own surfaces.** The
//!   tool is first-party only, and the recordings are read through the gates
//!   every read of the call runs under: an athlete who keeps Strava from AI
//!   has nothing to import.
//! - The same recording imported again updates the activity it wrote.
//! - **A Garmin watch's recording keeps Garmin's terms.** The import carries
//!   the device that recorded it, so the copy read back answers to Garmin's
//!   AI consent and attribution as the Strava row does (carnet#1953,
//!   carnet#521).
//!
//! What the selection cannot see, and so leaves to the coach:
//!
//! - A calendar copy a gate holds back (a Garmin recording whose AI consent
//!   the athlete withheld) is missing from the calendar read, so a Strava
//!   row of it naming no device is listed, as `record_session_done` would
//!   record it.
//! - The import starts at the wall clock the recording started at, while
//!   intervals.icu places that clock in the athlete's own timezone there. A
//!   recording made away from home reads back hours off, so Dravr may count
//!   it beside the Strava original.
//! - A pairing intervals.icu refuses after the create fails the call with
//!   the activities written; a second call lists them no more. The create
//!   pairs on its own (verified 2026-12-06).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use dravr_barrage::Stream;
use dravr_tronc::dates::{civil_clock, CivilDate, CivilDateTime, Timestamp, Zone};
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::constants::oauth_providers::STRAVA;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Activity, ImportedActivity, PlannedWorkout, SportType};
use pierre_core::untrusted::{self, ACTIVITY_NAME_MAX_CHARS};
use pierre_mcp_schema::PropertySchema;
use pierre_memory::training_plans::parse_plan_date;
use pierre_providers::backend_resolver;
use pierre_providers::core::ActivityQueryParams;
use pierre_providers::deduplication::{self, DedupConfig};
use pierre_services::athlete_clock;
use pierre_services::missed_sessions;
use serde::Serialize;
use serde_json::Value;

use super::calendar::{provider_arg, provider_property};
use super::coach_scope::{
    athlete_property, refusal, resolve_calendar_scope, under_athlete_consents,
};
use crate::annotations::{annotations, Effect, Reach};
use crate::context::ToolExecutionContext;
use crate::conversions::{
    answers_with, object_schema, ok_typed, tool_definition, tool_result_to_response,
};
use crate::runtime::ToolRuntime;
use crate::session_days;
use crate::tool_data::{ToolData, WriteKind};

/// The tool's name, as the registry and its replies carry it.
const TOOL: &str = "import_activities";

/// The most days one call reads: two months.
const MAX_SPAN_DAYS: i64 = 62;

/// The most recordings one call imports.
const MAX_IMPORT: usize = 50;

/// The most of the athlete's recordings one call reads from Dravr's store:
/// two months of several sources a day.
const RECORDING_LIMIT: i64 = 1_000;

/// The most activities one call reads from the calendar.
const CALENDAR_ACTIVITY_LIMIT: usize = 500;

/// What `import_activities` answers.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ImportActivitiesResult {
    /// The calendar the recordings go to (`intervals_icu`).
    pub provider: String,
    /// The first day read, YYYY-MM-DD.
    pub from: String,
    /// The last day read, YYYY-MM-DD.
    pub to: String,
    /// Recordings were written. `false` when the call named none, so it only
    /// listed them, or none it named could be imported.
    pub imported: bool,
    /// The Strava recordings the calendar does not hold, oldest first; once
    /// imported, the ones written.
    pub activities: Vec<ImportableActivity>,
    /// Ids the call named that are not among them: on the calendar already,
    /// not Strava's, or outside the days read.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_importable: Vec<String>,
    /// Every Strava recording of those days was read: no gate held one back
    /// and the read did not stop at its limit.
    pub complete: bool,
}

/// One Strava recording the calendar does not hold.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ImportableActivity {
    /// Strava's id for the recording: what `activity_ids` names.
    pub activity_id: String,
    /// The day it was recorded, YYYY-MM-DD.
    pub date: String,
    /// When it started, HH:MM on the clock where it was recorded.
    pub start_time: String,
    /// Its sport.
    pub sport: SportType,
    /// Its title.
    pub name: String,
    /// How long it moved, in minutes.
    pub duration_minutes: u64,
    /// How far it went, in kilometres, when measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distance_km: Option<f64>,
    /// The calendar's planned session it completes, when one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairs_with: Option<String>,
    /// The calendar's id for the activity written, once imported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calendar_activity_id: Option<String>,
}

/// What a call asks for.
struct Asked {
    /// The first day to read.
    first: CivilDate,
    /// The last day to read; the athlete's today when the call names none.
    last: Option<CivilDate>,
    /// The recordings to write; `None` lists them instead.
    activity_ids: Option<Vec<String>>,
}

/// A Strava recording the calendar does not hold, as the selection found it.
struct Importable<'rows> {
    /// Strava's row.
    recording: &'rows Activity,
    /// When it started, on the clock where it was recorded.
    start_local: CivilDateTime,
    /// The calendar's planned session it completes, when one.
    pairs_with: Option<String>,
}

/// `import_activities`.
#[derive(Debug)]
pub struct ImportActivitiesTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for ImportActivitiesTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "from".to_owned(),
            text_property("First day to read, YYYY-MM-DD."),
        );
        properties.insert(
            "to".to_owned(),
            text_property("Last day to read, YYYY-MM-DD; today when omitted."),
        );
        properties.insert(
            "activity_ids".to_owned(),
            PropertySchema {
                property_type: "array".to_owned(),
                description: Some(
                    "The listed activity_id of each recording to import, once the coach \
                     confirmed; omit to list them."
                        .to_owned(),
                ),
                items: Some(Box::new(PropertySchema {
                    property_type: "string".to_owned(),
                    ..Default::default()
                })),
                min_items: Some(1),
                max_items: u64::try_from(MAX_IMPORT).ok(),
                ..Default::default()
            },
        );
        properties.insert("provider".to_owned(), provider_property());
        properties.insert("athlete".to_owned(), athlete_property());
        let schema = object_schema(properties, Some(vec!["from".to_owned()]));
        answers_with::<ImportActivitiesResult>(tool_definition(
            "import_activities",
            "Import the athlete's Strava recordings the calendar lacks as new activities with \
             Strava's figures, each paired with its planned session that day. Without \
             activity_ids it lists them and writes nothing.",
            schema,
            annotations(
                "Import activities",
                Effect::IdempotentWrite,
                Reach::AthleteAccount,
            ),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::REQUIRES_PROVIDER
            | ToolCapabilities::WRITES_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result = async move {
            context.require_tenant()?;
            let asked = asked(&args)?;
            let mut scope = match resolve_calendar_scope(&context, &args, None, TOOL).await? {
                Ok(scope) => scope,
                Err(refused) => return Ok(refused),
            };
            // What the call reads of a coached athlete runs under the
            // athlete's AI consents, never the coach's (carnet#1387).
            let athlete_consents = scope.athlete_consents(context.resources.repos()).await;
            under_athlete_consents(athlete_consents, async {
                let today =
                    athlete_clock::athlete_today(context.resources.repos(), scope.user_id).await;
                if asked.first > today {
                    return Ok(refusal(
                        "window_in_future",
                        &format!(
                            "{} is still ahead: only what was already recorded is imported.",
                            asked.first
                        ),
                    ));
                }
                let window = window(&asked, today)?;
                let backend = match scope.target(&context, provider_arg(&args)).await? {
                    Ok(chosen) => chosen.backend,
                    Err(ask) => return Ok(ask),
                };
                let provider = match scope.calendar_writer(&context, &backend).await? {
                    Ok(provider) => provider,
                    Err(refused) => return Ok(refused),
                };
                let zone =
                    athlete_clock::athlete_zone(context.resources.repos(), scope.user_id).await;
                let (recordings, complete) = session_days::read_recordings(
                    &context.resources,
                    (scope.user_id, scope.tenant),
                    window,
                    RECORDING_LIMIT,
                )
                .await?;
                let strava: Vec<Activity> = recordings
                    .into_iter()
                    .filter(|row| backend_resolver::user_facing_name(row.provider()) == STRAVA)
                    .collect();
                let held = provider
                    .get_activities_with_params(&calendar_query(window)?)
                    .await;
                let held = scope.reacting(&context, provider.as_ref(), held).await?;
                let complete = complete && held.len() < CALENDAR_ACTIVITY_LIMIT;
                let calendar = provider.read_planned_calendar(window.0, window.1).await;
                let calendar = scope
                    .reacting(&context, provider.as_ref(), calendar)
                    .await?;
                let found = importable(&strava, &held, &calendar.planned, &zone, window);
                let Some(ids) = asked.activity_ids else {
                    let listed: Vec<&Importable<'_>> = found.iter().collect();
                    return ok_typed(
                        TOOL,
                        answer(&backend, window, false, &listed, &[], Vec::new(), complete),
                    );
                };
                let chosen: Vec<&Importable<'_>> = found
                    .iter()
                    .filter(|entry| ids.iter().any(|id| id == entry.recording.id()))
                    .collect();
                let not_importable: Vec<String> = ids
                    .iter()
                    .filter(|id| !chosen.iter().any(|entry| entry.recording.id() == *id))
                    .cloned()
                    .collect();
                let batch: Vec<ImportedActivity> = chosen
                    .iter()
                    .map(|entry| {
                        ImportedActivity::of_recording(
                            STRAVA,
                            entry.recording,
                            entry.start_local,
                            entry.pairs_with.clone(),
                        )
                    })
                    .collect();
                let written = provider.import_activities(&batch).await;
                let written = scope.reacting(&context, provider.as_ref(), written).await?;
                scope.record_coach_write(TOOL, written.len());
                ok_typed(
                    TOOL,
                    answer(
                        &backend,
                        window,
                        !written.is_empty(),
                        &chosen,
                        &written,
                        not_importable,
                        complete,
                    ),
                )
            })
            .await
        }
        .await;
        tool_result_to_response(result)
    }
}

/// The days a call reads: from its first day to its last, the athlete's
/// today when it names none or a later one.
///
/// # Errors
///
/// Returns an invalid-input error for a last day before the first, or more
/// days than one call reads.
fn window(asked: &Asked, today: CivilDate) -> AppResult<(CivilDate, CivilDate)> {
    let last = asked.last.map_or(today, |last| last.min(today));
    if last < asked.first {
        return Err(AppError::invalid_input(format!(
            "from ({}) must be on or before to ({last})",
            asked.first
        )));
    }
    if last.days_since(asked.first) >= MAX_SPAN_DAYS {
        return Err(AppError::invalid_input(format!(
            "a call reads at most {MAX_SPAN_DAYS} days: split {} to {last}",
            asked.first
        )));
    }
    Ok((asked.first, last))
}

/// The calendar's activities query over `window` wherever the athlete lives
/// ([`session_days::utc_window`]).
///
/// # Errors
///
/// Returns an internal error for a day with no midnight in UTC.
fn calendar_query(window: (CivilDate, CivilDate)) -> AppResult<ActivityQueryParams> {
    let (after, before) = session_days::utc_window(window)?;
    Ok(ActivityQueryParams {
        limit: Some(CALENDAR_ACTIVITY_LIMIT),
        offset: None,
        before: Some(before.epoch_seconds()),
        after: Some(after.epoch_seconds()),
    })
}

/// The Strava recordings of `strava` started within `(first, last)` that the
/// calendar's activities `held` do not hold, oldest first, each paired with
/// the planned session of `planned` it completes.
///
/// `merge_duplicates` decides what the calendar holds: a recording that
/// merges with one of the calendar's activities is the calendar's already.
/// Strava's own rows are told apart by their id alone, so each piece of a
/// session Strava split is imported. A Strava copy the calendar holds as a
/// stub (one intervals.icu synced from Strava and serves with no duration,
/// which no merge can place) holds every recording of its sport that day.
fn importable<'rows>(
    strava: &'rows [Activity],
    held: &[Activity],
    planned: &[PlannedWorkout],
    zone: &Zone,
    (first, last): (CivilDate, CivilDate),
) -> Vec<Importable<'rows>> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut own: Vec<(&Activity, CivilDateTime)> = strava
        .iter()
        .filter(|row| seen.insert(row.id()))
        .map(|row| (row, wall_clock(row, zone)))
        .filter(|(_, start)| (first..=last).contains(&start.date()))
        .collect();
    own.sort_by_key(|(row, _)| row.start_date());

    let on_calendar: HashSet<&str> = held.iter().map(Activity::id).collect();
    let mut rows: Vec<Activity> = own.iter().map(|(row, _)| (*row).clone()).collect();
    rows.extend(held.iter().cloned());
    let (_, report) = deduplication::merge_duplicates(rows, &DedupConfig::from_env());
    let mut group_of: HashMap<&str, usize> = HashMap::new();
    let mut held_groups: HashSet<usize> = HashSet::new();
    let numbered_groups = report.groups.iter().enumerate();
    for (index, group) in numbered_groups {
        for id in &group.fragment_ids {
            group_of.insert(id.as_str(), index);
            if on_calendar.contains(id.as_str()) {
                held_groups.insert(index);
            }
        }
    }

    let paired: HashSet<&str> = planned
        .iter()
        .filter_map(PlannedWorkout::completed_activity_id)
        .collect();
    let unpaired_on_calendar: Vec<(CivilDate, &SportType)> = held
        .iter()
        .filter(|row| !paired.contains(row.id()))
        .map(|row| {
            (
                civil_clock::local_date(row.start_date(), zone),
                row.sport_type(),
            )
        })
        .collect();

    let stubs: Vec<(CivilDate, &SportType)> = held
        .iter()
        .filter(|row| row.source() == Some(STRAVA) && row.duration_seconds() == 0)
        .map(|row| {
            (
                civil_clock::local_date(row.start_date(), zone),
                row.sport_type(),
            )
        })
        .collect();

    let mut taken_sessions: HashSet<&str> = HashSet::new();
    let mut found = Vec::new();
    for (recording, start_local) in own {
        if group_of
            .get(recording.id())
            .is_some_and(|group| held_groups.contains(group))
        {
            continue;
        }
        let day = start_local.date();
        let sport = recording.sport_type();
        if stubs
            .iter()
            .any(|(date, theirs)| *date == day && missed_sessions::same_sport(theirs, sport))
        {
            continue;
        }
        let calendars_to_pair = unpaired_on_calendar
            .iter()
            .any(|(date, theirs)| *date == day && missed_sessions::same_sport(theirs, sport));
        let session: Option<&PlannedWorkout> = (!calendars_to_pair)
            .then(|| {
                planned.iter().find(|workout| {
                    workout.completed_activity_id().is_none()
                        && workout.date() == day
                        && missed_sessions::same_sport(workout.sport_type(), sport)
                        && !taken_sessions.contains(workout.provider_workout_id())
                })
            })
            .flatten();
        if let Some(session) = session {
            taken_sessions.insert(session.provider_workout_id());
        }
        found.push(Importable {
            recording,
            start_local,
            pairs_with: session.map(|workout| workout.provider_workout_id().to_owned()),
        });
    }
    found
}

/// When `recording` started, on the clock where it was recorded: its own
/// UTC offset when the source gave one, the athlete's zone otherwise. A
/// date-only row starts at midnight of its day.
fn wall_clock(recording: &Activity, zone: &Zone) -> CivilDateTime {
    let start = recording.start_date();
    if civil_clock::is_date_only(start) {
        return start.utc_date().at_midnight();
    }
    recording
        .utc_offset_seconds()
        .and_then(|offset| {
            Timestamp::from_epoch_seconds(start.epoch_seconds() + i64::from(offset)).ok()
        })
        .map_or_else(|| zone.civil_at(start), Timestamp::utc_datetime)
}

/// The reply: `entries` on `backend` over `window`, each with the calendar's
/// id for it from `written` when they were.
fn answer(
    backend: &str,
    window: (CivilDate, CivilDate),
    imported: bool,
    entries: &[&Importable<'_>],
    written: &[String],
    not_importable: Vec<String>,
    complete: bool,
) -> ImportActivitiesResult {
    let activities: Vec<ImportableActivity> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let recording = entry.recording;
            let time = entry.start_local.time();
            let moving = recording
                .moving_time_seconds()
                .unwrap_or_else(|| recording.duration_seconds());
            ImportableActivity {
                activity_id: recording.id().to_owned(),
                date: entry.start_local.date().to_string(),
                start_time: format!("{:02}:{:02}", time.hour(), time.minute()),
                sport: recording.sport_type().clone(),
                name: untrusted::display_line(recording.name(), ACTIVITY_NAME_MAX_CHARS),
                duration_minutes: moving.div_ceil(60),
                distance_km: recording
                    .distance_meters()
                    .filter(|meters| *meters > 0.0)
                    .map(|meters| (meters / 100.0).round() / 10.0),
                pairs_with: entry.pairs_with.clone(),
                calendar_activity_id: written.get(index).cloned(),
            }
        })
        .collect();
    ImportActivitiesResult {
        provider: backend_resolver::user_facing_name(backend).to_owned(),
        from: window.0.to_string(),
        to: window.1.to_string(),
        imported,
        activities,
        not_importable,
        complete,
    }
}

/// A string property described by `description`.
fn text_property(description: &str) -> PropertySchema {
    PropertySchema {
        property_type: "string".to_owned(),
        description: Some(description.to_owned()),
        ..Default::default()
    }
}

/// A day argument `name`, when the call gives one.
///
/// # Errors
///
/// Returns an invalid-input error for a value that is not YYYY-MM-DD.
fn day(args: &Value, name: &str) -> AppResult<Option<CivilDate>> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let raw = value.as_str().map_or_default(str::trim);
            parse_plan_date(raw).map(Some).ok_or_else(|| {
                AppError::invalid_input(format!("{name} must be YYYY-MM-DD, got {value}"))
            })
        }
    }
}

/// What the call's arguments ask, each checked.
///
/// # Errors
///
/// Returns an invalid-input error for a missing or malformed day, or ids
/// that are not one to [`MAX_IMPORT`] non-empty strings.
fn asked(args: &Value) -> AppResult<Asked> {
    let first = day(args, "from")?
        .ok_or_else(|| AppError::invalid_input("from is required, YYYY-MM-DD"))?;
    let last = day(args, "to")?;
    let activity_ids = match args.get("activity_ids") {
        None | Some(Value::Null) => None,
        Some(Value::Array(values)) => {
            let mut ids: Vec<String> = Vec::with_capacity(values.len().min(MAX_IMPORT + 1));
            for value in values {
                // One id past the cap already fails the call: the rest of a
                // long list is never compared, id by id, against the others.
                if ids.len() > MAX_IMPORT {
                    break;
                }
                let id = value
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| {
                        AppError::invalid_input(format!(
                            "activity_ids must hold activity ids as text, got {value}"
                        ))
                    })?;
                if !ids.iter().any(|seen| seen == id) {
                    ids.push(id.to_owned());
                }
            }
            if !(1..=MAX_IMPORT).contains(&ids.len()) {
                return Err(AppError::invalid_input(format!(
                    "activity_ids must name 1 to {MAX_IMPORT} recordings"
                )));
            }
            Some(ids)
        }
        Some(other) => {
            return Err(AppError::invalid_input(format!(
                "activity_ids must be a list of activity ids, got {other}"
            )))
        }
    };
    Ok(Asked {
        first,
        last,
        activity_ids,
    })
}

// An import writes structured figures the server read from the athlete's own
// Strava rows, never text the model wrote; the same recording's next import
// replaces it, so it charges no destructive budget. Its reply quotes each
// recording's title, which the athlete typed. Strava's data stays on Dravr's
// own surfaces: the tool is withheld from outside clients.
crate::declare_security!(
    ImportActivitiesTool => empty ; first_party_only,
    reads: ToolData::own(&[Stream::Workout])
        .with_athlete_text()
        .writes(WriteKind::Structured),
);

#[cfg(test)]
mod tests {
    use pierre_core::models::{ActivityBuilder, PlannedWorkoutBuilder};
    use serde_json::json;

    use super::*;

    fn day_of(d: u32) -> CivilDate {
        CivilDate::from_ymd(2026, 12, d).expect("a real day")
    }

    fn at(d: u32, hour: u32) -> Timestamp {
        day_of(d)
            .and_hms(hour, 0, 0)
            .expect("a real time")
            .and_utc()
            .expect("in UTC")
    }

    fn recording(id: &str, provider: &str, sport: SportType, d: u32, hour: u32) -> Activity {
        ActivityBuilder::new(
            id.to_owned(),
            format!("{sport:?} {id}"),
            sport,
            at(d, hour),
            3_600,
            provider.to_owned(),
        )
        .build()
    }

    fn session(id: &str, d: u32, sport: SportType) -> PlannedWorkout {
        PlannedWorkoutBuilder::new("intervals_icu", id, day_of(d), sport, "Session").build()
    }

    fn ids<'a>(found: &'a [Importable<'_>]) -> Vec<&'a str> {
        found.iter().map(|entry| entry.recording.id()).collect()
    }

    fn window_of(first: u32, last: u32) -> (CivilDate, CivilDate) {
        (day_of(first), day_of(last))
    }

    #[test]
    fn a_recording_the_calendar_holds_is_never_listed() {
        let strava = vec![
            recording("s1", "strava", SportType::Crossfit, 1, 17),
            recording("s2", "strava", SportType::VirtualRide, 3, 18),
        ];
        let held = vec![recording(
            "i9",
            "intervals_icu",
            SportType::VirtualRide,
            3,
            18,
        )];
        let found = importable(&strava, &held, &[], &Zone::utc(), window_of(1, 10));
        assert_eq!(
            ids(&found),
            ["s1"],
            "bug: the ride the calendar already holds was offered a second time"
        );
    }

    #[test]
    fn both_backends_rows_of_one_recording_are_listed_once_and_outside_days_never() {
        let strava = vec![
            recording("s1", "strava", SportType::Crossfit, 1, 17),
            recording("s1", "sciotte", SportType::Crossfit, 1, 17),
            recording("s0", "strava", SportType::Run, 30, 7),
        ];
        let found = importable(&strava, &[], &[], &Zone::utc(), window_of(1, 10));
        assert_eq!(
            ids(&found),
            ["s1"],
            "bug: one class was listed twice, or a day outside read"
        );
    }

    #[test]
    fn each_piece_of_a_session_strava_split_is_imported() {
        // A ride saved in two pieces, the second starting as the first
        // ends: one session to the merge, two recordings to import.
        let strava = vec![
            recording("s1", "strava", SportType::Ride, 2, 9),
            recording("s2", "strava", SportType::Ride, 2, 10),
        ];
        let found = importable(&strava, &[], &[], &Zone::utc(), window_of(1, 10));
        assert_eq!(
            ids(&found),
            ["s1", "s2"],
            "bug: the second piece of a split ride was never offered"
        );
    }

    #[test]
    fn a_strava_stub_the_calendar_holds_keeps_that_days_recordings_of_its_sport() {
        // intervals.icu serves what it synced from Strava as a stub with no
        // duration: no merge places it, so its day and sport hold.
        let stub = ActivityBuilder::new(
            "i55".to_owned(),
            "Strava activity".to_owned(),
            SportType::Crossfit,
            at(1, 0),
            0,
            "intervals_icu".to_owned(),
        )
        .source(STRAVA)
        .build();
        let strava = vec![
            recording("s1", "strava", SportType::Crossfit, 1, 17),
            recording("s2", "strava", SportType::Ride, 1, 7),
        ];
        let found = importable(&strava, &[stub], &[], &Zone::utc(), window_of(1, 10));
        assert_eq!(
            ids(&found),
            ["s2"],
            "bug: a class the calendar holds as Strava's stub was offered a second time"
        );
    }

    #[test]
    fn a_recording_pairs_with_the_unpaired_session_of_its_sport_that_day() {
        let strava = vec![
            recording("s1", "strava", SportType::Crossfit, 1, 17),
            recording("s2", "strava", SportType::VirtualRide, 3, 18),
            recording("s3", "strava", SportType::Crossfit, 3, 7),
        ];
        let planned = vec![
            session("501", 1, SportType::Crossfit),
            session("502", 3, SportType::Ride),
            session("503", 4, SportType::Crossfit),
        ];
        let found = importable(&strava, &[], &planned, &Zone::utc(), window_of(1, 10));
        let pairs: Vec<(&str, Option<&str>)> = found
            .iter()
            .map(|entry| (entry.recording.id(), entry.pairs_with.as_deref()))
            .collect();
        assert_eq!(
            pairs,
            [("s1", Some("501")), ("s3", None), ("s2", Some("502"))],
            "bug: a recording paired with another day's session or another sport's"
        );
    }

    #[test]
    fn a_session_the_calendar_holds_a_recording_for_is_left_to_the_calendar() {
        let strava = vec![recording("s1", "strava", SportType::Ride, 2, 7)];
        let held = vec![recording("i9", "intervals_icu", SportType::Ride, 2, 18)];
        let planned = vec![session("501", 2, SportType::Ride)];
        let found = importable(&strava, &held, &planned, &Zone::utc(), window_of(1, 10));
        assert_eq!(ids(&found), ["s1"], "the morning ride is its own session");
        assert_eq!(
            found[0].pairs_with, None,
            "bug: the import took the session the calendar's own ride is there to complete"
        );
    }

    #[test]
    fn a_recording_starts_on_the_clock_it_was_recorded_on() {
        let start = at(3, 23);
        let ride = ActivityBuilder::new(
            "s1".to_owned(),
            "Late ride".to_owned(),
            SportType::Ride,
            start,
            3_600,
            "strava".to_owned(),
        )
        .utc_offset_seconds(-5 * 3_600)
        .build();
        assert_eq!(
            wall_clock(&ride, &Zone::utc()),
            day_of(3).and_hms(18, 0, 0).expect("a real time"),
            "bug: the recording's own offset was not applied"
        );
    }

    #[test]
    fn a_call_reads_two_months_at_most_and_never_past_today() {
        let asked = |first: u32, last: Option<CivilDate>| Asked {
            first: day_of(first),
            last,
            activity_ids: None,
        };
        assert_eq!(
            window(&asked(1, None), day_of(10)).expect("a window"),
            window_of(1, 10),
            "bug: a call naming no last day did not read through the athlete's today"
        );
        assert_eq!(
            window(&asked(1, Some(day_of(31))), day_of(10)).expect("a window"),
            window_of(1, 10),
            "bug: a window ran past the athlete's today"
        );
        let long = Asked {
            first: CivilDate::from_ymd(2026, 9, 1).expect("a real day"),
            last: None,
            activity_ids: None,
        };
        assert!(
            window(&long, day_of(10)).is_err(),
            "bug: a quarter read in one call"
        );
        assert!(
            window(&asked(9, Some(day_of(2))), day_of(10)).is_err(),
            "bug: a window ending before it starts was read"
        );
    }

    #[test]
    fn ids_are_read_trimmed_once_each_and_never_empty() {
        let read = asked(&json!({
            "from": "2026-12-01",
            "activity_ids": [" 16273849 ", "16273849", "16273850"]
        }))
        .expect("read");
        assert_eq!(
            read.activity_ids.as_deref(),
            Some(&["16273849".to_owned(), "16273850".to_owned()][..]),
            "bug: an id was kept untrimmed or twice"
        );
        for bad in [
            json!({ "from": "2026-12-01", "activity_ids": [] }),
            json!({ "from": "2026-12-01", "activity_ids": [""] }),
            json!({ "from": "2026-12-01", "activity_ids": [42] }),
            json!({ "from": "2026-12-01", "activity_ids": "16273849" }),
            json!({ "to": "2026-12-10" }),
            json!({ "from": "1 December" }),
        ] {
            assert!(asked(&bad).is_err(), "bug: {bad} was read");
        }
    }

    #[test]
    fn a_call_names_at_most_the_cap_of_distinct_ids() {
        let distinct = |count: usize| -> Value {
            let ids: Vec<String> = (0..count).map(|n| format!("1627{n:04}")).collect();
            json!({ "from": "2026-12-01", "activity_ids": ids })
        };
        let at_cap = asked(&distinct(MAX_IMPORT)).expect("the cap is allowed");
        assert_eq!(
            at_cap.activity_ids.map(|ids| ids.len()),
            Some(MAX_IMPORT),
            "bug: a call naming exactly the cap lost an id"
        );
        assert!(
            asked(&distinct(MAX_IMPORT + 1)).is_err(),
            "bug: a call naming one id past the cap was read"
        );
        let one_id_many_times: Vec<&str> = (0..MAX_IMPORT * 3).map(|_| "16273849").collect();
        let repeated = asked(&json!({
            "from": "2026-12-01",
            "activity_ids": one_id_many_times,
        }))
        .expect("one id, named many times");
        assert_eq!(
            repeated.activity_ids.map(|ids| ids.len()),
            Some(1),
            "bug: one id named many times counted against the cap"
        );
    }
}
