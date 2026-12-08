// ABOUTME: Centralized error handling and error types for Pierre API
// ABOUTME: Defines all error variants used across MCP, A2A, and REST protocols
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Unified Error Handling System
//!
//! This module provides a centralized error handling system for the Pierre MCP Server.
//! It defines standard error types, error codes, and HTTP response formatting to ensure
//! consistent error handling across all modules and APIs.

/// Database operation errors with structured context
pub mod database;
/// Messaging gateway errors for multi-channel chat
pub mod messaging;
/// Protocol operation errors for MCP and A2A
pub mod protocol;
/// Fitness provider errors with retry and rate limit handling
pub mod provider;
/// Tool-specific errors for the pluggable tools architecture
pub mod tool;

use std::array::TryFromSliceError;
#[cfg(feature = "database-errors")]
use std::error::Error;
use std::fmt::{self, Display};
use std::io;
use std::num::TryFromIntError;

use serde::de::Error as SerdeDeError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Error as JsonError, Map, Value};
use thiserror::Error as ThisError;
use tracing::warn;
use uuid::Error as UuidError;

use crate::models::{LegalRequirement, LEGAL_ACCEPTANCE_ACTION};

#[cfg(feature = "http-response")]
use axum::response::{IntoResponse, Response};
use dravr_arpenteur::ArpenteurError;
use dravr_tronc::dates::{DateError, Timestamp};
#[cfg(feature = "http-response")]
use http::{header::RETRY_AFTER, HeaderValue};
#[cfg(feature = "crypto-errors")]
use ring::error::Unspecified as RingUnspecified;

use crate::constants::http_status::{
    BAD_GATEWAY, BAD_REQUEST, CONFLICT, FORBIDDEN, INTERNAL_SERVER_ERROR, NOT_FOUND,
    SERVICE_UNAVAILABLE, TOO_MANY_REQUESTS, UNAUTHORIZED,
};

use database::DatabaseError;
use protocol::ProtocolError;
use provider::ProviderError;
use tool::ToolError;

/// Key under which a refusal's retry window, in whole seconds, travels in
/// [`AppError::details`].
///
/// It is the field clients read the wait from, and the value
/// `impl IntoResponse for AppError` renders as the `Retry-After` header, so the
/// header and the body always carry the same number.
pub const RETRY_AFTER_SECS_DETAIL: &str = "retry_after_secs";

/// Standard error codes used throughout the application
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    // Authentication & Authorization
    /// Authentication is required but not provided
    AuthRequired,
    /// Authentication credentials are invalid
    AuthInvalid,
    /// Authentication token has expired
    AuthExpired,
    /// Authentication format is malformed
    AuthMalformed,
    /// A connected fitness provider's session expired or was never established;
    /// `details` carries `provider` and `hosted_login_url` so callers can hand
    /// the user a one-time link to complete the (re)auth flow without a generic
    /// refusal. Distinct from `AuthExpired`, which is about the Pierre session.
    ProviderAuthRequired,
    /// User has not connected any fitness provider yet. Distinct from
    /// `ProviderAuthRequired` (which is "a specific provider's session lapsed");
    /// this means zero rows in `provider_connections` for the user. Used by the
    /// onboarding gate on chat/agent/MCP-tool entry points so the LLM never sees
    /// empty provider data and hallucinates.
    NoProviderConnected,
    /// User lacks permission for the requested operation
    PermissionDenied,
    /// User account is pending admin approval
    AccountPending,
    /// User account has been suspended
    AccountSuspended,
    /// The account has no acceptance of the Terms of Service and the Privacy
    /// Policy in force (carnet#1081); `details` carries `action`
    /// ([`crate::models::LEGAL_ACCEPTANCE_ACTION`]), `required` and
    /// `accept_url`. The credential authenticated, so it is a 403 that keeps
    /// the session. Frozen on the wire as `"LegalAcceptanceRequired"`.
    LegalAcceptanceRequired,

    // Rate Limiting
    /// Rate limit has been exceeded
    RateLimitExceeded,
    /// Usage quota has been exceeded
    QuotaExceeded,

    // Validation
    /// Input validation failed
    InvalidInput,
    /// Required field is missing from request
    MissingRequiredField,
    /// Data format is invalid
    InvalidFormat,
    /// Value is outside acceptable range
    ValueOutOfRange,

    // Resource Management
    /// Requested resource was not found
    ResourceNotFound,
    /// Resource already exists (conflict)
    ResourceAlreadyExists,
    /// Resource is locked and cannot be modified
    ResourceLocked,
    /// Resource is temporarily unavailable
    ResourceUnavailable,
    /// The data exists, but the terms of the service it came from keep it off
    /// the transport this call was served over (carnet#724). Never an auth
    /// failure: the connection is healthy and nothing should reconnect.
    UnavailableOverTransport,

    // External Services
    /// External service returned an error
    ExternalServiceError,
    /// External service is unavailable
    ExternalServiceUnavailable,
    /// Authentication with external service failed
    ExternalAuthFailed,
    /// External service rate limited our request
    ExternalRateLimited,

    // Configuration
    /// Configuration error occurred
    ConfigError,
    /// Required configuration is missing
    ConfigMissing,
    /// Configuration value is invalid
    ConfigInvalid,

    // Internal Errors
    /// Internal server error
    InternalError,
    /// Database operation failed
    DatabaseError,
    /// Storage operation failed
    StorageError,
    /// Serialization/deserialization failed
    SerializationError,
}

