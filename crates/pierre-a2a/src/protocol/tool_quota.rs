// ABOUTME: The usage caps an A2A tool message meets before its task opens, and the reads it is charged for
// ABOUTME: The decision is the one /mcp makes (check_tool_call); this module answers it in A2A's refusal shape

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::error::SERVER_ERROR_START;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::TenantId;
use pierre_mcp_transport::tenant_isolation::{extract_tenant_context_internal, log_tenant_failure};
use pierre_runtime_context::A2ACtx;
use pierre_services::quota_policy::{
    check_tool_call, ActivityRead, QuotaPolicyInputs, QuotaSurface, QUOTA_UNAVAILABLE_MESSAGE,
};
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::Value;
use uuid::Uuid;

use super::principal::AuthPrincipal;
use super::{A2AResources, A2AServer};
use crate::protocol_types::Message;
use crate::A2AResponse;

/// The wait a spent cap reports when it names no reset time.
const QUOTA_RETRY_AFTER_SECS: u64 = 60;

impl A2AServer {
    /// Admit the tool call `message` carries to the athlete's usage caps, or
    /// refuse it before any task opens. A message naming no tool passes: a
    /// text turn meets its own caps where it is admitted.
    ///
    /// The caps are those of whoever the call acts as, a support session's
    /// user included, in the tenant it runs in. A refused admin-only call is
    /// on the audit trail as every other refused one is.
    pub(super) async fn admit_tool_message(
        resources: &A2AResources,
        principal: &AuthPrincipal,
        message: &Message,
        request_id: Option<&Value>,
    ) -> Result<(), Box<A2AResponse>> {
        let Some((tool_name, args)) = Self::extract_tool_intent(message) else {
            return Ok(());
        };
        let admitted =
            Self::check_tool_message(resources, principal, &tool_name, &args, request_id).await;
        if admitted.is_err() {
            Self::record_refused_send(resources, principal, Some(&tool_name)).await;
        }
        admitted
    }

    /// Whether the caps let a call of `tool_name` with `args` run now.
    async fn check_tool_message(
        resources: &A2AResources,
        principal: &AuthPrincipal,
        tool_name: &str,
        args: &Value,
        request_id: Option<&Value>,
    ) -> Result<(), Box<A2AResponse>> {
        let unavailable = |message: String| {
            Box::new(Self::a2a_error(
                SERVER_ERROR_START,
                message,
                request_id.cloned(),
            ))
        };
        let repos = resources.ctx.repos();
        let acting = Self::acting_for(resources.ctx.as_ref(), principal, tool_name)
            .await
            .map_err(unavailable)?;
        let tenant =
            match extract_tenant_context_internal(repos, acting.user_id, acting.tenant).await {
                Ok(Some(context)) => context.tenant_id,
                // The run refuses it with its reason on the task: with no
                // tenant the caller belongs to, no tool runs and nothing is
                // spent.
                Ok(None) => return Ok(()),
                Err(e) if !e.is_server_fault() => return Ok(()),
                Err(e) => {
                    log_tenant_failure(acting.user_id, &e);
                    return Err(unavailable("Failed to resolve tenant context".to_owned()));
                }
            };
        let admin_config = resources.tool_runtime.admin_config();
        check_tool_call(
            &QuotaPolicyInputs {
                repos,
                admin_config: admin_config.as_deref(),
            },
            tenant,
            acting.user_id,
            &QuotaSurface::A2aToolCall,
            ActivityRead::of(tool_name, args),
        )
        .await
        .map_err(|e| {
            Self::quota_refusal(&e, request_id)
                .unwrap_or_else(|| unavailable(QUOTA_UNAVAILABLE_MESSAGE.to_owned()))
        })
    }

    /// Charge a served call the activity read it made, if it made one.
    pub(super) async fn charge_activity_read(
        ctx: &dyn A2ACtx,
        tool_runtime: &dyn ToolRuntime,
        activity_read: Option<ActivityRead>,
        tenant_id: TenantId,
        user_id: Uuid,
    ) {
        let Some(read) = activity_read else {
            return;
        };
        let admin_config = tool_runtime.admin_config();
        let inputs = QuotaPolicyInputs {
            repos: ctx.repos(),
            admin_config: admin_config.as_deref(),
        };
        read.charge(&inputs, tenant_id, user_id).await;
    }

    /// The answer to a spent cap: the rate-limit refusal with its wait. `None`
    /// when `error` is not a spent cap.
    pub(super) fn quota_refusal(
        error: &AppError,
        request_id: Option<&Value>,
    ) -> Option<Box<A2AResponse>> {
        matches!(
            error.code,
            ErrorCode::QuotaExceeded | ErrorCode::RateLimitExceeded
        )
        .then(|| {
            Box::new(Self::rate_limited_error(
                error.sanitized_message(),
                error.retry_after_secs().unwrap_or(QUOTA_RETRY_AFTER_SECS),
                request_id.cloned(),
            ))
        })
    }
}
