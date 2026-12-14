// ABOUTME: Repository trait definitions for the API/LLM/usage-counter accounting + LLM credentials domain
// ABOUTME: Split out of repositories.rs as part of Finding B (per-domain repository modules)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::admin::models::AdminConfigOverrideRow;
use pierre_core::errors::AppResult;

use pierre_core::models::usage::{
    DelegatedRead, InsertLlmUsage, LlmUsageAggregateRow, LlmUsageDailyRow, OutsideRead,
};
use pierre_core::models::{ApiKeyUsage, ApiKeyUsageStats, WindowUsage};
use pierre_core::models::{
    ConversationTurnId, JwtMonthlyUsage, JwtUsage, LlmUsageRecord, RequestLog, ToolUsage,
    UsageCounterRecord,
};
use pierre_core::models::{LlmCredentialRecord, LlmCredentialSummary, TenantId};
use uuid::Uuid;

/// Usage tracking and analytics repository
#[async_trait]
pub trait UsageRepository: Send + Sync {
    /// Record API key usage
    async fn record_api_key(&self, usage: &ApiKeyUsage) -> AppResult<()>;
    /// An API key's calls after `window_start` (its sliding rate-limit
    /// window) and the earliest of them
    async fn get_api_key_window_usage(
        &self,
        api_key_id: &str,
        window_start: Timestamp,
    ) -> AppResult<WindowUsage>;
    /// Get usage statistics for an API key
    async fn get_api_key_stats(
        &self,
        api_key_id: &str,
        start_date: Timestamp,
        end_date: Timestamp,
    ) -> AppResult<ApiKeyUsageStats>;
    /// Record JWT token usage for rate limiting and analytics
    async fn record_jwt_usage(&self, usage: &JwtUsage) -> AppResult<()>;
    /// The user's JWT requests this UTC month and the admin's monthly
    /// override for them, read in one statement: the inputs of the JWT
    /// request budget besides the tier
    async fn get_jwt_current_usage(&self, user_id: Uuid) -> AppResult<JwtMonthlyUsage>;
    /// The user's requests admitted under consent grant `client_grant_id`
    /// after `window_start` (the grant's hourly window) and the earliest of
    /// them: the input of the grant's request budget
    async fn get_grant_window_usage(
        &self,
        user_id: Uuid,
        client_grant_id: &str,
        window_start: Timestamp,
    ) -> AppResult<WindowUsage>;
    /// Admit one request under the consent grant `usage` names, of `limit`
    /// over the window after `window_start`: count the grant's requests in
    /// the window and record `usage` only when they are fewer than `limit`.
    ///
    /// The count and the write are one transaction, serialized per grant, so
    /// requests arriving together never all read the same count and pass:
    /// the window never holds more than `limit` admitted rows. Returns the
    /// window as it stood before this request; it was admitted when its
    /// count is below `limit`. A `usage` naming no grant is an error.
    async fn admit_grant_request(
        &self,
        usage: &JwtUsage,
        limit: u32,
        window_start: Timestamp,
    ) -> AppResult<WindowUsage>;
    /// Get request logs with filtering options
    async fn get_request_logs(
        &self,
        user_id: Option<Uuid>,
        api_key_id: Option<&str>,
        start_time: Option<Timestamp>,
        end_time: Option<Timestamp>,
        status_filter: Option<&str>,
        tool_filter: Option<&str>,
    ) -> AppResult<Vec<RequestLog>>;
    /// Get top tools analysis for dashboard
    async fn get_top_tools_analysis(
        &self,
        user_id: Uuid,
        start_time: Timestamp,
        end_time: Timestamp,
    ) -> AppResult<Vec<ToolUsage>>;
    /// How many requests the user's API keys made in the window, on every
    /// endpoint. [`Self::get_top_tools_analysis`] only reads the busiest ten.
    async fn count_api_key_requests(
        &self,
        user_id: Uuid,
        start_time: Timestamp,
        end_time: Timestamp,
    ) -> AppResult<u64>;
}

/// Usage counter repository for rate limiting and quota enforcement
#[async_trait]
pub trait UsageCounterRepository: Send + Sync {
    /// Atomically increment a usage counter via upsert
    async fn increment_counter(
        &self,
        tenant_id: &str,
        user_id: &str,
        counter_key: &str,
        period: &str,
        amount: i64,
    ) -> AppResult<UsageCounterRecord>;

    /// Add one to a counter only while it holds fewer than `limit`, creating
    /// it at one when absent. Returns whether the increment landed.
    ///
    /// The check and the write are one statement, so callers racing for the
    /// last unit under `limit` — on one instance or several sharing the
    /// database — get it once between them, and the counter never passes
    /// `limit`. A `limit` below one takes nothing.
    async fn increment_counter_below(
        &self,
        tenant_id: &str,
        user_id: &str,
        counter_key: &str,
        period: &str,
        limit: i64,
    ) -> AppResult<bool>;