impl ErrorCode {
    /// Get the `HTTP` status code for this error
    #[must_use]
    pub const fn http_status(self) -> u16 {
        match self {
            // 400 Bad Request
            Self::InvalidInput
            | Self::MissingRequiredField
            | Self::InvalidFormat
            | Self::ValueOutOfRange => BAD_REQUEST,

            // 401 Unauthorized - Authentication issues (missing or invalid credentials)
            Self::AuthRequired | Self::AuthInvalid => UNAUTHORIZED,

            // 403 Forbidden - Authorization issues (expired/malformed tokens, permission denied, account status)
            Self::AuthExpired
            | Self::AuthMalformed
            | Self::PermissionDenied
            | Self::AccountPending
            | Self::AccountSuspended
            | Self::LegalAcceptanceRequired
            | Self::ProviderAuthRequired
            | Self::NoProviderConnected
            | Self::UnavailableOverTransport => FORBIDDEN,

            // 404 Not Found
            Self::ResourceNotFound => NOT_FOUND,

            // 409 Conflict
            Self::ResourceAlreadyExists | Self::ResourceLocked => CONFLICT,

            // 429 Too Many Requests
            Self::RateLimitExceeded | Self::QuotaExceeded => TOO_MANY_REQUESTS,

            // 502 Bad Gateway
            Self::ExternalServiceError | Self::ExternalServiceUnavailable => BAD_GATEWAY,

            // 503 Service Unavailable
            Self::ResourceUnavailable | Self::ExternalAuthFailed | Self::ExternalRateLimited => {
                SERVICE_UNAVAILABLE
            }

            // 500 Internal Server Error
            Self::InternalError
            | Self::DatabaseError
            | Self::StorageError
            | Self::SerializationError
            | Self::ConfigError
            | Self::ConfigMissing
            | Self::ConfigInvalid => INTERNAL_SERVER_ERROR,
        }
    }

    /// Get a user-friendly description of this error
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::AuthRequired => "Authentication is required to access this resource",
            Self::AuthInvalid => "The provided authentication credentials are invalid",
            Self::AuthExpired => "The authentication token has expired",
            Self::AuthMalformed => "The authentication token is malformed or corrupted",
            Self::ProviderAuthRequired => {
                "A connected fitness provider needs to be (re)authenticated"
            }
            Self::NoProviderConnected => {
                "Connect a fitness provider or upload an activity to use this"
            }
            Self::PermissionDenied => "You do not have permission to perform this action",
            Self::RateLimitExceeded => "Rate limit exceeded. Please slow down your requests",
            Self::QuotaExceeded => "Usage quota exceeded for your current plan",
            Self::InvalidInput => "The provided input is invalid",
            Self::MissingRequiredField => "A required field is missing from the request",
            Self::InvalidFormat => "The data format is invalid",
            Self::ValueOutOfRange => "The provided value is outside the acceptable range",
            Self::ResourceNotFound => "The requested resource was not found",
            Self::ResourceAlreadyExists => "A resource with this identifier already exists",
            Self::ResourceLocked => "The resource is currently locked and cannot be modified",
            Self::ResourceUnavailable => "The resource is temporarily unavailable",
            Self::UnavailableOverTransport => "This data is not available over this interface",
            Self::ExternalServiceError => "An external service encountered an error",
            Self::ExternalServiceUnavailable => "An external service is currently unavailable",
            Self::ExternalAuthFailed => "Authentication with external service failed",
            Self::ExternalRateLimited => "External service rate limit exceeded",
            Self::AccountPending => "Account is pending admin approval",
            Self::AccountSuspended => "Account has been suspended",
            Self::LegalAcceptanceRequired => {
                "Accept the current Terms of Service and Privacy Policy to continue"
            }
            Self::ConfigError => "Configuration error encountered",
            Self::ConfigMissing => "Required configuration is missing",
            Self::ConfigInvalid => "Configuration is invalid",
            Self::InternalError => "An internal server error occurred",
            Self::DatabaseError => "Database operation failed",
            Self::StorageError => "Storage operation failed",
            Self::SerializationError => "Data serialization/deserialization failed",
        }
    }
}

// Simple serialization - just use the debug representation
impl Serialize for ErrorCode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&format!("{self:?}"))
    }
}

