// ABOUTME: record_session_done — a coach or athlete records a planned calendar session as done, with what a person stated
// ABOUTME: One manual activity paired with the session on the calendar (intervals.icu); never a figure read from another provider

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Recording a planned session as done
//!
//! An athlete's planned session stays unpaired on their coaching calendar
//! when what they did never reaches it: `CrossFit` with no device, a class, a
//! ride that syncs only to Strava (carnet#2013). This tool writes one manual
//! activity on that calendar, paired with the session, so the calendar shows
//! it done.
//!
//! The activity carries only what a person stated (Phil, 2026-12-06): the
//! session's day, sport and title, how long it lasted (the planned duration
//! when nobody said), how hard, and what was done. A figure read from another
//! provider never goes into it: Strava API Policy §5.16 bars passing Strava
//! data on to a third party, and the calendar is one.
//!
//! A session another source shows done reaches the agent through
//! `get_planned_workouts`' `done_elsewhere` ([`crate::done_elsewhere`],
//! carnet#2069), so it can offer the list and record each once the coach
//! confirms. That is only the "done that day" signal: the record still
//! carries no figure from the source that recorded it. A session Strava
//! recorded can instead be imported with Strava's figures
//! (`import_activities`, carnet#2104), which pairs the recording with it.
//!
//! The target is checked on the calendar before anything is written: a
//! session planned on that day under that id, not already paired, not in the
//! future, and no activity of its sport on its day that the calendar left
//! unpaired, which would be the session itself and a record a second copy of
//! it (carnet#2069). The same session recorded again updates the activity it
//! wrote.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_barrage::Stream;
use dravr_tronc::dates::{civil_clock, CivilDate, Zone};
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Activity, CalendarKey, CompletedSession, SportType};
use pierre_core::untrusted::{self, ACTIVITY_NAME_MAX_CHARS};
use pierre_mcp_schema::PropertySchema;
use pierre_memory::training_plans::parse_plan_date;
use pierre_providers::core::ActivityQueryParams;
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
const TOOL: &str = "record_session_done";

/// The longest session a record takes, in minutes: a day.
const MAX_DURATION_MINUTES: u32 = 24 * 60;

/// The longest note a record carries, in characters.
const MAX_NOTES_CHARS: usize = 4_000;

/// The most activities the calendar is asked for around the session's day:
/// several days of several sessions.
const DAY_ACTIVITY_LIMIT: usize = 50;

/// What `record_session_done` answers.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct RecordSessionDoneResult {
    /// The calendar the session is on (`intervals_icu`).
    pub provider: String,
    /// The planned session recorded as done.
    pub event_id: String,
    /// The activity the calendar now pairs with it.
    pub activity_id: String,
    /// The session's day, as YYYY-MM-DD.
    pub date: String,
    /// The session's title.
    pub title: String,
    /// How long the record says it lasted, in minutes.
    pub duration_minutes: u64,
    /// The duration came from the plan, since nobody stated one.
    pub duration_from_plan: bool,
    /// The perceived exertion recorded, when one was stated.
    pub rpe: Option<u8>,
    /// Notes went into the activity's description.
    pub notes_recorded: bool,
}

/// What a call states about the session.
struct Stated {
    event_id: String,
    date: CivilDate,
    duration_minutes: Option<u32>,
    rpe: Option<u8>,
    notes: Option<String>,
}

