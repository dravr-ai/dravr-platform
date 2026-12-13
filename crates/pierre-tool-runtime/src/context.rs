// ABOUTME: Defines ToolExecutionContext which provides tools with access to resources and user context.
// ABOUTME: This replaces scattered parameter passing with a unified context object.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Tool Execution Context
//!
//! Provides a unified context object for tool execution, containing:
//! - User and tenant identity
//! - Access to shared server resources
//! - Request tracing information
//! - Authentication method details
//!
//! This design eliminates the need to pass multiple parameters through
//! tool execution chains and provides consistent access to resources.

use dravr_cageux::config::intelligence::IntelligenceConfig;
use pierre_core::models::TenantId;
use pierre_core::permissions::scopes::OAuthScope;
use std::fmt;
use std::sync::Arc;

use dravr_tronc::mcp::tool::ToolContext as TroncToolContext;
use serde_json::Value;
use uuid::Uuid;

use crate::read_subject::ReadSubject;
use crate::runtime::ToolRuntime;
use crate::tool_selection::ToolSelectionService;
use pierre_auth::auth::{refuse_support_session, ImpersonationGrant};
use pierre_cache::Cache;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::User;
use pierre_database::backends::factory::Database;
use pierre_database::repositories::admin_audit::AdminAuditRepository;
use pierre_providers::ProviderRegistry;
use pierre_services::locale::resolve_user_locale;

