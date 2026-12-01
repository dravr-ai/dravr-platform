// ABOUTME: The door Cloud Tasks delivers an in-app reply's unseen check to, a few seconds after the reply landed
// ABOUTME: OIDC-verified like a turn delivery; awaits the notification and answers 200 with what the check found

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `POST /internal/chat/unseen-reply` (carnet#1352).
//!
//! The messaging router mounts it beside the turn-run route, only where
//! Cloud Tasks delivers; locally the process holds each check as a timer and
//! the path is absent.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use pierre_core::errors::AppResult;
use serde_json::json;

use crate::mcp::resources::ServerContext;
use crate::routes::internal_delivery::verified_runner;
use crate::services::unseen_reply::{check_and_notify, UnseenReply};

/// `POST /internal/chat/unseen-reply`: notify the athlete of the reply the
/// body names, unless they have read it.
///
/// Authenticated by the OIDC token alone, exactly as a turn delivery is: the
/// backend runs with invoker IAM off. The notification is awaited, so it has
/// left when this answers. `seen`, `notified` and `no_service` all answer
/// 200: a notification that partly went out is never retried into a second
/// push.
///
/// # Errors
///
/// 401 for a missing or refused token; 404 when the Cloud Tasks runner is not
/// in use; 400 for a body naming a tenant or room that does not parse.
pub async fn deliver(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(reply): Json<UnseenReply>,
) -> AppResult<impl IntoResponse> {
    verified_runner(&resources, &headers, "unseen-reply check").await?;
    let check = check_and_notify(&resources, &reply).await?;
    Ok((StatusCode::OK, Json(json!({ "status": check.as_str() }))))
}
