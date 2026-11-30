// ABOUTME: GET and PUT /api/me/check-in — how often and at what hour the coach checks in with the athlete (carnet#831, carnet#1855)
// ABOUTME: Asked during onboarding on web and mobile, changed in Settings; off is always a valid answer
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's check-in cadence.
//!
//! - `GET /api/me/check-in` — `{"cadence": "daily" | "three_per_week" |
//!   "weekly" | "off" | null, "local_hour": 8}`. `null` is an athlete who
//!   never chose: they are never checked in on, and the onboarding step asks
//!   them. `local_hour` is the local hour a due check-in goes out from: the
//!   one the athlete chose, else [`CHECK_IN_HOUR`], so a surface that names
//!   the time keeps no copy of it.
//! - `PUT /api/me/check-in` with `{"cadence": "…", "local_hour": 7}` — store
//!   the choice and answer as `GET` does. `local_hour` is optional: left out,
//!   the hour stays as it was; given, it is 5 to 23 (nothing wakes earlier),
//!   and the athlete's check-in moves to it (carnet#1855).
//!
//! - `POST /api/me/session-sync/{date}/answer` with `{"answer":
//!   "not_done" | "done_without_watch" | "open_provider_app"}` — the id of
//!   the notification button the athlete tapped, as their answer to the one question asked when nothing synced after the planned
//!   session of `{date}` (carnet#1858); `{"recorded": true}` for the call that
//!   recorded it, `false` when it was never asked for that day or was answered.
//!
//! The athlete answers the check-in itself under `/api/me/check-in/answers`
//! (`check_in_answers`).
//!
//! Stored per athlete and per tenant: the tenant is the one whose threads the
//! check-in lands in, the athlete's active tenant here.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::check_in::{is_check_in_hour, CHECK_IN_HOUR};
use pierre_core::models::{CheckInCadence, TenantId, NO_WAKE_BEFORE_HOUR};
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_runtime_context::require_tenant;
use pierre_services::athlete_notices::record_session_sync_answer;
use serde::{Deserialize, Serialize};
use tracing::info;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
#[cfg(feature = "client-messaging")]
use crate::services::routine_engine;

/// Body of `GET` and `PUT /api/me/check-in`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct CheckInBody {
    /// The cadence the athlete chose, or `null` when they never chose one.
    pub cadence: Option<CheckInCadence>,
    /// The local hour a due check-in goes out from.
    pub local_hour: u32,
}

impl CheckInBody {
    /// The body for `cadence` at the hour the athlete chose (`None`: never
    /// chose, which is the hour the scheduler sends at by default).
    fn new(cadence: Option<CheckInCadence>, chosen_hour: Option<u32>) -> Self {
        Self {
            cadence,
            local_hour: chosen_hour.unwrap_or(CHECK_IN_HOUR),
        }
    }
}

/// Body of `PUT /api/me/check-in`.
#[derive(Debug, Deserialize)]
struct CheckInUpdate {
    /// The cadence to store.
    pub cadence: CheckInCadence,
    /// The local hour to send at, 5 to 23; absent keeps the stored one.
    #[serde(default)]
    pub local_hour: Option<u32>,
}