tokio::task_local! {
    /// Originating Pierre conversation id for the in-flight tool call.
    ///
    /// The third-party tronc `ToolContext` (which backs every satellite) carries
    /// only host-agnostic identity strings and cannot be extended with a
    /// conversation field. [`crate::protocol::executor::UniversalExecutor`]
    /// therefore opens this task-local scope around `McpTool::execute` for the
    /// duration of one tool call, and [`ToolExecutionContext::from_tronc`] reads
    /// it back so a tool can correlate detached work (e.g. a background activity
    /// backfill) with the channel that triggered it. The value is constant for
    /// the executor's per-turn lifetime; concurrent turns run in separate tokio
    /// tasks, so the slot never crosses turns. Absent (the scope is never
    /// entered) for MCP-direct / A2A / SSE calls that have no conversation.
    pub static CONVERSATION_ID: Option<String>;

    /// Tenant that owns the originating conversation's row, for the in-flight
    /// tool call.
    ///
    /// Scoped alongside [`CONVERSATION_ID`] and read back the same way. It
    /// exists because the two tenants a chat turn carries can differ: a shared
    /// room's conversation row lives under the channel/bot tenant while the
    /// tool call runs under the athlete's own — so a tool that loads the
    /// conversation under its own tenant alone misses the row on every room
    /// turn. Absent for MCP-direct / A2A / SSE calls and equal to the caller's
    /// tenant on DM and web turns.
    pub static CONVERSATION_TENANT: Option<Uuid>;

    /// The agent the in-flight tool call's turn answers as.
    ///
    /// Scoped alongside [`CONVERSATION_ID`] and read back the same way. A
    /// turn can answer as an agent other than the one its conversation is
    /// bound to — the mentioned agent on a `@handle` turn, the room's agent on
    /// a shared-room turn — and a tool that records who wrote something (a
    /// plan week, an outline) must name the agent the athlete was talking to,
    /// not the conversation's default. Absent for MCP-direct / A2A / SSE
    /// calls, and for a chat turn that answers as no agent.
    pub static TURN_AGENT_ID: Option<String>;

    /// The locale the in-flight tool call's turn is conducted in.
    ///
    /// Resolved from the athlete's message, which can differ from the
    /// profile's stored locale: a tool that renders athlete-visible text (the
    /// activity list the messaging envelope ships as its own block) must
    /// match the reply around it, whatever the profile says. The turn service
    /// scopes it around the whole turn;
    /// [`crate::protocol::executor::UniversalExecutor::new`] reads it and
    /// re-scopes it around each tool body, which may run on another task. Absent for MCP-direct / A2A / SSE calls, which fall back to the
    /// stored locale.
    pub static TURN_LOCALE: Option<String>;

    /// Whether the in-flight tool call's turn was posted where only the
    /// caller reads the reply.
    ///
    /// `Some(false)` on a turn other people read: a group's room, or a
    /// messaging group chat no group is bound to (carnet#1421). The
    /// conversation row cannot tell that chat from a direct message — both
    /// carry no group — so a tool that publishes another athlete's data only
    /// where the caller alone reads it asks this. `pierre_chat_pipeline::run`
    /// scopes it around the whole turn from the turn's input; the executor
    /// reads it and re-scopes it around each tool body, as it does
    /// [`TURN_LOCALE`]. Absent for MCP-direct / A2A / SSE calls.
    pub static TURN_DIRECT_MESSAGE: Option<bool>;

    /// The chat turn the in-flight tool call answers, and the athlete's
    /// message that asked it ([`TurnAsk`]).
    ///
    /// `pierre_chat_pipeline::run_turn` scopes it once the turn's prompt is
    /// stored; the executor reads it and re-scopes it around each tool body,
    /// as it does [`TURN_LOCALE`]. A read that outlives its turn records it,
    /// so its follow-up can tell whether the athlete has asked something
    /// newer since. Absent for MCP-direct / A2A / SSE calls.
    pub static TURN_ASK: Option<TurnAsk>;

    /// Guardian turn token for the in-flight tool call.
    ///
    /// Scoped by the executor
    /// around `McpTool::execute` so a tool that dispatches NESTED tool calls
    /// (e.g. an analytics tool that internally reads `get_activities`) builds its
    /// child [`crate::protocol::executor::UniversalExecutor`] on the SAME turn
    /// key. Without this, a nested `UniversalExecutor::new` (which does not call
    /// `with_turn_token`) would key on a throwaway per-call nonce, and a write it
    /// makes would escape the real turn's budget.
    /// Constant for the executor's per-turn lifetime; absent for a top-level
    /// executor built outside any tool body (which sets its token explicitly).
    pub static GUARDIAN_TURN_TOKEN: Option<String>;

    /// The OAuth grant authorizing the in-flight tool call.
    ///
    /// Scoped by the executor around `McpTool::execute` for the same reason as
    /// [`GUARDIAN_TURN_TOKEN`]: a tool that dispatches NESTED calls builds a
    /// child [`crate::protocol::executor::UniversalExecutor`] via `new`, which
    /// does not call `with_scopes`. Without inheritance that child would start
    /// from the empty grant and refuse its parent's own sub-reads.
    ///
    /// It carries the grant DOWN, never widens it: a nested call runs under
    /// exactly what authorized the outer one, so a narrowly-granted third party
    /// cannot reach further by calling a tool that calls another tool.
    pub static GRANTED_SCOPES: Vec<OAuthScope>;

    /// The coached athlete the in-flight tool call reads, when it reads one.
    ///
    /// Resolved once by the dispatch chokepoint for a training-class tool
    /// ([`crate::read_subject`]), which then builds the call's context as the
    /// athlete. Scoped around the tool body so a handler can tell a coach's
    /// read of their athlete from the athlete's own call — and leave out what
    /// only the athlete's own call does, such as notifying them — and so a
    /// nested dispatch inherits the subject rather than resolving its own.
    /// `None` on every call that reads its caller's own data.
    pub(crate) static READ_SUBJECT: Option<ReadSubject>;

    /// Whether the in-flight tool call is charged to its caller's tool-call
    /// counters (carnet#2083).
    ///
    /// Scoped by the executor around each tool body for the reason
    /// [`GUARDIAN_TURN_TOKEN`] is: a nested dispatch builds its child executor
    /// via `new`, which reads this, so a call a platform-started turn's tool
    /// makes through another is not charged to the athlete either. Absent
    /// outside any tool body, where a call is charged.
    pub(crate) static TOOL_CALLS_CHARGED: bool;

    /// Who decided the in-flight tool call should run. Scoped by the chat
    /// pipeline around a read it runs on the athlete's behalf before the model
    /// has said anything; absent everywhere else, which means the model
    /// asked. Inherited by a
    /// nested dispatch on the same task, so what a prefetched tool reads
    /// through another counts as prefetched too.
    pub static DISPATCH_ORIGIN: DispatchOrigin;

    /// The admin's support session the in-flight work runs in, when an admin
    /// acting as a user made the request (carnet#1634, carnet#1511).
    ///
    /// Every REST request made under a web impersonation is served inside it
    /// (pierre-server's `request_support` layer), the web and mobile chat
    /// scope it around the whole turn, and `/mcp` and A2A around each call an
    /// admin's assistant makes in its session; the executor reads it and
    /// re-scopes it around each tool body, as it does [`TURN_LOCALE`]. What a
    /// support session may not leave behind it reads through
    /// [`refuse_in_support_session`], and a coach read it makes names the
    /// admin on the member's record. Absent on every other request, turn and
    /// call.
    pub static SUPPORT_SESSION: Option<ImpersonationGrant>;
}

