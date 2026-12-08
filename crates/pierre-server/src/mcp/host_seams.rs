// ABOUTME: Host-integration seams wiring the platform onto the generic dravr-tronc MCP engine
// ABOUTME: AuthHook (single auth), ToolDispatcher (per-tenant list + gated call), MethodHandler (resources/prompts)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The platform's three host seams for the shared `dravr_tronc::mcp` engine.
//!
//! The generic [`McpServer`] natively serves `initialize`, `server/discover`,
//! `ping`, `tools/list`, and `tools/call`; the platform installs three seams to
//! supply its multi-tenant behavior:
//!
//! - [`PierreAuthHook`] — single source of authentication. The HTTP transport
//!   calls it once per request; success yields the per-call [`ToolContext`]
//!   (user/tenant/admin), failure renders as 401 (missing/invalid bearer) or
//!   403 (no tenant membership).
//! - [`PierreToolDispatcher`] — owns `tools/list` (tenant-filtered visibility)
//!   and `tools/call` (tool-enablement, quota, execution, OAuth-notification
//!   augmentation, usage recording) against the rich
//!   [`pierre_tool_runtime::registry::ToolRegistry`].
//! - [`PierreMethodHandler`] — serves the protocol areas the engine leaves open:
//!   `resources/*` and `prompts/*`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use dravr_tronc::mcp::auth::{AuthError, AuthHook};
use dravr_tronc::mcp::canonical::to_canonical_value;
use dravr_tronc::mcp::host::{CallToolOutcome, ToolDispatcher};
use dravr_tronc::mcp::modern::meta_keys;
use dravr_tronc::mcp::protocol::JsonRpcRequest;
use dravr_tronc::mcp::schema::{
    OAuth2Capability, PromptsCapability, ResourcesCapability, ServerCapabilities, TaskSupport,
    Tool, ToolResponse, ToolSchema, ToolsCapability,
};
use dravr_tronc::mcp::server::{InstructionsSource, McpServer};
use dravr_tronc::mcp::tasks::{
    TaskError, TaskManager, TaskOptions, TaskOwner, TaskRun, TaskStatus,
};
use dravr_tronc::mcp::tool::{ToolCapabilities, ToolContext, ToolRegistry};
use pierre_auth::auth::AuthResult;
use pierre_auth::config::www_authenticate_challenge;
use pierre_auth::oauth2_server::first_party::names_third_party;
use pierre_auth::oauth2_server::host_profile::{self, CurableCall};
use pierre_auth::oauth2_server::step_up_scope;
use pierre_config::timeouts::ServerTimeouts;
use pierre_contremaitre::consent_strings;
use pierre_core::models::TenantId;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_mcp_transport::tenant_isolation::{extract_tenant_context_internal, log_tenant_failure};
use pierre_middleware::auth::ScopedDoor;
use pierre_middleware::dpop_request;
use pierre_middleware::rate_limiting::{
    report_request_ceiling, report_request_credential, report_request_operation,
};
use pierre_providers::ai_scope;
use pierre_tool_runtime::context::{AuthMethod, SUPPORT_SESSION};
use pierre_tool_runtime::deployment_tools;
use pierre_tool_runtime::protocol::executor::agent_write::offered_package;
use pierre_tool_runtime::protocol::provider_offer::accept_no_provider_answer;
use pierre_tool_runtime::protocol::{record_refused_admin_call, RefusedAdminCall};
use pierre_tool_runtime::registry::ToolRegistry as RuntimeToolRegistry;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::scopes::missing_scope;
use pierre_tool_runtime::support_session::{CALLER_CREDENTIAL, END_TOOL};
use pierre_tool_runtime::task_cancellation::scoped_with_cancel_flag;
use pierre_tool_runtime::tool_access::{self, Caller, CallerRole};
use serde_json::{Map, Value};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::{sleep, timeout};
use tracing::{debug, error, warn, Instrument};
use uuid::Uuid;

use super::request_span::{record_caller, RequestSpanObserver};
use super::resources::ServerContext;
use super::task_signals::TaskSignals;
use super::task_store::{PierreTaskStore, MCP_TASK_POLL_INTERVAL_MS, MCP_TASK_TTL_MS};
use super::tool_handlers::ToolHandlers;
use crate::constants::errors::ERROR_INTERNAL_ERROR;
use crate::constants::get_server_config;
use crate::constants::protocol::{server_name_multitenant, SERVER_VERSION};

/// `/mcp`'s 403 for an agent-write call no write child covers (carnet#1544 slice 4c)
mod agent_write_challenge;
/// RFC 6750 / RFC 9728 challenges and the transport refusal an auth failure maps to
mod auth_challenge;
/// The handler for the methods the engine leaves open: `resources/*` and `prompts/*`
mod method_handler;
/// An admin's support session through their assistant, as `/mcp` serves it (carnet#1511)
mod support;

use auth_challenge::{auth_refusal, insufficient_scope_challenge};
pub use method_handler::PierreMethodHandler;

/// Supported MCP protocol revisions advertised by the platform server, in
/// preference order.
///
/// `2026-07-28` is the stateless era: no `initialize` handshake, no
/// `Mcp-Session-Id`, per-request `_meta` carrying the protocol version and the
/// client's capabilities. The engine has served it since dravr-tronc 0.7, but
/// the platform withheld it from this list, so every client negotiated down to
/// `2025-11-25` and the modern path never ran.
pub const SUPPORTED_VERSIONS: &[&str] = &["2026-07-28", "2025-11-25", "2025-06-18", "2024-11-05"];