impl<'de> Deserialize<'de> for ErrorCode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        match s.as_str() {
            "AuthRequired" => Ok(Self::AuthRequired),
            "AuthInvalid" => Ok(Self::AuthInvalid),
            "AuthExpired" => Ok(Self::AuthExpired),
            "AuthMalformed" => Ok(Self::AuthMalformed),
            "ProviderAuthRequired" => Ok(Self::ProviderAuthRequired),
            "NoProviderConnected" => Ok(Self::NoProviderConnected),
            "PermissionDenied" => Ok(Self::PermissionDenied),
            "AccountPending" => Ok(Self::AccountPending),
            "AccountSuspended" => Ok(Self::AccountSuspended),
            "LegalAcceptanceRequired" => Ok(Self::LegalAcceptanceRequired),
            "RateLimitExceeded" => Ok(Self::RateLimitExceeded),
            "QuotaExceeded" => Ok(Self::QuotaExceeded),
            "InvalidInput" => Ok(Self::InvalidInput),
            "MissingRequiredField" => Ok(Self::MissingRequiredField),
            "InvalidFormat" => Ok(Self::InvalidFormat),
            "ValueOutOfRange" => Ok(Self::ValueOutOfRange),
            "ResourceNotFound" => Ok(Self::ResourceNotFound),
            "ResourceAlreadyExists" => Ok(Self::ResourceAlreadyExists),
            "ResourceLocked" => Ok(Self::ResourceLocked),
            "ResourceUnavailable" => Ok(Self::ResourceUnavailable),
            "UnavailableOverTransport" => Ok(Self::UnavailableOverTransport),
            "ExternalServiceError" => Ok(Self::ExternalServiceError),
            "ExternalServiceUnavailable" => Ok(Self::ExternalServiceUnavailable),
            "ExternalAuthFailed" => Ok(Self::ExternalAuthFailed),
            "ExternalRateLimited" => Ok(Self::ExternalRateLimited),
            "ConfigError" => Ok(Self::ConfigError),
            "ConfigMissing" => Ok(Self::ConfigMissing),
            "ConfigInvalid" => Ok(Self::ConfigInvalid),
            "InternalError" => Ok(Self::InternalError),
            "DatabaseError" => Ok(Self::DatabaseError),
            "StorageError" => Ok(Self::StorageError),
            "SerializationError" => Ok(Self::SerializationError),
            _ => Err(SerdeDeError::unknown_variant(&s, &[])),
        }
    }
}

/// Simplified error type for the application
#[derive(Debug, Clone, ThisError)]
pub struct AppError {
    /// Error code
    pub code: ErrorCode,
    /// Human-readable error message
    pub message: String,
    /// Optional request `ID` for tracing
    pub request_id: Option<String>,
    /// Optional structured details for client consumption (e.g., quota limit info).
    /// Boxed to keep `AppError` within clippy's `result_large_err` threshold.
    pub details: Option<Box<Value>>,
}

impl AppError {
    /// Create a new `AppError` with the given code and message
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            request_id: None,
            details: None,
        }
    }

    /// Add a request `ID` to the error
    #[must_use]
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    /// Get the `HTTP` status code for this error
    #[must_use]
    pub const fn http_status(&self) -> u16 {
        self.code.http_status()
    }

    /// Whether this error is the server's own failure rather than the caller's.
    ///
    /// Every 5xx code: a database, storage, configuration or internal fault, or
    /// an upstream service that failed. Anything else (a refused credential, a
    /// missing resource, invalid input, a spent budget) is the caller's and can
    /// be sent by anyone, so it must never log at ERROR, the level that pages
    /// the admins.
    #[must_use]
    pub const fn is_server_fault(&self) -> bool {
        self.http_status() >= INTERNAL_SERVER_ERROR
    }

    /// Get sanitized message safe for client exposure
    /// Internal error details are replaced with generic messages
    #[must_use]
    pub fn sanitized_message(&self) -> String {
        match self.code {
            // Validation and rate limit errors: messages are safe to expose
            // Rate limit messages help users understand wait times
            // Refusals: the handler's message is written for the person who was
            // refused and is the only thing that names WHAT was refused — the
            // code description says "you do not have permission" and nothing
            // more, which leaves them with no next action. Every
            // `PermissionDenied` message in the tree is reviewed against
            // scripts/ci/permission-denied-messages.txt, which
            // scripts/ci/check-permission-denied-messages.sh holds to the source.
            ErrorCode::InvalidInput
            | ErrorCode::MissingRequiredField
            | ErrorCode::InvalidFormat
            | ErrorCode::ValueOutOfRange
            | ErrorCode::RateLimitExceeded
            | ErrorCode::QuotaExceeded
            | ErrorCode::ExternalRateLimited
            | ErrorCode::NoProviderConnected
            | ErrorCode::LegalAcceptanceRequired
            | ErrorCode::PermissionDenied => self.message.clone(),
            // JWT validation errors: expose details to help with troubleshooting
            // (key mismatches, expiry, etc. don't contain sensitive data)
            ErrorCode::AuthInvalid if self.message.contains("JWT") => self.message.clone(),
            // All other errors: use generic description (auth, database, internal)
            _ => self.code.description().to_owned(),
        }
    }

    /// The message a tool reply carries: [`Self::sanitized_message`], plus a
    /// missing resource's message and a provider's failure. A tool's caller is
    /// the athlete's agent acting on what it asked for: "there is no saved plan
    /// to push" and "intervals.icu answered 503" tell it what to say and do
    /// next where "resource not found" and "an external service encountered an
    /// error" do not. Those messages are written here about the athlete's own
    /// request or their provider, never the server's internals; database,
    /// storage, configuration and internal failures stay sanitized. The HTTP
    /// routes keep the narrower rule, since there a not-found message can
    /// confirm what exists to someone who should not know.
    #[must_use]
    pub fn tool_message(&self) -> String {
        match self.code {
            ErrorCode::ResourceNotFound
            | ErrorCode::ExternalServiceError
            | ErrorCode::ExternalServiceUnavailable
            | ErrorCode::ExternalAuthFailed => self.message.clone(),
            _ => self.sanitized_message(),
        }
    }

    /// Get full error details for internal logging
    /// NEVER send this to clients - contains sensitive information
    #[must_use]
    pub fn internal_details(&self) -> String {
        format!("{:?}: {}", self.code, self.message)
    }
}