/// `record_session_done`.
#[derive(Debug)]
pub struct RecordSessionDoneTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for RecordSessionDoneTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "event_id".to_owned(),
            text_property("provider_workout_id of the planned session, from get_planned_workouts."),
        );
        properties.insert(
            "date".to_owned(),
            text_property("The session's planned date, YYYY-MM-DD."),
        );
        properties.insert(
            "duration_minutes".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some(
                    "How long it lasted, as stated; the planned duration when omitted.".to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "rpe".to_owned(),
            PropertySchema {
                property_type: "integer".to_owned(),
                description: Some("Perceived exertion 1-10, as stated.".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "notes".to_owned(),
            text_property("What was done, as the coach or athlete stated it."),
        );
        properties.insert("provider".to_owned(), provider_property());
        properties.insert("athlete".to_owned(), athlete_property());
        let schema = object_schema(
            properties,
            Some(vec!["event_id".to_owned(), "date".to_owned()]),
        );
        answers_with::<RecordSessionDoneResult>(tool_definition(
            "record_session_done",
            "Record a past planned session as done on the athlete's calendar when nothing there \
             paired it: a manual activity holding only what a person stated, with no figures \
             taken from another app, and the planned duration when none is stated. The sessions \
             another source shows done are listed in get_planned_workouts' done_elsewhere.",
            schema,
            annotations(
                "Record session as done",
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
            let stated = stated(&args)?;
            let mut scope = match resolve_calendar_scope(&context, &args, None, TOOL).await? {
                Ok(scope) => scope,
                Err(refused) => return Ok(refused),
            };
            // What the call reads of a coached athlete's calendar runs under
            // the athlete's AI consents, never the coach's (carnet#1387).
            let athlete_consents = scope.athlete_consents(context.resources.repos()).await;
            under_athlete_consents(athlete_consents, async {
                let today =
                    athlete_clock::athlete_today(context.resources.repos(), scope.user_id).await;
                if stated.date > today {
                    return Ok(refusal(
                        "session_in_future",
                        &format!(
                            "{} is still ahead: a session is recorded as done once its day has \
                             come.",
                            stated.date
                        ),
                    ));
                }
                let backend = match scope.target(&context, provider_arg(&args)).await? {
                    Ok(chosen) => chosen.backend,
                    Err(ask) => return Ok(ask),
                };
                let provider = match scope.calendar_writer(&context, &backend).await? {
                    Ok(provider) => provider,
                    Err(refused) => return Ok(refused),
                };
                let calendar = provider
                    .read_planned_calendar(stated.date, stated.date)
                    .await;
                let calendar = scope
                    .reacting(&context, provider.as_ref(), calendar)
                    .await?;
                let Some(planned) = calendar
                    .planned
                    .iter()
                    .find(|workout| workout.provider_workout_id() == stated.event_id)
                else {
                    return Ok(refusal(
                        "session_not_found",
                        &format!(
                            "No session planned on {} has the id {} on this calendar: read the \
                             day with get_planned_workouts and use its provider_workout_id.",
                            stated.date, stated.event_id
                        ),
                    ));
                };
                // The title whoever planned the session typed, as the model
                // reads it: flattened, defanged and capped, as the planned
                // read serves it. The activity itself carries it unchanged.
                let title = untrusted::display_line(planned.title(), ACTIVITY_NAME_MAX_CHARS);
                if planned.completed_activity_id().is_some() {
                    return Ok(refusal(
                        "session_already_done",
                        &format!(
                            "\u{ab} {title} \u{bb} on {} is already paired with an activity: it \
                             is done on the calendar.",
                            stated.date
                        ),
                    ));
                }
                // An activity of its sport the calendar holds on its day and
                // left unpaired is the session itself: a record would put a
                // second one beside it. One the calendar paired with another
                // session that day is that session's.
                let paired: Vec<&str> = calendar
                    .planned
                    .iter()
                    .filter_map(|workout| workout.completed_activity_id())
                    .collect();
                let zone =
                    athlete_clock::athlete_zone(context.resources.repos(), scope.user_id).await;
                let held = provider
                    .get_activities_with_params(&around(stated.date)?)
                    .await;
                let held = scope.reacting(&context, provider.as_ref(), held).await?;
                if held.iter().any(|activity| {
                    !paired.contains(&activity.id())
                        && recorded_on(activity, stated.date, planned.sport_type(), &zone)
                }) {
                    return Ok(refusal(
                        "activity_on_calendar",
                        &format!(
                            "The calendar already holds an activity of \u{ab} {title} \u{bb}'s \
                             sport on {}, not paired with it: pair that activity with the \
                             session on the calendar rather than record a second one.",
                            stated.date
                        ),
                    ));
                }
                // The planned duration stands, to the second, when nobody
                // stated one, within the same day a stated one is held to.
                let planned_seconds = planned
                    .planned_duration_seconds()
                    .and_then(|seconds| u32::try_from(seconds).ok())
                    .filter(|seconds| (1..=MAX_DURATION_MINUTES * 60).contains(seconds));
                let (duration_seconds, duration_from_plan) =
                    match (stated.duration_minutes, planned_seconds) {
                        (Some(minutes), _) => (minutes * 60, false),
                        (None, Some(seconds)) => (seconds, true),
                        (None, None) => {
                            return Ok(refusal(
                                "duration_needed",
                                "The session has no planned duration to record: say how long \
                                 it lasted.",
                            ))
                        }
                    };
                let session = CompletedSession {
                    planned_event_id: stated.event_id.clone(),
                    date: stated.date,
                    sport: planned.sport_type().clone(),
                    name: planned.title().to_owned(),
                    duration_seconds,
                    rpe: stated.rpe,
                    description: stated.notes.clone(),
                };
                let recorded = provider.record_completed_session(&session).await;
                let activity_id = scope
                    .reacting(&context, provider.as_ref(), recorded)
                    .await?;
                scope.record_coach_write(TOOL, 1);
                ok_typed(
                    TOOL,
                    RecordSessionDoneResult {
                        provider: backend,
                        event_id: stated.event_id,
                        activity_id,
                        date: stated.date.to_string(),
                        title,
                        duration_minutes: u64::from(duration_seconds.div_ceil(60)),
                        duration_from_plan,
                        rpe: stated.rpe,
                        notes_recorded: stated.notes.is_some(),
                    },
                )
            })
            .await
        }
        .await;
        tool_result_to_response(result)
    }
}

/// The activities query around `date` wherever the athlete lives
/// ([`session_days::utc_window`]).
///
/// # Errors
///
/// Returns an internal error for a day with no midnight in UTC.
fn around(date: CivilDate) -> AppResult<ActivityQueryParams> {
    let (after, before) = session_days::utc_window((date, date))?;
    Ok(ActivityQueryParams {
        limit: Some(DAY_ACTIVITY_LIMIT),
        offset: None,
        before: Some(before.epoch_seconds()),
        after: Some(after.epoch_seconds()),
    })
}

/// Whether `activity` is a recording of `sport` on the athlete's `date`.
///
/// Dravr's own records (their key stands as their source) are statements,
/// never recordings: one of another session that day leaves this one free,
/// and one of this session is the activity a record updates.
fn recorded_on(activity: &Activity, date: CivilDate, sport: &SportType, zone: &Zone) -> bool {
    let statement = activity
        .source()
        .is_some_and(|source| source.starts_with(CalendarKey::DONE_PREFIX));
    !statement
        && civil_clock::local_date(activity.start_date(), zone) == date
        && missed_sessions::same_sport(activity.sport_type(), sport)
}

/// A string property described by `description`.
fn text_property(description: &str) -> PropertySchema {
    PropertySchema {
        property_type: "string".to_owned(),
        description: Some(description.to_owned()),
        ..Default::default()
    }
}

/// What the call's arguments state, each checked.
fn stated(args: &Value) -> AppResult<Stated> {
    let event_id = args
        .get("event_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AppError::invalid_input("event_id is required"))?
        .to_owned();
    let raw_date = args
        .get("date")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or_else(|| AppError::invalid_input("date is required, as YYYY-MM-DD"))?;
    let date = parse_plan_date(raw_date).ok_or_else(|| {
        AppError::invalid_input(format!("date must be YYYY-MM-DD, got '{raw_date}'"))
    })?;
    let duration_minutes = match args.get("duration_minutes") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|minutes| u32::try_from(minutes).ok())
                .filter(|minutes| (1..=MAX_DURATION_MINUTES).contains(minutes))
                .ok_or_else(|| {
                    AppError::invalid_input(format!(
                        "duration_minutes must be a whole number from 1 to {MAX_DURATION_MINUTES}"
                    ))
                })?,
        ),
    };
    let rpe = match args.get("rpe") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|rpe| (1..=10).contains(rpe))
                .and_then(|rpe| u8::try_from(rpe).ok())
                .ok_or_else(|| {
                    AppError::invalid_input("rpe must be a whole number from 1 to 10")
                })?,
        ),
    };
    let notes = match args.get("notes") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.chars().count() > MAX_NOTES_CHARS {
                return Err(AppError::invalid_input(format!(
                    "notes must be at most {MAX_NOTES_CHARS} characters"
                )));
            }
            (!text.is_empty()).then(|| text.to_owned())
        }
        Some(other) => {
            return Err(AppError::invalid_input(format!(
                "notes must be text, got {other}"
            )))
        }
    };
    Ok(Stated {
        event_id,
        date,
        duration_minutes,
        rpe,
        notes,
    })
}

