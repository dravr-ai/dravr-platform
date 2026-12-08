// ABOUTME: Server-side Sign in with Apple: the authorization URL, the ES256 client secret, the code exchange, the ID token check
// ABOUTME: Accepts an ID token only from its own back-channel token call; revokes the refresh token when the account is deleted
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! "Continue with Apple" on the hosted authorization-server login page.
//!
//! The authorization server is the relying party, as for Google:
//! [`AppleOidcClient::begin`] mints the `state` and `nonce` of one sign-in
//! and the URL of Apple's sign-in page. Asking for the athlete's name and
//! email obliges `response_mode=form_post`, so Apple returns with a
//! cross-site form POST carrying the code, and — on the first sign-in only —
//! the athlete's name in the `user` field ([`parse_user_field`]).
//! [`AppleOidcClient::exchange_code`] trades the code at Apple's token
//! endpoint over the back channel, authenticating with a client secret this
//! server signs with its Sign in with Apple key
//! ([`AppleOidcClient::client_secret`]), and
//! [`AppleOidcClient::verify_id_token`] checks the ID token that answer
//! carries. Apple supports no PKCE on this flow; the code is bound to this
//! sign-in by the sealed, browser-bound transaction and the nonce.
//!
//! The refresh token Apple issues with the code is kept, sealed, only so the
//! authorization can be revoked at Apple when the account is deleted
//! ([`AppleOidcClient::revoke`], App Store guideline 5.1.1(v)).
//!
//! Apple also posts server-to-server notifications when an athlete stops
//! using Sign in with Apple with this app or deletes their Apple Account;
//! [`AppleOidcClient::verify_notification`] checks one under the same keys
//! and issuer as the ID token. Apple configures those notifications on the
//! primary App ID, so their audience may be that App ID as well as the
//! Services ID; the ID token's is the Services ID alone.

use std::fmt;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use dravr_tronc::http_client::describe_request_error;
use dravr_tronc::iam::GoogleKeySet;
use jsonwebtoken::{Algorithm, Header, Validation};
use pierre_core::constant_time::secrets_equal;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::http_client::api_inner_client;
use pierre_core::models::normalize_email;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tracing::debug;

use crate::config::apple_sign_in::APPLE_ISSUER;
use crate::config::{AppleSignInConfig, OAuth2ServerConfig};
use crate::http::oauth_client;
use crate::oidc_rp::{is_error_code, random_token, token_endpoint_error};
use crate::signed_jwt::decode_with_key_set;

/// The provider name an Apple identity is recorded under, the one Firebase
/// reports for its own Apple sign-ins.
pub const APPLE_PROVIDER: &str = "apple.com";

/// The scopes the sign-in asks for: the athlete's name and email. Apple
/// names no `openid` scope; the ID token comes with the code regardless.
const APPLE_SIGN_IN_SCOPE: &str = "name email";

/// How long one sign-in may take between Apple's page and the callback.
pub const APPLE_SIGN_IN_TTL: Duration = Duration::from_secs(600);

/// Where Apple returns the athlete, under the authorization server's issuer.
const APPLE_CALLBACK_PATH: &str = "/oauth2/login/apple/callback";

/// The audience of the client secret: Apple's own issuer, whatever endpoints
/// and token issuer a test points the configuration at.
const CLIENT_SECRET_AUDIENCE: &str = APPLE_ISSUER;

/// How long a client secret this server signs is valid. Apple accepts up to
/// six months; one is minted for each call, so minutes are plenty.
const CLIENT_SECRET_TTL_SECS: i64 = 300;

/// The longest display name a new account takes from Apple's `user` field.
const MAX_DISPLAY_NAME_CHARS: usize = 100;

/// The redirect URI Apple returns to for an issuer, the one to register on
/// the Services ID. A trailing `/` on the issuer is not doubled.
#[must_use]
pub fn apple_callback_url(issuer_url: &str) -> String {
    format!("{}{APPLE_CALLBACK_PATH}", issuer_url.trim_end_matches('/'))
}

/// One sign-in, begun: the values the callback must see again, and where to
/// send the athlete.
pub struct AppleSignInStart {
    /// Returned by Apple on the callback; binds it to this sign-in
    pub state: String,
    /// Carried inside the ID token; binds the token to this sign-in
    pub nonce: String,
    /// Apple's sign-in page, with every parameter of this sign-in
    pub authorization_url: String,
}