impl Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.description(), self.message)
    }
}

/// Convert `AppError` to Axum `Response` for `HTTP` responses
#[cfg(feature = "http-response")]
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        use axum::http::StatusCode;
        use axum::Json;

        let status = StatusCode::from_u16(self.code.http_status())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        // Read before `ErrorResponse::from` consumes the error. Only a refusal
        // that waiting lifts carries the header: a 429 or a 503.
        let retry_after = self.retry_after_secs().filter(|_| {
            status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE
        });

        let mut response = (status, Json(ErrorResponse::from(self))).into_response();
        if let Some(secs) = retry_after {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(secs));
        }
        response
    }
}

/// Result type alias for convenience
pub type AppResult<T> = Result<T, AppError>;

/// Simplified `HTTP` error response format
#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    /// Error code identifying the type of error
    pub code: ErrorCode,
    /// Human-readable error message (sanitized for client)
    pub message: String,
    /// Optional request ID for error tracking
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Structured error details for programmatic consumption (e.g., quota info)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// RFC3339 timestamp when the error occurred
    pub timestamp: String,
}

impl From<AppError> for ErrorResponse {
    fn from(error: AppError) -> Self {
        // Log full details internally before sanitizing
        warn!("API error: {}", error.internal_details());

        Self {
            code: error.code,
            message: error.sanitized_message(), // Use sanitized message for client
            request_id: error.request_id,
            details: error.details.map(|d| *d),
            timestamp: Timestamp::now().to_rfc3339(),
        }
    }
}

/// Convenience functions for creating common errors
impl AppError {
    /// Authentication required
    #[must_use]
    pub fn auth_required() -> Self {
        Self::new(ErrorCode::AuthRequired, "Authentication required")
    }

