// ABOUTME: Route module organization for Pierre MCP Server HTTP endpoints
// ABOUTME: Provides centralized route definitions organized by domain with clean separation of concerns
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Route module for Pierre MCP Server
//!
//! This module organizes all HTTP routes by domain for better maintainability
//! and clear separation of concerns. Each domain module contains only route
//! definitions and thin handler functions that delegate to service layers.
//!
//! Routes are conditionally compiled based on feature flags to support
//! modular server configurations.
//!
//! Many route surfaces have been extracted to dedicated sub-crates:
//! - `pierre-routes-a2a`, `pierre-routes-auth`, `pierre-routes-admin`,
//!   `pierre-routes-agents`, `pierre-routes-dashboard`,
//!   `pierre-routes-identity`, `pierre-routes-groups`,
//!   `pierre-routes-web-admin`
//!
//! The composition root in `mcp::multitenant` mounts those routers via
//! `pierre_routes_<area>::<RouterType>::routes(…)`. Modules in this
//! directory are pierre-server-local (e.g. `mcp`, `chat`, `messaging`,
//! `webhooks`, `endurance`, `athlete_home`, `onboarding`). The health and
//! readiness probes are served by the composition root itself.

// ═══════════════════════════════════════════════════════════════
// PROTOCOL FEATURES
// ═══════════════════════════════════════════════════════════════

/// Model Context Protocol (MCP) server routes
#[cfg(feature = "protocol-mcp")]
pub mod mcp;

// ═══════════════════════════════════════════════════════════════
// CLIENT-WEB FEATURES
// ═══════════════════════════════════════════════════════════════

/// Chat conversation routes for AI assistants
#[cfg(feature = "client-chat")]
pub mod chat;

/// Per-caller slash-command catalogue (`GET /api/commands`).
///
/// Needs the messaging feature: the command registry, its argument
/// signatures and the handlers that answer `is_available` are all loaded
/// under it. Without them there is no catalogue to resolve.
#[cfg(feature = "client-messaging")]
pub mod commands;

/// Usage quota status routes
#[cfg(feature = "client-chat")]
pub mod usage;

/// User-facing harness memory routes (list / forget user_facts)
pub mod memory;

/// User-facing persona cards route (« Style de coaching » from the live contract registry)
pub mod personas;

// ═══════════════════════════════════════════════════════════════
// CLIENT-ADMIN FEATURES
// ═══════════════════════════════════════════════════════════════

/// Admin API routes for user management and configuration
#[cfg(feature = "client-admin-api")]
pub mod admin;

/// The athlete's "who read my data" feed (carnet#1543).
pub mod access_feed;
/// Onboarding state — self-read endpoint that tells the frontend whether
/// the user still needs to connect a fitness provider.
pub mod oauth_grants;

/// The connected calendar Dravr's plan and workout pushes go to (carnet#1393)
pub mod calendar_preference;
/// The personal calendars Dravr reads: connect, list, choose, disconnect (carnet#2035)
#[cfg(feature = "protocol-rest")]
pub mod calendar_sources;
/// How often the coach checks in with the athlete on its own (carnet#831)
pub mod check_in;
/// The athlete's tap answer to the day's check-in (carnet#1855)
#[cfg(feature = "client-messaging")]
pub mod check_in_answers;
/// A coach's own coach-access request (carnet#738)
pub mod coach_access;
/// Coach Home's attention reasons on the roster, and the coach's dismissals (carnet#1252)
#[cfg(feature = "tools-groups")]
pub mod coach_attention;
/// The coach's morning brief as To handle controls it (carnet#1791)
#[cfg(feature = "client-messaging")]
pub mod coach_brief;
/// A coach's after-the-fact review of the agent's group replies (carnet#847)
pub mod coach_replies;
/// The human coach's roster read for Coach Home (carnet#1251)
#[cfg(feature = "tools-groups")]
pub mod coach_roster;
/// A coach's « Préparer ton coaching » checklist while coach access is pending (carnet#1529)
pub mod coach_setup;
/// The coach's athletes with words unread in their room, for the « Mes athlètes » badge (carnet#1988)
#[cfg(feature = "tools-groups")]
pub mod coach_unread;
/// The athlete's in-app feedback thread with the Dravr team (carnet#1235)
#[cfg(feature = "client-chat")]
pub mod feedback;
/// Home's Getting started list: connect, then the first-run flows (carnet#1099)
#[cfg(feature = "client-chat")]
pub mod getting_started;
/// The token check every `/internal/*` delivery of carnet#1352 passes
pub(crate) mod internal_delivery;
pub mod onboarding;
/// A person's routines, built in or built with the agent (carnet#1793)
#[cfg(feature = "client-messaging")]
pub mod user_routines;
/// The website sign-in link request Cloud Tasks delivers (carnet#1352)
#[cfg(feature = "client-admin-api")]
pub mod website_sign_in_link;

/// API key management routes
#[cfg(feature = "client-api-keys")]
pub mod api_keys;

