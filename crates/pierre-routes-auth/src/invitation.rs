// ABOUTME: Axum handler for accepting an invitation — the invitee chooses a password and the account is created active
// ABOUTME: Thin wiring over AuthService::accept_invitation; the token is the authorization and is never logged

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use tracing::{error, field::Empty, info, warn, Span};

use pierre_auth::dto::auth::AcceptInvitationRequest;
use pierre_core::errors::AppError;
use pierre_core::models::InvitationKind;
use pierre_services::auth::AuthService;

use crate::login;
use crate::AuthRoutesContext;

/// The `source` a sign-up from an invitation of `kind` is counted under: a
/// coach the team invited with their seat apart from any other invitee.
const fn signup_source(kind: InvitationKind) -> &'static str {
    match kind {
        InvitationKind::Account => "invite",
        InvitationKind::CoachSeat => "coach_invite",
        InvitationKind::Alpha => "alpha_invite",
    }
}

/// `POST /api/auth/accept-invitation` — create the account an invitation was
/// mailed for.
///
/// Public: the single-use token from the link is the authorization, as a
/// password-reset token is for `/api/auth/complete-reset`. The account lands
/// active with `approved_by` set to the inviting admin, and the response is
/// the registration response, so the web app shows the same next step. A
/// coach-seat invitation's account also holds coach access and the coach role
/// (carnet#1524); an alpha invitation's is in the alpha cohort (carnet#2026).
///
/// # Errors
///
/// `InvalidInput` for a password too weak, before the invitation is touched;
/// one uniform `NotFound` for a link that is malformed, unknown, expired,
/// already used, revoked or locked out; `PermissionDenied` when an account
/// already exists for the invited address.
#[tracing::instrument(
    skip(resources, request),
    fields(route = "accept_invitation", user_id = Empty, tenant_id = Empty, source = Empty, success = Empty)
)]
pub(crate) async fn handle_accept_invitation(
    State(resources): State<AuthRoutesContext>,
    Json(request): Json<AcceptInvitationRequest>,
) -> Result<Response, AppError> {
    // An alpha invitation reads its cohort's end date from admin config.
    let auth_service = AuthService::new(
        resources.auth_manager.clone(),
        resources.jwks_manager.clone(),
        resources.config.clone(),
        resources.data.clone(),
    )
    .with_admin_config(resources.admin_config.clone());

    match auth_service
        .accept_invitation(
            &request.token,
            request.password,
            request.display_name,
            request.analytics_consent,
            request.product_updates_email,
            request.legal_acceptance,
        )
        .await
    {
        Ok((response, kind)) => {
            login::record_new_account(&response);
            Span::current().record("success", true);
            info!(
                target: "notify",
                event = "user.signed_up",
                source = signup_source(kind),
                "user account created"
            );
            Ok((StatusCode::CREATED, Json(response)).into_response())
        }
        Err(e) => {
            Span::current().record("success", false);
            if e.is_server_fault() {
                error!(error = %e, "Invitation acceptance failed");
            } else {
                warn!(error = %e, "Invitation acceptance refused");
            }
            Err(e)
        }
    }
}
