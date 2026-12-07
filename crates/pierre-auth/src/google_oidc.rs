// ABOUTME: Server-side Google OpenID Connect sign-in: the account-chooser URL, the code exchange, the ID token check
// ABOUTME: Accepts an ID token only from its own back-channel token call, bound to the sign-in's nonce and client id
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! "Continue with Google" on the hosted authorization-server login page.
//!
//! The authorization server is the relying party: [`GoogleOidcClient::begin`]
//! mints the `state`, `nonce` and PKCE verifier of one sign-in and the URL of
//! Google's account chooser; the callback hands the code back to
//! [`GoogleOidcClient::exchange_code`], which trades it at Google's token
//! endpoint over the back channel, and [`GoogleOidcClient::verify_id_token`]
//! checks the ID token that answer carries.
//!
//! An ID token is never accepted from the browser on this path. Any Google
//! service account can mint a Google-signed token for an arbitrary audience,
//! so a token is trusted only because this server fetched it with its own
//! client secret and a code Google issued for this sign-in, and because it
//! carries this sign-in's nonce.

use secrecy::ExposeSecret;
use std::fmt;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use dravr_tronc::http_client::describe_request_error;
use dravr_tronc::iam::GoogleKeySet;
use jsonwebtoken::{Algorithm, Validation};
use pierre_core::constant_time::secrets_equal;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::http_client::api_inner_client;
use pierre_core::models::normalize_email;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use tracing::debug;

use crate::config::GoogleSignInConfig;
use crate::google_jwt::decode_google_signed;
use crate::http::oauth_client;
use crate::oauth2_client::PkceParams;

/// The `OpenID` Connect scopes the sign-in asks for: an identity, its email
/// and the display name a new account starts with.
pub const GOOGLE_SIGN_IN_SCOPE: &str = "openid email profile";

/// How long one sign-in may take between the account chooser and the callback.
pub const GOOGLE_SIGN_IN_TTL: Duration = Duration::from_secs(600);

/// The provider name a Google identity is recorded under, the one Firebase
/// reports for its own Google sign-ins.
pub const GOOGLE_PROVIDER: &str = "google.com";

/// The issuers Google signs its ID tokens under; it uses both spellings.
const GOOGLE_ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];

/// Where Google returns the athlete, under the authorization server's issuer.
const GOOGLE_CALLBACK_PATH: &str = "/oauth2/login/google/callback";

/// Random bytes behind each `state` and `nonce`.
const RANDOM_TOKEN_BYTES: usize = 32;

/// The `claims` request (OIDC Core §5.5) asking Google to put `auth_time` in
/// the ID token: when the athlete last authenticated to Google.
///
/// Google documents neither `max_age` nor `prompt=login` and says it does
/// not support re-authentication requests; it names `auth_time` when asked
/// this way and the client's "Session age claims" setting is on (Sign in with
/// Google security bundle). A sign-in that must be fresh therefore reads the
/// claim and refuses a token without one.
const AUTH_TIME_CLAIMS_REQUEST: &str = r#"{"id_token":{"auth_time":{"essential":true}}}"#;

/// How far ahead of this server's clock Google's `auth_time` may be and
/// still be read, as now: the decoder's own leeway on `exp`.
const AUTH_TIME_LEEWAY_SECS: i64 = 60;

/// The redirect URI Google returns to for an issuer, the one to register on
/// the Google client. A trailing `/` on the issuer is not doubled.
#[must_use]
pub fn google_callback_url(issuer_url: &str) -> String {
    format!("{}{GOOGLE_CALLBACK_PATH}", issuer_url.trim_end_matches('/'))
}

/// One sign-in, begun: the values the callback must see again, and where to
/// send the athlete. Deliberately not `Debug`: every field is a secret of
/// this sign-in.
pub struct GoogleSignInStart {
    /// Returned by Google on the callback; binds it to this sign-in
    pub state: String,
    /// Carried inside the ID token; binds the token to this sign-in
    pub nonce: String,
    /// PKCE verifier the code exchange proves
    pub code_verifier: String,
    /// Google's account chooser, with every parameter of this sign-in
    pub authorization_url: String,
}