/// Refuse `action` on `user_id`'s account in an admin's support session.
///
/// The in-flight chat turn names it ([`SUPPORT_SESSION`]): a connection link
/// minted for the athlete outlives the session, as every credential does.
/// The refusal is written to the admin audit trail, attributed to the admin.
///
/// # Errors
///
/// `PermissionDenied` inside a support session's turn.
pub async fn refuse_in_support_session(
    audit: &dyn AdminAuditRepository,
    user_id: Uuid,
    action: &str,
) -> AppResult<()> {
    let support = SUPPORT_SESSION.try_with(Clone::clone).ok().flatten();
    refuse_support_session(support.as_ref(), user_id, audit, action).await
}

/// The chat turn a tool call answers ([`TURN_ASK`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnAsk {
    /// The turn's correlation id (`ConversationTurnId`).
    pub turn_id: String,
    /// The persisted id of the athlete's message the turn answers; `None`
    /// on a turn whose prompt the platform composed, which stores no message.
    pub user_message_id: Option<String>,
    /// Whether that message is one asked again on its asker's behalf, in
    /// their private place (carnet#2048): its row carries the
    /// `AskedPrivately` marker, so the turn is never offered to pass it on
    /// again.
    pub asked_privately: bool,
}

/// Whether the athlete asked for what a plan write does (carnet#1841).
///
/// A change the athlete asked for applies to their live plan at once; one
/// their agent makes unasked waits in their own overlay as a proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanAsk {
    /// The athlete asked: their own turn, or a call outside any chat turn
    /// (their own client, MCP, A2A).
    Requested,
    /// Nobody asked: a turn the platform composed, with no message of the
    /// athlete's, or a call the pipeline ran on its own.
    Unprompted,
}

/// Who decided a tool call should run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DispatchOrigin {
    /// The model asked for it (the default).
    #[default]
    Model,
    /// The chat pipeline ran it before the model said anything.
    Prefetch,
}

impl DispatchOrigin {
    /// The origin of the dispatch running on this task.
    pub(crate) fn current() -> Self {
        DISPATCH_ORIGIN
            .try_with(|origin| *origin)
            .unwrap_or_default()
    }
}

/// The conversation the in-flight tool call runs in, read from
/// [`CONVERSATION_ID`]; `None` outside a chat turn or outside any tool body.
///
/// Readable anywhere in the tool body's own task, which is what lets code that
/// never sees the [`ToolExecutionContext`] — a notification trigger deep in an
/// analytics handler — name the thread its tool is answering in.
#[must_use]
pub fn scoped_conversation_id() -> Option<String> {
    CONVERSATION_ID.try_with(Clone::clone).ok().flatten()
}

/// The coached athlete the in-flight tool call reads, read from the
/// `READ_SUBJECT` task-local; `None` when it reads its caller's own data, and
/// outside any tool body.
#[must_use]
pub fn scoped_read_subject() -> Option<ReadSubject> {
    READ_SUBJECT.try_with(Clone::clone).ok().flatten()
}

/// How the user authenticated for this request.
///
/// Useful for audit logging and determining available permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    /// JWT Bearer token (most common)
    JwtBearer,
    /// API key authentication
    ApiKey,
    /// OAuth 2.0 token from MCP OAuth flow
    OAuth2,
    /// MCP client registration token
    McpClient,
    /// Messaging channel link (`Telegram`, `WhatsApp`, `Discord`, `Slack`,
    /// `Messenger`) authenticated via [`pierre_auth::auth::AuthMethod::ChannelLink`].
    ChannelLink,
}

impl AuthMethod {
    /// Get a string representation for logging
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::JwtBearer => "jwt_bearer",
            Self::ApiKey => "api_key",
            Self::OAuth2 => "oauth2",
            Self::McpClient => "mcp_client",
            Self::ChannelLink => "channel_link",
        }
    }

    /// Parse the label produced by [`Self::as_str`] back into an `AuthMethod`,
    /// falling back to [`Self::JwtBearer`] for an unknown or absent label.
    ///
    /// Used when rebuilding a [`ToolExecutionContext`] from the host-agnostic
    /// `auth_method` string carried on a tronc `ToolContext`.
    #[must_use]
    pub fn from_label(label: &str) -> Self {
        match label {
            "api_key" => Self::ApiKey,
            "oauth2" => Self::OAuth2,
            "mcp_client" => Self::McpClient,
            "channel_link" => Self::ChannelLink,
            _ => Self::JwtBearer,
        }
    }
}

