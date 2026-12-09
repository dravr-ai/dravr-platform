// ABOUTME: The plan.self.* notify events of the self-coached athlete's Plan tab, each pinned at its emit site (carnet#1845)
// ABOUTME: Once per saved write with its fields and the client's origin; nothing on a refused or unchanged one, but a refused send

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1845. Every write the athlete makes on their own plan from their
//! Plan tab is reported once it lands, as the `plan.self.*` event the
//! contremaitre catalogue names, with the athlete's raw ids, kinds, counts
//! and causes. A write that is refused or changes nothing reports nothing,
//! except the send review and the send, whose refusal is reported with its
//! reason code. Each suite drives the routes a client calls and reads the
//! `notify` events the handler emitted on the test's own thread.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::http::StatusCode;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_core::constants::oauth::providers::INTERVALS_ICU;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_database::repositories::{PlanChangeKind, PlanChangeSource};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_memory::training_plans::PlannedDay;
use pierre_services::coach_plan_draft::CoachDraftTarget;
use pierre_services::plan_change_history::{record_plan_change, PlanChange};
use pierre_tool_runtime::context::{TurnAsk, TURN_ASK};
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalToolExecutor};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::coach_session_editor_route_test::{
    day_of, monday as coach_monday, week as coach_week, ymd, Fixture as CoachFixture,
};
use crate::common;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::notify_capture::{capture_notify, named, only, CapturedEvents, NotifyEvent};
use crate::own_plan_routes_test::{easy, expect, live_week, monday, on, session, Fixture};
use crate::workout_push_test::{connect_intervals_icu, serving_intervals_at, stub_live};

const ADDED: &str = "plan.self.session_added";
const CHANGED: &str = "plan.self.session_changed";
const MOVED: &str = "plan.self.session_moved";
const CALL: &str = "plan.self.call_set";
const PROPOSED: &str = "plan.self.proposal_made";
const ANSWERED: &str = "plan.self.proposal_answered";
const REVIEWED: &str = "plan.self.send_reviewed";
const SENT: &str = "plan.self.sent";

/// The workout a coach drafts over the athlete's week.
const COACH_TEMPO: &str = "coach-drafted tempo";

/// A family the catalogue builds a ride from.
fn vo2_ride() -> Value {
    json!({ "family": "vo2max_short", "sport": "ride" })
}

/// Assert `event` carries the fixture athlete's raw ids, as every product
/// event does.
fn assert_athletes(fx: &Fixture, event: &NotifyEvent) {
    assert_eq!(
        event.field("user_id"),
        fx.athlete.id.to_string(),
        "bug: {} names the athlete by their raw id",
        event.event
    );
    assert_eq!(
        event.field("tenant_id"),
        fx.athlete.tenant.to_string(),
        "bug: {} names the athlete's tenant by its raw id",
        event.event
    );
}

/// The one event named `name` emitted since `seen` of them were.
fn next(events: &CapturedEvents, name: &str, seen: usize) -> NotifyEvent {
    let all = named(events, name);
    assert_eq!(
        all.len(),
        seen + 1,
        "expected exactly one new `{name}` after {seen}, saw {:?}",
        events
            .events()
            .iter()
            .map(|event| event.event.clone())
            .collect::<Vec<_>>()
    );
    all.into_iter().last().unwrap()
}

/// How many days after the athlete's today `date` falls.
fn days_ahead(date: &str) -> String {
    let date: CivilDate = date.parse().unwrap();
    (date - Timestamp::now().utc_date()).num_days().to_string()
}

