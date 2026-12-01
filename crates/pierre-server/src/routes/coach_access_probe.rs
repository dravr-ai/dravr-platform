// ABOUTME: The door Cloud Tasks delivers an Intervals.icu key link's roster probe to: read the roster, file, email admins
// ABOUTME: OIDC-verified like every internal delivery; runs the probe inside the request and answers 200

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `POST /internal/intervals-icu/coach-access-probe` (carnet#1920).
//!
//! The messaging router mounts it beside the connect follow-up, only where
//! Cloud Tasks delivers; locally the process runs each probe on a task of its
//! own and the path is absent.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use pierre_core::errors::AppResult;
use pierre_routes_auth::coach_access_probe::CoachAccessProbe;
use serde_json::{json, Value};

use crate::mcp::resources::ServerContext;
use crate::routes::internal_delivery::verified_runner;

/// `POST /internal/intervals-icu/coach-access-probe`: read the roster of the
/// key link the body names and file the coach-access request it is evidence
/// for, every step awaited inside this request.
///
/// The probe logs its own outcome and none fails the delivery: a failed read
/// waits for the next live roster read, which files the same request, so the
/// answer is 200 `done` either way.
///
/// # Errors
///
/// 401 for a missing or refused token; 400 for a body that is not a probe.
pub(crate) async fn deliver(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(probe): Json<CoachAccessProbe>,
) -> AppResult<(StatusCode, Json<Value>)> {
    verified_runner(&resources, &headers, "coach-access probe").await?;
    resources.coach_access_probe_runner().run(&probe).await;
    Ok((StatusCode::OK, Json(json!({ "status": "done" }))))
}
