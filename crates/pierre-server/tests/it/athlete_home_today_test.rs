// ABOUTME: GET /api/me/today — the day the native strip, the Today sheet and the widgets show, with its sessions, timeline and sync state
// ABOUTME: Pins the evening rule in the athlete's zone, durations from steps, placements, the timeline, tenancy and the revision's 304

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Athlete Today suite (carnet#1859).
//!
//! Plans are saved through the repository's bundle save, calendar entries
//! through the ledger's own writer and publishes through the history's, the
//! way the tools and routes write them, and the route's JSON is read back.
//! Production reads the wall clock, so each test learns the day shown from the
//! answer and holds it to the athlete's own clock read around the request.
//
// This `//!` must precede the crate-level `#![cfg]`: when a feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so
// without a surviving crate doc the command-line `-D warnings` trips
// `missing_docs`.
#![cfg(feature = "provider-strava")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, Request, StatusCode};
use dravr_tronc::dates::civil_clock::monday_of;
use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::{CivilDate, Timestamp, Zone};
use pierre_core::models::periodization::PhaseKind;
use pierre_core::models::{
    Activity, ActivityBuilder, CalendarEventSource, CalendarKey, CheckInCadence, PrescribedWorkout,
    SportType, TenantId, WorkoutStep,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::training_plans::PlanAuthor;
use pierre_database::repositories::{
    NewPlanChangeEvent, PlanChangeKind, PlanChangeSource, PlanOutlineInput, PlanWeekInput,
    SavePlanBundleParams,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::athlete_home::athlete_home_routes;
use pierre_mcp_server::routes::athlete_home::today::EVENING_FROM_HOUR;
use pierre_memory::training_plans::{GoalRace, PlanPhase, PlannedDay, RacePriority};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

/// The athlete's zone: five hours behind UTC in winter, so an evening there
/// is already the next UTC day.
const TORONTO: &str = "America/Toronto";

struct Athlete {
    user_id: Uuid,
    tenant: TenantId,
    token: String,
}

async fn seed_athlete(resources: &Arc<ServerContext>, label: &str) -> Athlete {
    let email = format!("{label}-{}@example.com", Uuid::new_v4());
    let (user_id, user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let token = common::generate_test_token(resources, &user).await;
    resources
        .common
        .repos
        .users
        .set_timezone(user_id, TORONTO)
        .await
        .unwrap();
    Athlete {
        user_id,
        tenant,
        token,
    }
}

/// One read of `/api/me/today`: status, headers and the JSON body (`null`
/// when the body is empty).
async fn read_today(
    resources: &Arc<ServerContext>,
    token: &str,
    if_none_match: Option<&str>,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder().uri("/api/me/today");
    if !token.is_empty() {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if let Some(tag) = if_none_match {
        request = request.header(header::IF_NONE_MATCH, tag);
    }
    let response = athlete_home_routes()
        .with_state(Arc::clone(resources))
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn read_ok(resources: &Arc<ServerContext>, token: &str) -> Value {
    let (status, _, body) = read_today(resources, token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn toronto() -> Zone {
    TORONTO.parse::<Zone>().unwrap()
}

fn toronto_today() -> CivilDate {
    toronto().date_at(Timestamp::now())
}

/// `hour:00` on `date` in Toronto, as the instant a provider stores.
fn toronto_at(date: CivilDate, hour: u32) -> Timestamp {
    toronto()
        .resolve(date.and_hms(hour, 0, 0).unwrap())
        .earliest()
        .unwrap()
}

/// The day Today must show when the athlete's clock reads `now`.
fn expected_day(now: Timestamp) -> (CivilDate, &'static str) {
    let local = toronto().civil_at(now);
    if local.time().hour() >= EVENING_FROM_HOUR {
        (local.date().succ().unwrap(), "tomorrow")
    } else {
        (local.date(), "today")
    }
}

/// Read Today and check its day against the athlete's clock read before and
/// after the request; a request that straddled the evening boundary is read
/// again.
async fn today_on_the_athletes_clock(resources: &Arc<ServerContext>, token: &str) -> Value {
    loop {
        let before = expected_day(Timestamp::now());
        let body = read_ok(resources, token).await;
        let after = expected_day(Timestamp::now());
        if before != after {
            continue;
        }
        assert_eq!(body["time_zone"], TORONTO, "{body}");
        assert_eq!(body["today"], toronto_today().to_string(), "{body}");
        assert_eq!(body["day"]["date"], before.0.to_string(), "{body}");
        assert_eq!(body["day"]["shows"], before.1, "{body}");
        return body;
    }
}

fn focus_date(body: &Value) -> CivilDate {
    body["day"]["date"]
        .as_str()
        .unwrap()
        .parse::<CivilDate>()
        .unwrap()
}

fn step(label: &str, seconds: u32, zone: &str, repeat: u32) -> WorkoutStep {
    WorkoutStep {
        label: label.to_owned(),
        duration_seconds: seconds,
        distance_meters: None,
        target_zone: zone.to_owned(),
        repeat,
        repeat_group: None,
        note: None,
    }
}

fn day(date: CivilDate, sport: &str, workout: &str, minutes: Option<u32>) -> PlannedDay {
    PlannedDay {
        date: date.to_string(),
        sport: sport.to_owned(),
        workout: workout.to_owned(),
        title: None,
        duration_min: minutes,
        intensity: "Z2".to_owned(),
        steps: Vec::new(),
        fueling: None,
        template_slug: None,
        template_params: None,
        template_source: None,
        template_preset: None,
        envelope: None,
        coach_original: None,
        coach_added: false,
        coach_call: None,
    }
}

/// The Monday of the week holding today and tomorrow, whichever the athlete's
/// clock shows, and the dates of the two weeks' days: a plan from the Monday
/// before covers either day shown.
fn plan_window() -> (CivilDate, Vec<CivilDate>) {
    let start = monday_of(toronto_today()) - Elapsed::days(7);
    (start, (0..21).map(|i| start + Elapsed::days(i)).collect())
}

/// A plan from [`plan_window`]'s start, three weeks of one session a day, each
/// built by `edit` from its date.
async fn seed_window_plan(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    edit: impl Fn(CivilDate) -> PlannedDay,
) {
    let (start, dates) = plan_window();
    let goal = GoalRace {
        name: "Harricana 65".to_owned(),
        date: (start + Elapsed::days(80)).to_string(),
        discipline: "trail".to_owned(),
        priority: RacePriority::A,
    };
    let phases = [PlanPhase {
        kind: PhaseKind::Build,
        start: start.to_string(),
        weeks: 3,
        intent: "volume up".to_owned(),
        target_hours: Some(9.5),
        purpose: "aerobic durability".to_owned(),
        volume_share_of_peak: None,
        tid_target: None,
        hard_sessions_max: Some(2),
        session_mix: BTreeMap::new(),
        flavour_override: None,
        loading_pattern: None,
        skeleton_id: None,
    }];
    let starts: Vec<(String, Vec<PlannedDay>)> = (0..3)
        .map(|week| {
            let monday = start + Elapsed::days(7 * week);
            let days = dates
                .iter()
                .copied()
                .filter(|date| *date >= monday && *date < monday + Elapsed::days(7))
                .map(&edit)
                .collect();
            (monday.to_string(), days)
        })
        .collect();
    let weeks: Vec<PlanWeekInput<'_>> = starts
        .iter()
        .map(|(week_start, days)| PlanWeekInput {
            week_start,
            focus: "build volume",
            days,
            adjustment_reason: "",
            phase_index: Some(0),
        })
        .collect();
    resources
        .common
        .repos
        .training_plans
        .save_plan_bundle(&SavePlanBundleParams {
            tenant_id: &athlete.tenant.to_string(),
            user_id: &athlete.user_id.to_string(),
            author: PlanAuthor::from_agent(None),
            goal_fact_id: None,
            replace_season: false,
            outline: Some(PlanOutlineInput {
                goal_race: Some(&goal),
                races: Some(&[]),
                strategy: "rebuild volume then sharpen",
                phases: &phases,
                source_conversation_id: None,
                flavour: None,
                season_start: None,
                season_end: None,
            }),
            weeks: &weeks,
            transport_policy: TransportPolicy::AnyTransport,
        })
        .await
        .unwrap();
}

/// A live ledger row for `date`, as a plan push leaves one.
fn ledger_row(
    athlete: &Athlete,
    date: CivilDate,
    external_id: String,
    provider: &str,
    status: &str,
    written: Timestamp,
) -> PrescribedWorkout {
    PrescribedWorkout {
        id: Uuid::new_v4(),
        tenant_id: athlete.tenant.as_uuid(),
        user_id: athlete.user_id,
        agent_id: None,
        template_slug: None,
        sport: SportType::Run,
        prescribed_for_date: date,
        provider: provider.to_owned(),
        provider_event_id: Some(format!("evt-{}", Uuid::new_v4())),
        external_id: Some(external_id),
        source: CalendarEventSource::PlanDay,
        plan_week_id: None,
        replaces_id: None,
        payload_hash: Some("hash".to_owned()),
        payload_json: "{}".to_owned(),
        status: status.to_owned(),
        created_at: written,
        updated_at: written,
        transport_policy: TransportPolicy::AnyTransport,
    }
}

async fn write_ledger(resources: &Arc<ServerContext>, row: &PrescribedWorkout) {
    resources
        .common
        .repos
        .prescribed_workouts
        .upsert_prescribed_workout(row)
        .await
        .unwrap();
}

fn run(id: &str, started: Timestamp) -> Activity {
    ActivityBuilder::new(
        id,
        format!("Run {id}"),
        SportType::Run,
        started,
        2_400,
        "strava",
    )
    .distance_meters(8_000.0)
    .build()
}

#[tokio::test]
async fn an_athlete_without_a_plan_gets_a_day_and_no_sessions() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "today-no-plan").await;

    let body = today_on_the_athletes_clock(&resources, &athlete.token).await;

    assert_eq!(body["has_plan"], false, "{body}");
    assert_eq!(body["rest_day"], false, "{body}");
    assert_eq!(body["sessions"], serde_json::json!([]), "{body}");
    assert_eq!(body["sync"]["failure"], Value::Null, "{body}");
    assert_eq!(body["sync"]["as_of"], Value::Null, "{body}");
    assert_eq!(body["revision"].as_str().unwrap().len(), 32, "{body}");
}

#[tokio::test]
async fn a_session_lasts_its_steps_times_their_repeats_and_names_its_zones() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "today-steps").await;
    seed_window_plan(&resources, &athlete, |date| {
        let mut planned = day(date, "run", &format!("threshold {date}"), Some(75));
        planned.intensity = "4 x 8 min threshold".to_owned();
        planned.steps = vec![
            step("Warm-up", 600, "Z1", 1),
            step("Work", 480, "Threshold", 4),
            step("Recovery", 240, "Z1", 4),
        ];
        planned
    })
    .await;

    let body = today_on_the_athletes_clock(&resources, &athlete.token).await;

    assert_eq!(body["has_plan"], true, "{body}");
    assert_eq!(body["rest_day"], false, "{body}");
    let sessions = body["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{body}");
    let session = &sessions[0];
    assert_eq!(
        session["title"],
        format!("threshold {}", body["day"]["date"].as_str().unwrap()),
        "{body}"
    );
    assert_eq!(session["sport"], "run", "{body}");
    // 600 + 4 x 480 + 4 x 240, not the 75 minutes the plan states.
    assert_eq!(
        session["duration_seconds"],
        600 + 4 * 480 + 4 * 240,
        "{body}"
    );
    assert_eq!(session["intensity"], "4 x 8 min threshold", "{body}");
    assert_eq!(
        session["target_zones"],
        serde_json::json!(["Z1", "Threshold"]),
        "{body}"
    );
    assert_eq!(session["steps"].as_array().unwrap().len(), 3, "{body}");
    assert_eq!(session["placements"], serde_json::json!([]), "{body}");
}

#[tokio::test]
async fn a_session_without_steps_lasts_the_minutes_the_plan_states() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "today-minutes").await;
    seed_window_plan(&resources, &athlete, |date| {
        day(date, "run", &format!("easy {date}"), Some(45))
    })
    .await;

    let body = today_on_the_athletes_clock(&resources, &athlete.token).await;

    let session = &body["sessions"][0];
    assert_eq!(session["duration_seconds"], 2_700, "{body}");
    assert_eq!(session["target_zones"], serde_json::json!([]), "{body}");
}

#[tokio::test]
async fn a_rest_day_is_a_rest_day_and_not_a_missing_plan() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "today-rest").await;
    seed_window_plan(&resources, &athlete, |date| day(date, "rest", "Rest", None)).await;

    let body = today_on_the_athletes_clock(&resources, &athlete.token).await;

    assert_eq!(body["has_plan"], true, "{body}");
    assert_eq!(body["rest_day"], true, "{body}");
    assert_eq!(body["sessions"], serde_json::json!([]), "{body}");
}

