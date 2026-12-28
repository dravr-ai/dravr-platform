// ABOUTME: The provider OAuth callback: redeems the state, exchanges the code and sends the browser back
// ABOUTME: Also takes the answer to the confirmation a callback outside the starter's session is held for
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;

use axum::{
    extract::{Form, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use pierre_contremaitre::consent_strings::{KEY_ERROR_TITLE, KEY_ERROR_TRY_AGAIN};
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_core::errors::AppError;
use pierre_mcp_transport::oauth_flow_manager::OAuthTemplateRenderer;
use pierre_providers::backend_resolver;
use pierre_services::oauth_flow::{OAuthService, ParsedOAuthState};
use pierre_services::oauth_redirects;
use tracing::{error, field::Empty, info, warn};

use crate::connect_confirm::{
    hold_for_starter, ConnectConfirmForm, PendingConnect, CONNECT_CONFIRM_PATH,
};
use crate::connect_failure::{report_connect_failed, SignInFailure, SignInPath};
use crate::oauth_connect::queue_connect_follow_ups;
use crate::short_link::preferred_locale;
use crate::AuthRoutesContext;

/// `GET /api/oauth/callback/{provider}`: the provider sent the browser back.
pub(crate) async fn handle_oauth_callback(
    State(resources): State<AuthRoutesContext>,
    Path(provider): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    answer_callback(&resources, &provider, &params, &headers, false).await
}

/// `POST /api/oauth/connect/confirm`: the reader answered the page that a
/// callback outside the starter's session shows
/// ([`crate::connect_confirm::hold_for_starter`]).
pub(crate) async fn handle_connect_confirm(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Form(form): Form<ConnectConfirmForm>,
) -> Result<Response, AppError> {
    let provider = form.provider.clone();
    let params = form.into_callback_params();
    answer_callback(&resources, &provider, &params, &headers, true).await
}

/// Finish the callback `params` carry, or answer with the page that holds it.
#[tracing::instrument(
    skip(resources, params, headers),
    fields(
        route = "oauth_callback",
        provider = %provider,
        user_id = Empty,
        success = Empty,
    )
)]
async fn answer_callback(
    resources: &AuthRoutesContext,
    provider: &str,
    params: &HashMap<String, String>,
    headers: &HeaderMap,
    confirmed: bool,
) -> Result<Response, AppError> {
    let oauth_routes = OAuthService::new(resources.data.clone(), resources.config.clone());
    let failure_text = FailureText {
        strings: &resources.messaging_strings,
        locale: preferred_locale(headers),
    };

    // Check if we should redirect to a separate frontend URL
    let frontend_url = &resources.config.frontend_url;

    let Some(code) = params.get("code") else {
        return cancelled_callback(&oauth_routes, frontend_url.as_deref(), provider, params).await;
    };

    let state = params
        .get("state")
        .ok_or_else(|| AppError::auth_invalid("Missing OAuth state parameter"))?;

    // Before the state is spent or the code exchanged: is this the browser of
    // the account that started the connect?
    let label =
        backend_resolver::brand_name(&resources.provider_registry, provider).unwrap_or(provider);
    let pending = PendingConnect {
        provider,
        label,
        state,
        code,
        confirm_path: CONNECT_CONFIRM_PATH,
        confirmed,
    };
    match hold_for_starter(resources, headers, &pending).await {
        Ok(None) => {}
        Ok(Some(page)) => return Ok(page),
        Err(e) => {
            return Ok(callback_failure_response(
                frontend_url.as_deref(),
                provider,
                &e,
                None,
                &failure_text,
            ))
        }
    }

    // A state that does not redeem never names a redirect: the failure goes to
    // the frontend or the error page, never to a URL the caller chose.
    let parsed_state = match oauth_routes.redeem_state(state, provider).await {
        Ok(parsed_state) => parsed_state,
        Err(e) => {
            return Ok(callback_failure_response(
                frontend_url.as_deref(),
                provider,
                &e,
                None,
                &failure_text,
            ))
        }
    };
    let verified_mobile_url = parsed_state.mobile_redirect_url().map(str::to_owned);
    let (state_user, state_tenant) = (parsed_state.user_id(), parsed_state.tenant_id());

    match oauth_routes
        .complete_callback(code, provider, parsed_state)
        .await
    {
        Ok(response) => {
            // The backfill or the first read, then the connection's report,
            // queued to run inside a request of their own (carnet#1352).
            queue_connect_follow_ups(resources, &response.user_id, &response.provider).await;

            // Completion reaches the client through the durable path:
            // `complete_callback` has already written the notification row, and
            // `append_oauth_notifications_to_response` attaches every unread one
            // to the next tool response. The push that used to run here fanned
            // out over session-keyed MCP protocol streams, which revision
            // 2026-07-28 removed along with protocol sessions.

            // Priority: mobile redirect URL > frontend URL > render template
            // Mobile apps pass redirect URL through OAuth state for deep linking
            if let Some(mobile_url) = &response.mobile_redirect_url {
                let redirect_url = oauth_redirects::oauth_return_url(
                    mobile_url.trim_end_matches('/'),
                    provider,
                    true,
                    None,
                );
                // Don't log the full URL — a hosted-connect return carries the
                // connect link-token in its query string.
                info!(provider = %provider, "Redirecting OAuth success to embedded return URL");
                return Ok(
                    (StatusCode::FOUND, [(header::LOCATION, redirect_url)], "").into_response()
                );
            }

            // If frontend URL is configured, redirect to frontend with success params
            if let Some(url) = frontend_url {
                let base = format!("{}/oauth-callback", url.trim_end_matches('/'));
                let redirect_url = oauth_redirects::oauth_return_url(&base, provider, true, None);
                info!(provider = %provider, "Redirecting OAuth success to frontend");
                return Ok(
                    (StatusCode::FOUND, [(header::LOCATION, redirect_url)], "").into_response()
                );
            }

            // Otherwise serve the success page directly (same-origin production)
            let html = OAuthTemplateRenderer::render_success_template(provider, &response);

            Ok((StatusCode::OK, [(header::CONTENT_TYPE, "text/html")], html).into_response())
        }
        Err(e) => {
            // A code the provider refused, or an exchange that failed: the
            // athlete is still at connect either way.
            let failure = if e.is_server_fault() {
                SignInFailure::System
            } else {
                SignInFailure::TurnedDown
            };
            report_connect_failed(
                state_user,
                state_tenant,
                provider,
                SignInPath::OAuth,
                failure,
            );
            Ok(callback_failure_response(
                frontend_url.as_deref(),
                provider,
                &e,
                verified_mobile_url.as_deref(),
                &failure_text,
            ))
        }
    }
}

