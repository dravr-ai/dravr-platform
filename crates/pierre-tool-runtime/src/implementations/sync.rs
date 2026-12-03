// ABOUTME: Provider data refresh MCP tool for agent-initiated data sync
// ABOUTME: Allows the agent to trigger on-demand provider refresh with optional blocking
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use crate::annotations::{annotations, Effect, Reach};
use crate::read_subject::DataClass;
use crate::tool_data::{ToolData, WriteKind};
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{ProviderFreshness, RefreshConfig, TenantId};
use pierre_mcp_schema::{JsonSchema, PropertySchema};
use pierre_services::provider_refresh::{self, RefreshService, SyncMetrics};
use pierre_tools_core::ToolResult;
use serde::Serialize;
use serde_json::Value;
use tracing::info;

use crate::context::ToolExecutionContext;
use crate::conversions::{
    answers_with, object_schema, ok_typed, tool_definition, tool_result_to_response,
};
use crate::implementations::reconnect_offer;
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};

// ============================================================================
// RefreshProviderDataTool
// ============================================================================

/// Tool for triggering a data refresh from a connected fitness provider.
///
/// The agent uses this when it detects the user's data might be stale
/// (e.g., "last activity was 5 days ago" for a daily runner) or when
/// the user explicitly asks to refresh.
#[derive(Debug)]
pub struct RefreshProviderDataTool;

/// What `refresh_provider_data` answers with.
///
/// Two shapes, because the tool does two things: asked for one provider it
/// syncs it and reports the outcome; asked for all of them it kicks off the
/// ones that need it and reports what it started. Every variant carries a
/// field no other has, so a client can tell which it was handed.
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum RefreshProviderDataResult {
    /// One named provider was synced.
    Single(SingleProviderRefresh),
    /// Every stale provider was kicked off at once.
    All(AllProvidersRefresh),
}

/// The outcome of syncing one named provider.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct SingleProviderRefresh {
    /// The provider that was refreshed.
    pub provider: String,
    /// Whether the sync completed. False is a reported outcome, not an error:
    /// a provider being down is news the athlete can act on.
    pub success: bool,
    /// What happened, in plain language.
    pub message: String,
    /// Rows brought in. Zero when the sync failed, and also when it was
    /// started without waiting — `success` is what separates those.
    pub records_synced: u32,
}

/// What was started when every provider was asked to refresh.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AllProvidersRefresh {
    /// Always `refresh_triggered`. Present so this shape is distinguishable
    /// from the single-provider one, and so a client reads intent rather
    /// than inferring it from which keys arrived.
    pub status: String,
    /// Providers a sync was started for.
    pub refreshing: Vec<String>,
    /// Providers left alone because their data was already fresh.
    pub already_fresh: Vec<String>,
    /// Per-provider freshness behind those two lists.
    pub details: Vec<ProviderFreshness>,
}

/// What `get_data_freshness` answers with.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DataFreshnessResult {
    /// How current each connected provider's data is.
    pub providers: Vec<ProviderFreshness>,
    /// Process-wide sync counters, for an admin reading a trace. They
    /// count since process start, so a restart resets them.
    pub sync_metrics: SyncMetrics,
}