/// Context provided to every tool execution.
///
/// This struct provides tools with everything they need to execute:
/// - User and tenant identity for authorization
/// - Access to shared resources (database, providers, etc.)
/// - Request tracing information
///
/// # Arc Cloning Note
///
/// The `resources` field is `Arc<dyn ToolRuntime>` which is cloned when
/// creating new contexts. This is necessary because:
/// - `ToolRuntime` is implemented by the canonical `ServerContext`, which
///   holds expensive resources (DB pools, managers)
/// - Multiple tools may execute concurrently
/// - Arc cloning is cheap (atomic increment)
///
/// See [`crate::runtime`] for the trait definition; the production
/// impl lives on `ServerContext` in the pierre-server crate.
#[derive(Clone)]
pub struct ToolExecutionContext {
    /// Authenticated user ID (always present after auth)
    pub user_id: Uuid,
    /// Tenant ID (present for tenant-scoped operations)
    pub tenant_id: Option<Uuid>,
    /// Request ID for tracing/logging
    pub request_id: Option<Value>,
    /// Narrow runtime façade for accessing shared services.
    pub resources: Arc<dyn ToolRuntime>,
    /// Authentication method used (for audit logging)
    pub auth_method: AuthMethod,
    /// Originating Pierre conversation id when this call was surfaced from a
    /// chat turn, `None` for MCP-direct / A2A / SSE calls. Lets a tool route
    /// detached follow-up work (e.g. a background backfill push) back to the
    /// channel that triggered it.
    pub conversation_id: Option<String>,
    /// Tenant that owns [`Self::conversation_id`]'s row, when the call was
    /// surfaced from a chat turn. On a shared-room turn this is the channel
    /// tenant while [`Self::tenant_id`] is the athlete's own; see
    /// [`CONVERSATION_TENANT`].
    pub conversation_tenant_id: Option<Uuid>,
    /// The agent the originating chat turn answers as, when the call was
    /// surfaced from one that answers as an agent; see [`TURN_AGENT_ID`].
    pub turn_agent_id: Option<String>,
    /// The locale the originating chat turn is conducted in; see
    /// [`TURN_LOCALE`].
    pub turn_locale: Option<String>,
    /// Whether the originating chat turn was a direct message; see
    /// [`TURN_DIRECT_MESSAGE`]. `None` outside a chat turn.
    pub(crate) turn_direct_message: Option<bool>,
    /// The chat turn the call answers, when it came from one; see [`TURN_ASK`].
    pub turn_ask: Option<TurnAsk>,
    /// Whether the user has admin privileges (cached to avoid repeated DB queries)
    is_admin: Option<bool>,
}

impl ToolExecutionContext {
    /// Create a new context with required fields
    ///
    /// # Arguments
    ///
    /// * `user_id` - The authenticated user's ID
    /// * `tenant_id` - The tenant context for multi-tenant isolation
    /// * `resources` - Arc-wrapped tool runtime façade
    /// * `auth_method` - How the user authenticated
    #[must_use]
    pub fn new(
        user_id: Uuid,
        tenant_id: Option<TenantId>,
        resources: Arc<dyn ToolRuntime>,
        auth_method: AuthMethod,
    ) -> Self {
        Self {
            user_id,
            tenant_id: tenant_id.map(|t| t.as_uuid()),
            request_id: None,
            resources,
            auth_method,
            conversation_id: None,
            conversation_tenant_id: None,
            turn_agent_id: None,
            turn_locale: None,
            turn_direct_message: None,
            turn_ask: None,
            is_admin: None,
        }
    }

