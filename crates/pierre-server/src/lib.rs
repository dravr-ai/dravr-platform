// ABOUTME: Main library entry point for Pierre fitness API platform
// ABOUTME: Provides MCP, A2A, and REST API protocols for fitness data analysis
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// Crate-level attributes:
// - recursion_limit: Increased from default 128 to 256 for complex derive macros
//   (serde, thiserror) on deeply nested types like protocol responses
// - deny(unsafe_code): Zero-tolerance unsafe policy. Any exception requires
//   approval via scripts/ci/architectural-validation.sh (e.g., src/health.rs Windows FFI)
#![recursion_limit = "256"]
#![deny(unsafe_code)]

//! # Pierre MCP Server
//!
//! A Model Context Protocol (MCP) server for fitness data aggregation and analysis.
//! This server provides a unified interface to access fitness data from various providers
//! like Strava and Garmin through the MCP protocol.
//!
//! ## Features
//!
//! - **Multi-provider support**: Connect to Strava, Garmin, WHOOP, and more
//! - **`OAuth2` authentication**: Secure authentication flow for fitness providers
//! - **MCP protocol**: Standard interface for Claude and other AI assistants
//! - **Real-time data**: Access to activities, athlete profiles, and statistics
//! - **Extensible architecture**: Easy to add new fitness providers
//!
//! ## Quick Start
//!
//! 1. Set up authentication credentials using the `auth-setup` binary
//! 2. Start the MCP server with `pierre-mcp-server`
//! 3. Connect from Claude or other MCP clients
//!
//! ## Architecture
//!
//! The server follows a modular architecture:
//! - **Providers**: Abstract fitness provider implementations
//! - **Models**: Common data structures for fitness data
//! - **MCP**: Model Context Protocol server implementation
//! - **`OAuth2`**: Authentication client for secure API access
//! - **Config**: Configuration management and persistence
//!
//! ## Example Usage
//!
//! ```rust,no_run
//! use pierre_config::environment::ServerConfig;
//! use pierre_core::errors::AppResult;
//!
//! #[tokio::main]
//! async fn main() -> AppResult<()> {
//!     // Load configuration
//!     let config = ServerConfig::from_env()?;
//!
//!     // Start Pierre MCP Server with loaded configuration
//!     println!("Pierre MCP Server configured with port: HTTP={}",
//!              config.http_port);
//!
//!     Ok(())
//! }
//! ```

// ── Public API ──────────────────────────────────────────────────────────
// These modules are used by binary crates (src/bin/) and integration tests (tests/).
// They must remain `pub` so external consumers can access them.

/// A2A (Agent-to-Agent) protocol implementation (extracted to the `pierre-a2a`
/// crate; the `crate::a2a::*` namespace is preserved as a re-export so in-tree
/// call sites and integration tests keep compiling without a search-and-replace
/// cycle).
#[cfg(feature = "protocol-a2a")]
pub use pierre_a2a as a2a;

/// AG-UI (Agent-User Interaction) protocol integration.
///
/// Extracted to the `pierre-agui` crate; the `crate::agui::*` namespace
/// is preserved as a re-export so in-tree call sites and integration
/// tests keep compiling without a search-and-replace cycle.
pub use pierre_agui as agui;

/// Platform `AnalyticsProvider` for the tronc `NotifyLayer` `PostHog` sink
pub mod analytics_sink;

/// Billing provider construction from the server's environment
pub mod billing_boot;

/// Cache abstraction layer with pluggable backends
pub mod cache;

/// Configuration management and persistence
pub mod config;

/// Application constants and configuration values (extracted to `pierre_config::constants`,
/// re-exported here so `crate::constants::*` keeps resolving for in-crate callers and tests).
pub use pierre_config::constants;

/// Focused dependency injection contexts
pub mod context;

/// Feature flag configuration and validation
pub mod features;

/// Model Context Protocol server implementation
pub mod mcp;

/// `HTTP` routes for user registration and `OAuth` flows
pub mod routes;

/// Unified tool execution engine for fitness analysis and data processing
pub mod tools;

/// Utility functions and helpers (extracted to `pierre_config::utils`,
/// re-exported here so `crate::utils::*` keeps resolving for in-crate callers and tests).
pub use pierre_config::utils;

/// Domain service layer for protocol-agnostic business logic
pub mod services;
pub mod startup_banner;

/// rustls client TLS: aws-lc-rs, post-quantum key exchange first (carnet#1962)
pub mod tls;

// Re-export messaging outbound worker and channel seeder for binary startup
#[cfg(all(feature = "health-sync", feature = "provider-garmin"))]
pub use crate::routes::garmin_webhook::{start_garmin_grant_refresh, start_garmin_push_worker};
#[cfg(feature = "tools-config")]
pub use crate::services::anchor_promotion::start_anchor_promotion;
pub use crate::services::archive_import::sweeps::start_archive_import_sweeps;
pub use crate::services::coaching_workers::start_coaching_workers;
pub use crate::services::key_rotation::start_key_rotation;
#[cfg(feature = "health-sync")]
pub use crate::services::personal_best_seed::start_personal_best_seed;
pub use crate::services::places_worker::start_places_worker;
pub use crate::services::precedence_recompute::start_precedence_recompute;
pub use crate::services::retention_sweep_worker::start_retention_sweep_worker;
pub use crate::services::seat_reclaim_worker::start_seat_reclaim_worker;
#[cfg(feature = "tools-config")]
pub use crate::services::threshold_origin_repair::start_threshold_origin_repair;
pub use crate::services::upload_streams_backfill::start_upload_streams_backfill;
pub use pierre_services::connect_stall_sweeper::start_connect_stall_sweeper;
pub use pierre_services::firebase_identity_outbox::start_firebase_identity_sweeper;
pub use pierre_services::mcp_task_sweeper::start_mcp_task_sweeper;
#[cfg(feature = "client-messaging")]
pub use pierre_services::messaging_outbound::start_outbound_worker;
#[cfg(feature = "client-messaging")]
pub use pierre_services::messaging_seed;
pub use pierre_services::oauth2_client_sweeper::start_oauth2_client_sweeper;
pub use pierre_services::oauth_launch_sweeper::start_oauth_launch_sweeper;
pub use pierre_services::short_link_sweeper::start_short_link_sweeper;
#[cfg(feature = "client-messaging")]
pub use services::discord_gateway::start_discord_gateway;
#[cfg(feature = "client-messaging")]
pub use services::slack_socket::start_slack_socket_mode;

// Re-export OAuth flow validation for integration testing
pub use pierre_services::oauth_flow;
pub use pierre_services::oauth_redirects;

// Re-export analytics tracker for binary startup and route handlers
pub use pierre_services::analytics::{analytics, hash_id, init_analytics, AnalyticsTracker};

// Re-export notification crate for integration testing
#[cfg(feature = "client-notifications")]
pub use pierre_notifications;
