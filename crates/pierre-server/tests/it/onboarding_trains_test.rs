// ABOUTME: HTTP tests for the `trains` field of GET /api/me/onboarding-status (carnet#2060)
// ABOUTME: Pins a coach who trains, one who does not, and an unanswered role reading null, never a guess
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{json, Value};

use common::{create_test_server_resources, create_test_user, generate_test_token};
use helpers::axum_test::AxumTestRequest;
use pierre_mcp_server::routes::onboarding::OnboardingRoutes;

/// A fresh account with the coach role recorded, its onboarding router and
/// bearer token.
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
    assert_eq!(resp.status_code(), StatusCode::NO_CONTENT, "{step_id}");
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
    assert_eq!(status["coaches_others"], true, "{status}");
    assert_eq!(status["trains"], true, "{status}");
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
    assert_eq!(status["trains"], false, "{status}");
}

/// The chat intake marks the PAR-Q alone; the answer reads the same.
#[tokio::test]
async fn the_chat_intakes_coach_only_answer_reads_false() {
    let (router, token) = coach().await;
    put_step(&router, &token, "parq", "not_applicable").await;

    assert_eq!(status(&router, &token).await["trains"], false);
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
    assert!(object["trains"].is_null(), "{status}");
}

/// A role question put off is no answer either.
#[tokio::test]
async fn a_skipped_role_question_reads_null() {
    let (router, token) = coach().await;
    put_step(&router, &token, "profile_type", "skipped").await;

    assert!(status(&router, &token).await["trains"].is_null());
}
