// ABOUTME: Covers the check-in's tap answers and the chosen check-in hour against whichever backend DATABASE_URL names
// ABOUTME: One answer per athlete and day, per tenant; edits only inside fifteen minutes; the coach told once; the hour moves the routine (carnet#1855)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `check_in_answers` holds each athlete's tap answer per local day, and
//! `user_check_in_preferences.local_hour` the hour they chose for their
//! check-in. Both are emitted for both backends; `create_test_db` opens
//! whichever `DATABASE_URL` names, so the same assertions cover `SQLite` and
//! `PostgreSQL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_core::models::check_in::CHECK_IN_HOUR;
use pierre_core::models::{
    CheckInAnswer, CheckInAnswerKind, CheckInCadence, CheckInDetail, CheckInPause, Energy, Legs,
    PainLevel, RoutineKind, Schedule, TenantId, User,
};
use pierre_database::repositories::{AnswerEdit, NewCheckInAnswer};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("check-in-answer-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Answer Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

fn tap(kind: CheckInAnswerKind) -> CheckInAnswer {
    CheckInAnswer::try_new(kind, None).unwrap()
}

fn form(pain: PainLevel, pause: Option<CheckInPause>, note: Option<&str>) -> CheckInAnswer {
    CheckInAnswer::try_new(
        CheckInAnswerKind::Detailed,
        Some(CheckInDetail {
            legs: Legs::Heavy,
            energy: Energy::Low,
            pain,
            note: note.map(str::to_owned),
            pause,
        }),
    )
    .unwrap()
}

fn day(text: &str) -> CivilDate {
    text.parse().unwrap()
}

#[tokio::test]
async fn a_day_takes_one_answer_per_tenant_and_reads_back_whole() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let answers = &repos.check_in_answers;
    let user_id = fresh_user(repos).await;
    let (tenant, other_tenant) = (TenantId::generate(), TenantId::generate());
    let at = Timestamp::parse_from_rfc3339("2026-11-29T12:00:00Z").unwrap();
    let given = form(
        PainLevel::Strong,
        Some(CheckInPause::Injury),
        Some("left calf"),
    );

    let stored = answers
        .insert_answer(&NewCheckInAnswer {
            tenant_id: tenant,
            user_id,
            date: day("2026-11-29"),
            answer: &given,
            at,
        })
        .await
        .unwrap()
        .expect("the day's first answer is stored");
    assert_eq!(stored.answer, given, "the form reads back whole");
    assert_eq!(
        stored.answered_at, at,
        "bug: stored.answered_at read back wrong"
    );
    assert_eq!(
        stored.editable_until(),
        at + Elapsed::minutes(15),
        "bug: stored.editable_until() read back wrong"
    );
    assert_eq!(
        stored.coach_alerted_at, None,
        "bug: stored.coach_alerted_at read back wrong"
    );

    let second = answers
        .insert_answer(&NewCheckInAnswer {
            tenant_id: tenant,
            user_id,
            date: day("2026-11-29"),
            answer: &tap(CheckInAnswerKind::PlanOk),
            at,
        })
        .await
        .unwrap();
    assert_eq!(
        second, None,
        "a day already answered takes no second answer"
    );

    // Another tenant's day and the next day are their own.
    for (tenant_id, date) in [(other_tenant, "2026-11-29"), (tenant, "2026-11-30")] {
        assert!(
            answers
                .insert_answer(&NewCheckInAnswer {
                    tenant_id,
                    user_id,
                    date: day(date),
                    answer: &tap(CheckInAnswerKind::Fatigue),
                    at,
                })
                .await
                .unwrap()
                .is_some(),
            "bug: answers .insert_answer(&NewCheckInAnswer {{ tenant_id, use... does not hold"
        );
    }

    assert_eq!(
        answers
            .answer_on(tenant, user_id, day("2026-11-29"))
            .await
            .unwrap()
            .map(|answer| answer.answer),
        Some(given),
        "bug: answers .answer_on(tenant, user_id, day('2026-11-29')) .a... read back wrong"
    );
    assert_eq!(
        answers
            .latest_answer(tenant, user_id)
            .await
            .unwrap()
            .map(|answer| answer.date),
        Some(day("2026-11-30")),
        "the latest answer is the newest day's"
    );
    assert_eq!(
        answers
            .answer(other_tenant, user_id, stored.id)
            .await
            .unwrap(),
        None,
        "an answer is read under its own tenant only"
    );
    let stranger = fresh_user(repos).await;
    assert_eq!(
        answers.answer(tenant, stranger, stored.id).await.unwrap(),
        None,
        "nor by anybody else"
    );
}

