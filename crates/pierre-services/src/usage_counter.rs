// ABOUTME: Usage counter service for quota enforcement with burst zones and warnings
// ABOUTME: Wraps UsageCounterRepository with config-driven limits, period computation, and pruning
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Usage Counter Service
//!
//! Provides quota-aware operations on top of raw counter storage. Handles:
//! - Automatic period computation (daily = `YYYY-MM-DD`, weekly = most recent Sunday)
//! - Limit checking with warning thresholds and burst zones
//! - Counter pruning for old periods

use dravr_tronc::dates::{Elapsed, Timestamp, Weekday};
use serde::Serialize;
use std::fmt;
use tracing::debug;

use pierre_core::errors::AppResult;
use pierre_core::models::{TierQuotaConfig, UserTier};
use pierre_database::database::repositories::UsageCounterRepository;
use pierre_runtime_context::{AdminConfigLookup, ConfigLookupScope};

/// The share of a limit, in percent, past which its holder is warned.
pub(crate) const WARNING_THRESHOLD_KEY: &str = "usage_quotas.warning_threshold_percent";

/// [`WARNING_THRESHOLD_KEY`] when no configuration answers.
pub(crate) const DEFAULT_WARNING_THRESHOLD_PERCENT: i64 = 80;

/// Result of a limit check against a usage counter
#[derive(Debug, Clone, Serialize)]
pub struct LimitCheckResult {
    /// Whether the request is allowed (under hard limit)
    pub allowed: bool,
    /// Current counter value
    pub current: i64,
    /// Configured soft limit
    pub limit: i64,
    /// Whether the user is approaching the limit (at or above warning threshold)
    pub warning: bool,
    /// Whether the user is in the burst zone (between limit and hard limit)
    pub burst_zone: bool,
    /// ISO 8601 timestamp when the counter resets
    pub resets_at: String,
}

/// Service for managing usage counters with config-driven quotas
pub struct UsageCounterService<'a> {
    repo: &'a dyn UsageCounterRepository,
    config: &'a dyn AdminConfigLookup,
}

impl fmt::Debug for UsageCounterService<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UsageCounterService")
            .finish_non_exhaustive()
    }
}

impl<'a> UsageCounterService<'a> {
    /// Create a new service with the given repository and config
    #[must_use]
    pub fn new(repo: &'a dyn UsageCounterRepository, config: &'a dyn AdminConfigLookup) -> Self {
        Self { repo, config }
    }

    /// Increment a counter and return the new value
    ///
    /// Automatically computes the current period based on `counter_type` prefix:
    /// - `daily_*` → `YYYY-MM-DD`
    /// - `weekly_*` → most recent Sunday `YYYY-MM-DD`
    ///
    /// # Errors
    /// Returns an error if repository operations fail.
    pub async fn increment(
        &self,
        tenant_id: &str,
        user_id: &str,
        counter_type: &str,
        amount: i64,
    ) -> AppResult<i64> {
        increment_counter(self.repo, tenant_id, user_id, counter_type, amount).await
    }

    /// Get the current value of a counter for the current period
    ///
    /// Returns 0 if no counter exists for the current period.
    ///
    /// # Errors
    /// Returns an error if repository operations fail.
    pub async fn get_current(
        &self,
        tenant_id: &str,
        user_id: &str,
        counter_type: &str,
    ) -> AppResult<i64> {
        let period = current_period(counter_type);
        let record = self
            .repo
            .get_counter(tenant_id, user_id, counter_type, &period)
            .await?;
        Ok(record.value)
    }

    /// Check whether a counter is within the limits of the user's
    /// [`UserTier`]: an admin-config override when one is set for the
    /// user, tenant or environment, else the tier's [`TierQuotaConfig`]
    /// cap. The tier is the caller's to resolve: a guessed one reports
    /// another plan's caps.
    ///
    /// # Errors
    /// Returns an error if repository operations fail.
    pub async fn check_limit_for_tier(
        &self,
        tenant_id: &str,
        user_id: &str,
        counter_type: &str,
        tier: &UserTier,
    ) -> AppResult<LimitCheckResult> {
        let config_key = counter_type_to_config_key(counter_type);
        // Resolve against the user so a per-user exemption outranks the
        // tenant's cap, which in turn outranks the environment pin and the
        // system-wide row.
        let scope = ConfigLookupScope::user(user_id, tenant_id);
        let limit = self
            .read_limit_override_i64(&config_key, scope)
            .await?
            .unwrap_or_else(|| default_limit(counter_type, tier));

        let warning_pct = self
            .read_config_i64(WARNING_THRESHOLD_KEY, scope)
            .await?
            .unwrap_or(DEFAULT_WARNING_THRESHOLD_PERCENT);

        let burst_multiplier = self
            .read_config_f64("usage_quotas.burst_multiplier", scope)
            .await?
            .unwrap_or(1.5);

        let current = self.get_current(tenant_id, user_id, counter_type).await?;

        #[allow(clippy::cast_precision_loss)]
        let hard_limit = (limit as f64 * burst_multiplier) as i64;
        #[allow(clippy::cast_precision_loss)]
        let warning_threshold = (limit as f64 * warning_pct as f64 / 100.0) as i64;

        let allowed = current < hard_limit;
        let burst_zone = current >= limit;
        let warning = current >= warning_threshold;

        let resets_at = next_reset_time(counter_type);

        debug!(
            tenant_id,
            user_id,
            counter_type,
            current,
            limit,
            hard_limit,
            allowed,
            burst_zone,
            "Usage limit check"
        );

        Ok(LimitCheckResult {
            allowed,
            current,
            limit,
            warning,
            burst_zone,
            resets_at,
        })
    }

