// ABOUTME: The Sign in with Apple Services ID the hosted authorization server signs athletes in through
// ABOUTME: Read from APPLE_SIGN_IN_*; the .p8 key is proven at load, and Debug fingerprints it, never prints it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::env;
use std::fmt;

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use tracing::error;

use super::oauth::secret_fingerprint;

/// Apple's authorization endpoint, where the athlete signs in with Apple.
pub const APPLE_AUTHORIZATION_ENDPOINT: &str = "https://appleid.apple.com/auth/authorize";

/// Apple's token endpoint, where an authorization code is exchanged for the
/// ID token naming the athlete and a refresh token.
pub const APPLE_TOKEN_ENDPOINT: &str = "https://appleid.apple.com/auth/token";

/// Apple's revocation endpoint, where a refresh token is revoked when the
/// account it signs in to is deleted (App Store guideline 5.1.1(v)).
pub const APPLE_REVOCATION_ENDPOINT: &str = "https://appleid.apple.com/auth/revoke";

/// The JWK set Apple signs its ID tokens with.
pub const APPLE_JWKS_URL: &str = "https://appleid.apple.com/auth/keys";

/// The issuer of Apple's ID tokens, and the audience of the client secret.
pub const APPLE_ISSUER: &str = "https://appleid.apple.com";

/// The Services ID behind "Continue with Apple" on the hosted `/oauth2/login`
/// page, and the key that authenticates it.
///
/// The endpoints default to Apple's own; a test points them at a local stand-in.
#[derive(Clone)]
pub struct AppleSignInConfig {
    /// The Services ID (Apple's `client_id`, also the ID token audience)
    pub services_id: String,
    /// The Apple Developer Team ID, the client secret's issuer
    pub team_id: String,
    /// The id of the Sign in with Apple key, the client secret's `kid`
    pub key_id: String,
    /// The key itself (the `.p8` PEM), read only for its length and
    /// fingerprint in log lines
    private_key: SecretString,
    /// The key, parsed and proven to sign once at load
    signing_key: EncodingKey,
    /// Where the athlete is sent to sign in with Apple
    pub authorization_endpoint: String,
    /// Where the authorization code is exchanged
    pub token_endpoint: String,
    /// Where a refresh token is revoked
    pub revocation_endpoint: String,
    /// The JWK set Apple signs its ID tokens with
    pub jwks_url: String,
    /// The `iss` Apple's ID tokens carry
    pub issuer: String,
    /// The iOS app's bundle id (`APPLE_SIGN_IN_APP_ID`; the Dravr app's is
    /// `ai.dravr.app`), the primary App ID the Services ID is grouped under.
    /// Apple's server-to-server notifications are configured on that App ID
    /// and may name it as their audience, so a notification is accepted for
    /// it as well as for the Services ID. The ID token never is.
    pub app_id: Option<String>,
}

impl AppleSignInConfig {
    /// The Services ID `APPLE_SIGN_IN_SERVICES_ID`, `APPLE_SIGN_IN_TEAM_ID`,
    /// `APPLE_SIGN_IN_KEY_ID` and `APPLE_SIGN_IN_PRIVATE_KEY` name, or `None`
    /// unless all four are set to something other than blanks and the key
    /// signs; with the optional App ID `APPLE_SIGN_IN_APP_ID` names.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        Self::from_values(
            env::var("APPLE_SIGN_IN_SERVICES_ID").ok().as_deref(),
            env::var("APPLE_SIGN_IN_TEAM_ID").ok().as_deref(),
            env::var("APPLE_SIGN_IN_KEY_ID").ok().as_deref(),
            env::var("APPLE_SIGN_IN_PRIVATE_KEY").ok().as_deref(),
        )
        .map(|config| config.with_app_id(env::var("APPLE_SIGN_IN_APP_ID").ok().as_deref()))
    }

    /// This configuration with `app_id` as the App ID notifications may be
    /// addressed to; a blank or absent one leaves none.
    #[must_use]
    pub fn with_app_id(mut self, app_id: Option<&str>) -> Self {
        self.app_id = present(app_id).map(str::to_owned);
        self
    }

    /// The Services ID these values name, over Apple's own endpoints, or
    /// `None` unless all four are present and non-blank and the key is an
    /// ES256 key that signs: a half-configured client could only fail at
    /// Apple, after the athlete has already signed in there. A private key
    /// written on one line with `\n` escapes, as a secret manager may hold
    /// it, reads as its PEM.
    #[must_use]
    pub fn from_values(
        services_id: Option<&str>,
        team_id: Option<&str>,
        key_id: Option<&str>,
        private_key: Option<&str>,
    ) -> Option<Self> {
        let services_id = present(services_id)?;
        let team_id = present(team_id)?;
        let key_id = present(key_id)?;
        let private_key = present(private_key)?.replace("\\n", "\n");

        let Some(signing_key) = proven_signing_key(&private_key) else {
            error!(
                key_id,
                key_length = private_key.len(),
                key_fingerprint = %secret_fingerprint(&private_key),
                "APPLE_SIGN_IN_PRIVATE_KEY is not an ES256 private key that signs; Sign in with Apple stays off"
            );
            return None;
        };
        Some(Self {
            services_id: services_id.to_owned(),
            team_id: team_id.to_owned(),
            key_id: key_id.to_owned(),
            private_key: SecretString::from(private_key),
            signing_key,
            authorization_endpoint: APPLE_AUTHORIZATION_ENDPOINT.to_owned(),
            token_endpoint: APPLE_TOKEN_ENDPOINT.to_owned(),
            revocation_endpoint: APPLE_REVOCATION_ENDPOINT.to_owned(),
            jwks_url: APPLE_JWKS_URL.to_owned(),
            issuer: APPLE_ISSUER.to_owned(),
            app_id: None,
        })
    }

    /// The key that signs the client secret.
    #[must_use]
    pub const fn signing_key(&self) -> &EncodingKey {
        &self.signing_key
    }

    /// The length of the key, for spotting a truncated one in a log line.
    #[must_use]
    pub fn key_length(&self) -> usize {
        self.private_key.expose_secret().len()
    }

    /// The first 8 hex characters of the key's SHA-256, for telling deployed
    /// keys apart in a log line.
    #[must_use]
    pub fn key_fingerprint(&self) -> String {
        secret_fingerprint(self.private_key.expose_secret())
    }
}

