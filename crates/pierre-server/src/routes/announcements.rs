// ABOUTME: Admin-triggered one-time announcements: POST /admin/announcements/{workout-credit,legal-terms}, super-admin only
// ABOUTME: The sweep runs inside the request, so Cloud Run keeps the instance up exactly as long as it walks

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! One-time announcements an admin sends (carnet#2019).
//!
//! - `POST /admin/announcements/workout-credit` — tell every athlete with an
//!   intervals.icu calendar connected, and every user who holds coach access,
//!   that Dravr will end the workout names it writes with " · Dravr"
//!   ([`workout_credit`]). Run it again to reach athletes who connected
//!   intervals.icu since the last run.
//! - `POST /admin/announcements/legal-terms` — ask every account that owes
//!   the Terms, and is never refused for them, to accept them
//!   ([`legal_terms`], carnet#1081).
//!
//! Run them with `pierre-cli announce workout-credit` and `pierre-cli
//! announce legal-terms`, which call them with the super-admin token
//! `pierre-cli auth login` caches.
//!
//! The answer is counts only: each message's own (`athletes_sent` and
//! `coaches_sent`, or `accounts_sent`), then `already_sent`, `skipped`,
//! `deferred`, `failed` and `completed`. Calling it again tells nobody twice:
//! it reaches whoever was deferred for their quiet hours, failed, or was left
//! when a sweep's budget ran out (`completed: false`).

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
use crate::services::announcement::{announce, Announcement, AnnouncementReport};
use crate::services::legal_terms_announcement::LegalTerms;
use crate::services::workout_credit_announcement::WorkoutCredit;

/// The announcement routes, behind the admin-token middleware.
pub fn admin_routes(resources: Arc<ServerContext>, auth_service: AdminAuthService) -> Router {
    Router::new()
        .route("/admin/announcements/workout-credit", post(workout_credit))
        .route("/admin/announcements/legal-terms", post(legal_terms))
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
    sweep(&resources, &admin_token, &WorkoutCredit).await
}

/// `POST /admin/announcements/legal-terms`: walk every active user and ask
/// each account that owes the Terms without being refused for them to accept
/// them, once.
///
/// Super-admin only, for the reason [`workout_credit`] is.
///
/// # Errors
///
/// As [`workout_credit`].
async fn legal_terms(
    State(resources): State<Arc<ServerContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
) -> AppResult<impl IntoResponse> {
    sweep(&resources, &admin_token, &LegalTerms).await
}

/// Run `announcement`'s sweep for a super-admin token and answer its counts.
async fn sweep(
    resources: &Arc<ServerContext>,
    admin_token: &ValidatedAdminToken,
    announcement: &dyn Announcement,
) -> AppResult<Json<AnnouncementReport>> {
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
    let report = announce(resources, resolver.as_ref(), announcement).await?;
    Ok(Json(report))
}
