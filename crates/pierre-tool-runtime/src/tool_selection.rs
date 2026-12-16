// ABOUTME: Tool selection service for per-tenant MCP tool filtering
// ABOUTME: Computes effective tool list combining global disabling, plan restrictions, and tenant overrides
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Per-tenant tool selection — combines global env-driven disabling, plan
//! restrictions, and admin-configured per-tenant overrides into a single
//! [`EffectiveTool`] list backed by an LRU cache.

use lru::LruCache;
use pierre_config::tool_selection::ToolSelectionConfig;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::TenantId;
use pierre_core::models::{
    CategorySummary, EffectiveTool, Tenant, TenantPlan, TenantToolOverride,
    ToolAvailabilitySummary, ToolCatalogEntry, ToolCategory, ToolEnablementSource,
};
use pierre_database::repositories::UserToolOverrideRepository;
use pierre_database::{AuthRepos, RepositoryRegistry, UsageRepos};
use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::{debug, error, info};
use uuid::Uuid;

/// Cache size for tenant tool configurations (1000 tenants max)
const CACHE_SIZE: NonZeroUsize = NonZeroUsize::new(1000).unwrap(); // Safe: static data - compile-time const

/// Cache entry for effective tools per tenant
struct CacheEntry {
    tools: Vec<EffectiveTool>,
    cached_at: Instant,
}

/// A tenant's tools as one read of the database gives them.
struct ComputedTools {
    tools: Vec<EffectiveTool>,
    /// Whether the list may be served again without another read.
    cacheable: bool,
}

/// What looking a tenant up says about its plan.
#[derive(Debug, PartialEq, Eq)]
struct PlanRead {
    plan: TenantPlan,
    /// False when the tenant's row could not be read, so the plan is only
    /// this call's.
    settled: bool,
}

impl PlanRead {
    /// Read the plan off a tenant lookup. A plan that is missing, unreadable
    /// or not one we know is Starter: an error never unlocks a tool.
    fn from_lookup(tenant_id: TenantId, lookup: AppResult<Tenant>) -> Self {
        let (plan, settled) = match lookup {
            Ok(tenant) => match TenantPlan::from_str(&tenant.plan) {
                Ok(plan) => (plan, true),
                Err(e) => {
                    error!(tenant_id = %tenant_id, error = %e, "tenant holds no known plan; Starter tools apply");
                    (TenantPlan::Starter, true)
                }
            },
            Err(e) if e.code == ErrorCode::ResourceNotFound => {
                debug!("Tenant {tenant_id} not found; Starter tools apply");
                (TenantPlan::Starter, true)
            }
            Err(e) => {
                error!(tenant_id = %tenant_id, error = %e, "tenant plan could not be read; Starter tools apply");
                (TenantPlan::Starter, false)
            }
        };
        Self { plan, settled }
    }
}

/// Service for computing and caching effective tool lists per tenant
///
/// The service applies tool enablement in the following precedence order:
/// 1. **Global Disabled** (`PIERRE_DISABLED_TOOLS`) - Highest priority
/// 2. **User Override** (`user_tool_overrides`) - Per-user admin allow/deny
/// 3. **Plan Restriction** - Tools require minimum plan level
/// 4. **Tenant Override** - Admin-configured per-tenant settings
/// 5. **Catalog Default** - Default enablement from `tool_catalog` table
///
/// Rungs 1, 3, 4, 5 are computed per tenant and cached (5-minute TTL); the
/// User Override rung is applied as a per-request overlay by the `*_for_user`
/// methods, so admin changes to a user's tools take effect immediately.
pub struct ToolSelectionService {
    /// Auth-domain view used by the plan-restriction layer to look up the
    /// tenant's subscription plan via `repos.tenants.get_by_id`.
    auth: AuthRepos,
    /// Usage-domain view used by the tenant-override layer to read
    /// `repos.tool_selection.list_tenant_overrides`.
    usage: UsageRepos,
    /// Per-user tool override repository (the User Override rung). Fetched per
    /// request as an overlay on top of the cached tenant computation, so it is
    /// never stale — it deliberately does NOT enter the tenant cache.
    user_tool_overrides: Arc<dyn UserToolOverrideRepository>,
    cache: Arc<RwLock<LruCache<TenantId, CacheEntry>>>,
    cache_ttl: Duration,
    /// Global tool selection configuration from environment
    config: ToolSelectionConfig,
}

