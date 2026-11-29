// ABOUTME: GET /api/me/today — the one read model behind the native Today strip, the Today sheet and the widgets
// ABOUTME: The day's session (or, in the evening, tomorrow's), where it lives, the day's timeline and the sync state, served from stored rows alone

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's Today (carnet#1859).
//!
//! The strip above the composer, the Today sheet and the home-screen widgets
//! all read this one answer, so they cannot disagree about which day they show
//! or what is planned on it:
//!
//! - **the day shown** — the athlete's civil today, or, from
//!   [`EVENING_FROM_HOUR`] on their own clock, tomorrow. The rule is the
//!   server's, applied in the account's time zone (`time_zone`, the zone
//!   `GET /api/me/calendar` names too): a client never computes it, and a
//!   widget refreshed at 19:00 in Toronto shows tomorrow whatever the device's
//!   clock or the server's zone says. `day.shows` says which of the two it is,
//!   `today` is the athlete's civil today either way;
//! - **sessions** — the plan's sessions on that day, each with its duration
//!   (the sum of its steps, each times its repeat; the plan's stated minutes
//!   when it has no timed steps), its steps, the zones they target and where it
//!   lives now: every calendar that holds it, and since when. `rest_day` is
//!   `true` when the plan says rest and nothing else on that date;
//! - **timeline** — what the day holds, in the order it is lived: the check-in
//!   the athlete's cadence asks on that weekday, the coach's publishes since
//!   the athlete's midnight that changed the day, the planned sessions, then
//!   what the athlete recorded, by start time;
//! - **sync** — when a provider last synced well, and the newest refresh that
//!   failed with no good sync since.
//!
//! The read is the stores' alone: it reaches no provider, starts no refresh
//! and no backfill, so a widget can ask often. `revision` and the `ETag` are
//! a hash of the answer: a client holding the current one is answered
//! `304 Not Modified` to `If-None-Match`, and a client told by a push that
//! something changed compares revisions before it redraws.
//!
//! What this read does not carry yet has no source to read from, and is
//! left out rather than answered empty:
//!
//! - LIMITATION(registre#1894): the pending proposal on a session and who
//!   decides it, the coach's signed note on a session, the debrief of a
//!   finished session, whether the check-in was answered, and the push that
//!   tells a client the read changed.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use dravr_tronc::dates::civil_clock::{day_start_utc, resolve_zone};
use dravr_tronc::dates::{CivilDate, Timestamp, Zone};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::check_in::CHECK_IN_HOUR;
use pierre_core::models::{CalendarKey, CheckInCadence, PrescribedWorkout, TenantId, WorkoutStep};
use pierre_database::repositories::{CachedRowsQuery, PublishedOnDate};
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_providers::backend_resolver::{brand_name, user_facing_name};
use pierre_runtime_context::require_tenant;
use pierre_services::athlete_display_name::fetch_user_display_name;
use pierre_services::locale::user_locale;
use pierre_services::personas::resolve_persona_locale;
use pierre_services::plan_card::{try_load_plan_weeks_between, DayCard, PlanSpan};
use pierre_services::workouts::served_rows;
use pierre_tool_runtime::runtime::ToolRuntime;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::calendar::{on_days, read_window, row_limit};
use super::stale_refresh::stale_refresh_plan;
use super::{home_activities, SyncFailure};
use crate::mcp::resources::ServerContext;

/// The local hour the evening begins, from which Today shows tomorrow.
pub const EVENING_FROM_HOUR: u32 = 18;

/// Bytes of the answer's hash the revision keeps, as 2 hex digits each.
const REVISION_BYTES: usize = 16;

/// Query parameters for `GET /api/me/today`.
#[derive(Debug, Deserialize)]
pub struct TodayQuery {
    /// The locale the plan's words render in; an unsupported or absent value
    /// falls back to the athlete's stored locale, then to the default, as the
    /// calendar's does.
    #[serde(default)]
    pub locale: Option<String>,
}

