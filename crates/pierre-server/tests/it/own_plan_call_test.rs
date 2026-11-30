// ABOUTME: PUT /api/me/plan/days/{date}/{n}/call — the athlete's own call on a session of their live plan, « C'est mon choix »
// ABOUTME: Pins the mark without an edit, the answer, the refusals that write nothing, the history, and how their agent reads it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1841. A self-coached athlete keeps a session of their own plan as
//! their choice, knowing where its evidence stands. The call lands on their
//! live plan at once, marks no edit, is recorded as theirs, and reads to
//! their agent and to their coach as the athlete's call, never a coach's.
//! Plans are seeded through the repository's own saves; every assertion
//! reads the wire a client parses, the stored week, or the prompt block the
//! agent reads.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use axum::http::StatusCode;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::TrainingCatalogueRegistry;
use pierre_memory::training_plans::CoachCall;
use pierre_services::agent_package::PackagedCatalogue;
use pierre_services::plan_fueling::FuelingDisclosure;
use pierre_services::training_plan_render::render_training_plan_block;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::coach_session_editor_route_test::{
    athletes_session, day_of, monday as coach_monday, ymd, Fixture as CoachFixture,
};
use crate::helpers::axum_test::AxumTestRequest;
use crate::own_plan_routes_test::{expect, live_week, monday, on, session, Fixture};

/// `PUT /api/me/plan/days/{date}/0/call`: the call on the date's first
/// session made (`make`) or taken off, the session named as the card showed
/// it (`workout`).
async fn call(fx: &Fixture, date: &str, make: bool, workout: &str) -> (StatusCode, Value) {
    fx.request(
        AxumTestRequest::put(&format!("/api/me/plan/days/{date}/0/call?locale=en"))
            .json(&json!({ "on": make, "expect": expect(workout) })),
    )
    .await
}

/// The entries a plan card shows on `date`, in order.
fn days_on<'card>(card: &'card Value, date: &str) -> Vec<&'card Value> {
    card["weeks"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|week| week["days"].as_array().into_iter().flatten())
        .filter(|day| day["date"] == date)
        .collect()
}

/// The first entry a plan card shows on `date`.
fn first_on<'card>(card: &'card Value, date: &str) -> &'card Value {
    days_on(card, date)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("fixture: the card shows {date}: {card}"))
}

/// The athlete's own history, newest first: each change's kind, source and
/// dates.
async fn history(fx: &Fixture) -> Vec<(String, String, Vec<String>)> {
    let (status, body) = fx
        .request(AxumTestRequest::get("/api/me/plan/history"))
        .await;
    assert_eq!(status, StatusCode::OK, "fixture: the history reads: {body}");
    body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| {
            let dates: Vec<String> = event["dates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|date| date.as_str().unwrap().to_owned())
                .collect();
            (
                event["kind"].as_str().unwrap().to_owned(),
                event["source"].as_str().unwrap().to_owned(),
                dates,
            )
        })
        .collect()
}

/// The plan block the athlete's agent reads in its prompt, rendered over
/// their stored live plan on the Monday of its week.
async fn plan_block(fx: &Fixture) -> String {
    let tenant = fx.athlete.tenant.to_string();
    let user = fx.athlete.id.to_string();
    let plan = fx
        .repos()
        .training_plans
        .get_active_plan(&tenant, &user)
        .await
        .unwrap()
        .expect("fixture: the athlete has a live plan");
    let weeks = fx.live_weeks().await;
    render_training_plan_block(
        &plan,
        &weeks,
        monday(),
        &PackagedCatalogue::catalogue_only(&TrainingCatalogueRegistry::new()),
        &FuelingDisclosure::Shown,
    )
    .expect("fixture: a live plan renders its block")
}

/// The call the athlete's agent reads on `date` with `get_training_plan`:
/// who made it, or `null` with none.
fn call_by(read: &Value, date: &str) -> Value {
    read["weeks"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|week| week["days"].as_array().into_iter().flatten())
        .find(|day| day["date"] == date)
        .map_or_else(
            || panic!("fixture: the agent reads {date}: {read}"),
            |day| day["coach_call"]["by"].clone(),
        )
}