// A record lands on the athlete's calendar as one activity the same session's
// next record replaces, so it charges no destructive budget. Its reply quotes
// the planned session's title, which whoever planned it typed.
crate::declare_security!(
    RecordSessionDoneTool => empty,
    reads: ToolData::own(&[Stream::Workout])
        .with_athlete_text()
        .writes(WriteKind::FreeText),
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_full_statement_is_read_as_stated() {
        let stated = stated(&json!({
            "event_id": " 987 ",
            "date": "2026-12-03",
            "duration_minutes": 60,
            "rpe": 7,
            "notes": "  5 rounds: goblet good morning, KB front rack squat  "
        }))
        .unwrap();
        assert_eq!(stated.event_id, "987", "bug: the event id was not trimmed");
        assert_eq!(
            stated.date,
            CivilDate::from_ymd(2026, 12, 3).unwrap(),
            "bug: the date was misread"
        );
        assert_eq!(
            (stated.duration_minutes, stated.rpe),
            (Some(60), Some(7)),
            "bug: the duration or RPE was misread"
        );
        assert_eq!(
            stated.notes.as_deref(),
            Some("5 rounds: goblet good morning, KB front rack squat"),
            "bug: the notes were not trimmed"
        );
    }

    #[test]
    fn only_the_session_is_required() {
        let stated =
            stated(&json!({ "event_id": "987", "date": "2026-12-03", "notes": "  " })).unwrap();
        assert_eq!(
            (stated.duration_minutes, stated.rpe, stated.notes),
            (None, None, None),
            "bug: an omitted or blank field was read as stated"
        );
    }

    #[test]
    fn out_of_range_statements_are_refused() {
        for (args, what) in [
            (json!({ "date": "2026-12-03" }), "a missing event id"),
            (json!({ "event_id": "987" }), "a missing date"),
            (
                json!({ "event_id": "987", "date": "03/12/2026" }),
                "a malformed date",
            ),
            (
                json!({ "event_id": "987", "date": "2026-12-03", "duration_minutes": 0 }),
                "a zero duration",
            ),
            (
                json!({ "event_id": "987", "date": "2026-12-03", "duration_minutes": 1441 }),
                "a duration over a day",
            ),
            (
                json!({ "event_id": "987", "date": "2026-12-03", "rpe": 11 }),
                "an RPE over 10",
            ),
            (
                json!({ "event_id": "987", "date": "2026-12-03", "rpe": 0 }),
                "an RPE of 0",
            ),
            (
                json!({ "event_id": "987", "date": "2026-12-03", "notes": 5 }),
                "notes that are not text",
            ),
        ] {
            assert!(stated(&args).is_err(), "bug: {what} was accepted");
        }
    }
}
