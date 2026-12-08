// ABOUTME: Bearer challenges and transport refusals for MCP authentication failures
// ABOUTME: Builds RFC 9728 / RFC 6750 WWW-Authenticate values and maps an auth AppError to its AuthError
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::mcp::auth::AuthError;
use pierre_auth::config::{protected_resource_metadata_url, www_authenticate_challenge};
use pierre_auth::dpop::{dpop_challenge, dpop_credential};
use pierre_auth::user_status::REAUTHORIZE_DETAIL;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_middleware::auth::AuthRefusal;
use serde_json::Value;
use tracing::{debug, error};

/// The `error_description` of the `/mcp` challenge refusing a delegated grant
/// whose account has no legal acceptance in force (carnet#1081).
///
/// RFC 6750 §3 asks for human-readable text in the `%x20-21 / %x23-5B /
/// %x5D-7E` range: no quote, no backslash. A client that shows it tells the
/// person why it is about to send them through authorization again.
pub(super) const TERMS_NOT_ACCEPTED_CHALLENGE: &str =
    "Accept the current Dravr Terms of Service and Privacy Policy, then authorize this connection again";

/// Build the RFC 6750 §3.1 `insufficient_scope` challenge naming the grant the
/// caller is missing.
///
/// The `scope` parameter is the whole point of this error code: a client that
/// reads it knows exactly which grant to re-request and can recover, where a
/// bare 403 tells it only that it lost. `resource_metadata` rides along so the
/// client also knows *which* authorization server to ask.
///
/// For a call a step-up would cure (owl §7.6), `scope` is the step-up scope
/// ([`pierre_auth::oauth2_server::step_up_scope::challenge_scope`]): the
/// token's own grant and the one-off question over the streams it needs,
/// which a host following MCP's step-up flow re-authorizes with.
pub(super) fn insufficient_scope_challenge(resource_url: &str, scope: &str) -> String {
    let metadata_url = protected_resource_metadata_url(resource_url);
    format!(
        "Bearer resource_metadata=\"{metadata_url}\", error=\"insufficient_scope\", scope=\"{scope}\""
    )
}

/// The transport refusal for an authentication failure.
///
/// Only a refused credential is a 401 `invalid_token`, which tells an `OAuth`
/// client its token is dead and sends it to refresh and re-authorize. A spent
/// request budget is a 429 carrying the refusal's own retry window, and a
/// server-side failure (a database error reading the user or the usage
/// counter) is a 500: neither says anything about the credential, and a 401
/// for either loops the client through re-authorization only to be refused
/// again. An account the status gate refused (pending approval, suspended) is
/// a 403 naming that state, for the same reason: the token authenticated.
/// Mirrors `AppError::into_auth_refusal` on the REST routes.
///
/// A refusal of the `DPoP` binding rules adds the `DPoP` challenge naming its
/// code and the accepted algorithms beside the Bearer one (RFC 9449 §7.1).
///
/// A delegated grant whose account has no legal acceptance in force is the
/// one authenticated credential answered with a 401: `invalid_token` with
/// `error_description` [`TERMS_NOT_ACCEPTED_CHALLENGE`] (carnet#1081). Its
/// client refreshes, the refresh is refused, and it re-authorizes through the
/// hosted accept page, the only place an MCP client can show it. A personal
/// token or an API key has no authorization to go back to, so it keeps its
/// 403 naming where to accept. `authorization` is the header the token was
/// presented in: a token presented under `DPoP` is also challenged under it.
pub(super) fn auth_refusal(
    refusal: &AuthRefusal,
    resource_url: &str,
    authorization: &str,
) -> AuthError {
    let error = &refusal.error;
    if sends_to_reauthorize(error) {
        debug!(error = %error, "MCP request refused: the account must accept the current terms");
        return AuthError::Unauthorized {
            www_authenticate: terms_challenge(resource_url, authorization),
        };
    }
    if let Some(kept) = credential_kept_refusal(error) {
        return kept;
    }
    if error.is_server_fault() {
        error!(error = %error, "MCP request failed: authentication could not complete");
        return AuthError::Internal {
            reason: error.sanitized_message(),
        };
    }
    debug!(error = %error, "MCP request rejected: bearer token failed validation");
    let bearer = www_authenticate_challenge(resource_url, Some("invalid_token"));
    let www_authenticate = match refusal.dpop_error {
        Some(code) => format!("{}, {bearer}", dpop_challenge(Some(code))),
        None => bearer,
    };
    AuthError::Unauthorized { www_authenticate }
}