/// The athlete's call marks their session on the live plan at once and marks
/// no edit; the write answers the plan as `GET /api/me/plan` reads it; the
/// same call again writes nothing; taken off, the mark goes. Each write that
/// lands is one `coach_call` change of the athlete's, on its date, and the
/// overlay of their agent's proposals is rebased without a new proposal.
#[tokio::test]
async fn the_athletes_call_marks_their_live_session_without_an_edit_and_is_recorded_as_theirs() {
    let fx = Fixture::new().await;
    fx.lay_season(&live_week()).await;
    // Unasked, the agent proposes a longer Friday.
    fx.agent_proposes(&[
        session(&on(1), "Tempo 40"),
        session(&on(2), "Easy 45"),
        session(&on(4), "Long 120"),
    ])
    .await;
    let wednesday = on(2);

    // Taking off a call nobody made writes nothing.
    let before = fx.plan().await;
    let (status, untouched) = call(&fx, &wednesday, false, "Easy 45").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a call already off answers the plan as it stands: {untouched}"
    );
    assert_eq!(
        untouched, before,
        "bug: a call already off changed the plan"
    );
    assert!(
        history(&fx).await.is_empty(),
        "bug: a call already off was recorded"
    );

    let (status, called) = call(&fx, &wednesday, true, "Easy 45").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the athlete makes their call on a session: {called}"
    );
    assert_eq!(
        fx.plan().await,
        called,
        "bug: the write's answer is not the plan as GET /api/me/plan reads it"
    );
    let day = first_on(&called["live"], &wednesday);
    assert_eq!(
        day["athlete_call"], true,
        "bug: the live card marks the session the athlete's own call: {day}"
    );
    assert!(
        day.get("coach_call").is_none(),
        "bug: the athlete's own call badges as a coach's: {day}"
    );
    assert!(
        day.get("edited").is_none() && day.get("added").is_none() && day["workout"] == "Easy 45",
        "bug: a call is no edit of the session, so it is not marked edited: {day}"
    );
    for other in [on(1), on(4)] {
        assert!(
            days_on(&called["live"], &other)
                .iter()
                .all(|entry| entry.get("athlete_call").is_none()),
            "bug: the call marked {other} too: {called}"
        );
    }
    assert_eq!(
        called["proposed_dates"],
        json!([on(4)]),
        "bug: a call is no proposal, and leaves the agent's Friday proposed: {called}"
    );
    assert_eq!(
        first_on(&called["draft"], &wednesday)["athlete_call"],
        true,
        "bug: the overlay's Wednesday is not rebased onto the called session: {called}"
    );
    let stored = fx
        .live_weeks()
        .await
        .into_iter()
        .flat_map(|week| week.days)
        .find(|entry| entry.date == wednesday)
        .expect("fixture: the live plan holds Wednesday");
    assert_eq!(
        stored.coach_call.map(|made| made.by),
        Some(fx.athlete.id),
        "bug: the stored call is the athlete's: {stored:?}"
    );
    assert!(
        stored.coach_original.is_none() && !stored.coach_added,
        "bug: a call stamps no editor mark on the stored session: {stored:?}"
    );
    let made = (
        "coach_call".to_owned(),
        "athlete".to_owned(),
        vec![wednesday.clone()],
    );
    assert_eq!(
        history(&fx).await,
        vec![made.clone()],
        "bug: the call is one change of the athlete's, on its date"
    );

    // The same call again writes nothing.
    let (status, again) = call(&fx, &wednesday, true, "Easy 45").await;
    assert_eq!(
        (status, &again),
        (StatusCode::OK, &called),
        "bug: the athlete's own call stands as they made it"
    );
    assert_eq!(
        history(&fx).await.len(),
        1,
        "bug: a call that already stood was recorded again"
    );

    // Taken off, the mark goes; that is the athlete's change too.
    let (status, off) = call(&fx, &wednesday, false, "Easy 45").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the athlete takes their call off: {off}"
    );
    assert!(
        first_on(&off["live"], &wednesday)
            .get("athlete_call")
            .is_none(),
        "bug: the call taken off still marks the session: {off}"
    );
    assert_eq!(
        history(&fx).await,
        [made.clone(), made],
        "bug: taking the call off is one more change of the athlete's, on its date"
    );
}