/// `GET /api/me/check-in`.
async fn get_check_in(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<CheckInBody>> {
    let tenant_id = require_tenant(&resources, &auth).await?;
    let preferences = &resources.common.repos.check_in_preferences;
    let cadence = preferences
        .check_in_cadence(tenant_id, auth.user_id)
        .await?;
    let hour = preferences.check_in_hour(tenant_id, auth.user_id).await?;
    Ok(Json(CheckInBody::new(cadence, hour)))
}

/// `PUT /api/me/check-in`.
async fn put_check_in(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(update): Json<CheckInUpdate>,
) -> AppResult<Json<CheckInBody>> {
    if let Some(hour) = update.local_hour.filter(|hour| !is_check_in_hour(*hour)) {
        return Err(AppError::invalid_input(format!(
            "local_hour {hour} is not an hour a check-in can go out: {NO_WAKE_BEFORE_HOUR} to 23"
        )));
    }
    let tenant_id = require_tenant(&resources, &auth).await?;
    store_cadence(&resources, tenant_id, auth.user_id, update.cadence).await?;
    if let Some(hour) = update.local_hour {
        store_hour(&resources, tenant_id, auth.user_id, hour).await?;
    }
    let hour = resources
        .common
        .repos
        .check_in_preferences
        .check_in_hour(tenant_id, auth.user_id)
        .await?;
    Ok(Json(CheckInBody::new(Some(update.cadence), hour)))
}

/// Body of `POST /api/me/session-sync/{date}/answer`.
#[derive(Debug, Deserialize)]
struct SessionSyncAnswer {
    /// One of the answers the question takes.
    answer: String,
}

/// Reply of `POST /api/me/session-sync/{date}/answer`.
#[derive(Debug, Serialize)]
struct SessionSyncAnswered {
    /// Whether this call recorded the answer.
    recorded: bool,
}

/// `POST /api/me/session-sync/{date}/answer`.
async fn post_session_sync_answer(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(date): Path<String>,
    Json(body): Json<SessionSyncAnswer>,
) -> AppResult<Json<SessionSyncAnswered>> {
    let tenant_id = require_tenant(&resources, &auth).await?;
    let recorded = record_session_sync_answer(
        &resources.common.repos,
        tenant_id,
        auth.user_id,
        &date,
        &body.answer,
        Timestamp::now(),
    )
    .await?;
    Ok(Json(SessionSyncAnswered { recorded }))
}

/// Store `hour` as the local hour `user_id`'s check-in goes out in
/// `tenant_id`, and schedule their check-in routine afresh. The cadence it
/// belongs to is stored first.
async fn store_hour(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: Uuid,
    hour: u32,
) -> AppResult<()> {
    let stored = resources
        .common
        .repos
        .check_in_preferences
        .set_check_in_hour(tenant_id, user_id, hour, Timestamp::now())
        .await?;
    if !stored {
        return Err(AppError::internal(
            "the check-in hour found no cadence to belong to",
        ));
    }
    #[cfg(feature = "client-messaging")]
    routine_engine::reschedule_check_in(resources, tenant_id, user_id).await;
    info!(hour, "Check-in hour chosen");
    Ok(())
}

/// Store the cadence `user_id` chose in `tenant_id` and schedule their
/// check-in routine afresh: the one path the cadence is written by from the
/// app, whether they chose it in Settings or paused the check-in from their
/// Routines list.
///
/// # Errors
///
/// The repository error when the cadence cannot be written.
pub(crate) async fn store_cadence(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: Uuid,
    cadence: CheckInCadence,
) -> AppResult<()> {
    resources
        .common
        .repos
        .check_in_preferences
        .set_check_in_cadence(tenant_id, user_id, cadence, Timestamp::now())
        .await?;
    #[cfg(feature = "client-messaging")]
    routine_engine::reschedule_check_in(resources, tenant_id, user_id).await;
    info!(
        target: "notify",
        event = "coach.check_in_cadence_set",
        user_id = %user_id,
        tenant_id = %tenant_id,
        cadence = cadence.as_str(),
        surface = "app",
        "check-in cadence chosen"
    );
    Ok(())
}

/// Mount-helper for the check-in cadence endpoints.
#[derive(Debug)]
pub struct CheckInRoutes;

impl CheckInRoutes {
    /// User-facing routes. Require a valid session; no admin gate.
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        Router::new()
            .route("/api/me/check-in", get(get_check_in).put(put_check_in))
            // LIMITATION(registre#1901): /api/me/session-sync/{date}/answer has no client until the native app sends the tapped action
            .route(
                "/api/me/session-sync/{date}/answer",
                post(post_session_sync_answer),
            )
            .with_state(resources)
    }
}