/// The tool runtime's name for how `auth` authenticated, for a tool context
/// built from it.
///
/// A JWT naming a third-party client is that application's OAuth access
/// token, whatever its grant. Any other JWT is a bearer JWT: it names one of
/// Dravr's own apps or no client. Only the client is read, never the grant,
/// so this does not say that such a token is a session.
pub(crate) fn tool_auth_method(auth: &AuthResult) -> AuthMethod {
    use pierre_auth::auth::AuthMethod as AuthResultMethod;

    match &auth.auth_method {
        AuthResultMethod::JwtToken { .. } if names_third_party(auth.client_id.as_deref()) => {
            AuthMethod::OAuth2
        }
        AuthResultMethod::JwtToken { .. } => AuthMethod::JwtBearer,
        AuthResultMethod::ApiKey { .. } => AuthMethod::ApiKey,
        AuthResultMethod::ChannelLink { .. } => AuthMethod::ChannelLink,
        AuthResultMethod::McpToken { .. } => AuthMethod::McpClient,
    }
}

/// Build the per-call [`ToolContext`] the engine threads into the dispatcher.
///
/// Maps the platform's [`AuthResult`] auth method onto the host-agnostic label,
/// records user/tenant/admin and the OAuth client the credential was issued
/// to, and carries the request id for correlation.
fn build_context(
    user_id: Uuid,
    tenant_id: TenantId,
    is_admin: bool,
    auth_method: &AuthResult,
    request_id: Option<Value>,
) -> ToolContext {
    let method = tool_auth_method(auth_method);

    let mut ctx = ToolContext::new()
        .with_user(user_id.to_string())
        .with_tenant(tenant_id.to_string())
        .with_auth_method(method.as_str())
        .as_admin(is_admin);

    // The grant the credential carried, on the context every MCP handler
    // already threads. This is what the dispatch chokepoint's scope gate reads:
    // a delegated OAuth token stays as narrow as it was issued, a first-party
    // session carries its full self grant.
    ctx.scopes = auth_method
        .scopes
        .iter()
        .map(|scope| scope.as_str().to_owned())
        .collect();

    // The client the credential was issued to, as its token's own
    // `client_id` claim names it — what the audit trail records as the
    // client. Never the `clientInfo` the request carries in `_meta`: the
    // caller chooses that.
    if let Some(client_id) = auth_method.client_id.as_deref() {
        ctx = ctx.with_client_id(client_id);
    }

    if let Some(req_id) = request_id {
        ctx = ctx.with_request_id(req_id);
    }

    ctx
}

/// Convert a typed [`ToolSchema`] into the engine's raw-JSON [`Tool`] definition.
///
/// The SEP-2663 task-support declaration rides along from the tool's own
/// `definition()` — the same declaration the dispatcher's handle path reads back
/// off the registry — so the advertisement and the behaviour cannot drift.
fn schema_to_tool(schema: ToolSchema) -> Tool {
    // Canonical so the catalog is byte-identical across replicas: the schema's
    // `properties` is a HashMap and serde_json runs with preserve_order, so an
    // unsorted render reshuffles on every request.
    let mut tool = Tool::new(
        schema.name,
        schema.description,
        to_canonical_value(&schema.input_schema),
    );
    tool.annotations = schema.annotations;
    // Canonical for the same reason as the input schema: two replicas must
    // answer `tools/list` with the same bytes.
    tool.output_schema = schema.output_schema.as_ref().map(to_canonical_value);
    tool.execution = schema.execution;
    tool
}

/// The definition `tools/list` publishes for `schema`: the engine's [`Tool`],
/// with a tool that needs a provider declaring the no-provider answer it may
/// give instead of its declared output.
///
/// The one place a listed definition is shaped, so the hash a client pins
/// (`Tool::def_hash`) and the one the catalog records are taken over the same
/// definition (carnet#1543).
pub(crate) fn published_tool(registry: &RuntimeToolRegistry, schema: ToolSchema) -> Tool {
    let answers_no_provider = registry.get(&schema.name).is_some_and(|tool| {
        tool.capabilities()
            .contains(ToolCapabilities::REQUIRES_PROVIDER)
    });
    let mut tool = schema_to_tool(schema);
    if answers_no_provider {
        tool.output_schema = tool
            .output_schema
            .map(|declared| to_canonical_value(&accept_no_provider_answer(declared)));
    }
    tool
}

/// Resolves the instructions advertised in `initialize` from the prompt
/// registry, on every handshake.
///
/// The catalogue's `mcp_server_instructions` prompt hot-reloads like its
/// twenty-one siblings — a webhook or the poll writes it into the registry in
/// about a minute. Reading it per handshake rather than once at construction
/// is what carries that edit to clients; captured at build time it reached
/// them only on the next process start, which is the one prompt in the
/// catalogue that still needed a redeploy.
///
/// MCP hands `instructions` to a client once, during the handshake, so an edit
/// reaches an already-connected client when it reconnects, not mid-session.
#[derive(Debug)]
pub struct CatalogueInstructions {
    /// Shared server resources, for the prompt registry behind them.
    pub resources: Arc<ServerContext>,
}

impl InstructionsSource for CatalogueInstructions {
    fn instructions(&self) -> Option<String> {
        let prompt = self
            .resources
            .mcp
            .prompt_registry
            .mcp_server_instructions_prompt();
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    }
}

/// Single-source authentication for the MCP HTTP transport.
///
/// The transport injects the HTTP `Authorization` bearer into
/// [`JsonRpcRequest::auth_token`]; this hook validates it once and resolves the
/// per-call [`ToolContext`]. A missing or invalid bearer is a 401 with the
/// RFC 9728 challenge; a valid credential over its request budget is a 429
/// with `Retry-After`; a server-side failure while authenticating is a 500;
/// an authenticated caller without tenant membership is a 403.
#[derive(Debug)]
pub struct PierreAuthHook {
    /// Shared server resources for auth + tenant resolution.
    pub resources: Arc<ServerContext>,
}

impl PierreAuthHook {
    /// The scope this request's tool needs and the caller does not hold.
    ///
    /// `None` for anything that is not a `tools/call` — `initialize`,
    /// `tools/list` and the rest disclose nothing an authenticated caller is
    /// not entitled to, and the catalog is already filtered per principal.
    /// `None` too for a tool the registry does not know: an unknown name is the
    /// dispatcher's error to report, and answering `insufficient_scope` here
    /// would tell an unauthorized caller which names exist.
    fn missing_scope_for(
        &self,
        request: &JsonRpcRequest,
        granted: &[OAuthScope],
    ) -> Option<OAuthScope> {
        let name = called_tool(request)?;
        if self.calls_agent_write_tool(request) {
            return None;
        }
        let capabilities = self.resources.mcp.tool_registry.get(name)?.capabilities();
        missing_scope(granted, capabilities)
    }

