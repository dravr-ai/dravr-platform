// ABOUTME: The signed-in athlete's passkeys: list them, ask for an emailed enrolment or recovery link, cancel or remove one
// ABOUTME: Behind the session and its CSRF token like change-password; a passkey past its hold goes only with a passkey proof

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `/api/user/passkeys` (carnet#1849).
//!
//! - `GET /api/user/passkeys` lists the athlete's passkeys: id, name, when
//!   added, last used, when the hold ends. Never the stored credential.
//! - `POST /api/user/passkeys/enrolment` emails the account address a
//!   single-use link to add a passkey (`enrol`) or to replace them all
//!   (`recover`). The link is never in the response.
//! - `DELETE /api/user/passkeys/{id}` cancels a passkey still on hold. One
//!   past its hold is refused there: it is removed through
//!   `POST /api/user/passkeys/{id}/removal/options` and
//!   `POST /api/user/passkeys/{id}/removal`, a passkey assertion bound to that
//!   removal.
//!
//! The writes refuse a support session, as a password change does: a
//! sign-in method outlives the session that would set it.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use dravr_tronc::dates::Timestamp;
use pierre_auth::auth::AuthResult;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::User;
use pierre_database::repositories::PasskeyLinkPurpose;
use pierre_services::passkey_enrolment::PasskeyEnrolment;
use serde::Deserialize;
use serde_json::json;

use crate::AuthRoutesContext;

/// Body of `POST /api/user/passkeys/enrolment`.
#[derive(Debug, Deserialize)]
pub(crate) struct EnrolmentRequest {
    /// `enrol` to add a passkey, `recover` to add one and remove the others
    purpose: String,
}

/// Body of `POST /api/user/passkeys/{id}/removal`.
#[derive(Debug, Deserialize)]
pub(crate) struct RemovalProof {
    /// The ceremony the options answered with
    ceremony_id: String,
    /// The browser's `PublicKeyCredential`, as JSON
    response: serde_json::Value,
}

/// `GET /api/user/passkeys`: the athlete's passkeys, oldest first.
pub(crate) async fn handle_list(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let auth = authenticate(&resources, &headers).await?;
    let passkeys = enrolment(&resources)?.list(auth.user_id).await?;
    Ok(Json(json!({ "passkeys": passkeys })).into_response())
}

/// `POST /api/user/passkeys/enrolment`: email the account address a link.
pub(crate) async fn handle_request_enrolment(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<EnrolmentRequest>,
) -> Result<Response, AppError> {
    let auth = authenticate(&resources, &headers).await?;
    auth.require_own_session_for(resources.repos.admin_audit.as_ref(), "add a passkey")
        .await?;
    let purpose = match request.purpose.as_str() {
        "enrol" => PasskeyLinkPurpose::Enrol,
        "recover" => PasskeyLinkPurpose::Recover,
        _ => {
            return Err(AppError::invalid_input(
                "purpose must be \"enrol\" or \"recover\"",
            ))
        }
    };
    let enrolment = enrolment(&resources)?;
    let user = account(&resources, &auth).await?;
    enrolment.request(&user, purpose, Timestamp::now()).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "status": "sent", "purpose": purpose.as_str() })),
    )
        .into_response())
}

/// `DELETE /api/user/passkeys/{id}`: cancel a passkey still on hold.
pub(crate) async fn handle_cancel(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    let auth = authenticate(&resources, &headers).await?;
    auth.refuse_impersonation(resources.repos.admin_audit.as_ref(), "remove a passkey")
        .await?;
    enrolment(&resources)?
        .remove(auth.user_id, &id, Timestamp::now())
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/user/passkeys/{id}/removal/options`: the assertion that proves
/// a passkey before passkey `id` is removed.
pub(crate) async fn handle_removal_options(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    let auth = authenticate(&resources, &headers).await?;
    auth.refuse_impersonation(resources.repos.admin_audit.as_ref(), "remove a passkey")
        .await?;
    let challenge = enrolment(&resources)?
        .start_removal(auth.user_id, &id, Timestamp::now())
        .await?;
    Ok(Json(challenge).into_response())
}

/// `POST /api/user/passkeys/{id}/removal`: finish the proof, then remove
/// passkey `id`.
pub(crate) async fn handle_removal(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(proof): Json<RemovalProof>,
) -> Result<Response, AppError> {
    let auth = authenticate(&resources, &headers).await?;
    auth.refuse_impersonation(resources.repos.admin_audit.as_ref(), "remove a passkey")
        .await?;
    enrolment(&resources)?
        .finish_removal(
            auth.user_id,
            &id,
            &proof.ceremony_id,
            &proof.response.to_string(),
            Timestamp::now(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The caller's session.
async fn authenticate(resources: &AuthRoutesContext, headers: &HeaderMap) -> AppResult<AuthResult> {
    resources
        .auth_middleware
        .authenticate_request_with_headers(headers)
        .await
}

/// The enrolment service, or the refusal a server without passkeys answers.
fn enrolment(resources: &AuthRoutesContext) -> AppResult<&PasskeyEnrolment> {
    resources
        .passkeys
        .as_deref()
        .ok_or_else(|| AppError::resource_unavailable("Passkeys are not available on this server"))
}

/// The signed-in account.
async fn account(resources: &AuthRoutesContext, auth: &AuthResult) -> AppResult<User> {
    resources
        .repos
        .users
        .get_global(auth.user_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("User {}", auth.user_id)))
}
