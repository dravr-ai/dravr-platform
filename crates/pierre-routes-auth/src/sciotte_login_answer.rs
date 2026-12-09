// ABOUTME: The answer a session sign-in's login gave, for the window whose phone dropped it
// ABOUTME: Told to look again while the login runs; never reaches the sign-in service or the provider's page
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A login can run for minutes: Google's prompt, the password, the number.
//! A phone drops the request when the athlete leaves the tab to answer the
//! prompt, and the login finishes on the server with nobody to tell. The
//! window asks here for what it missed, by the attempt id its login named
//! (carnet#2051). The answer is read from what the login filed, so asking
//! starts nothing: no second browser, no second prompt on the phone.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use pierre_core::errors::AppError;
use serde::Deserialize;

use crate::sciotte_caller::authenticate;
use crate::sciotte_cancel::{refuse_cancelled_attempt, StepAttempt};
use crate::sciotte_step_hold::login_answer;
use crate::AuthRoutesContext;

/// Body of `POST /api/providers/sciotte/login-answer`.
#[derive(Debug, Deserialize)]
pub(crate) struct SciotteLoginAnswerRequest {
    /// The attempt id the window's login named.
    pub attempt_id: String,
}

/// The answer the caller's login of `attempt_id` gave.
///
/// # Errors
///
/// A `400` for a malformed attempt id; the cancelled refusal when the window
/// cancelled the attempt; a `409` carrying `sign_in_step_in_progress` while
/// the login still runs; the lapsed-sign-in refusal when nothing of it is
/// filed any more.
pub(crate) async fn handle_sciotte_login_answer(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<SciotteLoginAnswerRequest>,
) -> Result<Response, AppError> {
    let (user_id, tenant_id, _link_context) =
        authenticate(&resources, &headers, Some("look up a provider sign-in")).await?;
    let attempt = StepAttempt::of_step(tenant_id, user_id, Some(&request.attempt_id))?;
    refuse_cancelled_attempt(&resources.cache, attempt.as_ref()).await?;
    login_answer(&resources.cache, tenant_id, user_id, &request.attempt_id).await
}
