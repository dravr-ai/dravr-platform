// ABOUTME: Axum HTTP handlers for authentication endpoints (registration, login, session, etc.)
// ABOUTME: Thin wiring layer delegating business logic to pierre_services::auth::AuthService
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use std::str::FromStr;
use tracing::{error, field, field::Empty, info, warn, Span};

use crate::email_verification::issue_verification_email;
use crate::owner_proof::clear_proof;
use crate::password_attempts::meter_password_attempt;
use crate::registration_sign_in::{registration_sign_in_code, PublicRegisterResponse};
use crate::signup_code::{hold_link_invite, join_coach_group, meter_signup_code};
use crate::signup_guards::{
    client_address, meter_sign_up, pass_human_check, PublicRegisterRequest,
};
use crate::AuthRoutesContext;
use pierre_auth::password::verify_password;
use pierre_auth::security::cookies::{clear_auth_cookie, set_auth_cookie, set_csrf_cookie};
use pierre_config::constants::error_messages;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{CoachingPersona, ColorScheme, TenantId, UserStatus, SUPPORTED_LOCALES};
use pierre_middleware::PeerAddress;

use pierre_auth::dto::auth::{
    AnalyticsConsentRequest, ChangePasswordRequest, CompleteResetRequest, FirebaseLoginRequest,
    ForgotPasswordRequest, ForgotPasswordResponse, LogoutRequest, RegisterResponse,
    SessionResponse, UpdateCoachingPersonaRequest, UpdateCoachingRoleRequest, UpdateLocaleRequest,
    UpdateProfileRequest, UpdateProfileResponse, UpdateThemeRequest, UserInfo, UserStatsResponse,
};

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_email::ResendEmailService;
use pierre_services::analytics::{analytics, cache_user_cohorts, cache_user_email, hash_id};
use pierre_services::auth::AuthService;
use pierre_services::link_token::{generate_link_token, split_link_token};
use pierre_services::product_update_contacts::sync_reader_contact;
use pierre_services::signup_policy::resolve_signup_policy;

// ---------------------------------------------------------------------------
// Axum handler functions — called from AuthRoutes::routes() in mod.rs
// ---------------------------------------------------------------------------

/// Record a new account's user and personal tenant on the current span, which
/// must declare `user_id` and `tenant_id`, so the `user.signed_up` event raised
/// inside it is attributed to that tenant rather than the shared `service` id.
pub(crate) fn record_new_account(response: &RegisterResponse) {
    let span = Span::current();
    span.record("user_id", field::display(&response.user_id));
    span.record("tenant_id", field::display(response.tenant_id));
}

/// Fire-and-forget post-registration email dispatch
///
/// Sends a "pending review" email for new accounts in Pending status, or a
/// "welcome / account approved" email for accounts that were auto-approved at
/// registration time. A Pending account that `self_activates` — sign-up open
/// to verified addresses — is under no review, so it gets no mail here: the
/// confirmation link that follows is what activates it. Never fails the parent
/// request — missing Resend config or transient delivery errors are logged as
/// warnings only.
async fn send_post_registration_email(
    resources: &AuthRoutesContext,
    email: &str,
    response: &RegisterResponse,
    self_activates: bool,
) {
    if self_activates && response.user_status == UserStatus::Pending {
        return;
    }
    let Some(email_svc) = resources.email_service.as_ref() else {
        warn!(
            user_id = %response.user_id,
            "Email service not configured — skipping registration confirmation email"
        );
        return;
    };

    let sign_in_url = resources.config.frontend_url.as_deref();
    match send_registration_email(email_svc, email, response, sign_in_url).await {
        Ok(()) => info!(
            user_id = %response.user_id,
            status = ?response.user_status,
            "Registration confirmation email sent"
        ),
        Err(e) => warn!(
            user_id = %response.user_id,
            error = %e,
            "Failed to send registration confirmation email — user not notified"
        ),
    }
}

/// Send the email matching the new account's status: "account approved" for
/// one auto-approved at registration, "pending review" otherwise.
async fn send_registration_email(
    email_svc: &ResendEmailService,
    email: &str,
    response: &RegisterResponse,
    sign_in_url: Option<&str>,
) -> AppResult<()> {
    let display_name = response.display_name.as_deref();
    if response.user_status == UserStatus::Active {
        email_svc
            .send_registration_approved(email, display_name, sign_in_url)
            .await
    } else {
        email_svc
            .send_registration_pending(email, display_name)
            .await
    }
}

