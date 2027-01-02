// ABOUTME: The passkey confirmation of a console action that yields a super-admin credential: its options route and its check
// ABOUTME: Every gated handler calls one check, which binds the proof to the action rebuilt from the request it serves

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `POST /api/admin/step-up/options` takes the action the console is about to
//! ask for and answers a passkey ceremony bound to it. The action's own
//! request then carries the proof, which [`require_confirmation`] checks
//! before the handler writes. See [`pierre_services::admin_step_up`].

use std::sync::Arc;

use axum::{
    extract::State,
    http::header,
    response::{IntoResponse, Response},
    Extension, Json,
};
use dravr_tronc::dates::Timestamp;
use pierre_core::admin::models::ValidatedAdminToken;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_services::admin_step_up::{AdminAction, PasskeyProof};
use serde_json::json;
use uuid::Uuid;

use crate::audit::AuditDetail;
use crate::context::AdminApiContext;

/// The action key of the trail row a started confirmation writes.
const STEP_UP_STARTED: &str = "admin.step_up.start";

/// The signed-in admin whose passkey confirms the action.
fn signed_in_admin(admin_token: &ValidatedAdminToken) -> AppResult<Uuid> {
    admin_token.operator_user_id.ok_or_else(|| {
        AppError::new(
            ErrorCode::PermissionDenied,
            "This takes an admin signed in to the console",
        )
    })
}

/// `POST /api/admin/step-up/options`: the passkey ceremony that confirms the
/// action in the body, for the signed-in admin.
///
/// # Errors
/// As [`pierre_services::admin_step_up::AdminStepUp::start`] refuses it.
pub(crate) async fn handle_step_up_options(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Json(action): Json<AdminAction>,
) -> AppResult<Response> {
    let admin_id = signed_in_admin(&admin_token)?;
    let challenge = context
        .step_up
        .start(admin_id, &action, Timestamp::now())
        .await?;
    let audit = AuditDetail::new(
        STEP_UP_STARTED,
        format!("Asked for a passkey confirmation: {}", action.name()),
    )
    .target(json!({ "action": action.name() }));
    Ok(audit.attach(([(header::CACHE_CONTROL, "no-store")], Json(challenge)).into_response()))
}

/// Check that `proof` confirms `action` for the signed-in admin.
///
/// # Errors
/// As [`pierre_services::admin_step_up::AdminStepUp::confirm`] refuses it.
pub(super) async fn require_confirmation(
    ctx: &AdminApiContext,
    admin_token: &ValidatedAdminToken,
    action: &AdminAction,
    proof: Option<&PasskeyProof>,
) -> AppResult<()> {
    ctx.step_up
        .confirm(
            signed_in_admin(admin_token)?,
            action,
            proof,
            Timestamp::now(),
        )
        .await
}
