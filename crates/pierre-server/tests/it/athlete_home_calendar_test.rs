// ABOUTME: GET /api/me/calendar — cached workouts on the athlete's days and the plan's weeks over a span, for Home's paging week strip
// ABOUTME: Pins the athlete-zone day, the merge, tenancy, the plan's past and future weeks, null without a plan, and the span bound

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Athlete Home calendar suite.
//!
//! Workouts are seeded through the activity cache's own writer and plans
//! through the repository's bundle save, the way `save_training_plan` writes
//! them, and the route's JSON is read back: a handler that bucketed by UTC,
//! leaked another tenant's rows or projected only the card's two weeks fails
//! on content.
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
use axum::http::{Request, StatusCode};
use dravr_tronc::dates::civil_clock::monday_of;
use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::{CivilDate, Timestamp, Zone};
use pierre_core::models::periodization::PhaseKind;
use pierre_core::models::{Activity, ActivityBuilder, SportType, Tenant, TenantId};
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::training_plans::PlanAuthor;
use pierre_database::repositories::{PlanOutlineInput, PlanWeekInput, SavePlanBundleParams};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::athlete_home::athlete_home_routes;
use pierre_memory::training_plans::{GoalRace, PlanPhase, PlannedDay, RacePriority};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

/// The athlete's zone in every test but the UTC one: five hours behind UTC in
/// summer, so an evening run lands on the next UTC day.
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