/// Handle public user self-registration
///
/// This endpoint allows users to register themselves without admin authentication.
/// New users are created in "Pending" status by default and require admin approval,
/// unless `AUTO_APPROVE_USERS` is true or the email domain is in `AUTO_APPROVE_DOMAINS`,
/// or sign-up is open to verified addresses and the confirmation link activates them.
///
/// The sign-up guards apply first, cheapest first (carnet#1063): the client
/// address's window, then the bot check, then the admin's bounds inside
/// [`pierre_services::auth::AuthService::self_register`].
#[tracing::instrument(
    skip(resources, peer, headers, body),
    fields(
        route = "public_register",
        user_id = Empty,
        tenant_id = Empty,
        source = Empty,
        success = Empty,
        utm_source = Empty,
        utm_medium = Empty,
        utm_campaign = Empty,
        utm_term = Empty,
        utm_content = Empty,
        ref = Empty,
        placement = Empty,
        lang = Empty
    )
)]
pub(crate) async fn handle_public_register(
    State(resources): State<AuthRoutesContext>,
    peer: PeerAddress,
    headers: HeaderMap,
    Json(body): Json<PublicRegisterRequest>,
) -> Result<Response, AppError> {
    info!("Public self-registration attempt");
    body.attribution.record_on_current_span();

    let client = client_address(&resources.rate_limiter, peer, &headers);
    meter_sign_up(&resources.rate_limiter, client).await?;
    pass_human_check(
        resources.human_check.as_deref(),
        body.turnstile_token
            .as_ref()
            .map(ExposeSecret::expose_secret),
        client,
    )
    .await?;
    let request = body.account;
    // A group invite is a bearer code too, so carrying one is metered as
    // entering one is; one attempt however many codes the form carried.
    if body.signup_code.is_some() || body.group_invite_code.is_some() {
        meter_signup_code(&resources.rate_limiter, client).await?;
    }

    let auth_service = resources.account_service();
    let registered = match body.signup_code.as_ref() {
        Some(code) => {
            auth_service
                .self_register_with_code(request.clone(), code)
                .await
        }
        None => auth_service
            .self_register(request.clone())
            .await
            .map(|response| (response, None)),
    };

    match registered {
        Ok((response, redeemed)) => {
            // notify: record the new user and their personal tenant on the
            // current span so the NotifyLayer attributes user.signed_up without
            // re-passing them. The operational tier keys on the tenant, so
            // without it the event lands on the shared `service` identity.
            // A sign-up left Pending also raises `user.pending_approval` from
            // inside self_register(), which is what reaches the admins.
            record_new_account(&response);
            info!(
                target: "notify",
                event = "user.signed_up",
                source = "web",
                "user account created"
            );
            if let (Some(redeemed), Ok(user_id)) =
                (redeemed.as_ref(), uuid::Uuid::parse_str(&response.user_id))
            {
                join_coach_group(&resources, redeemed, user_id).await;
            }
            if let (Some(code), Ok(user_id)) = (
                body.group_invite_code.as_ref(),
                uuid::Uuid::parse_str(&response.user_id),
            ) {
                hold_link_invite(&resources, user_id, code).await;
            }
            // A code that waits on the address activates it with the
            // confirmation link: there is no review to announce.
            let self_activates = redeemed.is_some()
                || resolve_signup_policy(resources.data.database())
                    .await
                    .activate_on_verified_email;
            send_post_registration_email(&resources, &request.email, &response, self_activates)
                .await;

            // Prove the address. Deliberately after the status email and
            // deliberately best-effort: registration has already succeeded, so a
            // mail failure must not turn a created account into an error the user
            // reads as "try again". The waiting screen offers a resend.
            //
            // Public self-registration only. An admin-created account is vouched
            // for by the admin who created it, and CLI/service accounts have no
            // inbox to confirm from.
            if let Ok(user_id) = uuid::Uuid::parse_str(&response.user_id) {
                issue_verification_email(
                    &resources,
                    user_id,
                    &request.email,
                    response.display_name.as_deref(),
                )
                .await;
            }

            // Sign the athlete straight in when the account came out active
            // and the app asked (carnet#1147): a code the app redeems at
            // /oauth/token, never a session set here.
            let sign_in_code =
                registration_sign_in_code(&resources, &response, body.sign_in.as_ref()).await;

            Ok((
                StatusCode::CREATED,
                Json(PublicRegisterResponse {
                    registration: response,
                    sign_in_code,
                }),
            )
                .into_response())
        }
        Err(e) => {
            if e.is_server_fault() {
                error!("Public registration failed: {}", e);
            } else {
                warn!("Public registration refused: {}", e);
            }
            Err(e)
        }
    }
}

