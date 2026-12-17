// ABOUTME: Usage status REST endpoint for quota and usage information
// ABOUTME: Provides GET /api/usage/status with daily/weekly counters and reset times
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Usage status routes
//!
//! Provides a JWT-authenticated endpoint for users to check their current
//! usage quotas, counter values, and reset times.

use std::sync::Arc;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Serialize;

use crate::mcp::resources::ServerContext;
use pierre_auth::auth::AuthResult;
use pierre_core::errors::AppError;
use pierre_core::models::TenantId;
use pierre_middleware::AuthenticatedUser;
use pierre_runtime_context::{
    default_admin_config, resolve_tenant, tenant::require, AdminConfigLookup, ConfigLookupScope,
    TenantMode,
};
use pierre_services::conversation_forge::max_active_conversations;
use pierre_services::quota_policy::{self, QuotaPolicyInputs};
use pierre_services::usage_counter::{LimitCheckResult, UsageCounterService};

/// Usage status response containing all quota information
#[derive(Debug, Serialize)]
pub struct UsageStatusResponse {
    /// Daily counter statuses
    pub daily: DailyUsageStatus,
    /// Weekly counter statuses
    pub weekly: WeeklyUsageStatus,
    /// Resource limit statuses
    pub resources: ResourceUsageStatus,
}

/// Daily usage counters with limit info
#[derive(Debug, Serialize)]
pub struct DailyUsageStatus {
    /// Daily message quota status
    pub messages: LimitCheckResult,
    /// Daily token budget status
    pub tokens: LimitCheckResult,
    /// Daily tool calls status
    pub tool_calls: LimitCheckResult,
}

/// Weekly usage counters with limit info
#[derive(Debug, Serialize)]
pub struct WeeklyUsageStatus {
    /// Weekly message quota status
    pub messages: LimitCheckResult,
    /// Weekly token budget status
    pub tokens: LimitCheckResult,
    /// Weekly tool calls status
    pub tool_calls: LimitCheckResult,
}

/// Resource limit statuses (non-counter based)
#[derive(Debug, Serialize)]
pub struct ResourceUsageStatus {
    /// Active conversations the user owns in this tenant — the number the
    /// `max_active_conversations` quota checks; a thread `/reset` archived is
    /// not counted
    pub conversations: i64,
    /// Maximum allowed active conversations
    pub max_conversations: i64,
    /// Current number of agents
    pub agents: i64,
    /// Maximum allowed agents
    pub max_agents: i64,
}

/// Usage routes handler
#[derive(Debug)]
pub struct UsageRoutes;

impl UsageRoutes {
    /// Create usage status routes
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        Router::new()
            .route("/api/usage/status", get(Self::get_status))
            .with_state(resources)
    }

    /// Resolve the caller's tenant via the canonical resolver. Errors if
    /// the user has no tenants — no user-id fallback.
    pub(crate) async fn get_tenant_id(
        auth: &AuthResult,
        resources: &Arc<ServerContext>,
    ) -> Result<TenantId, AppError> {
        require(resolve_tenant(resources, auth, TenantMode::Required).await?)
    }

    /// GET /api/usage/status - Get current usage quota status
    async fn get_status(
        State(resources): State<Arc<ServerContext>>,
        auth: AuthenticatedUser,
    ) -> Result<Response, AppError> {
        let auth = auth.into_inner();
        let tenant_id = Self::get_tenant_id(&auth, &resources).await?;
        let user_id_str = auth.user_id.to_string();
        let tenant_id_str = tenant_id.to_string();

        // Degrade to compile-time tier defaults when admin config is
        // unavailable so usage status still reflects real counters and
        // limits rather than disabling the view.
        let admin_config: &dyn AdminConfigLookup = match resources.agent.admin_config.as_deref() {
            Some(c) => c,
            None => default_admin_config(),
        };

        // The caller's own tier sets the caps, read from the user row the way
        // `GET /api/users/me/quota` reads it, so the usage banner and the
        // quota page report the same limits.
        let tier = resources
            .common
            .repos
            .users
            .get_global(auth.user_id)
            .await?
            .ok_or_else(|| AppError::not_found("authenticated user row missing"))?
            .tier;

        let usage_svc =
            UsageCounterService::new(resources.common.repos.usage_counters.as_ref(), admin_config);
        let check = |counter_type: &'static str| {
            usage_svc.check_limit_for_tier(&tenant_id_str, &user_id_str, counter_type, &tier)
        };

        // Tool calls are shown against the cap the ladder holds them to.
        let tool_call_tier = quota_policy::tool_call_tier(
            &QuotaPolicyInputs {
                repos: resources.common.repos.as_ref(),
                admin_config: resources
                    .agent
                    .admin_config
                    .as_deref()
                    .map(|c| -> &dyn AdminConfigLookup { c }),
            },
            auth.user_id,
            &tier,
        )
        .await;
        let check_tool_calls = |counter_type: &'static str| {
            usage_svc.check_limit_for_tier(
                &tenant_id_str,
                &user_id_str,
                counter_type,
                &tool_call_tier,
            )
        };

        let daily_messages = check("daily_messages").await?;
        let daily_tokens = check("daily_tokens").await?;
        let daily_tool_calls = check_tool_calls("daily_tool_calls").await?;
        let weekly_messages = check("weekly_messages").await?;
        let weekly_tokens = check("weekly_tokens").await?;
        let weekly_tool_calls = check_tool_calls("weekly_tool_calls").await?;

        // Get resource counts for conversations and agents
        let conversation_count = resources
            .common
            .repos
            .chat
            .count_conversations(&user_id_str, tenant_id)
            .await
            .unwrap_or(0);

        // `0` is the unlimited value; both clients print it as such.
        let max_conversations =
            max_active_conversations(admin_config, &user_id_str, tenant_id).await;

        let agent_count_val = i64::from(
            resources
                .agents_manager()
                .count(auth.user_id, tenant_id)
                .await
                .unwrap_or(0),
        );

        let max_agents = admin_config
            .get_value(
                "usage_quotas.max_coaches_per_user",
                ConfigLookupScope::user(&user_id_str, &tenant_id_str),
            )
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_i64())
            .unwrap_or(20);

        let response = UsageStatusResponse {
            daily: DailyUsageStatus {
                messages: daily_messages,
                tokens: daily_tokens,
                tool_calls: daily_tool_calls,
            },
            weekly: WeeklyUsageStatus {
                messages: weekly_messages,
                tokens: weekly_tokens,
                tool_calls: weekly_tool_calls,
            },
            resources: ResourceUsageStatus {
                conversations: conversation_count,
                max_conversations,
                agents: agent_count_val,
                max_agents,
            },
        };

        Ok((StatusCode::OK, Json(response)).into_response())
    }
}
