// ABOUTME: HTTP tests for the check-in's tap answers — the card in the thread, the agent's proposal, the human coach's alert
// ABOUTME: One answer a day, changed in place for fifteen minutes; pain, illness or a pause tells the coach once; the chosen hour (carnet#1855)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1855: an answer from the API produces the card, the agent's
//! proposal turn, and — for pain, illness or a pause — the human coach's
//! alert. The proposal's turn is faked ([`RecordingPost`]): whether a real
//! reply is stored is the pipeline's rule, pinned in `platform_post_test`;
//! these tests say who was asked, where, and with which instruction.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp, Zone};
use pierre_contremaitre::messaging_strings::{
    KEY_CHECK_IN_ANSWER_FATIGUE, KEY_CHECK_IN_ANSWER_PAIN_OR_ILL, KEY_CHECK_IN_ANSWER_PLAN_OK,
    KEY_CHECK_IN_ENERGY_LABEL, KEY_CHECK_IN_ENERGY_LOW, KEY_CHECK_IN_LEGS_HEAVY,
    KEY_CHECK_IN_LEGS_LABEL, KEY_CHECK_IN_PAIN_LABEL, KEY_CHECK_IN_PAIN_LIGHT,
    KEY_CHECK_IN_PAIN_NONE, KEY_CHECK_IN_PAUSE_LABEL, KEY_CHECK_IN_PAUSE_TRAVEL,
    KEY_HUMAN_COACH_CHECK_IN_ALERT_NOTICE, KEY_HUMAN_COACH_CHECK_IN_NOTE,
    KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_DECIDES_PROMPT,
    KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_PROMPT, KEY_PLATFORM_POST_CHECK_IN_ANSWER_PROMPT,
};
use pierre_core::models::agents::{AgentCategory, AgentVisibility, CreateSystemAgentRequest};
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
};
use pierre_core::models::{
    CheckInAnswer, CheckInAnswerKind, CheckInCadence, TenantId, User, SUPPORTED_LOCALES,
};
use pierre_database::repositories::NewCheckInAnswer;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_mcp_server::routes::check_in::CheckInRoutes;
use pierre_mcp_server::routes::check_in_answers::CheckInAnswerRoutes;
use pierre_mcp_server::services::platform_post::{PlatformPost, PostAccess, PostSurface};
use serde_json::{json, Value};
use tokio::time;
use uuid::Uuid;

use crate::common::{
    create_test_server_resources, create_test_user_with_email, generate_test_token,
};
use crate::helpers::axum_test::AxumTestRequest;
use crate::recording_post::{Asked, RecordingPost};

/// The catalogue's words, as these tests set them.
const WORDS: [(&str, &str); 15] = [
    (KEY_CHECK_IN_ANSWER_PLAN_OK, "The plan works for me"),
    (KEY_CHECK_IN_ANSWER_FATIGUE, "Tired: ease off a little"),
    (KEY_CHECK_IN_ANSWER_PAIN_OR_ILL, "Pain or ill"),
    (KEY_CHECK_IN_LEGS_LABEL, "Legs: {0}"),
    (KEY_CHECK_IN_LEGS_HEAVY, "heavy"),
    (KEY_CHECK_IN_ENERGY_LABEL, "Energy: {0}"),
    (KEY_CHECK_IN_ENERGY_LOW, "low"),
    (KEY_CHECK_IN_PAIN_LABEL, "Pain: {0}"),
    (KEY_CHECK_IN_PAIN_NONE, "none"),
    (KEY_CHECK_IN_PAIN_LIGHT, "light"),
    (KEY_CHECK_IN_PAUSE_LABEL, "Pause: {0}"),
    (KEY_CHECK_IN_PAUSE_TRAVEL, "travel"),
    (KEY_HUMAN_COACH_CHECK_IN_NOTE, "Note for my coach: {0}"),
    (
        KEY_HUMAN_COACH_CHECK_IN_ALERT_NOTICE,
        "{0}'s check-in today: {1}",
    ),
    (
        KEY_PLATFORM_POST_CHECK_IN_ANSWER_PROMPT,
        "SELF answered: {0}",
    ),
];