/// A call is refused as the other day writes are, and nothing is written on
/// any refusal: no plan is a 404, a session that moved a 409, a date no week
/// of the plan holds a 422.
#[tokio::test]
async fn a_refused_call_writes_nothing() {
    let fx = Fixture::new().await;
    let (status, body) = call(&fx, &on(2), true, "Easy 45").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "bug: with no plan, a call is a 404: {body}"
    );
    assert_eq!(body["details"]["reason"], "no_plan", "{body}");

    fx.lay_season(&live_week()).await;
    let before = fx.plan().await;
    let (status, body) = call(&fx, &on(2), true, "a session no longer there").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "bug: a call on a session that moved is a 409: {body}"
    );
    assert_eq!(body["details"]["reason"], "session_moved", "{body}");
    let (status, body) = call(&fx, &on(14), true, "Easy 45").await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "bug: a call on a date no week holds is a 422: {body}"
    );
    assert_eq!(body["details"]["reason"], "no_plan_week", "{body}");
    assert_eq!(
        fx.plan().await,
        before,
        "bug: a refused call changed the athlete's plan"
    );
    assert!(
        history(&fx).await.is_empty(),
        "bug: a refused call was recorded"
    );
}

/// A call the athlete's coach made on their live plan stays the coach's: the
/// athlete's write asking to make it theirs (`on: true`) or to take it off
/// (`on: false`) is a 409 `coach_call`, and neither writes the plan nor a
/// history row. Their own call on another session of the same plan still
/// sets and clears.
#[tokio::test]
async fn the_athletes_call_never_replaces_or_clears_their_coachs() {
    let fx = Fixture::new().await;
    let coach = Uuid::new_v4();
    let made = Timestamp::now();
    let mut tempo = session(&on(1), "Tempo 40");
    tempo.coach_call = Some(CoachCall {
        by: coach,
        at: made,
    });
    fx.lay_season(&[
        tempo,
        session(&on(2), "Easy 45"),
        session(&on(4), "Long 90"),
    ])
    .await;
    let before = fx.plan().await;

    for make in [true, false] {
        let (status, body) = call(&fx, &on(1), make, "Tempo 40").await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "bug: the athlete's write (on: {make}) over their coach's call is a 409: {body}"
        );
        assert_eq!(
            body["details"]["reason"], "coach_call",
            "bug: the refusal (on: {make}) names the coach's call as its reason: {body}"
        );
    }
    assert_eq!(
        fx.plan().await,
        before,
        "bug: a refused write over the coach's call changed the athlete's plan"
    );
    let stored = fx
        .live_weeks()
        .await
        .into_iter()
        .flat_map(|week| week.days)
        .find(|entry| entry.date == on(1))
        .expect("fixture: the live plan holds Tuesday");
    assert_eq!(
        stored.coach_call.map(|kept| kept.by),
        Some(coach),
        "bug: the coach's call is stored as the coach's: {stored:?}"
    );
    assert!(
        history(&fx).await.is_empty(),
        "bug: a refused write over the coach's call was recorded"
    );

    let (status, called) = call(&fx, &on(2), true, "Easy 45").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the athlete still makes their own call beside their coach's: {called}"
    );
    assert_eq!(
        first_on(&called["live"], &on(2))["athlete_call"],
        true,
        "bug: the athlete's own call marks their session as theirs: {called}"
    );
    assert_eq!(
        first_on(&called["live"], &on(1))["coach_call"],
        true,
        "bug: the athlete's own call on another session moved their coach's: {called}"
    );
    let (status, off) = call(&fx, &on(2), false, "Easy 45").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the athlete still takes their own call off: {off}"
    );
    assert!(
        first_on(&off["live"], &on(2)).get("athlete_call").is_none(),
        "bug: the athlete's own call taken off still marks the session: {off}"
    );
    assert_eq!(
        first_on(&off["live"], &on(1))["coach_call"],
        true,
        "bug: the athlete's own call taken off moved their coach's: {off}"
    );
    let own = ("coach_call".to_owned(), "athlete".to_owned(), vec![on(2)]);
    assert_eq!(
        history(&fx).await,
        [own.clone(), own],
        "bug: only the athlete's own call and its removal are recorded"
    );
}