impl fmt::Debug for GoogleSignInStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleSignInStart")
            .field("state", &"[REDACTED]")
            .field("nonce", &"[REDACTED]")
            .field("code_verifier", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// The Google account an ID token proved.
#[derive(Debug, Clone)]
pub struct GoogleIdentity {
    /// Google's stable account id (`sub`)
    pub subject: String,
    /// The account's email, normalized; Google verified it
    pub email: String,
    /// The account's display name, when it shares one
    pub name: Option<String>,
    /// When Google last authenticated the account (`auth_time`, Unix
    /// seconds), when the token says; Google says only when asked
    /// ([`GoogleOidcClient::begin_with_auth_time`])
    pub auth_time: Option<i64>,
}

impl GoogleIdentity {
    /// When Google authenticated the account, as of `now` (Unix seconds):
    /// the token's `auth_time`, a time slightly ahead of `now` read as `now`;
    /// `None` when the token names none, or one further ahead than clock
    /// skew explains.
    #[must_use]
    pub fn authenticated_at(&self, now: i64) -> Option<i64> {
        self.auth_time
            .filter(|at| *at <= now.saturating_add(AUTH_TIME_LEEWAY_SECS))
            .map(|at| at.min(now))
    }
}

/// The ID token claims the sign-in reads. `iss`, `aud` and `exp` are checked
/// by the decoder.
#[derive(Deserialize)]
struct GoogleIdTokenClaims {
    sub: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    email_verified: Option<bool>,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    azp: Option<String>,
    #[serde(default)]
    name: Option<String>,
    /// Read leniently: any value but an integer reads as none, so an
    /// ordinary sign-in never fails on a claim it does not need, and a
    /// fresh-sign-in request is refused for want of it.
    #[serde(default, deserialize_with = "lenient_epoch_seconds")]
    auth_time: Option<i64>,
}

/// An integer claim as Unix seconds; any other JSON value as `None`.
fn lenient_epoch_seconds<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Value::deserialize(deserializer)?.as_i64())
}

/// What Google's token endpoint answers; only the fields the sign-in reads.
#[derive(Deserialize)]
struct TokenEndpointAnswer {
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// The Google `OpenID` Connect relying party the hosted login page signs in through.
pub struct GoogleOidcClient {
    config: GoogleSignInConfig,
    /// Google's ID-token signing keys, cached across sign-ins
    keys: GoogleKeySet,
}

impl fmt::Debug for GoogleOidcClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleOidcClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl GoogleOidcClient {
    /// A client for `config`, reading Google's signing keys from its `jwks_url`.
    #[must_use]
    pub fn new(config: GoogleSignInConfig) -> Self {
        let keys = GoogleKeySet::new(config.jwks_url.clone(), api_inner_client().clone());
        Self { config, keys }
    }

    /// Begin a sign-in that Google will return to `redirect_uri`.
    ///
    /// # Errors
    ///
    /// Returns an internal error when the system random source fails.
    pub fn begin(&self, redirect_uri: &str) -> AppResult<GoogleSignInStart> {
        self.start(redirect_uri, None)
    }

    /// [`Self::begin`] for a sign-in that must be fresh (a step-up): it also
    /// asks Google for the account's `auth_time` with a `claims` request,
    /// which the callback reads.
    ///
    /// # Errors
    ///
    /// Returns an internal error when the system random source fails.
    pub fn begin_with_auth_time(&self, redirect_uri: &str) -> AppResult<GoogleSignInStart> {
        self.start(redirect_uri, Some(AUTH_TIME_CLAIMS_REQUEST))
    }

