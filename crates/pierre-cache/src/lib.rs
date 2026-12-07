// ABOUTME: Cache abstraction layer for API response caching with tenant isolation
// ABOUTME: Pluggable backend support (in-memory, Redis) following DatabaseProvider pattern
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pierre Cache Layer
//!
//! Provides a pluggable cache abstraction with support for in-memory (LRU) and Redis
//! backends.  The crate re-exports `pierre_core` modules so that moved files can keep
//! `use crate::errors::*` unchanged.
//!
//! ## Feature flags
//!
//! * **`redis`** — enables the Redis-backed cache implementation.

#![deny(unsafe_code)]

// Re-export pierre-core modules so `crate::errors`, `crate::models`, `crate::constants`
// resolve inside this crate (same pattern as pierre-providers / pierre-llm).
pub use pierre_core::constants;
pub use pierre_core::errors;
pub use pierre_core::models;

/// In-memory cache implementation
pub mod memory;

/// Redis cache implementation (requires `redis` feature)
#[cfg(feature = "redis")]
pub mod redis_backend;

/// URL redaction utility for safe logging of connection strings
pub mod redaction;

/// Redis connection and retry configuration
pub mod redis_config;

/// Unified `Cache` wrapper dispatching to in-memory or Redis backends
mod cache;

pub use cache::Cache;

use constants::cache::{
    DEFAULT_CACHE_MAX_ENTRIES, DEFAULT_CLEANUP_INTERVAL_SECS, TTL_ACTIVITY_LIST_SECS,
    TTL_PROFILE_SECS, TTL_PROVIDER_ROSTER_SECS,
};
use errors::AppResult;
use models::TenantId;
use redis_config::RedisConnectionConfig;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;
use uuid::Uuid;

/// How long a last-known copy of a provider read is kept (30 days): long
/// enough to stand in through a provider outage or a lapsed session, short
/// enough that what it serves is never older than a month.
pub const TTL_LAST_KNOWN_SECS: u64 = 30 * 24 * 60 * 60;

/// How long the drawable line of a discovered or composed route stays
/// addressable by its `route_ref` (24 hours).
///
/// The same day the route search that found the line caches its candidates
/// for: a ref outliving the search could be drawn from a line the search no
/// longer returns, and one expiring sooner would leave a map the coach drew
/// this morning unredrawable by lunch.
const TTL_DISCOVERED_ROUTE_SECS: u64 = 86_400;

/// Cache provider trait for pluggable backend implementations
///
/// Provides a storage-agnostic interface for caching API responses with
/// tenant-isolated keys and configurable TTLs. Implementations include
/// an in-memory LRU cache ([`memory::MemoryCache`]) and an optional
/// Redis-backed cache (requires the `redis` feature).
///
/// # Usage
///
/// ```rust,no_run
/// use pierre_cache::{CacheProvider, CacheConfig, CacheKey, CacheResource};
/// use pierre_cache::memory::InMemoryCache;
/// use pierre_core::models::TenantId;
/// use std::time::Duration;
/// use uuid::Uuid;
///
/// # async fn example() -> pierre_core::errors::AppResult<()> {
/// let cache = InMemoryCache::new(CacheConfig::default()).await?;
///
/// let key = CacheKey::new(
///     TenantId::generate(),
///     Uuid::new_v4(),
///     "strava".to_owned(),
///     CacheResource::AthleteProfile,
/// );
///
/// // Store a value with 1-hour TTL
/// cache.set(&key, &"cached_data", Duration::from_hours(1)).await?;
///
/// // Retrieve the value
/// let value: Option<String> = cache.get(&key).await?;
/// # Ok(())
/// # }
/// ```
#[async_trait::async_trait]
pub trait CacheProvider: Send + Sync + Clone {
    /// Create cache instance with configuration
    ///
    /// # Errors
    ///
    /// Returns an error if cache initialization fails
    async fn new(config: CacheConfig) -> AppResult<Self>
    where
        Self: Sized;

    /// Store value in cache with TTL
    ///
    /// # Errors
    ///
    /// Returns an error if serialization or storage fails
    async fn set<T: Serialize + Send + Sync>(
        &self,
        key: &CacheKey,
        value: &T,
        ttl: Duration,
    ) -> AppResult<()>;