/// Answer a callback that carries no `code`: the reader cancelled, or the
/// provider returned an error (e.g. Strava sends `?error=access_denied`).
///
/// Redirects back to the frontend callback page (or mobile deep link) with a
/// friendly error instead of surfacing a raw `AuthInvalid` JSON body to the
/// browser. The mobile redirect is honoured only once the state is redeemed:
/// this branch is reachable by anyone, so an unverified state would be an
/// open redirect (carnet#556). A cancelled flow is over, so burning its state
/// here costs nothing.
async fn cancelled_callback(
    oauth_routes: &OAuthService,
    frontend_url: Option<&str>,
    provider: &str,
    params: &HashMap<String, String>,
) -> Result<Response, AppError> {
    let error_msg = params.get("error").map_or("cancelled", String::as_str);
    let state = params.get("state").map_or("", String::as_str);
    let redeemed = oauth_routes.redeem_state(state, provider).await.ok();
    if let Some(parsed) = redeemed.as_ref() {
        report_provider_refusal(parsed, provider, error_msg);
    }
    let mobile_url = redeemed
        .as_ref()
        .and_then(|parsed| parsed.mobile_redirect_url());
    if let Some(mobile_url) = mobile_url {
        let redirect_url = oauth_redirects::oauth_return_url(
            mobile_url.trim_end_matches('/'),
            provider,
            false,
            Some(error_msg),
        );
        return Ok((StatusCode::FOUND, [(header::LOCATION, redirect_url)], "").into_response());
    }
    if let Some(url) = frontend_url {
        let base = format!("{}/oauth-callback", url.trim_end_matches('/'));
        let redirect_url =
            oauth_redirects::oauth_return_url(&base, provider, false, Some(error_msg));
        return Ok((StatusCode::FOUND, [(header::LOCATION, redirect_url)], "").into_response());
    }
    Err(AppError::auth_invalid("OAuth authorization was cancelled"))
}