    /// The step-up scope a `tools/call` in `request` is challenged with.
    ///
    /// A call under a consent grant's ceiling that the ceiling refuses and a
    /// one-off question would open ([`tool_access::step_up_cure`]), while the
    /// step-up screen is worded, from a client that can complete a step-up
    /// ([`host_profile::may_step_up`]: its metadata document declares a Host
    /// Profile T2, or, with no metadata document, this request does); `None`
    /// for every other request, which the dispatch chokepoint refuses in band.
    async fn step_up_scope_for(
        &self,
        request: &JsonRpcRequest,
        auth: &AuthResult,
    ) -> Option<String> {
        let ceiling = auth.ceiling.as_ref()?;
        let name = called_tool(request)?;
        if !consent_strings::step_up_worded(&self.resources.mcp.messaging_strings_registry) {
            return None;
        }
        let args = request
            .params
            .as_ref()
            .and_then(|params| params.get("arguments"))
            .cloned()
            .unwrap_or(Value::Null);
        let streams = tool_access::step_up_cure(
            &self.resources.mcp.tool_registry,
            (name, &args),
            &auth.scopes,
            ceiling,
        )?;
        let repos = &self.resources.common.repos;
        let call = CurableCall {
            tenant_id: &ceiling.tenant_id,
            client_id: auth.client_id.as_deref()?,
            user_id: &auth.user_id.to_string(),
            client_grant_id: &ceiling.client_grant_id,
            request_tier: request
                .params
                .as_ref()
                .and_then(|params| params.get("_meta"))
                .and_then(|meta| meta.get(meta_keys::CLIENT_CAPABILITIES))
                .and_then(host_profile::request_host_tier),
        };
        if !host_profile::may_step_up(
            repos.oauth2_server.as_ref(),
            repos.host_profile_claims.as_ref(),
            call,
        )
        .await
        {
            return None;
        }
        Some(step_up_scope::challenge_scope(
            &OAuthScope::render_granted(&auth.scopes),
            &streams,
        ))
    }

    /// Put the call `request` names on the admin audit trail as `refused`
    /// when it is an admin-only `tools/call` this hook turns away: the
    /// refusal never reaches the dispatcher, which records every other one
    /// (EFVP 9.4d). Any other request writes nothing.
    async fn record_refusal(&self, request: &JsonRpcRequest, user_id: Uuid, tenant: Option<&str>) {
        let Some(tool_name) = called_tool(request) else {
            return;
        };
        // Recorded once the credential was admitted; a refused one names none.
        let credential = support::credential();
        record_refused_admin_call(
            &*self.resources,
            &RefusedAdminCall {
                tool_name,
                user_id,
                tenant_id: tenant,
                transport: Transport::McpHttp,
                protocol: "mcp",
                credential: credential.as_ref(),
            },
        )
        .await;
    }
}

/// The tool a `tools/call` names; `None` for any other request.
fn called_tool(request: &JsonRpcRequest) -> Option<&str> {
    if request.method != "tools/call" {
        return None;
    }
    request
        .params
        .as_ref()
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
}

/// What an MCP request did, for its usage row: the tool a `tools/call`
/// names, otherwise the JSON-RPC method.
fn mcp_operation(request: &JsonRpcRequest) -> &str {
    called_tool(request).unwrap_or(&request.method)
}

/// The path the MCP engine is mounted at, which a `DPoP` proof's `htu` names
/// for a request the engine built.
const MCP_PATH: &str = "/mcp";