    /// Tier-aware limit check scoped to a sub-dimension (per
    /// conversation, per agent, per tool).
    ///
    /// The counter is stored under a synthetic `counter_type` of the
    /// form `<base>:<dimension>` so each scope is tracked
    /// independently while still sharing the tier-keyed default cap
    /// of `<base>`. Period and reset semantics follow `<base>`'s
    /// daily/weekly prefix.
    ///
    /// # Errors
    /// Returns an error if repository operations fail.
    pub async fn check_limit_with_dimension_for_tier(
        &self,
        tenant_id: &str,
        user_id: &str,
        base_counter_type: &str,
        dimension: &str,
        tier: &UserTier,
    ) -> AppResult<LimitCheckResult> {
        let scoped_counter_type = format!("{base_counter_type}:{dimension}");
        let config_key = counter_type_to_config_key(base_counter_type);
        let scope = ConfigLookupScope::user(user_id, tenant_id);
        let limit = self
            .read_limit_override_i64(&config_key, scope)
            .await?
            .unwrap_or_else(|| default_limit(base_counter_type, tier));

        let warning_pct = self
            .read_config_i64(WARNING_THRESHOLD_KEY, scope)
            .await?
            .unwrap_or(DEFAULT_WARNING_THRESHOLD_PERCENT);

        let burst_multiplier = self
            .read_config_f64("usage_quotas.burst_multiplier", scope)
            .await?
            .unwrap_or(1.5);

        let current = self
            .get_current(tenant_id, user_id, &scoped_counter_type)
            .await?;

        #[allow(clippy::cast_precision_loss)]
        let hard_limit = (limit as f64 * burst_multiplier) as i64;
        #[allow(clippy::cast_precision_loss)]
        let warning_threshold = (limit as f64 * warning_pct as f64 / 100.0) as i64;

        let allowed = current < hard_limit;
        let burst_zone = current >= limit;
        let warning = current >= warning_threshold;

        let resets_at = next_reset_time(base_counter_type);

        debug!(
            tenant_id,
            user_id,
            base_counter_type,
            dimension,
            current,
            limit,
            hard_limit,
            allowed,
            burst_zone,
            "Scoped usage limit check"
        );

        Ok(LimitCheckResult {
            allowed,
            current,
            limit,
            warning,
            burst_zone,
            resets_at,
        })
    }

    /// Increment a scoped counter (per conversation / agent / tool)
    /// using the same `<base>:<dimension>` synthetic `counter_type` the
    /// dimensioned limit check inspects.
    ///
    /// # Errors
    /// Returns an error if repository operations fail.
    pub async fn increment_with_dimension(
        &self,
        tenant_id: &str,
        user_id: &str,
        base_counter_type: &str,
        dimension: &str,
        amount: i64,
    ) -> AppResult<i64> {
        let scoped_counter_type = format!("{base_counter_type}:{dimension}");
        self.increment(tenant_id, user_id, &scoped_counter_type, amount)
            .await
    }

    /// Delete counters older than the given number of days
    ///
    /// Computes a cutoff date and removes all counter records with periods before it.
    ///
    /// # Errors
    /// Returns an error if repository operations fail.
    pub async fn prune_old_counters(&self, days: i64) -> AppResult<u64> {
        let cutoff = Timestamp::now() - Elapsed::days(days);
        let cutoff_str = cutoff.utc_date().to_string();
        let deleted = self.repo.delete_old_counters(&cutoff_str).await?;
        Ok(deleted)
    }

    /// Read an integer config value (falls back to parameter
    /// definition default when no override exists).
    async fn read_config_i64(
        &self,
        key: &str,
        scope: ConfigLookupScope<'_>,
    ) -> AppResult<Option<i64>> {
        Ok(self
            .config
            .get_value(key, scope)
            .await?
            .and_then(|v| v.as_i64()))
    }

