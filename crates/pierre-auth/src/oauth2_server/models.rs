// ABOUTME: OAuth 2.0 data models for client registration and token exchange
// ABOUTME: Implements RFC 7591 and OAuth 2.0 request/response structures
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use http::StatusCode;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

use super::authorization_details::GrantDocument;
use super::step_up_echo::StepUpEcho;
use crate::dpop::INVALID_DPOP_PROOF;

/// The error code a throttled OAuth endpoint answers with, alongside HTTP 429.
const TOO_MANY_REQUESTS: &str = "too_many_requests";

/// The `error` of a failure that is the server's own (RFC 6749 §4.1.2.1).
const SERVER_ERROR: &str = "server_error";

/// OAuth 2.0 Client Registration Request (RFC 7591)
#[derive(Debug, Deserialize)]
pub struct ClientRegistrationRequest {
    /// Redirect URIs for authorization code flow
    pub redirect_uris: Vec<String>,
    /// Optional client name for display
    pub client_name: Option<String>,
    /// Optional client URI for information
    pub client_uri: Option<String>,
    /// Grant types the client can use
    pub grant_types: Option<Vec<String>>,
    /// Response types the client can use
    pub response_types: Option<Vec<String>>,
    /// Scopes the client can request
    pub scope: Option<String>,
}

/// The body of `POST /oauth2/register`: the registration request and the
/// client authentication method it asks for.
#[derive(Debug, Deserialize)]
pub struct ClientRegistrationPayload {
    /// The registration proper
    #[serde(flatten)]
    pub request: ClientRegistrationRequest,
    /// How the client authenticates at the token endpoint: `none` (a public
    /// client, held to PKCE), `client_secret_basic` or `client_secret_post`.
    /// RFC 7591 defaults it to `client_secret_basic`.
    #[serde(rename = "token_endpoint_auth_method")]
    pub auth_method: Option<String>,
}

/// Whether a secret holds nothing, as a public client's does.
fn secret_is_empty(secret: &SecretString) -> bool {
    use secrecy::ExposeSecret;
    secret.expose_secret().is_empty()
}

/// OAuth 2.0 Client Registration Response (RFC 7591)
#[derive(Debug, Serialize)]
pub struct ClientRegistrationResponse {
    /// Unique client identifier
    pub client_id: String,
    /// Client secret for authentication; empty, and so left out of the
    /// response, for a public client (`token_endpoint_auth_method` `none`)
    #[serde(
        serialize_with = "pierre_core::secret::serialize_exposed",
        skip_serializing_if = "secret_is_empty"
    )]
    pub client_secret: SecretString,
    /// When the client registration expires (optional)
    pub client_id_issued_at: Option<i64>,
    /// When the client secret expires (optional); absent for a public client
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret_expires_at: Option<i64>,
    /// How the client authenticates at the token endpoint, echoed so a client
    /// that registered without naming one learns the default it was given
    #[serde(rename = "token_endpoint_auth_method")]
    pub auth_method: String,
    /// Redirect URIs registered for this client
    pub redirect_uris: Vec<String>,
    /// Grant types allowed for this client
    pub grant_types: Vec<String>,
    /// Response types allowed for this client
    pub response_types: Vec<String>,
    /// Client name
    pub client_name: Option<String>,
    /// Client URI
    pub client_uri: Option<String>,
    /// Scopes this client can request
    pub scope: Option<String>,
}

/// OAuth 2.0 Authorization Request
#[derive(Deserialize, Serialize, Clone)]
pub struct AuthorizeRequest {
    /// Response type (code, token)
    pub response_type: String,
    /// Client identifier
    pub client_id: String,
    /// Redirect URI for response
    pub redirect_uri: String,
    /// Requested scopes
    pub scope: Option<String>,
    /// State parameter for CSRF protection
    pub state: Option<String>,
    /// PKCE code challenge (RFC 7636)
    pub code_challenge: Option<String>,
    /// PKCE code challenge method (plain or S256)
    pub code_challenge_method: Option<String>,
    /// RFC 8707 resource indicator: the resource server the tokens this
    /// authorization yields are for. `None` mints the platform audience.
    pub resource: Option<String>,
    /// The RFC 9126 `request_uri` the request was pushed under, which every
    /// page of the flow carries in place of the parameters and which is spent
    /// when a code is minted from it; `None` for a request sent in the query.
    /// Defaulted so a request sealed before it existed still opens.
    #[serde(default)]
    pub request_uri: Option<String>,
    /// RFC 9396 `authorization_details`, as the client sent them: a JSON
    /// array the authorization server resolves to a preset grant; `None`
    /// asks for no details. Defaulted so a request sealed before it existed
    /// still opens.
    #[serde(default)]
    pub authorization_details: Option<String>,
    /// RFC 9449 §10 `dpop_jkt`: the thumbprint of the `DPoP` key the code is
    /// bound to, so only a proof by that key redeems it. Set from a proof at
    /// PAR, or sent as a parameter. `None` mints an unbound code. Defaulted so
    /// a request sealed before it existed still opens.
    #[serde(default)]
    pub dpop_jkt: Option<String>,
}