    /// Invalid authentication
    #[must_use]
    pub fn auth_invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::AuthInvalid, message)
    }

    /// Authentication expired
    #[must_use]
    pub fn auth_expired() -> Self {
        Self::new(ErrorCode::AuthExpired, "Authentication token has expired")
    }

    /// A connected fitness provider's session expired or was never established.
    /// Carries the provider name in `details` so the chat pipeline can mint a
    /// hosted-login URL (which needs channel/chat-thread context the provider
    /// layer doesn't hold) and short-circuit a reply with the actionable link
    /// instead of letting the LLM rephrase a generic refusal.
    ///
    /// The message names no provider: the slug is a backend key
    /// (`sciotte_garmin`) the athlete never chose and must never read, and
    /// this crate cannot map it to the name they know. A reader that names
    /// the provider maps `details.provider` itself.
    #[must_use]
    pub fn provider_auth_required(provider: impl Into<String>) -> Self {
        let provider_str = provider.into();
        let mut err = Self::new(
            ErrorCode::ProviderAuthRequired,
            "A connected provider needs to be reconnected",
        );
        err.details = Some(Box::new(serde_json::json!({
            "provider": provider_str,
        })));
        err
    }

    /// If this is a `ProviderAuthRequired` error, returns the provider slug
    /// extracted from `details`. Returns `None` for any other error code or
    /// malformed payload.
    #[must_use]
    pub fn provider_auth_required_provider(&self) -> Option<String> {
        if !matches!(self.code, ErrorCode::ProviderAuthRequired) {
            return None;
        }
        self.details
            .as_ref()?
            .get("provider")?
            .as_str()
            .map(ToOwned::to_owned)
    }

    /// User has not connected any fitness provider yet. Frontends should redirect
    /// to the onboarding flow rather than render a generic error.
    /// `details.action = "connect_provider"` lets web/mobile clients react without
    /// string-matching the message.
    #[must_use]
    pub fn no_provider_connected() -> Self {
        let mut err = Self::new(
            ErrorCode::NoProviderConnected,
            "Connect a fitness provider or upload an activity to use this",
        );
        err.details = Some(Box::new(serde_json::json!({
            "action": "connect_provider",
        })));
        err
    }

    /// Rate limit exceeded — a request-pacing breach, as opposed to a consumed
    /// budget ([`Self::quota_exceeded`]). Carries the same details shape so
    /// both render as one 429 wire format with a usable retry window.
    ///
    /// The wait is floored at one second, in the message as in `details`.
    #[must_use]
    pub fn rate_limit_exceeded(current: i64, limit: i64, retry_after_secs: u64) -> Self {
        let retry_after_secs = retry_after_secs.max(1);
        let mut err = Self::new(
            ErrorCode::RateLimitExceeded,
            format!(
                "Rate limit exceeded: {current}/{limit} requests, retry after {retry_after_secs}s"
            ),
        );
        err.details = Some(Box::new(serde_json::json!({
            "limit_type": "requests",
            "current": current,
            "limit": limit,
        })));
        err.with_retry_after(retry_after_secs)
    }

    /// Attach the wait, in seconds, after which the same request can succeed.
    ///
    /// Merged into `details` under [`RETRY_AFTER_SECS_DETAIL`] and floored at
    /// one second, so a refusal still in force never reads as "retry now".
    /// The producer attaches it once; `impl IntoResponse for AppError` renders
    /// the same value as `Retry-After` on a 429 or a 503, and anything that
    /// forwards `details` forwards the same number with them.
    #[must_use]
    pub fn with_retry_after(mut self, secs: u64) -> Self {
        let mut details = match self.details.take().map(|details| *details) {
            Some(Value::Object(details)) => details,
            _ => Map::new(),
        };
        details.insert(RETRY_AFTER_SECS_DETAIL.to_owned(), Value::from(secs.max(1)));
        self.details = Some(Box::new(Value::Object(details)));
        self
    }

    /// The wait [`Self::with_retry_after`] attached, if any.
    #[must_use]
    pub fn retry_after_secs(&self) -> Option<u64> {
        self.details
            .as_ref()?
            .get(RETRY_AFTER_SECS_DETAIL)?
            .as_u64()
    }

    /// The error an authentication failure surfaces as at a route boundary.
    ///
    /// A spent request budget ([`ErrorCode::RateLimitExceeded`]) is returned
    /// unchanged, keeping its 429 and its retry window: "slow down" and "bad
    /// credentials" demand opposite client reactions, and a 401 signs a web
    /// or mobile client out. A server-side failure raised while
    /// authenticating (any 5xx, such as a database error reading the user or
    /// the usage counter) is returned unchanged for the same reason: it says
    /// nothing about the credential. An account the status gate refused
    /// ([`ErrorCode::AccountPending`], [`ErrorCode::AccountSuspended`]), or
    /// one with no legal acceptance in force
    /// ([`ErrorCode::LegalAcceptanceRequired`]), keeps its 403 and its code:
    /// the credential authenticated and the account is not admitted, so a
    /// client shows that state instead of signing the athlete out.
    /// Everything else is a refused credential and becomes
    /// [`ErrorCode::AuthInvalid`], prefixed with `context`.
    #[must_use]
    pub fn into_auth_refusal(self, context: &str) -> Self {
        if matches!(
            self.code,
            ErrorCode::RateLimitExceeded
                | ErrorCode::AccountPending
                | ErrorCode::AccountSuspended
                | ErrorCode::LegalAcceptanceRequired
        ) || self.is_server_fault()
        {
            self
        } else {
            Self::auth_invalid(format!("{context}: {self}"))
        }
    }

    /// Resource not found
    #[must_use]
    pub fn not_found(resource: impl Into<String>) -> Self {
        let resource_str = resource.into();
        Self::new(
            ErrorCode::ResourceNotFound,
            format!("{resource_str} not found"),
        )
    }

    /// Invalid input
    #[must_use]
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidInput, message)
    }

    /// Internal server error
    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InternalError, message)
    }

    /// Database error
    #[must_use]
    pub fn database(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::DatabaseError, message)
    }

    /// Resource temporarily unavailable (e.g. a backpressure limiter shed the
    /// request because the concurrency budget is saturated). The `message` is
    /// for internal logging only; clients see the generic sanitized text.
    #[must_use]
    pub fn resource_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ResourceUnavailable, message)
    }

    /// Data the terms of its service keep off the transport this call was
    /// served over.
    #[must_use]
    pub fn unavailable_over_transport(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::UnavailableOverTransport, message)
    }

    /// Account pending admin approval
    #[must_use]
    pub fn account_pending(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::AccountPending, message)
    }

    /// Account suspended
    #[must_use]
    pub fn account_suspended(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::AccountSuspended, message)
    }

    /// An account with no acceptance of `required` in force, refused until it
    /// accepts at `accept_url` (carnet#1081). `details` carries `action`
    /// ([`crate::models::LEGAL_ACCEPTANCE_ACTION`]), `required` and
    /// `accept_url`, the shape the clients match on.
    #[must_use]
    pub fn legal_acceptance_required(required: LegalRequirement, accept_url: &str) -> Self {
        let mut refusal = Self::new(
            ErrorCode::LegalAcceptanceRequired,
            format!(
                "Accept Dravr's current Terms of Service and Privacy Policy at {accept_url} to continue"
            ),
        );
        refusal.details = Some(Box::new(json!({
            "action": LEGAL_ACCEPTANCE_ACTION,
            "required": required,
            "accept_url": accept_url,
        })));
        refusal
    }

    /// Configuration error
    #[must_use]
    pub fn config(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ConfigError, message)
    }

    /// Encryption key mismatch error with actionable guidance
    ///
    /// This error occurs when the Master Encryption Key (MEK) doesn't match
    /// the key that was used to encrypt the Database Encryption Key (DEK).
    #[must_use]
    pub fn encryption_key_mismatch(database_url: &str) -> Self {
        Self::new(
            ErrorCode::ConfigError,
            format!(
                "Encryption key mismatch\n\n\
                 The PIERRE_MASTER_ENCRYPTION_KEY does not match the key used to encrypt\n\
                 this database. This happens when:\n\
                 \x20\x20- The encryption key was regenerated or changed\n\
                 \x20\x20- The database was copied from another environment\n\
                 \x20\x20- The environment variables weren't loaded properly (check direnv)\n\n\
                 To fix:\n\
                 \x20\x201. Use the original PIERRE_MASTER_ENCRYPTION_KEY that created this database, OR\n\
                 \x20\x202. Delete the database file and restart (this loses all existing data):\n\
                 \x20\x20   rm {database_url}\n\n\
                 Database location: {database_url}",
                database_url = database_url.trim_start_matches("sqlite:")
            ),
        )
    }

    /// External service error
    #[must_use]
    pub fn external_service(service: impl Into<String>, message: impl Into<String>) -> Self {
        let service_str = service.into();
        let message_str = message.into();
        Self::new(
            ErrorCode::ExternalServiceError,
            format!("{service_str}: {message_str}"),
        )
    }

    /// Usage quota exceeded with limit details for 429 response.
    /// Includes structured `details` with `limit_type`, `current`, `limit`, and `resets_at`
    /// so frontends can parse quota information without string manipulation.
    ///
    /// A time-windowed quota names the instant its window resets as an RFC 3339
    /// `resets_at`; the seconds until then are attached once, here, as the
    /// retry window. A fixed cap (`max_active_conversations`,
    /// `max_coaches_per_user`) passes an empty `resets_at`, since waiting does
    /// not lift it, and carries no retry window. `resets_at` itself is kept
    /// byte for byte: it is the counter window's identity.
    #[must_use]
    pub fn quota_exceeded(limit_type: &str, current: i64, limit: i64, resets_at: &str) -> Self {
        let mut err = Self::new(
            ErrorCode::QuotaExceeded,
            format!("{limit_type} quota exceeded: {current}/{limit}, resets at {resets_at}"),
        );
        err.details = Some(Box::new(serde_json::json!({
            "limit_type": limit_type,
            "current": current,
            "limit": limit,
            "resets_at": resets_at,
        })));
        if resets_at.is_empty() {
            return err;
        }
        match Timestamp::parse_from_rfc3339(resets_at) {
            Ok(reset) => {
                let wait = (reset - Timestamp::now()).num_seconds();
                err.with_retry_after(u64::try_from(wait).unwrap_or(0))
            }
            Err(e) => {
                warn!(
                    limit_type,
                    resets_at,
                    error = %e,
                    "Quota reset instant is not RFC 3339; the refusal carries no retry window"
                );
                err
            }
        }
    }

    /// Resource already exists (conflict)
    #[must_use]
    pub fn already_exists(resource: impl Into<String>) -> Self {
        let resource_str = resource.into();
        Self::new(
            ErrorCode::ResourceAlreadyExists,
            format!("{resource_str} already exists"),
        )
    }
}