/// Handle Firebase authentication login
///
/// Authenticates users via Firebase ID tokens (Google Sign-In, Apple, etc.)
#[tracing::instrument(
    skip(resources, request),
    fields(
        route = "firebase_login",
        user_id = Empty,
        auth_provider = Empty,
        success = Empty,
        utm_source = Empty,
        utm_medium = Empty,
        utm_campaign = Empty,
        utm_term = Empty,
        utm_content = Empty,
        ref = Empty,
        placement = Empty,
        lang = Empty
    )
)]
pub(crate) async fn handle_firebase_login(
    State(resources): State<AuthRoutesContext>,
    Json(request): Json<FirebaseLoginRequest>,
) -> Result<Response, AppError> {
    // A first federated sign-in creates the account inside the service, whose
    // user.signed_up event inherits these from this span.
    request.attribution.record_on_current_span();
    // Check if Firebase is configured
    let firebase_auth = resources.firebase_auth.as_ref().ok_or_else(|| {
        AppError::invalid_input("Firebase authentication is not configured on this server")
    })?;

    let auth_service = resources.account_service();

    match auth_service
        .login_with_firebase(request, firebase_auth)
        .await
    {
        Ok(mut response) => {
            // Clone JWT for cookie (also included in JSON response for API clients)
            let jwt_token = response
                .jwt_token
                .clone() // Safe: JWT string ownership for cookie
                .ok_or_else(|| AppError::internal("JWT token missing from login response"))?;

            // Parse user ID for CSRF token generation
            let user_id = uuid::Uuid::parse_str(&response.user.user_id)
                .map_err(|e| AppError::internal(format!("Invalid user ID format: {e}")))?;

            // Warm the identity cache so this user's notify events carry email.
            cache_user_email(&user_id.to_string(), &response.user.email);

            // Generate CSRF token (stateless HMAC — no server storage)
            let csrf_token = resources
                .csrf_manager
                .generate_token(user_id)
                .map_err(|e| AppError::internal(format!("Failed to generate CSRF token: {e}")))?;

            // Set response CSRF token
            response.csrf_token = SecretString::from(csrf_token.clone());

            // Build response with secure cookies
            let mut headers = HeaderMap::new();

            // Set httpOnly auth cookie (24 hour expiry to match JWT)
            set_auth_cookie(&mut headers, jwt_token.expose_secret(), 24 * 60 * 60);

            // Set CSRF cookie (24 hour expiry to match CSRF token TTL)
            set_csrf_cookie(&mut headers, &csrf_token, 24 * 60 * 60);

            Ok((StatusCode::OK, headers, Json(response)).into_response())
        }
        Err(e) => {
            if e.is_server_fault() {
                error!("Firebase login failed: {}", e);
            } else {
                warn!("Firebase login refused: {}", e);
            }
            Err(e)
        }
    }
}

/// Handle user logout
///
/// Clears the cookies a web session lives in, and what the browser proved for
/// a connect. A device that holds a refresh token names it in the body, and
/// its whole family is revoked here: the phone forgets the token, and after
/// this so does the server, so a copy taken from the phone earlier stops
/// working too. Revocation is by the token alone, which the presenter had to
/// hold, so no bearer is required — a client whose JWT already lapsed can
/// still log out.
pub(crate) async fn handle_logout(
    State(resources): State<AuthRoutesContext>,
    request: Option<Json<LogoutRequest>>,
) -> Result<Response, AppError> {
    if let Some(presented) = request.and_then(|Json(body)| body.refresh_token) {
        resources
            .repos
            .session_refresh_tokens
            .revoke_token_family(presented.expose_secret(), Timestamp::now())
            .await?;
    }

    // Build response with cleared cookies
    let mut headers = HeaderMap::new();
    clear_auth_cookie(&mut headers);
    clear_proof(&resources, &mut headers);

    Ok((
        StatusCode::OK,
        headers,
        Json(json!({ "message": "Logged out successfully" })),
    )
        .into_response())
}

