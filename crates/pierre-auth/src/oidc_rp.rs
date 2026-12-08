// ABOUTME: What the hosted page's Google and Apple sign-ins share as a relying party: random tokens, error codes, the account id
// ABOUTME: One mapping of a token endpoint's refusal to the platform's errors, never echoing the provider's body

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What Google and Apple sign-in share as a relying party.
//!
//! The authorization server is a relying party of two identity providers on
//! its hosted login page, Google and Apple. Each mints the `state` and
//! `nonce` of a sign-in the same way, trades the code at a token endpoint
//! whose refusals read the same (RFC 6749 §5.2), and names the account it
//! proved by a provider-scoped subject.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use pierre_core::errors::{AppError, AppResult};
use ring::rand::{SecureRandom, SystemRandom};

/// Random bytes behind each `state` and `nonce`.
const RANDOM_TOKEN_BYTES: usize = 32;

/// An account at an identity provider, the pair an account is linked to.
///
/// The provider's name as Firebase reports it (`google.com`, `apple.com`)
/// and its stable account id there (`sub`); the same `sub` at two providers
/// names two different people.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSubject<'a> {
    /// `google.com` or `apple.com`
    pub provider: &'a str,
    /// The provider's account id
    pub subject: &'a str,
}

/// An RFC 6749 error code: lowercase letters and underscores only, so a
/// log line quoting one cannot carry anything else from the response.
#[must_use]
pub fn is_error_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= 64 && code.chars().all(|c| c.is_ascii_lowercase() || c == '_')
}

/// 32 bytes from the system random source, base64url without padding.
///
/// # Errors
///
/// Returns an internal error when the system random source fails.
pub(crate) fn random_token() -> AppResult<String> {
    let mut bytes = [0u8; RANDOM_TOKEN_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| AppError::internal("System random source failed"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The error a token endpoint's refusal of a code exchange is: `auth_invalid`
/// for `invalid_grant` (the code expired, was used, or is another client's),
/// `external_service` naming `service` for anything else. `error` is the
/// answer's `error` field, quoted only when it is an error code; the body is
/// never carried.
pub(crate) fn token_endpoint_error(
    service: &str,
    display_name: &str,
    status: u16,
    error: Option<String>,
) -> AppError {
    let code = error
        .filter(|e| is_error_code(e))
        .unwrap_or_else(|| "no error code".to_owned());
    if code == "invalid_grant" {
        return AppError::auth_invalid(format!("{display_name} refused the authorization code"));
    }
    AppError::external_service(
        service,
        format!("token endpoint answered HTTP {status} ({code})"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::errors::ErrorCode;

    #[test]
    fn an_error_code_is_lowercase_and_underscores_only() {
        assert!(is_error_code("invalid_grant"));
        assert!(!is_error_code(""));
        assert!(!is_error_code("Invalid grant"));
        assert!(!is_error_code("invalid_grant<script>"));
        assert!(!is_error_code(&"a".repeat(65)));
    }

    #[test]
    fn a_refused_code_is_an_authentication_error_and_anything_else_the_providers_fault() {
        let refused = token_endpoint_error("apple", "Apple", 400, Some("invalid_grant".into()));
        assert_eq!(refused.code, ErrorCode::AuthInvalid);
        let faulty = token_endpoint_error("apple", "Apple", 500, Some("<html>".into()));
        assert_eq!(faulty.code, ErrorCode::ExternalServiceError);
        assert!(!faulty.to_string().contains("<html>"), "{faulty}");
        assert!(faulty.to_string().contains("no error code"), "{faulty}");
    }

    #[test]
    fn random_tokens_are_43_characters_and_differ() {
        let a = random_token().unwrap();
        assert_eq!(a.len(), 43);
        assert_ne!(a, random_token().unwrap());
    }
}