// ============================================================================
// Standard Library Error Conversions
// ============================================================================

/// Conversion from `std::io::Error` to `AppError`
impl From<io::Error> for AppError {
    fn from(error: io::Error) -> Self {
        Self::new(ErrorCode::InternalError, format!("IO error: {error}"))
    }
}

/// Conversion from `serde_json::Error` to `AppError`
impl From<JsonError> for AppError {
    fn from(error: JsonError) -> Self {
        Self::new(ErrorCode::InvalidInput, format!("JSON error: {error}"))
    }
}

/// Conversion from `sqlx::Error` to `AppError`
#[cfg(feature = "database-errors")]
impl From<sqlx::Error> for AppError {
    fn from(error: sqlx::Error) -> Self {
        Self::database(format!("Database operation failed: {error}"))
    }
}

/// Conversion from `DatabaseError` to `AppError`
impl From<DatabaseError> for AppError {
    fn from(error: DatabaseError) -> Self {
        match &error {
            DatabaseError::NotFound {
                entity_type,
                entity_id,
            } => Self::not_found(format!("{entity_type} {entity_id}")),
            _ => Self::database(format!("Database error: {error}")),
        }
    }
}

/// Conversion from `uuid::Error` to `AppError`
impl From<UuidError> for AppError {
    fn from(error: UuidError) -> Self {
        Self::new(ErrorCode::InvalidInput, format!("UUID error: {error}"))
    }
}

/// Conversion from `DateError` to `AppError`
impl From<DateError> for AppError {
    fn from(error: DateError) -> Self {
        Self::new(
            ErrorCode::InvalidInput,
            format!("Date parse error: {error}"),
        )
    }
}

/// Conversion from `TryFromIntError` to `AppError`
impl From<TryFromIntError> for AppError {
    fn from(error: TryFromIntError) -> Self {
        Self::new(
            ErrorCode::InvalidInput,
            format!("Integer conversion error: {error}"),
        )
    }
}

/// Conversion from `ring::error::Unspecified` to `AppError`
#[cfg(feature = "crypto-errors")]
impl From<RingUnspecified> for AppError {
    fn from(_error: RingUnspecified) -> Self {
        Self::new(
            ErrorCode::InternalError,
            "Cryptographic operation failed".to_owned(),
        )
    }
}

/// Conversion from `base64::DecodeError` to `AppError`
impl From<base64::DecodeError> for AppError {
    fn from(error: base64::DecodeError) -> Self {
        Self::new(
            ErrorCode::InvalidInput,
            format!("Base64 decode error: {error}"),
        )
    }
}

/// Conversion from `TryFromSliceError` to `AppError`
impl From<TryFromSliceError> for AppError {
    fn from(error: TryFromSliceError) -> Self {
        Self::new(
            ErrorCode::InvalidInput,
            format!("Array conversion error: {error}"),
        )
    }
}