// ═══════════════════════════════════════════════════════════════
// OTHER CLIENT FEATURES
// ═══════════════════════════════════════════════════════════════

/// User MCP token management routes for AI client authentication
#[cfg(feature = "client-mcp-tokens")]
pub mod user_mcp_tokens;

/// One-time announcements an admin sends to everyone they concern
/// (carnet#2019)
#[cfg(all(feature = "client-messaging", feature = "client-admin-api"))]
pub mod announcements;
/// An Intervals.icu key link's roster probe, as Cloud Tasks delivers it (carnet#1920)
#[cfg(all(feature = "client-messaging", feature = "protocol-rest"))]
pub(crate) mod coach_access_probe;
/// A provider connect's follow-up, as Cloud Tasks delivers it (carnet#1352)
#[cfg(all(feature = "client-messaging", feature = "protocol-rest"))]
pub mod connect_follow_up;
/// Multi-channel messaging gateway routes (webhook ingress and channel config)
#[cfg(feature = "client-messaging")]
pub mod messaging;
/// The routine engine's wake and admin reconcile (ADR-036)
#[cfg(feature = "client-messaging")]
pub mod routines;
/// The follow-up Cloud Tasks delivers ten minutes after a refused provider
/// sign-in (carnet#1837)
#[cfg(all(
    feature = "client-messaging",
    feature = "protocol-rest",
    feature = "provider-sciotte"
))]
pub mod sign_in_follow_up;

/// GitHub webhook handler for the contremaitre source repository (push events).
pub mod contremaitre_webhook;

/// The athlete's review of what outside clients proposed: list, confirm, reject (carnet#1544).
pub mod agent_proposals;
/// Binding A's agent-write endpoint: an outside client proposes records for review (carnet#1544).
pub mod agent_write;
/// Athlete Home read-side endpoints (`GET /api/me/activities/recent`, one
/// activity's route, `GET /api/me/training-plan`).
pub mod athlete_home;
/// The athlete's own health records: the served list, the review queue, lab report upload (carnet#1544).
pub mod health_records;
/// The refusal of an outside credential on a route served to the athlete's own screens only.
pub(crate) mod own_screens;

/// The athlete's gear ledger (`/api/me/gear`).
pub mod athlete_gear;

/// Importing the athlete's own history from a service's export (`/api/imports`).
pub mod imports;

/// The athlete's phone syncing its own health store, `HealthKit` or Health
/// Connect (`/api/device-health`).
pub mod device_health;

/// The request Cloud Tasks delivers to run one recorded workout landing
/// (`/internal/landings/{id}/run`, carnet#1352).
pub mod session_landings;

/// The request Cloud Tasks delivers to report one sold extra reply
/// (`/internal/reply-overage/{turn_id}/send`, carnet#1062).
pub mod reply_overage;

/// User profile self-service routes (`/api/users/me/*`).
///
/// Currently houses the `timezone` setter that web + mobile clients
/// call after login so the chat prompt can resolve `{{CURRENT_DATE}}`
/// to the user's local calendar day. Kept separate from billing so
/// neither module accumulates unrelated endpoints.
pub mod user_profile;

/// Surface-capability catalogue (`GET /api/surfaces/capabilities`).
///
/// Needs both features: the table is only complete when the chat pipeline is
/// compiled in to resolve it and every messaging channel is compiled in to
/// report its transport. A partial catalogue would generate client constants
/// that quietly omit surfaces.
#[cfg(all(feature = "client-chat", feature = "client-messaging"))]
pub mod surfaces;

/// The live string catalogue for one locale (`GET /api/i18n/{locale}`).
///
/// What both clients overlay on the copy they embed at build time, so a
/// contremaitre string change reaches them without a client deploy.
pub mod i18n;

/// The Garmin push webhook: the path token and client id, the batch stored before the 200, then ingested.
#[cfg(all(feature = "health-sync", feature = "provider-garmin"))]
pub mod garmin_webhook;
/// The support session a REST request made under an admin's web
/// impersonation is served in, declared before any route runs (carnet#1511).
pub mod request_support;
/// The transport each HTTP request is served over, declared from its
/// credential before any route runs (carnet#724).
pub mod request_transport;
/// Resend's webhook: an unsubscribe through a What's New email turns it off (carnet#2017).
mod resend_webhook;
/// The subscription check and per-owner debounce a Strava push event passes.
#[cfg(feature = "health-sync")]
pub mod strava_webhook_gate;
/// Chart images for messaging channels: signed short-TTL PNG URLs.
pub mod viz;
/// The Wahoo workout webhook: the body's token, the owner, a fetch of their recent workouts.
#[cfg(all(feature = "health-sync", feature = "provider-wahoo"))]
pub mod wahoo_webhook;
/// Provider-pushed health-data webhook routes (WHOOP, Garmin, Oura).
#[cfg(feature = "health-sync")]
pub mod webhooks;
/// What's New: a person's email choice, the posts in their language, and the admin publish (carnet#2015, carnet#2016).
pub mod whats_new;
