// ABOUTME: Tool execution handlers for MCP server tool calls and provider routing
// ABOUTME: Runs the post-auth flow — enablement, quota, routing, usage — for an identified caller
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use super::resources::ServerContext;
use crate::constants::{
    errors::{ERROR_INTERNAL_ERROR, ERROR_METHOD_NOT_FOUND, ERROR_TOOL_EXECUTION},
    protocol::JSONRPC_VERSION,
    tools::GET_ACTIVITIES,
};
use crate::mcp::audit::record_tool_call;
use dravr_tronc::mcp::schema::ToolResponse;
use dravr_tronc::mcp::tool::ToolContext;
use pierre_auth::tenant::TenantContext;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::UserTier;
use pierre_core::models::{OAuthNotification, TenantId};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_core::usage_log::{self, LimitHit};
use pierre_database::backends::NotificationRepository;
use pierre_mcp_schema::{McpError, McpResponse};
use pierre_mcp_transport::tenant_isolation::{extract_tenant_context_internal, log_tenant_failure};
use pierre_providers::backend_resolver;
use pierre_runtime_context::{default_admin_config, AdminConfigLookup};
use pierre_services::quota_policy::{check_quotas, QuotaPolicyInputs, QuotaSurface};
use pierre_services::usage_counter::UsageCounterService;
use pierre_tool_runtime::context::GRANTED_SCOPES;
use pierre_tool_runtime::protocol::{
    record_refused_admin_call, RefusedAdminCall, UniversalRequest, UniversalToolExecutor,
};
use pierre_tool_runtime::protocols::converter::ProtocolConverter;
use pierre_tool_runtime::protocols::ProtocolError;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::support_session;
// Other trait methods dispatched through repos.tenants / repos.llm_usage / repos.users
use serde_json::{json, Value};
use std::fmt::Write;
use std::sync::Arc;
use tracing::field::Empty;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// Default ID for notifications and error responses that don't have a request ID
fn default_request_id() -> Value {
    Value::Number(serde_json::Number::from(0))
}

/// Context for routing tool calls with necessary resources and identity
///
/// Tenant context is required for all tool executions to ensure proper
/// tenant isolation and tool enablement policy enforcement. The per-call
/// [`ToolContext`] is resolved once by the transport (the tronc auth hook for
/// the HTTP path, the SSE entry for the SSE path) and threaded unchanged into
/// the tool registry.
#[derive(Debug)]
pub struct ToolRoutingContext<'a> {
    /// Server resources for dependency injection
    pub resources: &'a Arc<ServerContext>,
    /// Tenant context for multi-tenant isolation (required)
    pub tenant_context: &'a TenantContext,
    /// Per-call identity/tenant/admin context handed to the tool registry
    pub tool_context: &'a ToolContext,
}

/// Tool execution handlers for MCP protocol
#[derive(Debug)]
pub struct ToolHandlers;