/// Conversion from `dravr_arpenteur::ArpenteurError` to `AppError`: an
/// Overpass outage stays an unavailable external service, worded for the
/// athlete by its cause (overloaded, or a plain failure that may be ours) —
/// no host, status code or timing, which go to the walk's one structured
/// warning; a body that is not Overpass JSON and a fault in arpenteur itself
/// are internal errors.
impl From<ArpenteurError> for AppError {
    fn from(error: ArpenteurError) -> Self {
        match error {
            ArpenteurError::Unavailable(cause) => {
                Self::new(ErrorCode::ExternalServiceUnavailable, cause.message())
            }
            ArpenteurError::Parse(message) | ArpenteurError::Internal(message) => {
                Self::internal(message)
            }
        }
    }
}

/// Conversion from `String` errors (e.g., `FromStr` failures on dravr-cageux types)
impl From<String> for AppError {
    fn from(error: String) -> Self {
        Self::invalid_input(error)
    }
}

/// Protocol error conversion helper
impl From<ProtocolError> for AppError {
    fn from(error: ProtocolError) -> Self {
        match error {
            ProtocolError::UnsupportedProtocol { protocol } => {
                Self::invalid_input(format!("Unsupported protocol: {protocol:?}"))
            }
            ProtocolError::ToolNotFound { tool_id, .. } => {
                Self::not_found(format!("tool '{tool_id}'"))
            }
            ProtocolError::InvalidParameter {
                tool_id,
                parameter,
                reason,
            } => Self::invalid_input(format!(
                "Invalid parameter '{parameter}' for tool '{tool_id}': {reason}"
            )),
            ProtocolError::MissingParameter { tool_id, parameter } => Self::invalid_input(format!(
                "Missing required parameter '{parameter}' for tool '{tool_id}'"
            )),
            ProtocolError::InvalidParameters(message) => Self::invalid_input(message),
            ProtocolError::InvalidRequestDetailed { reason, .. }
            | ProtocolError::InvalidRequest(reason) => Self::invalid_input(reason),
            ProtocolError::ConfigMissing { key } => {
                Self::config(format!("Missing configuration: {key}"))
            }
            ProtocolError::ConfigurationErrorDetailed { message }
            | ProtocolError::ConfigurationError(message) => Self::config(message),
            ProtocolError::ExecutionFailedDetailed { tool_id, .. } => {
                Self::internal(format!("Tool '{tool_id}' execution failed"))
            }
            ProtocolError::ExecutionFailed(message) | ProtocolError::InternalError(message) => {
                Self::internal(message)
            }
            ProtocolError::ConversionFailed { from, to, reason } => Self::internal(format!(
                "Protocol conversion failed from {from:?} to {to:?}: {reason}"
            )),
            ProtocolError::Serialization { context, .. } => {
                Self::internal(format!("Serialization failed for {context}"))
            }
            ProtocolError::SerializationErrorDetailed { message }
            | ProtocolError::SerializationError(message) => {
                Self::internal(format!("Serialization failed: {message}"))
            }
            ProtocolError::Database { source } => {
                Self::internal(format!("Database error: {source}"))
            }
            ProtocolError::InvalidSchema { entity, reason } => {
                Self::invalid_input(format!("Invalid schema for {entity}: {reason}"))
            }
            // An authorization refusal: the caller is who they say they are and
            // the request is well-formed, so neither a 401 nor a 400 is true. The
            // reason names what was refused and ships verbatim to the client
            // through `sanitized_message`, hence its line in
            // scripts/ci/permission-denied-messages.txt.
            ProtocolError::PermissionDenied { tool_name, reason } => Self::new(
                ErrorCode::PermissionDenied,
                format!("Permission denied for '{tool_name}': {reason}"),
            ),
            ProtocolError::RateLimitExceeded {
                requests,
                window_secs,
            } => Self::invalid_input(format!(
                "Rate limit exceeded: {requests} requests in {window_secs}s"
            )),
            ProtocolError::ProviderAuthRequired { provider } => {
                Self::provider_auth_required(provider)
            }
        }
    }
}