/// Which day Today shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Shows {
    /// The athlete's civil today.
    Today,
    /// Tomorrow: it is the evening on the athlete's clock.
    Tomorrow,
}

/// The day Today shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TodayDay {
    /// The civil date shown, `YYYY-MM-DD`, on the athlete's calendar.
    pub date: CivilDate,
    /// Whether that is today or, in the evening, tomorrow.
    pub shows: Shows,
}

/// One calendar that holds a session, and since when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Placement {
    /// The provider, by its user-facing slug.
    pub provider: String,
    /// The provider's name as the athlete reads it (`Garmin Connect`).
    pub provider_name: String,
    /// When the version of the session now on that calendar was written
    /// there.
    pub since: Timestamp,
}

/// One planned session of the day shown.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TodaySession {
    /// The session's position among the entries on its date, as the plan
    /// card counts it.
    pub position: u32,
    /// The session in the plan's words.
    pub title: String,
    /// Sport label.
    pub sport: String,
    /// How long it asks of the athlete, in seconds: its steps' total, or the
    /// plan's stated minutes when it has no timed steps; `null` when the plan
    /// states neither.
    pub duration_seconds: Option<u64>,
    /// The intensity label as the plan wrote it.
    pub intensity: String,
    /// The zones the steps target, each once, in the order they first appear;
    /// empty when the session has no steps.
    pub target_zones: Vec<String>,
    /// The session's steps, when the plan states them.
    pub steps: Vec<WorkoutStep>,
    /// Every calendar the session is live on, oldest write first.
    pub placements: Vec<Placement>,
}

/// One recorded workout on the timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimelineActivity {
    /// The provider's id for the activity; unique only with `provider`.
    pub id: String,
    /// The provider the athlete knows the activity from.
    pub provider: String,
    /// The activity's name.
    pub name: String,
    /// The sport, as the activity cache spells it.
    pub sport_type: String,
    /// When it started.
    pub start_date: Timestamp,
    /// Elapsed time in seconds.
    pub duration_seconds: u64,
}

/// One entry of the day's timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineEntry {
    /// The check-in the athlete's cadence asks on this weekday.
    CheckIn {
        /// The instant it is due from, on the athlete's clock.
        at: Option<Timestamp>,
        /// The cadence the athlete chose.
        cadence: CheckInCadence,
        /// The local hour it is due from.
        local_hour: u32,
    },
    /// A coach published a draft that changed the day.
    PlanPublished {
        /// When it landed.
        at: Timestamp,
        /// The coach's roster name; `null` when their account is gone.
        coach: Option<String>,
    },
    /// A planned session, at its place in the day; it has no time of its own.
    Session {
        /// The session's `position`.
        position: u32,
    },
    /// A workout the athlete recorded on the day.
    Activity {
        /// When it started.
        at: Timestamp,
        /// The workout.
        activity: TimelineActivity,
    },
}

/// What a client needs to say whether the athlete's data is current.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TodaySync {
    /// When a provider fetch last succeeded for the athlete, across every
    /// provider; `null` when none ever has.
    pub as_of: Option<Timestamp>,
    /// The newest refresh that failed while no good sync of the same
    /// provider has come since; `null` when none has.
    pub failure: Option<SyncFailure>,
}

/// Today, before its revision is taken.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TodayView {
    /// The IANA zone the day is computed in, the account's own.
    pub time_zone: String,
    /// The athlete's civil today, whichever day is shown.
    pub today: CivilDate,
    /// The day shown.
    pub day: TodayDay,
    /// `true` when the athlete has an active plan; `false` tells a client to
    /// offer none of the plan's words rather than say it is a rest day.
    pub has_plan: bool,
    /// `true` when the plan says rest on the day shown and nothing else.
    pub rest_day: bool,
    /// The plan's sessions on the day shown, in the plan's order.
    pub sessions: Vec<TodaySession>,
    /// What the day holds, in the order it is lived.
    pub timeline: Vec<TimelineEntry>,
    /// Whether the athlete's data is current.
    pub sync: TodaySync,
}

