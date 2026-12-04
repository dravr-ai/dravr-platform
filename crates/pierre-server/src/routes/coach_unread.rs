// ABOUTME: GET /api/coach/unread — how many of the coach's athletes wrote in their room since the coach last read it, and where
// ABOUTME: The « Mes athlètes » badge, served from services::coach_unread; outside clients are refused as the digest refuses them

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach's unread athletes (carnet#1988).
//!
//! `GET /api/coach/unread` → `{"unread_athletes": n, "athletes": [{"user_id",
//! "group_id"}]}`: what [`unread_athletes`] decides, so a client shows the
//! count it is served and never sums rows. Cheap enough to read each time the
//! coach comes back from a room: no provider read, no roster read recorded on
//! any athlete's log.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_middleware::AuthenticatedUser;
use pierre_tool_runtime::first_party_tools::EXTERNAL_TRANSPORT_REASON;
use serde_json::json;

use crate::mcp::resources::ServerContext;
use crate::routes::coach_roster::roster_groups;
use crate::services::coach_unread::unread_athletes;

/// Mount-helper for the unread read.
#[derive(Debug)]
pub struct CoachUnreadRoutes;

impl CoachUnreadRoutes {
    /// The unread read. It requires a session; only a coach who may read a
    /// roster reaches it.
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        Router::new()
            .route("/api/coach/unread", get(handle_unread))
            .with_state(resources)
    }
}

/// The refusal of the unread read to an outside client: it names athletes
/// who wrote to the coach, read on Dravr's own surfaces, as the morning
/// digest is.
fn unread_outside() -> AppError {
    let mut error = AppError::new(
        ErrorCode::PermissionDenied,
        "Who wrote to you is read in Dravr's own app or channels, not over this interface.",
    );
    error.details = Some(Box::new(json!({ "reason": EXTERNAL_TRANSPORT_REASON })));
    error
}

/// `GET /api/coach/unread`.
///
/// # Errors
///
/// 403 when the caller may not read a roster or is an outside client; the
/// repository error otherwise.
pub async fn handle_unread(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    if auth.acts_for_outside_client() {
        return Err(unread_outside());
    }
    let repos = &resources.common.repos;
    let groups = roster_groups(repos, auth.user_id).await?;
    let unread = unread_athletes(repos, auth.user_id, &groups).await?;
    Ok((StatusCode::OK, Json(unread)).into_response())
}