#[tokio::test]
async fn the_calendars_holding_a_session_are_named_with_the_time_it_landed() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "today-placed").await;
    let other = seed_athlete(&resources, "today-placed-other").await;
    seed_window_plan(&resources, &athlete, |date| {
        day(date, "run", &format!("easy {date}"), Some(45))
    })
    .await;
    let shown = focus_date(&today_on_the_athletes_clock(&resources, &athlete.token).await);
    let key = CalendarKey::plan_day(athlete.user_id, shown, 0);
    let landed = toronto_at(shown - Elapsed::days(1), 8);
    write_ledger(
        &resources,
        &ledger_row(&athlete, shown, key.clone(), "garmin", "pushed", landed),
    )
    .await;
    // Not live any more, another session's key, and another athlete's row.
    write_ledger(
        &resources,
        &ledger_row(&athlete, shown, key.clone(), "wahoo", "replaced", landed),
    )
    .await;
    write_ledger(
        &resources,
        &ledger_row(
            &athlete,
            shown,
            CalendarKey::plan_day(athlete.user_id, shown, 1),
            "intervals_icu",
            "pushed",
            landed,
        ),
    )
    .await;
    write_ledger(
        &resources,
        &ledger_row(
            &other,
            shown,
            CalendarKey::plan_day(other.user_id, shown, 0),
            "garmin",
            "pushed",
            landed,
        ),
    )
    .await;

    let body = read_ok(&resources, &athlete.token).await;

    let placements = body["sessions"][0]["placements"].as_array().unwrap();
    assert_eq!(placements.len(), 1, "{body}");
    assert_eq!(placements[0]["provider"], "garmin", "{body}");
    assert!(
        !placements[0]["provider_name"].as_str().unwrap().is_empty(),
        "{body}"
    );
    assert_eq!(
        Timestamp::parse_from_rfc3339(placements[0]["since"].as_str().unwrap()).unwrap(),
        landed,
        "{body}"
    );

    // The other athlete has no plan: their own row says nothing to Today.
    let theirs = read_ok(&resources, &other.token).await;
    assert_eq!(theirs["has_plan"], false, "{theirs}");
    assert_eq!(theirs["sessions"], serde_json::json!([]), "{theirs}");
}

