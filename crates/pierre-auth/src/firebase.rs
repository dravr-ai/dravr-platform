// ABOUTME: Firebase Authentication token validation module
// ABOUTME: Validates Firebase ID tokens using Google's public keys with automatic key caching
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Firebase Authentication Token Validation
//!
//! This module provides:
//! - Firebase ID token validation using Google's public keys
//! - Token claims extraction (email, provider, etc.)
//!
//! Key fetching and caching is dravr-tronc's [`GoogleKeySet`] pointed at the
//! Firebase `securetoken@system` JWK set; the Firebase claim checks are this
//! module's own.
//!
//! ## Security Model
//!
//! - Public keys fetched from Google's official JWK set endpoint
//! - Keys reused for an hour; an unknown `kid` refetches, but never within
//!   [`dravr_tronc::iam::MIN_REFETCH_INTERVAL`] of the last fetch, so made-up
//!   key ids cannot turn each request into a fetch from Google
//! - Tokens validated for issuer, audience, and expiry
//! - Provider ID extracted from `firebase.sign_in_provider` claim
//!
//! ## Usage
//!
//! ```rust,no_run
//! use pierre_auth::firebase::FirebaseAuth;
//! use pierre_auth::config::oauth::FirebaseConfig;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let config = FirebaseConfig {
//!     project_id: Some("my-project".to_string()),
//!     api_key: None,
//!     enabled: true,
//!     ..FirebaseConfig::default()
//! };
//! let firebase = FirebaseAuth::new(config);
//!
//! // Validate a Firebase ID token
//! let claims = firebase.validate_token("eyJ...").await?;
//! println!("User email: {}", claims.email.unwrap_or_default());
//! println!("Provider: {}", claims.provider);
//! # Ok(())
//! # }
//! ```

use std::collections::HashMap;
use std::fmt;

use dravr_tronc::iam::GoogleKeySet;
use jsonwebtoken::{Algorithm, Validation};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::apple_oidc::APPLE_PROVIDER;
use crate::config::oauth::FirebaseConfig;
use crate::google_oidc::GOOGLE_PROVIDER;
use crate::oidc_rp::ProviderSubject;
use crate::signed_jwt::decode_with_key_set;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::http_client::api_inner_client;

/// Google's JWK set for the keys that sign Firebase Authentication ID tokens
pub const FIREBASE_JWKS_URL: &str =
    "https://www.googleapis.com/service_accounts/v1/jwk/securetoken@system.gserviceaccount.com";

/// Firebase issuer URL template (includes project ID)
const FIREBASE_ISSUER_TEMPLATE: &str = "https://securetoken.google.com/";

/// Firebase ID token claims
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirebaseClaims {
    /// Issuer (should be `https://securetoken.google.com/<project-id>`)
    pub iss: String,
    /// Audience (should be the Firebase project ID)
    pub aud: String,
    /// Subject (Firebase user UID)
    pub sub: String,
    /// Issued at timestamp
    pub iat: i64,
    /// Expiration timestamp
    pub exp: i64,
    /// User email (if available)
    pub email: Option<String>,
    /// Whether email is verified
    pub email_verified: Option<bool>,
    /// User display name (if available)
    pub name: Option<String>,
    /// User profile picture URL (if available)
    pub picture: Option<String>,
    /// Firebase-specific claims
    #[serde(default)]
    pub firebase: FirebaseSpecificClaims,
    /// Authentication provider extracted from `firebase.sign_in_provider`
    #[serde(skip)]
    pub provider: String,
}

impl FirebaseClaims {
    /// The provider account behind this Firebase user, as the hosted
    /// sign-ins name it: its Apple account id when it signed in with Apple,
    /// else its Google account id when Firebase lists one — the first entry
    /// under `firebase.identities["apple.com"]` or `["google.com"]`. It is not
    /// the Firebase UID in [`Self::sub`], which Firebase mints itself.
    #[must_use]
    pub fn provider_subject(&self) -> Option<ProviderSubject<'_>> {
        let signed_in_with_apple =
            self.firebase.sign_in_provider.as_deref() == Some(APPLE_PROVIDER);
        let provider = if signed_in_with_apple {
            APPLE_PROVIDER
        } else {
            GOOGLE_PROVIDER
        };
        let subject = self
            .firebase
            .identities
            .as_ref()?
            .get(provider)?
            .as_array()?
            .first()?
            .as_str()?;
        Some(ProviderSubject { provider, subject })
    }
}

/// Firebase-specific claims within the token
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FirebaseSpecificClaims {
    /// Sign-in provider (e.g., "google.com", "apple.com", "password")
    pub sign_in_provider: Option<String>,
    /// Identity claims from the provider
    pub identities: Option<HashMap<String, Value>>,
}

/// Firebase Authentication handler
///
/// Provides token validation with automatic key caching through the
/// Firebase JWK set.
pub struct FirebaseAuth {
    /// Firebase configuration
    config: FirebaseConfig,
    /// Public keys behind the Firebase `securetoken@system` JWK set
    keys: GoogleKeySet,
}