#[async_trait]
impl AuthHook<dyn ToolRuntime> for PierreAuthHook {
    async fn authenticate(
        &self,
        request: &JsonRpcRequest,
        _state: &Arc<dyn ToolRuntime>,
    ) -> Result<ToolContext, AuthError> {
        // The MCP resource server's identifier as the client knows it: the
        // origin it dialed, when that is one of the server's (RFC 9728 §3.3
        // has a client refuse metadata naming any other). The 401 challenges
        // point at it; a bound token may name any of the server's identifiers.
        let oauth2_server = &self.resources.common.config.oauth2_server;
        let resource_url = oauth2_server.mcp_resource_for_host(dpop_request::dialed_host(request));
        let resources = oauth2_server.mcp_resources();

        let Some(token) = request.auth_token.as_deref() else {
            return Err(AuthError::Unauthorized {
                www_authenticate: www_authenticate_challenge(resource_url, None),
            });
        };

        // The header form the middleware reads, under the scheme presented.
        let auth_header = dpop_request::authorization_value(request, token);
        let htu = dpop_request::dialed_uri(request, oauth2_server, MCP_PATH);
        let dpop = dpop_request::dpop_context(request, htu.as_deref());

        // The scoped entry point: a delegated OAuth grant authenticates here,
        // because this hook refuses any `tools/call` its scopes do not cover
        // (below) and the dispatch chokepoint refuses it again.
        let auth_result = match self
            .resources
            .auth
            .auth_middleware
            .authenticate_scoped_request_naming_caller(
                Some(&auth_header),
                &resources,
                ScopedDoor::Mcp,
                Some(&dpop),
            )
            .await
        {
            Ok(result) => result,
            Err(refusal) => {
                // A caller the credential named — an API key over its budget,
                // an owner the account-status gate turns away, a grant whose
                // consent was withdrawn — leaves its admin-only attempt on
                // the trail (EFVP 2026-11-17, decision 9.4d).
                if let Some(caller) = refusal.caller {
                    self.record_refusal(request, caller, None).await;
                }
                return Err(auth_refusal(&refusal, resource_url, &auth_header));
            }
        };
        // The usage row an API key's request writes names the tool it
        // called, not `POST /mcp`, which serves every tool.
        report_request_operation(mcp_operation(request));
        // The credential the audit trail names and a support session binds
        // to (carnet#1511), which the engine's context cannot carry to the
        // dispatcher.
        report_request_credential(auth_result.caller_credential());
        // And the ceiling of the consent grant it was admitted under, which
        // the listing and the call read back (plan slice 3).
        report_request_ceiling(auth_result.ceiling.clone());

        match extract_tenant_context_internal(
            &self.resources.common.repos,
            auth_result.user_id,
            auth_result.active_tenant_id.map(TenantId::from_uuid),
        )
        .await
        {
            Ok(Some(tenant_ctx)) => {
                // System-admin tools (e.g. system-agent management) gate on the
                // global admin role (`User.role`), not the per-tenant role: a tenant
                // owner is admin *of their tenant*, which must not grant
                // system-wide admin powers. Mirrors the executor's
                // `build_tool_context`. A global-lookup failure defaults to
                // non-admin (deny-by-default).
                let is_admin = self
                    .resources
                    .common
                    .repos
                    .users
                    .get_global(auth_result.user_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|user| user.role.is_admin());

                let ctx = build_context(
                    auth_result.user_id,
                    tenant_ctx.tenant_id,
                    is_admin,
                    &auth_result,
                    request.id.clone(),
                );

                // Scope refusal, rendered here rather than at the chokepoint,
                // because only the transport can answer with a status code —
                // RFC 6750 wants 403 carrying the challenge, and the chokepoint
                // can only raise an in-band JSON-RPC error. It reads the SAME
                // `missing_scope` derivation the chokepoint enforces, so this
                // is one predicate with two renderings, not a second gate: a
                // caller who slipped past here is still refused there.
                if let Some(missing) = self.missing_scope_for(request, &auth_result.scopes) {
                    debug!(
                        missing_scope = %missing,
                        "MCP request rejected: the caller's grant does not cover this tool"
                    );
                    let tenant = tenant_ctx.tenant_id.to_string();
                    self.record_refusal(request, auth_result.user_id, Some(&tenant))
                        .await;
                    return Err(AuthError::InsufficientScope {
                        www_authenticate: insufficient_scope_challenge(
                            resource_url,
                            &missing.to_string(),
                        ),
                        reason: format!(
                            "The grant does not cover this tool; '{missing}' is required"
                        ),
                    });
                }

                // A call a step-up would cure, rendered here for the reason
                // the scope refusal is: the dispatch chokepoint answers the
                // same call in band, from the same predicate.
                // Boxed: the hook's future rides in every request's.
                let tenant = tenant_ctx.tenant_id.to_string();
                let write_scope =
                    Box::pin(self.write_step_up_scope_for(request, &auth_result, &tenant)).await;
                let scope = match write_scope {
                    Some(scope) => Some(scope),
                    None => Box::pin(self.step_up_scope_for(request, &auth_result)).await,
                };
                if let Some(scope) = scope {
                    debug!(
                        scope,
                        "MCP request rejected: a step-up would open what this tool reads"
                    );
                    return Err(AuthError::InsufficientScope {
                        www_authenticate: insufficient_scope_challenge(resource_url, &scope),
                        reason: "The athlete's one-off approval is needed for this tool".to_owned(),
                    });
                }

                Ok(ctx)
            }
            Ok(None) => {
                self.record_refusal(request, auth_result.user_id, None)
                    .await;
                Err(AuthError::Forbidden {
                    reason: "User must be assigned to a tenant to execute tools".to_owned(),
                })
            }
            Err(e) => {
                log_tenant_failure(auth_result.user_id, &e);
                self.record_refusal(request, auth_result.user_id, None)
                    .await;
                Err(AuthError::Forbidden {
                    reason: "Failed to extract tenant context".to_owned(),
                })
            }
        }
    }
}

/// Default fast-path budget (ms) before a declared-tasks call converts into a
/// task handle. Under it, cache-warm and API-backed work answers inline, so
/// repeat callers never pay a poll round trip for sub-second results.
const DEFAULT_TASK_FAST_PATH_MS: u64 = 10_000;

/// Fast-path budget, as the server's config holds it
/// (`PIERRE_MCP_TASK_FAST_PATH_MS`, else [`DEFAULT_TASK_FAST_PATH_MS`]). `0`
/// converts every declared task-capable call into a handle, which is how the
/// integration suite exercises the asynchronous path deterministically.
fn task_fast_path_budget(timeouts: &ServerTimeouts) -> Duration {
    Duration::from_millis(
        timeouts
            .mcp_task_fast_path_ms
            .unwrap_or(DEFAULT_TASK_FAST_PATH_MS),
    )
}

/// Run the full post-auth pierre tool call.
///
/// Owned inputs so the same future can run on the caller's stack (the inline
/// path) or detached behind a task handle when the fast-path budget expires.
async fn run_dispatch(
    resources: Arc<ServerContext>,
    state: Arc<dyn ToolRuntime>,
    ctx: ToolContext,
    name: String,
    arguments: Value,
) -> ToolResponse {
    let Some(user_id) = ctx.user_id.as_deref().and_then(|s| Uuid::parse_str(s).ok()) else {
        return ToolResponse::error("Missing or invalid user identity in context".to_owned());
    };
    let Some(tenant_id) = ctx.tenant_id.as_deref().and_then(parse_tenant_id) else {
        return ToolResponse::error("Missing or invalid tenant identity in context".to_owned());
    };

    // The grant is bound inside `dispatch_tool_call`, which is the level every
    // caller funnels through — including the benchmark and the e2e tests, which
    // reach it without passing here.
    ToolHandlers::dispatch_tool_call(
        &resources, &state, &ctx, user_id, tenant_id, &name, arguments,
    )
    .await
}