    /// Store `value` at `key` for `ttl` only when no live entry is there.
    ///
    /// Returns `true` when this call stored it and `false` when a live entry
    /// already held the key, which is left untouched. The test and the write
    /// are one atomic step in every backend (`SET NX EX` on Redis, one write
    /// guard in memory), so of two concurrent callers exactly one stores:
    /// what a one-time token's replay memory needs.
    ///
    /// # Errors
    ///
    /// Returns an error if serialization fails or the backend cannot be reached
    async fn set_if_absent<T: Serialize + Send + Sync>(
        &self,
        key: &CacheKey,
        value: &T,
        ttl: Duration,
    ) -> AppResult<bool>;

    /// Retrieve value from cache
    ///
    /// # Errors
    ///
    /// Returns an error if deserialization fails
    async fn get<T: for<'de> Deserialize<'de>>(&self, key: &CacheKey) -> AppResult<Option<T>>;

    /// Remove single cache entry
    ///
    /// # Errors
    ///
    /// Returns an error if invalidation fails
    async fn invalidate(&self, key: &CacheKey) -> AppResult<()>;

    /// Remove all cache entries matching pattern (e.g., "tenant:*:strava:*")
    ///
    /// # Errors
    ///
    /// Returns an error if pattern invalidation fails
    async fn invalidate_pattern(&self, pattern: &str) -> AppResult<u64>;

    /// Check if key exists in cache
    ///
    /// # Errors
    ///
    /// Returns an error if existence check fails
    async fn exists(&self, key: &CacheKey) -> AppResult<bool>;

    /// Get remaining TTL for key
    ///
    /// # Errors
    ///
    /// Returns an error if TTL check fails
    async fn ttl(&self, key: &CacheKey) -> AppResult<Option<Duration>>;

    /// Count one hit against the fixed window counted at `key`.
    ///
    /// The first hit creates the counter to live for `window`; later hits
    /// increment it without extending that lifetime, so the window closes
    /// `window` after its first hit and the next hit opens a fresh one. The
    /// increment and the expiry are one atomic step in every backend, so on
    /// Redis every process sharing the instance counts into the same window
    /// and no concurrent hit is lost.
    ///
    /// # Errors
    ///
    /// Returns an error if the backend cannot be reached, or if `key` holds a
    /// value that is not a window counter
    async fn count_in_window(&self, key: &CacheKey, window: Duration) -> AppResult<WindowCount>;

    /// Take back one hit counted by [`Self::count_in_window`] at `key`.
    ///
    /// The window keeps its lifetime, and its count never goes below zero: a
    /// window that has already closed (or never opened) is left absent. The
    /// read and the decrement are one atomic step in every backend.
    ///
    /// # Errors
    ///
    /// Returns an error if the backend cannot be reached, or if `key` holds a
    /// value that is not a window counter
    async fn uncount_in_window(&self, key: &CacheKey) -> AppResult<()>;

    /// Verify cache backend is healthy
    ///
    /// # Errors
    ///
    /// Returns an error if health check fails
    async fn health_check(&self) -> AppResult<()>;

    /// Clear all cache entries (for testing/admin)
    ///
    /// # Errors
    ///
    /// Returns an error if clear operation fails
    async fn clear_all(&self) -> AppResult<()>;
}

/// A fixed window's count once one more hit is counted, as
/// [`CacheProvider::count_in_window`] reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowCount {
    /// Hits counted in the window, this one included
    pub hits: u64,
    /// Time left before the window closes and its count starts over
    pub resets_in: Duration,
}

/// Cache configuration
#[derive(Debug, Clone)]
pub struct CacheConfig {
    /// Maximum number of entries (for in-memory cache)
    pub max_entries: usize,
    /// Redis connection URL (for Redis cache); it may carry a password, so
    /// Debug prints a redaction
    pub redis_url: Option<SecretString>,
    /// Cleanup interval for expired entries
    pub cleanup_interval: Duration,
    /// Enable background cleanup task (should be false in tests to avoid runtime conflicts)
    pub enable_background_cleanup: bool,
    /// Redis connection and retry configuration
    pub redis_connection: RedisConnectionConfig,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_CACHE_MAX_ENTRIES,
            redis_url: None,
            cleanup_interval: Duration::from_secs(DEFAULT_CLEANUP_INTERVAL_SECS),
            // Default to enabled - production code should use background cleanup
            // Tests can explicitly disable by setting to false
            enable_background_cleanup: true,
            redis_connection: RedisConnectionConfig::default(),
        }
    }
}

/// Structured cache key with tenant and user isolation
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    /// Tenant ID for multi-tenant isolation
    pub tenant_id: TenantId,
    /// User ID for per-user isolation
    pub user_id: Uuid,
    /// OAuth provider name
    pub provider: String,
    /// Specific resource being cached
    pub resource: CacheResource,
}

