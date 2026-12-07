// ABOUTME: GET and PUT /api/me/reactions — key sessions before any choice, every choice stored, one user per row
// ABOUTME: Pins that the reaction choice is a server-side choice that defaults to key, a bad value is a 400, and an unsigned call is refused

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Athlete reaction choice suite (carnet#2022).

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
    let email = format!("reactions-{}@example.com", Uuid::new_v4());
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
    let mut request = Request::builder().method(method).uri("/api/me/reactions");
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
async fn an_athlete_who_chose_nothing_gets_key_sessions() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;
    let token = common::generate_test_token(&resources, &user).await;

    let (status, body) = call(&resources, Method::GET, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "reactions": "key" }),
        "bug: an athlete who chose nothing does not read key sessions"
    );
}

#[tokio::test]
async fn every_choice_is_stored_and_read_back() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;
    let other = athlete(&resources).await;
    let token = common::generate_test_token(&resources, &user).await;
    let other_token = common::generate_test_token(&resources, &other).await;

    for choice in ["every", "off", "key"] {
        let (status, body) = call(
            &resources,
            Method::PUT,
            Some(&token),
            Some(json!({ "reactions": choice })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!({ "reactions": choice }),
            "bug: the PUT does not answer with the stored choice"
        );
        let (_, body) = call(&resources, Method::GET, Some(&token), None).await;
        assert_eq!(
            body,
            json!({ "reactions": choice }),
            "bug: choosing {choice} was not stored"
        );
    }

    // Another athlete's choice is untouched.
    let (_, body) = call(&resources, Method::GET, Some(&other_token), None).await;
    assert_eq!(
        body,
        json!({ "reactions": "key" }),
        "bug: one athlete's choice reached another"
    );
}

#[tokio::test]
async fn a_value_that_is_not_a_choice_is_a_400_and_changes_nothing() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;
    let token = common::generate_test_token(&resources, &user).await;

    let (status, _) = call(
        &resources,
        Method::PUT,
        Some(&token),
        Some(json!({ "reactions": "off" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "premise: the choice is stored");

    for bad in ["all", "Key", "", "none"] {
        let (status, body) = call(
            &resources,
            Method::PUT,
            Some(&token),
            Some(json!({ "reactions": bad })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "bug: {bad:?} was not refused as a bad value: {body}"
        );
    }
    // A body that is not a choice at all is refused too.
    for bad in [json!({ "reactions": true }), json!({})] {
        let (status, _) = call(&resources, Method::PUT, Some(&token), Some(bad.clone())).await;
        assert!(
            status.is_client_error(),
            "bug: {bad} was accepted: {status}"
        );
    }

    let (_, body) = call(&resources, Method::GET, Some(&token), None).await;
    assert_eq!(
        body,
        json!({ "reactions": "off" }),
        "bug: a refused PUT changed the stored choice"
    );
}

#[tokio::test]
async fn the_choice_needs_a_signed_in_athlete() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (status, _) = call(&resources, Method::GET, None, None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "bug: an unsigned call read the choice"
    );
    let (status, _) = call(
        &resources,
        Method::PUT,
        None,
        Some(json!({ "reactions": "off" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "bug: an unsigned call wrote the choice"
    );
}
