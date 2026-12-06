// ABOUTME: Runtime feature flag registry — known keys + compile-time defaults
// ABOUTME: Resolution is per-user override > tenant default > FeatureKey::default_enabled()
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Feature Flags
//!
//! Compile-time-known feature keys with per-key default values. The storage
//! layer (`pierre-database::FeatureFlagsRepository`) holds tenant defaults
//! and per-user overrides; this module is the single source of truth for
//! which keys exist and what their fallback value is when nothing is set.
//!
//! ## Adding a flag
//!
//! 1. Add a variant to [`FeatureKey`].
//! 2. Wire the variant into [`FeatureKey::ALL`], [`FeatureKey::as_str`],
//!    [`FeatureKey::from_str`], [`FeatureKey::default_enabled`], and
//!    [`FeatureKey::description`].
//! 3. Read it on the frontend from `GET /api/me/features` as
//!    `flags[FeatureKey::as_str()]`.

use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt;
use std::str::FromStr;

/// Known runtime feature flags.
///
/// Every variant must appear in [`FeatureKey::ALL`] for the admin UI to
/// surface it and for `/api/me/features` to return a value for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureKey {
    /// User-facing API Tokens settings tab (create personal MCP tokens for
    /// Claude Desktop / Cursor). Disabled by default while the surface is
    /// being stabilized; admins flip on per-tenant or per-user.
    ApiTokens,
    /// "Current Plan" / upgrade card on the Billing (now "Usage") screen.
    /// Disabled by default until paid plans go live; admins flip on once a
    /// tenant is wired to a billing provider.
    BillingHeader,
    /// Arm persona notification-policy enforcement: a push whose tier falls
    /// above the user's persona floor is persisted for the weekly digest
    /// instead of delivered. Disabled by default — the gate runs in shadow
    /// mode (verdict logs only) until an admin arms it per tenant or user.
    PersonaNotificationPolicy,
    /// State the exposure notice of a provider read through the account's own
    /// signed-in session (`TrainingPeaks`, COROS) before its login, and refuse
    /// the login until it is accepted. Disabled by default so a demo account
    /// connects without it; admins arm it per tenant or per user for the
    /// athletes they onboard. WHOOP's owner authorization is not behind this
    /// flag: its notice is asked of every account (`NoticeAudience` in
    /// `constants::oauth::providers`).
    ProviderExposureNotice,
    /// Start, finish and distance markers on a recorded on-foot activity's
    /// map (run, trail run, walk, hike) — Home's latest activity and the
    /// activity view, on web and mobile. Beta: disabled by default while the
    /// alpha cohort tries it; admins arm it per user.
    RouteKmMarkers,
    /// What's New: the page of product updates, the ask on Home and the choice
    /// in Settings for What's New by email, the sign-up box, and the in-app
    /// notice when a post is published (carnet#2015, carnet#2016). Disabled by
    /// default: it ships dark until the privacy policy names it.
    WhatsNew,
    /// Credit Dravr in the name of a workout it writes to intervals.icu
    /// (" · Dravr" appended) for an athlete whose "Credit Dravr on my
    /// workouts" preference is on, and show that preference in Settings ›
    /// Connections. Disabled by default until athletes and coaches have been
    /// told; then armed by tenant default.
    DravrWorkoutCredit,
}

impl FeatureKey {
    /// All known flags, in stable order for admin UI rendering.
    pub const ALL: &'static [Self] = &[
        Self::ApiTokens,
        Self::BillingHeader,
        Self::PersonaNotificationPolicy,
        Self::ProviderExposureNotice,
        Self::RouteKmMarkers,
        Self::WhatsNew,
        Self::DravrWorkoutCredit,
    ];

    /// Storage key (matches the `feature_key` column and the JSON field
    /// returned to the frontend).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApiTokens => "api_tokens",
            Self::BillingHeader => "billing_header",
            Self::PersonaNotificationPolicy => "persona_notification_policy",
            Self::ProviderExposureNotice => "provider_exposure_notice",
            Self::RouteKmMarkers => "route_km_markers",
            Self::WhatsNew => "whats_new",
            Self::DravrWorkoutCredit => "dravr_workout_credit",
        }
    }

    /// Compile-time fallback when no row exists at either tenant or user
    /// level. Keep defaults pessimistic (off) — flags are an opt-in surface.
    #[must_use]
    pub const fn default_enabled(self) -> bool {
        match self {
            Self::ApiTokens
            | Self::BillingHeader
            | Self::PersonaNotificationPolicy
            | Self::ProviderExposureNotice
            | Self::RouteKmMarkers
            | Self::WhatsNew
            | Self::DravrWorkoutCredit => false,
        }
    }

    /// Human-readable description shown in the admin UI next to the toggle.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::ApiTokens => {
                "Show the MCP tokens (Claude Desktop / Cursor) and API keys (your own scripts) tabs in user Settings."
            }
            Self::BillingHeader => {
                "Show the Current Plan / upgrade card on the Usage screen."
            }
            Self::PersonaNotificationPolicy => {
                "Enforce the persona push-tier floor (gated pushes are persisted and rolled into the weekly digest instead of delivered)."
            }
            Self::ProviderExposureNotice => {
                "Ask for the account-risk notice before a TrainingPeaks or COROS login and refuse the login until it is accepted. (WHOOP's owner authorization is asked of every account, whatever this flag says.)"
            }
            Self::RouteKmMarkers => {
                "Draw start, finish and distance markers on recorded run, trail run, walk and hike maps (Home's latest activity and the activity view)."
            }
            Self::WhatsNew => {
                "Show What's New: the product-updates page, the email ask on Home and in Settings, the sign-up box, and the in-app notice when a post is published."
            }
            Self::DravrWorkoutCredit => {
                "Append \" · Dravr\" to the names of workouts Dravr writes to intervals.icu for athletes who leave \"Credit Dravr on my workouts\" on, and show that switch in Settings › Connections."
            }
        }
    }
}

impl fmt::Display for FeatureKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned by [`FeatureKey::from_str`] when the input does not match
/// any known flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownFeatureKey(pub String);

impl fmt::Display for UnknownFeatureKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown feature key '{}'", self.0)
    }
}

impl Error for UnknownFeatureKey {}

impl FromStr for FeatureKey {
    type Err = UnknownFeatureKey;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "api_tokens" => Ok(Self::ApiTokens),
            "billing_header" => Ok(Self::BillingHeader),
            "persona_notification_policy" => Ok(Self::PersonaNotificationPolicy),
            "provider_exposure_notice" => Ok(Self::ProviderExposureNotice),
            "route_km_markers" => Ok(Self::RouteKmMarkers),
            "whats_new" => Ok(Self::WhatsNew),
            "dravr_workout_credit" => Ok(Self::DravrWorkoutCredit),
            other => Err(UnknownFeatureKey(other.to_owned())),
        }
    }
}