    /// Read an explicit integer override only — returns `None` when
    /// no admin override is set so the caller can fall back to the
    /// tier-keyed default in [`pierre_core::models::TierQuotaConfig`].
    /// The flat catalog default (e.g. `usage_quotas.daily_message_cap
    /// = 50`) would otherwise shadow Professional / Enterprise caps.
    async fn read_limit_override_i64(
        &self,
        key: &str,
        scope: ConfigLookupScope<'_>,
    ) -> AppResult<Option<i64>> {
        Ok(self
            .config
            .get_override_value(key, scope)
            .await?
            .and_then(|v| v.as_i64()))
    }

    /// Read a float config value (falls back to parameter definition
    /// default when no override exists).
    async fn read_config_f64(
        &self,
        key: &str,
        scope: ConfigLookupScope<'_>,
    ) -> AppResult<Option<f64>> {
        Ok(self
            .config
            .get_value(key, scope)
            .await?
            .and_then(|v| v.as_f64()))
    }
}

/// Increment a usage counter, without an [`AdminConfigLookup`] in scope.
///
/// Incrementing never consults config — only the limit checks do — but the
/// service cannot be constructed without one. Tool dispatch runs where no admin
/// config is available, and the counter it writes must be the same counter the
/// limit checks later read, so this is that one body and
/// [`UsageCounterService::increment`] delegates to it rather than repeating it.
///
/// # Errors
/// Returns an error if the repository write fails.
pub async fn increment_counter(
    repo: &dyn UsageCounterRepository,
    tenant_id: &str,
    user_id: &str,
    counter_type: &str,
    amount: i64,
) -> AppResult<i64> {
    let period = current_period(counter_type);
    let record = repo
        .increment_counter(tenant_id, user_id, counter_type, &period, amount)
        .await?;
    Ok(record.value)
}

/// The value of a usage counter in its current period, `0` when it has no row.
///
/// Read without an [`AdminConfigLookup`] in scope: the counter
/// [`increment_counter`] writes, for a caller that holds its own limit (a
/// consent grant's daily row budget).
///
/// # Errors
/// Returns an error if the repository read fails.
pub async fn current_counter(
    repo: &dyn UsageCounterRepository,
    tenant_id: &str,
    user_id: &str,
    counter_type: &str,
) -> AppResult<i64> {
    let period = current_period(counter_type);
    let record = repo
        .get_counter(tenant_id, user_id, counter_type, &period)
        .await?;
    Ok(record.value)
}

/// The prefix of a counter that never resets: it counts over the whole life
/// of what it names (a one-off grant's total rows, owl §3.1 `total_rows`).
pub const LIFETIME_COUNTER_PREFIX: &str = "lifetime_";

/// The one period of a [`LIFETIME_COUNTER_PREFIX`] counter.
const LIFETIME_PERIOD: &str = "lifetime";

/// Compute the current period string for a counter type
///
/// - `daily_*` → `YYYY-MM-DD` (today)
/// - `weekly_*` → `YYYY-MM-DD` (most recent Sunday, or today if Sunday)
/// - `lifetime_*` → `lifetime`, one period for ever
fn current_period(counter_type: &str) -> String {
    let now = Timestamp::now();

    if counter_type.starts_with(LIFETIME_COUNTER_PREFIX) {
        LIFETIME_PERIOD.to_owned()
    } else if counter_type.starts_with("weekly_") {
        let days_since_sunday = now.utc_date().weekday().num_days_from_sunday();
        let sunday = now - Elapsed::days(i64::from(days_since_sunday));
        sunday.utc_date().to_string()
    } else {
        // Default to daily period for daily_* and any unrecognized prefix
        now.utc_date().to_string()
    }
}

/// Map counter type to its admin config key for the limit value
fn counter_type_to_config_key(counter_type: &str) -> String {
    let param = match counter_type {
        "daily_messages" => "daily_message_cap",
        "weekly_messages" => "weekly_message_cap",
        "daily_tool_calls" => "daily_tool_call_limit",
        "weekly_tool_calls" => "weekly_tool_call_limit",
        "daily_tokens" => "daily_token_budget",
        "weekly_tokens" => "weekly_token_budget",
        "daily_activity_summary" => "daily_activity_summary_limit",
        "weekly_activity_summary" => "weekly_activity_summary_limit",
        "daily_activity_detailed" => "daily_activity_detailed_limit",
        "weekly_activity_detailed" => "weekly_activity_detailed_limit",
        other => other,
    };
    format!("usage_quotas.{param}")
}

