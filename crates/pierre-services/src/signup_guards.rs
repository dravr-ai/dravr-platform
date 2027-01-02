// ABOUTME: The guards a door that opens an account applies first: a per-address window and the Turnstile bot check
// ABOUTME: One copy for the register form, the web app's federated sign-in, the hosted OAuth login page and the link page

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What a stranger's sign-up passes before an account is written (carnet#1063).
//!
//! The admin's bounds (the kill switch and the ceilings) live in
//! [`crate::signup_policy`] and apply to every self-serve door. The two guards
//! here belong to the doors a browser reaches:
//!
//! - a window per client address ([`OAuth2Endpoint::SignUp`]), shared by the
//!   register form, a federated sign-in that opens an account, the
//!   verification-mail resend, the confirmation press and the password reset;
//! - the Turnstile bot check, on the register form and on a federated sign-in
//!   that opens an account, when its keys are configured.
//!
//! [`AuthService::admit_federated_sign_up`](crate::auth::AuthService::admit_federated_sign_up)
//! applies both to a Google or Apple sign-in, whichever page it came from.

use std::net::IpAddr;

use pierre_auth::human_check::{HumanCheck, HumanCheckVerdict};
use pierre_auth::oauth2_server::rate_limiting::OAuth2RateLimiter;
use pierre_auth::rate_limiting::OAuth2Endpoint;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use serde_json::{json, Value};
use tracing::{error, warn};

/// What a sign-up past its address's window reads.
const TOO_MANY_SIGN_UPS: &str =
    "Too many sign-ups from this network. Wait a minute, then try again.";

/// The `details.reason` of a sign-up refused for want of the bot check, so the
/// sign-in screen, which has no widget, can send a newcomer to the form that
/// has one.
const HUMAN_CHECK_REASON: &str = "human_check_required";

/// The refusal of a sign-up whose bot check failed.
fn human_check_failed() -> AppError {
    let mut refusal = AppError::new(
        ErrorCode::PermissionDenied,
        "We could not confirm you are not a bot. Complete the check again, then retry.",
    );
    refusal.details = Some(Box::new(json!({ "reason": HUMAN_CHECK_REASON })));
    refusal
}

/// Whether `error` is the bot check refusing a sign-up, so a door with no
/// widget of its own can send the person to the form that has one.
#[must_use]
pub fn is_human_check_refused(error: &AppError) -> bool {
    error
        .details
        .as_deref()
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
        == Some(HUMAN_CHECK_REASON)
}

/// What a password reset past its address's window reads.
const TOO_MANY_RESETS: &str = "Too many requests from this network. Wait a minute, then try again.";

/// Count one sign-up, resend or confirmation press from `client` in its
/// address's window.
///
/// A router served without `ConnectInfo` has no address to key a window on,
/// and admits the request; the deployed server always has one.
///
/// # Errors
///
/// Returns a rate-limit error with its `Retry-After` past the window's
/// allowance, and a resource-unavailable error when the limiter cannot count
/// the request: an uncounted sign-up is refused rather than let through.
pub async fn meter_sign_up(limiter: &OAuth2RateLimiter, client: Option<IpAddr>) -> AppResult<()> {
    meter(limiter, client, TOO_MANY_SIGN_UPS).await
}

/// Count one password-reset request from `client` in the same window: one
/// address cannot spread resets across many accounts' hourly caps.
///
/// # Errors
///
/// The errors of [`meter_sign_up`].
pub async fn meter_password_reset(
    limiter: &OAuth2RateLimiter,
    client: Option<IpAddr>,
) -> AppResult<()> {
    meter(limiter, client, TOO_MANY_RESETS).await
}

/// Count one request from `client` in the sign-up window, `refusal` being
/// what one past it reads.
async fn meter(
    limiter: &OAuth2RateLimiter,
    client: Option<IpAddr>,
    refusal: &'static str,
) -> AppResult<()> {
    let Some(client) = client else {
        return Ok(());
    };
    let status = limiter
        .check_rate_limit(OAuth2Endpoint::SignUp, client)
        .await
        .map_err(|failure| {
            error!(error = %failure, "Sign-up window could not count the request");
            AppError::resource_unavailable("Temporarily unavailable; retry later")
        })?;
    if status.is_limited {
        warn!(
            limit = status.limit,
            "Request refused: too many from one address in the sign-up window"
        );
        return Err(AppError::new(ErrorCode::RateLimitExceeded, refusal)
            .with_retry_after(u64::from(status.retry_after_seconds.unwrap_or(1))));
    }
    Ok(())
}

/// Pass the bot check, when one is configured.
///
/// Cloudflare out of reach admits the sign-up: the per-address window and
/// the admin's ceiling still bound it, and an outage at Cloudflare must not
/// close sign-up by itself.
///
/// # Errors
///
/// Returns a permission-denied error ([`human_check_failed`]) when the
/// token is missing or Cloudflare refused it.
pub async fn pass_human_check(
    check: Option<&dyn HumanCheck>,
    token: Option<&str>,
    client: Option<IpAddr>,
) -> AppResult<()> {
    let Some(check) = check else {
        return Ok(());
    };
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        warn!("Sign-up refused: no bot-check token");
        return Err(human_check_failed());
    };
    match check.verify(token, client).await {
        HumanCheckVerdict::Passed => Ok(()),
        HumanCheckVerdict::Failed => {
            warn!("Sign-up refused: the bot check failed");
            Err(human_check_failed())
        }
        HumanCheckVerdict::Unavailable => {
            error!("Bot check unavailable; admitting the sign-up on the other guards");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_bot_checks_refusal_reads_as_one() {
        assert!(
            is_human_check_refused(&human_check_failed()),
            "the bot check's own refusal is recognized"
        );
        assert!(
            !is_human_check_refused(&AppError::not_found("User")),
            "another refusal is not the bot check's"
        );
    }
}
