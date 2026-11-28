// ABOUTME: The one-time notice that the missed-session check is on: due by default, cleared by any answer
// ABOUTME: Pins "keep on" stamping while the check stays on, "turn off", the API-key refusal and where it is not offered

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Routines P3a (carnet#1792), Law 25 pre-read (Phil, 2026-11-28). The
//! missed-session check is on by default under coach sharing, and a member
//! who shared before it existed was never told. A sharing member of a group
//! with a human coach other than themselves is told once: any answer, "keep
//! on" (a write of `true` while already on) included, is stamped, and the
//! stamp is what clears the card.

use dravr_tronc::dates::{Elapsed, Timestamp};
use serde_json::{json, Value};

use crate::coach_consents_test::api_key;
use crate::helpers::coach_roster_fixtures::join;
use crate::routine_detection_consent_test::squad;

#[tokio::test]
async fn the_missed_session_notice_is_due_by_default_to_a_sharing_member() {
    let s = squad("missed-default").await;
    let read = s.read(&s.athlete.auth).await;
    assert_eq!(
        read["missed_session_check"], true,
        "bug: the missed-session check is not on by default: {read:#}"
    );
    assert_eq!(
        read["missed_session_check_at"],
        Value::Null,
        "bug: an answer is recorded the member never gave: {read:#}"
    );
    assert_eq!(
        read["missed_session_check_supported"], true,
        "bug: a group with a human coach other than the member does not offer the check: {read:#}"
    );
    assert_eq!(
        read["missed_session_notice_due"], true,
        "bug: a sharing member who never answered is not told the check is on: {read:#}"
    );
}

#[tokio::test]
async fn keep_on_stamps_the_answer_and_clears_the_notice_while_the_check_stays_on() {
    let s = squad("missed-keep").await;
    let (status, body) = s
        .answer(&s.athlete.auth, &json!({ "missed_session_check": true }))
        .await;
    assert_eq!(status, 200, "bug: \"keep on\" was refused: {body:#}");
    assert_eq!(
        body["missed_session_check"], true,
        "bug: \"keep on\" turned the check off: {body:#}"
    );
    assert!(
        body["missed_session_check_at"].is_string(),
        "bug: \"keep on\" (true while already true) was not stamped: {body:#}"
    );
    assert_eq!(
        body["missed_session_notice_due"], false,
        "bug: the notice is still due after \"keep on\": {body:#}"
    );
    let stored = s.stored(s.athlete.id).await;
    assert!(
        stored.missed_session_check && stored.missed_session_check_at.is_some(),
        "bug: \"keep on\" was not stored with its stamp: {stored:?}"
    );
    assert!(
        !stored.routine_detection && stored.routine_detection_at.is_none(),
        "bug: answering the missed-session notice answered routine detection: {stored:?}"
    );
    let read = s.read(&s.athlete.auth).await;
    assert_eq!(
        (
            &read["missed_session_check"],
            &read["missed_session_notice_due"],
            &read["routine_detection_notice_due"]
        ),
        (&json!(true), &json!(false), &json!(true)),
        "bug: a later read brings the notice back, or lost the other card: {read:#}"
    );

    // Every answer is stamped, a repeat of the same value included.
    let groups = &s.res.common.repos.groups;
    let group = s.group.to_string();
    let first = Timestamp::UNIX_EPOCH + Elapsed::seconds(1_795_000_000);
    let later = first + Elapsed::days(3);
    for at in [first, later] {
        let member = groups
            .set_coach_missed_session_check(&group, s.athlete.id, true, at)
            .await
            .unwrap()
            .expect("a live member");
        assert_eq!(
            member.coach_consents.missed_session_check_at,
            Some(at),
            "bug: a repeated answer was not stamped again"
        );
        assert!(
            member.coach_consents.missed_session_check,
            "bug: keeping the check on turned it off"
        );
    }
}

#[tokio::test]
async fn turn_off_stamps_the_answer_clears_the_notice_and_turns_the_check_off() {
    let s = squad("missed-off").await;
    let (status, body) = s
        .answer(&s.athlete.auth, &json!({ "missed_session_check": false }))
        .await;
    assert_eq!(status, 200, "bug: \"turn off\" was refused: {body:#}");
    assert_eq!(
        body["missed_session_check"], false,
        "bug: \"turn off\" left the check on: {body:#}"
    );
    assert!(
        body["missed_session_check_at"].is_string(),
        "bug: \"turn off\" was not stamped: {body:#}"
    );
    assert_eq!(
        body["missed_session_notice_due"], false,
        "bug: the notice is still due after \"turn off\": {body:#}"
    );
    let stored = s.stored(s.athlete.id).await;
    assert!(
        !stored.missed_session_check && stored.missed_session_check_at.is_some(),
        "bug: \"turn off\" was not stored with its stamp: {stored:?}"
    );
    let read = s.read(&s.athlete.auth).await;
    assert_eq!(
        (
            &read["missed_session_check"],
            &read["missed_session_notice_due"]
        ),
        (&json!(false), &json!(false)),
        "bug: a later read does not show the check off and the notice cleared: {read:#}"
    );
}

#[tokio::test]
async fn an_api_key_turns_the_check_off_but_its_keep_on_leaves_the_notice_due() {
    // Turning the check on is a grant, held to Dravr's own app: the card
    // lives there, so "keep on" from anywhere else answers nothing.
    let s = squad("missed-key").await;
    let key = api_key(&s.res, s.athlete.id).await;
    let (status, body) = s
        .answer(&key, &json!({ "missed_session_check": true }))
        .await;
    assert_eq!(
        status, 403,
        "bug: \"keep on\" over an API key was not refused: {body:#}"
    );
    assert_eq!(
        body["details"]["reason"], "consent_grant_needs_app",
        "bug: the refusal does not say the answer needs the app: {body:#}"
    );
    let read = s.read(&s.athlete.auth).await;
    assert_eq!(
        (
            &read["missed_session_check_at"],
            &read["missed_session_notice_due"]
        ),
        (&Value::Null, &json!(true)),
        "bug: a refused \"keep on\" answered the notice: {read:#}"
    );

    let (status, body) = s
        .answer(&key, &json!({ "missed_session_check": false }))
        .await;
    assert_eq!(
        status, 200,
        "bug: turning the check off over an API key was refused: {body:#}"
    );
    assert_eq!(
        (
            &body["missed_session_check"],
            &body["missed_session_notice_due"]
        ),
        (&json!(false), &json!(false)),
        "bug: turning the check off over an API key did not answer the notice: {body:#}"
    );
}

#[tokio::test]
async fn the_missed_session_notice_is_not_due_where_the_check_is_not_offered() {
    // The coach, a member of their own group, is told nothing about
    // themselves.
    let s = squad("missed-not-offered").await;
    join(&s.res, s.group, s.coach.id, s.coach.tenant, true).await;
    let read = s.read(&s.coach.auth).await;
    assert_eq!(
        (
            &read["missed_session_check_supported"],
            &read["missed_session_notice_due"]
        ),
        (&json!(false), &json!(false)),
        "bug: the coach is shown the missed-session notice about themselves: {read:#}"
    );

    // With no human coach at all, nobody is told and "keep on" is ignored.
    assert!(
        s.res
            .common
            .repos
            .groups
            .set_group_coach_user(&s.group.to_string(), None, s.coach.tenant)
            .await
            .unwrap(),
        "the group's coach is detached"
    );
    let read = s.read(&s.athlete.auth).await;
    assert_eq!(
        (
            &read["missed_session_check_supported"],
            &read["missed_session_notice_due"]
        ),
        (&json!(false), &json!(false)),
        "bug: a group with no human coach shows the missed-session notice: {read:#}"
    );
    let (status, body) = s
        .answer(&s.athlete.auth, &json!({ "missed_session_check": true }))
        .await;
    assert_eq!(status, 200, "bug: an ignored answer was refused: {body:#}");
    assert_eq!(
        (
            &body["missed_session_check_at"],
            &body["missed_session_notice_due"]
        ),
        (&Value::Null, &json!(false)),
        "bug: an answer the group does not offer was stamped: {body:#}"
    );
    assert!(
        s.stored(s.athlete.id)
            .await
            .missed_session_check_at
            .is_none(),
        "bug: an answer the group does not offer was stored"
    );
}