/// Unwrap a joined tool-call result, converting a panic into an error response.
fn join_to_response(joined: Result<ToolResponse, JoinError>) -> ToolResponse {
    joined.unwrap_or_else(|e| {
        error!(error = %e, "Tool call task failed to join");
        ToolResponse::error("Tool execution failed unexpectedly".to_owned())
    })
}

/// How often a running task's follower re-reads its row. The run's token is
/// the fast path, fired by a cancel answered here or carried by
/// [`TaskSignals`]; this read is the backstop for a signal lost while a
/// listener reconnected, for a replica whose listener could not start, and
/// for expiry, which no signal announces.
const CANCEL_BACKSTOP_INTERVAL: Duration = Duration::from_secs(15);

/// Await the worker, raising the scoped cancel flag when the run's
/// cancellation token fires or the task store shows the task cancelled or
/// gone — the relay half of cooperative cancellation.
async fn await_work_relaying_cancel(
    manager: &TaskManager,
    run: &TaskRun,
    mut work: JoinHandle<ToolResponse>,
    cancel_flag: &AtomicBool,
) -> ToolResponse {
    let cancelled = run.cancellation();
    loop {
        tokio::select! {
            joined = &mut work => return join_to_response(joined),
            // A tasks/cancel answered by this replica, or by another one
            // whose cancel the task signal listener carried here, fires the
            // run's token at once.
            () = cancelled.cancelled(), if !cancel_flag.load(Ordering::Relaxed) => {
                debug!(task_id = %run.id(), "Task cancelled — flagging the worker");
                cancel_flag.store(true, Ordering::Relaxed);
            }
            () = sleep(CANCEL_BACKSTOP_INTERVAL) => {
                relay_cancel_once(manager, run, cancel_flag).await;
            }
        }
    }
}

/// One store check: fire the run's token if the task turned `cancelled`, or
/// if its row is gone. Reads skip a row past its `expires_at_ms`, so an
/// expired task reads as absent before the sweeper deletes it; nobody can
/// read or settle its result any more, so the worker has nothing left to
/// write for. The token, not just the flag, so an operation parked waiting
/// for input it will never get wakes too.
async fn relay_cancel_once(manager: &TaskManager, run: &TaskRun, cancel_flag: &AtomicBool) {
    if cancel_flag.load(Ordering::Relaxed) {
        return;
    }
    match manager.get(run.owner(), run.id()).await {
        Ok(task) if task.status() == TaskStatus::Cancelled => {
            debug!(task_id = %run.id(), "Task cancelled — flagging the worker");
            run.cancellation().cancel();
        }
        Err(TaskError::NotFound(_)) => {
            debug!(task_id = %run.id(), "Task expired — flagging the worker");
            run.cancellation().cancel();
        }
        Ok(_) | Err(_) => {}
    }
}

/// Await the detached tool call and settle its task with the terminal result,
/// relaying a `tasks/cancel` to the worker while it runs.
///
/// The engine transitions the task row to `cancelled` synchronously when the
/// client asks; the worker only learns of it through this follower, which
/// watches the run's cancellation token (a cancel answered by this replica or
/// carried here by [`TaskSignals`]) and re-reads the store as a backstop, and
/// flips the scoped cancel flag so
/// a tool with a natural stopping point (the plan-push entry loop) stops
/// instead of writing on. Cancellation stays cooperative and best-effort — a
/// worker mid-provider-call finishes that call first.
///
/// A tool result whose `isError` is true still completes the task — `failed`
/// is reserved for execution-level faults (panics, unserializable results).
/// A settle refused because the client cancelled the task meanwhile is the
/// cooperative-cancellation contract working, not an error.
async fn settle_task(
    manager: Arc<TaskManager>,
    run: TaskRun,
    work: JoinHandle<ToolResponse>,
    cancel_flag: Arc<AtomicBool>,
) {
    let response = await_work_relaying_cancel(&manager, &run, work, &cancel_flag).await;
    let task_id = run.id().clone();
    let settled = if let Ok(Value::Object(result)) = serde_json::to_value(&response) {
        run.complete(result).await
    } else {
        let mut error = Map::new();
        error.insert("code".to_owned(), Value::from(ERROR_INTERNAL_ERROR));
        error.insert(
            "message".to_owned(),
            Value::from("Tool result could not be serialized"),
        );
        run.fail(error).await
    };
    if let Err(e) = settled {
        debug!(task_id = %task_id, error = %e, "Task settle refused (cancelled or expired)");
    }
}

/// Host-owned tool surface backed by the rich
/// [`pierre_tool_runtime::registry::ToolRegistry`].
///
/// `list_tools` filters by the caller's tenant/admin state; `call_tool` runs the
/// full post-auth flow (enablement, quota, execution, OAuth-notification
/// augmentation, usage recording). The caller is already authenticated by
/// [`PierreAuthHook`]; the context carries the resolved identity.
#[derive(Debug)]
pub struct PierreToolDispatcher {
    /// Shared server resources owning the tool registry + selection service.
    resources: Arc<ServerContext>,
    /// Task lifecycle manager over the durable `mcp_tasks` store. Arc because
    /// the same instance is installed on the engine (which serves `tasks/get`)
    /// and cloned into detached completion followers.
    task_manager: Arc<TaskManager>,
    /// Carrier for cancels and input answered by another replica; its
    /// listener starts with the first task this process mints.
    task_signals: TaskSignals,
}

impl PierreToolDispatcher {
    /// Build the dispatcher and its task manager over the shared resources.
    #[must_use]
    pub fn new(resources: Arc<ServerContext>) -> Self {
        let store = Arc::new(PierreTaskStore::new(
            resources.common.repos.mcp_tasks.clone(),
        ));
        let task_signals = TaskSignals::for_database(&resources.agent.database);
        let task_manager = Arc::new(
            task_signals.install(TaskManager::with_options(
                store,
                // The mcp_task_sweeper service reclaims expired rows, so the
                // manager runs no sweep of its own.
                TaskOptions::host_swept()
                    .with_ttl_ms(Some(MCP_TASK_TTL_MS))
                    .with_poll_interval_ms(MCP_TASK_POLL_INTERVAL_MS),
            )),
        );
        Self {
            resources,
            task_manager,
            task_signals,
        }
    }