impl fmt::Debug for AuthorizeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizeRequest")
            .field("response_type", &self.response_type)
            .field("client_id", &self.client_id)
            .field("redirect_uri", &self.redirect_uri)
            .field("scope", &self.scope)
            .field("state", &self.state.as_ref().map(|_| "[REDACTED]"))
            .field("code_challenge", &self.code_challenge)
            .field("code_challenge_method", &self.code_challenge_method)
            .field("resource", &self.resource)
            .field(
                "request_uri",
                &self.request_uri.as_ref().map(|_| "[REDACTED]"),
            )
            .field("authorization_details", &self.authorization_details)
            .field("dpop_jkt", &self.dpop_jkt)
            .finish()
    }
}

/// OAuth 2.0 Authorization Response
#[derive(Serialize)]
pub struct AuthorizeResponse {
    /// Authorization code
    pub code: String,
    /// State parameter (if provided in request)
    pub state: Option<String>,
}

impl fmt::Debug for AuthorizeResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizeResponse")
            .field("code", &"[REDACTED]")
            .field("state", &self.state.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// OAuth 2.0 Token Request
#[derive(Deserialize)]
pub struct TokenRequest {
    /// Grant type (`authorization_code`, `client_credentials`, `refresh_token`)
    pub grant_type: String,
    /// Authorization code (for `authorization_code` grant)
    pub code: Option<String>,
    /// Redirect URI (must match registration)
    pub redirect_uri: Option<String>,
    /// Client ID
    pub client_id: String,
    /// Client secret
    pub client_secret: SecretString,
    /// Requested scopes (for `client_credentials` grant)
    pub scope: Option<String>,
    /// Refresh token (for `refresh_token` grant)
    pub refresh_token: Option<SecretString>,
    /// PKCE code verifier (RFC 7636, for `authorization_code` grant)
    pub code_verifier: Option<String>,
    /// RFC 8707 resource indicator: the resource server the access token is
    /// for. Must fall within what the code or refresh token was authorized for.
    pub resource: Option<String>,
}

impl fmt::Debug for TokenRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenRequest")
            .field("grant_type", &self.grant_type)
            .field("code", &self.code.as_ref().map(|_| "[REDACTED]"))
            .field("redirect_uri", &self.redirect_uri)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret)
            .field("scope", &self.scope)
            .field("refresh_token", &self.refresh_token)
            .field(
                "code_verifier",
                &self.code_verifier.as_ref().map(|_| "[REDACTED]"),
            )
            .field("resource", &self.resource)
            .finish()
    }
}

/// OAuth 2.0 Token Response
#[derive(Debug, Serialize)]
pub struct TokenResponse {
    /// Access token (JWT)
    #[serde(serialize_with = "pierre_core::secret::serialize_exposed")]
    pub access_token: SecretString,
    /// Token type (always "Bearer")
    pub token_type: String,
    /// Expires in seconds
    pub expires_in: i64,
    /// Scopes granted
    pub scope: Option<String>,
    /// Refresh token (optional)
    #[serde(serialize_with = "pierre_core::secret::serialize_exposed_option")]
    pub refresh_token: Option<SecretString>,
    /// The details the grant was approved for (RFC 9396 §7); absent for a
    /// plain grant
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorization_details: Option<GrantDocument>,
    /// The live step-up child the token reads beside the grant it names
    /// (owl §7.6); absent when the grant has none
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_up: Option<StepUpEcho>,
}

/// OAuth 2.0 Error Response
#[derive(Debug, Serialize)]
pub struct OAuth2Error {
    /// Error code
    pub error: String,
    /// Human-readable error description
    pub error_description: Option<String>,
    /// URI for error information
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_uri: Option<String>,
    /// Seconds a throttled client should wait, answered as `Retry-After`: the
    /// RFC's body shape has no field for it, so it never reaches the body
    #[serde(skip)]
    pub retry_after: Option<u32>,
}

impl OAuth2Error {
    /// Create a `too_many_requests` error: the refusal of a throttled request,
    /// answered with HTTP 429 — by the per-address rate limiter, and by client
    /// registration once the pending-registration ceiling is reached. The body
    /// keeps the RFC 7591 §3.2.2 shape, `error` plus `error_description`.
    #[must_use]
    pub fn too_many_requests(description: &str) -> Self {
        Self {
            error: TOO_MANY_REQUESTS.to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: None,
            retry_after: None,
        }
    }