/// Restore session from httpOnly cookie authentication
///
/// Returns the authenticated user's info along with a fresh JWT and CSRF
/// token. The JWT renews the web's httpOnly cookie, so a page refresh restores
/// the session without a JWT in localStorage, and the mobile app stores it to
/// slide its own session.
///
/// Reached by an account that owes the legal acceptance (carnet#1081): the
/// session carries `legal`, which the web app's accept screen reads.
#[tracing::instrument(
    skip(resources, headers),
    fields(route = "session", user_id = Empty, success = Empty)
)]
pub(crate) async fn handle_session(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    // Authenticate using cookie or Authorization header
    let auth_result = resources
        .auth_middleware
        .authenticate_request_owing_terms(&headers)
        .await?;
    // A session is restored from a session, never minted from an API key or
    // an impersonation token; an impersonation's attempt is audited.
    auth_result
        .refuse_session_exchange(resources.repos.admin_audit.as_ref(), "restore a session")
        .await?;

    let user_id = auth_result.user_id;
    Span::current().record("user_id", user_id.to_string());

    // Look up user details from database
    let user = resources
        .repos
        .users
        .get_global(user_id)
        .await
        .map_err(|e| AppError::database(format!("Failed to fetch user: {e}")))?
        .ok_or_else(|| AppError::not_found(format!("User {user_id}")))?;

    // Warm the analytics consent cache from the durable user record so PostHog
    // events are not silently dropped after a Cloud Run cold start
    let hashed_user_id = hash_id(&user_id.to_string());
    analytics().hydrate_consent(&hashed_user_id, user.analytics_consent);
    // Warm the identity cache from the same durable record so notify events
    // for this user carry their email (mirrors the consent-cache hydration).
    cache_user_email(&user_id.to_string(), &user.email);
    // And the cohort their PostHog person carries, before the first chat
    // turn's quota check would warm it.
    match resources.repos.user_cohorts.list_for_user(user_id).await {
        Ok(memberships) => cache_user_cohorts(&user_id.to_string(), &memberships),
        Err(e) => warn!(
            user_id = %user_id,
            error = %e,
            "Could not read cohort memberships; analytics events go out without the cohort"
        ),
    }

    // Keep the JWT's tenant only while the user still belongs to it, so a
    // restored session never re-mints a removed member's tenant.
    let tenants = &resources.repos.tenants;
    let active_tenant_id = match auth_result.active_tenant_id.map(TenantId::from_uuid) {
        Some(tid) if tenants.get_user_role(user_id, tid).await?.is_some() => Some(tid.to_string()),
        _ => tenants
            .first_for_user(user_id)
            .await
            .map_err(|e| AppError::database(format!("Failed to get user tenants: {e}")))?
            .map(|tenant_id| tenant_id.to_string()),
    };
    let tenant_id_for_response = active_tenant_id.clone();

    // A fresh JWT for the restored session, in its active tenant and naming
    // the client it was signed in to: it renews the httpOnly cookie below,
    // and the mobile app stores it to slide its session (`renewSession`)
    let jwt_token = resources
        .auth_manager
        .generate_client_session_token(
            &user,
            &resources.jwks_manager,
            active_tenant_id,
            auth_result.client_id.as_deref(),
            auth_result.session_family.as_deref(),
        )
        .map_err(|e| AppError::internal(format!("Failed to generate token: {e}")))?;

    // Generate fresh CSRF token (stateless HMAC — no server storage)
    let csrf_token = resources
        .csrf_manager
        .generate_token(user_id)
        .map_err(|e| AppError::internal(format!("Failed to generate CSRF token: {e}")))?;

    // Refresh the httpOnly auth cookie with the new JWT
    let mut response_headers = HeaderMap::new();
    set_auth_cookie(&mut response_headers, &jwt_token, 24 * 60 * 60);
    set_csrf_cookie(&mut response_headers, &csrf_token, 24 * 60 * 60);

    Span::current().record("success", true);
    info!("Session restored for user: {}", user_id);

    let activation = resources.account_service().activation_of(&user).await;
    let session_response = SessionResponse {
        user: UserInfo {
            id: user.id.to_string(),
            user_id: user.id.to_string(),
            email: user.email.clone(),
            display_name: user.display_name,
            is_admin: user.role.is_admin(),
            role: user.role.as_str().to_owned(),
            user_status: user.user_status.to_string(),
            tenant_id: tenant_id_for_response,
            // Session restore is one of the two paths the clients read to decide
            // between "confirm your email" and "waiting for review", so resolve it
            // here. `.ok()` keeps a failed lookup as None rather than a false claim.
            email_verified: resources
                .repos
                .email_verification
                .is_verified(user.id)
                .await
                .ok(),
            // Only a Pending account carries one, and the middleware above
            // restores no session for a Pending account: it reads it off the
            // sign-in that landed it on the pending screen.
            email_tombstone: None,
            activation,
            created_at: user.created_at.to_rfc3339(),
            locale: user.locale,
            coaching_persona: user.coaching_persona.as_str().to_owned(),
            manages_roster: user.manages_roster,
            analytics_consent: user.analytics_consent,
            analytics_consent_answered: user.analytics_consent_at.is_some(),
            // Session restore is how a client learns, on any tab or device,
            // that the account owes an acceptance. `.ok()` as above.
            legal: resources
                .repos
                .legal_acceptances
                .legal_status(user.id)
                .await
                .ok(),
        },
        access_token: SecretString::from(jwt_token),
        csrf_token: SecretString::from(csrf_token),
    };

    Ok((StatusCode::OK, response_headers, Json(session_response)).into_response())
}