    /// The task manager, shared with the engine via
    /// [`McpServer::with_task_manager`] so `tasks/get`/`update`/`cancel` read
    /// the same durable store the dispatcher settles into.
    #[must_use]
    pub fn task_manager(&self) -> &Arc<TaskManager> {
        &self.task_manager
    }
    /// Resolve the tenant-filtered schemas for a caller.
    ///
    /// Combines the `ToolSelectionService` catalog (non-admin tools enabled for
    /// this caller) with feature-flag tools not tracked by the catalog (agents,
    /// mobility). When `user_id` is present, per-user tool overrides are
    /// overlaid on top of the tenant computation so a tool disabled for this
    /// user is hidden from discovery (and a user-enabled tool becomes visible).
    ///
    /// `is_enabled` is the bit `tools/call` refuses on
    /// (`is_tool_enabled_for_user`), so a tool the tenant's plan does not cover
    /// is left out here instead of being offered and refused. A client's list
    /// therefore moves when the plan does.
    async fn tenant_filtered_schemas(
        &self,
        tenant_id: TenantId,
        user_id: Option<Uuid>,
    ) -> Vec<ToolSchema> {
        let effective = match user_id {
            Some(uid) => {
                self.resources
                    .mcp
                    .tool_selection
                    .get_effective_tools_for_user(tenant_id, uid)
                    .await
            }
            None => {
                self.resources
                    .mcp
                    .tool_selection
                    .get_effective_tools(tenant_id)
                    .await
            }
        };
        match effective {
            Ok(all_effective_tools) => {
                let enabled_names: Vec<String> = all_effective_tools
                    .iter()
                    .filter(|t| t.is_enabled)
                    .map(|t| t.tool_name.clone())
                    .collect();
                let all_catalogued_names: Vec<String> = all_effective_tools
                    .into_iter()
                    .map(|t| t.tool_name)
                    .collect();

                // Every enabled tool, the admin tools included: who is offered
                // which is the access predicate's, run on the whole listing.
                let mut schemas = self
                    .resources
                    .mcp
                    .tool_registry
                    .list_schemas_by_name_set(&enabled_names);

                let uncatalogued = self
                    .resources
                    .mcp
                    .tool_registry
                    .uncatalogued_schemas(&all_catalogued_names);
                schemas.extend(uncatalogued);
                // Each half comes out of the registry in name order, but the
                // concatenation does not: re-sort so a non-admin `tools/list`
                // is ordered like the admin one (cache prefix, ETag, fixture).
                schemas.sort_by(|a, b| a.name.cmp(&b.name));

                schemas
            }
            Err(e) => {
                warn!(
                    "tools/list: failed to get tenant tools for {}: {}, falling back to the athlete tools",
                    tenant_id, e
                );
                // The athlete tools alone, the access predicate run after: an
                // admin or a coach on a failed catalogue read is offered no
                // more than an athlete, which fails closed.
                self.resources.mcp.tool_registry.athlete_audience_schemas()
            }
        }
    }
}

#[async_trait]
impl ToolDispatcher<dyn ToolRuntime> for PierreToolDispatcher {
    async fn list_tools(&self, state: &Arc<dyn ToolRuntime>, ctx: &ToolContext) -> Vec<Tool> {
        record_caller(ctx);
        // A support session started through this connection lists the user's
        // tools, and the one that ends it (carnet#1511). A session that cannot
        // be read lists nothing rather than the admin's own tools.
        let credential = support::credential();
        let support = match support::live(&self.resources, ctx, credential.as_ref()).await {
            Ok(support) => support,
            Err(e) => {
                error!(error = %e, "tools/list: the support-session lookup failed; listing nothing");
                return Vec::new();
            }
        };
        let as_user = support.as_ref().map(|live| support::as_user(ctx, live));
        let ctx = as_user.as_ref().unwrap_or(ctx);
        let tenant_id = ctx.tenant_id.as_deref().and_then(parse_tenant_id);
        let user_id = ctx.user_id.as_deref().and_then(|s| Uuid::parse_str(s).ok());
        let mut schemas = match (tenant_id, user_id) {
            // `tools/call` refuses a caller with no user or no tenant
            // (`run_dispatch`), so such a caller — the stdio transport, which
            // carries no bearer — is offered nothing to invoke.
            (None, _) | (_, None) => Vec::new(),
            // The role decides what is offered of this listing, below.
            (Some(tenant_id), Some(user_id)) => {
                self.tenant_filtered_schemas(tenant_id, Some(user_id)).await
            }
        };

        // A tool this deployment can only fail is not offered.
        deployment_tools::retain_answerable(
            &self.resources.mcp.tool_registry,
            &mut schemas,
            state.config(),
        );

        // Who is asking decides the rest (carnet#1511): every caller of this
        // dispatcher is an MCP client outside Dravr's own surfaces, the same
        // declaration `route_tool_call` makes for its calls; the credential's
        // grant narrows it; and the role, read live from the user and kept
        // nowhere, adds the coach tools for a human coach and every tool for
        // an admin. `/mcp` holds no session and the list is `ttlMs: 0`,
        // `cacheScope: private`. A caller with no user is listed nothing
        // above, so nothing is resolved here.
        if let Some(user_id) = user_id {
            let granted = OAuthScope::parse_granted(&ctx.scopes.join(" "));
            let ceiling = support::ceiling();
            let caller = Caller {
                role: CallerRole::resolve(&self.resources.common.repos, user_id).await,
                grant: &granted,
                transport: Some(Transport::McpHttp),
                support_session: support.is_some(),
                ceiling: ceiling.as_ref(),
                package: offered_package(
                    credential.as_ref(),
                    &self.resources.mcp.messaging_strings_registry,
                ),
            };
            tool_access::retain_offered(&self.resources.mcp.tool_registry, &mut schemas, &caller);
        }
        if support.is_some() {
            schemas.extend(
                self.resources
                    .mcp
                    .tool_registry
                    .list_schemas_by_name_set(&[END_TOOL.to_owned()]),
            );
            schemas.sort_by(|a, b| a.name.cmp(&b.name));
        }

        // A guided flow does not narrow this listing: it is the same whether or
        // not a walk is running, so the agent's cached prefix survives the walk
        // starting and ending (carnet#1256). `save_training_plan` refuses a
        // mid-walk save on every path, this one included.
        let registry = &self.resources.mcp.tool_registry;
        let tools = schemas
            .into_iter()
            .map(|schema| published_tool(registry, schema))
            .collect();
        // Signed over the definition as served, after every narrowing above:
        // a narrowed variant has its own hash and its own signature.
        self.resources.mcp.tool_def_sigs.stamp(tools).await
    }

