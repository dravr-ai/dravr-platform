// ABOUTME: POST /internal/landings/{id}/run — the request Cloud Tasks delivers to run one recorded workout landing
// ABOUTME: Verifies the task's OIDC token, claims the landing row, and runs the coach's reaction inside the request

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The landing as a request Cloud Run can see (carnet#1352).
//!
//! A live write records each workout it landed and enqueues its id
//! ([`crate::services::session_landing_jobs`]); Cloud Tasks delivers this
//! request, and the reaction runs inside it, so the instance holds CPU for
//! its whole run. The route exists only where the Cloud Tasks runner is in
//! use; locally the run is spawned on the in-process tracker.
//!
//! The answer tells Cloud Tasks what to do next: `200` closes the task — the
//! landing ran, or is already gone; `409` asks for a retry — a live run holds
//! the row. Never `429` or `503`: Cloud Tasks throttles the whole queue on
//! those, turns included.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use serde::Deserialize;
use serde_json::json;

use crate::mcp::resources::ServerContext;
use crate::routes::internal_delivery::verified_runner;
use crate::services::session_landing_jobs::{run_landing_job, LandingRun};

/// The landing delivery route, mounted only where Cloud Tasks delivers.
pub fn internal_landing_routes(resources: &ServerContext) -> Router<Arc<ServerContext>> {
    let router = Router::new();
    if resources.common.turn_runner.cloud_tasks().is_some() {
        // `session_landing_jobs::landing_path`, spelled out: the route scan
        // reads only literal paths.
        router.route("/internal/landings/{id}/run", post(run_landing))
    } else {
        router
    }
}

/// The body a landing task carries: the tenant the row lives under, so the
/// claim runs under the tenant filter every statement on the table has.
#[derive(Debug, Deserialize)]
pub struct RunLandingBody {
    /// Tenant of the recorded landing.
    pub tenant_id: String,
}

/// `POST /internal/landings/{id}/run`: run the recorded landing `id`.
///
/// # Errors
///
/// 401 for a missing or refused token; 400 for a body naming no tenant; an
/// error when the ledger cannot be read or written, which Cloud Tasks
/// retries.
pub async fn run_landing(
    State(resources): State<Arc<ServerContext>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<RunLandingBody>,
) -> AppResult<impl IntoResponse> {
    verified_runner(&resources, &headers, "landing delivery").await?;
    let tenant_id = TenantId::parse_str(&body.tenant_id)
        .map_err(|_| AppError::invalid_input("the landing task names no tenant"))?;
    let run = run_landing_job(&resources.mcp.session_landed, tenant_id, &id).await?;
    Ok((status_of(run), Json(json!({ "status": run.as_str() }))))
}

/// The answer a run gets: a held row is retried, everything else closes the
/// task.
const fn status_of(run: LandingRun) -> StatusCode {
    match run {
        LandingRun::Ran | LandingRun::Gone => StatusCode::OK,
        LandingRun::Held => StatusCode::CONFLICT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_held_landing_asks_cloud_tasks_to_retry() {
        assert_eq!(
            status_of(LandingRun::Ran),
            StatusCode::OK,
            "bug: a landing that ran is retried"
        );
        assert_eq!(
            status_of(LandingRun::Gone),
            StatusCode::OK,
            "bug: a landing that already ran is retried forever"
        );
        assert_eq!(
            status_of(LandingRun::Held),
            StatusCode::CONFLICT,
            "bug: a landing a live run holds closes its task, so a run that dies leaves it to the sweep"
        );
    }
}
