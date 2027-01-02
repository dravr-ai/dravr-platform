// ABOUTME: Central admin authorization guard for routes requiring admin privileges
// ABOUTME: Verifies user has admin role and returns 403 Forbidden if not authorized
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Admin Authorization Guard
//!
//! This module provides centralized admin authorization checking for route handlers.
//! Instead of each handler performing inline `user.role.is_admin()` checks,
//! handlers can use the `require_admin_session` helper function, or
//! `require_admin` where no request credential is at hand.
//!
//! # Usage
//!
//! ```rust,no_run
//! use pierre_auth::auth::AuthResult;
//! use pierre_database::database::repositories::UserRepository;
//! use pierre_middleware::admin_guard::require_admin_session;
//! use std::sync::Arc;
//!
//! async fn admin_handler(
//!     auth: AuthResult,
//!     users: Arc<dyn UserRepository>,
//! ) -> Result<String, pierre_core::errors::AppError> {
//!     let admin_user = require_admin_session(&auth, &users).await?;
//!     Ok(format!("Welcome admin: {}", admin_user.email))
//! }
//! ```

use super::extractors::extract_auth_from_headers;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request};
use axum::middleware::Next;
use axum::response::Response;
use pierre_auth::auth::AuthResult;
use pierre_core::admin::models::{AdminPermissions, ValidatedAdminToken};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::User;
use pierre_database::database::repositories::UserRepository;
use pierre_runtime_context::MiddlewareCtx;
use std::sync::Arc;
use tracing::warn;
use uuid::Uuid;

/// Require admin privileges for a user
///
/// Verifies that the authenticated user has the admin role.
/// Returns the User record if authorized, or 403 Forbidden if not.
/// It reads the role alone: a route of the admin console asks
/// [`require_admin_session`], which also reads the credential.
///
/// # Arguments
///
/// * `user_id` - The authenticated user's ID (from `AuthResult.user_id`)
/// * `users` - User repository for user lookup
///
/// # Errors
///
/// Returns an error if:
/// - User not found in database
/// - Database query fails
/// - User does not have admin role (returns 403 Forbidden)
///
/// # Example
///
/// ```rust,no_run
/// use pierre_auth::auth::AuthResult;
/// use pierre_middleware::admin_guard::require_admin;
///
/// # async fn example(auth: AuthResult, users: std::sync::Arc<dyn pierre_database::database::repositories::UserRepository>) -> Result<(), pierre_core::errors::AppError> {
/// let admin = require_admin(auth.user_id, &users).await?;
/// println!("Admin {} authorized", admin.email);
/// # Ok(())
/// # }
/// ```
pub async fn require_admin(
    user_id: Uuid,
    users: &Arc<dyn UserRepository>,
) -> Result<User, AppError> {
    // SECURITY: Global lookup — admin guard runs before tenant context is resolved
    let user = users
        .get_global(user_id)
        .await
        .map_err(|e| AppError::internal(format!("Failed to get user: {e}")))?
        .ok_or_else(|| AppError::not_found("User not found"))?;

    if !user.role.is_admin() {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "Admin privileges required",
        ));
    }

    Ok(user)
}

/// Require an admin signed in to Dravr: the admin role ([`require_admin`]),
/// then a credential the console is served to ([`refuse_outside_admin`]).
///
/// # Errors
///
/// Everything [`require_admin`] returns, and `PermissionDenied` for an
/// admin's API key.
pub async fn require_admin_session(
    auth: &AuthResult,
    users: &Arc<dyn UserRepository>,
) -> Result<User, AppError> {
    let user = require_admin(auth.user_id, users).await?;
    refuse_outside_admin(auth)?;
    Ok(user)
}

/// Refuse the admin console to an outside client acting for an admin, such as
/// their API key.
///
/// The role is the signed-in admin's, not every credential's they hold.
/// Programs use an admin token at `/admin/*`, which carries its own
/// permissions, or the admin tools over `/mcp`.
///
/// A `403`: the credential is valid, and a `401` would sign its app out.
///
/// # Errors
///
/// `PermissionDenied` for an outside client's credential.
pub fn refuse_outside_admin(auth: &AuthResult) -> Result<(), AppError> {
    if !auth.acts_for_outside_client() {
        return Ok(());
    }
    warn!(
        user_id = %auth.user_id,
        credential = auth.auth_method.display_name(),
        "Refused the admin console to an outside client"
    );
    Err(AppError::new(
        ErrorCode::PermissionDenied,
        "The admin console is served to a signed-in admin session only",
    ))
}

/// Axum middleware that gates web admin routes behind cookie/session auth.
///
/// Used by the human-facing admin tabs mounted at `/api/admin/...` so the
/// same routes that programmatic clients hit at `/admin/...` (with
/// admin-token JWT) are reachable from a logged-in admin in the browser
/// without a separate token. Returns 401 if no valid session is found,
/// 403 if the user is not an admin or the credential is an admin's API key.
///
/// # Errors
///
/// Returns the inner `AppError` rendered as an HTTP response when:
/// - The session token is missing, invalid, or expired
/// - The looked-up user is not present
/// - The user's role is not `admin`
/// - The credential is an outside client's ([`refuse_outside_admin`])
pub async fn cookie_admin_middleware<C: MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    headers: HeaderMap,
    mut request: Request<Body>,
    next: Next,
) -> Result<Response, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let user = require_admin_session(&auth, &resources.repos().users).await?;
    // Synthesize a `ValidatedAdminToken` so handlers downstream that
    // expect `Extension<ValidatedAdminToken>` (set by the programmatic
    // `admin_auth_middleware`) work identically when the request comes
    // through cookie auth.
    let admin_token = cookie_admin_token(&user, auth.active_tenant_id);
    request.extensions_mut().insert(admin_token.clone());
    // The audit recorder wrapping the admin routes runs outside this layer
    // and reads who acted from the response (carnet#1391).
    let mut response = next.run(request).await;
    response.extensions_mut().insert(admin_token);
    Ok(response)
}

/// Build the `ValidatedAdminToken` granted to a cookie-authenticated admin.
///
/// There is one admin role and it holds every power (carnet#1567), so every
/// admin's console session carries [`AdminPermissions::super_admin`] and
/// `is_super_admin = true`: the `require_permission`/`is_super_admin` checks
/// inside cookie-mounted handlers (store moderation, admin-token management,
/// tiers, configuration, cross-tenant reads) all pass for a signed-in admin.
/// The caller is [`cookie_admin_middleware`], which has already refused
/// anyone who is not an admin.
///
/// Those checks still decide something for the other credential the same
/// handlers accept: a service token. `is_super_admin` there is a scope stored
/// on the token, not a user role, and a token minted without it stays held to
/// the permissions and the tenant it was given.
#[must_use]
pub fn cookie_admin_token(user: &User, active_tenant_id: Option<Uuid>) -> ValidatedAdminToken {
    ValidatedAdminToken {
        token_id: format!("cookie:{}", user.id),
        service_name: user.email.clone(),
        permissions: AdminPermissions::super_admin(),
        is_super_admin: true,
        tenant_id: active_tenant_id.map(|t| t.to_string()),
        user_info: None,
        // The signed-in admin is the admin every write is attributed to.
        operator_user_id: Some(user.id),
    }
}