    /// Create a `temporarily_unavailable` error (RFC 6749 §4.1.2.1): the
    /// server cannot decide the request right now, and the client may retry.
    #[must_use]
    pub fn temporarily_unavailable(description: &str) -> Self {
        Self {
            error: "temporarily_unavailable".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some(
                "https://datatracker.ietf.org/doc/html/rfc6749#section-4.1.2.1".to_owned(),
            ),
            retry_after: None,
        }
    }

    /// Create a `server_error` (RFC 6749 §4.1.2.1): the server failed to
    /// answer a request it could otherwise have decided. The client may retry;
    /// nothing about its credentials or grant is refused.
    #[must_use]
    pub fn server_error(description: &str) -> Self {
        Self {
            error: SERVER_ERROR.to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some(
                "https://datatracker.ietf.org/doc/html/rfc6749#section-4.1.2.1".to_owned(),
            ),
            retry_after: None,
        }
    }

    /// The HTTP status every `OAuth2` endpoint answers this error with.
    ///
    /// 500 for the server's own failure and 503 when it cannot decide right
    /// now, so a client retries instead of discarding a grant that is still
    /// good; 429 for a throttled request; 400 for every refusal (RFC 6749
    /// §5.2, RFC 7591 §3.2.2).
    #[must_use]
    pub fn http_status(&self) -> StatusCode {
        match self.error.as_str() {
            SERVER_ERROR => StatusCode::INTERNAL_SERVER_ERROR,
            "temporarily_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
            TOO_MANY_REQUESTS => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::BAD_REQUEST,
        }
    }

    /// Create an `invalid_request` error
    #[must_use]
    pub fn invalid_request(description: &str) -> Self {
        Self {
            error: "invalid_request".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some(
                "https://datatracker.ietf.org/doc/html/rfc6749#section-4.1.2.1".to_owned(),
            ),
            retry_after: None,
        }
    }

    /// Create an `invalid_request_uri` error (RFC 9126 §2.2): the
    /// `request_uri` is unknown, expired, already used, or another client's
    #[must_use]
    pub fn invalid_request_uri(description: &str) -> Self {
        Self {
            error: "invalid_request_uri".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some("https://datatracker.ietf.org/doc/html/rfc9126#section-2.2".to_owned()),
            retry_after: None,
        }
    }

    /// Create an `invalid_authorization_details` error (RFC 9396 §5): the
    /// request's `authorization_details` name a type, member or value this
    /// server does not resolve or cannot enforce
    #[must_use]
    pub fn invalid_authorization_details(description: &str) -> Self {
        Self {
            error: "invalid_authorization_details".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some("https://datatracker.ietf.org/doc/html/rfc9396#section-5".to_owned()),
            retry_after: None,
        }
    }

    /// Create an `invalid_client` error
    #[must_use]
    pub fn invalid_client() -> Self {
        Self {
            error: "invalid_client".to_owned(),
            error_description: Some("Client authentication failed".to_owned()),
            error_uri: Some("https://datatracker.ietf.org/doc/html/rfc6749#section-5.2".to_owned()),
            retry_after: None,
        }
    }

    /// Create an `invalid_grant` error
    #[must_use]
    pub fn invalid_grant(description: &str) -> Self {
        Self {
            error: "invalid_grant".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some("https://datatracker.ietf.org/doc/html/rfc6749#section-5.2".to_owned()),
            retry_after: None,
        }
    }

    /// Create an `invalid_dpop_proof` error (RFC 9449 §5): the `DPoP` proof
    /// is missing where the grant is bound to a key, malformed, replayed, or
    /// signed by another key than the grant's. Answered 400.
    #[must_use]
    pub fn invalid_dpop_proof(description: &str) -> Self {
        Self {
            error: INVALID_DPOP_PROOF.to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some("https://datatracker.ietf.org/doc/html/rfc9449#section-5".to_owned()),
            retry_after: None,
        }
    }

    /// Create an `unsupported_grant_type` error
    #[must_use]
    pub fn unsupported_grant_type() -> Self {
        Self {
            error: "unsupported_grant_type".to_owned(),
            error_description: Some("Grant type not supported".to_owned()),
            error_uri: Some("https://datatracker.ietf.org/doc/html/rfc6749#section-5.2".to_owned()),
            retry_after: None,
        }
    }

    /// Create an `unauthorized_client` error (RFC 6749 Section 4.1.2.1)
    /// Used when a client attempts to use a `grant_type` or `response_type` it was not registered for
    #[must_use]
    pub fn unauthorized_client(description: &str) -> Self {
        Self {
            error: "unauthorized_client".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some(
                "https://datatracker.ietf.org/doc/html/rfc6749#section-4.1.2.1".to_owned(),
            ),
            retry_after: None,
        }
    }