impl fmt::Debug for AppleSignInStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppleSignInStart")
            .field("state", &"[REDACTED]")
            .field("nonce", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// What Apple's token endpoint issued for a code. Both are credentials, so
/// `Debug` prints neither.
pub struct AppleTokens {
    /// The ID token naming the athlete
    pub id_token: String,
    /// The refresh token that keeps the authorization alive at Apple, which
    /// deletion revokes; Apple may omit it
    pub refresh_token: Option<SecretString>,
}

impl fmt::Debug for AppleTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppleTokens")
            .field("id_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// The Apple account an ID token proved.
#[derive(Debug, Clone)]
pub struct AppleIdentity {
    /// Apple's stable account id for this team (`sub`)
    pub subject: String,
    /// The account's email, normalized; Apple verified it. A private relay
    /// address when the athlete chose to hide theirs.
    pub email: String,
    /// Whether the email is a private relay address
    pub is_private_email: bool,
}

/// What Apple answered a revocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppleRevocation {
    /// Revoked, or already invalid: Apple answers both alike
    Revoked,
    /// Apple refused it, with the error code it named (or `http_<status>`)
    Refused(String),
    /// Apple could not be reached
    Unreachable,
}

impl AppleRevocation {
    /// The outcome as a log field and a receipt word: `revoked`,
    /// `unreachable`, or the refusal's error code.
    #[must_use]
    pub fn outcome(&self) -> &str {
        match self {
            Self::Revoked => "revoked",
            Self::Refused(code) => code,
            Self::Unreachable => "unreachable",
        }
    }
}

/// What a server-to-server notification says happened to an Apple account
/// (Apple's "Processing changes for Sign in with Apple accounts").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppleAccountEvent {
    /// The person stopped using Sign in with Apple with this app
    /// (`consent-revoked`): Apple invalidated the authorization
    ConsentRevoked,
    /// The person deleted their Apple Account (`account-delete`, which
    /// Apple's page also spells `account-deleted`)
    AccountDeleted,
    /// The person turned off forwarding to their private relay address
    EmailDisabled,
    /// The person turned forwarding to their private relay address back on
    EmailEnabled,
    /// An event type this server does not act on, as Apple named it
    Other(String),
}

impl AppleAccountEvent {
    /// The event Apple's `type` names.
    #[must_use]
    pub fn from_type(event_type: &str) -> Self {
        match event_type {
            "consent-revoked" => Self::ConsentRevoked,
            "account-delete" | "account-deleted" => Self::AccountDeleted,
            "email-disabled" => Self::EmailDisabled,
            "email-enabled" => Self::EmailEnabled,
            other => Self::Other(other.to_owned()),
        }
    }

    /// The event as a log field.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::ConsentRevoked => "consent-revoked",
            Self::AccountDeleted => "account-delete",
            Self::EmailDisabled => "email-disabled",
            Self::EmailEnabled => "email-enabled",
            Self::Other(event_type) => event_type,
        }
    }
}

/// A server-to-server notification Apple signed, verified.
#[derive(Debug, Clone)]
pub struct AppleNotification {
    /// What happened
    pub event: AppleAccountEvent,
    /// Apple's account id for this team (`events.sub`), the one sign-in links
    pub subject: String,
    /// The relay address an email event is about, normalized
    pub email: Option<String>,
    /// Whether that address is a private relay address
    pub is_private_email: bool,
    /// When Apple issued the notification (`iat`), to the second: an event
    /// issued before an Apple account was linked says nothing about that link
    pub issued_at: Timestamp,
}

/// The claims of a notification the server reads; `iss` and `aud` are
/// checked by the decoder, `iat` here (the decoder can require only the
/// claims it validates).
#[derive(Deserialize)]
struct AppleNotificationClaims {
    #[serde(default)]
    iat: Option<i64>,
    events: Value,
}

/// The `events` claim of a notification.
#[derive(Deserialize)]
struct AppleNotificationEvents {
    #[serde(rename = "type", default)]
    event_type: String,
    #[serde(default)]
    sub: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default, deserialize_with = "bool_or_string")]
    is_private_email: bool,
}