/// The coached instructions, kept apart so a test can tell the three apart:
/// the one that says the human coach was told, and the one that does not.
const COACHED: &str = "COACHED answered: {0}";
const DECIDES: &str = "DECIDES answered: {0}";

struct Athlete {
    user: User,
    tenant_id: TenantId,
    token: String,
}

struct Fixture {
    resources: Arc<ServerContext>,
    post: Arc<RecordingPost>,
    router: axum::Router,
}

async fn fixture() -> Fixture {
    let resources = create_test_server_resources().await.unwrap();
    for locale in SUPPORTED_LOCALES {
        for (key, text) in WORDS {
            resources.mcp.messaging_strings_registry.update(
                key,
                locale,
                text.to_owned(),
                String::new(),
            );
        }
        resources.mcp.messaging_strings_registry.update(
            KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_PROMPT,
            locale,
            COACHED.to_owned(),
            String::new(),
        );
        resources.mcp.messaging_strings_registry.update(
            KEY_PLATFORM_POST_CHECK_IN_ANSWER_COACHED_DECIDES_PROMPT,
            locale,
            DECIDES.to_owned(),
            String::new(),
        );
    }
    let post = Arc::new(RecordingPost::posting(true));
    let installed: Arc<dyn PlatformPost> = Arc::<RecordingPost>::clone(&post);
    assert!(
        resources.mcp.platform_post.set(installed).is_ok(),
        "bug: resources.mcp.platform_post.set(installed).is_ok() does not hold"
    );
    let router = CheckInAnswerRoutes::routes(Arc::clone(&resources))
        .merge(CheckInRoutes::routes(Arc::clone(&resources)))
        .merge(ChatRoutes::routes(Arc::clone(&resources)));
    Fixture {
        resources,
        post,
        router,
    }
}

async fn athlete(fx: &Fixture, email: &str) -> Athlete {
    let (user_id, user) = create_test_user_with_email(&fx.resources.agent.database, email)
        .await
        .unwrap();
    let tenant_id = fx
        .resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()
        .first()
        .unwrap()
        .id;
    let token = format!("Bearer {}", generate_test_token(&fx.resources, &user).await);
    Athlete {
        user,
        tenant_id,
        token,
    }
}

async fn answer(fx: &Fixture, who: &Athlete, body: Value) -> (StatusCode, Value) {
    let response = AxumTestRequest::post("/api/me/check-in/answers")
        .header("Authorization", &who.token)
        .json(&body)
        .send(fx.router.clone())
        .await;
    let status = response.status_code();
    (status, json_or_null(&response.bytes()))
}

