// ABOUTME: Re-exports command modules for pierre-cli
// ABOUTME: Provides access to token, user, API key and tool management commands
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

pub(crate) mod announce;
pub(crate) mod api_key;
/// `pierre-cli audit`: the admin audit trail of a remote server.
pub(crate) mod audit;
pub(crate) mod auth;
/// `pierre-cli barrage adopt-cache`: the activity cache kept in the activity store.
pub(crate) mod barrage;
pub(crate) mod canary;
/// The trust a checkpoint note is checked under: pins, the set in force, the grade.
pub(crate) mod checkpoint_verify;
pub(crate) mod config;
/// `pierre-cli settings connect-order`: which way a new connection of a provider goes first.
pub(crate) mod connect_order;
pub(crate) mod deletion;
pub(crate) mod drift;
/// `pierre-cli export verify`: a downloaded data export's activity logs, offline.
pub(crate) mod export;
pub(crate) mod guardian_settings;
#[cfg(feature = "tools-verification")]
pub(crate) mod harness;
pub(crate) mod key;
/// The audit trail row of a command that writes the database directly.
pub(crate) mod local_audit;
/// `pierre-cli oauth2-client create`: a resource server's introspection client.
pub(crate) mod oauth2_client;
pub(crate) mod provider_data;
pub(crate) mod seed;
pub(crate) mod seed_target;
pub(crate) mod settings;
pub(crate) mod signup_code;
pub(crate) mod strava_pool;
pub(crate) mod strava_webhook;
pub(crate) mod tenant;
pub(crate) mod token;
pub(crate) mod tool;
pub(crate) mod user;
pub(crate) mod user_admin;
/// `pierre-cli user cohort`: cohort membership over the admin API (carnet#2026).
pub(crate) mod user_cohort;
/// `pierre-cli user reset`: start a whole account over over the admin API.
pub(crate) mod user_reset;
pub(crate) mod zones;
