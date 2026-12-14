// ABOUTME: Who is calling a session sign-in route: a Pierre session, a hosted sign-in session, or a connect session
// ABOUTME: Carries the hosted page's channel context so a sign-in it started posts back to its conversation
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::http::HeaderMap;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_middleware::provider_link_token::{
    extract_bearer_link_token, verify_connect_session_token, verify_link_token,
    verify_signin_session_token, ProviderLinkTokenClaims, CONNECT_PROVIDER,
};
use pierre_providers::sciotte_provider::SciotteTarget;
use pierre_runtime_context::require_tenant_in;
use tracing::warn;
use uuid::Uuid;

use crate::AuthRoutesContext;

/// Post the webhook announcing the successful provider connection, awaited
/// within its short bound ([`crate::provider_link_webhook::emit`]). The channel
/// link context tells the downstream bot where to post the confirmation.
pub(crate) async fn emit_provider_linked_webhook(
    user_id: Uuid,
    tenant_id: Uuid,
    provider_name: &str,
    ctx: &LinkContext,
) {
    use crate::provider_link_webhook::{emit, ProviderLinkedEvent};
    let event = ProviderLinkedEvent::new(
        user_id,
        tenant_id,
        provider_name.to_owned(),
        ctx.target.clone(),
        ctx.channel.clone(),
        ctx.channel_thread.clone(),
    );
    emit(event).await;
}

/// Channel context carried by a provider link-token — used to emit the
/// post-back webhook after a successful connection.
#[derive(Debug, Clone)]
pub(crate) struct LinkContext {
    /// Channel slug the token was minted for (e.g. "slack")
    pub channel: String,
    /// Optional channel thread/DM id so the bot can reply in the original thread
    pub channel_thread: Option<String>,
    /// Target platform (strava / garmin / trainingpeaks / coros) from the claims
    pub target: String,
}

/// Refuse a hosted page's sign-in of `requested` when its session was minted
/// for another provider.
///
/// A provider-specific link signs in only to the provider it was minted for:
/// it must not accept another provider's notice or store a session under it.
/// The connect picker's session leaves the choice to the page, so it carries
/// no provider of its own and passes.
///
/// # Errors
/// A permission-denied error when the session names another provider.
pub(crate) fn require_link_target(
    link: &LinkContext,
    requested: SciotteTarget,
) -> Result<(), AppError> {
    let minted_for = SciotteTarget::from_target_param(&link.target).provider_name();
    if link.target != CONNECT_PROVIDER && minted_for != requested.provider_name() {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "This login link is for another provider; ask for a fresh link for this one",
        ));
    }
    Ok(())
}

/// Extract authenticated `user_id` and `tenant_id` from request headers.
///
/// Accepts two authentication methods, tried in order:
/// 1. The bearer a hosted page signs in with: the sign-in session token the
///    hosted sign-in page minted when it burned its provider link-token, or the
///    connect session the hosted connect picker minted when it burned its
///    connect link-token. It reaches only the login, 2FA, OTP, browser
///    hand-over and cancel routes. A link-token itself, of either scope, is
///    refused here: its page burned it, and a copy of its URL must sign in to
///    nothing (carnet#1874, carnet#1881).
/// 2. A standard Pierre session (cookie or Bearer JWT) — used by the web/mobile
///    `SciotteLoginModal` component.
///
/// When the link-token path is taken, the returned `LinkContext` carries the
/// channel metadata needed to emit a post-back webhook on success, and the
/// athlete it names is admitted as their channel link is
/// ([`pierre_middleware::auth::McpAuthMiddleware::admit_link_token_holder`]):
/// a pending, suspended or owing account is refused, as on a session.
///
/// `connecting` names the step when it signs in to a provider (a login, a
/// second factor, a code, a browser hand-over): an admin's support session
/// is refused it, since the session it stores outlives the support session
/// (carnet#1634). `None` for what leaves nothing behind, such as a cancel.
pub(crate) async fn authenticate(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    connecting: Option<&str>,
) -> Result<(Uuid, Uuid, Option<LinkContext>), AppError> {
    if let Some(claims) = try_verify_link_token_from_headers(resources, headers) {
        let user_id = Uuid::parse_str(&claims.sub).map_err(|_| {
            AppError::auth_invalid("Provider link-token has invalid user_id in sub claim")
        })?;
        let tenant_id = Uuid::parse_str(&claims.tid).map_err(|_| {
            AppError::auth_invalid("Provider link-token has invalid tenant_id in tid claim")
        })?;
        // The page stands in for the athlete's chat: held to the gate their
        // channel link is, status first, then the Terms (carnet#1081).
        resources
            .auth_middleware
            .admit_link_token_holder(user_id)
            .await?;
        let link_context = LinkContext {
            channel: claims.channel,
            channel_thread: claims.channel_thread,
            target: claims.tgt,
        };
        return Ok((user_id, tenant_id, Some(link_context)));
    }

    let auth_result = resources
        .auth_middleware
        .authenticate_request_with_headers(headers)
        .await?;
    if let Some(action) = connecting {
        auth_result
            .refuse_impersonation(resources.repos.admin_audit.as_ref(), action)
            .await?;
    }
    let tenants = resources.repos.tenants.as_ref();
    let tenant = require_tenant_in(tenants, &auth_result).await?;
    Ok((auth_result.user_id, tenant.as_uuid(), None))
}

/// The claims of a hosted page's sign-in bearer in the `Authorization` header.
///
/// That bearer is a sciotte sign-in session token or a connect session token,
/// verified against the server's admin JWT secret.
///
/// Returns None when the header is absent, not a Bearer token, or neither of
/// those (so the caller falls through to normal auth, which refuses a
/// link-token). A sciotte or connect link-token is logged on its way to that
/// refusal: no hosted page sends one, so it is a copied link.
pub(crate) fn try_verify_link_token_from_headers(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
) -> Option<ProviderLinkTokenClaims> {
    let header_value = headers.get("authorization").and_then(|h| h.to_str().ok());
    let token = extract_bearer_link_token(header_value)?;
    let secret = &resources.admin_jwt_secret;
    if let Ok(claims) = verify_signin_session_token(token, secret, "sciotte") {
        return Some(claims);
    }
    if let Ok(claims) = verify_connect_session_token(token, secret) {
        return Some(claims);
    }
    // The sciotte scope check also passes a connect-scoped link-token.
    if let Ok(claims) = verify_link_token(token, secret, "sciotte") {
        warn!(
            user_id = %claims.sub,
            channel = %claims.channel,
            "Refused a provider link-token on a sign-in call: only the page it opens may exchange it"
        );
    }
    None
}
