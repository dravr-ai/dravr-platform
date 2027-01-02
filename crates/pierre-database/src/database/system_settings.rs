// ABOUTME: System settings database operations for admin-configurable options
// ABOUTME: The setting type and keys; the SQL is written once in repositories/system_settings.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use super::Database;
use crate::repositories::system_settings::{
    impl_system_settings, next_setting_stamp, system_setting_from_row, GET_SYSTEM_SETTING_SQL,
    INSERT_SYSTEM_SETTING_IF_ABSENT_SQL, SET_SYSTEM_SETTING_SQL,
    UPDATE_SYSTEM_SETTING_IF_UNCHANGED_SQL,
};
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use serde::{Deserialize, Serialize};

/// System setting key constants
pub const SETTING_AUTO_APPROVAL_ENABLED: &str = "auto_approval_enabled";
/// Lifetime, in minutes, of an email-verification link. Admin-scoped:
/// clamped on read to the bounds in `pierre_config::constants::email_verification`.
pub const SETTING_EMAIL_VERIFICATION_TTL_MINUTES: &str = "email_verification_ttl_minutes";
/// Maximum verification emails a single user can trigger per hour. Admin-scoped
/// and clamped on read, so a malformed row cannot disable the throttle.
pub const SETTING_EMAIL_VERIFICATION_MAX_PER_HOUR: &str = "email_verification_max_per_hour";
/// Whether self-serve sign-up admits new accounts: the admin's kill switch.
/// `"false"` refuses every self-serve sign-up; an absent row leaves it open.
pub const SETTING_SIGNUP_OPEN: &str = "signup_open";
/// The most accounts self-serve sign-up admits in any 24 hours; `"0"` sets no
/// ceiling. Clamped on read, like the verification knobs.
pub const SETTING_SIGNUP_DAILY_LIMIT: &str = "signup_daily_limit";
/// The most accounts self-serve sign-up admits in any hour; `"0"` sets no
/// ceiling. Clamped on read, like the daily one.
pub const SETTING_SIGNUP_HOURLY_LIMIT: &str = "signup_hourly_limit";
/// When an admin last reset the sign-up counts (RFC 3339). Each ceiling
/// counts accounts created after the later of its window's start and this
/// moment; an absent row was never reset (carnet#1131).
pub const SETTING_SIGNUP_DAILY_LIMIT_RESET_AT: &str = "signup_daily_limit_reset_at";
/// Whether proving the address activates a self-registered account that no
/// auto-approval rule admitted. `"true"` opens sign-up to verified addresses.
pub const SETTING_SIGNUP_ACTIVATE_ON_VERIFIED_EMAIL: &str = "signup_activate_on_verified_email";
/// Prefix of the key holding a provider's connect order (`connect_order_strava`).
///
/// The value says which way a new connection goes first:
/// `"sign_in_first"` (the default, an absent row: the account sign-in, then
/// on a failure the Dravr sign-in extension and the OAuth) or `"oauth_first"`
/// (carnet#1472, carnet#1494, carnet#1617). A row an admin stored as the
/// retired `"extension_first"` reads as `"sign_in_first"`; it is never
/// written again.
pub const SETTING_CONNECT_ORDER_PREFIX: &str = "connect_order_";

/// A system setting entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemSetting {
    /// Unique key identifier for the setting
    pub key: String,
    /// The current value of the setting
    pub value: String,
    /// Human-readable description of what this setting controls
    pub description: Option<String>,
    /// When the setting was last modified
    pub updated_at: Timestamp,
}

impl_system_settings!(Database);
