// ABOUTME: GET and PUT /api/me/workout-preferences — the credit on before any choice, turning it off stored, one user per row
// ABOUTME: Pins that the Dravr credit is a server-side choice that defaults on, a PUT merges, and an unsigned call is refused

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Athlete workout preferences suite (carnet#2019).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use pierre_core::models::User;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::athlete_home::athlete_home_routes;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

async fn athlete(resources: &Arc<ServerContext>) -> User {
    let email = format!("workout-prefs-{}@example.com", Uuid::new_v4());
    let (_, user, _) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .expect("test user");
    user
}

async fn call(
    resources: &Arc<ServerContext>,
    method: Method,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri("/api/me/workout-preferences");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => request.body(Body::empty()).unwrap(),
    };
    let response = athlete_home_routes()
        .with_state(Arc::clone(resources))
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn an_athlete_who_chose_nothing_credits_dravr() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;
    let token = common::generate_test_token(&resources, &user).await;

    let (status, body) = call(&resources, Method::GET, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "credit_dravr": true }),
        "bug: an athlete who chose nothing does not read the credit on"
    );
}

#[tokio::test]
async fn turning_the_credit_off_is_stored_and_can_be_undone() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;
    let other = athlete(&resources).await;
    let token = common::generate_test_token(&resources, &user).await;
    let other_token = common::generate_test_token(&resources, &other).await;

    let (status, body) = call(
        &resources,
        Method::PUT,
        Some(&token),
        Some(json!({ "credit_dravr": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "credit_dravr": false }),
        "bug: the PUT does not answer with the stored choice"
    );

    // A later read sees the stored choice.
    let (_, body) = call(&resources, Method::GET, Some(&token), None).await;
    assert_eq!(
        body,
        json!({ "credit_dravr": false }),
        "bug: turning the credit off was not stored"
    );
    // Another athlete's choice is untouched.
    let (_, body) = call(&resources, Method::GET, Some(&other_token), None).await;
    assert_eq!(
        body,
        json!({ "credit_dravr": true }),
        "bug: one athlete's choice reached another"
    );

    // Settings turns it back on.
    let (status, body) = call(
        &resources,
        Method::PUT,
        Some(&token),
        Some(json!({ "credit_dravr": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = call(&resources, Method::GET, Some(&token), None).await;
    assert_eq!(
        body,
        json!({ "credit_dravr": true }),
        "bug: turning the credit back on was not stored"
    );
}

#[tokio::test]
async fn a_put_without_the_field_keeps_the_stored_choice() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;
    let token = common::generate_test_token(&resources, &user).await;

    let (status, _) = call(
        &resources,
        Method::PUT,
        Some(&token),
        Some(json!({ "credit_dravr": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "premise: the choice is stored");

    let (status, body) = call(&resources, Method::PUT, Some(&token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "credit_dravr": false }),
        "bug: a PUT naming nothing reset the stored choice"
    );
}

#[tokio::test]
async fn a_put_with_a_non_boolean_choice_is_rejected() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;
    let token = common::generate_test_token(&resources, &user).await;

    let (status, _) = call(
        &resources,
        Method::PUT,
        Some(&token),
        Some(json!({ "credit_dravr": "no" })),
    )
    .await;
    assert!(status.is_client_error(), "{status}");
    let (_, body) = call(&resources, Method::GET, Some(&token), None).await;
    assert_eq!(
        body,
        json!({ "credit_dravr": true }),
        "bug: a rejected PUT changed the stored choice"
    );
}

#[tokio::test]
async fn the_preferences_need_a_signed_in_athlete() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (status, _) = call(&resources, Method::GET, None, None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "bug: an unsigned call read the preferences"
    );
    let (status, _) = call(
        &resources,
        Method::PUT,
        None,
        Some(json!({ "credit_dravr": false })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "bug: an unsigned call wrote the preferences"
    );
}