    async fn call_tool(
        &self,
        name: &str,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        arguments: Value,
    ) -> CallToolOutcome {
        record_caller(ctx);
        // A name no tool is registered under is MCP's unknown-tool protocol
        // error (-32602), which the engine frames. A registered tool this
        // caller may not run is still refused in-band by `run_dispatch`, as an
        // error result that says why.
        if !self.resources.mcp.tool_registry.contains(name) {
            return CallToolOutcome::UnknownTool;
        }

        // A support session started through this connection serves the call
        // as the user, inside the session (carnet#1511); the two session
        // tools run as the admin. The connection is declared either way, for
        // the session tools to bind to.
        let credential = support::credential();
        let (call_ctx, session) = match support::live(&self.resources, ctx, credential.as_ref())
            .await
        {
            Ok(Some(live)) if !support::runs_as_admin(name) => {
                (support::as_user(ctx, &live), Some(live.grant()))
            }
            Ok(_) => (ctx.clone(), None),
            Err(e) => {
                error!(tool = name, error = %e, "tools/call: the support-session lookup failed");
                return CallToolOutcome::Immediate(Box::new(ToolResponse::error(
                    "Whether this connection is in a support session could not be read; please \
                     retry"
                        .to_owned(),
                )));
            }
        };
        let ctx = &call_ctx;
        // Captured by value, as the credential is: a task-local does not
        // cross the spawn of a call converted into a task. With this
        // request's own Host Profile claim, which a step-up child's T2 asks
        // on every call (carnet#1544 slice 4b).
        let ceiling = support::call_ceiling(ctx);
        let dispatch = |resources: Arc<ServerContext>, state: Arc<dyn ToolRuntime>| {
            CALLER_CREDENTIAL.scope(
                credential.clone(),
                SUPPORT_SESSION.scope(
                    session.clone(),
                    ai_scope::under_grant(
                        ceiling.clone(),
                        run_dispatch(
                            resources,
                            state,
                            ctx.clone(),
                            name.to_owned(),
                            arguments.clone(),
                        ),
                    ),
                ),
            )
        };

        // The asynchronous path is opt-in twice over: the client must declare
        // the tasks extension on this request, and the tool must have declared
        // task support on its own definition. Everything else answers inline.
        let declares_tasks = match self.resources.mcp.tool_registry.task_support(name) {
            Some(TaskSupport::Optional) => true,
            // `Forbidden`, and a tool that declared nothing, answer inline.
            // Nothing declares `Required`: `conversions::task_capable` is the
            // only way to set the block and it always says `Optional`, so the
            // fast-path budget can still answer a cache-warm call inline.
            // Declaring `Required` means first teaching this seam to refuse a
            // client that did not declare the extension, which is why the arm is
            // spelled out rather than swept into a wildcard.
            Some(TaskSupport::Forbidden | TaskSupport::Required) | None => false,
        };
        if !(ctx.supports_tasks() && declares_tasks) {
            return CallToolOutcome::Immediate(Box::new(
                dispatch(self.resources.clone(), state.clone()).await,
            ));
        }

        // Spawn the call so it can outlive this request if it exceeds the
        // budget; under budget the client gets the result inline and no task
        // row is ever minted, so cache-warm repeat callers never regress.
        // The cancel flag is scoped around the whole future up front — it
        // costs nothing on the fast path and is the only way a later
        // tasks/cancel can reach a worker already in flight.
        let cancel_flag = Arc::new(AtomicBool::new(false));
        // In the current span, so the detached work stays in this request's
        // trace instead of starting a root of its own.
        let mut work = tokio::spawn(
            scoped_with_cancel_flag(
                cancel_flag.clone(),
                dispatch(self.resources.clone(), state.clone()),
            )
            .in_current_span(),
        );
        let budget = task_fast_path_budget(&self.resources.common.config.timeouts);
        match timeout(budget, &mut work).await {
            Ok(joined) => CallToolOutcome::Immediate(Box::new(join_to_response(joined))),
            Err(_budget_elapsed) => {
                let owner = TaskOwner {
                    user_id: ctx.user_id.clone(),
                    tenant_id: ctx.tenant_id.clone(),
                };
                self.task_signals.ensure_listening(&self.task_manager).await;
                match self.task_manager.create(&owner).await {
                    Ok(run) => {
                        let task = run.task().clone();
                        // Detached past the response: with CPU only while a
                        // request is in flight (carnet#1352) it can stall or
                        // die with the instance, and the row would stay
                        // `working`. The stale pass of the MCP task sweeper
                        // (`mcp_task_sweeper::STALE_AFTER`) fails such a row,
                        // so the polling client retries instead of waiting out
                        // the TTL.
                        tokio::spawn(settle_task(
                            self.task_manager.clone(),
                            run,
                            work,
                            cancel_flag,
                        ));
                        CallToolOutcome::Task(Box::new(task))
                    }
                    Err(e) => {
                        // No durable handle can be minted, so the honest
                        // answer is a retryable error. The spawned work keeps
                        // running detached — its cache write-throughs make the
                        // retry cheap.
                        error!(tool = name, error = %e, "Failed to mint MCP task handle");
                        CallToolOutcome::Immediate(Box::new(ToolResponse::error(
                            "Task store unavailable; please retry".to_owned(),
                        )))
                    }
                }
            }
        }
    }
}