#[tokio::test]
async fn a_plan_is_read_for_its_own_athlete_only() {
    let resources = common::create_test_server_resources().await.unwrap();
    let planned = seed_athlete(&resources, "today-owner").await;
    let stranger = seed_athlete(&resources, "today-stranger").await;
    seed_window_plan(&resources, &planned, |date| {
        day(date, "run", &format!("easy {date}"), Some(45))
    })
    .await;

    let theirs = today_on_the_athletes_clock(&resources, &stranger.token).await;

    assert_eq!(theirs["has_plan"], false, "{theirs}");
    assert_eq!(theirs["sessions"], serde_json::json!([]), "{theirs}");
}

#[tokio::test]
async fn the_timeline_holds_the_check_in_the_coachs_publish_the_session_and_the_workout() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "today-timeline").await;
    let coach = seed_athlete(&resources, "today-timeline-coach").await;
    seed_window_plan(&resources, &athlete, |date| {
        day(date, "run", &format!("easy {date}"), Some(45))
    })
    .await;
    resources
        .common
        .repos
        .check_in_preferences
        .set_check_in_cadence(
            athlete.tenant,
            athlete.user_id,
            CheckInCadence::Daily,
            Timestamp::now(),
        )
        .await
        .unwrap();
    let probe = today_on_the_athletes_clock(&resources, &athlete.token).await;
    let shown = focus_date(&probe);
    let now = Timestamp::now();
    let events = resources.common.repos.plan_change_events.clone();
    let record = |kind: PlanChangeKind, dates: Vec<CivilDate>, at: Timestamp| {
        let events = events.clone();
        let tenant = athlete.tenant;
        let athlete_id = athlete.user_id;
        let coach_id = coach.user_id;
        async move {
            events
                .record_plan_change(&NewPlanChangeEvent {
                    tenant,
                    athlete: athlete_id,
                    coach: coach_id,
                    source: PlanChangeSource::Coach,
                    kind,
                    dates: &dates,
                    created_at: at,
                })
                .await
                .unwrap();
        }
    };
    // The one that counts, and three that do not: a draft's edit, a publish
    // that did not touch the day, and one from before the athlete's midnight.
    record(PlanChangeKind::Publish, vec![shown], now).await;
    record(PlanChangeKind::DayEdit, vec![shown], now).await;
    record(PlanChangeKind::Publish, vec![shown + Elapsed::days(3)], now).await;
    record(PlanChangeKind::Publish, vec![shown], now - Elapsed::days(3)).await;
    if probe["day"]["shows"] == "today" {
        resources
            .common
            .repos
            .activity_cache
            .upsert_activities(
                athlete.user_id,
                &athlete.tenant,
                "strava",
                &[run("morning", toronto_at(shown, 1))],
            )
            .await
            .unwrap();
    }

    let body = read_ok(&resources, &athlete.token).await;

    let kinds: Vec<&str> = body["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap())
        .collect();
    let mut expected = vec!["check_in", "plan_published", "session"];
    if probe["day"]["shows"] == "today" {
        expected.push("activity");
    }
    assert_eq!(kinds, expected, "{body}");
    let timeline = body["timeline"].as_array().unwrap();
    assert_eq!(timeline[0]["cadence"], "daily", "{body}");
    assert_eq!(timeline[0]["local_hour"], 8, "{body}");
    assert_eq!(
        Timestamp::parse_from_rfc3339(timeline[0]["at"].as_str().unwrap()).unwrap(),
        toronto_at(shown, 8),
        "{body}"
    );
    assert!(timeline[1]["coach"].as_str().is_some(), "{body}");
    assert_eq!(timeline[2]["position"], 0, "{body}");
    if probe["day"]["shows"] == "today" {
        assert_eq!(timeline[3]["activity"]["id"], "morning", "{body}");
        assert_eq!(timeline[3]["activity"]["duration_seconds"], 2_400, "{body}");
    }
}