/// A body read as JSON, or `null` for one that is not (a refusal's text).
fn json_or_null(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

async fn change(fx: &Fixture, who: &Athlete, id: &str, body: Value) -> (StatusCode, Value) {
    let response = AxumTestRequest::put(&format!("/api/me/check-in/answers/{id}"))
        .header("Authorization", &who.token)
        .json(&body)
        .send(fx.router.clone())
        .await;
    let status = response.status_code();
    (status, json_or_null(&response.bytes()))
}

/// The proposals asked for `user_id`, once `count` of them were.
async fn proposals(fx: &Fixture, user_id: Uuid, count: usize) -> Vec<Asked> {
    for _ in 0..100 {
        let asked: Vec<Asked> = fx
            .post
            .asked()
            .into_iter()
            .filter(|asked| asked.user_id == user_id)
            .collect();
        if asked.len() >= count {
            return asked;
        }
        time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{count} proposal(s) were never asked for");
}

/// The rows of `who`'s conversation `conversation_id`, as the thread reads.
async fn thread(fx: &Fixture, who: &Athlete, conversation_id: &str) -> Vec<Value> {
    let body: Value = AxumTestRequest::get(&format!(
        "/api/chat/conversations/{conversation_id}/messages"
    ))
    .header("Authorization", &who.token)
    .send(fx.router.clone())
    .await
    .assert_status(StatusCode::OK)
    .json();
    body["messages"].as_array().unwrap().clone()
}

/// The card `body`'s answer posted, as `who`'s thread serves it.
async fn card_of(fx: &Fixture, who: &Athlete, body: &Value) -> Value {
    let conversation_id = body["conversation_id"]
        .as_str()
        .expect("the answer's thread");
    let message_id = body["message_id"].as_str().expect("the answer's card");
    thread(fx, who, conversation_id)
        .await
        .into_iter()
        .find(|row| row["id"] == message_id)
        .expect("the card's row is in the thread")
}

/// A tap answer posts its card into the athlete's own thread — the answer in
/// their words, with the card a client draws — and the agent proposes the
/// day in the same thread, read-only, from the self-coached instruction.
#[tokio::test]
async fn a_tap_answer_posts_its_card_then_the_agents_proposal() {
    let fx = fixture().await;
    let who = athlete(&fx, "tap-answer@example.com").await;

    let (status, body) = answer(&fx, &who, json!({ "answer": "fatigue" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["answer"], "fatigue",
        "bug: body['answer'] read back wrong"
    );
    assert_eq!(body["coach_alerted"], false, "nobody to tell");
    assert!(
        body.get("detail").is_none(),
        "bug: body.get('detail').is_none() does not hold"
    );
    let answered_at = Timestamp::parse_from_rfc3339(body["answered_at"].as_str().unwrap()).unwrap();
    let editable_until =
        Timestamp::parse_from_rfc3339(body["editable_until"].as_str().unwrap()).unwrap();
    assert_eq!(
        editable_until,
        answered_at + Elapsed::minutes(15),
        "bug: editable_until read back wrong"
    );
    let conversation_id = body["conversation_id"].as_str().unwrap().to_owned();
    let message_id = body["message_id"].as_str().unwrap();

    let rows = thread(&fx, &who, &conversation_id).await;
    let card = rows
        .iter()
        .find(|row| row["id"] == message_id)
        .expect("the card's row is in the thread");
    assert_eq!(card["role"], "user", "bug: card['role'] read back wrong");
    assert_eq!(
        card["content"], "Tired: ease off a little",
        "bug: card['content'] read back wrong"
    );
    assert_eq!(
        card["check_in"]["answer"], "fatigue",
        "bug: card['check_in']['answer'] read back wrong"
    );
    assert_eq!(
        card["check_in"]["answer_id"], body["id"],
        "bug: card['check_in']['answer_id'] read back wrong"
    );
    assert_eq!(
        card["check_in"]["date"], body["date"],
        "bug: card['check_in']['date'] read back wrong"
    );
    assert_eq!(
        card["check_in"]["editable_until"], body["editable_until"],
        "bug: card['check_in']['editable_until'] read back wrong"
    );
    assert_eq!(
        card["check_in"]["coach_alerted"], false,
        "bug: the card of an athlete with no coach says a coach was told"
    );
    assert!(
        card.get("scene_blocks").is_none(),
        "the card is no chart: {card}"
    );

    let asked = proposals(&fx, who.user.id, 1).await;
    assert_eq!(asked.len(), 1, "bug: asked.len() read back wrong");
    assert_eq!(
        asked[0].conversation_id, conversation_id,
        "bug: asked[0].conversation_id read back wrong"
    );
    assert_eq!(
        asked[0].surface,
        PostSurface::InApp,
        "bug: asked[0].surface read back wrong"
    );
    assert_eq!(
        asked[0].access,
        PostAccess::SuggestOnly,
        "bug: asked[0].access read back wrong"
    );
    assert_eq!(
        asked[0].prompt, "SELF answered: Tired: ease off a little",
        "bug: asked[0].prompt read back wrong"
    );
    assert_eq!(
        asked[0].tenant_id, who.tenant_id,
        "bug: asked[0].tenant_id read back wrong"
    );
}

/// The form reads line by line on the card and in one line to the agent;
/// a form without its pain, or asking sleep, is no answer.
#[tokio::test]
async fn the_form_is_checked_and_reads_whole() {
    let fx = fixture().await;
    let who = athlete(&fx, "form-answer@example.com").await;

    for refused in [
        json!({ "answer": "detailed" }),
        json!({ "answer": "detailed", "detail": { "legs": "heavy", "energy": "low" } }),
        json!({ "answer": "detailed", "detail": { "legs": "heavy", "energy": "low", "pain": "none", "sleep": "bad" } }),
        json!({ "answer": "plan_ok", "detail": { "legs": "heavy", "energy": "low", "pain": "none" } }),
        json!({ "answer": "great" }),
    ] {
        let (status, _) = answer(&fx, &who, refused.clone()).await;
        assert!(
            status.is_client_error(),
            "{refused} must be refused: {status}"
        );
    }

    let form = json!({
        "answer": "detailed",
        "detail": { "legs": "heavy", "energy": "low", "pain": "light", "note": "  sore calf ", "pause": "travel" }
    });
    let (status, body) = answer(&fx, &who, form).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["detail"],
        json!({ "legs": "heavy", "energy": "low", "pain": "light", "note": "sore calf", "pause": "travel" }),
        "bug: body['detail'] read back wrong"
    );
    let rows = thread(&fx, &who, body["conversation_id"].as_str().unwrap()).await;
    let card = rows
        .iter()
        .find(|row| row["id"] == body["message_id"])
        .unwrap();
    assert_eq!(
        card["content"],
        "Legs: heavy · Energy: low · Pain: light\nPause: travel\nNote for my coach: sore calf",
        "bug: card['content'] read back wrong"
    );
    let asked = proposals(&fx, who.user.id, 1).await;
    assert_eq!(
        asked[0].prompt,
        "SELF answered: Legs: heavy · Energy: low · Pain: light · Pause: travel · Note for my coach: sore calf", "bug: asked[0].prompt read back wrong");

    // The pause stands from today's answer.
    let today: Value = AxumTestRequest::get("/api/me/check-in/today")
        .header("Authorization", &who.token)
        .send(fx.router.clone())
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(
        today["date"], body["date"],
        "bug: today['date'] read back wrong"
    );
    assert_eq!(
        today["answer"]["id"], body["id"],
        "bug: today['answer']['id'] read back wrong"
    );
    assert_eq!(
        today["pause"],
        json!({ "reason": "travel", "since": body["date"] }),
        "bug: today['pause'] read back wrong"
    );
    assert_eq!(
        today["last_night"],
        Value::Null,
        "nothing measured, nothing shown"
    );
}

/// One answer a day: a second is refused, and the first changes in place —
/// the same card row, new words — with a new proposal; an unchanged edit asks
/// for none.
#[tokio::test]
async fn the_days_answer_changes_in_place_and_a_second_is_refused() {
    let fx = fixture().await;
    let who = athlete(&fx, "change-answer@example.com").await;

    let (_, first) = answer(&fx, &who, json!({ "answer": "plan_ok" })).await;
    let (status, _) = answer(&fx, &who, json!({ "answer": "fatigue" })).await;
    assert_eq!(status, StatusCode::CONFLICT, "the day is answered");

    let id = first["id"].as_str().unwrap();
    let (status, changed) = change(&fx, &who, id, json!({ "answer": "fatigue" })).await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(
        changed["answer"], "fatigue",
        "bug: changed['answer'] read back wrong"
    );
    assert_eq!(changed["message_id"], first["message_id"], "the same card");
    assert_eq!(
        changed["editable_until"], first["editable_until"],
        "bug: changed['editable_until'] read back wrong"
    );

    let rows = thread(&fx, &who, first["conversation_id"].as_str().unwrap()).await;
    let cards: Vec<&Value> = rows
        .iter()
        .filter(|row| row.get("check_in").is_some())
        .collect();
    assert_eq!(cards.len(), 1, "the card changed in place: {rows:?}");
    assert_eq!(
        cards[0]["content"], "Tired: ease off a little",
        "bug: cards[0]['content'] read back wrong"
    );
    assert_eq!(
        cards[0]["check_in"]["answer"], "fatigue",
        "bug: cards[0]['check_in']['answer'] read back wrong"
    );

    let asked = proposals(&fx, who.user.id, 2).await;
    assert_eq!(
        asked[1].prompt, "SELF answered: Tired: ease off a little",
        "bug: asked[1].prompt read back wrong"
    );

    let (status, _) = change(&fx, &who, id, json!({ "answer": "fatigue" })).await;
    assert_eq!(status, StatusCode::OK, "bug: status read back wrong");
    time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        fx.post.asked().len(),
        2,
        "an edit that changes nothing asks for no proposal"
    );
}

/// An answer tapped on a check-in pushed for a day that is no longer the
/// athlete's today is refused `stale_check_in`, never taken as today's; the
/// day's own date is answered as usual (carnet#1857).
#[tokio::test]
async fn an_answer_for_a_day_that_is_no_longer_today_is_refused() {
    let fx = fixture().await;
    let who = athlete(&fx, "stale-answer@example.com").await;
    let today_body: Value = AxumTestRequest::get("/api/me/check-in/today")
        .header("Authorization", &who.token)
        .send(fx.router.clone())
        .await
        .json();
    let today: CivilDate = today_body["date"]
        .as_str()
        .expect("today's date")
        .parse()
        .unwrap();
    let yesterday = today.checked_add_days(-1).unwrap();

    let (status, refused) = answer(
        &fx,
        &who,
        json!({ "answer": "fatigue", "for_date": yesterday.to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["details"]["reason"], "stale_check_in", "{refused}");
    assert!(
        fx.post.asked().is_empty(),
        "bug: a stale answer asked for a proposal"
    );

    let (status, first) = answer(
        &fx,
        &who,
        json!({ "answer": "plan_ok", "for_date": today.to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(
        first["date"],
        today.to_string(),
        "bug: an answer naming today was not taken as today's"
    );

    let id = first["id"].as_str().unwrap();
    let (status, refused) = change(
        &fx,
        &who,
        id,
        json!({ "answer": "fatigue", "for_date": yesterday.to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["details"]["reason"], "stale_check_in", "{refused}");
}

/// Fifteen minutes after the first answer it is locked; another athlete's
/// answer is not found.
#[tokio::test]
async fn an_answer_is_locked_after_fifteen_minutes_and_private() {
    let fx = fixture().await;
    let who = athlete(&fx, "late-answer@example.com").await;
    let other = athlete(&fx, "other-answer@example.com").await;
    let now = Timestamp::now();
    let today = Zone::utc().date_at(now);
    let stored = fx
        .resources
        .common
        .repos
        .check_in_answers
        .insert_answer(&NewCheckInAnswer {
            tenant_id: who.tenant_id,
            user_id: who.user.id,
            date: today,
            answer: &CheckInAnswer::try_new(CheckInAnswerKind::PlanOk, None).unwrap(),
            at: now - Elapsed::minutes(20),
        })
        .await
        .unwrap()
        .unwrap();
    let id = stored.id.to_string();

    let (status, _) = change(&fx, &who, &id, json!({ "answer": "pain_or_ill" })).await;
    assert_eq!(status, StatusCode::CONFLICT, "the window has closed");
    let (status, _) = change(&fx, &other, &id, json!({ "answer": "pain_or_ill" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another athlete's answer");
}

/// « Douleur ou malade » tells the human coach the athlete shares with, at
/// once: a notice in the coach's copy of the group's chat, kept on Dravr's
/// own surfaces. The proposal says the coach decides. A later edit the same
/// day tells nobody twice; a coach the athlete does not share with is never
/// told.
#[tokio::test]
async fn pain_or_illness_tells_the_sharing_human_coach_once() {
    let fx = fixture().await;
    let who = athlete(&fx, "pain-answer@example.com").await;
    let coach = athlete(&fx, "pain-coach@example.com").await;
    let silent_coach = athlete(&fx, "silent-coach@example.com").await;
    let coach_room = coached_group(&fx, &who, &coach, true).await;
    let silent_room = coached_group(&fx, &who, &silent_coach, false).await;

    let (status, body) = answer(&fx, &who, json!({ "answer": "pain_or_ill" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["coach_alerted"], true,
        "bug: body['coach_alerted'] read back wrong"
    );
    // The card was written before the coach was told; the thread still
    // serves it as told.
    assert_eq!(
        card_of(&fx, &who, &body).await["check_in"]["coach_alerted"],
        true,
        "bug: the card in the athlete's thread does not say the coach was told"
    );

    let notices = coach_notices(&fx, &coach, &coach_room).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        notices[0].0, "Test User's check-in today: Pain or ill",
        "bug: notices[0].0 read back wrong"
    );
    assert!(notices[0].1, "the notice stays on Dravr's own surfaces");
    assert_eq!(
        coach_notices(&fx, &silent_coach, &silent_room).await,
        Vec::<(String, bool)>::new(),
        "a coach the athlete does not share with is never told"
    );

    let asked = proposals(&fx, who.user.id, 1).await;
    assert_eq!(
        asked[0].prompt, "COACHED answered: Pain or ill",
        "bug: asked[0].prompt read back wrong"
    );

    let detail = json!({
        "answer": "detailed",
        "detail": { "legs": "heavy", "energy": "low", "pain": "light", "pause": "travel" }
    });
    let (status, _) = change(&fx, &who, body["id"].as_str().unwrap(), detail).await;
    assert_eq!(status, StatusCode::OK, "bug: status read back wrong");
    assert_eq!(
        coach_notices(&fx, &coach, &coach_room).await.len(),
        1,
        "the coach is told once a day"
    );
    assert_eq!(
        card_of(&fx, &who, &body).await["check_in"]["coach_alerted"],
        true,
        "bug: a change rewrote the card and lost that the coach was told today"
    );
    // Told once already today, so the change's proposal still says the coach
    // was told and decides.
    let asked = proposals(&fx, who.user.id, 2).await;
    assert!(
        asked[1].prompt.starts_with("COACHED answered: "),
        "bug: a change of an answer the coach was told of today is proposed to as one without a coach: {}",
        asked[1].prompt
    );
}

/// The alert asks for the athlete's sharing of their training and nothing
/// more: a coach the athlete does not let read their wellness, as every
/// membership starts, is told of pain or illness.
#[tokio::test]
async fn a_coach_who_reads_training_only_is_told_of_pain_or_illness() {
    let fx = fixture().await;
    let who = athlete(&fx, "training-only-answer@example.com").await;
    let coach = athlete(&fx, "training-only-coach@example.com").await;
    let room = coached_group(&fx, &who, &coach, true).await;
    let member = fx
        .resources
        .common
        .repos
        .groups
        .list_members(&group_of(&fx, &coach, &room).await)
        .await
        .unwrap()
        .into_iter()
        .find(|member| member.user_id == who.user.id)
        .expect("test setup bug: the athlete is not a member of the coach's group");
    assert!(
        member.coach_sharing_consent && !member.coach_consents.wellness_read,
        "test setup bug: the athlete does not share their training only"
    );

    let (status, body) = answer(&fx, &who, json!({ "answer": "pain_or_ill" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["coach_alerted"], true,
        "bug: a coach who reads the athlete's training only was not alerted"
    );
    assert_eq!(
        coach_notices(&fx, &coach, &room).await.len(),
        1,
        "bug: a coach without the wellness grant was not told of pain or illness"
    );
    let asked = proposals(&fx, who.user.id, 1).await;
    assert_eq!(
        asked[0].prompt, "COACHED answered: Pain or ill",
        "bug: an athlete whose coach was told is proposed to as one without a coach"
    );
}

/// A coach whose coach access was withdrawn reads nothing of the athlete, so
/// they are not told, and the athlete is not told that a coach was.
#[tokio::test]
async fn a_coach_without_coach_access_is_not_told_of_pain_or_illness() {
    let fx = fixture().await;
    let who = athlete(&fx, "no-access-answer@example.com").await;
    let coach = athlete(&fx, "no-access-coach@example.com").await;
    let room = coached_group(&fx, &who, &coach, true).await;
    fx.resources
        .common
        .repos
        .users
        .set_manages_roster(coach.user.id, false)
        .await
        .unwrap();

    let (status, body) = answer(&fx, &who, json!({ "answer": "pain_or_ill" })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["coach_alerted"], false,
        "bug: the athlete is told a coach without coach access was alerted"
    );
    assert_eq!(
        coach_notices(&fx, &coach, &room).await,
        Vec::<(String, bool)>::new(),
        "bug: a coach without coach access was told of pain or illness"
    );
    let asked = proposals(&fx, who.user.id, 1).await;
    assert_eq!(
        asked[0].prompt, "SELF answered: Pain or ill",
        "bug: the proposal says a coach was told when none was"
    );
}

/// An answer that reports nothing worrying tells nobody.
#[tokio::test]
async fn a_light_answer_tells_no_coach() {
    let fx = fixture().await;
    let who = athlete(&fx, "light-answer@example.com").await;
    let coach = athlete(&fx, "light-coach@example.com").await;
    let room = coached_group(&fx, &who, &coach, true).await;

    let detail = json!({
        "answer": "detailed",
        "detail": { "legs": "heavy", "energy": "low", "pain": "none" }
    });
    let (status, body) = answer(&fx, &who, detail).await;
    assert_eq!(status, StatusCode::CREATED, "bug: status read back wrong");
    assert_eq!(
        body["coach_alerted"], false,
        "bug: body['coach_alerted'] read back wrong"
    );
    assert_eq!(
        card_of(&fx, &who, &body).await["check_in"]["coach_alerted"],
        false,
        "bug: the card of an answer that told nobody says the coach was told"
    );
    assert_eq!(
        coach_notices(&fx, &coach, &room).await,
        Vec::<(String, bool)>::new(),
        "bug: coach_notices(&fx, &coach, &room).await read back wrong"
    );
    let asked = proposals(&fx, who.user.id, 1).await;
    assert!(
        asked[0].prompt.starts_with("DECIDES answered: "),
        "bug: a light answer's proposal is not the one where the coach decides and was told \
         nothing: {}",
        asked[0].prompt
    );
}

/// The athlete picks the hour their check-in goes out, 5 to 23; the cadence
/// they chose stays, and an hour outside the day's wakes is refused.
#[tokio::test]
async fn the_athlete_picks_the_check_in_hour() {
    let fx = fixture().await;
    let who = athlete(&fx, "hour-answer@example.com").await;

    let set: Value = AxumTestRequest::put("/api/me/check-in")
        .header("Authorization", &who.token)
        .json(&json!({ "cadence": "daily", "local_hour": 6 }))
        .send(fx.router.clone())
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(
        set,
        json!({ "cadence": "daily", "local_hour": 6 }),
        "bug: set read back wrong"
    );

    let kept: Value = AxumTestRequest::put("/api/me/check-in")
        .header("Authorization", &who.token)
        .json(&json!({ "cadence": "weekly" }))
        .send(fx.router.clone())
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(
        kept,
        json!({ "cadence": "weekly", "local_hour": 6 }),
        "the hour stays"
    );

    for hour in [4, 24] {
        AxumTestRequest::put("/api/me/check-in")
            .header("Authorization", &who.token)
            .json(&json!({ "cadence": "daily", "local_hour": hour }))
            .send(fx.router.clone())
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        fx.resources
            .common
            .repos
            .check_in_preferences
            .check_in_cadence(who.tenant_id, who.user.id)
            .await
            .unwrap(),
        Some(CheckInCadence::Weekly),
        "a refused hour changes nothing"
    );
}

/// A group in the athlete's tenant with `coach`, who holds coach access, as
/// its human coach, the athlete a member who shares (`shares`) their training
/// with the coach and nothing more, and the coach's own copy of its chat.
/// That copy's id.
async fn coached_group(fx: &Fixture, who: &Athlete, coach: &Athlete, shares: bool) -> String {
    let repos = &fx.resources.common.repos;
    repos
        .users
        .set_manages_roster(coach.user.id, true)
        .await
        .unwrap();
    let agent = repos
        .agents
        .create_system_agent(
            who.user.id,
            who.tenant_id,
            &CreateSystemAgentRequest {
                title: "Check-in Coach".to_owned(),
                description: None,
                system_prompt: "You are a concise test coach.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                visibility: AgentVisibility::Global,
            },
        )
        .await
        .unwrap();
    let group_id = Uuid::new_v4();
    let now = Timestamp::now();
    repos
        .groups
        .create_group(
            who.tenant_id,
            &CoachingGroup {
                id: group_id,
                tenant_id: who.tenant_id.to_string(),
                name: "Check-in Group".to_owned(),
                description: None,
                agent_id: agent.id.to_string(),
                owner_id: who.user.id,
                coach_user_id: Some(coach.user.id),
                peer_data_sharing: false,
                respond_mode: GroupRespondMode::Mentions,
                digest_mode: GroupDigestMode::Off,
                max_members: 10,
                is_active: true,
                channel_type: None,
                channel_chat_id: None,
                chat_connection: None,
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .unwrap();
    repos
        .groups
        .add_member(&GroupMember {
            id: Uuid::new_v4(),
            group_id,
            user_id: who.user.id,
            tenant_id: who.tenant_id.to_string(),
            role: GroupRole::Owner,
            peer_sharing_consent: false,
            coach_sharing_consent: shares,
            coach_sharing_consent_at: None,
            coach_consents: CoachConsents::default(),
            consent_given_at: now,
            joined_at: now,
            left_at: None,
            display_name: None,
        })
        .await
        .unwrap();
    repos
        .chat
        .create_conversation(
            &coach.user.id.to_string(),
            coach.tenant_id,
            "Check-in Group",
            "test-model",
            None,
            Some(&group_id.to_string()),
        )
        .await
        .unwrap()
        .id
}

/// The group whose chat `room`, the coach's copy, belongs to.
async fn group_of(fx: &Fixture, coach: &Athlete, room: &str) -> String {
    fx.resources
        .common
        .repos
        .chat
        .get_conversation(room, &coach.user.id.to_string(), coach.tenant_id)
        .await
        .unwrap()
        .and_then(|conversation| conversation.group_id)
        .expect("test setup bug: the coach's room belongs to no group")
}

/// The platform's notices in the coach's copy of the group's chat: their
/// text, and whether they stay on Dravr's own surfaces.
async fn coach_notices(fx: &Fixture, coach: &Athlete, room: &str) -> Vec<(String, bool)> {
    fx.resources
        .common
        .repos
        .chat
        .get_messages(room, &coach.user.id.to_string(), coach.tenant_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|row| row.role == "assistant")
        .map(|row| (row.content, row.transport_policy.is_first_party_only()))
        .collect()
}