/// The ID token claims the sign-in reads. `iss`, `aud` and `exp` are checked
/// by the decoder.
#[derive(Deserialize)]
struct AppleIdTokenClaims {
    sub: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default, deserialize_with = "bool_or_string")]
    email_verified: bool,
    #[serde(default, deserialize_with = "bool_or_string")]
    is_private_email: bool,
    #[serde(default)]
    nonce: Option<String>,
}

/// A claim Apple sends as a JSON boolean or as the string `"true"` or
/// `"false"`; any other value reads as `false`.
fn bool_or_string<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Value::deserialize(deserializer)? {
        Value::Bool(value) => value,
        Value::String(text) => text == "true",
        _ => false,
    })
}

/// The claims of the client secret (Apple's "Creating a client secret").
#[derive(Serialize)]
struct ClientSecretClaims<'a> {
    iss: &'a str,
    iat: i64,
    exp: i64,
    aud: &'a str,
    sub: &'a str,
}

/// What Apple's token endpoint answers; only the fields the sign-in reads.
#[derive(Deserialize)]
struct TokenEndpointAnswer {
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// The body of an Apple error answer.
#[derive(Deserialize)]
struct ErrorAnswer {
    #[serde(default)]
    error: Option<String>,
}

/// The Sign in with Apple relying party the hosted login page signs in
/// through, and the account deletion revokes through.
pub struct AppleOidcClient {
    config: AppleSignInConfig,
    /// Apple's ID-token signing keys, cached across sign-ins
    keys: GoogleKeySet,
}

impl fmt::Debug for AppleOidcClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppleOidcClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl AppleOidcClient {
    /// A client for `config`, reading Apple's signing keys from its
    /// `jwks_url` (tronc's key set reads any JWK set, Apple's included).
    #[must_use]
    pub fn new(config: AppleSignInConfig) -> Self {
        let keys = GoogleKeySet::new(config.jwks_url.clone(), api_inner_client().clone());
        Self { config, keys }
    }

    /// The client the authorization server's configuration names, if any:
    /// the one an account's deletion revokes through.
    #[must_use]
    pub fn from_config(oauth2_server: &OAuth2ServerConfig) -> Option<Self> {
        oauth2_server
            .apple_sign_in
            .as_deref()
            .map(|config| Self::new(config.clone()))
    }

    /// The Services ID this client signs in and revokes as.
    #[must_use]
    pub fn services_id(&self) -> &str {
        &self.config.services_id
    }