#[tokio::test]
async fn the_revision_answers_not_modified_until_something_changes() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "today-etag").await;
    seed_window_plan(&resources, &athlete, |date| {
        day(date, "run", &format!("easy {date}"), Some(45))
    })
    .await;

    let (status, headers, body) = read_today(&resources, &athlete.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let etag = headers
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(etag, format!("\"{}\"", body["revision"].as_str().unwrap()));

    let (status, headers, again) = read_today(&resources, &athlete.token, Some(&etag)).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED, "{again}");
    assert_eq!(headers.get(header::ETAG).unwrap().to_str().unwrap(), etag);
    assert_eq!(again, Value::Null);

    // The session lands on a calendar: the answer changes, so the old tag no
    // longer matches.
    let shown = focus_date(&body);
    write_ledger(
        &resources,
        &ledger_row(
            &athlete,
            shown,
            CalendarKey::plan_day(athlete.user_id, shown, 0),
            "garmin",
            "pushed",
            toronto_at(shown - Elapsed::days(1), 9),
        ),
    )
    .await;
    let (status, headers, changed) = read_today(&resources, &athlete.token, Some(&etag)).await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_ne!(headers.get(header::ETAG).unwrap().to_str().unwrap(), etag);
    assert_ne!(changed["revision"], body["revision"]);
}

#[tokio::test]
async fn today_needs_a_signed_in_athlete() {
    let resources = common::create_test_server_resources().await.unwrap();

    let (status, _, _) = read_today(&resources, "", None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
