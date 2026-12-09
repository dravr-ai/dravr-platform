// ABOUTME: Auth-related configuration types for pierre-auth
// ABOUTME: OAuth provider config and rate limiting settings
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// The APNs provider key Dravr's iOS app is pushed with (carnet#1857)
pub mod apns;

/// The Sign in with Apple Services ID behind "Continue with Apple" on the hosted login page
pub mod apple_sign_in;

/// The Google OAuth web client behind "Continue with Google" on the hosted login page
pub mod google_sign_in;

/// OAuth provider configuration for fitness platforms
pub mod oauth;

/// The identifiers of the MCP resource server and the metadata URL of each
pub mod mcp_resource;

/// The satellite MCP servers the authorization server mints for
mod satellites;

/// The resource servers allowed to introspect tokens (RFC 7662)
mod introspection;

/// The `WebAuthn` relying party passkeys are bound to (carnet#1849)
pub mod passkey;

/// Rate limiting configuration
pub mod rate_limit;

pub use apple_sign_in::AppleSignInConfig;
pub use google_sign_in::GoogleSignInConfig;
pub use mcp_resource::{
    protected_resource_metadata_url, resolve_mcp_resource_aliases, www_authenticate_challenge,
};
pub use oauth::{
    configured_credential, credential_env, dialed_host, provider_callback_uri, resolve_issuer_url,
    resolve_mcp_resource_url, ClientRetentionConfig, FirebaseConfig, OAuth2ServerConfig,
    OAuthConfig, OAuthProviderConfig, ProviderEndpointOverride, ProviderEndpointOverrides,
    DIALED_PROTO_HEADER,
};
pub use passkey::PasskeyConfig;
pub use rate_limit::RateLimitConfig;
