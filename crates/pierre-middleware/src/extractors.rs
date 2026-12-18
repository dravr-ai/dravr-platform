// ABOUTME: Axum extractors for common authentication patterns in route handlers
// ABOUTME: Eliminates duplicated auth extraction code by providing FromRequestParts implementations
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::ops::Deref;
use std::sync::Arc;

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::HeaderMap;

use pierre_auth::auth::AuthResult;
use pierre_auth::security::cookies::{auth_cookie_name, get_cookie_value};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_runtime_context::MiddlewareCtx;

/// Axum extractor that authenticates a user from the `Authorization` header or web session cookie (`auth_cookie_name()`).
///
/// Tries the `Authorization` header first, then falls back to the web session cookie (`auth_cookie_name()`).
/// Returns the full [`AuthResult`] including `user_id`, `auth_method`,
/// and `active_tenant_id`. A delegated OAuth grant is refused with 403: see
/// [`extract_auth_from_headers`].
///
/// # Usage
///
/// Add `auth: AuthenticatedUser` as a handler parameter alongside `State(resources)`.
/// The extractor reads from request headers automatically:
///
/// - `auth.user_id` — the authenticated user's UUID
/// - `auth.into_inner()` — consume the extractor to get the full [`AuthResult`]
#[derive(Debug)]
pub struct AuthenticatedUser(pub AuthResult);

impl Deref for AuthenticatedUser {
    type Target = AuthResult;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AuthenticatedUser {
    /// Consume the extractor and return the inner [`AuthResult`]
    #[must_use]
    pub fn into_inner(self) -> AuthResult {
        self.0
    }
}

impl<C: MiddlewareCtx> FromRequestParts<Arc<C>> for AuthenticatedUser {
    type Rejection = AppError;

    fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<C>,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let headers = parts.headers.clone();
        let state = state.clone(); // Safe: Arc clone for async block
        async move {
            let auth_result = extract_auth_from_headers(&headers, &state).await?;
            Ok(Self(auth_result))
        }
    }
}

/// [`AuthenticatedUser`] on a route an account still awaiting approval must
/// reach: its plan step, its checkout, its subscription.
///
/// A pending account is admitted with its own session once the legal gate in
/// force passes it, or under an admin's support session, which reads and
/// must be refused every write by the handler
/// ([`AuthResult::refuse_impersonation`]). Its API key is still refused, and
/// a suspended account is refused as everywhere.
#[derive(Debug)]
pub struct AwaitingApprovalUser(pub AuthResult);

impl Deref for AwaitingApprovalUser {
    type Target = AuthResult;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<C: MiddlewareCtx> FromRequestParts<Arc<C>> for AwaitingApprovalUser {
    type Rejection = AppError;

    fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<C>,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let headers = parts.headers.clone();
        let state = state.clone(); // Safe: Arc clone for async block
        async move {
            let auth_result = extract_auth_any_approval(&headers, &state).await?;
            Ok(Self(auth_result))
        }
    }
}

/// Extract and authenticate user from `Authorization` header or web session cookie (`auth_cookie_name()`).
///
/// Shared logic used by the [`AuthenticatedUser`] extractor. Tries the `Authorization` header
/// first, then falls back to the web session cookie (`auth_cookie_name()`) formatted as a Bearer token.
///
/// Only the athlete's own credential passes: every route behind this acts with the athlete's
/// whole authority and reads no scope, so a delegated OAuth grant is refused.
///
/// # Errors
///
/// Returns [`AppError`] if:
/// - No `Authorization` header or web session cookie (`auth_cookie_name()`) is present
/// - The token is invalid or expired
/// - The token is a delegated OAuth grant (403 `PermissionDenied`, passed through unchanged)
/// - The account is pending approval or suspended (403 `AccountPending` /
///   `AccountSuspended`, passed through unchanged)
/// - The user lookup or rate limit check fails
///
/// A spent request budget stays a 429, an account the status gate refused
/// its 403 and a server-side failure its 5xx ([`AppError::into_auth_refusal`]);
/// every other failure is a 401.
pub async fn extract_auth_from_headers<C: MiddlewareCtx>(
    headers: &HeaderMap,
    resources: &Arc<C>,
) -> Result<AuthResult, AppError> {
    let auth_value = request_credential(headers)
        .ok_or_else(|| AppError::auth_invalid("Missing authorization header or cookie"))?;

    resources
        .authenticate_request(Some(&auth_value))
        .await
        .map_err(rest_refusal)
}

/// [`extract_auth_from_headers`] on a route an owing account must still reach.
///
/// An account that owes the legal acceptance reaches it with its session
/// (carnet#1081): listing and revoking its applications' access, listing and
/// unlinking its chat channels. Its status is still enforced and an API key
/// still gated; only a first-party session passes the legal gate.
///
/// # Errors
///
/// As [`extract_auth_from_headers`], less the legal refusal of a session.
pub async fn extract_auth_owing_terms<C: MiddlewareCtx>(
    headers: &HeaderMap,
    resources: &Arc<C>,
) -> Result<AuthResult, AppError> {
    let auth_value = request_credential(headers)
        .ok_or_else(|| AppError::auth_invalid("Missing authorization header or cookie"))?;

    resources
        .authenticate_request_owing_terms(Some(&auth_value))
        .await
        .map_err(rest_refusal)
}

/// [`extract_auth_from_headers`] on a route an account still awaiting
/// approval must reach ([`AwaitingApprovalUser`]).
///
/// # Errors
///
/// As [`extract_auth_from_headers`], less the pending refusal of a session.
async fn extract_auth_any_approval<C: MiddlewareCtx>(
    headers: &HeaderMap,
    resources: &Arc<C>,
) -> Result<AuthResult, AppError> {
    let auth_value = request_credential(headers)
        .ok_or_else(|| AppError::auth_invalid("Missing authorization header or cookie"))?;

    resources
        .authenticate_request_any_approval(Some(&auth_value))
        .await
        .map_err(rest_refusal)
}

/// A REST authentication refusal as the request's answer.
///
/// A refused delegation is a genuine credential used where it does not
/// apply: 403, carrying the sentence that says where it does. Folded into a
/// 401 it would send the application back to re-authenticate for a token
/// that would be refused again.
fn rest_refusal(e: AppError) -> AppError {
    if e.code == ErrorCode::PermissionDenied {
        e
    } else {
        e.into_auth_refusal("Authentication failed")
    }
}

/// The credential a REST request authenticates with, as an `Authorization`
/// value: the header when present, else the web session cookie as a `Bearer`
/// token. `None` when the request carries neither.
///
/// The one pick [`extract_auth_from_headers`] authenticates and a layer that
/// reads the request's credential before the handler runs reads, so the two
/// never look at different credentials.
#[must_use]
pub fn request_credential(headers: &HeaderMap) -> Option<String> {
    headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .map(ToOwned::to_owned)
        .or_else(|| {
            get_cookie_value(headers, &auth_cookie_name()).map(|token| format!("Bearer {token}"))
        })
}

/// The TCP peer of a request, when the server was served with `ConnectInfo`.
///
/// Read through axum's own `ConnectInfo` extractor, so a router that supplies
/// the peer with `MockConnectInfo` reads the same way. Never rejects: a router
/// driven with neither reads as no peer. The peer is a proxy's address behind
/// the deployed chain; `TrustedProxies::client_address` turns it and
/// `X-Forwarded-For` into the client's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerAddress(pub Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for PeerAddress {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(
            ConnectInfo::<SocketAddr>::from_request_parts(parts, state)
                .await
                .ok()
                .map(|ConnectInfo(addr)| addr.ip()),
        ))
    }
}