/// Parse a tenant id string into a [`TenantId`], or `None` when malformed.
fn parse_tenant_id(value: &str) -> Option<TenantId> {
    Uuid::parse_str(value).ok().map(TenantId::from_uuid)
}

/// Build the platform's rich [`ServerCapabilities`] for `initialize`/`discover`.
///
/// Advertises prompts, resources and tools — the areas this server answers —
/// plus the tenant-level `OAuth2` endpoints (resolved from the configured base
/// URL) under `experimental`, the one place the specification lets a server
/// advertise a capability it does not define. It emits no log notifications
/// and offers no argument completion, so it claims neither `logging` nor
/// `completions`; sampling and roots are client capabilities.
fn server_capabilities() -> ServerCapabilities {
    let base_url = get_server_config().map_or_else(
        || "http://localhost:8081".to_owned(),
        |c| c.base_url.clone(),
    );
    let oauth2 = OAuth2Capability {
        discovery_url: format!("{base_url}/.well-known/oauth-authorization-server"),
        authorization_endpoint: format!("{base_url}/oauth2/authorize"),
        token_endpoint: format!("{base_url}/oauth2/token"),
        registration_endpoint: format!("{base_url}/oauth2/register"),
    };

    ServerCapabilities {
        experimental: None,
        prompts: Some(PromptsCapability {
            list_changed: Some(false),
        }),
        resources: Some(ResourcesCapability {
            subscribe: Some(false),
            list_changed: Some(false),
        }),
        tools: Some(ToolsCapability {
            list_changed: Some(false),
        }),
        ..Default::default()
    }
    .with_oauth2(oauth2)
}

/// Build the platform's [`McpServer`] over the shared [`ToolRuntime`] façade.
///
/// The rich tool registry, per-tenant filtering, quota, and protocol areas are
/// supplied through the three host seams; the engine's own (empty) registry is
/// unused. Reused by both the HTTP route layer and the stdio binary entry point.
///
/// The `Origin` allowlist comes from `MCP_ALLOWED_ORIGINS`
/// ([`McpConfig::allowed_origins`]) rather than the CORS list, which is
/// wildcarded in deployed environments; the HTTP transport rejects a
/// present-but-unlisted origin with 403 before authentication.
///
/// [`McpConfig::allowed_origins`]: pierre_config::mcp::McpConfig::allowed_origins
#[must_use]
pub fn build_mcp_server(resources: Arc<ServerContext>) -> Arc<McpServer<dyn ToolRuntime>> {
    let state: Arc<dyn ToolRuntime> = resources.clone();
    let supported: Vec<String> = SUPPORTED_VERSIONS.iter().map(|v| (*v).to_owned()).collect();
    let allowed_origins = resources.common.config.mcp.allowed_origins.clone();

    // One TaskManager serves both halves of the extension: the dispatcher
    // mints and settles handles, the engine answers tasks/get/update/cancel.
    // Installing it is also what makes the engine advertise the extension.
    let dispatcher = PierreToolDispatcher::new(resources.clone());
    let task_manager = dispatcher.task_manager().clone();

    // Natural-language instructions advertised to MCP clients in `initialize`:
    // the catalogue's `mcp_server_instructions` prompt, resolved per handshake
    // so a synced edit reaches the next client to connect without a redeploy.
    let instructions = Arc::new(CatalogueInstructions {
        resources: resources.clone(),
    });

    let server = McpServer::new(
        server_name_multitenant(),
        SERVER_VERSION,
        ToolRegistry::new(),
        state,
    )
    .with_capabilities(server_capabilities())
    .with_instructions_source(instructions)
    .with_supported_versions(supported)
    .with_allowed_origins(allowed_origins)
    // A key-bound token arrives as `Authorization: DPoP` (RFC 9449 §7.1).
    .with_dpop_scheme()
    .with_auth_hook(Arc::new(PierreAuthHook {
        resources: resources.clone(),
    }))
    .with_tool_dispatcher(Arc::new(dispatcher))
    .with_task_manager(task_manager)
    .with_method_handler(Arc::new(PierreMethodHandler { resources }))
    .with_observer(Arc::new(RequestSpanObserver));

    Arc::new(server)
}

#[cfg(test)]
mod tests {
    use super::{tool_auth_method, AuthMethod};
    use pierre_auth::auth::{AuthMethod as Credential, AuthResult};
    use pierre_auth::oauth2_server::first_party::{MOBILE_CLIENT_ID, WEB_CLIENT_ID};
    use pierre_core::permissions::scopes::OAuthScope;
    use uuid::Uuid;

    /// A JWT's authentication naming `client_id`, with `scopes`.
    fn jwt(client_id: Option<&str>, scopes: Vec<OAuthScope>) -> AuthResult {
        AuthResult {
            user_id: Uuid::new_v4(),
            auth_method: Credential::JwtToken {
                tier: "starter".to_owned(),
                impersonation: None,
            },
            active_tenant_id: None,
            scopes,
            client_id: client_id.map(str::to_owned),
            grant_id: None,
            client_grant_id: None,
            session_family: None,
            ceiling: None,
        }
    }

    #[test]
    fn a_jwt_an_application_holds_is_oauth2_whatever_its_grant() {
        for scopes in [OAuthScope::default_grant(), OAuthScope::self_grant()] {
            assert_eq!(
                tool_auth_method(&jwt(Some("mcp_client_test"), scopes.clone())),
                AuthMethod::OAuth2,
                "{scopes:?}"
            );
        }
    }

    #[test]
    fn a_session_is_a_jwt_bearer_whichever_app_it_names() {
        for client_id in [Some(WEB_CLIENT_ID), Some(MOBILE_CLIENT_ID), None] {
            assert_eq!(
                tool_auth_method(&jwt(client_id, OAuthScope::self_grant())),
                AuthMethod::JwtBearer,
                "{client_id:?}"
            );
        }
    }
}