/// Handle user profile update
///
/// Updates the authenticated user's display name.
/// Requires valid JWT authentication via cookie or Bearer token.
#[tracing::instrument(
    skip(resources, headers, request),
    fields(route = "update_profile", success = Empty)
)]
pub(crate) async fn handle_update_profile(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<UpdateProfileRequest>,
) -> Result<Response, AppError> {
    // Authenticate and get user ID
    let auth = resources
        .auth_middleware
        .authenticate_request_with_headers(&headers)
        .await?;
    let user_id = auth.user_id;

    // Validate display name
    let display_name = request.display_name.trim();
    if display_name.is_empty() {
        return Err(AppError::invalid_input("Display name cannot be empty"));
    }
    if display_name.len() > 100 {
        return Err(AppError::invalid_input(
            "Display name must be 100 characters or less",
        ));
    }

    // Update user in database
    let updated_user = resources
        .repos
        .users
        .update_display_name(user_id, display_name)
        .await?;

    // Build response
    let activation = resources
        .account_service()
        .activation_of(&updated_user)
        .await;
    let response = UpdateProfileResponse {
        message: "Profile updated successfully".to_owned(),
        user: UserInfo {
            id: updated_user.id.to_string(),
            user_id: updated_user.id.to_string(),
            email: updated_user.email,
            display_name: updated_user.display_name,
            is_admin: updated_user.role.is_admin(),
            role: updated_user.role.to_string(),
            user_status: updated_user.user_status.to_string(),
            tenant_id: None,
            // A display-name change tells us nothing about the address, and this
            // response is not one the clients gate onboarding on. Left unresolved
            // rather than guessed.
            email_verified: None,
            // Neither is a pending screen's reason to resolve it.
            email_tombstone: None,
            activation,
            created_at: updated_user.created_at.to_rfc3339(),
            locale: updated_user.locale,
            coaching_persona: updated_user.coaching_persona.as_str().to_owned(),
            manages_roster: updated_user.manages_roster,
            analytics_consent: updated_user.analytics_consent,
            analytics_consent_answered: updated_user.analytics_consent_at.is_some(),
            // Not a response the clients gate the accept screen on.
            legal: None,
        },
    };

    info!(user_id = %user_id, "User profile updated successfully");

    Ok((StatusCode::OK, Json(response)).into_response())
}

/// Handle password change for authenticated users
///
/// Verifies the current password, validates the new password,
/// then hashes and stores the new password.
#[tracing::instrument(
    skip(resources, headers, request),
    fields(route = "change_password", success = Empty)
)]
pub(crate) async fn handle_change_password(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<ChangePasswordRequest>,
) -> Result<Response, AppError> {
    // Authenticate and get user ID
    let auth = resources
        .auth_middleware
        .authenticate_request_with_headers(&headers)
        .await?;
    // A password outlives the support session that would set it.
    auth.refuse_impersonation(resources.repos.admin_audit.as_ref(), "change the password")
        .await?;
    let user_id = auth.user_id;

    // Fetch user to get current password hash
    let user = resources
        .repos
        .users
        .get_global(user_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("User {user_id}")))?;

    // Every guess at the current password spends the account's window.
    if let Some(retry_after) = meter_password_attempt(&resources.rate_limiter, user_id).await? {
        return Err(AppError::new(
            ErrorCode::RateLimitExceeded,
            "Too many password attempts; retry later",
        )
        .with_retry_after(u64::from(retry_after)));
    }

    // Verify current password using the service helper
    let is_valid = verify_password(
        request.current_password,
        user.password_hash.clone(), // Safe: ownership needed for blocking task
    )
    .await?;

    if !is_valid {
        return Err(AppError::auth_invalid("Current password is incorrect"));
    }

    // Validate new password strength
    if !AuthService::is_valid_password(request.new_password.expose_secret()) {
        return Err(AppError::invalid_input(error_messages::PASSWORD_TOO_WEAK));
    }

    // Hash new password using the service helper
    let password_hash = AuthService::hash_password(request.new_password).await?;

    // Update password in database
    resources
        .repos
        .users
        .update_password(user_id, &password_hash)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to update user password");
            AppError::internal(format!("Failed to update password: {e}"))
        })?;

    // Every device session minted under the old password ends with it.
    resources
        .repos
        .session_refresh_tokens
        .revoke_user_tokens(user_id, Timestamp::now())
        .await?;

    Span::current().record("success", true);
    info!(user_id = %user_id, "User password changed successfully");

    Ok((
        StatusCode::OK,
        Json(json!({ "message": "Password changed successfully" })),
    )
        .into_response())
}

