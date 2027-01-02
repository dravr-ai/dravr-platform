// ABOUTME: How the OAuth 2.0 endpoints admit or refuse a request by its per-endpoint, per-client window
// ABOUTME: RFC 6749 too_many_requests plus a Retry-After from the window, or a 503 when it cannot be counted
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Per-client rate-limit decisions for `/oauth2/authorize`,
//! `/oauth2/register`, `/oauth2/token` and the `/oauth2/login` sign-in, and
//! their refusals.
//!
//! The client is the address the trusted proxies recorded in front of the
//! TCP peer ([`OAuth2RateLimiter::client_address`]), so clients behind one
//! proxy keep separate windows. The JSON bodies are RFC 6749 / RFC 7591 error
//! objects, not `AppError`s, so the `Retry-After` header is written here
//! rather than by `impl IntoResponse for AppError`: one owner per wire
//! contract.

use std::net::{IpAddr, SocketAddr};

use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pierre_auth::oauth2_server::models::OAuth2Error;
use pierre_auth::oauth2_server::rate_limiting::{OAuth2RateLimiter, SignInAttempt};
use pierre_auth::rate_limiting::{OAuth2Endpoint, OAuth2RateLimitStatus};
use tracing::{error, warn};

/// The `error_description` of a request refused because the limiter could not
/// count it.
pub(crate) const LIMITER_UNAVAILABLE: &str =
    "Rate limiting is temporarily unavailable; retry later";

/// The `error_description` of a request past its window's allowance.
pub(crate) const RATE_LIMIT_EXCEEDED: &str = "Rate limit exceeded";

/// What the limiter decided about one request.
enum Admission {
    /// Within its window's allowance
    Admitted,
    /// Past its window's allowance
    Limited(OAuth2RateLimitStatus),
    /// Undecided: the limiter could not count the request, so the server
    /// cannot tell a client within its allowance from one past it
    Unavailable,
}