impl fmt::Debug for FirebaseAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FirebaseAuth")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl FirebaseAuth {
    /// Create a Firebase authentication handler reading Google's published
    /// Firebase signing keys at [`FIREBASE_JWKS_URL`].
    #[must_use]
    pub fn new(config: FirebaseConfig) -> Self {
        Self::with_key_set(
            config,
            GoogleKeySet::new(FIREBASE_JWKS_URL, api_inner_client().clone()),
        )
    }

    /// Create a Firebase authentication handler reading its signing keys from
    /// `keys` — the key set a test serves from a local listener.
    #[must_use]
    pub const fn with_key_set(config: FirebaseConfig, keys: GoogleKeySet) -> Self {
        Self { config, keys }
    }

    /// Check if Firebase authentication is enabled and configured
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.config.is_configured()
    }

    /// Get the Firebase project ID
    #[must_use]
    pub fn project_id(&self) -> Option<&str> {
        self.config.project_id.as_deref()
    }

    /// Validate a Firebase ID token
    ///
    /// # Arguments
    ///
    /// * `token` - The Firebase ID token to validate
    ///
    /// # Returns
    ///
    /// * `Ok(FirebaseClaims)` - The validated token claims
    /// * `Err(AppError)` - If validation fails
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Firebase is not configured
    /// - Token header cannot be decoded
    /// - Public key cannot be found for the token's key ID
    /// - Token signature is invalid
    /// - Token is expired or not yet valid
    /// - Issuer or audience doesn't match
    pub async fn validate_token(&self, token: &str) -> AppResult<FirebaseClaims> {
        // Check if Firebase is configured
        let project_id =
            self.config.project_id.as_ref().ok_or_else(|| {
                AppError::invalid_input("Firebase authentication is not configured")
            })?;

        if !self.config.enabled {
            return Err(AppError::invalid_input(
                "Firebase authentication is disabled",
            ));
        }

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&[project_id]);
        validation.set_issuer(&[format!("{FIREBASE_ISSUER_TEMPLATE}{project_id}")]);

        let mut claims: FirebaseClaims =
            decode_with_key_set(&self.keys, token, &validation, "Firebase").await?;

        claims.provider = accepted_provider(claims.firebase.sign_in_provider.as_deref())?;

        info!(
            user_id = %claims.sub,
            provider = %claims.provider,
            "Firebase token validated successfully"
        );
        debug!(
            user_id = %claims.sub,
            email = claims.email.as_deref().unwrap_or("(none)"),
            "Firebase token claims detail"
        );

        Ok(claims)
    }
}

/// The provider a token names, when Dravr signs people in with it: Google or
/// Apple, each of which vouches for the address it hands over. Any other way
/// into the Firebase project (its own passwords, a phone number, an anonymous
/// user) is refused.
fn accepted_provider(provider: Option<&str>) -> AppResult<String> {
    match provider {
        Some(accepted @ (GOOGLE_PROVIDER | APPLE_PROVIDER)) => Ok(accepted.to_owned()),
        other => {
            warn!(
                provider = other.unwrap_or("(none)"),
                "Firebase token refused: its sign-in provider is not one Dravr accepts"
            );
            Err(AppError::auth_invalid(
                "Firebase sign-in provider is not accepted",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::errors::ErrorCode;

    use super::*;

    fn claims(firebase: &Value) -> FirebaseClaims {
        serde_json::from_value(serde_json::json!({
            "iss": "https://securetoken.google.com/p",
            "aud": "p",
            "sub": "firebase-uid",
            "iat": 0,
            "exp": 0,
            "firebase": firebase,
        }))
        .unwrap()
    }

    #[test]
    fn only_google_and_apple_sign_in() {
        for provider in [GOOGLE_PROVIDER, APPLE_PROVIDER] {
            assert_eq!(
                accepted_provider(Some(provider)).ok().as_deref(),
                Some(provider),
                "{provider} signs people in"
            );
        }
        for provider in [
            Some("password"),
            Some("anonymous"),
            Some("phone"),
            Some("custom"),
            Some("github.com"),
            None,
        ] {
            let refusal = accepted_provider(provider).expect_err("not a way into Dravr");
            assert_eq!(
                refusal.code,
                ErrorCode::AuthInvalid,
                "{provider:?} is an invalid credential"
            );
        }
    }

    #[test]
    fn the_provider_subject_is_the_account_the_athlete_signed_in_with() {
        let both = serde_json::json!({
            "apple.com": ["001234.apple.sub"],
            "google.com": ["108000000000000000001"],
        });

        let apple =
            claims(&serde_json::json!({"sign_in_provider": "apple.com", "identities": both}));
        assert_eq!(
            apple.provider_subject(),
            Some(ProviderSubject {
                provider: APPLE_PROVIDER,
                subject: "001234.apple.sub",
            }),
            "an Apple sign-in names its Apple account, not a Google one it also holds"
        );

        let google =
            claims(&serde_json::json!({"sign_in_provider": "google.com", "identities": both}));
        assert_eq!(
            google.provider_subject(),
            Some(ProviderSubject {
                provider: GOOGLE_PROVIDER,
                subject: "108000000000000000001",
            }),
            "a Google sign-in names its Google account"
        );

        let password =
            claims(&serde_json::json!({"sign_in_provider": "password", "identities": both}));
        assert_eq!(
            password.provider_subject(),
            Some(ProviderSubject {
                provider: GOOGLE_PROVIDER,
                subject: "108000000000000000001",
            }),
            "any other sign-in names the Google account Firebase lists, as before Apple"
        );

        let apple_unlisted = claims(&serde_json::json!({
            "sign_in_provider": "apple.com",
            "identities": {"google.com": ["108000000000000000001"]},
        }));
        assert_eq!(
            apple_unlisted.provider_subject(),
            None,
            "an Apple sign-in Firebase lists no Apple account for names none, never the Google one"
        );
    }
}