    /// The sign-in [`Self::begin`] and [`Self::begin_with_auth_time`] make,
    /// naming `claims` (OIDC Core §5.5) when given.
    fn start(&self, redirect_uri: &str, claims: Option<&str>) -> AppResult<GoogleSignInStart> {
        let state = random_token()?;
        let nonce = random_token()?;
        let pkce = PkceParams::generate();
        let mut params = vec![
            ("response_type", "code"),
            ("client_id", self.config.client_id.as_str()),
            ("redirect_uri", redirect_uri),
            ("scope", GOOGLE_SIGN_IN_SCOPE),
            ("state", state.as_str()),
            ("nonce", nonce.as_str()),
            ("code_challenge", pkce.code_challenge.as_str()),
            ("code_challenge_method", pkce.code_challenge_method.as_str()),
            ("prompt", "select_account"),
        ];
        if let Some(claims) = claims {
            params.push(("claims", claims));
        }
        let query = params
            .iter()
            .map(|(name, value)| format!("{name}={}", urlencoding::encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        let authorization_url = format!("{}?{query}", self.config.authorization_endpoint);
        Ok(GoogleSignInStart {
            state,
            nonce,
            code_verifier: pkce.code_verifier,
            authorization_url,
        })
    }

    /// Exchange the authorization code Google returned for the ID token it
    /// issued, authenticating with the client secret (`client_secret_post`)
    /// and proving the PKCE verifier. `redirect_uri` must be the one the
    /// sign-in began with.
    ///
    /// # Errors
    ///
    /// `auth_invalid` when Google refuses the code (`invalid_grant`: expired,
    /// already used, or not issued to this client); `external_service` when
    /// Google cannot be reached, refuses this client, or answers without an
    /// ID token. No error carries Google's response body.
    pub async fn exchange_code(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
    ) -> AppResult<String> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", self.config.client_id.as_str()),
            ("client_secret", self.config.client_secret.expose_secret()),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ];
        let response = oauth_client()?
            .post(&self.config.token_endpoint)
            .form(&form)
            .send()
            .await
            .map_err(|e| {
                AppError::external_service(
                    "google",
                    format!("token endpoint unreachable: {}", describe_request_error(e)),
                )
            })?;
        let status = response.status();
        let answer: Option<TokenEndpointAnswer> = response.json().await.ok();

        if !status.is_success() {
            let code = answer
                .and_then(|a| a.error)
                .filter(|e| is_error_code(e))
                .unwrap_or_else(|| "no error code".to_owned());
            if code == "invalid_grant" {
                return Err(AppError::auth_invalid(
                    "Google refused the authorization code",
                ));
            }
            return Err(AppError::external_service(
                "google",
                format!("token endpoint answered HTTP {} ({code})", status.as_u16()),
            ));
        }

        answer.and_then(|a| a.id_token).ok_or_else(|| {
            AppError::external_service("google", "token endpoint answered without an ID token")
        })
    }

    /// Verify the ID token this server received from Google's token endpoint
    /// for the sign-in that minted `expected_nonce`.
    ///
    /// Checks the RS256 signature under Google's published keys, the issuer,
    /// the audience (this client), expiry, and that `iss`, `aud`, `exp` and
    /// `sub` are present; then the nonce, the authorized party when named,
    /// and that Google verified the email it names.
    ///
    /// # Errors
    ///
    /// An authentication error for any token that fails a check; an internal
    /// error when Google's signing keys cannot be fetched.
    pub async fn verify_id_token(
        &self,
        id_token: &str,
        expected_nonce: &str,
    ) -> AppResult<GoogleIdentity> {
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&[self.config.client_id.as_str()]);
        validation.set_issuer(&GOOGLE_ISSUERS);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);

        let claims: GoogleIdTokenClaims =
            decode_google_signed(&self.keys, id_token, &validation, "Google sign-in").await?;

