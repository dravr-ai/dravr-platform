// ABOUTME: Self-service password reset request: one answer, in the same time, whether or not the address has an account
// ABOUTME: The lookup, the code and the mail run after the answer, tracked so a shutdown waits for them

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::dto::auth::{ForgotPasswordRequest, ForgotPasswordResponse};
use pierre_config::constants::password_reset;
use pierre_core::errors::{AppError, AppResult};
use pierre_middleware::PeerAddress;
use pierre_services::link_token::generate_link_token;
use pierre_services::signup_guards::meter_password_reset;
use tracing::{error, info, warn, Instrument};
use uuid::Uuid;

use crate::signup_guards::client_address;
use crate::AuthRoutesContext;

/// What every request reads, an account or not.
const NEUTRAL_ANSWER: &str = "If an account with that email exists, a reset code has been sent.";

/// Handle self-service forgot-password requests
///
/// Answers every well-formed address alike: the same words, and no later for
/// one that has an account, since everything that depends on it
/// ([`send_reset_code`]) runs once the answer has left. Counted in the client
/// address's sign-up window, so one address cannot spread requests across
/// many accounts' hourly caps.
///
/// # Errors
///
/// Returns an invalid-input error for a malformed address, and the errors of
/// [`meter_password_reset`].
#[tracing::instrument(
    skip(resources, peer, headers, request),
    fields(route = "forgot_password")
)]
pub(crate) async fn handle_forgot_password(
    State(resources): State<AuthRoutesContext>,
    peer: PeerAddress,
    headers: HeaderMap,
    Json(request): Json<ForgotPasswordRequest>,
) -> Result<Response, AppError> {
    // Basic email format validation
    if !request.email.contains('@') || request.email.len() < 5 {
        return Err(AppError::invalid_input("Invalid email format"));
    }
    let client = client_address(&resources.rate_limiter, peer, &headers);
    meter_password_reset(&resources.rate_limiter, client).await?;

    let background = resources.background.clone();
    background.spawn(
        async move {
            if let Err(e) = send_reset_code(&resources, &request.email).await {
                error!(error = %e, "Password reset request could not be carried out");
            }
        }
        .in_current_span(),
    );

    Ok((
        StatusCode::OK,
        Json(ForgotPasswordResponse {
            message: NEUTRAL_ANSWER.to_owned(),
        }),
    )
        .into_response())
}

/// Mail `email`'s account a reset code, when it has one and its hourly cap
/// leaves room.
///
/// The code is a high-entropy `<selector>.<verifier>` token: the selector and
/// the verifier's SHA-256 hash are stored with a 15-minute TTL, the token
/// itself is only mailed.
async fn send_reset_code(resources: &AuthRoutesContext, email: &str) -> AppResult<()> {
    let Some(user) = resources.repos.users.get_by_email(email).await? else {
        info!("Password reset requested for an address with no account");
        return Ok(());
    };

    if !has_code_left(resources, user.id).await? {
        return Ok(());
    }

    let generated = generate_link_token();
    resources
        .repos
        .password_reset
        .store_token_with_ttl(
            user.id,
            &generated.selector,
            &generated.verifier_hash,
            password_reset::CREATED_BY_SELF_SERVICE,
            password_reset::CODE_TTL_MINUTES,
        )
        .await?;

    info!(user_id = %user.id, "Password reset code issued via self-service flow");
    mail_code(resources, &user.email, &generated.token).await;
    Ok(())
}

/// Whether the account's hourly cap leaves room for one more code.
async fn has_code_left(resources: &AuthRoutesContext, user_id: Uuid) -> AppResult<bool> {
    let one_hour_ago = Timestamp::now() - Elapsed::hours(1);
    let recent_count = resources
        .repos
        .password_reset
        .count_recent_tokens(user_id, one_hour_ago)
        .await?;
    if recent_count < password_reset::MAX_CODES_PER_HOUR {
        return Ok(true);
    }
    info!(
        user_id = %user_id,
        recent_count,
        "Rate limit reached for password reset codes — skipping silently"
    );
    Ok(false)
}

/// Mail `token` to `email`. Best-effort: a mail that does not leave is
/// logged, and the person asks again.
async fn mail_code(resources: &AuthRoutesContext, email: &str, token: &str) {
    let Some(email_svc) = &resources.email_service else {
        warn!("Email service not configured — password reset code generated but not delivered");
        return;
    };
    if let Err(e) = email_svc.send_password_reset_code(email, token).await {
        warn!(error = %e, "Failed to send password reset email — user will not receive code");
    }
}