/// `value` trimmed, unless it is absent or blank.
fn present(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

/// `pem` parsed as an EC private key, when it signs an ES256 token.
fn proven_signing_key(pem: &str) -> Option<EncodingKey> {
    let key = EncodingKey::from_ec_pem(pem.as_bytes()).ok()?;
    jsonwebtoken::encode(&Header::new(Algorithm::ES256), &json!({}), &key).ok()?;
    Some(key)
}

impl fmt::Debug for AppleSignInConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppleSignInConfig")
            .field("services_id", &self.services_id)
            .field("team_id", &self.team_id)
            .field("key_id", &self.key_id)
            .field("key_length", &self.key_length())
            .field("key_fingerprint", &self.key_fingerprint())
            .field("authorization_endpoint", &self.authorization_endpoint)
            .field("token_endpoint", &self.token_endpoint)
            .field("revocation_endpoint", &self.revocation_endpoint)
            .field("jwks_url", &self.jwks_url)
            .field("issuer", &self.issuer)
            .field("app_id", &self.app_id)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_oidc::tests::generated_p8;

    fn config(key: Option<&str>) -> Option<AppleSignInConfig> {
        AppleSignInConfig::from_values(
            Some(" ai.dravr.signin "),
            Some("TEAM123456"),
            Some("KEY1234567"),
            key,
        )
    }

    #[test]
    fn every_value_is_needed_and_a_blank_one_counts_as_absent() {
        let key = generated_p8();
        assert!(config(Some(&key)).is_some());
        assert!(config(None).is_none());
        assert!(config(Some("   ")).is_none());
        assert!(AppleSignInConfig::from_values(None, Some("T"), Some("K"), Some(&key)).is_none());
        assert!(
            AppleSignInConfig::from_values(Some("S"), Some(""), Some("K"), Some(&key)).is_none()
        );
        assert!(AppleSignInConfig::from_values(Some("S"), Some("T"), None, Some(&key)).is_none());
        let loaded = config(Some(&key)).unwrap();
        assert_eq!(loaded.services_id, "ai.dravr.signin");
        assert_eq!(loaded.token_endpoint, APPLE_TOKEN_ENDPOINT);
        assert_eq!(loaded.issuer, APPLE_ISSUER);
    }

    #[test]
    fn the_app_id_is_optional_and_a_blank_one_counts_as_absent() {
        let key = generated_p8();
        let loaded = config(Some(&key)).unwrap();
        assert_eq!(loaded.app_id, None);
        assert_eq!(loaded.clone().with_app_id(None).app_id, None);
        assert_eq!(loaded.clone().with_app_id(Some("  ")).app_id, None);
        assert_eq!(
            loaded.with_app_id(Some(" ai.dravr.app ")).app_id.as_deref(),
            Some("ai.dravr.app")
        );
    }

    #[test]
    fn a_key_that_does_not_sign_leaves_apple_off() {
        assert!(config(Some("not a pem")).is_none());
        let rsa_shaped = "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n"; // secret-scan-ok: PEM armour with no key material
        assert!(config(Some(rsa_shaped)).is_none());
    }

    #[test]
    fn a_key_held_on_one_line_with_escaped_newlines_reads_as_its_pem() {
        let one_line = generated_p8().replace('\n', "\\n");
        assert!(!one_line.contains('\n'));
        assert!(config(Some(&one_line)).is_some());
    }

    #[test]
    fn debug_names_the_key_by_its_fingerprint_and_never_prints_it() {
        let key = generated_p8();
        let loaded = config(Some(&key)).unwrap();
        let printed = format!("{loaded:?}");
        let body = key.lines().nth(1).unwrap();
        assert!(!printed.contains(body), "{printed}");
        assert!(printed.contains(&loaded.key_fingerprint()), "{printed}");
        assert!(printed.contains("KEY1234567"), "{printed}");
    }
}