/// Count one request to `endpoint` from TCP peer `peer`, carrying `headers`,
/// and decide it.
async fn admit(
    limiter: &OAuth2RateLimiter,
    endpoint: OAuth2Endpoint,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> Admission {
    let client = limiter.client_address(peer.ip(), headers);
    match limiter.check_rate_limit(endpoint, client).await {
        Ok(status) if status.is_limited => Admission::Limited(status),
        Ok(_) => Admission::Admitted,
        Err(failure) => {
            error!(
                endpoint = endpoint.as_str(),
                error = %failure,
                "OAuth2 rate limiter could not count the request"
            );
            Admission::Unavailable
        }
    }
}

/// Decide one request to a JSON endpoint: `None` admits it, `Some` is the
/// response refusing it — a 429 past the window's allowance, a 503 when the
/// limiter could not count it.
pub(crate) async fn refusal(
    limiter: &OAuth2RateLimiter,
    endpoint: OAuth2Endpoint,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> Option<Response> {
    match admit(limiter, endpoint, peer, headers).await {
        Admission::Admitted => None,
        Admission::Limited(status) => {
            let refused = OAuth2Error::too_many_requests(RATE_LIMIT_EXCEEDED);
            Some(with_wait(
                (StatusCode::TOO_MANY_REQUESTS, Json(refused)).into_response(),
                status.retry_after_seconds,
            ))
        }
        Admission::Unavailable => Some(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(OAuth2Error::temporarily_unavailable(LIMITER_UNAVAILABLE)),
            )
                .into_response(),
        ),
    }
}

/// Decide one request to `/oauth2/authorize`, whose refusals are pages
/// `render` draws from the error: `too_many_requests` past the window's
/// allowance, with its `Retry-After`, and `temporarily_unavailable` when the
/// limiter could not count it. `render` gives each its status (429, 503).
pub(crate) async fn page_refusal(
    limiter: &OAuth2RateLimiter,
    peer: SocketAddr,
    headers: &HeaderMap,
    render: impl FnOnce(&OAuth2Error) -> Response,
) -> Option<Response> {
    match admit(limiter, OAuth2Endpoint::Authorize, peer, headers).await {
        Admission::Admitted => None,
        Admission::Limited(status) => Some(with_wait(
            render(&OAuth2Error::too_many_requests(RATE_LIMIT_EXCEEDED)),
            status.retry_after_seconds,
        )),
        Admission::Unavailable => Some(render(&OAuth2Error::temporarily_unavailable(
            LIMITER_UNAVAILABLE,
        ))),
    }
}

/// Count a password sign-in on the hosted login form, from `client` naming
/// `email` and presenting the browser's `known_device` cookie if it has one,
/// in its windows before the password is checked (carnet#804, carnet#908,
/// carnet#1088): `Ok` admits it, with the attempt to refund once the password
/// verifies; `Err` is the page `render` draws — `too_many_requests` with its
/// `Retry-After` when the address's or the account's window is full,
/// `temporarily_unavailable` when the limiter could not count the attempt.
///
/// # Errors
///
/// The refusal page, as above.
pub(crate) async fn sign_in_page_admission(
    limiter: &OAuth2RateLimiter,
    client: Option<IpAddr>,
    email: &str,
    known_device: Option<&str>,
    render: impl FnOnce(&OAuth2Error) -> Response,
) -> Result<SignInAttempt, Box<Response>> {
    let attempt = match limiter.begin_sign_in(client, email, known_device).await {
        Ok(attempt) => attempt,
        Err(failure) => {
            error!(error = %failure, "Hosted sign-in limiter could not count the attempt");
            return Err(Box::new(render(&OAuth2Error::temporarily_unavailable(
                LIMITER_UNAVAILABLE,
            ))));
        }
    };
    let Some(retry_after) = attempt.retry_after() else {
        return Ok(attempt);
    };
    warn!(retry_after, "Hosted sign-in refused: too many attempts");
    let mut refusal =
        OAuth2Error::too_many_requests("Too many sign-in attempts. Wait, then try again.");
    refusal.retry_after = Some(retry_after);
    Err(Box::new(with_wait(render(&refusal), refusal.retry_after)))
}

/// `response` with a refusal's `wait`, in seconds, as `Retry-After`.
///
/// The limiter sets `retry_after_seconds` on every limited status, floored at
/// one second ([`OAuth2RateLimitStatus::with_retry_after`]), and an
/// [`OAuth2Error`] carries its own in `retry_after`; the RFC's body shape has
/// no field for the wait.
pub(crate) fn with_wait(mut response: Response, wait: Option<u32>) -> Response {
    if let Some(secs) = wait {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(secs));
    }
    response
}

#[cfg(test)]
mod tests {
    use pierre_auth::config::rate_limit::RateLimitConfig;

    use super::*;

    #[tokio::test]
    async fn the_page_of_a_refused_sign_in_is_told_the_wait_its_header_names() {
        let config = RateLimitConfig {
            password_login_account_rpm: 1,
            rate_limit_window_secs: 3_600,
            ..RateLimitConfig::default()
        };
        let limiter =
            OAuth2RateLimiter::new(None, OAuth2RateLimiter::local_window_store(), &config);
        let first = limiter
            .begin_sign_in(None, "athlete@example.com", None)
            .await
            .unwrap();
        assert_eq!(first.retry_after(), None, "the window admits one");

        let mut told = None;
        let refused = sign_in_page_admission(&limiter, None, "athlete@example.com", None, |e| {
            told = e.retry_after;
            e.http_status().into_response()
        })
        .await
        .expect_err("the window is full");

        assert!(
            told.is_some_and(|wait| wait > 60),
            "the page is told it lasts past a minute: {told:?}"
        );
        assert_eq!(
            refused.headers().get(RETRY_AFTER),
            told.map(HeaderValue::from).as_ref(),
            "and the header says the same"
        );
    }
}