/// Complete a password reset using a one-time token
///
/// Public endpoint — no authentication required. The reset token acts as proof
/// of authorization (issued by an admin). The user provides the token and their
/// chosen new password. The token is consumed atomically to prevent replay.
#[tracing::instrument(skip(resources, request), fields(route = "complete_reset"))]
pub(crate) async fn handle_complete_reset(
    State(resources): State<AuthRoutesContext>,
    Json(request): Json<CompleteResetRequest>,
) -> Result<Response, AppError> {
    // Validate new password strength
    if !AuthService::is_valid_password(request.new_password.expose_secret()) {
        return Err(AppError::invalid_input(error_messages::PASSWORD_TOO_WEAK));
    }

    // Split "<selector>.<verifier>"; a malformed token is treated as invalid.
    let Some((selector, verifier_hash)) = split_link_token(request.reset_token.expose_secret())
    else {
        return Err(AppError::not_found(
            "Password reset token is invalid, expired, or already used",
        ));
    };

    // Consume the token: selector lookup, verifier check, single-use + attempt lockout.
    let user_id = resources
        .repos
        .password_reset
        .consume_token(&selector, &verifier_hash)
        .await?;

    // Hash the new password using the service helper
    let password_hash = AuthService::hash_password(request.new_password).await?;

    // Update the user's password
    resources
        .repos
        .users
        .update_password(user_id, &password_hash)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to update user password during reset");
            AppError::internal(format!("Failed to update password: {e}"))
        })?;

    // Invalidate any other outstanding reset tokens for this user
    resources
        .repos
        .password_reset
        .invalidate_tokens(user_id)
        .await
        .map_err(|e| {
            warn!(error = %e, "Failed to invalidate remaining reset tokens");
            AppError::internal(format!("Failed to cleanup reset tokens: {e}"))
        })?;

    // A reset is how a stolen password gets rotated, so every device session
    // minted under the old one ends here as well.
    resources
        .repos
        .session_refresh_tokens
        .revoke_user_tokens(user_id, Timestamp::now())
        .await?;

    // Guesses at the old password no longer hold the account's holder out.
    lift_refused_password_block(&resources, user_id).await;

    info!(user_id = %user_id, "Password reset completed via one-time token");

    Ok((
        StatusCode::OK,
        Json(json!({ "message": "Password has been reset successfully" })),
    )
        .into_response())
}

/// Forget the refused passwords counted against the account `user_id`, whose
/// password was just reset.
///
/// The password is already changed and the token spent, so an account that
/// cannot be read here is logged, never answered as a failed reset: its
/// windows close on their own.
async fn lift_refused_password_block(resources: &AuthRoutesContext, user_id: uuid::Uuid) {
    match resources.repos.users.get_global(user_id).await {
        Ok(Some(user)) => {
            resources
                .rate_limiter
                .forget_refused_passwords(&user.email)
                .await;
        }
        Ok(None) => warn!(user_id = %user_id, "Account gone once its password was reset"),
        Err(e) => error!(
            user_id = %user_id,
            error = %e,
            "Password reset, but its refused-password windows were not forgotten"
        ),
    }
}

/// Handle self-service forgot-password requests
///
/// Generates a high-entropy `<selector>.<verifier>` reset token, stores the selector
/// plus the verifier's SHA-256 hash with a 15-minute TTL, and emails the token to the
/// user (if Resend is configured).
///
/// Security: Always returns HTTP 200 with an identical message regardless of whether
/// the email exists, to prevent account enumeration attacks.
#[tracing::instrument(skip(resources, request), fields(route = "forgot_password"))]
pub(crate) async fn handle_forgot_password(
    State(resources): State<AuthRoutesContext>,
    Json(request): Json<ForgotPasswordRequest>,
) -> Result<Response, AppError> {
    use pierre_config::constants::password_reset;

    let anti_enum_message =
        "If an account with that email exists, a reset code has been sent.".to_owned();

    // Basic email format validation
    if !request.email.contains('@') || request.email.len() < 5 {
        return Err(AppError::invalid_input("Invalid email format"));
    }

    // Look up user — if not found, return the same success message (anti-enumeration)
    let user = resources.repos.users.get_by_email(&request.email).await?;

    let Some(user) = user else {
        info!("Forgot password requested for nonexistent email (anti-enumeration)");
        return Ok((
            StatusCode::OK,
            Json(ForgotPasswordResponse {
                message: anti_enum_message,
            }),
        )
            .into_response());
    };

    // Rate limit: max N codes per hour per user
    let one_hour_ago = Timestamp::now() - Elapsed::hours(1);
    let recent_count = resources
        .repos
        .password_reset
        .count_recent_tokens(user.id, one_hour_ago)
        .await?;

    if recent_count >= password_reset::MAX_CODES_PER_HOUR {
        info!(
            user_id = %user.id,
            recent_count = recent_count,
            "Rate limit reached for password reset codes — skipping silently"
        );
        return Ok((
            StatusCode::OK,
            Json(ForgotPasswordResponse {
                message: anti_enum_message,
            }),
        )
            .into_response());
    }

    // Generate a high-entropy "<selector>.<verifier>" reset token; only the verifier's
    // SHA-256 hash + the plaintext selector are stored. Retires the brute-forceable
    // 6-digit code (T3MP3ST F1 / CWE-307).
    let generated = generate_link_token();

    // Store with short TTL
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

    // Send email (or log warning if Resend not configured)
    if let Some(email_svc) = &resources.email_service {
        if let Err(e) = email_svc
            .send_password_reset_code(&request.email, &generated.token)
            .await
        {
            warn!(error = %e, "Failed to send password reset email — user will not receive code");
        }
    } else {
        warn!("Email service not configured — password reset code generated but not delivered");
    }

    info!(user_id = %user.id, "Password reset code issued via self-service flow");

    Ok((
        StatusCode::OK,
        Json(ForgotPasswordResponse {
            message: anti_enum_message,
        }),
    )
        .into_response())
}

