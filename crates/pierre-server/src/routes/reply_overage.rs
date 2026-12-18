// ABOUTME: POST /internal/reply-overage/{turn_id}/send — the request Cloud Tasks delivers to report one sold extra reply
// ABOUTME: Verifies the task's OIDC token, then claims, reports and settles the reply inside the request (carnet#1062)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The report of one extra reply as a request Cloud Run can see.
//!
//! A reply sold as an extra reply queues a task for when it is due
//! ([`crate::services::reply_overage_jobs`]); Cloud Tasks delivers this
//! request, and the report runs inside it. The route exists only where the
//! Cloud Tasks runner is in use; elsewhere the sweep reports each row.
//!
//! The answer tells Cloud Tasks what to do next: `200` closes the task — the
//! reply was reported, has nothing left to report, or failed and queued its
//! own next attempt; `409` asks for a retry — the row is not due yet, or a
//! live sender holds it. The duplicate window lives in the claim, so no
//! retry of this route can report a row past it. Never `429` or `503`: Cloud
//! Tasks throttles the whole queue on those.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use pierre_core::errors::{AppError, AppResult};
use pierre_services::reply_overage::SendOutcome;
use serde_json::json;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::internal_delivery::verified_runner;
use crate::services::reply_overage_jobs::{send_extra_reply, ExtrasRuntime};

/// The extra reply delivery route, mounted only where Cloud Tasks delivers.
pub fn internal_reply_overage_routes(resources: &ServerContext) -> Router<Arc<ServerContext>> {
    let router = Router::new();
    if resources.common.turn_runner.cloud_tasks().is_some() {
        // `reply_overage_jobs::extra_reply_path`, spelled out: the route scan
        // reads only literal paths.
        router.route(
            "/internal/reply-overage/{turn_id}/send",
            post(send_extra_reply_route),
        )
    } else {
        router
    }
}

/// `POST /internal/reply-overage/{turn_id}/send`: report the extra reply
/// `turn_id` sold.
///
/// # Errors
///
/// 401 for a missing or refused token; 400 for a turn that is not a uuid;
/// an error when the ledger cannot be read or written, which Cloud Tasks
/// retries.
async fn send_extra_reply_route(
    State(resources): State<Arc<ServerContext>>,
    Path(turn_id): Path<String>,
    headers: HeaderMap,
) -> AppResult<impl IntoResponse> {
    let runner = verified_runner(&resources, &headers, "extra reply delivery").await?;
    let turn_id = Uuid::parse_str(&turn_id)
        .map_err(|_| AppError::invalid_input("the extra reply task names no turn"))?;
    let runtime = ExtrasRuntime::of(&resources);
    let outcome = send_extra_reply(&runtime, runner, turn_id).await?;
    Ok((
        status_of(outcome),
        Json(json!({ "status": outcome.as_str() })),
    ))
}

/// The answer a report gets: a row not due yet is retried, everything else
/// closes the task.
const fn status_of(outcome: SendOutcome) -> StatusCode {
    match outcome {
        SendOutcome::Sent | SendOutcome::Gone | SendOutcome::Retry { .. } => StatusCode::OK,
        SendOutcome::NotDue => StatusCode::CONFLICT,
    }
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;

    use super::*;

    #[test]
    fn only_a_row_not_due_yet_asks_cloud_tasks_to_retry() {
        assert_eq!(
            status_of(SendOutcome::Sent),
            StatusCode::OK,
            "bug: a reported reply is reported again"
        );
        assert_eq!(
            status_of(SendOutcome::Gone),
            StatusCode::OK,
            "bug: a reply with nothing to report is retried forever"
        );
        assert_eq!(
            status_of(SendOutcome::Retry {
                at: Timestamp::now(),
                attempts: 1
            }),
            StatusCode::OK,
            "bug: a failed report is retried by both its own next task and Cloud Tasks"
        );
        assert_eq!(
            status_of(SendOutcome::NotDue),
            StatusCode::CONFLICT,
            "bug: a row a live sender holds closes its task, so a sender that dies leaves it to the sweep"
        );
    }
}