/// Report a callback the provider sent back with an `error` instead of a
/// code, for a state this server issued: a launch nobody else could have
/// started.
///
/// `access_denied` (and no error at all) is the athlete closing or declining
/// the consent screen, which is a cancel, not a failure, and reports
/// nothing. RFC 6749 §4.1.2.1's `temporarily_unavailable` and `server_error`
/// are the provider being down; any other code is the provider refusing the
/// request.
fn report_provider_refusal(parsed: &ParsedOAuthState, provider: &str, error: &str) {
    let failure = match error {
        "access_denied" | "cancelled" => return,
        "temporarily_unavailable" | "server_error" => SignInFailure::Unavailable,
        _ => SignInFailure::TurnedDown,
    };
    report_connect_failed(
        parsed.user_id(),
        parsed.tenant_id(),
        provider,
        SignInPath::OAuth,
        failure,
    );
}

/// Log a failed OAuth callback at the level its cause deserves.
///
/// A made-up or spent state, or a code the provider refused, can be sent by
/// anyone; only the server or the provider failing is worth a page.
fn log_callback_failure(e: &AppError) {
    if e.is_server_fault() {
        error!("OAuth callback failed: {}", e);
    } else {
        warn!("OAuth callback refused: {}", e);
    }
}

/// What a failed callback's page says, in the language the browser asks for.
struct FailureText<'a> {
    strings: &'a MessagingStringsRegistry,
    locale: &'static str,
}

/// The response to an OAuth callback that failed.
///
/// `mobile_url` is the redirect from a state this server redeemed, or `None`
/// when the state never redeemed — it is never read from the query string.
///
/// Priority: mobile redirect URL > frontend URL > rendered error page.
fn callback_failure_response(
    frontend_url: Option<&str>,
    provider: &str,
    e: &AppError,
    mobile_url: Option<&str>,
    text: &FailureText<'_>,
) -> Response {
    log_callback_failure(e);

    if let Some(mobile_url) = mobile_url {
        let redirect_url =
            oauth_redirects::oauth_failure_url(mobile_url.trim_end_matches('/'), provider, e);
        // Don't log the full URL — a hosted-connect return carries the
        // connect link-token in its query string.
        info!(provider = %provider, "Redirecting OAuth error to embedded return URL");
        return (StatusCode::FOUND, [(header::LOCATION, redirect_url)], "").into_response();
    }

    // If frontend URL is configured, redirect to frontend with error params
    if let Some(url) = frontend_url {
        let base = format!("{}/oauth-callback", url.trim_end_matches('/'));
        let redirect_url = oauth_redirects::oauth_failure_url(&base, provider, e);
        info!(provider = %provider, "Redirecting OAuth error to frontend");
        return (StatusCode::FOUND, [(header::LOCATION, redirect_url)], "").into_response();
    }

    let html = OAuthTemplateRenderer::render_error_template(
        text.locale,
        &text.strings.get(KEY_ERROR_TITLE, text.locale),
        &text.strings.get(KEY_ERROR_TRY_AGAIN, text.locale),
    );
    let status = if e.is_server_fault() {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::BAD_REQUEST
    };

    (status, [(header::CONTENT_TYPE, "text/html")], html).into_response()
}