impl ToolHandlers {
    /// Execute a tool call for an already-authenticated caller (tronc HTTP path).
    ///
    /// The tronc auth hook has resolved the caller's identity into `tool_context`
    /// (and `user_id`/`tenant_id`); this runs the post-auth flow without
    /// re-authenticating: tool-enablement, quota, activity quota, routing,
    /// OAuth-notification augmentation, and usage recording. Failures (quota,
    /// disabled tool, unknown tool) are reported in-band as an error
    /// [`ToolResponse`], per the MCP `tools/call` model.
    ///
    /// The audit fields are declared here because this is where a tool call
    /// actually arrives. `record_tool_call` used to be called one layer up, in
    /// a dispatcher no production caller reached, so the fingerprint it wrote
    /// was never recorded for a real call.
    #[tracing::instrument(
        skip(resources, _state, tool_context, args),
        fields(
            tool_name = Empty,
            arguments_hash = Empty,
            client = Empty,
            user_id = %user_id,
            tenant_id = %tenant_id,
        )
    )]
    pub async fn dispatch_tool_call(
        resources: &Arc<ServerContext>,
        _state: &Arc<dyn ToolRuntime>,
        tool_context: &ToolContext,
        user_id: Uuid,
        tenant_id: TenantId,
        tool_name: &str,
        args: Value,
    ) -> ToolResponse {
        record_tool_call(tool_name, &args, tool_context);

        // An admin-only call refused here never reaches the executor, which
        // writes the audit row of every other one: it is written here, so
        // every admin-only call over `/mcp` is on the trail (EFVP 9.4d).
        let refused = |tenant: Option<String>, response: ToolResponse| async move {
            let credential = support_session::current_credential();
            record_refused_admin_call(
                &**resources,
                &RefusedAdminCall {
                    tool_name,
                    user_id,
                    tenant_id: tenant.as_deref(),
                    transport: Transport::McpHttp,
                    protocol: "mcp",
                    credential: credential.as_ref(),
                },
            )
            .await;
            response
        };
        let tenant_context = match extract_tenant_context_internal(
            &resources.common.repos,
            user_id,
            Some(tenant_id),
        )
        .await
        {
            Ok(Some(ctx)) => ctx,
            Ok(None) => {
                return refused(
                    None,
                    ToolResponse::error(
                        "User must be assigned to a tenant to execute tools".to_owned(),
                    ),
                )
                .await;
            }
            Err(e) => {
                log_tenant_failure(user_id, &e);
                return refused(
                    None,
                    ToolResponse::error("Failed to extract tenant context".to_owned()),
                )
                .await;
            }
        };

        let request_id = tool_context
            .request_id
            .clone()
            .unwrap_or_else(default_request_id);

        if let Some(error_response) = Self::door_refusal(
            resources,
            &tenant_context,
            user_id,
            tool_name,
            &args,
            &request_id,
        )
        .await
        {
            return refused(
                Some(tenant_context.tenant_id.to_string()),
                Self::mcp_response_to_tool_response(error_response),
            )
            .await;
        }

        let routing_context = ToolRoutingContext {
            resources,
            tenant_context: &tenant_context,
            tool_context,
        };
        // Bind the caller's grant here rather than in `run_dispatch`: this is the
        // level EVERY caller funnels through, including ones that reach it
        // directly (the dispatch benchmark, the MCP e2e tests). Bound at the
        // transport instead, a direct caller would arrive with the empty grant
        // and be refused every tool — which is what the benchmark hit.
        //
        // Read off the `ToolContext` the auth hook resolved, so the grant and
        // the identity it was issued against travel together.
        let granted = OAuthScope::parse_granted(&tool_context.scopes.join(" "));
        let response = GRANTED_SCOPES
            .scope(
                granted,
                Self::route_tool_call(tool_name, &args, request_id, user_id, &routing_context),
            )
            .await;

        let response = Self::append_oauth_notifications_to_response(
            response,
            user_id,
            tool_name,
            resources.common.repos.notifications.as_ref(),
        )
        .await;

        // The call's usage row is written at the dispatch chokepoint, with
        // whose data it read and through which client (carnet#1543).
        if response.error.is_none() && tool_name == GET_ACTIVITIES {
            Self::increment_activity_counters(resources, &tenant_context, user_id, &args).await;
        }

        Self::mcp_response_to_tool_response(response)
    }

    /// The refusal `/mcp` answers a call with before it reaches the executor:
    /// the shared budget, the tenant's switched-off tools and the activity
    /// quota (mirrors the chat route); `None` when the call may run.
    async fn door_refusal(
        resources: &Arc<ServerContext>,
        tenant_context: &TenantContext,
        user_id: Uuid,
        tool_name: &str,
        args: &Value,
        request_id: &Value,
    ) -> Option<McpResponse> {
        if let Some(quota_error) =
            Self::check_tool_quota(resources, tenant_context, user_id, Some(request_id.clone()))
                .await
        {
            return Some(quota_error);
        }
        if let Some(error_response) = Self::check_tool_enabled(
            resources,
            tenant_context,
            user_id,
            tool_name,
            Some(request_id.clone()),
        )
        .await
        {
            return Some(error_response);
        }
        Self::check_activity_quota(
            resources,
            tenant_context,
            user_id,
            tool_name,
            args,
            Some(request_id.clone()),
        )
        .await
    }

    /// Adapt an [`McpResponse`] from the shared routing helpers into the wire
    /// [`ToolResponse`] the tronc dispatcher returns.
    ///
    /// A JSON-RPC error becomes an in-band error result (MCP reports tool
    /// failures via `isError`), rendered by [`ProtocolConverter::error_result`]:
    /// the message, then the error's `data` as a JSON text block — a quota
    /// refusal's `limit_type`, `current`, `limit`, `resets_at` and
    /// `retry_after_secs`, a provider reconnect's `error_code` and `provider`.
    /// Without it a refused client holds a bare message and cannot tell when to
    /// retry. A success result already carries the
    /// `{content, isError, structuredContent}` shape and is deserialized back.
    fn mcp_response_to_tool_response(response: McpResponse) -> ToolResponse {
        if let Some(error) = response.error {
            return ProtocolConverter::error_result(error.message, error.data);
        }
        response.result.map_or_else(
            || ToolResponse::error("Tool produced no result".to_owned()),
            |result| {
                serde_json::from_value(result.clone()).unwrap_or_else(|_| {
                    // Result is not the tool-response shape (e.g. a bare object)
                    // — surface it as a single text item rather than dropping it.
                    ToolResponse::text(result.to_string())
                })
            },
        )
    }

    /// Check if a tool is enabled for a tenant, returning an error response if disabled
    ///
    /// Tenant context is now required - tool execution without tenant isolation is not allowed.
    async fn check_tool_enabled(
        resources: &Arc<ServerContext>,
        tenant_context: &TenantContext,
        user_id: Uuid,
        tool_name: &str,
        request_id: Option<Value>,
    ) -> Option<McpResponse> {
        match resources
            .mcp
            .tool_selection
            .is_tool_enabled_for_user(tenant_context.tenant_id, user_id, tool_name)
            .await
        {
            Ok(true) => {
                debug!(
                    "Tool {} is enabled for user {} in tenant {}",
                    tool_name, user_id, tenant_context.tenant_id
                );
                None
            }
            Ok(false) => {
                warn!(
                    "Tool {} not enabled for user {} in tenant {} - rejecting",
                    tool_name, user_id, tenant_context.tenant_id
                );
                Some(McpResponse {
                    jsonrpc: JSONRPC_VERSION.to_owned(),
                    id: request_id,
                    result: None,
                    error: Some(McpError {
                        code: ERROR_METHOD_NOT_FOUND,
                        message: format!(
                            "Tool '{tool_name}' is not available for your tenant. \
                             Contact your administrator to enable it."
                        ),
                        data: None,
                    }),
                })
            }
            Err(e) => {
                debug!(
                    "Tool {} not in catalog ({}), allowing execution",
                    tool_name, e
                );
                None
            }
        }
    }

    /// Check the usage caps that apply to a direct `POST /mcp` tool call.
    /// Returns `Some(McpResponse)` with a JSON-RPC error if any cap is
    /// breached, or `None` if execution is allowed.
    ///
    /// The decision belongs to [`pierre_services::quota_policy::check_quotas`]
    /// with [`QuotaSurface::McpToolCall`]: the same account ladder, tier
    /// resolution, tier-default degradation and `QUOTA_BYPASS_USER_IDS`
    /// allow-list a chat turn passes — plus the `daily_tool_calls` /
    /// `weekly_tool_calls` ladder this path increments after a tool runs.
    /// A second local implementation once resolved thresholds itself and
    /// exempted the admin role, which chat never did — the same account was
    /// refused at two different doors. Only the JSON-RPC shaping is local.
    async fn check_tool_quota(
        resources: &Arc<ServerContext>,
        tenant_context: &TenantContext,
        user_id: Uuid,
        request_id: Option<Value>,
    ) -> Option<McpResponse> {
        let inputs = QuotaPolicyInputs {
            repos: resources.common.repos.as_ref(),
            admin_config: resources
                .agent
                .admin_config
                .as_deref()
                .map(|c| -> &dyn AdminConfigLookup { c }),
        };
        match check_quotas(
            &inputs,
            tenant_context.tenant_id,
            user_id,
            &QuotaSurface::McpToolCall,
        )
        .await
        {
            Ok(_) => None,
            Err(e) if e.code == ErrorCode::QuotaExceeded => {
                warn!(
                    user_id = %user_id,
                    tenant_id = %tenant_context.tenant_id,
                    "Tool call quota exceeded: {}", e.message
                );
                Some(Self::build_rate_limit_error(request_id, &e))
            }
            // Fail closed: a quota that cannot be read is not a quota that
            // allows. The surface is public, so an outage of the counters
            // must not turn into unmetered tool calls.
            Err(e) => {
                error!(
                    user_id = %user_id,
                    tenant_id = %tenant_context.tenant_id,
                    "Failed to check tool call quota, refusing the call: {e}"
                );
                Some(McpResponse::error_with_data(
                    request_id,
                    ERROR_INTERNAL_ERROR,
                    "Usage limits could not be verified right now; try again shortly".to_owned(),
                    json!({ "error_code": "quota_unavailable" }),
                ))
            }
        }
    }

    /// Resolve the user's tier from the `users` row. Falls back to
    /// [`UserTier::Starter`] when the row cannot be loaded so the
    /// least-permissive defaults apply when the user has been deleted
    /// out from under an in-flight tool call.
    async fn resolve_user_tier(resources: &Arc<ServerContext>, user_id: Uuid) -> UserTier {
        match resources.common.repos.users.get_global(user_id).await {
            Ok(Some(user)) => user.tier,
            _ => UserTier::Starter,
        }
    }

    /// Check one `get_activities` mode counter and return an error response if
    /// the hard limit is breached.
    ///
    /// Scoped to the activity-mode ladder, which is a per-tool token-cost guard
    /// rather than an account cap: it is keyed on the arguments of a single
    /// tool, so it has no chat-turn counterpart and does not belong in the
    /// shared policy.
    async fn check_single_quota(
        usage_svc: &UsageCounterService<'_>,
        tenant_id: &str,
        user_id: &str,
        counter_type: &str,
        tier: &UserTier,
        request_id: Option<Value>,
    ) -> Option<McpResponse> {
        match usage_svc
            .check_limit_for_tier(tenant_id, user_id, counter_type, tier)
            .await
        {
            Ok(check) if !check.allowed => {
                usage_log::limit_reached(&LimitHit {
                    user_id,
                    tenant_id: Some(tenant_id),
                    limit_type: counter_type,
                    current: check.current,
                    limit: check.limit,
                    surface: "mcp",
                });
                Some(Self::build_rate_limit_error(
                    request_id,
                    &AppError::quota_exceeded(
                        counter_type,
                        check.current,
                        check.limit,
                        &check.resets_at,
                    ),
                ))
            }
            Err(e) => {
                warn!(counter_type, "Failed to check activity quota: {e}");
                None
            }
            _ => None,
        }
    }

    /// Shape a [`ErrorCode::QuotaExceeded`] refusal into the JSON-RPC error the
    /// MCP transport returns.
    ///
    /// `AppError::quota_exceeded` already carries `limit_type`, `current`,
    /// `limit` and `resets_at` in `details`, so the payload is the policy's own
    /// numbers rather than a second reading of the counters.
    fn build_rate_limit_error(request_id: Option<Value>, error: &AppError) -> McpResponse {
        let data = error
            .details
            .as_deref()
            .cloned()
            .unwrap_or_else(|| json!({ "message": error.message }));
        McpResponse::error_with_data(
            request_id,
            ERROR_TOOL_EXECUTION,
            "Rate limit exceeded".to_owned(),
            data,
        )
    }

    /// Determine the activity mode from tool call arguments
    ///
    /// Reads the `mode` parameter from the `get_activities` args.
    /// Returns `"summary"` (default) or `"detailed"`.
    fn activity_mode_from_args(args: &Value) -> &str {
        args.get("mode")
            .and_then(Value::as_str)
            .unwrap_or("summary")
    }

    /// Check activity access quotas for `get_activities` calls
    ///
    /// Applies separate quota counters based on activity mode (summary vs detailed).
    /// Detailed mode has lower limits because it consumes more tokens (~1350 vs ~135).
    /// Returns `Some(McpResponse)` if any activity quota is exceeded, `None` if allowed.
    async fn check_activity_quota(
        resources: &Arc<ServerContext>,
        tenant_context: &TenantContext,
        user_id: Uuid,
        tool_name: &str,
        args: &Value,
        request_id: Option<Value>,
    ) -> Option<McpResponse> {
        if tool_name != GET_ACTIVITIES {
            return None;
        }

        let tenant_id_str = tenant_context.tenant_id.to_string();
        let user_id_str = user_id.to_string();
        let tier = Self::resolve_user_tier(resources, user_id).await;
        // Degrade to tier defaults when admin config is unavailable
        // rather than skipping enforcement.
        let admin_config: &dyn AdminConfigLookup = match resources.agent.admin_config.as_deref() {
            Some(c) => c,
            None => default_admin_config(),
        };
        let usage_svc =
            UsageCounterService::new(resources.common.repos.usage_counters.as_ref(), admin_config);

        let mode = Self::activity_mode_from_args(args);
        let counter_types = if mode == "detailed" {
            &["daily_activity_detailed", "weekly_activity_detailed"][..]
        } else {
            &["daily_activity_summary", "weekly_activity_summary"][..]
        };

        for counter_type in counter_types {
            if let Some(response) = Self::check_single_quota(
                &usage_svc,
                &tenant_id_str,
                &user_id_str,
                counter_type,
                &tier,
                request_id.clone(),
            )
            .await
            {
                return Some(response);
            }
        }

        None
    }

    /// Increment activity-specific counters after a successful `get_activities` call
    ///
    /// Uses the mode parameter to determine which counters to increment
    /// (summary vs detailed). Fire-and-forget: errors are logged but not propagated.
    async fn increment_activity_counters(
        resources: &Arc<ServerContext>,
        tenant_context: &TenantContext,
        user_id: Uuid,
        args: &Value,
    ) {
        // Record against tier defaults even when admin config is absent.
        let admin_config: &dyn AdminConfigLookup = match resources.agent.admin_config.as_deref() {
            Some(c) => c,
            None => default_admin_config(),
        };

        let tenant_id_str = tenant_context.tenant_id.to_string();
        let user_id_str = user_id.to_string();
        let usage_svc =
            UsageCounterService::new(resources.common.repos.usage_counters.as_ref(), admin_config);

        let mode = Self::activity_mode_from_args(args);
        let counter_types = if mode == "detailed" {
            &["daily_activity_detailed", "weekly_activity_detailed"][..]
        } else {
            &["daily_activity_summary", "weekly_activity_summary"][..]
        };

        for counter_type in counter_types {
            if let Err(e) = usage_svc
                .increment(&tenant_id_str, &user_id_str, counter_type, 1)
                .await
            {
                warn!(
                    counter_type,
                    mode, "Failed to increment activity counter: {e}"
                );
            }
        }

        debug!(
            mode,
            tenant_id = %tenant_id_str,
            user_id = %user_id_str,
            "Activity access counters incremented"
        );
    }

    /// Convert a tool's [`ToolResponse`] to an `McpResponse`.
    ///
    /// The tool registry returns the wire-shaped [`ToolResponse`] directly
    /// (`content` + `isError` + optional `structuredContent`), which is the MCP
    /// `CallToolResult` shape — including the dual text/structured representation
    /// for cross-version client interoperability. Tool failures are reported
    /// in-band via `isError`, not as protocol-level JSON-RPC errors.
    fn tool_response_to_mcp_response(response: &ToolResponse, request_id: Value) -> McpResponse {
        let result = serde_json::to_value(response).unwrap_or_else(|_| {
            json!({
                "content": [{ "type": "text", "text": "Tool result serialization failed" }],
                "isError": true,
            })
        });
        McpResponse {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(request_id),
            result: Some(result),
            error: None,
        }
    }

    /// Route tool calls to appropriate handlers based on tool type and tenant context
    ///
    /// Every registry tool, the OAuth connection tools included, runs through
    /// the unified executor, so `/mcp` answers with the same implementation,
    /// Guardian gate, billing and `structuredContent` as every other surface.
    pub async fn route_tool_call(
        tool_name: &str,
        args: &Value,
        request_id: Value,
        user_id: Uuid,
        ctx: &ToolRoutingContext<'_>,
    ) -> McpResponse {
        // Try the registry first
        if ctx.resources.mcp.tool_registry.contains(tool_name) {
            // Route through the unified executor so every registry tool call
            // passes the Guardian chokepoint and resolves identity/admin/tenant
            // consistently via `build_tool_context`.
            // No Guardian turn key: a `/mcp` caller has no chat turn, so each
            // call is keyed on its own.
            // The caller's grant is already bound as a task-local by
            // `run_dispatch`, so `UniversalToolExecutor::new` inherits it — one
            // carrier, set once at the authenticated dispatch boundary.
            //
            // Whatever credential reached `/mcp`, its caller is an MCP client
            // outside Dravr's own surfaces: the route decides, never the token
            // (carnet#724). It writes its own reply from the result, which
            // Dravr's claim checker never sees (carnet#852).
            let executor = UniversalToolExecutor::new(ctx.resources.clone())
                .with_transport(Transport::McpHttp)
                .with_caller_writing_reply();
            let request = UniversalRequest {
                tool_name: tool_name.to_owned(),
                parameters: args.clone(),
                user_id: user_id.to_string(),
                protocol: "mcp".to_owned(),
                tenant_id: Some(ctx.tenant_context.tenant_id.to_string()),
            };
            let response = match executor.execute_tool(request).await {
                Ok(universal) => ProtocolConverter::universal_to_mcp(universal),
                Err(e) => {
                    // Preserve the machine-detectable reconnect trigger for MCP
                    // clients: a raised ProviderAuthRequired carries a structured
                    // error_code + provider so the client can reconnect, instead
                    // of the flattened prose the caller would otherwise get.
                    if let Some(provider) = e.provider_auth_required_provider() {
                        return Self::provider_auth_required_mcp(provider, request_id);
                    }
                    ToolResponse::error(client_failure_text(&e))
                }
            };
            Self::tool_response_to_mcp_response(&response, request_id)
        } else {
            McpResponse {
                jsonrpc: JSONRPC_VERSION.to_owned(),
                result: None,
                error: Some(McpError {
                    code: ERROR_METHOD_NOT_FOUND,
                    message: format!("Unknown tool: {tool_name}"),
                    data: None,
                }),
                id: Some(request_id),
            }
        }
    }

    /// Build a structured MCP error for a raised `ProviderAuthRequired`.
    ///
    /// Preserves the machine-detectable `error_code` + `provider` in `data` so an
    /// MCP client can trigger a reconnect rather than string-parse a prose
    /// failure. The client reads that `data` as the JSON text block after the
    /// message ([`ProtocolConverter::error_result`]), not as `structuredContent`.
    ///
    /// Both name the provider as the athlete knows it — the id
    /// `connect_provider` takes — never the backend `backend` names.
    fn provider_auth_required_mcp(backend: &str, request_id: Value) -> McpResponse {
        McpResponse {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            result: None,
            error: Some(McpError {
                code: ERROR_INTERNAL_ERROR,
                message: provider_auth_required_text(backend),
                data: Some(json!({
                    "error_code": "provider_auth_required",
                    "provider": backend_resolver::user_facing_name(backend),
                })),
            }),
            id: Some(request_id),
        }
    }

    /// Build notification text from a list of OAuth notifications.
    ///
    /// Each distinct update is said once: a provider connected five times since
    /// the last tool call reads as one line, not five identical ones.
    fn build_notification_text(notifications: &[OAuthNotification]) -> String {
        let mut notification_text = String::from("\n\nOAuth Connection Updates:\n");
        let mut said: Vec<(&str, bool, &str)> = Vec::with_capacity(notifications.len());
        for notification in notifications {
            let key = (
                notification.provider.as_str(),
                notification.success,
                notification.message.as_str(),
            );
            if said.contains(&key) {
                continue;
            }
            said.push(key);
            let status_indicator = if notification.success {
                "[SUCCESS]"
            } else {
                "[FAILED]"
            };
            writeln!(
                &mut notification_text,
                "{} {}: {}",
                status_indicator,
                notification.provider.to_uppercase(),
                notification.message
            )
            .unwrap_or_else(|_| warn!("Failed to write notification text"));
        }
        notification_text
    }

    /// Append notification text to an MCP response result
    fn append_notification_to_result(result: &mut Value, notification_text: &str) {
        if let Some(content) = result.get_mut("content") {
            if let Some(text_value) = content.as_array_mut() {
                text_value.push(json!({
                    "type": "text",
                    "text": notification_text
                }));
                return;
            }
            if let Some(text_str) = content.as_str() {
                *content = json!(format!("{text_str}{notification_text}"));
                return;
            }
        }

        if let Some(message) = result.get_mut("message") {
            if let Some(msg_str) = message.as_str() {
                *message = json!(format!("{msg_str}{notification_text}"));
                return;
            }
        }

        if let Some(obj) = result.as_object_mut() {
            obj.insert("oauth_notifications".to_owned(), json!(notification_text));
        }
    }

    /// Mark a list of notifications as read in the database
    async fn mark_notifications_read(
        notifications_repo: &dyn NotificationRepository,
        notifications: &[OAuthNotification],
        user_id: Uuid,
    ) {
        for notification in notifications {
            if let Err(e) = notifications_repo
                .mark_read(&notification.id, user_id)
                .await
            {
                warn!(
                    "Failed to mark notification {} as read after delivery: {}",
                    notification.id, e
                );
            }
        }
    }

    /// Check if a tool name should skip notification checking
    /// Note: With OAuth notification tools removed, this always returns false.
    /// Kept for potential future tools that might need to skip notification checks.
    const fn should_skip_notification_check(_tool_name: &str) -> bool {
        false
    }

    /// Check if notifications should be fetched for this response
    fn should_fetch_notifications(response: &McpResponse, tool_name: &str, user_id: Uuid) -> bool {
        if response.error.is_some() {
            debug!(
                "NOTIFICATION_CHECK: Skipping due to error response for user {}",
                user_id
            );
            return false;
        }

        if Self::should_skip_notification_check(tool_name) {
            debug!(
                "NOTIFICATION_CHECK: Skipping for notification-related tool {} for user {}",
                tool_name, user_id
            );
            return false;
        }

        true
    }

    /// Fetch unread notifications if any exist
    async fn fetch_unread_notifications(
        notifications_repo: &dyn NotificationRepository,
        user_id: Uuid,
        tool_name: &str,
    ) -> Option<Vec<OAuthNotification>> {
        match notifications_repo.get_unread(user_id).await {
            Ok(notifications) if !notifications.is_empty() => {
                debug!(
                    "Found {} unread OAuth notifications for user {} during {} tool call",
                    notifications.len(),
                    user_id,
                    tool_name
                );
                Some(notifications)
            }
            Ok(_) => {
                debug!(
                    "NOTIFICATION_CHECK: No unread notifications found for user {} during {} tool call",
                    user_id, tool_name
                );
                None
            }
            Err(e) => {
                warn!(
                    "Failed to check OAuth notifications for user {} during {} tool call: {}",
                    user_id, tool_name, e
                );
                None
            }
        }
    }

    /// Automatically append unread OAuth notifications to successful tool responses
    async fn append_oauth_notifications_to_response(
        mut response: McpResponse,
        user_id: Uuid,
        tool_name: &str,
        notifications_repo: &dyn NotificationRepository,
    ) -> McpResponse {
        debug!(
            "NOTIFICATION_CHECK: Starting notification check for user {} with tool {}",
            user_id, tool_name
        );

        if !Self::should_fetch_notifications(&response, tool_name, user_id) {
            return response;
        }

        let Some(unread_notifications) =
            Self::fetch_unread_notifications(notifications_repo, user_id, tool_name).await
        else {
            return response;
        };

        let notification_text = Self::build_notification_text(&unread_notifications);

        if let Some(ref mut result) = response.result {
            Self::append_notification_to_result(result, &notification_text);
        }

        info!(
            "Automatically delivered {} OAuth notifications to user {} via {} tool response",
            unread_notifications.len(),
            user_id,
            tool_name
        );

        Self::mark_notifications_read(notifications_repo, &unread_notifications, user_id).await;

        response
    }
}