        let nonce_matches = claims
            .nonce
            .as_deref()
            .is_some_and(|nonce| secrets_equal(nonce.as_bytes(), expected_nonce.as_bytes()));
        if !nonce_matches {
            debug!("Google ID token nonce is missing or belongs to another sign-in");
            return Err(AppError::auth_invalid("Invalid token"));
        }
        if claims
            .azp
            .as_deref()
            .is_some_and(|azp| azp != self.config.client_id)
        {
            debug!("Google ID token was issued to another authorized party");
            return Err(AppError::auth_invalid("Invalid token"));
        }
        let email = claims
            .email
            .as_deref()
            .map(normalize_email)
            .filter(|email| !email.is_empty())
            .ok_or_else(|| AppError::auth_invalid("The Google account shares no email address"))?;
        if claims.email_verified != Some(true) {
            return Err(AppError::auth_invalid(
                "The Google account's email address is not verified",
            ));
        }

        Ok(GoogleIdentity {
            subject: claims.sub,
            email,
            name: claims.name.filter(|name| !name.trim().is_empty()),
            auth_time: claims.auth_time,
        })
    }
}

/// An RFC 6749 error code: lowercase letters and underscores only, so a
/// log line quoting one cannot carry anything else from the response.
fn is_error_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= 64 && code.chars().all(|c| c.is_ascii_lowercase() || c == '_')
}

/// 32 bytes from the system random source, base64url without padding.
fn random_token() -> AppResult<String> {
    let mut bytes = [0u8; RANDOM_TOKEN_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| AppError::internal("System random source failed"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::{GoogleIdTokenClaims, GoogleIdentity, AUTH_TIME_LEEWAY_SECS};

    const NOW: i64 = 1_800_000_000;

    fn identity(auth_time: Option<i64>) -> GoogleIdentity {
        GoogleIdentity {
            subject: "108000000000000000001".to_owned(),
            email: "runner@gmail.com".to_owned(),
            name: None,
            auth_time,
        }
    }

    #[test]
    fn a_token_naming_no_auth_time_says_nothing_of_when_the_athlete_signed_in() {
        assert_eq!(identity(None).authenticated_at(NOW), None);
    }

    #[test]
    fn the_auth_time_google_names_is_read_as_is_however_old() {
        let weeks_ago = NOW - 21 * 24 * 3600;
        assert_eq!(
            identity(Some(weeks_ago)).authenticated_at(NOW),
            Some(weeks_ago)
        );
        assert_eq!(
            identity(Some(NOW - 10)).authenticated_at(NOW),
            Some(NOW - 10)
        );
    }

    #[test]
    fn an_auth_time_within_clock_skew_ahead_reads_as_now_and_further_ahead_as_none() {
        assert_eq!(
            identity(Some(NOW + AUTH_TIME_LEEWAY_SECS)).authenticated_at(NOW),
            Some(NOW)
        );
        assert_eq!(
            identity(Some(NOW + AUTH_TIME_LEEWAY_SECS + 1)).authenticated_at(NOW),
            None
        );
    }

    fn claims_with(auth_time: &str) -> Result<GoogleIdTokenClaims, serde_json::Error> {
        serde_json::from_str(&format!(
            r#"{{"sub":"108000000000000000001","auth_time":{auth_time}}}"#
        ))
    }

    #[test]
    fn an_auth_time_that_is_not_an_integer_reads_as_none_and_never_fails_the_token() {
        for malformed in [r#""1800000000""#, "1800000000.5", "null", "true", "{}"] {
            let claims = claims_with(malformed)
                .unwrap_or_else(|e| panic!("bug: auth_time {malformed} failed the token: {e}"));
            assert_eq!(claims.auth_time, None, "auth_time {malformed}");
        }
        assert_eq!(claims_with("1800000000").unwrap().auth_time, Some(NOW));
        let absent: GoogleIdTokenClaims =
            serde_json::from_str(r#"{"sub":"108000000000000000001"}"#).unwrap();
        assert_eq!(absent.auth_time, None);
    }
}
