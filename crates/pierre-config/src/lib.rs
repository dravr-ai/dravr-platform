// ABOUTME: Configuration types and loaders for the Pierre platform extracted from pierre-server
// ABOUTME: Owns ServerConfig + sibling configs (network, security, cache, database, MCP, logging, parameter values, catalog, validation)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![warn(missing_docs)]

//! # Pierre Config
//!
//! Centralized configuration data types and environment loaders for the Pierre
//! platform. Extracted from `pierre-server` as a workspace leaf crate so the
//! orchestrator (`ServerConfig`) and its sibling configs (network, security,
//! cache, database, MCP, logging, runtime catalog, validation) can be reused
//! by other crates without pulling the full server.
//!
//! Re-exported back into `pierre_mcp_server::config::*` via shim modules so
//! existing call sites and integration tests keep their import paths.

/// How the coach reacts to a synced workout (`activity_landed.*`), resolved per athlete
pub mod activity_landed;
/// Provider data retention as admin parameters (`activity_retention.*`) and the per-provider map's grammar
pub mod activity_retention;
/// Admin configuration parameter catalog (per-category builders + `ParameterDefinition`)
pub mod admin_definitions;
/// Environment pins for admin config parameters (typed, range-validated, captured once)
pub mod admin_env;
/// Admin configuration data types (parameters, categories, audit, request/response)
pub mod admin_types;
/// Personalized agent recommendation tuning (activity scan window + scoring)
pub mod agent_recommendations;
/// External API provider configuration (Strava, Garmin APIs)
pub mod api_providers;
/// Cache and rate limiting configuration (Redis, TTLs, rate limits)
pub mod cache;
/// How far ahead Dravr reads an athlete's calendars (carnet#2035)
pub mod calendar_sources;
/// Configuration parameter catalog and schema definitions
pub mod catalog;
/// The messaging channel credentials the environment names, captured at startup
pub mod channels;
/// How a chat turn sends its tool catalogue, captured at startup
pub mod chat_tools;
/// When Coach Home's attention queue raises a reason (product thresholds)
pub mod coach_home;
/// The default end date of each user cohort (`cohort.<name>.default_until`) and its grammar (carnet#2026)
pub mod cohorts;
/// Application constants and runtime server config holder (`SERVER_CONFIG` `OnceLock`)
pub mod constants;
/// Database configuration (`DatabaseUrl`, pools, backups, `SQLx`)
pub mod database;
/// Environment and server configuration orchestrator
pub mod environment;
/// Goal management configuration
pub mod goal_management;
/// Logging and PII redaction configuration
pub mod logging;
/// MCP protocol and runtime configuration
pub mod mcp;
/// Network configuration (HTTP client, SSE, CORS, TLS, timeouts)
pub mod network;
/// The nutrition admin parameters (`nutrition.*`) and the athlete protein override reader
pub mod nutrition_params;
/// What's New by email: sender, segments and mailing address (carnet#2017)
pub mod product_updates_email;
/// The monthly reply allowances as admin parameters (`reply_allowance.*`)
pub mod reply_allowance;
/// The typed value a configuration parameter takes
pub mod runtime;
/// The per-athlete session-read caps as admin parameters (`sciotte_reads.*`)
pub mod sciotte_reads;
/// Security configuration (auth, headers, monitoring)
pub mod security;
/// Sleep tool operational parameters (activity limits, trend thresholds)
pub mod sleep_tool_params;
/// The three-zone cuts as admin parameters (`tid_cuts.*`) and their `TidCuts` builder
pub mod tid_cuts;
/// Admin-tunable request-path time bounds captured at startup
pub mod timeouts;
/// Tool selection configuration for global tool disabling via environment variables
pub mod tool_selection;
/// Core configuration type definitions (`LogLevel`, `Environment`, `LlmProviderType`)
pub mod types;
/// Server-level utilities consuming pierre-config types (HTTP client + route timeouts)
pub mod utils;
/// Configuration validation and safety checks
pub mod validation;
/// Inbound webhook verification secrets captured at startup
pub mod webhooks;