#[async_trait]
impl McpTool<dyn ToolRuntime> for RefreshProviderDataTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();

        properties.insert(
            "provider".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "'strava', 'garmin', 'whoop', or 'all' (the default) to refresh all \
                     connected providers."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );

        properties.insert(
            "reason".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Why the refresh is needed, for logging (e.g. 'latest activity is 3 days \
                     old')."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );

        properties.insert(
            "wait".to_owned(),
            PropertySchema {
                property_type: "boolean".to_owned(),
                description: Some(
                    "true waits for the sync to finish; false (default) starts it in the \
                     background and returns at once. Use true when you need fresh data to answer."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );

        let schema = object_schema(properties, None);
        answers_with::<RefreshProviderDataResult>(tool_definition(
            "refresh_provider_data",
            "Trigger a data refresh from a connected fitness provider when the user's data seems \
             outdated, recent activities are missing, or they ask for a sync.",
            schema,
            annotations(
                "Refresh provider data",
                Effect::IdempotentWrite,
                Reach::AthleteAccount,
            ),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::REQUIRES_PROVIDER
            | ToolCapabilities::WRITES_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let provider = args
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("all");

            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("agent-initiated refresh");

            let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(false);

            let tenant_id = context
                .tenant_id
                .map(TenantId::from_uuid)
                .ok_or_else(|| AppError::auth_invalid("Tenant context required for refresh"))?;

            info!(
                user_id = %context.user_id,
                provider = %provider,
                reason = %reason,
                wait = %wait,
                "Agent-initiated provider data refresh"
            );

            let refresh_service = build_refresh_service(&context);

            if provider == "all" {
                let config = RefreshConfig {
                    on_chat_enabled: true,
                    // Use zero max age to force refresh for all providers
                    on_chat_max_age_secs: 0,
                    wait_for_refresh: wait,
                    wait_for_refresh_timeout_secs: RefreshConfig::default()
                        .wait_for_refresh_timeout_secs,
                    inject_agent_hint: false,
                    providers: Vec::new(),
                };
                let status = refresh_service
                    .check_and_refresh(context.user_id, tenant_id, &config)
                    .await;

                // The status is keyed by token row, and a credential login's
                // row bears its backend's name: the model reads the service.
                let refreshing = provider_refresh::user_facing_providers(&status.refreshing);
                let already_fresh = provider_refresh::user_facing_providers(&status.fresh)
                    .into_iter()
                    .filter(|name| !refreshing.contains(name))
                    .collect();
                let answer = ok_typed(
                    "refresh_provider_data",
                    RefreshProviderDataResult::All(AllProvidersRefresh {
                        status: "refresh_triggered".to_owned(),
                        refreshing,
                        already_fresh,
                        details: provider_refresh::user_facing_freshness(&status.details),
                    }),
                );
                reconnect_offer::accompany(&context, answer, &[], "sync results").await
            } else {
                // A disconnected provider has nothing to sync with: "sync
                // started" over it would be a false answer.
                refuse_when_dead(&context, tenant_id, provider).await?;
                let result = refresh_service
                    .refresh_provider(context.user_id, tenant_id, provider, wait)
                    .await;
                // The sync that found the connection dead flagged it.
                if !result.success {
                    refuse_when_dead(&context, tenant_id, provider).await?;
                }

                ok_typed(
                    "refresh_provider_data",
                    RefreshProviderDataResult::Single(SingleProviderRefresh {
                        provider: result.provider,
                        success: result.success,
                        message: result.message,
                        records_synced: result.records_synced,
                    }),
                )
            }
        }
        .await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// GetDataFreshnessTool
// ============================================================================

/// Tool for checking data freshness across all connected providers.
///
/// Returns per-provider sync status so the agent can decide whether to
/// suggest a refresh or note data staleness to the user.
#[derive(Debug)]
pub struct GetDataFreshnessTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for GetDataFreshnessTool {
    fn definition(&self) -> Tool {
        let schema = JsonSchema {
            schema_type: "object".to_owned(),
            properties: None,
            required: None,
            ..Default::default()
        };
        answers_with::<DataFreshnessResult>(tool_definition(
            "get_data_freshness",
            "Check how fresh the user's data is per connected provider (last sync time, \
             freshness level), to decide whether to refresh before a data-dependent answer.",
            schema,
            annotations("Get data freshness", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        _args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let tenant_id = context
                .tenant_id
                .map(TenantId::from_uuid)
                .ok_or_else(|| AppError::auth_invalid("Tenant context required"))?;

            let refresh_service = build_refresh_service(&context);
            let freshness = refresh_service
                .get_provider_freshness(context.user_id, tenant_id)
                .await;

            let metrics = SyncMetrics::snapshot();

            let answer = ok_typed(
                "get_data_freshness",
                DataFreshnessResult {
                    providers: provider_refresh::user_facing_freshness(&freshness),
                    sync_metrics: metrics,
                },
            );
            reconnect_offer::accompany(&context, answer, &[], "sync times").await
        }
        .await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// Factory
// ============================================================================

/// Create sync/refresh tools for registration.
#[must_use]
pub fn create_sync_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![
        Box::new(RefreshProviderDataTool),
        Box::new(GetDataFreshnessTool),
    ]
}

/// Refuse a sync of `provider` while its connection is dead.
///
/// # Errors
///
/// Returns [`AppError::provider_auth_required`] naming the connection the
/// athlete has to reconnect.
async fn refuse_when_dead(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    provider: &str,
) -> AppResult<()> {
    let dead = reconnect_offer::dead_providers(&context.resources, context.user_id, tenant_id)
        .await
        .into_iter()
        .find(|dead| dead.names(provider));
    dead.map_or(Ok(()), |dead| {
        Err(AppError::provider_auth_required(dead.backend))
    })
}

/// Build a `RefreshService` from the tool execution context.
fn build_refresh_service(context: &ToolExecutionContext) -> RefreshService {
    let auth_repos = context.resources.repos().auth_repos();
    RefreshService::new(
        &auth_repos,
        context.resources.repos().activity_cache.clone(),
        #[cfg(feature = "health-sync")]
        Arc::clone(context.resources.repos()),
        #[cfg(feature = "health-sync")]
        context.resources.sync_orchestrator().cloned(),
    )
}

// Guardian security classifications (see `crate::security`). Co-located here so
// each impl sits under this module's existing feature gate; the compiler forces
// every registered tool to classify (the registry stores `Arc<dyn RuntimeTool>`).
crate::declare_security!(
    GetDataFreshnessTool => empty,
    reads: ToolData::of(DataClass::Training, &[])
        .with_connection_metadata(),
);
crate::declare_security!(RefreshProviderDataTool => empty, reads: ToolData::own(&[])
        .writes(WriteKind::Structured));