async fn calendar_json(
    resources: &Arc<ServerContext>,
    token: &str,
    query: &str,
) -> (StatusCode, Value) {
    let response = athlete_home_routes()
        .with_state(Arc::clone(resources))
        .oneshot(
            Request::builder()
                .uri(format!("/api/me/calendar{query}"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn calendar(
    resources: &Arc<ServerContext>,
    token: &str,
    from: CivilDate,
    to: CivilDate,
) -> Value {
    let (status, body) = calendar_json(
        resources,
        token,
        &format!("?from={}&to={}", ymd(from), ymd(to)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn ymd(date: CivilDate) -> String {
    date.to_string()
}

fn toronto_today() -> CivilDate {
    TORONTO.parse::<Zone>().unwrap().date_at(Timestamp::now())
}

/// `hour:00` on `date` in Toronto, as the instant a provider stores.
fn toronto_at(date: CivilDate, hour: u32) -> Timestamp {
    TORONTO
        .parse::<Zone>()
        .unwrap()
        .resolve(date.and_hms(hour, 0, 0).unwrap())
        .earliest()
        .unwrap()
}

fn run(id: &str, provider: &str, started: Timestamp) -> Activity {
    ActivityBuilder::new(
        id,
        format!("Run {id}"),
        SportType::Run,
        started,
        2_400,
        provider,
    )
    .distance_meters(8_000.0)
    .build()
}

async fn cache(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
    provider: &str,
    rows: &[Activity],
) {
    resources
        .common
        .repos
        .activity_cache
        .upsert_activities(user_id, &tenant, provider, rows)
        .await
        .unwrap();
}

/// `(date, activity id)` of every workout the calendar answers, in its order.
fn placed(body: &Value) -> Vec<(String, String)> {
    body["activities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["date"].as_str().unwrap().to_owned(),
                row["activity"]["id"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// A session on every day of the week from `start`, named after its date.
fn week_days(start: CivilDate) -> Vec<PlannedDay> {
    (0..7)
        .map(|i| {
            let date = start + Elapsed::days(i);
            PlannedDay {
                date: ymd(date),
                sport: "run".to_owned(),
                workout: format!("session {}", ymd(date)),
                title: None,
                duration_min: Some(45),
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
        })
        .collect()
}

/// A plan whose weeks run from three weeks before this week's Monday to
/// three weeks after it — seven weeks, where the card shows two.
async fn seed_plan(resources: &Arc<ServerContext>, athlete: &Athlete, monday: CivilDate) {
    seed_plan_with(resources, athlete, monday, |_| {}).await;
}

/// [`seed_plan`], its weeks (`(week_start, days)`, oldest first) passed through
/// `edit` before they are saved.
async fn seed_plan_with(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    monday: CivilDate,
    edit: impl FnOnce(&mut Vec<(String, Vec<PlannedDay>)>),
) {
    let first = monday - Elapsed::days(21);
    let goal = GoalRace {
        name: "Harricana 65".to_owned(),
        date: ymd(monday + Elapsed::days(60)),
        discipline: "trail".to_owned(),
        priority: RacePriority::A,
    };
    let phases = [PlanPhase {
        kind: PhaseKind::Build,
        start: ymd(first),
        weeks: 7,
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
    let mut starts: Vec<(String, Vec<PlannedDay>)> = (0..7)
        .map(|w| {
            let start = first + Elapsed::days(7 * w);
            (ymd(start), week_days(start))
        })
        .collect();
    edit(&mut starts);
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

#[tokio::test]
async fn workouts_land_on_the_athletes_own_day_oldest_first() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "calendar-days").await;
    let today = toronto_today();
    let monday = monday_of(today) - Elapsed::days(7);
    // 21:00 Toronto is the next UTC day: a UTC bucket puts it a day late.
    let rows = [
        run(
            "evening",
            "strava",
            toronto_at(monday + Elapsed::days(1), 21),
        ),
        run(
            "morning",
            "strava",
            toronto_at(monday + Elapsed::days(3), 7),
        ),
        run(
            "next-week",
            "strava",
            toronto_at(monday + Elapsed::days(7), 7),
        ),
    ];
    cache(&resources, athlete.user_id, athlete.tenant, "strava", &rows).await;

    let body = calendar(
        &resources,
        &athlete.token,
        monday,
        monday + Elapsed::days(6),
    )
    .await;
    assert_eq!(
        placed(&body),
        [
            (ymd(monday + Elapsed::days(1)), "evening".to_owned()),
            (ymd(monday + Elapsed::days(3)), "morning".to_owned()),
        ]
    );
    assert_eq!(body["today"], ymd(today));
    assert_eq!(body["from"], ymd(monday));
    assert_eq!(body["to"], ymd(monday + Elapsed::days(6)));
    let row = &body["activities"][0]["activity"];
    assert_eq!(row["provider"], "strava");
    assert_eq!(row["name"], "Run evening");
    assert_eq!(row["duration_seconds"], 2_400);
}

/// Each workout carries the family a planned session pairs it with, read
/// from its sport as a plan day's `family_sport` is: a virtual ride is a
/// ride and a trail run a run, so the Plan tab pairs them with a planned
/// ride and run on the server's word; a sport outside the three reads `null`.
#[tokio::test]
async fn each_workout_carries_the_family_a_planned_session_pairs_it_with() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "calendar-family").await;
    let monday = monday_of(toronto_today()) - Elapsed::days(7);
    let workout = |id: &str, sport: SportType, day: i64| {
        ActivityBuilder::new(
            id,
            format!("Workout {id}"),
            sport,
            toronto_at(monday + Elapsed::days(day), 8),
            3_600,
            "strava",
        )
        .build()
    };
    let rows = [
        workout("zwift", SportType::VirtualRide, 0),
        workout("trail", SportType::TrailRunning, 1),
        workout("pool", SportType::Swim, 2),
        workout("walk", SportType::Walk, 3),
    ];
    cache(&resources, athlete.user_id, athlete.tenant, "strava", &rows).await;

    let body = calendar(
        &resources,
        &athlete.token,
        monday,
        monday + Elapsed::days(6),
    )
    .await;
    let families: Vec<(String, Value)> = body["activities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["activity"]["id"].as_str().unwrap().to_owned(),
                row["family_sport"].clone(),
            )
        })
        .collect();
    assert_eq!(
        families,
        [
            ("zwift".to_owned(), json!("ride")),
            ("trail".to_owned(), json!("run")),
            ("pool".to_owned(), json!("swim")),
            ("walk".to_owned(), Value::Null),
        ],
        "bug: each workout carries its plan family, a sport outside the three none: {body}"
    );
    assert!(
        body["activities"][3]
            .as_object()
            .unwrap()
            .contains_key("family_sport"),
        "bug: a workout outside the three families names none as null, never an omitted key: {body}"
    );
}

#[tokio::test]
async fn one_workout_synced_to_two_providers_is_one_entry() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "calendar-merge").await;
    let day = toronto_today() - Elapsed::days(2);
    let start = toronto_at(day, 8);
    cache(
        &resources,
        athlete.user_id,
        athlete.tenant,
        "strava",
        &[run("s-ride", "strava", start)],
    )
    .await;
    cache(
        &resources,
        athlete.user_id,
        athlete.tenant,
        "garmin",
        &[run("g-ride", "garmin", start)],
    )
    .await;

    let body = calendar(&resources, &athlete.token, day, day).await;
    assert_eq!(body["activities"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["activities"][0]["date"], ymd(day));
}

#[tokio::test]
async fn another_tenants_and_another_users_workouts_are_invisible() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "calendar-mine").await;
    let stranger = seed_athlete(&resources, "calendar-theirs").await;
    let elsewhere = TenantId::generate();
    resources
        .common
        .repos
        .tenants
        .create(&Tenant {
            id: elsewhere,
            name: "second tenant".to_owned(),
            slug: format!("second-{elsewhere}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: athlete.user_id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    let day = toronto_today() - Elapsed::days(1);
    cache(
        &resources,
        athlete.user_id,
        athlete.tenant,
        "strava",
        &[run("mine", "strava", toronto_at(day, 9))],
    )
    .await;
    cache(
        &resources,
        athlete.user_id,
        elsewhere,
        "strava",
        &[run("elsewhere", "strava", toronto_at(day, 10))],
    )
    .await;
    cache(
        &resources,
        stranger.user_id,
        stranger.tenant,
        "strava",
        &[run("theirs", "strava", toronto_at(day, 11))],
    )
    .await;

    let body = calendar(&resources, &athlete.token, day, day).await;
    assert_eq!(placed(&body), [(ymd(day), "mine".to_owned())]);
}

#[tokio::test]
async fn no_active_plan_is_null_and_a_plan_answers_its_past_and_future_weeks() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "calendar-plan").await;
    let monday = monday_of(toronto_today());
    let from = monday - Elapsed::days(14);
    let to = monday + Elapsed::days(20);

    let before = calendar(&resources, &athlete.token, from, to).await;
    assert!(before.as_object().unwrap().contains_key("plan_weeks"));
    assert!(before["plan_weeks"].is_null(), "{before}");

    seed_plan(&resources, &athlete, monday).await;
    let body = calendar(&resources, &athlete.token, from, to).await;
    let weeks = body["plan_weeks"].as_array().unwrap();
    let starts: Vec<&str> = weeks
        .iter()
        .map(|w| w["week_start"].as_str().unwrap())
        .collect();
    assert_eq!(
        starts,
        [
            ymd(monday - Elapsed::days(14)),
            ymd(monday - Elapsed::days(7)),
            ymd(monday),
            ymd(monday + Elapsed::days(7)),
            ymd(monday + Elapsed::days(14)),
        ]
    );
    let current: Vec<bool> = weeks
        .iter()
        .map(|w| w["current"].as_bool().unwrap())
        .collect();
    assert_eq!(current, [false, false, true, false, false]);
    assert_eq!(
        weeks[0]["days"][0]["workout"],
        format!("session {}", ymd(from))
    );
    assert_eq!(weeks[0]["days"][0]["duration_min"], 45);
}

/// A family day's evidence chip and relabel line reach Home's calendar in the
/// language the app asks for, resolved from the badge and purpose the save
/// stored (carnet#1495, step 3).
#[tokio::test]
async fn a_plan_days_evidence_chip_and_relabel_read_in_the_locale_asked_for() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "calendar-evidence").await;
    let monday = monday_of(toronto_today());
    seed_plan_with(&resources, &athlete, monday, |weeks| {
        let current = &mut weeks[3].1[0];
        current.template_slug = Some("vo2max_short".to_owned());
        current.envelope = Some(
            serde_json::from_value(json!({
                "findings": [], "relabelled_purpose": "threshold",
                "badge": { "status": "transposed", "basis": "Rønnestad 2015 [RCT]" }
            }))
            .expect("a stored envelope"),
        );
    })
    .await;

    let (status, body) = calendar_json(
        &resources,
        &athlete.token,
        &format!(
            "?from={}&to={}&locale=fr",
            ymd(monday),
            ymd(monday + Elapsed::days(6))
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a seven-day span with a supported locale is answered: {body}"
    );
    let day = &body["plan_weeks"][0]["days"][0];
    assert_eq!(
        day["evidence"]["label"], "Transposé d'un autre sport",
        "bug: the chip reads in the locale the app asked for: {day}"
    );
    assert_eq!(
        day["evidence"]["basis"], "Rønnestad 2015 [RCT]",
        "bug: the chip carries the studies it opens on: {day}"
    );
    assert_eq!(
        day["counts_as"], "Compte comme une séance au seuil",
        "bug: the relabel line names the purpose in that locale: {day}"
    );
    let quiet = &body["plan_weeks"][0]["days"][1];
    assert!(
        quiet.get("evidence").is_none() && quiet.get("counts_as").is_none(),
        "bug: a day no family measured carries neither: {quiet}"
    );
}

#[tokio::test]
async fn nothing_is_answered_before_history_starts() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "calendar-edge").await;
    let body = calendar(&resources, &athlete.token, toronto_today(), toronto_today()).await;
    let history_start =
        CivilDate::parse_from_str(body["history_start"].as_str().unwrap(), "%Y-%m-%d").unwrap();
    assert!(history_start < toronto_today());

    // A row the prune has not reached yet, on the day the cutoff falls in, is
    // part of a day the cache no longer holds in full.
    let partial = history_start - Elapsed::days(1);
    let rows = [
        run("partial", "strava", toronto_at(partial, 23)),
        run("kept", "strava", toronto_at(history_start, 12)),
    ];
    cache(&resources, athlete.user_id, athlete.tenant, "strava", &rows).await;
    let body = calendar(&resources, &athlete.token, partial, history_start).await;
    assert_eq!(placed(&body), [(ymd(history_start), "kept".to_owned())]);
}

/// A Garmin copy merged into another provider's workout attributes it,
/// whichever copy the merger keeps (carnet#1154), and the span says what
/// Garmin data contributed to the workouts it answers.
#[tokio::test]
async fn a_garmin_copy_attributes_its_workout_and_the_span_says_garmins_share() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "calendar-garmin").await;
    let day = toronto_today() - Elapsed::days(3);
    let start = toronto_at(day, 8);
    // The Strava copy is the longer one, so the merger keeps it.
    let strava = ActivityBuilder::new("s-run", "Run", SportType::Run, start, 2_460, "strava")
        .distance_meters(8_050.0)
        .build();
    let garmin = ActivityBuilder::new("g-run", "Run", SportType::Run, start, 2_400, "garmin")
        .source("garmin")
        .distance_meters(8_000.0)
        .build();
    cache(
        &resources,
        athlete.user_id,
        athlete.tenant,
        "strava",
        &[strava],
    )
    .await;
    cache(
        &resources,
        athlete.user_id,
        athlete.tenant,
        "garmin",
        &[garmin],
    )
    .await;

    let body = calendar(&resources, &athlete.token, day, day).await;
    assert_eq!(body["activities"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(
        body["activities"][0]["activity"]["attribution"], "Garmin",
        "{body}"
    );
    assert_eq!(body["garmin_contribution"], "sole", "{body}");

    let other_day = day + Elapsed::days(1);
    cache(
        &resources,
        athlete.user_id,
        athlete.tenant,
        "strava",
        &[run("phone", "strava", toronto_at(other_day, 8))],
    )
    .await;
    let body = calendar(&resources, &athlete.token, day, other_day).await;
    assert_eq!(body["garmin_contribution"], "part", "{body}");
    let body = calendar(&resources, &athlete.token, other_day, other_day).await;
    assert_eq!(body["garmin_contribution"], Value::Null, "{body}");
}

#[tokio::test]
async fn a_span_longer_than_six_weeks_or_reversed_is_refused() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = seed_athlete(&resources, "calendar-span").await;
    let from = toronto_today();
    let (status, _) = calendar_json(
        &resources,
        &athlete.token,
        &format!("?from={}&to={}", ymd(from), ymd(from + Elapsed::days(42))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = calendar_json(
        &resources,
        &athlete.token,
        &format!("?from={}&to={}", ymd(from), ymd(from - Elapsed::days(1))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) =
        calendar_json(&resources, &athlete.token, "?from=2026-02-30&to=2026-03-01").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// The zone `time_zone` names is the zone `today` was computed in: reading
/// `today` back through it, for the account's stored zone, a zone a day
/// ahead of Toronto and the UTC fallback of an account with none (carnet#1891).
#[tokio::test]
async fn the_answer_names_the_zone_its_today_is_computed_in() {
    const KIRITIMATI: &str = "Pacific/Kiritimati";
    let resources = common::create_test_server_resources().await.unwrap();
    let toronto = seed_athlete(&resources, "calendar-zone-toronto").await;
    let ahead = seed_athlete(&resources, "calendar-zone-ahead").await;
    resources
        .common
        .repos
        .users
        .set_timezone(ahead.user_id, KIRITIMATI)
        .await
        .unwrap();
    let unset = seed_athlete(&resources, "calendar-zone-unset").await;
    resources
        .common
        .repos
        .users
        .set_timezone(unset.user_id, "")
        .await
        .unwrap();

    for (athlete, zone_name) in [(&toronto, TORONTO), (&ahead, KIRITIMATI), (&unset, "UTC")] {
        let day = toronto_today();
        let body = calendar(&resources, &athlete.token, day, day).await;
        assert_eq!(body["time_zone"], zone_name, "{body}");
        let zone = body["time_zone"].as_str().unwrap().parse::<Zone>().unwrap();
        assert_eq!(
            body["today"],
            ymd(zone.date_at(Timestamp::now())),
            "today must be the date in time_zone: {body}"
        );
    }
}