    /// Get the current value of a counter (returns 0 if not found)
    async fn get_counter(
        &self,
        tenant_id: &str,
        user_id: &str,
        counter_key: &str,
        period: &str,
    ) -> AppResult<UsageCounterRecord>;

    /// Delete counters older than the given period cutoff
    ///
    /// System-level housekeeping: intentionally operates across ALL tenants.
    /// Called only from background pruning tasks, not user-facing endpoints.
    async fn delete_old_counters(&self, period_before: &str) -> AppResult<u64>;
}

/// The rows an aggregate of `llm_usage` was summed over.
#[derive(Debug, Clone, Copy)]
pub enum LlmUsageScope<'scope> {
    /// Every tenant: the platform-wide path.
    AllTenants,
    /// One tenant, by its id.
    Tenant(&'scope str),
    /// One user in every tenant they belong to: the platform-wide path.
    User(&'scope str),
}

impl<'scope> LlmUsageScope<'scope> {
    /// The scope as the `(tenant_id, user_id)` pair a statement filters on,
    /// each `None` for "any".
    #[must_use]
    pub const fn filters(self) -> (Option<&'scope str>, Option<&'scope str>) {
        match self {
            Self::AllTenants => (None, None),
            Self::Tenant(tenant_id) => (Some(tenant_id), None),
            Self::User(user_id) => (None, Some(user_id)),
        }
    }
}

/// The summed calls of one aggregate row on one side of a model's prompt-size
/// threshold, from [`LlmUsageRepository::get_llm_usage_prompt_bands_since`].
#[derive(Debug, Clone)]
pub struct LlmUsagePromptBand {
    /// `true` for the calls whose prompt exceeded the threshold.
    pub long_prompt: bool,
    /// Their summed tokens.
    pub totals: LlmUsageAggregateRow,
}

/// LLM usage tracking repository for cost analysis and quota enforcement
#[async_trait]
pub trait LlmUsageRepository: Send + Sync {
    /// Insert a new LLM usage record
    async fn insert_llm_usage(&self, params: &InsertLlmUsage<'_>) -> AppResult<LlmUsageRecord>;

    /// Insert the row of a read an outside caller made, with what it read and
    /// through what (carnet#1543): a direct tool call an outside client made
    /// ([`InsertLlmUsage::for_direct_tool_call`]), or the summary of a turn of
    /// Dravr's agent an outside caller drove
    /// ([`InsertLlmUsage::for_turn_summary`]). The record the athlete's "who
    /// read my data" feed lists.
    async fn insert_delegated_usage(
        &self,
        params: &InsertLlmUsage<'_>,
        read: &DelegatedRead<'_>,
    ) -> AppResult<()>;

    /// The reads outside callers made of `user_id`'s own data under
    /// `tenant_id` (their tool calls and the agent turns they drove), made at
    /// or after `since`, newest first, at most `limit` (carnet#1543): only
    /// those that answered with a result, as a call that failed served
    /// nothing. A coach's or a peer's call reading them is not
    /// one of these: it is the caller's row, and the read is the athlete's
    /// `coach_data_reads` or `peer_data_reads` record.
    async fn list_outside_reads(
        &self,
        tenant_id: &str,
        user_id: &str,
        since: Timestamp,
        limit: u32,
    ) -> AppResult<Vec<OutsideRead>>;

    /// Query aggregated LLM usage grouped by `provider`, `model`, and
    /// `call_type`, of one tenant or, with `None`, of every tenant: the
    /// platform-wide path of the Analytics screen and the platform's cost today.
    /// Leaves out rows that are no LLM call.
    async fn get_llm_usage_aggregates(
        &self,
        tenant_id: Option<&str>,
        since: &str,
    ) -> AppResult<Vec<LlmUsageAggregateRow>>;

    /// Query daily LLM usage time series for consumption charts, of one tenant
    /// or, with `None`, of every tenant.
    async fn get_llm_usage_daily_series(
        &self,
        tenant_id: Option<&str>,
        since: &str,
    ) -> AppResult<Vec<LlmUsageDailyRow>>;

    /// Per-user variant of [`Self::get_llm_usage_aggregates`].
    /// Drives the admin `GET /api/admin/users/{id}/usage` endpoint
    /// so per-user billing surfaces (Usage tab, invoice preview)
    /// don't have to sum tenant aggregates client-side.
    async fn get_llm_usage_aggregates_by_user(
        &self,
        user_id: &str,
        since: &str,
    ) -> AppResult<Vec<LlmUsageAggregateRow>>;

    /// Per-user variant of [`Self::get_llm_usage_daily_series`].
    /// Drives the admin `GET /api/admin/users/{id}/cost-timeseries`
    /// endpoint that the Usage tab uses to render daily cost gauges.
    async fn get_llm_usage_daily_series_by_user(
        &self,
        user_id: &str,
        since: &str,
    ) -> AppResult<Vec<LlmUsageDailyRow>>;

    /// Get the most recent LLM usage records of one tenant or, with `None`,
    /// across all tenants (admin view)
    ///
    /// Returns the last `limit` LLM calls ordered by creation time descending,
    /// leaving out rows that are no LLM call (turn summaries, direct tool calls).
    /// Used by the admin real-time activity dashboard.
    async fn get_recent_llm_calls_admin(
        &self,
        tenant_id: Option<&str>,
        limit: i64,
    ) -> AppResult<Vec<LlmUsageRecord>>;

    /// [`Self::get_recent_llm_calls_admin`] for the calls made in `[start, end)`,
    /// of one tenant or, with `None`, of every tenant, newest first: the
    /// billing export of one month.
    async fn get_llm_calls_between(
        &self,
        tenant_id: Option<&str>,
        start: Timestamp,
        end: Timestamp,
        limit: i64,
    ) -> AppResult<Vec<LlmUsageRecord>>;

    /// Fetch the LLM usage rows of one tenant or, with `None`, of every tenant
    /// since `since` (RFC3339) that invoked at least one tool, for the
    /// tool-usage admin view. Per-tool aggregation is done in the handler (in
    /// Rust) so this stays backend-agnostic — no JSON SQL. Rows with no tools
    /// (`tools_called == "[]"`) are excluded.
    async fn get_tool_calls_since(
        &self,
        tenant_id: Option<TenantId>,
        since: &str,
    ) -> AppResult<Vec<LlmUsageRecord>>;

    /// The calls behind one aggregate row, read in the scope the row was summed
    /// over and summed per side of `above_prompt_tokens`: at most two rows, for
    /// a model whose price depends on each call's own prompt. Pricing reads
    /// these instead of every call, which grew with the window.
    async fn get_llm_usage_prompt_bands_since(
        &self,
        scope: LlmUsageScope<'_>,
        group: &LlmUsageAggregateRow,
        since: &str,
        above_prompt_tokens: i64,
    ) -> AppResult<Vec<LlmUsagePromptBand>>;

    /// What the calls `user_id` asked for at or after `since` cost the
    /// platform, in US dollars (carnet#2026): the user's own rows of athlete
    /// or coach origin, whoever's seat pays for them, leaving out calls that
    /// ran on the user's or tenant's own provider key, which the platform did
    /// not pay for, and the platform's own posts and background work. Zero
    /// when there are none. The fair-use ceiling of the alpha cohort reads it
    /// with `since` at the start of the UTC month, the month
    /// `llm_usage_monthly_cost` groups by.
    async fn sum_requested_cost_since(&self, user_id: Uuid, since: Timestamp) -> AppResult<f64>;

    /// Fetch every LLM usage record attributed to the given conversation
    /// turn, ordered by `created_at` ascending.
    ///
    /// Returns an empty vector when no rows match.
    async fn find_llm_usage_by_turn_id(
        &self,
        turn_id: ConversationTurnId,
    ) -> AppResult<Vec<LlmUsageRecord>>;

    /// The newest `limit` calls of `conversation_id` that `user_id` made under
    /// `tenant_id` and whose provider reported a prompt-cache split (a read or
    /// a write), newest first.
    ///
    /// What the conversation's prompt cache held before a turn, and what each
    /// of the turn's calls re-cached of it, is read from these: the quota
    /// charges a cache write only beyond the prefix already cached.
    async fn find_cached_calls_in_conversation(
        &self,
        tenant_id: &str,
        user_id: &str,
        conversation_id: &str,
        limit: i64,
    ) -> AppResult<Vec<LlmUsageRecord>>;
}

/// LLM credential management repository
#[async_trait]
pub trait LlmCredentialRepository: Send + Sync {
    /// Store LLM credentials (user-specific or tenant-level)
    async fn store_credentials(&self, record: &LlmCredentialRecord) -> AppResult<()>;
    /// Get LLM credentials for a specific provider
    async fn get_credentials(
        &self,
        tenant_id: TenantId,
        user_id: Option<Uuid>,
        provider: &str,
    ) -> AppResult<Option<LlmCredentialRecord>>;
    /// List all LLM credentials for a tenant (for admin UI)
    async fn list_credentials(&self, tenant_id: TenantId) -> AppResult<Vec<LlmCredentialSummary>>;
    /// Delete LLM credentials
    async fn delete_credentials(
        &self,
        tenant_id: TenantId,
        user_id: Option<Uuid>,
        provider: &str,
    ) -> AppResult<bool>;
    /// Get admin config override value by key (for system-wide LLM API keys)
    async fn get_admin_config_override(
        &self,
        config_key: &str,
        tenant_id: Option<TenantId>,
    ) -> AppResult<Option<String>>;

    /// List every `admin_config_overrides` row for a given category.
    /// Used by the `PricingRegistry` startup loader to populate
    /// `cat_llm_pricing` overrides on top of the compile-time table.
    async fn list_admin_config_overrides_by_category(
        &self,
        category: &str,
    ) -> AppResult<Vec<AdminConfigOverrideRow>>;
}