/// The athlete's agent reads their call as theirs: `get_training_plan` names
/// the athlete as who made it, and the prompt's plan block marks the day
/// `[athlete's call]` and tells the agent to describe it as their own
/// choice. A coach's call already on the live plan stays the coach's, and
/// reads so.
#[tokio::test]
async fn the_agent_reads_the_athletes_call_as_theirs_and_a_coachs_as_the_coachs() {
    let fx = Fixture::new().await;
    let coach = Uuid::new_v4();
    let mut tempo = session(&on(1), "Tempo 40");
    tempo.coach_call = Some(CoachCall {
        by: coach,
        at: Timestamp::now(),
    });
    fx.lay_season(&[
        tempo,
        session(&on(2), "Easy 45"),
        session(&on(4), "Long 90"),
    ])
    .await;

    let (status, body) = call(&fx, &on(2), true, "Easy 45").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "fixture: the athlete makes their call: {body}"
    );

    let block = plan_block(&fx).await;
    assert!(
        block.contains(&format!("- {}: [athlete's call] run 45min", on(2))),
        "bug: the agent's block marks the athlete's call as theirs:\n{block}"
    );
    assert!(
        block.contains(&format!("- {}: [coach's call] run 45min", on(1))),
        "bug: a coach's call on the live plan stays the coach's in the block:\n{block}"
    );
    assert!(
        block.contains("describe it as their own choice, never as a coach's"),
        "bug: the block tells the agent how to read the athlete's call:\n{block}"
    );

    let read = fx.agent_reads_the_plan().await;
    assert_eq!(
        call_by(&read, &on(2)),
        json!(fx.athlete.id.to_string()),
        "bug: get_training_plan names the athlete as who made their call: {read}"
    );
    assert_eq!(
        call_by(&read, &on(1)),
        json!(coach.to_string()),
        "bug: the athlete's call on another session moved the coach's: {read}"
    );
}

/// The coach's read of the athlete's plan says whose each call is: the
/// athlete's own call reads `athlete_call`, never `coach_call`, so the
/// coach's workspace badges only real coach calls; a call the coach makes on
/// their draft still reads `coach_call`, beside the athlete's own.
#[tokio::test]
async fn the_coachs_read_tells_the_athletes_own_call_from_the_coachs() {
    let fx = CoachFixture::new(true).await;
    let own = ymd(coach_monday(1) + Elapsed::days(2));
    let coachs = ymd(coach_monday(1) + Elapsed::days(3));

    let (status, body) = fx
        .request(
            AxumTestRequest::put(&format!("/api/me/plan/days/{own}/0/call?locale=en"))
                .json(&json!({ "on": true, "expect": athletes_session() })),
            &fx.subject.auth,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "fixture: the athlete makes their own call: {body}"
    );

    let read = fx.get_plan().await;
    let day = day_of(&read["live"], &own);
    assert!(
        day["athlete_call"] == true && day.get("coach_call").is_none(),
        "bug: the coach reads the athlete's own call as theirs, never as a coach's: {day}"
    );

    let (status, drafted) = fx.coach_call((&coachs, 0), true, &athletes_session()).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "fixture: the coach makes their own call: {drafted}"
    );
    let called = day_of(&drafted["draft"], &coachs);
    assert!(
        called["coach_call"] == true && called.get("athlete_call").is_none(),
        "bug: the coach's call still badges as the coach's: {called}"
    );
    let kept = day_of(&drafted["draft"], &own);
    assert!(
        kept["athlete_call"] == true && kept.get("coach_call").is_none(),
        "bug: the draft opened from the live plan keeps the athlete's call as theirs: {kept}"
    );
}
