// ABOUTME: Authentication, authorization, and security layer for Pierre platform
// ABOUTME: JWT auth, OAuth2 client/server, tenant management, cryptographic utilities
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Authentication, authorization, and security layer for Pierre platform.
//!
//! This crate provides:
//! - JWT-based user authentication and session management
//! - `OAuth2` client (Pierre as client to fitness providers)
//! - `OAuth2` authorization server (Pierre as provider for MCP clients)
//! - API key management for B2B authentication
//! - Multi-tenant data isolation with `OAuth`/LLM credential management
//! - Cryptographic utilities, key management, secure cookies, and CSRF protection

#![deny(unsafe_code)]

/// Auth-related configuration types (OAuth providers, rate limiting)
pub mod config;

/// HTTP client utilities for OAuth flows
pub mod http;

/// Admin authentication (JWKS manager)
pub mod admin;

/// Records that an account is using Dravr (`users.last_active`)
pub mod activity;

/// API key management for B2B authentication
pub mod api_keys;

/// JWT-based user authentication and session management
pub mod auth;

/// The client address behind trusted proxies, and the key it is metered by
pub mod client_address;

/// Data Transfer Objects (request/response shapes) for auth HTTP endpoints
pub mod dto;

/// `DPoP` (RFC 9449): proof verification, replay burn and the token binding rules
pub mod dpop;

/// Firebase Authentication ID-token validation (social login providers via Firebase)
pub mod firebase;

/// Deleting a Firebase Authentication user through Identity Toolkit when its account is deleted
pub mod firebase_identity;

/// Server-side Sign in with Apple for the hosted authorization-server login page
pub mod apple_oidc;

/// Server-side Google `OpenID` Connect sign-in for the hosted authorization-server login page
pub mod google_oidc;

/// What the hosted page's Google and Apple sign-ins share as a relying party
pub mod oidc_rp;

/// Decoding a JWT signed by a key from a published JWK set (Firebase, Google and Apple sign-in)
mod signed_jwt;

/// Two-tier key management system
pub mod key_management;

/// The keyset: key families, lifecycle, loader and rotation controller (carnet#1347)
pub mod keyset;

/// GCP Cloud KMS-backed `KekProvider` (enabled with the `gcp-kms` feature)
#[cfg(feature = "gcp-kms")]
pub mod gcp_kms;

/// GCP Cloud KMS Ed25519 signer for `record_log` checkpoints (carnet#1542)
pub mod gcp_kms_signer;

/// OAuth 2.0 client (Pierre as client to fitness providers)
pub mod oauth2_client;

/// OAuth 2.0 authorization server (Pierre as provider for MCP clients)
pub mod oauth2_server;

/// Sign-in password verification against stored bcrypt hashes
pub mod password;

/// `WebAuthn` passkey ceremonies: registration and the approval assertion (carnet#1849)
pub mod passkeys;

/// Unified rate limiting system
pub mod rate_limiting;

/// The refresh-token rotation rule both token stores follow
pub mod refresh_rotation;

/// Secure cookies and CSRF protection
pub mod security;

/// The bot check on the self-serve sign-up form (Cloudflare Turnstile)
pub mod human_check;

/// The admin's per-provider connect order.
///
/// Sign-in first (the default) or OAuth first, for every provider with an
/// account sign-in.
pub mod connect_order;

/// Garmin Developer Program client seats: its capped user pool.
pub mod garmin_seats;

/// Strava shared-app OAuth pool selection + credential resolution.
pub mod strava_pool;

/// Multi-tenant data isolation and OAuth/LLM management
pub mod tenant;

/// Account-status policy gate (`Pending`/`Suspended`/`Active`)
pub mod user_status;