impl CacheKey {
    /// Create cache key
    #[must_use]
    pub const fn new(
        tenant_id: TenantId,
        user_id: Uuid,
        provider: String,
        resource: CacheResource,
    ) -> Self {
        Self {
            tenant_id,
            user_id,
            provider,
            resource,
        }
    }

    /// Create pattern for invalidating all entries for a user
    #[must_use]
    pub fn user_pattern(tenant_id: TenantId, user_id: Uuid, provider: &str) -> String {
        format!("tenant:{tenant_id}:user:{user_id}:provider:{provider}:*")
    }

    /// Create pattern for invalidating every entry of one user, in every
    /// tenant and for every provider.
    ///
    /// ISOLATION EXEMPTION: the pattern spans tenants on purpose. It serves
    /// only the deletion of the account itself and its reset, each of which
    /// removes the user's rows from every tenant at once; the user id is the
    /// whole scope.
    #[must_use]
    pub fn every_entry_of_user(user_id: Uuid) -> String {
        format!("tenant:*:user:{user_id}:*")
    }

    /// Create pattern for invalidating all entries for a tenant
    #[must_use]
    pub fn tenant_pattern(tenant_id: TenantId, provider: &str) -> String {
        format!("tenant:{tenant_id}:*:provider:{provider}:*")
    }
}

impl fmt::Display for CacheKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "tenant:{}:user:{}:provider:{}:{}",
            self.tenant_id, self.user_id, self.provider, self.resource
        )
    }
}

/// Cache resource types with specific parameters
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CacheResource {
    /// Athlete profile (24h TTL)
    AthleteProfile,
    /// Activity list with pagination and optional time/sport filters (1 h TTL)
    ActivityList {
        /// Page number for pagination
        page: u32,
        /// Items per page
        per_page: u32,
        /// Optional Unix timestamp (seconds) - return activities before this time
        before: Option<i64>,
        /// Optional Unix timestamp (seconds) - return activities after this time
        after: Option<i64>,
        /// Optional sport type filter (e.g., "run", "ride") for server-side filtering
        sport_type: Option<String>,
    },
    /// The athletes a coach account coaches on the provider, as the provider's
    /// roster reports them (10 min TTL). Keyed by the coach's own tenant and
    /// user, so one coach's roster never answers for another's. The key
    /// carries the roster shape's version (`_v2`: each athlete with the
    /// coach's access and private wellness fields), so a roster cached in an
    /// older shape is never served as one that reports them.
    ProviderRoster,
    /// The session-read login flow an athlete has parked on the service,
    /// awaiting its OTP/2FA continuation. Shared rather than process-local so a
    /// continuation reaches the flow whichever pod it lands on. TTL is
    /// caller-specified because it has to track the service's own
    /// deployed pending-login window (`DRAVR_SCIOTTE_PENDING_LOGIN_TTL`),
    /// a knob this crate has no visibility into — so `recommended_ttl` returns
    /// 0 for it, as it does for [`CacheResource::Custom`].
    SciotteLoginFlow,
    /// The continuation running on an athlete's parked sign-in, or the
    /// connection it ended with. Shared rather than process-local because the
    /// step and the poll that meets it land on whichever pods serve them. TTL
    /// is caller-specified, so `recommended_ttl` returns 0 for it.
    SciotteLoginStep,
    /// A sign-in attempt its window cancelled, refused from then on. Shared
    /// rather than process-local because the cancel and the steps it refuses
    /// land on whichever pods serve them. TTL is caller-specified, so
    /// `recommended_ttl` returns 0 for it.
    SciotteLoginCancel {
        /// The attempt id the window minted, letters, digits and hyphens.
        attempt_id: String,
    },
    /// The provider refusals one athlete's sign-ins met in the current
    /// window, a [`CacheProvider::count_in_window`] counter keyed under the
    /// user-facing provider (`garmin` for both of its backends). Shared so
    /// every pod counts into one window. TTL is the window the caller counts
    /// in, so `recommended_ttl` returns 0 for it.
    SignInRefusals,
    /// The last provider refusal of one athlete's sign-in, keyed under the
    /// user-facing provider: when it happened and what the ops log said of
    /// it, masked. The follow-up queued for that refusal reads it to know it
    /// is still the latest. TTL is caller-specified, so `recommended_ttl`
    /// returns 0 for it.
    SignInLastRefusal,
    /// The drawable line of a route found by route discovery or composed from
    /// such routes, addressed by its `route_ref` (24 h TTL). Shared rather than
    /// process-local because the line is stored by the tool call that found
    /// the route and read back by whichever pod draws the chat map naming it.
    DiscoveredRoute {
        /// The route's content-derived reference, `rt_` and 16 hex digits.
        route_ref: String,
    },
    /// The athlete profile as last read live, kept after its 24 h entry lapses
    /// ([`TTL_LAST_KNOWN_SECS`]). A read that cannot reach the provider
    /// within its budget serves this, saying when it was synced, rather than
    /// failing the call.
    LastKnownAthleteProfile,
    /// General-purpose keyed resource for non-domain uses (nonces, rate limits, etc.).
    /// TTL is caller-specified — `recommended_ttl` returns 0 for this variant.
    Custom(String),
}