impl fmt::Debug for ToolSelectionService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolSelectionService")
            .field("cache_ttl", &self.cache_ttl)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl ToolSelectionService {
    /// Create a new `ToolSelectionService` with the given database connection
    ///
    /// Loads tool selection configuration from environment variables.
    ///
    /// Takes the full `RepositoryRegistry` because the service narrows
    /// internally to two views — `AuthRepos` (plan lookup via
    /// `tenants.get_by_id`) and `UsageRepos` (`tool_selection` reads /
    /// writes). The narrowing is at the field, not the param.
    #[must_use]
    pub fn new(repos: &Arc<RepositoryRegistry>) -> Self {
        let config = ToolSelectionConfig::from_env();
        Self::with_config(repos, config)
    }

    /// Create a new `ToolSelectionService` with explicit configuration
    ///
    /// This constructor is useful for testing or when configuration
    /// should be managed externally.
    #[must_use]
    pub fn with_config(repos: &Arc<RepositoryRegistry>, config: ToolSelectionConfig) -> Self {
        if config.has_disabled_tools() {
            info!(
                "Tool selection initialized with {} globally disabled tools: {:?}",
                config.disabled_count(),
                config.disabled_tools()
            );
        }

        Self {
            auth: repos.auth_repos(),
            usage: repos.usage_repos(),
            user_tool_overrides: repos.user_tool_overrides.clone(),
            cache: Arc::new(RwLock::new(LruCache::new(CACHE_SIZE))),
            cache_ttl: Duration::from_mins(5),
            config,
        }
    }

    /// Create a new `ToolSelectionService` with custom cache TTL
    #[must_use]
    pub fn with_ttl(repos: &Arc<RepositoryRegistry>, cache_ttl: Duration) -> Self {
        let config = ToolSelectionConfig::from_env();
        Self {
            auth: repos.auth_repos(),
            usage: repos.usage_repos(),
            user_tool_overrides: repos.user_tool_overrides.clone(),
            cache: Arc::new(RwLock::new(LruCache::new(CACHE_SIZE))),
            cache_ttl,
            config,
        }
    }

    /// Get the list of globally disabled tool names
    ///
    /// Returns an empty vector if no tools are globally disabled.
    #[must_use]
    pub fn get_globally_disabled_tools(&self) -> Vec<String> {
        self.config.disabled_tools().iter().cloned().collect()
    }

    /// Check if any tools are globally disabled
    #[must_use]
    pub fn has_globally_disabled_tools(&self) -> bool {
        self.config.has_disabled_tools()
    }

    /// Get effective tools for a tenant (uses cache if available)
    ///
    /// # Errors
    ///
    /// Returns an error if database operations fail
    pub async fn get_effective_tools(&self, tenant_id: TenantId) -> AppResult<Vec<EffectiveTool>> {
        // Check cache first
        {
            let cache = self.cache.read().await;
            if let Some(entry) = cache.peek(&tenant_id) {
                if entry.cached_at.elapsed() < self.cache_ttl {
                    debug!("Tool selection cache hit for tenant {tenant_id}");
                    return Ok(entry.tools.clone());
                }
            }
        }

        // Cache miss - compute effective tools
        debug!("Tool selection cache miss for tenant {tenant_id}");
        let ComputedTools { tools, cacheable } = self.compute_effective_tools(tenant_id).await?;

        // Update cache
        if cacheable {
            let mut cache = self.cache.write().await;
            cache.put(
                tenant_id,
                CacheEntry {
                    tools: tools.clone(),
                    cached_at: Instant::now(),
                },
            );
        }

        Ok(tools)
    }

    /// Get only enabled tools for a tenant (for `tools/list` endpoint)
    ///
    /// # Errors
    ///
    /// Returns an error if database operations fail
    pub async fn get_enabled_tools(&self, tenant_id: TenantId) -> AppResult<Vec<EffectiveTool>> {
        let all_tools = self.get_effective_tools(tenant_id).await?;
        Ok(all_tools.into_iter().filter(|t| t.is_enabled).collect())
    }

    /// Get effective tools for a user within a tenant.
    ///
    /// Starts from the cached per-tenant computation ([`Self::get_effective_tools`])
    /// and overlays the user's per-user overrides on top: a user override wins
    /// over plan restriction, tenant override, and catalog default, but a
    /// globally-disabled tool stays off. The overlay is fetched fresh per call
    /// (a small indexed query) so admin changes take effect immediately.
    ///
    /// # Errors
    ///
    /// Returns an error if database operations fail.
    pub async fn get_effective_tools_for_user(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
    ) -> AppResult<Vec<EffectiveTool>> {
        let tenant_tools = self.get_effective_tools(tenant_id).await?;
        let overlay = self.user_override_map(user_id).await?;
        Ok(Self::apply_user_overrides(tenant_tools, &overlay))
    }

    /// Get only the enabled tools for a user within a tenant (for `tools/list`).
    ///
    /// # Errors
    ///
    /// Returns an error if database operations fail.
    pub async fn get_enabled_tools_for_user(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
    ) -> AppResult<Vec<EffectiveTool>> {
        let all = self
            .get_effective_tools_for_user(tenant_id, user_id)
            .await?;
        Ok(all.into_iter().filter(|t| t.is_enabled).collect())
    }

    /// Check whether a specific tool is enabled for a user within a tenant.
    ///
    /// Precedence: global-disabled → per-user override → tenant decision
    /// (plan / tenant override / catalog default).
    ///
    /// # Errors
    ///
    /// Returns an error if database operations fail.
    pub async fn is_tool_enabled_for_user(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        tool_name: &str,
    ) -> AppResult<bool> {
        // Global disabled is immovable and wins over any user override.
        if self.config.is_globally_disabled(tool_name) {
            return Ok(false);
        }
        // A per-user override wins over the tenant decision.
        if let Some(ov) = self.user_tool_overrides.get(user_id, tool_name).await? {
            return Ok(ov.is_enabled);
        }
        // No user override — defer to the tenant-level decision.
        self.is_tool_enabled(tenant_id, tool_name).await
    }

    /// Load a user's tool overrides as a `tool_name -> is_enabled` overlay map.
    async fn user_override_map(&self, user_id: Uuid) -> AppResult<HashMap<String, bool>> {
        let overrides = self.user_tool_overrides.list_for_user(user_id).await?;
        Ok(overrides
            .into_iter()
            .map(|o| (o.tool_name, o.is_enabled))
            .collect())
    }

    /// Overlay per-user overrides onto a computed tenant tool list.
    ///
    /// A user override replaces the enablement + source of a tool unless the
    /// tool is [`ToolEnablementSource::GlobalDisabled`], which is immovable.
    fn apply_user_overrides(
        tools: Vec<EffectiveTool>,
        overlay: &HashMap<String, bool>,
    ) -> Vec<EffectiveTool> {
        if overlay.is_empty() {
            return tools;
        }
        tools
            .into_iter()
            .map(|mut tool| {
                if tool.source != ToolEnablementSource::GlobalDisabled {
                    if let Some(&is_enabled) = overlay.get(&tool.tool_name) {
                        tool.is_enabled = is_enabled;
                        tool.source = ToolEnablementSource::UserOverride;
                    }
                }
                tool
            })
            .collect()
    }

    /// Check if a specific tool is enabled for a tenant
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The tool doesn't exist in the catalog
    /// - Database operations fail
    pub async fn is_tool_enabled(&self, tenant_id: TenantId, tool_name: &str) -> AppResult<bool> {
        // Check global disabled first (highest precedence)
        if self.config.is_globally_disabled(tool_name) {
            return Ok(false);
        }

        // Optimized path: check if we have cached data
        {
            let cache = self.cache.read().await;
            if let Some(entry) = cache.peek(&tenant_id) {
                if entry.cached_at.elapsed() < self.cache_ttl {
                    return Ok(entry
                        .tools
                        .iter()
                        .any(|t| t.tool_name == tool_name && t.is_enabled));
                }
            }
        }

        // Cache miss - fetch just what we need for this tool
        let catalog_entry = self
            .usage
            .tool_selection
            .get_tool_catalog_entry(tool_name)
            .await?
            .ok_or_else(|| AppError::not_found(format!("Tool '{tool_name}'")))?;

        let tenant_plan = self.tenant_plan(tenant_id).await.plan;

        // Check plan restriction
        if !tenant_plan.meets_minimum(&catalog_entry.min_plan) {
            return Ok(false);
        }

        // Check tenant override. A failed read is returned: the row it would
        // have found can be an admin turning the tool off.
        if let Some(override_entry) = self
            .usage
            .tool_selection
            .get_override(tenant_id, tool_name)
            .await?
        {
            return Ok(override_entry.is_enabled);
        }

        // Fall back to catalog default
        Ok(catalog_entry.is_enabled_by_default)
    }

    /// Set a tool override for a tenant (admin operation)
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The tool doesn't exist in the catalog
    /// - Database operations fail
    pub async fn set_tool_override(
        &self,
        tenant_id: TenantId,
        tool_name: &str,
        is_enabled: bool,
        admin_user_id: Uuid,
        reason: Option<String>,
    ) -> AppResult<TenantToolOverride> {
        // Validate tool exists
        self.usage
            .tool_selection
            .get_tool_catalog_entry(tool_name)
            .await?
            .ok_or_else(|| AppError::not_found(format!("Tool '{tool_name}'")))?;

        // Upsert override
        let override_entry = self
            .usage
            .tool_selection
            .upsert_override(
                tenant_id,
                tool_name,
                is_enabled,
                Some(admin_user_id),
                reason,
            )
            .await?;

        // Invalidate cache
        self.invalidate_tenant(tenant_id).await;

        Ok(override_entry)
    }

    /// Remove a tool override (revert to catalog default)
    ///
    /// # Errors
    ///
    /// Returns an error if database operations fail
    pub async fn remove_tool_override(
        &self,
        tenant_id: TenantId,
        tool_name: &str,
    ) -> AppResult<bool> {
        let deleted = self
            .usage
            .tool_selection
            .delete_override(tenant_id, tool_name)
            .await?;

        // Invalidate cache
        self.invalidate_tenant(tenant_id).await;

        Ok(deleted)
    }

    /// Get tool availability summary for a tenant
    ///
    /// # Errors
    ///
    /// Returns an error if database operations fail
    pub async fn get_availability_summary(
        &self,
        tenant_id: TenantId,
    ) -> AppResult<ToolAvailabilitySummary> {
        let tools = self.get_effective_tools(tenant_id).await?;

        let total_tools = tools.len();
        let enabled_tools = tools.iter().filter(|t| t.is_enabled).count();
        let plan_restricted_tools = tools
            .iter()
            .filter(|t| t.source == ToolEnablementSource::PlanRestriction)
            .count();
        let overridden_tools = tools
            .iter()
            .filter(|t| t.source == ToolEnablementSource::TenantOverride)
            .count();
        let globally_disabled_count = tools
            .iter()
            .filter(|t| t.source == ToolEnablementSource::GlobalDisabled)
            .count();

        // Group by category
        let mut category_map: HashMap<ToolCategory, (usize, usize)> = HashMap::new();
        for tool in &tools {
            let entry = category_map.entry(tool.category).or_insert((0, 0));
            entry.0 += 1;
            if tool.is_enabled {
                entry.1 += 1;
            }
        }

        let by_category = category_map
            .into_iter()
            .map(|(category, (total, enabled))| CategorySummary {
                category,
                total,
                enabled,
            })
            .collect();

        Ok(ToolAvailabilitySummary {
            total_tools,
            enabled_tools,
            plan_restricted_tools,
            overridden_tools,
            globally_disabled_count,
            by_category,
        })
    }

    /// Invalidate cache for a specific tenant
    pub async fn invalidate_tenant(&self, tenant_id: TenantId) {
        self.cache.write().await.pop(&tenant_id);
        debug!("Invalidated tool selection cache for tenant {tenant_id}");
    }

    /// Compute effective tools for a tenant (no caching)
    ///
    /// The plan is [`Self::tenant_plan`]'s, so a tenant whose plan cannot be
    /// read gets the Starter tools. `cacheable` is false when the tenant's row
    /// could not be read: the next call reads it again.
    async fn compute_effective_tools(&self, tenant_id: TenantId) -> AppResult<ComputedTools> {
        let PlanRead {
            plan: tenant_plan,
            settled: cacheable,
        } = self.tenant_plan(tenant_id).await;

        let overrides: Vec<TenantToolOverride> =
            self.usage.tool_selection.get_overrides(tenant_id).await?;
        let override_map: HashMap<String, bool> = overrides
            .into_iter()
            .map(|o| (o.tool_name, o.is_enabled))
            .collect();

        // Load full catalog
        let catalog: Vec<ToolCatalogEntry> = self.usage.tool_selection.get_tool_catalog().await?;

        // Compute effective tools
        let tools = catalog
            .into_iter()
            .map(|entry| {
                let is_globally_disabled = self.config.is_globally_disabled(&entry.tool_name);
                let (is_enabled, source) = Self::compute_enablement(
                    &entry,
                    tenant_plan,
                    override_map.get(&entry.tool_name),
                    is_globally_disabled,
                );

                EffectiveTool {
                    tool_name: entry.tool_name,
                    display_name: entry.display_name,
                    description: entry.description,
                    category: entry.category,
                    is_enabled,
                    source,
                    min_plan: entry.min_plan,
                }
            })
            .collect();

        Ok(ComputedTools { tools, cacheable })
    }

    /// The plan that decides which tools `tenant_id` may use.
    async fn tenant_plan(&self, tenant_id: TenantId) -> PlanRead {
        PlanRead::from_lookup(tenant_id, self.auth.tenants.get_by_id(tenant_id).await)
    }

    /// Compute enablement state for a single tool
    ///
    /// Precedence order (highest to lowest):
    /// 1. Global disabled (`PIERRE_DISABLED_TOOLS`)
    /// 2. Plan restriction
    /// 3. Tenant override
    /// 4. Catalog default
    const fn compute_enablement(
        entry: &ToolCatalogEntry,
        tenant_plan: TenantPlan,
        override_value: Option<&bool>,
        is_globally_disabled: bool,
    ) -> (bool, ToolEnablementSource) {
        // Global disabled takes highest precedence
        if is_globally_disabled {
            return (false, ToolEnablementSource::GlobalDisabled);
        }

        // Plan restriction next
        if !tenant_plan.meets_minimum(&entry.min_plan) {
            return (false, ToolEnablementSource::PlanRestriction);
        }

        // Tenant override next
        if let Some(&is_enabled) = override_value {
            return (is_enabled, ToolEnablementSource::TenantOverride);
        }

        // Fall back to catalog default
        (entry.is_enabled_by_default, ToolEnablementSource::Default)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dravr_tronc::dates::Timestamp;

    fn tenant(plan: &str) -> Tenant {
        Tenant {
            id: TenantId::generate(),
            name: "Plan Read".to_owned(),
            slug: "plan-read".to_owned(),
            domain: None,
            plan: plan.to_owned(),
            owner_user_id: Uuid::new_v4(),
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    fn read(lookup: AppResult<Tenant>) -> PlanRead {
        PlanRead::from_lookup(TenantId::generate(), lookup)
    }

    #[test]
    fn a_stored_plan_is_the_plan() {
        for plan in [
            TenantPlan::Starter,
            TenantPlan::Professional,
            TenantPlan::Enterprise,
        ] {
            assert_eq!(
                read(Ok(tenant(plan.as_str()))),
                PlanRead {
                    plan,
                    settled: true
                },
                "bug: a tenant on {plan:?} was given another plan's tools"
            );
        }
    }

    #[test]
    fn a_plan_we_do_not_know_gives_starter_tools() {
        for plan in ["", "pro", "athlete_plus", "Enterprise", "platinum"] {
            assert_eq!(
                read(Ok(tenant(plan))),
                PlanRead {
                    plan: TenantPlan::Starter,
                    settled: true
                },
                "bug: the unknown plan {plan:?} unlocked tools"
            );
        }
    }

    #[test]
    fn a_missing_tenant_gives_starter_tools() {
        assert_eq!(
            read(Err(AppError::not_found("Tenant x"))),
            PlanRead {
                plan: TenantPlan::Starter,
                settled: true
            },
            "bug: a tenant that does not exist unlocked tools"
        );
    }

    #[test]
    fn a_failed_tenant_read_gives_starter_tools_for_that_call_only() {
        assert_eq!(
            read(Err(AppError::database("connection reset"))),
            PlanRead {
                plan: TenantPlan::Starter,
                settled: false
            },
            "bug: a failed read unlocked tools, or would hold a paying tenant on Starter from the cache"
        );
    }
}