/// Body of `GET /api/me/today`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TodayResponse {
    /// A hash of the rest of the answer: equal revisions are equal answers.
    pub revision: String,
    /// The answer.
    #[serde(flatten)]
    pub view: TodayView,
}

pub(super) async fn get_today(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    headers: HeaderMap,
    Query(query): Query<TodayQuery>,
) -> AppResult<Response> {
    let user_id = auth.user_id;
    let tenant_id = require_tenant(&resources, &auth).await?;
    let repos = resources.repos();
    let user = repos.users.get_global(user_id).await?;
    let zone = resolve_zone(user.as_ref().and_then(|u| u.timezone.as_deref()));
    let now = Timestamp::now();
    let (today, day) = day_shown(now, &zone);
    let locale = resolve_persona_locale(query.locale.as_deref(), Some(&user_locale(user.as_ref())));

    let plan = plan_day(&resources, tenant_id, user_id, today, day.date, &locale).await?;

    let connections = repos
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await?;
    let connection_count = connections.len();
    let recorded = if day.shows == Shows::Today {
        recorded_on(
            &resources,
            user_id,
            tenant_id,
            &zone,
            day.date,
            connection_count,
        )
        .await?
    } else {
        Vec::new()
    };

    let cadence = repos
        .check_in_preferences
        .check_in_cadence(tenant_id, user_id)
        .await?;
    let check_in_hour = repos
        .check_in_preferences
        .check_in_hour(tenant_id, user_id)
        .await?
        .unwrap_or(CHECK_IN_HOUR);
    let publishes = coach_publishes(&resources, tenant_id, user_id, today, &zone, day.date).await?;
    let timeline = timeline_of(&TimelineParts {
        zone: &zone,
        date: day.date,
        cadence,
        check_in_hour,
        publishes,
        sessions: &plan.sessions,
        recorded,
    });

    let as_of = repos
        .activity_cache
        .latest_activity_sync_any(user_id, &tenant_id)
        .await?;
    let failure = stale_refresh_plan(&resources, user_id, tenant_id, connections, false)
        .await?
        .failure;

    let view = TodayView {
        time_zone: zone.name().to_owned(),
        today,
        day,
        has_plan: plan.has_plan,
        rest_day: plan.rest_day,
        sessions: plan.sessions,
        timeline,
        sync: TodaySync { as_of, failure },
    };
    respond(&headers, view)
}

/// What the athlete's plan says about the day shown.
struct PlanDay {
    has_plan: bool,
    rest_day: bool,
    sessions: Vec<TodaySession>,
}

/// The plan's entries on `date`, as sessions placed on the calendars that
/// hold them.
async fn plan_day(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: Uuid,
    today: CivilDate,
    date: CivilDate,
    locale: &str,
) -> AppResult<PlanDay> {
    let repos = resources.repos();
    let weeks = try_load_plan_weeks_between(
        repos,
        tenant_id,
        user_id,
        PlanSpan {
            today,
            from: date,
            to: date,
        },
        &resources.mcp.messaging_strings_registry,
        locale,
    )
    .await?;
    let has_plan = weeks.is_some();
    let date_text = date.to_string();
    let entries: Vec<DayCard> = weeks
        .into_iter()
        .flatten()
        .flat_map(|week| week.days)
        .filter(|card| card.date == date_text)
        .collect();
    let rest_day = !entries.is_empty() && entries.iter().all(|card| card.rest);
    let live = repos
        .prescribed_workouts
        .list_live_on_date(tenant_id, user_id, date)
        .await?;
    // The push keys a date's sessions by their ordinal among its non-rest
    // entries, so the ordinal here is the one the ledger's keys carry.
    let sessions = entries
        .into_iter()
        .filter(|card| !card.rest)
        .enumerate()
        .map(|(ordinal, card)| {
            let key = CalendarKey::plan_day(user_id, date, ordinal);
            session_of(card, calendars_holding(resources, &live, &key))
        })
        .collect();
    Ok(PlanDay {
        has_plan,
        rest_day,
        sessions,
    })
}

