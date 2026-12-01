// ABOUTME: The door Cloud Tasks delivers a queued website sign-in link request to: look the address up, mint, mail
// ABOUTME: OIDC-verified like every internal delivery; answers 200 whatever the address, so the queue stops retrying
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `POST /internal/website/sign-in-link` (carnet#1352).
//!
//! Mounted only where Cloud Tasks delivers; locally the send route runs the
//! work after its answer and the path is absent.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use pierre_core::errors::AppResult;
use pierre_routes_admin::handlers::website::{send_sign_in_link, WebsiteSignInLink};
use serde_json::{json, Value};

use crate::mcp::resources::ServerContext;
use crate::routes::internal_delivery::verified_runner;

/// The delivery route, where Cloud Tasks delivers; an empty router elsewhere.
pub fn internal_routes(resources: &Arc<ServerContext>) -> Router {
    if resources.common.turn_runner.cloud_tasks().is_none() {
        return Router::new();
    }
    // `website_sign_in_link::SIGN_IN_LINK_PATH`, spelled out: the route scan
    // reads only literal paths.
    Router::new()
        .route("/internal/website/sign-in-link", post(deliver))
        .with_state(Arc::clone(resources))
}

/// `POST /internal/website/sign-in-link`: look the address up and, when it
/// earns a link, mint and mail it.
///
/// Answers 200 `done` whether or not anything was sent: lookup, mint and mail
/// failures are logged by the work itself, which is best-effort as it was
/// when it ran after the send route's answer.
///
/// # Errors
///
/// 401 for a missing or refused token; 400 for a body that is not a link
/// request.
async fn deliver(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(link): Json<WebsiteSignInLink>,
) -> AppResult<(StatusCode, Json<Value>)> {
    verified_runner(&resources, &headers, "website sign-in link").await?;
    send_sign_in_link(
        &resources.common.repos,
        resources.common.email_service.as_deref(),
        &resources.common.config.website_base_url,
        &link,
    )
    .await;
    Ok((StatusCode::OK, Json(json!({ "status": "done" }))))
}