/// Handle user stats request for dashboard
///
/// Returns aggregated stats: connected providers, activities synced, and days active.
#[tracing::instrument(
    skip(resources, headers),
    fields(route = "user_stats", user_id = Empty)
)]
pub(crate) async fn handle_user_stats(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    // Authenticate and get user ID
    let auth = resources
        .auth_middleware
        .authenticate_request_with_headers(&headers)
        .await?;
    let user_id = auth.user_id;
    Span::current().record("user_id", user_id.to_string());

    // Get connected providers count from OAuth tokens (cross-tenant view for user stats)
    let oauth_tokens = resources
        .repos
        .oauth_tokens
        .get_tokens(user_id, None)
        .await?;
    let connected_providers = i64::try_from(oauth_tokens.len()).unwrap_or(0);

    // Get user creation date to calculate days active
    let user = resources.repos.users.get_global(user_id).await?;
    let days_active = match user {
        Some(u) => {
            let now = Timestamp::now();
            let duration = now.signed_duration_since(u.created_at);
            duration.num_days().max(1)
        }
        None => 1,
    };

    let response = UserStatsResponse {
        connected_providers,
        days_active,
    };

    Ok((StatusCode::OK, Json(response)).into_response())
}

/// Handle analytics consent update for authenticated users
///
/// Updates the user's analytics consent preference and records the timestamp.
/// Also updates the in-memory consent cache used by the analytics tracker.
/// Withdrawing is reached by an account that owes the legal acceptance
/// (carnet#1081): a consent is the athlete's to withdraw at any time. Giving
/// one waits for the acceptance.
pub(crate) async fn handle_analytics_consent(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<AnalyticsConsentRequest>,
) -> Result<Response, AppError> {
    let middleware = &resources.auth_middleware;
    let auth = if request.enabled {
        middleware
            .authenticate_request_with_headers(&headers)
            .await?
    } else {
        middleware
            .authenticate_request_owing_terms(&headers)
            .await?
    };
    // A consent is the athlete's to give; an admin's support session may
    // turn it off, never on (carnet#1634).
    if request.enabled {
        auth.refuse_impersonation(
            resources.repos.admin_audit.as_ref(),
            "give consent to analytics",
        )
        .await?;
    }
    let user_id = auth.user_id;

    resources
        .repos
        .users
        .update_analytics_consent(user_id, request.enabled)
        .await?;

    // Update the in-memory consent cache so subsequent analytics events
    // respect the new preference immediately
    let hashed_user = hash_id(&user_id.to_string());
    analytics().set_consent(&hashed_user, request.enabled);

    info!(
        user_id = %user_id,
        enabled = request.enabled,
        "Analytics consent updated"
    );

    Ok((
        StatusCode::OK,
        Json(json!({ "message": "Analytics consent updated", "enabled": request.enabled })),
    )
        .into_response())
}