/// What a caller reads when a tool needs the provider behind `backend`
/// reconnected: the provider the athlete knows ("garmin"), never a mirror
/// backend (`sciotte_garmin`) they never chose. One text for `/mcp` and the
/// agent's loopback, so the two cannot name it differently.
#[must_use]
pub(crate) fn provider_auth_required_text(backend: &str) -> String {
    let provider = backend_resolver::user_facing_name(backend);
    format!("Provider authentication required for '{provider}'. Reconnect the provider and retry.")
}

/// What an MCP client reads when a tool call fails before it produced a
/// result. A failure the caller can act on (bad or missing parameters, an
/// unknown tool, a refusal, a limit, an upstream service that is down) keeps
/// its message; anything else is the
/// server's own and its text (database, serialization, internal detail) stays
/// in the log.
fn client_failure_text(error: &ProtocolError) -> String {
    match error {
        ProtocolError::InvalidParameters(_)
        | ProtocolError::InvalidParameter { .. }
        | ProtocolError::MissingParameter { .. }
        | ProtocolError::InvalidRequest(_)
        | ProtocolError::InvalidRequestDetailed { .. }
        | ProtocolError::ToolNotFound { .. }
        | ProtocolError::PermissionDenied { .. }
        | ProtocolError::RateLimitExceeded { .. } => format!("Tool execution failed: {error}"),
        // Built from a message written for the caller: an upstream service's
        // refusal or a tool's own `tool_message`. Its text already reads
        // "Tool execution failed: …".
        ProtocolError::ExecutionFailed(_) => error.to_string(),
        _ => {
            warn!(error = %error, "tool call failed");
            "Tool execution failed".to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dravr_tronc::dates::Timestamp;

    #[test]
    fn a_reconnect_names_the_provider_never_the_backend() {
        for (backend, provider) in [
            ("sciotte_garmin", "garmin"),
            ("sciotte", "strava"),
            ("sciotte_trainingpeaks", "trainingpeaks"),
            ("sciotte_coros", "coros"),
            ("whoop", "whoop"),
        ] {
            let response = ToolHandlers::provider_auth_required_mcp(backend, json!(1));
            let error = response.error.expect("a reconnect is an error");
            assert!(
                error.message.contains(&format!("'{provider}'")),
                "{}",
                error.message
            );
            let data = error.data.expect("the reconnect carries its code");
            assert_eq!(data["error_code"], "provider_auth_required");
            assert_eq!(data["provider"], provider);
            let said = format!("{} {data}", error.message);
            assert!(!said.to_lowercase().contains("sciotte"), "{said}");
        }
    }

    fn notification(provider: &str, success: bool) -> OAuthNotification {
        OAuthNotification {
            id: Uuid::new_v4().to_string(),
            user_id: Uuid::new_v4().to_string(),
            provider: provider.to_owned(),
            success,
            message: "OAuth authorization completed successfully".to_owned(),
            expires_at: None,
            created_at: Timestamp::now(),
            read_at: None,
        }
    }

    #[test]
    fn a_repeated_connection_update_is_said_once() {
        let text = ToolHandlers::build_notification_text(&[
            notification("garmin", true),
            notification("garmin", true),
            notification("garmin", true),
            notification("strava", true),
            notification("garmin", false),
        ]);
        assert_eq!(
            text.matches("[SUCCESS] GARMIN").count(),
            1,
            "bug: five Garmin connections read as five identical lines\n{text}"
        );
        assert_eq!(
            text.matches("[SUCCESS] STRAVA").count(),
            1,
            "bug: another provider's update is dropped or repeated\n{text}"
        );
        assert_eq!(
            text.matches("[FAILED] GARMIN").count(),
            1,
            "bug: a failure is a different update and must still be said\n{text}"
        );
    }

    #[test]
    fn an_upstream_refusal_reaches_the_client_with_its_cause() {
        let said = client_failure_text(&ProtocolError::ExecutionFailed(
            "discover_routes: Route search is temporarily unavailable: retry in a few minutes."
                .to_owned(),
        ));
        assert_eq!(
            said,
            "Tool execution failed: discover_routes: Route search is temporarily unavailable: \
             retry in a few minutes.",
            "bug: an upstream refusal reaches the client with its cause"
        );
    }

    #[test]
    fn a_server_fault_reaches_the_client_bare() {
        let said = client_failure_text(&ProtocolError::InternalError(
            "set_goal: column \"id\" is of type uuid".to_owned(),
        ));
        assert_eq!(
            said, "Tool execution failed",
            "bug: a server fault's detail stays in the log"
        );
    }
}