/// Default limits when config has no value for a counter type.
///
/// Tier-keyed counters resolve through [`TierQuotaConfig::for_tier`] so
/// Starter / Professional / Enterprise defaults stay in lockstep with
/// the single source of truth in `pierre_core::models::tier_quota`.
/// Counter types not yet represented in [`TierQuotaConfig`] keep their
/// historical defaults so admin overrides remain the only knob.
#[must_use]
pub fn default_limit(counter_type: &str, tier: &UserTier) -> i64 {
    let q = TierQuotaConfig::for_tier(tier);
    match counter_type {
        "daily_messages" => q.daily_messages,
        "daily_tokens" => q.daily_tokens,
        "weekly_tokens" => q.weekly_tokens,
        "daily_tool_calls" => q.daily_tool_calls,
        "weekly_tool_calls" => q.weekly_tool_calls,
        "daily_conversations" => q.max_conversations_per_day,
        "conversation_messages" => q.max_messages_per_conversation,
        "daily_coach_messages" => q.max_messages_per_agent_per_day,
        "active_coaches" => q.max_active_agents,
        // Counter types we have not yet keyed to tier fall back to the
        // historical defaults; admins can override via admin_config.
        "weekly_messages" => 250,
        "weekly_activity_summary" => 500,
        "daily_activity_detailed" => 20,
        _ => 100,
    }
}

/// Compute the next reset time for a counter type
///
/// - `daily_*` → next midnight UTC
/// - `weekly_*` → next Sunday midnight UTC
fn next_reset_time(counter_type: &str) -> String {
    let now = Timestamp::now();

    let days_ahead = if counter_type.starts_with("weekly_") {
        match now.utc_date().weekday() {
            Weekday::Sun => 7,
            other => 7 - other.num_days_from_sunday(),
        }
    } else {
        1
    };

    let reset_date = (now + Elapsed::days(i64::from(days_ahead))).utc_date();
    format!("{reset_date}T00:00:00Z")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use dravr_tronc::dates::Timestamp;
    use pierre_config::admin_definitions::register_usage_quotas;
    use pierre_core::models::UserTier;

    use super::{counter_type_to_config_key, current_period, default_limit, LIFETIME_PERIOD};

    #[test]
    fn the_catalog_shows_the_caps_a_starter_account_without_an_override_gets() {
        let mut definitions = HashMap::new();
        register_usage_quotas(&mut definitions);
        for counter in [
            "daily_messages",
            "daily_tokens",
            "weekly_tokens",
            "daily_tool_calls",
            "weekly_tool_calls",
        ] {
            let key = counter_type_to_config_key(counter);
            let shown = definitions
                .get(&key)
                .and_then(|definition| definition.default_value.as_i64());
            assert_eq!(
                shown,
                Some(default_limit(counter, &UserTier::Starter)),
                "catalog bug: the admin console shows {key}'s default as the current value, so it must be the cap a Starter account with no override is held to"
            );
        }
    }

    #[test]
    fn the_daily_tool_call_description_names_the_cap_each_tier_is_held_to() {
        let mut definitions = HashMap::new();
        register_usage_quotas(&mut definitions);
        let key = counter_type_to_config_key("daily_tool_calls");
        let description = definitions
            .get(&key)
            .map_or("", |definition| definition.description.as_str());
        // The sentence after the list says when Starter has another's cap.
        let description = description
            .rsplit_once(". ")
            .map_or(description, |(list, _)| list);
        for tier in UserTier::ALL {
            let name = tier.display_name();
            let limit = default_limit("daily_tool_calls", &tier);
            let cap = if limit == i64::MAX {
                "none".to_owned()
            } else {
                limit.to_string()
            };
            let named = format!("{name} {cap}");
            // Each item must end on the cap, so "Professional 200" cannot pass
            // on a description that names "Professional 2000".
            assert!(
                description
                    .split(", ")
                    .any(|item| item.ends_with(named.as_str())),
                "catalog bug: {key}'s description must name \"{named}\", the cap a {name} account with no override is held to; it reads: {description}"
            );
        }
    }

    #[test]
    fn a_conversation_message_counter_resets_each_utc_day() {
        // carnet#2100: max_messages_per_conversation is a daily cap. Its
        // counter must keep today's period, never the lifetime one, or Home's
        // one long conversation would close for good once the cap is reached.
        let before = Timestamp::now().utc_date().to_string();
        let period = current_period("conversation_messages:3f2b6c1e-conversation");
        let after = Timestamp::now().utc_date().to_string();
        assert!(
            period == before || period == after,
            "quota bug: the per-conversation message counter must reset each UTC day, so its period is today's date ({before}); got {period}"
        );
        assert_eq!(
            current_period("lifetime_rows:grant"),
            LIFETIME_PERIOD,
            "quota bug: a lifetime_ counter keeps one period for ever, which is what the per-conversation counter must not do"
        );
    }
}