/// The coaches' publishes since the athlete's midnight that changed `date`,
/// oldest first, each with the coach's roster name.
async fn coach_publishes(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: Uuid,
    today: CivilDate,
    zone: &Zone,
    date: CivilDate,
) -> AppResult<Vec<(Timestamp, Option<String>)>> {
    let repos = resources.repos();
    let landed = repos
        .plan_change_events
        .list_published_on_date(&PublishedOnDate {
            tenant: tenant_id,
            athlete: user_id,
            date,
            since: day_start_utc(today, zone),
        })
        .await?;
    let mut named = Vec::with_capacity(landed.len());
    for change in landed {
        let coach = match change.coach {
            Some(coach) => Some(fetch_user_display_name(repos, coach).await),
            None => None,
        };
        named.push((change.at, coach));
    }
    Ok(named)
}

/// Answer with `view`, or `304` when the caller holds this revision.
fn respond(headers: &HeaderMap, view: TodayView) -> AppResult<Response> {
    let revision = revision_of(&view)?;
    let etag = format!("\"{revision}\"");
    if holds_current(headers, &etag) {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    Ok((
        [
            (header::ETAG, etag),
            (header::CACHE_CONTROL, "private, no-cache".to_owned()),
        ],
        Json(TodayResponse { revision, view }),
    )
        .into_response())
}

/// The hash of `view`'s JSON, as hex.
fn revision_of(view: &TodayView) -> AppResult<String> {
    let bytes = serde_json::to_vec(view)
        .map_err(|e| AppError::internal(format!("today: the answer does not serialise: {e}")))?;
    let digest = Sha256::digest(&bytes);
    Ok(hex::encode(&digest[..REVISION_BYTES]))
}

/// Whether `If-None-Match` names `etag`: a list of tags, weak ones compared
/// by their value, or `*`.
fn holds_current(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

/// The athlete's civil today and the day Today shows at `now`: today, or
/// tomorrow from [`EVENING_FROM_HOUR`] on the clock of `zone`.
///
/// Where tomorrow cannot be named (the calendar's last day) today stays.
fn day_shown(now: Timestamp, zone: &Zone) -> (CivilDate, TodayDay) {
    let local = zone.civil_at(now);
    let today = local.date();
    if local.time().hour() >= EVENING_FROM_HOUR {
        if let Some(tomorrow) = today.succ() {
            return (
                today,
                TodayDay {
                    date: tomorrow,
                    shows: Shows::Tomorrow,
                },
            );
        }
    }
    (
        today,
        TodayDay {
            date: today,
            shows: Shows::Today,
        },
    )
}

/// The session `card` is, placed on `placements`.
fn session_of(card: DayCard, placements: Vec<Placement>) -> TodaySession {
    TodaySession {
        position: card.position,
        title: card.workout,
        sport: card.sport,
        duration_seconds: session_seconds(&card.steps, card.duration_min),
        intensity: card.intensity,
        target_zones: target_zones(&card.steps),
        steps: card.steps,
        placements,
    }
}

/// How long a session asks: its steps' total when they carry time, else the
/// plan's stated minutes.
fn session_seconds(steps: &[WorkoutStep], planned_minutes: Option<u32>) -> Option<u64> {
    let from_steps = WorkoutStep::total_seconds(steps);
    if from_steps > 0 {
        return Some(from_steps);
    }
    planned_minutes.map(|minutes| u64::from(minutes) * 60)
}

/// The zones `steps` target, each once, in the order they first appear.
fn target_zones(steps: &[WorkoutStep]) -> Vec<String> {
    let mut zones: Vec<String> = Vec::new();
    for step in steps {
        if !step.target_zone.is_empty() && !zones.contains(&step.target_zone) {
            zones.push(step.target_zone.clone());
        }
    }
    zones
}

/// The calendars the entry keyed `key` is live on, oldest write first.
fn calendars_holding(
    resources: &ServerContext,
    live: &[PrescribedWorkout],
    key: &str,
) -> Vec<Placement> {
    live.iter()
        .filter(|row| row.external_id.as_deref() == Some(key))
        .map(|row| {
            let provider = user_facing_name(&row.provider);
            Placement {
                provider: provider.to_owned(),
                provider_name: brand_name(&resources.fitness.provider_registry, provider)
                    .unwrap_or(provider)
                    .to_owned(),
                since: row.created_at,
            }
        })
        .collect()
}

/// The workouts the athlete recorded on `date`, oldest first, read from the
/// activity cache as the calendar reads it.
async fn recorded_on(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    zone: &Zone,
    date: CivilDate,
    connections: usize,
) -> AppResult<Vec<TimelineActivity>> {
    let (from, to) = read_window(date, date);
    let rows = resources
        .repos()
        .activity_cache
        .get_cached_activity_rows(
            user_id,
            &tenant_id,
            &CachedRowsQuery::window(from, to, row_limit(date, date, connections)),
        )
        .await?;
    let workouts = home_activities(
        &served_rows(resources.fitness.provider_registry.as_ref(), rows),
        usize::MAX,
        None,
    );
    Ok(on_days(workouts, zone, date, date)
        .into_iter()
        .map(|day| TimelineActivity {
            id: day.activity.id,
            provider: day.activity.provider,
            name: day.activity.name,
            sport_type: day.activity.sport_type,
            start_date: day.activity.start_date,
            duration_seconds: day.activity.duration_seconds,
        })
        .collect())
}

/// What the timeline is built from.
struct TimelineParts<'a> {
    zone: &'a Zone,
    date: CivilDate,
    cadence: Option<CheckInCadence>,
    /// The local hour the check-in goes out: the athlete's choice, else
    /// [`CHECK_IN_HOUR`].
    check_in_hour: u32,
    /// The coach's publishes, oldest first, with the coach's roster name.
    publishes: Vec<(Timestamp, Option<String>)>,
    sessions: &'a [TodaySession],
    /// The recorded workouts, oldest first.
    recorded: Vec<TimelineActivity>,
}

/// The day's timeline: the check-in its cadence asks, the coach's publishes,
/// the planned sessions, then the recorded workouts.
fn timeline_of(parts: &TimelineParts<'_>) -> Vec<TimelineEntry> {
    let mut entries = Vec::new();
    if let Some(cadence) = parts
        .cadence
        .filter(|cadence| cadence.posts_on(parts.date.weekday()))
    {
        let due = parts
            .date
            .and_hms(parts.check_in_hour, 0, 0)
            .ok()
            .and_then(|local| parts.zone.resolve(local).earliest());
        entries.push(TimelineEntry::CheckIn {
            at: due,
            cadence,
            local_hour: parts.check_in_hour,
        });
    }
    for (at, coach) in &parts.publishes {
        entries.push(TimelineEntry::PlanPublished {
            at: *at,
            coach: coach.clone(),
        });
    }
    for session in parts.sessions {
        entries.push(TimelineEntry::Session {
            position: session.position,
        });
    }
    for activity in &parts.recorded {
        entries.push(TimelineEntry::Activity {
            at: activity.start_date,
            activity: activity.clone(),
        });
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn date(y: i32, m: u32, d: u32) -> CivilDate {
        CivilDate::from_ymd(y, m, d).ok().unwrap_or(CivilDate::MIN)
    }

    fn instant(text: &str) -> Timestamp {
        Timestamp::parse_from_rfc3339(text)
            .ok()
            .unwrap_or_else(Timestamp::now)
    }

    fn toronto() -> Zone {
        "America/Toronto".parse().unwrap_or_else(|_| Zone::utc())
    }

    fn step(seconds: u32, repeat: u32, zone: &str) -> WorkoutStep {
        WorkoutStep {
            label: "step".to_owned(),
            duration_seconds: seconds,
            distance_meters: None,
            target_zone: zone.to_owned(),
            repeat,
            repeat_group: None,
            note: None,
        }
    }

    #[test]
    fn the_day_turns_to_tomorrow_at_six_in_the_evening_on_the_athletes_clock() {
        // 22:59 UTC on the 29th is 17:59 in Toronto (EST): still today there,
        // already tomorrow in UTC.
        let (today, day) = day_shown(instant("2026-11-29T22:59:00Z"), &toronto());
        assert_eq!(today, date(2026, 11, 29));
        assert_eq!(day.date, date(2026, 11, 29));
        assert_eq!(day.shows, Shows::Today);

        // One minute later it is 18:00 in Toronto.
        let (today, day) = day_shown(instant("2026-11-29T23:00:00Z"), &toronto());
        assert_eq!(today, date(2026, 11, 29));
        assert_eq!(day.date, date(2026, 11, 30));
        assert_eq!(day.shows, Shows::Tomorrow);
    }

    #[test]
    fn the_evening_of_the_last_day_of_a_month_shows_the_first_of_the_next() {
        let (today, day) = day_shown(instant("2026-12-01T03:30:00Z"), &toronto());
        assert_eq!(today, date(2026, 11, 30));
        assert_eq!(day.date, date(2026, 12, 1));
        assert_eq!(day.shows, Shows::Tomorrow);
    }

    #[test]
    fn a_zone_ahead_of_utc_turns_on_its_own_evening() {
        let tokyo: Zone = "Asia/Tokyo".parse().unwrap_or_else(|_| Zone::utc());
        // 08:59 UTC is 17:59 in Tokyo; 09:00 UTC is 18:00.
        let (_, before) = day_shown(instant("2026-11-29T08:59:00Z"), &tokyo);
        let (today, after) = day_shown(instant("2026-11-29T09:00:00Z"), &tokyo);
        assert_eq!(before.shows, Shows::Today);
        assert_eq!(today, date(2026, 11, 29));
        assert_eq!(after.date, date(2026, 11, 30));
    }

    #[test]
    fn a_session_lasts_its_steps_times_their_repeats_else_its_stated_minutes() {
        let steps = [step(600, 1, "Z1"), step(480, 4, "Z4"), step(240, 4, "Z1")];
        assert_eq!(
            session_seconds(&steps, Some(90)),
            Some(600 + 4 * 480 + 4 * 240)
        );
        assert_eq!(session_seconds(&[], Some(90)), Some(5_400));
        assert_eq!(session_seconds(&[step(0, 1, "Z2")], Some(45)), Some(2_700));
        assert_eq!(session_seconds(&[], None), None);
    }

    #[test]
    fn the_targeted_zones_are_listed_once_in_the_order_they_first_appear() {
        let steps = [
            step(600, 1, "Z1"),
            step(480, 4, "Z4"),
            step(240, 4, "Z1"),
            step(300, 1, ""),
        ];
        assert_eq!(target_zones(&steps), vec!["Z1".to_owned(), "Z4".to_owned()]);
        assert_eq!(
            target_zones(&[]),
            Vec::<String>::new(),
            "bug: a session without steps targets no zone"
        );
    }

    #[test]
    fn a_caller_holding_the_revision_is_recognised_in_every_spelling() {
        let etag = "\"abc\"";
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::IF_NONE_MATCH,
                HeaderValue::from_str(value).unwrap_or_else(|_| HeaderValue::from_static("")),
            );
            headers
        };
        assert!(holds_current(&with("\"abc\""), etag));
        assert!(holds_current(&with("W/\"abc\""), etag));
        assert!(holds_current(&with("\"old\", \"abc\""), etag));
        assert!(holds_current(&with("*"), etag));
        assert!(!holds_current(&with("\"old\""), etag));
        assert!(!holds_current(&HeaderMap::new(), etag));
    }

    #[test]
    fn the_timeline_lists_the_check_in_the_publishes_the_sessions_then_the_workouts() {
        let tz = toronto();
        let monday = date(2026, 11, 30);
        let session = TodaySession {
            position: 0,
            title: "Endurance".to_owned(),
            sport: "run".to_owned(),
            duration_seconds: Some(3_600),
            intensity: "Z2".to_owned(),
            target_zones: vec![],
            steps: vec![],
            placements: vec![],
        };
        let workout = TimelineActivity {
            id: "1".to_owned(),
            provider: "strava".to_owned(),
            name: "Run".to_owned(),
            sport_type: "run".to_owned(),
            start_date: instant("2026-11-30T12:00:00Z"),
            duration_seconds: 1_800,
        };
        let entries = timeline_of(&TimelineParts {
            zone: &tz,
            date: monday,
            cadence: Some(CheckInCadence::Weekly),
            check_in_hour: CHECK_IN_HOUR,
            publishes: vec![(instant("2026-11-30T05:00:00Z"), Some("Marie".to_owned()))],
            sessions: &[session],
            recorded: vec![workout],
        });
        let kinds: Vec<&str> = entries
            .iter()
            .map(|entry| match entry {
                TimelineEntry::CheckIn { .. } => "check_in",
                TimelineEntry::PlanPublished { .. } => "plan_published",
                TimelineEntry::Session { .. } => "session",
                TimelineEntry::Activity { .. } => "activity",
            })
            .collect();
        assert_eq!(kinds, ["check_in", "plan_published", "session", "activity"]);
        // 08:00 in Toronto (EST) on the 30th is 13:00 UTC.
        assert_eq!(
            entries.first(),
            Some(&TimelineEntry::CheckIn {
                at: Some(instant("2026-11-30T13:00:00Z")),
                cadence: CheckInCadence::Weekly,
                local_hour: CHECK_IN_HOUR,
            })
        );
    }

    #[test]
    fn the_check_in_is_listed_at_the_hour_the_athlete_chose() {
        let tz = toronto();
        let entries = timeline_of(&TimelineParts {
            zone: &tz,
            date: date(2026, 11, 30),
            cadence: Some(CheckInCadence::Daily),
            check_in_hour: 6,
            publishes: vec![],
            sessions: &[],
            recorded: vec![],
        });
        // 06:00 in Toronto (EST) on the 30th is 11:00 UTC.
        assert_eq!(
            entries,
            vec![TimelineEntry::CheckIn {
                at: Some(instant("2026-11-30T11:00:00Z")),
                cadence: CheckInCadence::Daily,
                local_hour: 6,
            }],
            "bug: the timeline ignores the hour the athlete chose (carnet#1855)"
        );
    }

    #[test]
    fn no_check_in_is_listed_on_a_weekday_the_cadence_does_not_post_on() {
        let tz = toronto();
        // 2026-12-01 is a Tuesday: weekly posts on Mondays only.
        let none = timeline_of(&TimelineParts {
            zone: &tz,
            date: date(2026, 12, 1),
            cadence: Some(CheckInCadence::Weekly),
            check_in_hour: CHECK_IN_HOUR,
            publishes: vec![],
            sessions: &[],
            recorded: vec![],
        });
        assert_eq!(
            none,
            Vec::<TimelineEntry>::new(),
            "bug: no check-in is asked on a weekday the cadence skips"
        );
        let off = timeline_of(&TimelineParts {
            zone: &tz,
            date: date(2026, 11, 30),
            cadence: None,
            check_in_hour: CHECK_IN_HOUR,
            publishes: vec![],
            sessions: &[],
            recorded: vec![],
        });
        assert_eq!(
            off,
            Vec::<TimelineEntry>::new(),
            "bug: an athlete with no cadence is asked no check-in"
        );
    }
}
