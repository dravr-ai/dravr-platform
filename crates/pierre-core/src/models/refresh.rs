// ABOUTME: Data freshness model and refresh configuration for provider data sync
// ABOUTME: Pure value types for evaluating staleness — strategies decide when to trigger refresh
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::fmt;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use serde::{Deserialize, Serialize};

/// How fresh a piece of provider data is based on time since last sync.
///
/// This is a pure value type — it does not decide *whether* to refresh.
/// Strategies inspect the freshness and make that decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum DataFreshness {
    /// Synced less than 1 hour ago
    Fresh,
    /// Synced 1–4 hours ago
    Recent,
    /// Synced 4–24 hours ago
    Stale,
    /// Synced 1–7 days ago
    Outdated,
    /// Synced more than 7 days ago, or never synced
    Expired,
}

/// One hour in seconds.
const FRESH_THRESHOLD_SECS: u64 = 3_600;
/// Four hours in seconds.
const RECENT_THRESHOLD_SECS: u64 = 14_400;
/// Twenty-four hours in seconds.
const STALE_THRESHOLD_SECS: u64 = 86_400;
/// Seven days in seconds.
const OUTDATED_THRESHOLD_SECS: u64 = 604_800;

impl DataFreshness {
    /// Determine freshness from the age of the data.
    #[must_use]
    pub fn from_age(age: Duration) -> Self {
        let secs = age.as_secs();
        if secs < FRESH_THRESHOLD_SECS {
            Self::Fresh
        } else if secs < RECENT_THRESHOLD_SECS {
            Self::Recent
        } else if secs < STALE_THRESHOLD_SECS {
            Self::Stale
        } else if secs < OUTDATED_THRESHOLD_SECS {
            Self::Outdated
        } else {
            Self::Expired
        }
    }

    /// Determine freshness from a last-sync timestamp.
    ///
    /// Returns `Expired` if `last_sync` is `None` (never synced).
    #[must_use]
    pub fn from_last_sync(last_sync: Option<Timestamp>) -> Self {
        last_sync.map_or(Self::Expired, |ts| {
            let age = Timestamp::now().signed_duration_since(ts);
            if age.num_seconds() < 0 {
                // Clock skew — treat as fresh
                Self::Fresh
            } else {
                #[allow(clippy::cast_sign_loss)]
                Self::from_age(Duration::from_secs(age.num_seconds() as u64))
            }
        })
    }

    /// Human-readable label for injection into agent system prompts.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Fresh => "fresh (< 1h ago)",
            Self::Recent => "recent (1–4h ago)",
            Self::Stale => "stale (4–24h ago)",
            Self::Outdated => "outdated (1–7 days ago)",
            Self::Expired => "expired (> 7 days or never synced)",
        }
    }
}

impl fmt::Display for DataFreshness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Per-provider freshness snapshot for a single user.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProviderFreshness {
    /// Provider name (e.g. "strava", "whoop", "garmin")
    pub provider: String,
    /// When data was last successfully synced, if ever.
    pub last_sync_at: Option<Timestamp>,
    /// Computed freshness level.
    pub freshness: DataFreshness,
}

/// Summary of all connected providers' freshness for a user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshStatus {
    /// Providers currently being refreshed (sync in progress).
    pub refreshing: Vec<String>,
    /// Providers whose data is fresh enough (no refresh needed).
    pub fresh: Vec<String>,
    /// Per-provider freshness details.
    pub details: Vec<ProviderFreshness>,
}

/// Configuration controlling when and how provider data is refreshed.
///
/// Sensible defaults are provided via `Default` — 90% of tenants should
/// never need to touch these. Tenant-level overrides are available via
/// admin config for power users.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshConfig {
    /// Whether on-chat refresh triggering is enabled.
    pub on_chat_enabled: bool,
    /// Maximum data age before on-chat refresh triggers (seconds).
    pub on_chat_max_age_secs: u64,
    /// When true, the chat pipeline **awaits** the provider sync before
    /// the LLM runs so the cache is fresh at read time. When false, the
    /// sync runs in the background and the LLM may read stale data.
    /// Defaults to true — correctness over latency for coaching advice.
    pub wait_for_refresh: bool,
    /// Per-provider timeout for the blocking refresh path (seconds).
    /// On timeout the chat falls back to the existing cache and the
    /// agent-hint flags the provider as stale.
    pub wait_for_refresh_timeout_secs: u64,
    /// Inject a hint into the agent's context about data freshness.
    pub inject_agent_hint: bool,
    /// Providers eligible for refresh. Empty means all connected providers.
    pub providers: Vec<String>,
}

/// Default on-chat max age: 4 hours.
const DEFAULT_ON_CHAT_MAX_AGE_SECS: u64 = 14_400;
/// Default per-provider blocking-refresh budget: 15 seconds.
/// Long enough to absorb a Strava round-trip + a session read; short enough
/// that a hung provider can't stall the user's chat indefinitely.
const DEFAULT_WAIT_FOR_REFRESH_TIMEOUT_SECS: u64 = 15;

impl Default for RefreshConfig {
    fn default() -> Self {
        Self {
            on_chat_enabled: true,
            on_chat_max_age_secs: DEFAULT_ON_CHAT_MAX_AGE_SECS,
            wait_for_refresh: true,
            wait_for_refresh_timeout_secs: DEFAULT_WAIT_FOR_REFRESH_TIMEOUT_SECS,
            inject_agent_hint: true,
            providers: Vec::new(),
        }
    }
}

impl RefreshConfig {
    /// Maximum data age as a `Duration`.
    #[must_use]
    pub fn on_chat_max_age(&self) -> Duration {
        Duration::from_secs(self.on_chat_max_age_secs)
    }

    /// Whether the given provider is eligible for refresh under this config.
    #[must_use]
    pub fn is_provider_eligible(&self, provider: &str) -> bool {
        self.providers.is_empty() || self.providers.iter().any(|p| p == provider)
    }

    /// Whether a provider at the given freshness should be refreshed on chat.
    #[must_use]
    pub fn should_refresh_on_chat(&self, age: Duration) -> bool {
        self.on_chat_enabled && age > self.on_chat_max_age()
    }

    /// Per-provider blocking-refresh timeout budget.
    #[must_use]
    pub fn wait_for_refresh_timeout(&self) -> Duration {
        Duration::from_secs(self.wait_for_refresh_timeout_secs)
    }
}