impl CacheResource {
    /// Get recommended TTL for this resource type
    #[must_use]
    pub const fn recommended_ttl(&self) -> Duration {
        match self {
            Self::AthleteProfile => Duration::from_secs(TTL_PROFILE_SECS),
            Self::ActivityList { .. } => Duration::from_secs(TTL_ACTIVITY_LIST_SECS),
            Self::ProviderRoster => Duration::from_secs(TTL_PROVIDER_ROSTER_SECS),
            Self::DiscoveredRoute { .. } => Duration::from_secs(TTL_DISCOVERED_ROUTE_SECS),
            Self::LastKnownAthleteProfile => Duration::from_secs(TTL_LAST_KNOWN_SECS),
            Self::SciotteLoginFlow
            | Self::SciotteLoginStep
            | Self::SciotteLoginCancel { .. }
            | Self::SignInRefusals
            | Self::SignInLastRefusal
            | Self::Custom(_) => Duration::ZERO,
        }
    }
}

impl fmt::Display for CacheResource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AthleteProfile => write!(f, "athlete_profile"),
            Self::ActivityList {
                page,
                per_page,
                before,
                after,
                sport_type,
            } => {
                let before_str = before.map_or(String::new(), |t| format!(":before:{t}"));
                let after_str = after.map_or(String::new(), |t| format!(":after:{t}"));
                let sport_str = sport_type
                    .as_ref()
                    .map_or(String::new(), |s| format!(":sport:{s}"));
                write!(
                    f,
                    "activity_list:page:{page}:per_page:{per_page}{before_str}{after_str}{sport_str}"
                )
            }
            Self::ProviderRoster => write!(f, "provider_roster_v2"),
            Self::SciotteLoginFlow => write!(f, "sciotte_login_flow"),
            Self::SciotteLoginStep => write!(f, "sciotte_login_step"),
            Self::SciotteLoginCancel { attempt_id } => {
                write!(f, "sciotte_login_cancel:{attempt_id}")
            }
            Self::SignInRefusals => write!(f, "sign_in_refusals"),
            Self::SignInLastRefusal => write!(f, "sign_in_last_refusal"),
            Self::DiscoveredRoute { route_ref } => write!(f, "discovered_route:{route_ref}"),
            Self::LastKnownAthleteProfile => write!(f, "last_known_athlete_profile"),
            Self::Custom(ref key) => write!(f, "custom:{key}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A route's line is addressed by its ref alone under the athlete's own
    /// key.
    #[test]
    fn a_discovered_route_keys_by_its_ref_under_the_athlete() {
        let tenant_id = TenantId::generate();
        let user_id = Uuid::new_v4();
        let resource = CacheResource::DiscoveredRoute {
            route_ref: "rt_0123456789abcdef".to_owned(),
        };
        assert_eq!(resource.to_string(), "discovered_route:rt_0123456789abcdef");
        assert_eq!(
            CacheKey::new(tenant_id, user_id, "osm".to_owned(), resource).to_string(),
            format!(
                "tenant:{tenant_id}:user:{user_id}:provider:osm:discovered_route:rt_0123456789abcdef"
            )
        );
    }

    #[test]
    fn a_redis_url_never_prints_its_password() {
        let config = CacheConfig {
            redis_url: Some(SecretString::from(
                "redis://cache:redis-pass-91f3@cache.internal:6379",
            )),
            ..CacheConfig::default()
        };
        let printed = format!("{config:?}");
        assert!(!printed.contains("redis-pass-91f3"), "{printed}");
        assert!(!printed.contains("cache.internal"), "{printed}");
        assert!(
            printed.contains("redis_url: Some(SecretBox<str>([REDACTED]))"),
            "{printed}"
        );
    }
}