#[tokio::test]
async fn an_add_reports_where_it_came_from_and_a_refused_add_reports_nothing() {
    let fx = Fixture::new().await;
    let (events, _guard) = capture_notify();

    let mut body = easy("Easy 40");
    body["origin"] = json!("idea");
    let (status, answer) = fx.add(&on(2), body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let added = only(&events, ADDED);
    assert_athletes(&fx, &added);
    assert_eq!(
        added.field("origin"),
        "idea",
        "bug: an add reports the origin its client named"
    );
    assert_eq!(
        added.field("source"),
        "hand",
        "bug: a session written by hand is added from the hand"
    );
    assert_eq!(
        added.field("sport_family"),
        "run",
        "bug: an add reports its session's family"
    );
    assert_eq!(
        added.field("started_plan"),
        "true",
        "bug: the first session added lays the athlete's first plan"
    );
    assert_eq!(
        added.field("days_ahead"),
        days_ahead(&on(2)),
        "bug: an add reports how far after the athlete's today its date falls"
    );

    // No origin: unstated. A rest entry has no family.
    let (status, answer) = fx.add(&on(4), json!({ "day": { "rest": true } })).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let rest = next(&events, ADDED, 1);
    assert_eq!(
        rest.field("origin"),
        "unstated",
        "bug: an add naming no origin reads as unstated"
    );
    assert_eq!(
        rest.field("source"),
        "rest",
        "bug: a rest entry is added as rest"
    );
    assert_eq!(
        rest.field("sport_family"),
        "none",
        "bug: a rest entry has no family"
    );
    assert_eq!(
        rest.field("started_plan"),
        "false",
        "bug: an add onto a plan already laid starts none"
    );

    // A word this server does not know is unstated, never a refusal; a build
    // from a family is reported as one, with its sport's family.
    let (status, answer) = fx
        .add(
            &on(5),
            json!({ "build": vo2_ride(), "origin": "calendar_widget" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let built = next(&events, ADDED, 2);
    assert_eq!(
        built.field("origin"),
        "unstated",
        "bug: an origin this server does not know reads as unstated"
    );
    assert_eq!(
        built.field("source"),
        "family",
        "bug: a session built from a family is added from one"
    );
    assert_eq!(
        built.field("sport_family"),
        "ride",
        "bug: a family build reports its sport's family"
    );

    // Each origin a client names reads as itself.
    for (n, origin) in ["idea_dropped", "idea_edited", "day_sheet"]
        .into_iter()
        .enumerate()
    {
        let mut body = easy(&format!("Strides {n}"));
        body["origin"] = json!(origin);
        let (status, answer) = fx.add(&on(3), body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(
            next(&events, ADDED, 3 + n).field("origin"),
            origin,
            "bug: the origin {origin} reads as itself"
        );
    }

    // Refused adds report nothing.
    let two_days_ago = (Timestamp::now().utc_date() - Elapsed::days(2)).to_string();
    let (status, refused) = fx.add(&two_days_ago, easy("Too late")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(
        named(&events, ADDED).len(),
        6,
        "bug: a refused add was reported"
    );
}

/// An add of `body` on `date`, answered with its status and raw body: a body
/// the route cannot read is refused in plain text, not JSON.
async fn add_raw(fx: &Fixture, date: &str, body: &Value) -> (StatusCode, String) {
    let resp = AxumTestRequest::post(&format!("/api/me/plan/days/{date}/sessions?locale=en"))
        .header("authorization", &fx.athlete.auth)
        .json(body)
        .send(ChatRoutes::routes(Arc::clone(&fx.res)))
        .await;
    (resp.status_code(), resp.body_text())
}

#[tokio::test]
async fn an_add_naming_both_sessions_or_neither_is_refused_and_reports_nothing() {
    let fx = Fixture::new().await;
    fx.lay_season(&live_week()).await;
    let (events, _guard) = capture_notify();

    let mut both = easy("Easy 40");
    both["build"] = vo2_ride();
    both["origin"] = json!("idea");
    let neither = json!({ "origin": "idea" });
    for (what, body) in [("both", both), ("neither", neither)] {
        let (status, refused) = add_raw(&fx, &on(3), &body).await;
        assert!(
            status.is_client_error(),
            "bug: an add body naming {what} of `build` and `day` is refused, got {status}: {refused}"
        );
        assert!(
            refused.contains("exactly one of `build` or `day`"),
            "bug: the refusal of an add naming {what} says what the body must name: {refused}"
        );
    }
    assert_eq!(
        named(&events, ADDED).len(),
        0,
        "bug: a refused add body was reported"
    );
    let thursday = on(3);
    let weeks = fx.live_weeks().await;
    let written: Vec<&PlannedDay> = weeks
        .iter()
        .flat_map(|week| &week.days)
        .filter(|day| day.date == thursday)
        .collect();
    assert!(
        written.is_empty(),
        "bug: a refused add body wrote a session: {written:?}"
    );
}

#[tokio::test]
async fn each_change_reports_its_kind_and_family_and_a_refused_one_nothing() {
    let fx = Fixture::new().await;
    fx.lay_season(&live_week()).await;
    let (events, _guard) = capture_notify();
    let changed = |seen: usize| next(&events, CHANGED, seen);

    // Wednesday's easy run rewritten by hand, then put back.
    let (status, body) = fx
        .hand(
            &on(2),
            0,
            json!({ "expect": expect("Easy 45"), "day": {
                "rest": false, "sport": "run", "workout": "Easy 30", "duration_min": 30,
                "intensity": "Z1",
            } }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let hand = changed(0);
    assert_athletes(&fx, &hand);
    assert_eq!(
        hand.field("change"),
        "hand",
        "bug: a session rewritten by hand is a hand change"
    );
    assert_eq!(
        hand.field("sport_family"),
        "run",
        "bug: a hand change reports the family of the session written"
    );

    let (status, body) = fx
        .day_post(&on(2), 0, "restore", json!({ "expect": expect("Easy 30") }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let undone = changed(1);
    assert_eq!(
        undone.field("change"),
        "undo_edit",
        "bug: putting an edited session back is an undo of the edit"
    );
    assert_eq!(
        undone.field("sport_family"),
        "run",
        "bug: an undo of an edit reports the family of the session put back"
    );

    let (status, refused) = fx
        .day_post(&on(2), 0, "restore", json!({ "expect": expect("Easy 45") }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(
        named(&events, CHANGED).len(),
        2,
        "bug: a refused restore was reported"
    );

    // Friday's long run made a rest entry.
    let (status, body) = fx
        .hand(
            &on(4),
            0,
            json!({ "expect": expect("Long 90"), "day": { "rest": true } }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rest = changed(2);
    assert_eq!(
        rest.field("change"),
        "rest",
        "bug: a session made a rest entry is a rest change"
    );
    assert_eq!(
        rest.field("sport_family"),
        "none",
        "bug: a rest entry has no family"
    );

    // Tuesday's tempo rebuilt as a ride from a family.
    let (status, body) = fx
        .write(
            AxumTestRequest::put(&format!("/api/me/plan/days/{}/0", on(1)))
                .json(&json!({ "expect": expect("Tempo 40"), "build": vo2_ride() })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let family = changed(3);
    assert_eq!(
        family.field("change"),
        "family",
        "bug: a session rebuilt from a family is a family change"
    );
    assert_eq!(
        family.field("sport_family"),
        "ride",
        "bug: a family change reports the family of the session built"
    );

    // A second session on Wednesday removed; the date's last never is.
    let (status, body) = fx.add(&on(2), easy("Strides 20")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = fx
        .day_post(
            &on(2),
            1,
            "remove",
            json!({ "expect": expect("Strides 20") }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let removed = changed(4);
    assert_eq!(
        removed.field("change"),
        "removed",
        "bug: a session taken out is a removal"
    );
    assert_eq!(
        removed.field("sport_family"),
        "run",
        "bug: a removal reports the family of the session taken out"
    );
    let (status, refused) = fx
        .day_post(&on(2), 0, "remove", json!({ "expect": expect("Easy 45") }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(
        named(&events, CHANGED).len(),
        5,
        "bug: a refused remove was reported"
    );

    // A session the athlete added, taken out with « Annuler ».
    let (status, body) = fx.add(&on(3), easy("Shakeout 20")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = fx
        .day_post(
            &on(3),
            0,
            "restore",
            json!({ "expect": expect("Shakeout 20") }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let undo_add = changed(5);
    assert_eq!(
        undo_add.field("change"),
        "undo_add",
        "bug: « Annuler » on a session the athlete added is an undo of the add"
    );
    assert_eq!(
        undo_add.field("sport_family"),
        "run",
        "bug: an undo of an add reports the family of the session taken out"
    );

    // Written by hand with the rest sport, Wednesday's run is stored as a rest
    // entry, and reported as what is stored.
    let (status, body) = fx
        .hand(
            &on(2),
            0,
            json!({ "expect": expect("Easy 45"), "day": {
                "rest": false, "sport": "rest", "workout": "Day off",
            } }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rest_sport = changed(6);
    assert_eq!(
        rest_sport.field("change"),
        "rest",
        "bug: a session written with the rest sport is stored as a rest entry, so is a rest change"
    );
    assert_eq!(
        rest_sport.field("sport_family"),
        "none",
        "bug: a session stored as a rest entry has no family"
    );
}

#[tokio::test]
async fn a_move_reports_its_origin_and_shift_and_a_refused_move_nothing() {
    let fx = Fixture::new().await;
    fx.lay_season(&live_week()).await;
    let (events, _guard) = capture_notify();
    let move_to = |to: String, origin: Option<&str>| {
        let mut body = json!({ "expect": expect("Tempo 40"), "to_date": to });
        if let Some(origin) = origin {
            body["origin"] = json!(origin);
        }
        body
    };

    let (status, body) = fx
        .day_post(&on(1), 0, "move", move_to(on(3), Some("drag")))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let dragged = only(&events, MOVED);
    assert_athletes(&fx, &dragged);
    assert_eq!(
        dragged.field("origin"),
        "drag",
        "bug: a move reports the origin its client named"
    );
    assert_eq!(
        dragged.field("days_shifted"),
        "2",
        "bug: a move reports how many days it shifted the session"
    );
    assert_eq!(
        dragged.field("sport_family"),
        "run",
        "bug: a move reports the family of the session moved"
    );

    // Refused moves report nothing: a session that moved, its own date.
    let (status, refused) = fx
        .day_post(&on(1), 0, "move", move_to(on(5), Some("drag")))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (status, refused) = fx
        .day_post(&on(3), 0, "move", move_to(on(3), Some("sheet")))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(
        named(&events, MOVED).len(),
        1,
        "bug: a refused move was reported"
    );

    // Brought forward with no origin: unstated, a negative shift.
    let (status, body) = fx.day_post(&on(3), 0, "move", move_to(on(1), None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let back = next(&events, MOVED, 1);
    assert_eq!(
        back.field("origin"),
        "unstated",
        "bug: a move naming no origin reads as unstated"
    );
    assert_eq!(
        back.field("days_shifted"),
        "-2",
        "bug: a session brought forward shifts by a negative count"
    );

    // Moved by the editor to an empty Saturday, then back with the toast.
    for (n, origin) in ["sheet", "undo"].into_iter().enumerate() {
        let (from, to) = if n == 0 {
            (on(1), on(5))
        } else {
            (on(5), on(1))
        };
        let (status, body) = fx
            .day_post(&from, 0, "move", move_to(to, Some(origin)))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            next(&events, MOVED, 2 + n).field("origin"),
            origin,
            "bug: the origin {origin} reads as itself"
        );
    }
}

/// A run whose stored envelope says where its evidence stands.
fn session_with(date: &str, workout: &str, envelope: &Value) -> PlannedDay {
    serde_json::from_value(json!({
        "date": date, "sport": "run", "workout": workout, "duration_min": 45,
        "intensity": "Z2", "envelope": envelope,
    }))
    .unwrap()
}

async fn call(fx: &Fixture, date: &str, make: bool, workout: &str) -> (StatusCode, Value) {
    fx.write(
        AxumTestRequest::put(&format!("/api/me/plan/days/{date}/0/call?locale=en"))
            .json(&json!({ "on": make, "expect": expect(workout) })),
    )
    .await
}

#[tokio::test]
async fn a_call_reports_where_the_evidence_stands_and_an_unchanged_call_nothing() {
    let fx = Fixture::new().await;
    let finding = json!({
        "code": "cycle_mean_floor", "action": "warn", "message": "English, for the model."
    });
    fx.lay_season(&[
        session_with(&on(1), "Tempo 40", &json!({ "findings": [finding] })),
        session_with(
            &on(2),
            "Easy 45",
            &json!({ "findings": [], "badge": { "status": "convention" } }),
        ),
        session(&on(4), "Long 90"),
    ])
    .await;
    let (events, _guard) = capture_notify();

    let (status, body) = call(&fx, &on(1), true, "Tempo 40").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let outside = only(&events, CALL);
    assert_athletes(&fx, &outside);
    assert_eq!(
        outside.field("made"),
        "true",
        "bug: a call made is made true"
    );
    assert_eq!(
        outside.field("reason"),
        "outside",
        "bug: a session outside its family's evidence is reported so"
    );

    // Making it again changes nothing, so nothing is reported.
    let (status, body) = call(&fx, &on(1), true, "Tempo 40").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        named(&events, CALL).len(),
        1,
        "bug: an unchanged call was reported"
    );

    let (status, body) = call(&fx, &on(2), true, "Easy 45").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        next(&events, CALL, 1).field("reason"),
        "convention",
        "bug: a session resting on coaching convention is reported so"
    );

    let (status, body) = call(&fx, &on(4), true, "Long 90").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        next(&events, CALL, 2).field("reason"),
        "none",
        "bug: a session whose evidence says nothing is reported with no reason"
    );
    let (status, body) = call(&fx, &on(4), false, "Long 90").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let off = next(&events, CALL, 3);
    assert_eq!(
        off.field("made"),
        "false",
        "bug: a call taken off is made false"
    );
    assert_eq!(
        off.field("reason"),
        "none",
        "bug: a call taken off reports where the session's evidence stands"
    );

    // A session that moved is refused, and reports nothing.
    let (status, refused) = call(&fx, &on(4), true, "Long 120").await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(
        named(&events, CALL).len(),
        4,
        "bug: a refused call was reported"
    );
}

/// The agent's unasked save that proposed `dates`, as its history records it.
async fn agent_proposal_recorded(fx: &Fixture, dates: &[String]) {
    let dates: Vec<CivilDate> = dates.iter().map(|date| date.parse().unwrap()).collect();
    let target = CoachDraftTarget::own(fx.athlete.tenant, fx.athlete.id);
    let change = PlanChange {
        source: PlanChangeSource::Agent,
        kind: PlanChangeKind::AgentDraft,
        dates: &dates,
    };
    record_plan_change(fx.repos(), &target, change).await;
}

async fn answer(fx: &Fixture, date: &str, answer: &str) -> (StatusCode, Value) {
    fx.write(AxumTestRequest::post(&format!(
        "/api/me/plan/proposals/dates/{date}/{answer}"
    )))
    .await
}

#[tokio::test]
async fn answering_a_proposal_reports_it_once_and_a_date_proposing_nothing_reports_nothing() {
    let fx = Fixture::new().await;
    fx.lay_season(&live_week()).await;
    // Unasked, the agent moves Tuesday's tempo to Thursday and rewrites
    // Wednesday.
    fx.agent_proposes(&[
        session(&on(2), "Hills 45"),
        session(&on(3), "Tempo 40"),
        session(&on(4), "Long 90"),
    ])
    .await;
    agent_proposal_recorded(&fx, &[on(1), on(2), on(3)]).await;
    let (events, _guard) = capture_notify();

    let (status, body) = answer(&fx, &on(3), "accept").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let accepted = only(&events, ANSWERED);
    assert_athletes(&fx, &accepted);
    assert_eq!(
        accepted.field("answer"),
        "accepted",
        "bug: an accepted proposal is answered accepted"
    );
    assert_eq!(
        accepted.field("dates"),
        "2",
        "bug: an accepted move covers both its dates"
    );
    assert_eq!(
        accepted.field("minutes_open"),
        "0",
        "bug: the minutes since the agent's save that proposed it are reported"
    );

    // The move is accepted: its other date proposes nothing now.
    let (status, body) = answer(&fx, &on(1), "accept").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        named(&events, ANSWERED).len(),
        1,
        "bug: a date proposing nothing reported an answer"
    );

    let (status, body) = answer(&fx, &on(2), "refuse").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let refused = next(&events, ANSWERED, 1);
    assert_eq!(
        refused.field("answer"),
        "refused",
        "bug: a refused proposal is answered refused"
    );
    assert_eq!(
        refused.field("dates"),
        "1",
        "bug: a refused rewrite covers its one date"
    );
    assert_eq!(
        refused.field("minutes_open"),
        "0",
        "bug: the minutes since the agent's save that proposed it are reported"
    );

    let (status, body) = answer(&fx, &on(2), "refuse").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        named(&events, ANSWERED).len(),
        2,
        "bug: refusing a date that proposes nothing reported an answer"
    );
}

#[tokio::test]
async fn a_proposal_the_history_does_not_hold_is_answered_with_no_minutes_open() {
    let fx = Fixture::new().await;
    fx.lay_season(&live_week()).await;
    fx.agent_proposes(&[
        session(&on(1), "Tempo 40"),
        session(&on(2), "Hills 45"),
        session(&on(4), "Long 90"),
    ])
    .await;
    let (events, _guard) = capture_notify();

    let (status, body) = answer(&fx, &on(2), "accept").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let accepted = only(&events, ANSWERED);
    assert_eq!(
        accepted.field("dates"),
        "1",
        "bug: an accepted rewrite covers its one date"
    );
    assert!(
        !accepted.fields.contains_key("minutes_open"),
        "bug: minutes open were reported for a proposal no saved change names: {:?}",
        accepted.fields
    );
}

/// `save_training_plan` as the athlete's agent calls it in a chat turn,
/// answering the athlete's message `asked`, or a prompt the platform composed
/// with none.
async fn agent_saves(fx: &Fixture, asked: Option<&str>, params: Value) -> Value {
    let turn = format!("plan-self-{}", Uuid::new_v4());
    let ask = TurnAsk {
        turn_id: turn.clone(),
        user_message_id: asked.map(str::to_owned),
        asked_privately: false,
    };
    let executor = TURN_ASK.sync_scope(Some(ask), || {
        UniversalToolExecutor::new(Arc::<ServerContext>::clone(&fx.res))
            .with_scopes(OAuthScope::self_grant())
            .with_turn_token(turn)
    });
    let saved = executor
        .execute_tool(UniversalRequest {
            tool_name: "save_training_plan".to_owned(),
            parameters: params,
            user_id: fx.athlete.id.to_string(),
            protocol: "chat".to_owned(),
            tenant_id: Some(fx.athlete.tenant.to_string()),
        })
        .await
        .unwrap();
    assert!(
        saved.success,
        "fixture: the agent's save succeeds: {:?}",
        saved.error
    );
    saved.result.unwrap()
}

/// The week of [`monday`] as the agent saves it: Wednesday rewritten and a
/// Thursday added over the live week.
fn agents_week() -> Value {
    let day = |date: String, workout: &str| {
        json!({ "date": date, "sport": "run", "workout": workout, "duration_min": 45,
                "intensity": "Z2" })
    };
    json!({ "weeks": [{
        "week_start": monday().to_string(),
        "focus": "",
        "days": [
            day(on(1), "Tempo 40"),
            day(on(2), "Hills 45"),
            day(on(3), "Strides 30"),
            day(on(4), "Long 90"),
        ],
    }] })
}

#[tokio::test]
async fn an_unasked_save_of_the_athletes_agent_is_reported_as_its_proposal() {
    let fx = Fixture::new().await;
    fx.lay_season(&live_week()).await;
    let (events, _guard) = capture_notify();

    let saved = agent_saves(&fx, None, agents_week()).await;
    assert_eq!(
        saved["draft"], true,
        "fixture: the unasked save is proposed: {saved}"
    );
    let proposed = only(&events, PROPOSED);
    assert_athletes(&fx, &proposed);
    assert_eq!(
        proposed.field("dates"),
        "2",
        "bug: the proposal counts the dates the save changed"
    );

    // The same save again changes no date of the overlay: no proposal.
    let saved = agent_saves(&fx, None, agents_week()).await;
    assert_eq!(
        saved["draft"], true,
        "fixture: the repeated unasked save is proposed: {saved}"
    );
    assert_eq!(
        named(&events, PROPOSED).len(),
        1,
        "bug: an unasked save that changed no date was reported as a proposal"
    );

    // A save the athlete asked for lands live, and is no proposal.
    let saved = agent_saves(&fx, Some("athlete-message"), agents_week()).await;
    assert!(
        saved.get("draft").is_none(),
        "fixture: the asked-for save is live: {saved}"
    );
    assert_eq!(
        named(&events, PROPOSED).len(),
        1,
        "bug: a save the athlete asked for was reported as a proposal"
    );
}

#[tokio::test]
async fn a_coachs_save_into_their_draft_is_no_proposal_of_the_athletes_agent() {
    let fx = CoachFixture::new(true).await;
    let (events, _guard) = capture_notify();

    let drafted = fx
        .coach_saves(json!({ "weeks": [coach_week(coach_monday(1), COACH_TEMPO)] }))
        .await;
    assert_eq!(
        drafted["draft"], true,
        "fixture: the coach's save from their thread drafts the athlete's plan: {drafted}"
    );
    // The draft changed the week's dates: only whose draft it is keeps it from
    // being a proposal.
    let plan = fx.get_plan().await;
    assert_eq!(
        day_of(&plan["draft"], &ymd(coach_monday(1)))["workout"],
        COACH_TEMPO,
        "fixture: the coach's draft rewrote the athlete's week: {plan}"
    );
    assert_eq!(
        named(&events, PROPOSED).len(),
        0,
        "bug: a coach's save into their draft was reported as the athlete's agent's proposal"
    );
}

#[tokio::test]
async fn a_refused_review_and_send_are_reported_with_their_reason_code() {
    let fx = Fixture::new().await;
    fx.lay_season(&live_week()).await;
    let (events, _guard) = capture_notify();

    let (status, body) = fx
        .write(AxumTestRequest::post("/api/me/plan/send/review"))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let reviewed = only(&events, REVIEWED);
    assert_athletes(&fx, &reviewed);
    assert_eq!(
        reviewed.field("outcome"),
        "no_calendar",
        "bug: a refused review reports its reason code"
    );
    assert_eq!(
        reviewed.field("provider"),
        "none",
        "bug: a refused review names no provider"
    );
    assert_eq!(
        reviewed.field("count"),
        "0",
        "bug: a refused review counts no date to send"
    );
    assert_eq!(
        reviewed.field("edited_on_provider"),
        "0",
        "bug: a refused review counts no date edited on the calendar"
    );

    let (status, body) = fx
        .write(AxumTestRequest::post("/api/me/plan/send").json(&json!({})))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let sent = only(&events, SENT);
    assert_athletes(&fx, &sent);
    assert_eq!(
        sent.field("outcome"),
        "no_calendar",
        "bug: a refused send reports its reason code"
    );
    assert_eq!(
        sent.field("provider"),
        "none",
        "bug: a refused send names no provider"
    );
    for count in [
        "created",
        "updated",
        "removed",
        "skipped",
        "replaced",
        "failed",
        "pending_after",
    ] {
        assert_eq!(
            sent.field(count),
            "0",
            "bug: a refused send counts no {count}"
        );
    }
    assert_eq!(
        sent.field("failure"),
        "none",
        "bug: a refused send names no failure"
    );
}

/// The distinct dates of a pending send's entries.
fn pending_dates(pending: &Value) -> usize {
    pending["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["date"].as_str().unwrap().to_owned())
        .collect::<BTreeSet<String>>()
        .len()
}

#[tokio::test]
async fn a_review_and_a_send_are_reported_with_what_they_found_and_did() {
    common::init_server_config();
    common::init_test_http_clients();
    let stub = stub_live(4100).await;
    let mut fx = Fixture::new().await;
    fx.res = serving_intervals_at(&fx.res, &stub.base_url);
    connect_intervals_icu(fx.res.as_ref(), fx.athlete.id, fx.athlete.tenant)
        .await
        .unwrap();
    fx.lay_season(&live_week()).await;
    let (events, _guard) = capture_notify();

    let (status, review) = fx
        .write(AxumTestRequest::post("/api/me/plan/send/review"))
        .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    let reviewed = only(&events, REVIEWED);
    assert_athletes(&fx, &reviewed);
    assert_eq!(
        reviewed.field("outcome"),
        "ready",
        "bug: a review that answered is ready"
    );
    assert_eq!(
        reviewed.field("provider"),
        INTERVALS_ICU,
        "bug: a review names the calendar the send would write"
    );
    assert_eq!(
        reviewed.field("count"),
        review["count"].to_string(),
        "bug: the review reports the N of « Envoyer (N) »: {review}"
    );
    assert_ne!(
        reviewed.field("count"),
        "0",
        "fixture: the send has dates to change"
    );
    assert_eq!(
        reviewed.field("edited_on_provider"),
        "0",
        "bug: no date was edited on the calendar"
    );

    let (status, sent_body) = fx
        .write(AxumTestRequest::post("/api/me/plan/send").json(&json!({})))
        .await;
    assert_eq!(status, StatusCode::OK, "{sent_body}");
    let sent = only(&events, SENT);
    assert_athletes(&fx, &sent);
    assert_eq!(
        sent.field("outcome"),
        "sent",
        "bug: a send where nothing failed is sent: {sent_body}"
    );
    assert_eq!(
        sent.field("provider"),
        INTERVALS_ICU,
        "bug: a send names the calendar it wrote"
    );
    assert_eq!(
        sent.field("created"),
        sent_body["report"]["created"].to_string(),
        "bug: the send reports the entries it created: {sent_body}"
    );
    assert_ne!(
        sent.field("created"),
        "0",
        "fixture: the send created entries"
    );
    for count in ["updated", "removed", "skipped", "replaced", "failed"] {
        assert_eq!(
            sent.field(count),
            "0",
            "bug: a first send of new entries counts no {count}: {sent_body}"
        );
    }
    assert_eq!(
        sent.field("failure"),
        "none",
        "bug: a send where nothing failed names no failure"
    );
    assert_eq!(
        sent.field("pending_after"),
        pending_dates(&sent_body["pending_send"]).to_string(),
        "bug: the send reports how many dates are still pending: {sent_body}"
    );
}