/// The `WWW-Authenticate` value refusing a delegated grant whose account has
/// no legal acceptance in force.
///
/// `invalid_token` naming why, under Bearer, and first under `DPoP` for a
/// token presented under it (RFC 9449 §7.1).
fn terms_challenge(resource_url: &str, authorization: &str) -> String {
    let description = format!("error_description=\"{TERMS_NOT_ACCEPTED_CHALLENGE}\"");
    let bearer = www_authenticate_challenge(resource_url, Some("invalid_token"));
    let bearer = format!("{bearer}, {description}");
    if dpop_credential(authorization).is_some() {
        format!(
            "{}, {description}, {bearer}",
            dpop_challenge(Some("invalid_token"))
        )
    } else {
        bearer
    }
}

/// Whether `error` is a legal refusal of a credential whose client
/// re-authorizes: a delegated grant, flagged `details.reauthorize` by the
/// admission gate.
fn sends_to_reauthorize(error: &AppError) -> bool {
    error.code == ErrorCode::LegalAcceptanceRequired
        && error
            .details
            .as_deref()
            .and_then(|details| details.get(REAUTHORIZE_DETAIL))
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

/// The refusal for a credential that authenticated.
///
/// A spent request budget is a 429 and an account the admission gate did
/// not admit a 403 naming why; `None` for any other failure.
fn credential_kept_refusal(error: &AppError) -> Option<AuthError> {
    match error.code {
        ErrorCode::RateLimitExceeded => {
            debug!(error = %error, "MCP request refused: the credential's request budget is spent");
            Some(AuthError::RateLimited {
                retry_after_secs: error.retry_after_secs().unwrap_or(1),
                reason: error.sanitized_message(),
            })
        }
        ErrorCode::AccountPending
        | ErrorCode::AccountSuspended
        | ErrorCode::LegalAcceptanceRequired => {
            debug!(error = %error, "MCP request refused: the account is not admitted");
            Some(AuthError::Forbidden {
                reason: error.sanitized_message(),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESOURCE: &str = "https://mcp.example.com/mcp";

    #[test]
    fn the_terms_description_is_rfc_6750_text() {
        // RFC 6750 §3: error_description = 1*( %x20-21 / %x23-5B / %x5D-7E )
        assert!(
            TERMS_NOT_ACCEPTED_CHALLENGE
                .bytes()
                .all(|b| matches!(b, 0x20..=0x21 | 0x23..=0x5B | 0x5D..=0x7E)),
            "bug: the description leaves the RFC 6750 charset: {TERMS_NOT_ACCEPTED_CHALLENGE}"
        );
        assert!(
            TERMS_NOT_ACCEPTED_CHALLENGE.contains(' '),
            "bug: the description is a sentence for a person, not a code"
        );
    }

    #[test]
    fn a_bearer_token_is_challenged_under_bearer_only() {
        let challenge = terms_challenge(RESOURCE, "Bearer abc");
        assert!(
            challenge.starts_with("Bearer "),
            "bug: a Bearer token gets the Bearer challenge: {challenge}"
        );
        assert!(
            !challenge.contains("DPoP"),
            "bug: no DPoP challenge for a Bearer token: {challenge}"
        );
        assert!(
            challenge.contains("error=\"invalid_token\""),
            "bug: the challenge sends the client to refresh: {challenge}"
        );
        assert!(
            challenge.contains(&format!(
                "error_description=\"{TERMS_NOT_ACCEPTED_CHALLENGE}\""
            )),
            "bug: the challenge says why: {challenge}"
        );
    }

    #[test]
    fn a_dpop_token_is_also_challenged_under_dpop() {
        let challenge = terms_challenge(RESOURCE, "DPoP abc");
        assert!(
            challenge.starts_with("DPoP error=\"invalid_token\""),
            "bug: RFC 9449 §7.1 challenges a DPoP token under DPoP: {challenge}"
        );
        assert!(
            challenge.contains(", Bearer "),
            "bug: the Bearer challenge stays beside it: {challenge}"
        );
        assert_eq!(
            challenge
                .matches(&format!(
                    "error_description=\"{TERMS_NOT_ACCEPTED_CHALLENGE}\""
                ))
                .count(),
            2,
            "bug: each challenge says why: {challenge}"
        );
    }
}