    /// Create an `invalid_client_metadata` error (RFC 7591 Section 3.2.2)
    /// Used when a registration request carries a metadata value the server refuses
    #[must_use]
    pub fn invalid_client_metadata(description: &str) -> Self {
        Self {
            error: "invalid_client_metadata".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some(
                "https://datatracker.ietf.org/doc/html/rfc7591#section-3.2.2".to_owned(),
            ),
            retry_after: None,
        }
    }

    /// Create an `invalid_scope` error (RFC 6749 Section 4.1.2.1)
    /// Used when a client requests scopes beyond what it was registered for
    #[must_use]
    pub fn invalid_scope(description: &str) -> Self {
        Self {
            error: "invalid_scope".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some(
                "https://datatracker.ietf.org/doc/html/rfc6749#section-4.1.2.1".to_owned(),
            ),
            retry_after: None,
        }
    }

    /// Create an `invalid_target` error (RFC 8707 Section 2)
    /// Used when a `resource` parameter names no resource server this
    /// authorization server mints tokens for, or one the grant does not cover
    #[must_use]
    pub fn invalid_target(description: &str) -> Self {
        Self {
            error: "invalid_target".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some("https://datatracker.ietf.org/doc/html/rfc8707#section-2".to_owned()),
            retry_after: None,
        }
    }

    /// Create an `access_denied` error (RFC 6749 Section 4.1.2.1)
    /// Used when the resource owner refuses the authorization on the consent screen
    #[must_use]
    pub fn access_denied(description: &str) -> Self {
        Self {
            error: "access_denied".to_owned(),
            error_description: Some(description.to_owned()),
            error_uri: Some(
                "https://datatracker.ietf.org/doc/html/rfc6749#section-4.1.2.1".to_owned(),
            ),
            retry_after: None,
        }
    }
}

/// A refused authorization request, split by where RFC 6749 Section 4.1.2.1
/// lets its error go.
#[derive(Debug)]
pub enum AuthorizeRejection {
    /// The `client_id` is unknown or the `redirect_uri` is not registered for
    /// it, so nothing vouches for the `redirect_uri`: the error is shown to the
    /// user and never redirected there.
    ShownToUser(OAuth2Error),
    /// The client and its `redirect_uri` are verified: the error goes back to
    /// the client by redirecting there, with the request's `state`.
    RedirectedToClient(OAuth2Error),
}

impl AuthorizeRejection {
    /// The error, however it is delivered.
    #[must_use]
    pub fn into_error(self) -> OAuth2Error {
        match self {
            Self::ShownToUser(error) | Self::RedirectedToClient(error) => error,
        }
    }
}

// Database persistence types re-exported from pierre-core for unified type identity
pub use pierre_core::models::{OAuth2AuthCode, OAuth2Client, OAuth2RefreshToken, OAuth2State};

/// OAuth 2.0 Access Token
#[derive(Debug, Clone)]
pub struct OAuth2AccessToken {
    /// The access token value
    pub token: SecretString,
    /// Client ID that owns this token
    pub client_id: String,
    /// User ID if user-authorized (None for `client_credentials` grant)
    pub user_id: Option<Uuid>,
    /// Space-separated list of granted scopes
    pub scope: Option<String>,
    /// When this token expires
    pub expires_at: Timestamp,
    /// When this token was created
    pub created_at: Timestamp,
}

/// Validate and Refresh Request
#[derive(Debug, Deserialize)]
pub struct ValidateRefreshRequest {
    /// Optional refresh token to use if access token is expired but refreshable
    pub refresh_token: Option<SecretString>,
}

/// Validation status for token
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ValidationStatus {
    /// Token is valid and can be used
    Valid,
    /// Token was refreshed, use new tokens
    Refreshed,
    /// Token is invalid, requires full re-authentication
    Invalid,
    /// Nothing was decided about the token: its user's window is full, or could
    /// not be counted, or its account's legal acceptance could not be read.
    /// The tokens are still good, so the client keeps them and retries.
    #[serde(rename = "retry_later")]
    RetryLater,
}

/// Validate and Refresh Response
#[derive(Debug, Serialize)]
pub struct ValidateRefreshResponse {
    /// Validation status
    pub status: ValidationStatus,

    /// Seconds until expiration (only for Valid status)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<i64>,

    /// New access token (only for Refreshed status)
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(serialize_with = "pierre_core::secret::serialize_exposed_option")]
    pub access_token: Option<SecretString>,

    /// New refresh token (only for Refreshed status)
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(serialize_with = "pierre_core::secret::serialize_exposed_option")]
    pub refresh_token: Option<SecretString>,

    /// Token type (only for Refreshed status)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,

    /// Reason for invalidity (only for Invalid status)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,

    /// Whether full re-authentication is required (only for Invalid status)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_full_reauth: Option<bool>,

    /// Seconds to wait before retrying (only for `RetryLater` status)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u32>,
}