    /// Rebuild a context from the resource façade and a tronc per-call
    /// [`TroncToolContext`] (the identity the MCP dispatch layer resolved).
    ///
    /// The tronc context carries identity as host-agnostic strings; this parses
    /// them back into the platform's typed fields (`Uuid` ids, [`AuthMethod`]).
    /// An unparsable/absent user id becomes the nil UUID, and the admin flag is
    /// taken as already-resolved so tools don't re-query the database.
    ///
    /// The originating Pierre `conversation_id` is read from the
    /// [`CONVERSATION_ID`] task-local that the executor scopes around the tool
    /// call — the tronc context has no field for it, so this side-channel keeps
    /// the conversation available without extending the third-party type. It is
    /// `None` outside a scoped chat dispatch (MCP-direct / A2A / SSE).
    #[must_use]
    pub fn from_tronc(resources: &Arc<dyn ToolRuntime>, ctx: &TroncToolContext) -> Self {
        let user_id = ctx
            .user_id
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok())
            .unwrap_or_default();
        let tenant_id = ctx
            .tenant_id
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok());
        let auth_method = ctx
            .auth_method
            .as_deref()
            .map_or(AuthMethod::JwtBearer, AuthMethod::from_label);
        Self {
            user_id,
            tenant_id,
            request_id: ctx.request_id.clone(),
            resources: resources.clone(),
            auth_method,
            conversation_id: scoped_conversation_id(),
            conversation_tenant_id: CONVERSATION_TENANT.try_with(Clone::clone).ok().flatten(),
            turn_agent_id: TURN_AGENT_ID.try_with(Clone::clone).ok().flatten(),
            turn_locale: TURN_LOCALE.try_with(Clone::clone).ok().flatten(),
            turn_direct_message: TURN_DIRECT_MESSAGE.try_with(Clone::clone).ok().flatten(),
            turn_ask: TURN_ASK.try_with(Clone::clone).ok().flatten(),
            is_admin: Some(ctx.is_admin),
        }
    }

    /// Whether the athlete asked for what this call writes to their plan
    /// (carnet#1841): requested on a turn answering a message of theirs and
    /// outside any chat turn; unprompted on a turn the platform composed
    /// (it stores no message of theirs) and on a call the pipeline ran
    /// before the model said anything.
    #[must_use]
    pub fn plan_ask(&self) -> PlanAsk {
        if DispatchOrigin::current() == DispatchOrigin::Prefetch {
            return PlanAsk::Unprompted;
        }
        match &self.turn_ask {
            Some(ask) if ask.user_message_id.is_none() => PlanAsk::Unprompted,
            _ => PlanAsk::Requested,
        }
    }

    /// Set tenant ID
    #[must_use]
    pub fn with_tenant(mut self, tenant_id: TenantId) -> Self {
        self.tenant_id = Some(tenant_id.as_uuid());
        self
    }

    /// Set request ID for tracing
    #[must_use]
    pub fn with_request_id(mut self, request_id: Value) -> Self {
        self.request_id = Some(request_id);
        self
    }

    /// Set the originating Pierre conversation id (chat-surfaced calls).
    #[must_use]
    pub fn with_conversation_id(mut self, conversation_id: String) -> Self {
        self.conversation_id = Some(conversation_id);
        self
    }

    /// Say whether only the caller reads this call's result, for a context
    /// built outside a chat turn, where [`TURN_DIRECT_MESSAGE`] is not scoped.
    /// A conversation with no group counts as private only when this is
    /// `true` (carnet#1422).
    #[must_use]
    pub const fn with_turn_direct_message(mut self, direct_message: bool) -> Self {
        self.turn_direct_message = Some(direct_message);
        self
    }

    /// The originating conversation as `(id, owning tenant)`, when this call
    /// carries both — i.e. it was surfaced from a chat turn.
    ///
    /// This is what lets a tool consult the conversation row a shared room
    /// files under the channel tenant, which the requester's own tenant never
    /// resolves.
    #[must_use]
    pub fn conversation_ref(&self) -> Option<(&str, TenantId)> {
        match (self.conversation_id.as_deref(), self.conversation_tenant_id) {
            (Some(id), Some(tenant)) => Some((id, TenantId::from_uuid(tenant))),
            _ => None,
        }
    }

    /// Set admin status (cached to avoid repeated DB queries)
    #[must_use]
    pub const fn with_admin_status(mut self, is_admin: bool) -> Self {
        self.is_admin = Some(is_admin);
        self
    }

    /// Get tenant ID or return error for tools requiring tenant context
    ///
    /// # Errors
    ///
    /// Returns `AppError` with `PermissionDenied` if no tenant context is available
    pub fn require_tenant(&self) -> AppResult<Uuid> {
        self.tenant_id.ok_or_else(|| {
            AppError::new(
                ErrorCode::PermissionDenied,
                "Tenant context required for this operation",
            )
        })
    }

    /// The locale text this call renders for the reader is written in: the
    /// turn's, when the call comes from a chat turn, so it matches the reply
    /// around it; otherwise `user_id`'s stored locale.
    pub async fn render_locale(&self, user_id: Uuid) -> String {
        match &self.turn_locale {
            Some(locale) => locale.clone(),
            None => resolve_user_locale(self.resources.repos().users.as_ref(), user_id).await,
        }
    }

    /// Check if the user has admin privileges
    ///
    /// Uses cached value if available, otherwise queries the database.
    ///
    /// # Errors
    ///
    /// Returns `AppError` if database query fails or user not found
    pub async fn is_admin(&self) -> AppResult<bool> {
        // Return cached value if available
        if let Some(is_admin) = self.is_admin {
            return Ok(is_admin);
        }

        // Query database for user to check admin status
        // SECURITY: Global lookup — tool context checks admin status before tenant is known
        let user: User = self
            .resources
            .repos()
            .users
            .get_global(self.user_id)
            .await?
            .ok_or_else(|| {
                AppError::new(
                    ErrorCode::ResourceNotFound,
                    format!("User {} not found", self.user_id),
                )
            })?;

        Ok(user.role.is_admin())
    }

    /// Require admin privileges for the current operation
    ///
    /// # Errors
    ///
    /// Returns `AppError` with `PermissionDenied` if user is not an admin
    pub async fn require_admin(&self) -> AppResult<()> {
        self.is_admin().await?.ok_or_else(|| {
            AppError::new(
                ErrorCode::PermissionDenied,
                "Admin privileges required for this operation",
            )
        })
    }

    /// Get a reference to the database
    #[must_use]
    pub fn database(&self) -> &Database {
        self.resources.database()
    }

    /// Get a reference to the provider registry
    #[must_use]
    pub fn provider_registry(&self) -> &ProviderRegistry {
        self.resources.provider_registry()
    }

    /// Return a cheap clone of the current cageux intelligence config
    /// snapshot.
    ///
    /// The returned `Arc` owns a consistent view of the configuration for
    /// the duration of the request — callers should clone it once at the
    /// top of their handler and use the local clone for any sub-config
    /// reads (`.sleep_recovery`, `.nutrition`, `.algorithms`, etc.) rather
    /// than calling this method repeatedly, because each call takes a
    /// read lock on the registry.
    #[must_use]
    pub fn cageux_config(&self) -> Arc<IntelligenceConfig<true>> {
        self.resources.cageux_config()
    }

    /// Get a reference to the cache
    #[must_use]
    pub fn cache(&self) -> &Cache {
        self.resources.cache()
    }

    /// Get a reference to the tool selection service
    #[must_use]
    pub fn tool_selection(&self) -> &ToolSelectionService {
        self.resources.tool_selection()
    }

    /// Create a child context with the same resources but different user
    ///
    /// Useful for service-to-service calls or impersonation scenarios.
    #[must_use]
    pub fn with_user(&self, user_id: Uuid) -> Self {
        Self {
            user_id,
            tenant_id: self.tenant_id,
            request_id: self.request_id.clone(),
            resources: self.resources.clone(),
            auth_method: self.auth_method,
            conversation_id: self.conversation_id.clone(),
            conversation_tenant_id: self.conversation_tenant_id,
            turn_agent_id: self.turn_agent_id.clone(),
            turn_locale: self.turn_locale.clone(),
            turn_direct_message: self.turn_direct_message,
            turn_ask: self.turn_ask.clone(),
            is_admin: None, // Reset admin cache for new user
        }
    }
}

impl fmt::Debug for ToolExecutionContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolExecutionContext")
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .field("request_id", &self.request_id)
            .field("auth_method", &self.auth_method)
            .field("conversation_id", &self.conversation_id)
            .field("conversation_tenant_id", &self.conversation_tenant_id)
            .field("turn_agent_id", &self.turn_agent_id)
            .field("turn_locale", &self.turn_locale)
            .field("turn_direct_message", &self.turn_direct_message)
            .field("turn_ask", &self.turn_ask)
            .field("is_admin", &self.is_admin)
            .field("resources", &"<dyn ToolRuntime>")
            .finish()
    }
}
