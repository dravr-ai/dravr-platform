// ABOUTME: Admin-triggered one-time announcements: POST /admin/announcements/workout-credit, super-admin only
// ABOUTME: The sweep runs inside the request, so Cloud Run keeps the instance up exactly as long as it walks

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! One-time announcements an admin sends (carnet#2019).
//!
//! - `POST /admin/announcements/workout-credit` — tell every athlete with an
//!   intervals.icu calendar connected, and every user who holds coach access,
//!   that Dravr will end the workout names it writes with " · Dravr"
//!   ([`workout_credit`]). Run it once the strings are in the catalogue and
//!   before the `dravr_workout_credit` flag is armed.
//!
//! Run it with `pierre-cli announce workout-credit`, which calls it with the
//! super-admin token `pierre-cli auth login` caches.
//!
//! The answer is counts only:
//! `{"athletes_sent", "coaches_sent", "already_sent", "skipped", "deferred",
//! "failed", "completed"}`. Calling it again tells nobody twice: it reaches
//! whoever was deferred for their quiet hours, failed, or was left when a
//! sweep's budget ran out (`completed: false`).

use std::sync::Arc;

use axum::extract::State;
use axum::middleware;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Extension, Json, Router};
use pierre_core::admin::models::ValidatedAdminToken;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_routes_admin::auth::middleware::admin_auth_middleware;
use pierre_routes_admin::auth::service::AdminAuthService;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::config_adapter_resolver;
use crate::services::workout_credit_announcement::announce_workout_credit;

/// The announcement routes, behind the admin-token middleware.
pub fn admin_routes(resources: Arc<ServerContext>, auth_service: AdminAuthService) -> Router {
    Router::new()
        .route("/admin/announcements/workout-credit", post(workout_credit))
        .with_state(resources)
        .layer(middleware::from_fn_with_state(
            auth_service,
            admin_auth_middleware,
        ))
}

/// `POST /admin/announcements/workout-credit`: walk every active user and
/// tell each the workout credit announcement they are owed, once.
///
/// Super-admin only: it writes to every athlete and coach on the platform,
/// whichever tenant they belong to, so no tenant-scoped token may start it.
///
/// # Errors
///
/// `PermissionDenied` for an admin token without the super-admin flag;
/// `ResourceUnavailable` when the catalogue has no words for the messages
/// yet; a database error when a page of users cannot be read.
async fn workout_credit(
    State(resources): State<Arc<ServerContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
) -> AppResult<impl IntoResponse> {
    if !admin_token.is_super_admin {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "Sending an announcement requires a super-admin token",
        ));
    }
    let resolver = config_adapter_resolver(
        Arc::clone(&resources.common.repos),
        Arc::clone(&resources.mcp.channel_adapters),
    );
    let report = announce_workout_credit(&resources, resolver.as_ref()).await?;
    Ok(Json(report))
}
