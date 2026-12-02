// ABOUTME: The door Cloud Tasks delivers a provider connect's follow-up to: backfill or first read, first post, walk
// ABOUTME: OIDC-verified like every internal delivery; runs the follow-up inside the request and answers 200

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `POST /internal/connect/follow-up` (carnet#1352).
//!
//! The messaging router mounts it beside the turn-run route and the sign-in
//! follow-up, only where Cloud Tasks delivers; locally the process runs each
//! follow-up on a task of its own and the path is absent.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use pierre_core::errors::AppResult;
use pierre_routes_auth::connect_follow_up::ConnectFollowUp;
use serde_json::{json, Value};

use crate::mcp::resources::ServerContext;
use crate::routes::internal_delivery::verified_runner;

/// `POST /internal/connect/follow-up`: run the connect follow-up the body
/// names, every step awaited inside this request.
///
/// Each step logs its own outcome and none fails the delivery: a redelivery
/// would read the provider again and is safe — the first post is claimed once
/// per athlete and the history walk is idempotent — but would only repeat
/// what already failed, so the answer is 200 `done` either way.
///
/// # Errors
///
/// 401 for a missing or refused token; 400 for a body that is not a
/// follow-up.
pub async fn deliver(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(follow_up): Json<ConnectFollowUp>,
) -> AppResult<(StatusCode, Json<Value>)> {
    verified_runner(&resources, &headers, "connect follow-up").await?;
    resources.connect_follow_up_runner().run(&follow_up).await;
    Ok((StatusCode::OK, Json(json!({ "status": "done" }))))
}
