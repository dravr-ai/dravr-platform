// ABOUTME: HTTP middleware for request tracing, authentication, and context propagation
// ABOUTME: Provides request ID generation, span creation, and tenant context for structured logging
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pierre Middleware
//!
//! Axum-based HTTP middleware shared across every Pierre transport (REST, MCP,
//! A2A, messaging webhooks). Auth (JWT + API key + cookie),
//! CSRF, CORS, rate limiting, redaction, tracing, request-id propagation, and
//! admin authorization guards.
//!
//! Middleware functions are generic over `pierre_runtime_context::MiddlewareCtx`
//! so the crate stays decoupled from pierre-server's composition root; the
//! server impls the trait on its `ServerContext` and passes it as Axum state.

/// Admin authorization guard for routes requiring admin privileges
pub mod admin_guard;
/// Authentication middleware for MCP and API requests
pub mod auth;
/// CORS middleware configuration
pub mod cors;
/// CSRF validation middleware
pub mod csrf;
/// How a protocol request presented its credential, and its `DPoP` context (RFC 9449)
pub mod dpop_request;
/// Axum extractors for common authentication patterns
pub mod extractors;
/// Short-lived signed link-tokens for channel-initiated provider connection flows
pub mod provider_link_token;
/// Request-budget gate and the `X-RateLimit-*` response headers
pub mod rate_limiting;
/// PII redaction and sensitive data masking
pub mod redaction;
/// Request ID generation and propagation
pub mod request_id;
/// Single HTTP failure logger — endpoint-aware, backpressure-aware
pub mod response_failure_log;
/// HTTP request metrics + inbound W3C trace-context extraction (OTLP telemetry)
#[cfg(feature = "telemetry")]
pub mod telemetry;
/// Axum extractor for a tenant id supplied in the URL path
pub mod tenant_path;

// Admin authorization guard

/// Cookie/session-auth + admin-role middleware for `/api/admin/...` routes
pub use admin_guard::cookie_admin_middleware;
/// Build the role-derived `ValidatedAdminToken` for a cookie-authenticated admin
pub use admin_guard::cookie_admin_token;
/// Refuse the admin console to an outside client acting for an admin
pub use admin_guard::refuse_outside_admin;
/// Require admin privileges for a user
pub use admin_guard::require_admin;
/// Require an admin signed in to Dravr
pub use admin_guard::require_admin_session;

// Authentication middleware

/// MCP authentication middleware
pub use auth::{refuse_ended_session, AgentWriteAdmission, AuthRefusal, McpAuthMiddleware};
/// CSRF protection layer for Axum router (validates cookie-auth state-changing requests)
pub use csrf::csrf_protection_layer;
/// Pure-function CSRF validator (header extraction + method-class check + token verification)
pub use csrf::validate_csrf_token;
/// Shared auth extraction from headers (for handlers that need custom post-processing)
pub use extractors::extract_auth_from_headers;
/// Shared auth extraction on a route an account owing the legal acceptance must still reach
pub use extractors::extract_auth_owing_terms;
/// Axum extractor for authenticated user context from JWT or cookie
pub use extractors::AuthenticatedUser;
/// Axum extractor admitting an account still awaiting approval, by its own session
pub use extractors::AwaitingApprovalUser;
/// A request's TCP peer, when the server was served with `ConnectInfo`
pub use extractors::PeerAddress;

// CORS middleware

/// Setup CORS layer for HTTP endpoints
pub use cors::setup_cors;

// Rate limiting middleware and utilities

/// Render a request budget as `X-RateLimit-*` headers
pub use rate_limiting::create_rate_limit_headers;
/// Rate limit header names
pub use rate_limiting::headers;
/// Layer rendering the caller's request budget and recording the admitted caller's outcome
pub use rate_limiting::request_budget_middleware;
/// The ledgers the request-budget layer writes usage rows to
pub use rate_limiting::UsageLedgers;

// PII-safe logging and redaction

/// Mask email addresses for logging
pub use redaction::mask_email;
/// Redact sensitive HTTP headers
pub use redaction::redact_headers;
/// Redact secret and PII values out of a URL query string
pub use redaction::redact_query;
/// A request path with its credential segments redacted, for log sinks
pub use redaction::redacted_path;
/// Middleware attaching a log-safe request line to every request
pub use redaction::redaction_middleware;
/// Bounded tenant label for tracing
pub use redaction::BoundedTenantLabel;
/// Bounded user label for tracing
pub use redaction::BoundedUserLabel;
/// Log-safe request line attached by the redaction middleware
pub use redaction::RedactedRequestLine;
/// Redaction configuration
pub use redaction::RedactionConfig;
/// Redaction features toggle
pub use redaction::RedactionFeatures;

// Request ID middleware

/// Request ID middleware function
pub use request_id::request_id_middleware;
/// Request ID extractor
pub use request_id::RequestId;
/// Endpoint-aware, backpressure-aware HTTP failure logging middleware
pub use response_failure_log::response_failure_log_middleware;
#[cfg(feature = "telemetry")]
pub use telemetry::telemetry_middleware;