    /// Begin a sign-in that Apple will return to `redirect_uri` with a form POST.
    ///
    /// # Errors
    ///
    /// Returns an internal error when the system random source fails.
    pub fn begin(&self, redirect_uri: &str) -> AppResult<AppleSignInStart> {
        let state = random_token()?;
        let nonce = random_token()?;
        let params = [
            ("response_type", "code"),
            ("response_mode", "form_post"),
            ("client_id", self.config.services_id.as_str()),
            ("redirect_uri", redirect_uri),
            ("scope", APPLE_SIGN_IN_SCOPE),
            ("state", state.as_str()),
            ("nonce", nonce.as_str()),
        ];
        let query = params
            .iter()
            .map(|(name, value)| format!("{name}={}", urlencoding::encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        let authorization_url = format!("{}?{query}", self.config.authorization_endpoint);
        Ok(AppleSignInStart {
            state,
            nonce,
            authorization_url,
        })
    }

    /// The client secret that authenticates this Services ID to Apple.
    ///
    /// Apple's token and revocation endpoints take it: an ES256 JWT, as of
    /// `now` (Unix seconds), naming the key in its header, issued by the team
    /// to Apple, about the Services ID. A fresh one is signed for each call.
    ///
    /// # Errors
    ///
    /// Returns an internal error when the key fails to sign.
    pub fn client_secret(&self, now: i64) -> AppResult<String> {
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(self.config.key_id.clone());
        let claims = ClientSecretClaims {
            iss: &self.config.team_id,
            iat: now,
            exp: now.saturating_add(CLIENT_SECRET_TTL_SECS),
            aud: CLIENT_SECRET_AUDIENCE,
            sub: &self.config.services_id,
        };
        jsonwebtoken::encode(&header, &claims, self.config.signing_key())
            .map_err(|e| AppError::internal(format!("Sign in with Apple client secret: {e}")))
    }

    /// Exchange the authorization code Apple returned for the tokens it
    /// issued, authenticating with a fresh client secret
    /// (`client_secret_post`). `redirect_uri` must be the one the sign-in
    /// began with.
    ///
    /// # Errors
    ///
    /// `auth_invalid` when Apple refuses the code (`invalid_grant`: expired,
    /// already used, or not issued to this client); `external_service` when
    /// Apple cannot be reached, refuses this client, or answers without an
    /// ID token. No error carries Apple's response body.
    pub async fn exchange_code(&self, code: &str, redirect_uri: &str) -> AppResult<AppleTokens> {
        let client_secret = self.client_secret(Timestamp::now().epoch_seconds())?;
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", self.config.services_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("redirect_uri", redirect_uri),
        ];
        let response = oauth_client()?
            .post(&self.config.token_endpoint)
            .form(&form)
            .send()
            .await
            .map_err(|e| {
                AppError::external_service(
                    "apple",
                    format!("token endpoint unreachable: {}", describe_request_error(e)),
                )
            })?;
        let status = response.status();
        let answer: Option<TokenEndpointAnswer> = response.json().await.ok();

        if !status.is_success() {
            return Err(token_endpoint_error(
                "apple",
                "Apple",
                status.as_u16(),
                answer.and_then(|a| a.error),
            ));
        }

        let answer = answer.ok_or_else(|| {
            AppError::external_service("apple", "token endpoint answered without a token body")
        })?;
        let id_token = answer.id_token.ok_or_else(|| {
            AppError::external_service("apple", "token endpoint answered without an ID token")
        })?;
        Ok(AppleTokens {
            id_token,
            refresh_token: answer
                .refresh_token
                .filter(|token| !token.is_empty())
                .map(SecretString::from),
        })
    }

    /// Verify the ID token this server received from Apple's token endpoint
    /// for the sign-in that minted `expected_nonce`.
    ///
    /// Checks the RS256 signature under Apple's published keys, the issuer,
    /// the audience (this Services ID), expiry, and that `iss`, `aud`, `exp`
    /// and `sub` are present; then the nonce, and that Apple verified the
    /// email it names. Apple sends `email_verified` and `is_private_email` as
    /// booleans or as strings; both read.
    ///
    /// # Errors
    ///
    /// An authentication error for any token that fails a check, and for an
    /// account that shares no email (an Apple at Work & School account may
    /// not); an internal error when Apple's signing keys cannot be fetched.
    pub async fn verify_id_token(
        &self,
        id_token: &str,
        expected_nonce: &str,
    ) -> AppResult<AppleIdentity> {
        let audience = [self.config.services_id.as_str()];
        let claims: AppleIdTokenClaims = self
            .decode_apple_jwt(
                id_token,
                &audience,
                &["exp", "iss", "aud", "sub"],
                "Apple sign-in",
            )
            .await?;

        let nonce_matches = claims
            .nonce
            .as_deref()
            .is_some_and(|nonce| secrets_equal(nonce.as_bytes(), expected_nonce.as_bytes()));
        if !nonce_matches {
            debug!("Apple ID token nonce is missing or belongs to another sign-in");
            return Err(AppError::auth_invalid("Invalid token"));
        }
        let email = claims
            .email
            .as_deref()
            .map(normalize_email)
            .filter(|email| !email.is_empty())
            .ok_or_else(|| AppError::auth_invalid("The Apple account shares no email address"))?;
        if !claims.email_verified {
            return Err(AppError::auth_invalid(
                "The Apple account's email address is not verified",
            ));
        }

        Ok(AppleIdentity {
            subject: claims.sub,
            email,
            is_private_email: claims.is_private_email,
        })
    }

    /// Decode a JWT Apple signed for one of `audience`.
    ///
    /// RS256 under Apple's published keys, issued by Apple's issuer to one of
    /// `audience`, expiry checked when the token names one, and every claim
    /// in `required` present: the one check the ID token and the
    /// server-to-server notification share. `label` names the token kind in
    /// log lines.
    async fn decode_apple_jwt<C: DeserializeOwned>(
        &self,
        token: &str,
        audience: &[&str],
        required: &[&str],
        label: &str,
    ) -> AppResult<C> {
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(audience);
        validation.set_issuer(&[self.config.issuer.as_str()]);
        validation.set_required_spec_claims(required);
        decode_with_key_set(&self.keys, token, &validation, label).await
    }

    /// Verify a server-to-server notification Apple posted, and read its event.
    ///
    /// The notification is about an account that signed in with this
    /// Services ID. The `payload` is a JWT Apple signs with the keys that
    /// sign its ID tokens, under the same issuer. Its audience is this
    /// Services ID or, when one is configured, the primary App ID the
    /// notifications are configured on (Apple's example names an App ID).
    /// Apple's examples carry no `exp` and no top-level `sub`, so `iss`,
    /// `aud` and `iat` are required and an `exp` is checked when present.
    /// The `events` claim arrives as a JSON object or as a string holding
    /// one; both read.
    ///
    /// # Errors
    ///
    /// An authentication error for a payload that fails a check, names no
    /// issue time, or carries no event with a type and an account id; an
    /// internal error when Apple's signing keys cannot be fetched (the
    /// payload was never judged).
    pub async fn verify_notification(&self, payload: &str) -> AppResult<AppleNotification> {
        let mut audience = vec![self.config.services_id.as_str()];
        if let Some(app_id) = self.config.app_id.as_deref() {
            audience.push(app_id);
        }
        let claims: AppleNotificationClaims = self
            .decode_apple_jwt(payload, &audience, &["iss", "aud"], "Apple notification")
            .await?;
        let issued_at = claims
            .iat
            .and_then(|iat| Timestamp::from_epoch_seconds(iat).ok())
            .ok_or_else(|| {
                debug!("Apple notification names no usable issue time");
                AppError::auth_invalid("Invalid notification")
            })?;
        let events = match claims.events {
            Value::String(text) => serde_json::from_str::<Value>(&text).map_err(|_| {
                debug!("Apple notification events claim is a string that holds no JSON");
                AppError::auth_invalid("Invalid notification")
            })?,
            other => other,
        };
        let events: AppleNotificationEvents = serde_json::from_value(events).map_err(|e| {
            debug!(error = %e, "Apple notification events claim is malformed");
            AppError::auth_invalid("Invalid notification")
        })?;
        if events.sub.is_empty() || events.event_type.is_empty() {
            return Err(AppError::auth_invalid("Invalid notification"));
        }
        Ok(AppleNotification {
            event: AppleAccountEvent::from_type(&events.event_type),
            subject: events.sub,
            email: events
                .email
                .as_deref()
                .map(normalize_email)
                .filter(|email| !email.is_empty()),
            is_private_email: events.is_private_email,
            issued_at,
        })
    }

    /// Revoke `refresh_token` at Apple, ending the authorization the athlete
    /// gave this Services ID. Never fails: the outcome says what Apple
    /// answered, and nothing of the token or Apple's body is in it.
    pub async fn revoke(&self, refresh_token: &SecretString) -> AppleRevocation {
        let Ok(client_secret) = self.client_secret(Timestamp::now().epoch_seconds()) else {
            return AppleRevocation::Refused("client_secret_unsigned".to_owned());
        };
        let Ok(client) = oauth_client() else {
            return AppleRevocation::Unreachable;
        };
        let form = [
            ("client_id", self.config.services_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("token", refresh_token.expose_secret()),
            ("token_type_hint", "refresh_token"),
        ];
        let Ok(response) = client
            .post(&self.config.revocation_endpoint)
            .form(&form)
            .send()
            .await
        else {
            return AppleRevocation::Unreachable;
        };
        let status = response.status();
        if status.is_success() {
            return AppleRevocation::Revoked;
        }
        let code = response
            .json::<ErrorAnswer>()
            .await
            .ok()
            .and_then(|answer| answer.error)
            .filter(|code| is_error_code(code))
            .unwrap_or_else(|| format!("http_{}", status.as_u16()));
        AppleRevocation::Refused(code)
    }
}

/// The display name in the `user` field Apple posts on a first sign-in.
///
/// The field reads `{"name":{"firstName":…,"lastName":…},"email":…}`: the
/// first and last names are joined, control characters removed, at most 100
/// characters. `None` for a field that is malformed or names nobody. The
/// `email` in it is never read: only the ID token's is proven.
#[must_use]
pub fn parse_user_field(raw: &str) -> Option<String> {
    let user: Value = serde_json::from_str(raw).ok()?;
    let name = user.get("name")?;
    let part = |key: &str| name.get(key).and_then(Value::as_str).unwrap_or_default();
    let joined = format!("{} {}", part("firstName"), part("lastName"));
    let cleaned: String = joined
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let capped: String = cleaned.chars().take(MAX_DISPLAY_NAME_CHARS).collect();
    let capped = capped.trim().to_owned();
    (!capped.is_empty()).then_some(capped)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use base64::Engine as _;
    use jsonwebtoken::decode_header;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    fn claims(json: &str) -> AppleIdTokenClaims {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn apple_booleans_read_as_booleans_or_strings_and_anything_else_as_false() {
        assert!(claims(r#"{"sub":"s","email_verified":true}"#).email_verified);
        assert!(claims(r#"{"sub":"s","email_verified":"true"}"#).email_verified);
        assert!(!claims(r#"{"sub":"s","email_verified":"false"}"#).email_verified);
        assert!(!claims(r#"{"sub":"s","email_verified":false}"#).email_verified);
        for malformed in [r#""TRUE""#, "1", "null", "{}", "[]"] {
            let c = claims(&format!(r#"{{"sub":"s","is_private_email":{malformed}}}"#));
            assert!(!c.is_private_email, "{malformed}");
        }
        let absent = claims(r#"{"sub":"s"}"#);
        assert!(!absent.email_verified && !absent.is_private_email);
    }

    #[test]
    fn the_user_field_names_the_athlete_and_nothing_else() {
        assert_eq!(
            parse_user_field(
                r#"{"name":{"firstName":"Jeanne","lastName":"Tremblay"},"email":"x@y.z"}"#
            )
            .as_deref(),
            Some("Jeanne Tremblay")
        );
        assert_eq!(
            parse_user_field(r#"{"name":{"firstName":"Jeanne"}}"#).as_deref(),
            Some("Jeanne")
        );
        assert_eq!(
            parse_user_field(
                "{\"name\":{\"firstName\":\"Je\\u0000an\\nne\",\"lastName\":\" T \"}}"
            )
            .as_deref(),
            Some("Je an ne T")
        );
        let long = "é".repeat(150);
        let named = parse_user_field(&format!(r#"{{"name":{{"firstName":"{long}"}}}}"#)).unwrap();
        assert_eq!(named.chars().count(), 100);
        for nobody in [
            "not json",
            "{}",
            r#"{"email":"someone@example.com"}"#,
            r#"{"name":{"firstName":"  ","lastName":""}}"#,
            r#"{"name":"Jeanne"}"#,
        ] {
            assert_eq!(parse_user_field(nobody), None, "{nobody}");
        }
    }

    #[test]
    fn the_callback_url_sits_under_the_issuer_once() {
        assert_eq!(
            apple_callback_url("https://app.example.test/"),
            "https://app.example.test/oauth2/login/apple/callback"
        );
    }

    /// A fresh P-256 key as the PKCS#8 PEM Apple's `.p8` file holds.
    pub(crate) fn generated_p8() -> String {
        let der =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        let body = STANDARD.encode(der.as_ref());
        let begin = "-----BEGIN PRIVATE KEY-----"; // secret-scan-ok: armour around a key generated per test run
        format!("{begin}\n{body}\n-----END PRIVATE KEY-----\n")
    }

    #[test]
    fn the_client_secret_is_an_es256_jwt_from_the_team_about_the_services_id() {
        let config = AppleSignInConfig::from_values(
            Some("ai.dravr.signin"),
            Some("TEAM123456"),
            Some("KEY1234567"),
            Some(&generated_p8()),
        )
        .unwrap();
        let client = AppleOidcClient::new(config);
        let now = 1_800_000_000;
        let secret = client.client_secret(now).unwrap();
        let header = decode_header(&secret).unwrap();
        assert_eq!(header.alg, Algorithm::ES256);
        assert_eq!(header.kid.as_deref(), Some("KEY1234567"));
        let mut parts = secret.split('.');
        let (_, payload, signature) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
        assert_eq!(claims["iss"], "TEAM123456");
        assert_eq!(claims["sub"], "ai.dravr.signin");
        assert_eq!(claims["aud"], "https://appleid.apple.com");
        assert_eq!(claims["iat"], now);
        let lifetime = claims["exp"].as_i64().unwrap() - now;
        assert!(lifetime > 0 && lifetime <= 15_777_000, "{lifetime}");
        assert_eq!(
            URL_SAFE_NO_PAD.decode(signature).unwrap().len(),
            64,
            "raw R||S, never ASN.1 DER (TN3107)"
        );
    }
}