#[tokio::test]
async fn an_answer_changes_inside_its_fifteen_minutes_and_never_after() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let answers = &repos.check_in_answers;
    let user_id = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let at = Timestamp::parse_from_rfc3339("2026-11-29T12:00:00Z").unwrap();
    let stored = answers
        .insert_answer(&NewCheckInAnswer {
            tenant_id: tenant,
            user_id,
            date: day("2026-11-29"),
            answer: &tap(CheckInAnswerKind::PlanOk),
            at,
        })
        .await
        .unwrap()
        .unwrap();

    let changed = form(PainLevel::Light, None, None);
    let edit = answers
        .edit_answer(
            tenant,
            user_id,
            stored.id,
            &changed,
            None,
            at + Elapsed::minutes(14),
        )
        .await
        .unwrap();
    let AnswerEdit::Edited(edited) = edit else {
        panic!("an edit inside the window lands, got {edit:?}");
    };
    assert_eq!(edited.answer, changed, "bug: edited.answer read back wrong");
    assert_eq!(
        edited.answered_at, at,
        "an edit leaves the window where it was"
    );

    let late = answers
        .edit_answer(
            tenant,
            user_id,
            stored.id,
            &tap(CheckInAnswerKind::PainOrIll),
            None,
            at + Elapsed::minutes(15),
        )
        .await
        .unwrap();
    assert_eq!(late, AnswerEdit::Closed, "the window is closed at its end");
    assert_eq!(
        answers
            .answer(tenant, user_id, stored.id)
            .await
            .unwrap()
            .map(|answer| answer.answer),
        Some(changed),
        "a late edit changes nothing"
    );

    let stranger = fresh_user(repos).await;
    assert_eq!(
        answers
            .edit_answer(
                tenant,
                stranger,
                stored.id,
                &tap(CheckInAnswerKind::Fatigue),
                None,
                at,
            )
            .await
            .unwrap(),
        AnswerEdit::NotFound,
        "nobody else changes it"
    );
}

#[tokio::test]
async fn the_coach_is_told_once_a_day_and_the_card_is_recorded() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let answers = &repos.check_in_answers;
    let user_id = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let at = Timestamp::parse_from_rfc3339("2026-11-29T12:00:00Z").unwrap();
    let stored = answers
        .insert_answer(&NewCheckInAnswer {
            tenant_id: tenant,
            user_id,
            date: day("2026-11-29"),
            answer: &tap(CheckInAnswerKind::PainOrIll),
            at,
        })
        .await
        .unwrap()
        .unwrap();

    assert!(
        answers
            .mark_coach_alerted(tenant, user_id, stored.id, at)
            .await
            .unwrap(),
        "bug: answers .mark_coach_alerted(tenant, user_id, stored.id, a... does not hold"
    );
    assert!(
        !answers
            .mark_coach_alerted(tenant, user_id, stored.id, at + Elapsed::minutes(5))
            .await
            .unwrap(),
        "a second alert the same day is refused"
    );
    assert!(
        answers
            .attach_card(tenant, user_id, stored.id, "conv-1", "msg-1")
            .await
            .unwrap(),
        "bug: answers .attach_card(tenant, user_id, stored.id, 'conv-1'... does not hold"
    );
    let read = answers
        .answer(tenant, user_id, stored.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        read.coach_alerted_at,
        Some(at),
        "bug: read.coach_alerted_at read back wrong"
    );
    assert_eq!(
        read.conversation_id.as_deref(),
        Some("conv-1"),
        "bug: read.conversation_id.as_deref() read back wrong"
    );
    assert_eq!(
        read.message_id.as_deref(),
        Some("msg-1"),
        "bug: read.message_id.as_deref() read back wrong"
    );
}

#[tokio::test]
async fn the_chosen_hour_moves_the_check_in_and_survives_a_new_cadence() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let prefs = &repos.check_in_preferences;
    let user_id = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let hour_of = || async {
        repos
            .routines
            .builtin_routine(tenant, user_id, RoutineKind::CheckIn)
            .await
            .unwrap()
            .and_then(|routine| routine.schedule())
            .map(Schedule::hour)
    };

    assert!(
        !prefs
            .set_check_in_hour(tenant, user_id, 7, Timestamp::now())
            .await
            .unwrap(),
        "an hour belongs to a cadence the athlete chose"
    );
    assert_eq!(
        prefs.check_in_hour(tenant, user_id).await.unwrap(),
        None,
        "bug: prefs.check_in_hour(tenant, user_id).await.unwrap() read back wrong"
    );

    prefs
        .set_check_in_cadence(tenant, user_id, CheckInCadence::Daily, Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        prefs.check_in_hour(tenant, user_id).await.unwrap(),
        None,
        "bug: prefs.check_in_hour(tenant, user_id).await.unwrap() read back wrong"
    );
    assert_eq!(hour_of().await, Some(CHECK_IN_HOUR), "no choice is 08:00");

    assert!(
        prefs
            .set_check_in_hour(tenant, user_id, 6, Timestamp::now())
            .await
            .unwrap(),
        "bug: prefs .set_check_in_hour(tenant, user_id, 6, Timestamp::n... does not hold"
    );
    assert_eq!(
        prefs.check_in_hour(tenant, user_id).await.unwrap(),
        Some(6),
        "bug: prefs.check_in_hour(tenant, user_id).await.unwrap() read back wrong"
    );
    assert_eq!(hour_of().await, Some(6), "the routine moves with the hour");

    prefs
        .set_check_in_cadence(
            tenant,
            user_id,
            CheckInCadence::ThreePerWeek,
            Timestamp::now(),
        )
        .await
        .unwrap();
    assert_eq!(
        hour_of().await,
        Some(6),
        "a new cadence keeps the hour the athlete chose"
    );
    assert_eq!(
        prefs
            .check_in_hour(TenantId::generate(), user_id)
            .await
            .unwrap(),
        None,
        "an hour is read under its own tenant only"
    );
}