/// Convert `ProviderError` to `AppError`
impl From<ProviderError> for AppError {
    fn from(error: ProviderError) -> Self {
        match error {
            ProviderError::ApiError {
                provider, message, ..
            } => Self::external_service(&provider, message),
            ProviderError::RateLimitExceeded {
                provider,
                retry_after_secs,
                limit_type,
            } => Self::external_service(
                &provider,
                format!("Rate limit exceeded ({limit_type}): retry after {retry_after_secs}s"),
            ),
            ProviderError::AuthenticationFailed { provider, reason } => {
                Self::auth_invalid(format!("{provider} authentication failed: {reason}"))
            }
            ProviderError::TokenRefreshFailed { provider, details } => {
                Self::auth_invalid(format!("{provider} token refresh failed: {details}"))
            }
            ProviderError::NotFound {
                provider,
                resource_type,
                resource_id,
            } => Self::not_found(format!("{provider} {resource_type} '{resource_id}'")),
            ProviderError::InvalidData {
                provider,
                field,
                reason,
            } => Self::invalid_input(format!("{provider} invalid data in '{field}': {reason}")),
            ProviderError::NetworkError(details) => {
                Self::external_service("provider", format!("Network error: {details}"))
            }
            ProviderError::ConfigurationError { provider, details } => {
                Self::config(format!("{provider} configuration error: {details}"))
            }
            ProviderError::UnsupportedFeature { provider, feature } => {
                Self::invalid_input(format!("{provider} does not support {feature}"))
            }
            ProviderError::HttpError {
                provider,
                status,
                body,
            } => Self::external_service(&provider, format!("HTTP {status}: {body}")),
            ProviderError::ParseError {
                provider,
                field,
                source,
            } => Self::internal(format!("{provider} failed to parse '{field}': {source}")),
            #[cfg(feature = "provider-errors")]
            ProviderError::Reqwest { provider, source } => {
                Self::external_service(&provider, format!("Request failed: {source}"))
            }
            ProviderError::Timeout {
                provider,
                operation,
                timeout_secs,
            } => Self::external_service(
                &provider,
                format!("{operation} timed out after {timeout_secs}s"),
            ),
            ProviderError::QuotaExceeded {
                provider,
                quota_type,
            } => Self::external_service(&provider, format!("Quota exceeded: {quota_type}")),
            ProviderError::CircuitBreakerOpen {
                provider,
                retry_after_secs,
            } => Self::external_service(
                &provider,
                format!("Service temporarily unavailable: retry after {retry_after_secs}s"),
            ),
            ProviderError::NoDataAvailable { provider, message } => {
                Self::external_service(&provider, message)
            }
        }
    }
}

/// Database error conversion helper
/// Note: This is conditional on whether `SQLx` is actually used in the database plugins
#[cfg(feature = "database-errors")]
impl From<Box<dyn Error + Send + Sync>> for AppError {
    fn from(error: Box<dyn Error + Send + Sync>) -> Self {
        Self::database(error.to_string())
    }
}

/// Convert `ToolError` to `AppError`
impl From<ToolError> for AppError {
    fn from(error: ToolError) -> Self {
        match error {
            ToolError::NotFound { tool_name } => Self::not_found(format!("tool '{tool_name}'")),
            ToolError::DisabledForTenant { tool_name, .. } => Self::new(
                ErrorCode::PermissionDenied,
                format!("Tool '{tool_name}' is not available for this tenant"),
            ),
            ToolError::AdminRequired { tool_name } => Self::new(
                ErrorCode::PermissionDenied,
                format!("Tool '{tool_name}' requires admin privileges"),
            ),
            ToolError::ProviderRequired {
                tool_name,
                provider,
            } => {
                let msg = provider.map_or_else(
                    || format!("Tool '{tool_name}' requires a connected fitness provider"),
                    |p| format!("Tool '{tool_name}' requires {p} to be connected"),
                );
                Self::new(ErrorCode::InvalidInput, msg)
            }
            ToolError::InvalidParameter {
                tool_name,
                parameter,
                reason,
            } => Self::invalid_input(format!(
                "Invalid parameter '{parameter}' for tool '{tool_name}': {reason}"
            )),
            ToolError::MissingParameter {
                tool_name,
                parameter,
            } => Self::new(
                ErrorCode::MissingRequiredField,
                format!("Missing required parameter '{parameter}' for tool '{tool_name}'"),
            ),
            ToolError::ExecutionFailed { tool_name, details } => {
                Self::internal(format!("Tool '{tool_name}' execution failed: {details}"))
            }
            ToolError::AlreadyRegistered { tool_name } => Self::new(
                ErrorCode::ResourceAlreadyExists,
                format!("Tool '{tool_name}' is already registered"),
            ),
            ToolError::CapabilityMismatch {
                tool_name,
                required,
            } => Self::new(
                ErrorCode::InvalidInput,
                format!("Tool '{tool_name}' capability check failed: {required} required"),
            ),
        }
    }
}

// ============================================================================
// JSON Error Handling Extensions
// ============================================================================

impl AppError {
    /// Create error for JSON deserialization failures with context
    #[must_use]
    pub fn json_parse_error<E: Display>(context: &str, error: E) -> Self {
        Self::new(
            ErrorCode::InvalidInput,
            format!("Failed to parse JSON in {context}: {error}"),
        )
    }

    /// Create error for missing required JSON fields
    #[must_use]
    pub fn missing_field(field: &str) -> Self {
        Self::new(
            ErrorCode::MissingRequiredField,
            format!("Missing required field: {field}"),
        )
    }

    /// Create error for invalid JSON field values
    #[must_use]
    pub fn invalid_field(field: &str, reason: &str) -> Self {
        Self::new(
            ErrorCode::InvalidInput,
            format!("Invalid value for field '{field}': {reason}"),
        )
    }
}

/// Extension trait for adding context to JSON parsing errors
pub trait JsonResultExt<T> {
    /// Add context to a JSON parsing error
    ///
    /// # Errors
    /// Returns `AppError` with context if parsing fails
    fn json_context(self, context: &str) -> Result<T, AppError>;
}

impl<T> JsonResultExt<T> for Result<T, JsonError> {
    fn json_context(self, context: &str) -> Result<T, AppError> {
        self.map_err(|e| AppError::json_parse_error(context, e))
    }
}