/// Handle locale preference update for authenticated users
///
/// Persists the user's preferred locale on the `users` table. Validates
/// the value against the compiled-in set so downstream registry lookups
/// always match an actual translation.
///
/// Reached by an account that owes the legal acceptance (carnet#1081), so
/// the accept screen can be read in the athlete's language.
pub(crate) async fn handle_update_locale(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<UpdateLocaleRequest>,
) -> Result<Response, AppError> {
    let auth = resources
        .auth_middleware
        .authenticate_request_owing_terms(&headers)
        .await?;
    let user_id = auth.user_id;

    let locale = request.locale.trim().to_ascii_lowercase();
    if !SUPPORTED_LOCALES.contains(&locale.as_str()) {
        return Err(AppError::invalid_input(format!(
            "Unsupported locale: {}. Supported: {}",
            request.locale,
            SUPPORTED_LOCALES.join(", ")
        )));
    }

    resources
        .repos
        .users
        .update_locale(user_id, &locale)
        .await?;

    info!(user_id = %user_id, locale = %locale, "User locale updated");
    // A reader of What's New by email sits in their language's segment: the
    // contact moves with the locale (carnet#2017).
    sync_reader_contact(&resources.config, &resources.repos, user_id).await;

    Ok((
        StatusCode::OK,
        Json(json!({ "message": "Locale updated", "locale": locale })),
    )
        .into_response())
}

/// Handle theme-preference update for authenticated users.
///
/// Persists (or clears) the user's pinned colour scheme on the `users`
/// table. `"light"` / `"dark"` pin the scheme across devices; JSON `null`
/// clears the pin so clients follow the operating system. Server-side
/// chart renders (messaging PNG minting) read this column and treat a
/// cleared pin as dark. Answers `204 No Content` — the client already
/// flipped its local theme and needs nothing back.
pub(crate) async fn handle_update_theme(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<UpdateThemeRequest>,
) -> Result<Response, AppError> {
    let auth = resources
        .auth_middleware
        .authenticate_request_with_headers(&headers)
        .await?;
    let user_id = auth.user_id;

    // `ColorScheme` is the one allowed set; JSON null clears the pin.
    let scheme = request
        .theme
        .as_deref()
        .map(str::trim)
        .map(ColorScheme::from_str)
        .transpose()?;

    resources
        .repos
        .users
        .set_theme(user_id, scheme.map(ColorScheme::as_str))
        .await?;

    info!(
        user_id = %user_id,
        theme = scheme.map_or("system", ColorScheme::as_str),
        "User theme updated"
    );

    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Handle coaching-persona update for authenticated users.
///
/// Persists the user's chosen output-format / cadence preference on the
/// `users` table. Validates against the [`pierre_core::models::CoachingPersona`]
/// enum's `FromStr`, so unknown values surface as `400 Bad Request` with
/// the canonical error rather than silently writing a value that won't
/// resolve to a persona block at chat time.
pub(crate) async fn handle_update_coaching_persona(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<UpdateCoachingPersonaRequest>,
) -> Result<Response, AppError> {
    let auth = resources
        .auth_middleware
        .authenticate_request_with_headers(&headers)
        .await?;
    let user_id = auth.user_id;

    let raw = request.persona.trim();
    let persona = raw.parse::<CoachingPersona>().map_err(|_| {
        AppError::invalid_input(format!(
            "Unsupported coaching persona: {raw}. Supported: casual, enthusiast, power_athlete, coach"
        ))
    })?;

    resources
        .repos
        .users
        .set_coaching_persona(user_id, persona)
        .await?;
    // The style never decides the role (carnet#827): the Coach style is a
    // voice, and the role is recorded only by `PUT /api/user/coaching-role`.

    info!(user_id = %user_id, persona = persona.as_str(), "User coaching persona updated");

    Ok((
        StatusCode::OK,
        Json(json!({ "message": "Coaching persona updated", "persona": persona.as_str() })),
    )
        .into_response())
}

/// Handle the coaching-role update for authenticated users
/// (`PUT /api/user/coaching-role`).
///
/// Records the onboarding profile-type answer — whether the user coaches
/// others — and nothing else: the reply style in `coaching_persona` is left
/// as it is, so a coach talking about their own training keeps their own
/// voice (carnet#827). The role puts the group step in the user's onboarding
/// and the coach-facing agents in their catalogue; it grants no coach access
/// to any group (`manages_roster`, ADR-018).
pub(crate) async fn handle_update_coaching_role(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<UpdateCoachingRoleRequest>,
) -> Result<Response, AppError> {
    let auth = resources
        .auth_middleware
        .authenticate_request_with_headers(&headers)
        .await?;
    let user_id = auth.user_id;

    resources
        .repos
        .users
        .set_coaches_others(user_id, request.coaches_others)
        .await?;

    info!(
        user_id = %user_id,
        coaches_others = request.coaches_others,
        "User coaching role updated"
    );

    Ok((
        StatusCode::OK,
        Json(json!({ "coaches_others": request.coaches_others })),
    )
        .into_response())
}
