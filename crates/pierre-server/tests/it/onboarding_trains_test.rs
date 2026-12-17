// ABOUTME: HTTP tests for the `trains` and `self_coached` fields of GET /api/me/onboarding-status (carnet#2060)
// ABOUTME: Pins a coach who trains, one who does not, an unanswered role reading null, and who owns their plan
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::held_group_invite_test::{athlete, Coach};
use crate::helpers;

use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{json, Value};

use common::{create_test_server_resources, create_test_user, generate_test_token};
use helpers::axum_test::AxumTestRequest;
use pierre_mcp_server::routes::onboarding::OnboardingRoutes;

/// A fresh account with the coach role recorded and no coach access yet (the
/// pending coach, carnet#1529), its onboarding router and bearer token.
async fn coach() -> (axum::Router, String) {
    let resources = create_test_server_resources()
        .await
        .expect("server resources");
    let (user_id, user) = create_test_user(&resources.agent.database)
        .await
        .expect("test user");
    resources
        .agent
        .database
        .repositories()
        .users
        .set_coaches_others(user_id, true)
        .await
        .unwrap();
    let token = format!("Bearer {}", generate_test_token(&resources, &user).await);
    (OnboardingRoutes::routes(Arc::clone(&resources)), token)
}

/// Write one step the way the wizard does.
async fn put_step(router: &axum::Router, token: &str, step_id: &str, status: &str) {
    let resp = AxumTestRequest::put(&format!("/api/me/onboarding/steps/{step_id}"))
        .header("Authorization", token)
        .json(&json!({ "status": status }))
        .send(router.clone())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::NO_CONTENT,
        "test setup bug: the {step_id} row was not written"
    );
}

async fn status(router: &axum::Router, token: &str) -> Value {
    AxumTestRequest::get("/api/me/onboarding-status")
        .header("Authorization", token)
        .send(router.clone())
        .await
        .assert_status(StatusCode::OK)
        .json()
}

/// « J'entraîne et je m'entraîne »: the role answered, the athlete steps kept.
#[tokio::test]
async fn a_coach_who_trains_reads_true() {
    let (router, token) = coach().await;
    put_step(&router, &token, "profile_type", "complete").await;

    let status = status(&router, &token).await;
    assert_eq!(
        status["coaches_others"], true,
        "test setup bug: the coach role is not recorded: {status}"
    );
    assert_eq!(
        status["trains"], true,
        "bug: a coach who keeps the athlete steps does not read as training: {status}"
    );
}

/// « J'entraîne d'autres personnes » alone: the wizard marks both athlete
/// steps `not_applicable`.
#[tokio::test]
async fn a_coach_who_does_not_train_reads_false() {
    let (router, token) = coach().await;
    put_step(&router, &token, "about_you", "not_applicable").await;
    put_step(&router, &token, "parq", "not_applicable").await;
    put_step(&router, &token, "profile_type", "complete").await;

    let status = status(&router, &token).await;
    assert_eq!(
        status["trains"], false,
        "bug: a coach who waived the athlete steps still reads as training: {status}"
    );
}

/// The chat intake marks the PAR-Q alone; the answer reads the same.
#[tokio::test]
async fn the_chat_intakes_coach_only_answer_reads_false() {
    let (router, token) = coach().await;
    put_step(&router, &token, "parq", "not_applicable").await;

    assert_eq!(
        status(&router, &token).await["trains"],
        false,
        "the PAR-Q waiver alone is the coach-only answer"
    );
}

/// No role answer recorded: the field is present and `null`, so a client can
/// tell "unknown" from either answer and keeps the athlete side open.
#[tokio::test]
async fn an_account_whose_answer_is_missing_reads_null() {
    let (router, token) = coach().await;

    let status = status(&router, &token).await;
    let object = status.as_object().expect("a JSON object");
    assert!(
        object.contains_key("trains"),
        "the key is always served: {status}"
    );
    assert!(
        object["trains"].is_null(),
        "bug: an answer never given is served as one: {status}"
    );
}

/// A role question put off is no answer either.
#[tokio::test]
async fn a_skipped_role_question_reads_null() {
    let (router, token) = coach().await;
    put_step(&router, &token, "profile_type", "skipped").await;

    assert!(
        status(&router, &token).await["trains"].is_null(),
        "a role put off is no answer"
    );
}

/// Coach access granted (carnet#1521) changes nothing of the answer: whether
/// a coach trains is their role answer, never their access.
#[tokio::test]
async fn a_granted_coach_reads_the_answer_they_gave() {
    let resources = create_test_server_resources()
        .await
        .expect("server resources");
    let (user_id, user) = create_test_user(&resources.agent.database)
        .await
        .expect("test user");
    let users = &resources.agent.database.repositories().users;
    users.set_coaches_others(user_id, true).await.unwrap();
    users.set_manages_roster(user_id, true).await.unwrap();
    let token = format!("Bearer {}", generate_test_token(&resources, &user).await);
    let router = OnboardingRoutes::routes(Arc::clone(&resources));

    assert!(
        status(&router, &token).await["trains"].is_null(),
        "access granted is no role answer"
    );
    put_step(&router, &token, "about_you", "not_applicable").await;
    put_step(&router, &token, "parq", "not_applicable").await;
    put_step(&router, &token, "profile_type", "complete").await;
    assert_eq!(
        status(&router, &token).await["trains"],
        false,
        "access never overrides the answer"
    );
}

/// A coach in no one else's group owns their plan.
#[tokio::test]
async fn a_coach_in_no_coached_group_owns_their_plan() {
    let (router, token) = coach().await;
    put_step(&router, &token, "profile_type", "complete").await;

    let status = status(&router, &token).await;
    assert_eq!(
        status["self_coached"], true,
        "bug: a coach in no group reads as coached: {status}"
    );
}

/// A coach who trains in another coach's group, sharing with them, does not
/// own their plan: that coach may write it.
#[tokio::test]
async fn a_coach_who_shares_with_another_coach_is_not_self_coached() {
    let resources = create_test_server_resources()
        .await
        .expect("server resources");
    let repos = &resources.common.repos;
    let head = Coach::new(&resources, 10).await;
    assert!(
        repos
            .groups
            .set_group_coach_user(&head.group_id.to_string(), Some(head.id), head.tenant)
            .await
            .unwrap(),
        "test setup bug: the owner was not seated as the group's coach"
    );
    let (user, _) = athlete(&resources, "coached-coach").await;
    repos.users.set_coaches_others(user.id, true).await.unwrap();
    let token = format!("Bearer {}", generate_test_token(&resources, &user).await);
    let router = OnboardingRoutes::routes(Arc::clone(&resources));
    put_step(&router, &token, "profile_type", "complete").await;
    assert_eq!(
        status(&router, &token).await["self_coached"],
        true,
        "in no group yet, the plan is theirs"
    );

    let invite = head.invite(&resources, None).await;
    resources
        .group_service()
        .join_group(&invite.code, user.id, head.tenant)
        .await
        .unwrap();

    let status = status(&router, &token).await;
    assert_eq!(
        status["trains"], true,
        "bug: being coached changed the role answer: {status}"
    );
    assert_eq!(
        status["self_coached"], false,
        "bug: a coach who shares with another coach reads as owning their plan: {status}"
    );
}
