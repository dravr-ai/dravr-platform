// ABOUTME: MCP server implementation with tenant isolation and user authentication
// ABOUTME: Handles MCP protocol with per-tenant data isolation and access control
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # MCP Server
//!
//! NOTE: All remaining undocumented `.clone()` calls in this file are Safe - they are
//! necessary for Arc resource sharing in HTTP route handlers and async closures required
//! by the Axum framework for multi-tenant MCP protocol handling.
//! This module provides an MCP server that supports user authentication,
//! secure token storage, and user-scoped data access.

use super::resources::ServerContext;
#[cfg(feature = "client-admin-api")]
use pierre_auth::apple_oidc::AppleOidcClient;
use pierre_auth::auth::AuthManager;
#[cfg(feature = "client-admin-api")]
use pierre_auth::firebase_identity::FirebaseIdentityDeleter;
use pierre_config::environment::log_effective_base_url;
use pierre_core::errors::{AppError, AppResult};
use pierre_database::backends::factory::Database;
#[cfg(feature = "client-admin-api")]
use pierre_services::oauth_flow::OAuthService;
#[cfg(feature = "client-admin-api")]
use pierre_services::product_update_contacts::ProductUpdateContacts;
// Trait methods dispatched through repos.notifications / repos.oauth_tokens
use std::net::SocketAddr;
use std::sync::Arc;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::CompressionLayer;
use tower_http::trace::{DefaultOnResponse, TraceLayer};
use tower_http::LatencyUnit;
use tracing::field::Empty;
use tracing::{error, info, info_span, Level, Span};

use crate::constants::service_names::PIERRE_MCP_SERVER;
use crate::routes::access_feed::AccessFeedRoutes;
#[cfg(feature = "protocol-rest")]
use crate::routes::calendar_sources::CalendarSourceRoutes;
#[cfg(feature = "client-messaging")]
use crate::routes::check_in_answers::CheckInAnswerRoutes;
#[cfg(feature = "tools-groups")]
use crate::routes::coach_attention::CoachAttentionRoutes;
#[cfg(feature = "client-messaging")]
use crate::routes::coach_brief::CoachBriefRoutes;
#[cfg(feature = "tools-groups")]
use crate::routes::coach_roster::CoachRosterRoutes;
#[cfg(feature = "tools-groups")]
use crate::routes::coach_unread::CoachUnreadRoutes;
use crate::routes::contremaitre_webhook::routes as contremaitre_webhook_routes;
use crate::routes::oauth_grants::OAuthGrantsRoutes;
use crate::routes::request_support::declare_support_session;
use crate::routes::request_transport::declare_request_transport;
#[cfg(feature = "client-messaging")]
use crate::routes::routines;
#[cfg(feature = "client-messaging")]
use crate::routes::user_routines::UserRoutinesRoutes;
use crate::routes::{
    agent_proposals, agent_write, calendar_preference::CalendarPreferenceRoutes,
    check_in::CheckInRoutes, coach_access::CoachAccessRoutes, coach_replies::CoachReplyRoutes,
    onboarding::OnboardingRoutes, reply_overage::internal_reply_overage_routes,
    session_landings::internal_landing_routes, viz::VizRoutes, whats_new::WhatsNewRoutes,
};
#[cfg(feature = "client-settings")]
use crate::routes::{
    athlete_gear, athlete_home, device_health, health_records, imports,
    user_profile::routes as user_profile_routes,
};
use crate::services::settings_freshness::{settings_freshness_middleware, SettingsFreshness};
#[cfg(feature = "client-messaging")]
use crate::services::user_approval_notifier::ApprovalNotifier;
use axum::body::Body;
use axum::extract::Request;
use axum::middleware;
use axum::response::Response;
use axum::Router;
use dravr_tronc::server::trace_context::TraceContext;
use pierre_logging::request_trace::{self, CLOUD_TRACE_CONTEXT_HEADER};
#[cfg(feature = "telemetry")]
use pierre_middleware::telemetry_middleware;
use pierre_middleware::{
    redacted_path, redaction_middleware, request_budget_middleware, request_id_middleware,
    response_failure_log_middleware, setup_cors, RedactedRequestLine, RequestId, UsageLedgers,
};
#[cfg(any(
    feature = "client-admin-api",
    feature = "client-agents",
    feature = "client-admin-ui",
    feature = "client-impersonation"
))]
use pierre_routes_admin::{record_admin_writes, AuditRecorder};
#[cfg(feature = "client-admin-api")]
use pierre_routes_admin::{AdminApiContext, AdminApiContextInit};
#[cfg(feature = "oauth")]
use pierre_routes_identity::oauth2::OAuth2Context;
use std::any::Any;
use tokio::net::TcpListener;

// Constants are now imported from the constants module

/// The admin audit recorder over the server's own trail and trusted proxies.
#[cfg(any(
    feature = "client-admin-api",
    feature = "client-agents",
    feature = "client-admin-ui",
    feature = "client-impersonation"
))]
fn audit_recorder(resources: &Arc<ServerContext>) -> AuditRecorder<ServerContext> {
    AuditRecorder::new(
        Arc::clone(resources),
        resources
            .common
            .config
            .rate_limiting
            .trusted_proxies
            .clone(),
    )
}

/// Build the per-request HTTP span for tower-http's `TraceLayer`.
///
/// Records the log-safe request line the redaction layer attached rather than
/// the raw URI, whose query carries `OAuth` codes and reset tokens; falls back
/// to the bare path when no redaction layer is installed. Headers are recorded
/// nowhere — `Authorization` and `Cookie` live there.
///
/// The identity fields start empty and are filled by authentication through
/// `pierre_logging::record_identity`, which writes every enclosing span that
/// declares them. `tracing` drops a record on an undeclared field, so these
/// declarations are what put the user and tenant on every log line and trace
/// of an authenticated request.
///
/// The correlation fields are known up front: `http_request_id` is the id the
/// request-id middleware (layered outside this span) returns in
/// `x-request-id`, and `cloud_trace_id` is the trace Cloud Run stamped the
/// request with, which the GCP formatter writes as `logging.googleapis.com/trace`
/// so every app line groups with Cloud Run's own line for the request. The
/// `http_` prefix keeps it from shadowing a domain `request_id` (a
/// coach-access request's) on the events raised inside the request.
fn http_request_span(request: &Request<Body>) -> Span {
    let uri = request
        .extensions()
        .get::<RedactedRequestLine>()
        .map_or_else(|| redacted_path(request.uri().path()), ToString::to_string);
    let http_request_id = request
        .extensions()
        .get::<RequestId>()
        .map(|id| id.0.as_str());
    let headers = request.headers();
    let trace_context = TraceContext::from_headers(headers);
    let cloud_trace_context = headers
        .get(CLOUD_TRACE_CONTEXT_HEADER)
        .and_then(|value| value.to_str().ok());
    let cloud_trace_id =
        request_trace::inbound_trace_id(trace_context.as_ref(), cloud_trace_context);
    info_span!(
        "request",
        method = %request.method(),
        uri = %uri,
        version = ?request.version(),
        http_request_id,
        cloud_trace_id = cloud_trace_id.as_deref(),
        user_id = Empty,
        tenant_id = Empty,
        impersonator_id = Empty,
    )
}

/// MCP server supporting user authentication and isolated data access
#[derive(Debug, Clone)]
pub struct ProviderToolRouter {
    resources: Arc<ServerContext>,
}

impl ProviderToolRouter {
    /// Create a new MCP server with pre-built resources (dependency injection)
    #[must_use]
    pub const fn new(resources: Arc<ServerContext>) -> Self {
        Self { resources }
    }

    /// Get shared reference to server resources
    #[must_use]
    pub fn resources(&self) -> Arc<ServerContext> {
        self.resources.clone()
    }

    /// Get database reference for admin API
    #[must_use]
    pub fn database(&self) -> &Database {
        &self.resources.agent.database
    }

    /// Get auth manager reference for admin API
    #[must_use]
    pub fn auth_manager(&self) -> &AuthManager {
        &self.resources.auth.auth_manager
    }
}

// ============================================================================
// AXUM SERVER ORCHESTRATION
// ============================================================================

impl ProviderToolRouter {
    /// Run HTTP server (convenience method)
    ///
    /// Starts the Axum HTTP server on the specified port using the embedded resources.
    ///
    /// # Errors
    /// Returns an error if server setup or routing configuration fails
    pub async fn run(&self, port: u16) -> AppResult<()> {
        self.run_http_server_with_resources_axum(port, self.resources.clone())
            .await
    }

    /// Panic handler for the outermost [`CatchPanicLayer`].
    ///
    /// A panic in any handler (sqlx column-type mismatch, integer overflow,
    /// `unwrap` on `None`, etc.) used to propagate out of tokio's task and
    /// terminate the Cloud Run container via SIGSEGV/SIGABRT, killing every
    /// in-flight sibling request on the same instance. With this layer:
    ///
    /// - The panicking request returns HTTP 500 with a redacted JSON body.
    /// - The container stays alive; sibling requests complete normally.
    /// - The panic is logged at `ERROR` level with the extracted message so
    ///   the dravr-tronc error-notifier surfaces it on Slack within seconds
    ///   instead of disappearing into Cloud Run logs as a SIGSEGV exit.
    ///
    /// This is defense in depth — the structural fix is the typed-newtype
    /// migration (see [`pierre_core::models::UserId`]) that eliminates the
    /// sqlx panic class at compile time. New panic sources (logic bugs,
    /// overflow, unwrap-on-None) will keep appearing and this catches them.
    fn handle_request_panic(panic_payload: Box<dyn Any + Send + 'static>) -> Response<Body> {
        use axum::http::StatusCode;
        use axum::response::IntoResponse;

        // Consume the Box by attempting downcast::<String>() — Box<dyn Any>'s
        // downcast is the by-value method. Both legs of the chain fall back to
        // a literal label when the panic payload isn't a string. By-value
        // consumption is required by tower_http::catch_panic::CatchPanicLayer's
        // F: Fn(Box<dyn Any + Send + 'static>) -> Response signature, so we
        // consume here explicitly rather than borrow.
        let message = panic_payload
            .downcast::<String>()
            .map(|b| *b)
            .or_else(|payload| payload.downcast::<&'static str>().map(|b| (*b).to_owned()))
            .unwrap_or_else(|_| "non-string panic payload".to_owned());

        error!(
            panic_message = %message,
            "handler panicked — returning 500 and keeping container alive"
        );

        (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(serde_json::json!({
                "error": "internal_server_error",
                "message": "An internal error occurred. The incident has been recorded.",
            })),
        )
            .into_response()
    }

    /// Run HTTP server with Axum framework
    ///
    /// Builds the application with [`Self::build_http_app`], binds, and
    /// serves it with `ConnectInfo` for the `OAuth2` IP limiter.
    ///
    /// # Errors
    /// Returns an error if server setup or routing configuration fails
    pub async fn run_http_server_with_resources_axum(
        &self,
        port: u16,
        resources: Arc<ServerContext>,
    ) -> AppResult<()> {
        info!("HTTP server (Axum) starting on port {}", port);

        let app = Self::build_http_app(&resources);

        // Create server address using host from config (defaults to localhost, can be 0.0.0.0 for network access)
        let host = &resources.common.config.host;
        let addr: SocketAddr = format!("{host}:{port}")
            .parse()
            .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], port)));
        info!("HTTP server (Axum) listening on http://{}", addr);

        log_effective_base_url(&resources.common.config.base_url);

        // Start the Axum server with ConnectInfo for IP extraction (rate limiting)
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| AppError::internal(format!("Transport error: {e}")))?;
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .map_err(|e| AppError::internal(format!("Transport error: {e}")))?;

        Ok(())
    }

    /// The whole HTTP application: every route group plus every layer that
    /// wraps them, exactly as the server serves it.
    ///
    /// Tests drive this instead of assembling routers by hand, so what they
    /// assert is the production composition. A test reaching the `OAuth2`
    /// routes inserts `ConnectInfo` itself, which the server's
    /// `into_make_service_with_connect_info` supplies.
    pub fn build_http_app(resources: &Arc<ServerContext>) -> Router {
        // Every route group and CSRF, wrapped by the request-budget layer: it
        // opens the slot authentication reports into, renders the caller's
        // budget as `X-RateLimit-*`, and writes the admitted API key's or A2A
        // client's usage row with the response's status. It sits inside the
        // telemetry, trace, failure-log, redaction, request-id, CORS, panic
        // and compression layers, so CORS exposes what it sets, compression
        // sees the finished headers, and a panic is recorded before the panic
        // layer answers it.
        let app = Self::setup_axum_router(resources).layer(middleware::from_fn_with_state(
            UsageLedgers::from_registry(&resources.common.repos),
            request_budget_middleware,
        ));

        // Apply middleware layers (order matters - applied bottom-up).
        // CatchPanicLayer is added LAST so it wraps every other layer; a
        // panic in TraceLayer span machinery, the request-id middleware, or
        // any handler converts to a 500 response instead of unwinding past
        // tokio and killing the container.
        // OTLP request metrics + inbound W3C trace-context extraction. Applied
        // innermost so it runs inside the TraceLayer span — `Span::current()`
        // is then the per-request span that `set_parent` chains to the caller's
        // trace. Inert unless the `telemetry` feature is active. `MatchedPath`
        // (low-cardinality route label) is still visible here via Router::layer.
        #[cfg(feature = "telemetry")]
        let app = app.layer(middleware::from_fn(telemetry_middleware));
        // The single failure logger, applied inside the TraceLayer so its
        // line carries the request span's user, tenant, request id and trace.
        let app = app.layer(middleware::from_fn(response_failure_log_middleware));
        app.layer(
            TraceLayer::new_for_http()
                .make_span_with(http_request_span)
                .on_response(
                    DefaultOnResponse::new()
                        .level(Level::INFO)
                        .latency_unit(LatencyUnit::Millis),
                )
                // Silence tower-http's default failure logger: its event
                // knows only latency + status, so the forwarded ops alert
                // never named the failing endpoint. `response_failure_log`
                // (applied just inside this layer) is the single failure
                // logger, carrying method + path and routing designed
                // backpressure (Retry-After 503) to WARN instead of ERROR.
                .on_failure(()),
        )
        // PII redaction for HTTP logging. Applied outside both the failure
        // logger and the TraceLayer so the log-safe request line is on the
        // request before either of them reads the endpoint from it.
        .layer(middleware::from_fn_with_state(
            resources.security().redaction_config().clone(),
            redaction_middleware,
        ))
        .layer(middleware::from_fn(request_id_middleware))
        .layer(setup_cors(&resources.common.config.cors.allowed_origins))
        // Browser security response headers (X-Content-Type-Options,
        // X-Frame-Options, Referrer-Policy, HSTS, Content-Security-Policy)
        // are set at the nginx edge — docker/images/frontend/nginx.conf
        // includes security-headers.conf at server level and again in every
        // location that declares its own add_header. This service runs
        // INGRESS_TRAFFIC_INTERNAL_ONLY behind that nginx, so nginx owns the
        // headers for all browser traffic and no layer here sets them.
        .layer(CatchPanicLayer::custom(Self::handle_request_panic))
        // Outermost, so it compresses the finished body and every layer
        // above still sees the response it produced.
        //
        // `tools/list` is what makes this worth having: 113 tools each
        // carrying a derived `outputSchema` is 528 KB of JSON, and JSON
        // schemas are the most repetitive payload this server sends —
        // gzip takes that reply to 111 KB, a 4.8x cut, for no loss.
        // Every other JSON response benefits by the same mechanism.
        //
        // `DefaultPredicate` is what makes it safe for the chat stream:
        // it declines `text/event-stream` by name, so the SSE branch of
        // `send_message` keeps flushing token by token instead of being
        // buffered into a compressor. It also skips bodies already
        // encoded and ones too small to be worth it.
        .layer(CompressionLayer::new())
    }

    /// Setup complete Axum router with all route modules
    ///
    /// Routes are conditionally compiled based on feature flags to support
    /// modular server configurations. See Cargo.toml for feature definitions.
    ///
    /// Note: This function is intentionally long due to the conditional route
    /// registration pattern. Splitting it would fragment related route setup
    /// logic and make the code harder to follow. Each section is clearly
    /// documented and the structure follows the feature flag hierarchy.
    fn setup_axum_router(resources: &Arc<ServerContext>) -> Router {
        use axum::middleware::from_fn_with_state;

        use pierre_middleware::csrf_protection_layer;

        // ═══════════════════════════════════════════════════════════════
        // CONDITIONAL IMPORTS - Based on feature flags
        // ═══════════════════════════════════════════════════════════════

        #[cfg(feature = "client-api-keys")]
        use crate::routes::api_keys::ApiKeyRoutes;
        #[cfg(feature = "client-messaging")]
        use crate::routes::commands::CommandRoutes;
        #[cfg(feature = "protocol-mcp")]
        use crate::routes::mcp::McpRoutes;
        #[cfg(all(feature = "client-chat", feature = "client-messaging"))]
        use crate::routes::surfaces::SurfaceRoutes;
        #[cfg(feature = "client-mcp-tokens")]
        use crate::routes::user_mcp_tokens::UserMcpTokenRoutes;
        #[cfg(feature = "client-chat")]
        use crate::routes::{chat::ChatRoutes, feedback::FeedbackRoutes, usage::UsageRoutes};
        use crate::routes::{i18n::I18nRoutes, memory::MemoryRoutes, personas::PersonasRoutes};
        #[cfg(feature = "protocol-a2a")]
        use pierre_routes_a2a::{A2ARoutes, A2ARoutesState};
        #[cfg(feature = "client-llm-settings")]
        use pierre_routes_admin::llm_settings::LlmSettingsRoutes;
        #[cfg(feature = "client-admin-api")]
        use pierre_routes_admin::AdminRoutes;
        #[cfg(feature = "client-impersonation")]
        use pierre_routes_admin::ImpersonationRoutes;
        #[cfg(feature = "client-chat")]
        use pierre_routes_admin::LlmConsumptionRoutes;
        #[cfg(feature = "protocol-rest")]
        use pierre_routes_auth::AuthRoutes;
        #[cfg(feature = "client-dashboard")]
        use pierre_routes_dashboard::DashboardRoutes;
        #[cfg(feature = "client-oauth-apps")]
        use pierre_routes_identity::UserOAuthAppRoutes;
        #[cfg(feature = "oauth")]
        use pierre_routes_identity::{
            AppApprovalRoutes, DeviceApprovalRoutes, OAuth2Routes, PasskeyEnrolContext,
            PasskeyEnrolRoutes,
        };
        #[cfg(feature = "client-admin-ui")]
        use pierre_routes_web_admin::WebAdminRoutes;

        #[cfg(feature = "client-admin-api")]
        use crate::config::routes::{admin_config_router, AdminConfigState};

        // ═══════════════════════════════════════════════════════════════
        // HEALTH ROUTES - Always enabled
        // ═══════════════════════════════════════════════════════════════

        // Merged last, below the settings freshness layer: the startup probe
        // and uptime checks never wait on a database read.
        let health_routes = Self::create_axum_health_routes();
        let app = Router::new();

        // ═══════════════════════════════════════════════════════════════
        // CLIENT-ADMIN-API ROUTES
        // ═══════════════════════════════════════════════════════════════

        #[cfg(feature = "client-admin-api")]
        let app = {
            use crate::config::admin::AdminConfigService;
            use crate::routes::admin::diagnostics::{
                routes as diagnostics_routes, DiagnosticsContext,
            };
            #[cfg(feature = "client-messaging")]
            use crate::routes::announcements;
            use crate::routes::coach_access::coach_access_notices;
            use crate::routes::website_sign_in_link;
            use crate::services::archive_import::sweeps::ServerArchiveEraser;
            use crate::services::website_sign_in_link::CloudTasksSignInLinks;
            use dravr_barrage::record_log::RecordLog;
            use pierre_routes_admin::tool_selection::{ToolSelectionContext, ToolSelectionRoutes};
            use pierre_runtime_context::AdminConfigLookup;
            let admin_api_key_limit = resources
                .common
                .config
                .rate_limiting
                .admin_provisioned_api_key_monthly_limit;
            let mut admin_context = AdminApiContext::new(AdminApiContextInit {
                database: resources.agent.database.clone(),
                repos: resources.common.repos.clone(),
                jwt_secret: resources.auth.admin_jwt_secret.to_string(),
                auth_manager: resources.auth.auth_manager.clone(),
                jwks_manager: resources.auth.jwks_manager.clone(),
                admin_api_key_monthly_limit: admin_api_key_limit,
                harness_config_registry: resources.fitness.harness_config_registry.clone(),
                guardian_config_registry: resources.fitness.guardian_config_registry.clone(),
                prompt_registry: resources.mcp.prompt_registry.clone(),
                tool_description_registry: resources.mcp.tool_description_registry.clone(),
                evidence_registry: resources.mcp.evidence_registry.clone(),
                messaging_strings_registry: resources.mcp.messaging_strings_registry.clone(),
                cageux_config_registry: resources.fitness.cageux_config_registry.clone(),
                persona_contract_registry: resources.fitness.persona_contract_registry.clone(),
                training_catalogue_registry: resources.mcp.training_catalogue_registry.clone(),
                contremaitre_config: resources.mcp.contremaitre_config.clone(),
                app_behavior: resources.common.config.app_behavior.clone(),
            });
            admin_context
                .email_service
                .clone_from(&resources.common.email_service);
            admin_context
                .oauth
                .clone_from(&resources.common.config.oauth);
            admin_context
                .base_url
                .clone_from(&resources.common.config.base_url);
            admin_context
                .sign_in_limiter
                .clone_from(&resources.auth.oauth2_rate_limiter);
            admin_context
                .frontend_url
                .clone_from(&resources.common.config.frontend_url);
            admin_context
                .website_base_url
                .clone_from(&resources.common.config.website_base_url);
            admin_context.background = resources.common.turns.tracker();
            // Where work is delivered by Cloud Tasks, the docs sign-in link is
            // queued and delivered back, so it runs inside a request
            // (carnet#1352).
            if let Some(runner) = resources.common.turn_runner.cloud_tasks() {
                admin_context.sign_in_links =
                    Some(Arc::new(CloudTasksSignInLinks::over(Arc::clone(runner))));
            }
            // The console's coach-access decisions reach the coach the way the
            // Slack card's do: the room line, the in-app notice and the email.
            admin_context.coach_access_notices = Some(Arc::new(coach_access_notices(resources)));
            admin_context.human_check_configured = resources.auth.human_check.is_some();
            // A super-admin token, a promotion and a way into an admin's account
            // each take the signed-in admin's passkey.
            admin_context.step_up = resources.admin_step_up();
            #[cfg(feature = "client-messaging")]
            {
                admin_context.approval_notifier = Some(ApprovalNotifier::from_context(resources));
            }
            // The same chokepoint the athlete's own disconnect runs through, so
            // an admin disconnect or delete revokes every grant upstream.
            admin_context.provider_disconnector = Some(Arc::new(OAuthService::new(
                resources.data(),
                resources.common.config.clone(),
            )));
            // The account reset erases imported history and uploads itself,
            // with the same body the deleted-account sweep runs.
            admin_context.archive_eraser =
                Some(Arc::new(ServerArchiveEraser::new(Arc::clone(resources))));
            // The Feedback screen shows the screenshot a message carries.
            admin_context.originals = Some(Arc::clone(&resources.common.originals));
            // The termination purge deletes the activity store's records too.
            admin_context.provider_purge = Some(Arc::clone(&resources.common.provider_purge));
            // The cache adoption copies the rows cached before every read
            // went through the activity store into that same store.
            admin_context.live_activities = Some(Arc::clone(&resources.common.live_activities));
            // The deletion receipts route serves the anchor's audit path from
            // the same record store the record_log worker cuts checkpoints in.
            let store = Arc::clone(&resources.common.activity_records);
            let record_log: Arc<dyn RecordLog> = store;
            admin_context.record_log = Some(record_log);
            // An account reset asked to delete the groups the account owns
            // archives each through the owner's own delete.
            admin_context.group_service = Some(Arc::clone(&resources.common.group_service));
            // The admin clone stores a signed-in session through the same
            // write and data warm-up a session sign-in runs.
            #[cfg(all(feature = "provider-sciotte", feature = "protocol-rest"))]
            {
                admin_context.session_installer = Some(Arc::new(resources.auth_routes_context()));
            }
            admin_context.firebase_identity =
                FirebaseIdentityDeleter::from_config(&resources.common.config.firebase)
                    .map(Arc::new);
            admin_context.apple_identity =
                AppleOidcClient::from_config(&resources.common.config.oauth2_server).map(Arc::new);
            // A user delete and an account reset both delete the account's
            // What's New contact at Resend (carnet#2017).
            admin_context.product_update_contacts =
                ProductUpdateContacts::from_config(&resources.common.config).map(Arc::new);
            admin_context.cache = Some(resources.data().cache().clone());
            // The cohort routes read a cohort's default end date from admin
            // config (carnet#2026).
            admin_context.admin_config =
                resources
                    .agent
                    .admin_config
                    .as_ref()
                    .map(|config| -> Arc<dyn AdminConfigLookup> {
                        Arc::<AdminConfigService>::clone(config)
                    });

            // Tool-selection and diagnostic sub-routes use pierre-server-internal
            // types (`ToolSelectionService`, `ToolRuntime`) and so are
            // mounted alongside the admin route group rather than baked into it.
            let auth_service = admin_context.auth_service.clone();
            // The config routes take the same validator: `pierre-cli config`
            // arrives with the admin token its device login minted.
            let admin_auth_for_config = admin_context.auth_service.clone();
            let audit_admin_auth = admin_context.auth_service.clone();
            // What's New publishing: `pierre-cli`-style admin tokens, as the
            // reconcile route takes them.
            let whats_new_admin_routes = WhatsNewRoutes::admin_routes(
                Arc::clone(resources),
                admin_context.auth_service.clone(),
            );
            let tool_selection_context = ToolSelectionContext {
                tool_selection: resources.mcp.tool_selection.clone(),
            };
            let console_tool_selection_routes = ToolSelectionRoutes::console_routes::<ServerContext>(
                tool_selection_context,
                resources,
            );
            let diagnostics_ctx = DiagnosticsContext {
                runtime: resources.clone(), // Safe: Arc clone coerced into the trait object
            };
            // The routine engine's reconcile, which the 3-hourly capture cron
            // calls (ADR-036), and the admin's one-time announcements
            // (carnet#2019).
            #[cfg(feature = "client-messaging")]
            let diagnostics_router = diagnostics_routes(diagnostics_ctx, auth_service.clone())
                .merge(routines::admin_routes(
                    Arc::clone(resources),
                    auth_service.clone(),
                ))
                .merge(announcements::admin_routes(
                    Arc::clone(resources),
                    auth_service,
                ));
            #[cfg(not(feature = "client-messaging"))]
            let diagnostics_router = diagnostics_routes(diagnostics_ctx, auth_service);

            let cookie_admin_routes =
                AdminRoutes::cookie_admin_routes::<ServerContext>(admin_context.clone(), resources);
            let admin_routes = AdminRoutes::routes(admin_context);

            let admin_config_routes = resources.agent.admin_config.as_ref().map_or_else(
                || {
                    tracing::warn!(
                        "Admin config service not available - admin config API disabled"
                    );
                    Router::new()
                },
                |admin_config| {
                    let admin_config_state = Arc::new(AdminConfigState::new(
                        Arc::clone(admin_config),
                        Arc::clone(resources),
                        admin_auth_for_config.clone(),
                    ));
                    admin_config_router(admin_config_state)
                },
            );

            // Every admin write, whichever router serves it, is one row of the
            // admin audit trail (carnet#1391). The layer goes on the merged
            // set so it sees the route each request matched.
            let audited_admin = Router::new()
                .merge(admin_routes)
                .merge(console_tool_selection_routes)
                .merge(diagnostics_router)
                .merge(whats_new_admin_routes)
                .merge(cookie_admin_routes)
                .nest("/api/admin/config", admin_config_routes)
                .layer(from_fn_with_state(
                    audit_recorder(resources).with_admin_auth(audit_admin_auth),
                    record_admin_writes::<ServerContext>,
                ));
            app.merge(audited_admin)
                .merge(website_sign_in_link::internal_routes(resources))
        };

        // ═══════════════════════════════════════════════════════════════
        // PROTOCOL ROUTES
        // ═══════════════════════════════════════════════════════════════

        #[cfg(feature = "protocol-rest")]
        let app = app.merge(AuthRoutes::routes(resources.auth_routes_context()));

        #[cfg(feature = "oauth")]
        let app = {
            let oauth2_context = OAuth2Context {
                database: resources.agent.database.clone(),
                oauth2_server: resources.common.repos.oauth2_server.clone(),
                standing_policies: resources.common.repos.oauth_standing_policies.clone(),
                host_profile_claims: resources.common.repos.host_profile_claims.clone(),
                pending_step_ups: resources.common.repos.pending_step_ups.clone(),
                tenants: resources.common.repos.tenants.clone(),
                users: resources.common.repos.users.clone(),
                auth_manager: resources.auth.auth_manager.clone(),
                jwks_manager: resources.auth.jwks_manager.clone(),
                // pierre-routes-identity owns only the OAuth 2.0 server slice of
                // ServerConfig — narrowing the route group's config dependency to
                // OAuth2ServerConfig so the leaf crate has no pierre-server import.
                config: Arc::new(resources.common.config.oauth2_server.clone()),
                rate_limiter: resources.auth.oauth2_rate_limiter.clone(),
                dpop_proofs: resources.auth.dpop_proofs.clone(),
                refresh_token_expiry_days: resources.common.config.auth.refresh_token_expiry_days,
                session_cookie_max_age_secs: resources.common.config.session_cookie.max_age_secs,
                csrf_manager: resources.auth.csrf_manager.clone(),
                accounts: resources.account_service(),
                google_sign_in: resources.oauth2_google_sign_in(),
                apple_sign_in: resources.oauth2_apple_sign_in(),
                strings: resources.mcp.messaging_strings_registry.clone(),
                first_party_only_sources: resources
                    .fitness
                    .provider_registry
                    .first_party_only_sources()
                    .into(),
                passkeys: resources.passkey_approvals(),
            };
            app.merge(OAuth2Routes::routes(oauth2_context.clone()))
                // The page an admin approves a `pierre-cli auth login` on.
                .merge(DeviceApprovalRoutes::routes(oauth2_context.clone()))
                // The Dravr app's approval of an app's refused step-up
                // (carnet#1833): its session is the server's to authenticate.
                .merge(AppApprovalRoutes::routes(
                    oauth2_context,
                    Arc::clone(resources),
                ))
                // The add-a-passkey page an emailed link opens (carnet#1849).
                .merge(PasskeyEnrolRoutes::routes(PasskeyEnrolContext {
                    enrolment: resources.passkey_enrolment(),
                    csrf_manager: resources.auth.csrf_manager.clone(),
                    strings: resources.mcp.messaging_strings_registry.clone(),
                }))
        };

        #[cfg(feature = "protocol-mcp")]
        let app = app.merge(McpRoutes::routes(Arc::clone(resources)));

        #[cfg(feature = "protocol-a2a")]
        let app = {
            // A2ARoutesState combines the composition-root context (which
            // implements both MiddlewareCtx + A2ACtx) with the concrete
            // A2AClientManager / auth-middleware / tool-runtime handles
            // pierre-a2a and pierre-tool-runtime own. The state struct
            // sidesteps the pierre-runtime-context ↔ pierre-a2a cycle that
            // would arise from adding `a2a_client_manager()` /
            // `tool_runtime()` accessors to A2ACtx directly.
            use crate::services::a2a_coaching::coaching_turns;
            use pierre_tool_runtime::runtime::ToolRuntime;
            let tool_runtime: Arc<dyn ToolRuntime> = resources.clone(); // Safe: Arc clone coerced into trait object
            let a2a_state = A2ARoutesState {
                ctx: Arc::clone(resources),
                client_manager: resources.a2a.a2a_client_manager.clone(), // Safe: Arc clone for shared client manager
                auth_middleware: resources.auth.auth_middleware.clone(), // Safe: Arc clone for shared middleware
                tool_runtime,
                coaching: coaching_turns(resources),
            };
            app.merge(A2ARoutes::routes(a2a_state))
        };

        // ═══════════════════════════════════════════════════════════════
        // CLIENT-WEB ROUTES
        // ═══════════════════════════════════════════════════════════════

        #[cfg(feature = "client-dashboard")]
        let app =
            app.merge(DashboardRoutes::routes::<ServerContext>().with_state(Arc::clone(resources)));

        #[cfg(feature = "client-settings")]
        let app = app
            .merge(pierre_routes_billing::billing_routes().with_state(Arc::clone(resources)))
            .merge(athlete_home::athlete_home_routes().with_state(Arc::clone(resources)))
            .merge(athlete_gear::athlete_gear_routes().with_state(Arc::clone(resources)))
            .merge(health_records::health_records_routes().with_state(Arc::clone(resources)))
            .merge(imports::import_routes().with_state(Arc::clone(resources)))
            .merge(imports::internal_import_routes(resources).with_state(Arc::clone(resources)))
            .merge(device_health::device_health_routes().with_state(Arc::clone(resources)))
            .merge(user_profile_routes().with_state(Arc::clone(resources)));

        // Binding A's agent-write endpoint (owl PDPP §5.3): an outside
        // client's proposals, admitted by its own door, never a session's.
        let app = app
            .merge(agent_write::agent_write_routes().with_state(Arc::clone(resources)))
            .merge(agent_proposals::agent_proposal_routes().with_state(Arc::clone(resources)));

        // Webhook routes for provider-pushed health data (WHOOP, Garmin, Oura)
        #[cfg(feature = "health-sync")]
        let app = {
            use crate::routes::webhooks::WebhookRoutes;
            app.merge(WebhookRoutes::routes(Arc::clone(resources)))
        };

        // The landing delivery (carnet#1352): every live writer records its
        // landings, so the door exists in every build where Cloud Tasks
        // delivers.
        let app = app.merge(internal_landing_routes(resources).with_state(Arc::clone(resources)));

        // The extra reply report delivery (carnet#1062): every sold extra
        // reply queues one where Cloud Tasks delivers.
        let app =
            app.merge(internal_reply_overage_routes(resources).with_state(Arc::clone(resources)));

        // Contremaitre prompt hot-reload: webhook + admin routes
        // Contremaitre admin write-back routes (`/api/admin/contremaitre/*`)
        // are mounted by `AdminRoutes::cookie_admin_routes` above. Only the
        // webhook handler stays here.
        let app = app.merge(contremaitre_webhook_routes(Arc::clone(resources)));

        // Connected-apps management: list/revoke a user's MCP OAuth client grants.
        let app = app.merge(OAuthGrantsRoutes::routes(Arc::clone(resources)));
        // The owner feed: who read the athlete's data, beside its Revoke.
        let app = app.merge(AccessFeedRoutes::routes(Arc::clone(resources)));

        #[cfg(feature = "client-chat")]
        let app = app
            .merge(ChatRoutes::routes(Arc::clone(resources)))
            .merge(UsageRoutes::routes(Arc::clone(resources)))
            .merge(LlmConsumptionRoutes::routes(Arc::clone(resources)))
            // The athlete's feedback thread with the Dravr team; no LLM.
            .merge(FeedbackRoutes::routes(Arc::clone(resources)));

        // The surface-capability catalogue the shared-constants generator
        // reads. Public and stateless: compiled-in product capabilities, the
        // same bytes for every caller.
        #[cfg(all(feature = "client-chat", feature = "client-messaging"))]
        let app = app.merge(SurfaceRoutes::routes());

        // Memory facts (list / forget), persona cards from the live contract, and
        // the live string catalogue both clients overlay (public, ETag-revalidated).
        let app = app
            .merge(MemoryRoutes::routes(Arc::clone(resources)))
            .merge(PersonasRoutes::routes(Arc::clone(resources)));
        let catalogue = Arc::clone(&resources.mcp.messaging_strings_registry);
        let app = app.merge(I18nRoutes::routes(catalogue));

        // The slash commands this caller may actually run. Resolved per caller
        // through the same availability predicates `/help` asks, so the in-app
        // palette advertises exactly what the messaging `/help` would list.
        #[cfg(feature = "client-messaging")]
        let app = app.merge(CommandRoutes::routes(Arc::clone(resources)));

        // Runtime feature flags — self-read endpoint. The admin CRUD
        // endpoints come in through `AdminRoutes::cookie_admin_routes`
        // above so they share its cookie-admin middleware mount.
        let app = app.merge(pierre_routes_admin::FeatureFlagsRoutes::routes::<
            ServerContext,
        >(Arc::clone(resources)));

        // Onboarding state: cheap self-read web + mobile use to gate routing.
        let app = app.merge(OnboardingRoutes::routes(Arc::clone(resources)));
        // The check-in cadence: asked during onboarding, changed in Settings.
        let app = app.merge(CheckInRoutes::routes(Arc::clone(resources)));
        // The check-in's tap answers: the card, the coach's alert, the proposal.
        #[cfg(feature = "client-messaging")]
        let app = app.merge(CheckInAnswerRoutes::routes(Arc::clone(resources)));
        // The calendar Dravr's pushes go to: chosen in Connections settings.
        let app = app.merge(CalendarPreferenceRoutes::routes(Arc::clone(resources)));
        // The calendars Dravr reads, and their provider callback (dark behind its flag).
        #[cfg(feature = "protocol-rest")]
        let app = app.merge(CalendarSourceRoutes::routes(Arc::clone(resources)));
        // What's New: the email choice, its ask, and the posts (dark behind its flag).
        let app = app.merge(WhatsNewRoutes::routes(Arc::clone(resources)));
        // A coach's own coach-access request, decided in the admin console.
        let app = app.merge(CoachAccessRoutes::routes(Arc::clone(resources)));
        // A coach's review of the agent's group replies: flag, correct, count.
        let app = app.merge(CoachReplyRoutes::routes(Arc::clone(resources)));
        // The coach's roster for Coach Home, read through the agent's roster.
        #[cfg(feature = "tools-groups")]
        let app = app.merge(CoachRosterRoutes::routes(Arc::clone(resources)));
        // The « Mes athlètes » badge: athletes who wrote in their room since the coach read it.
        #[cfg(feature = "tools-groups")]
        let app = app.merge(CoachUnreadRoutes::routes(Arc::clone(resources)));
        // The coach's "Traité" on one of Coach Home's attention reasons.
        #[cfg(feature = "tools-groups")]
        let app = app.merge(CoachAttentionRoutes::routes(Arc::clone(resources)));
        // The coach's morning brief: its settings, and athletes opened from it.
        #[cfg(feature = "client-messaging")]
        let app = app.merge(CoachBriefRoutes::routes(Arc::clone(resources)));
        // A person's routines: the built-ins beside what they built with the agent.
        #[cfg(feature = "client-messaging")]
        let app = app.merge(UserRoutinesRoutes::routes(Arc::clone(resources)));
        let app = app.merge(VizRoutes::routes(Arc::clone(resources)));

        #[cfg(feature = "client-agents")]
        let app = app
            .merge(
                pierre_routes_agents::build_agents_router::<ServerContext>()
                    .with_state(Arc::clone(resources)),
            )
            // The agent and store admin writes (delete an agent, unpublish,
            // unassign) are rows of the admin audit trail too (carnet#1391).
            .merge(
                Router::new()
                    .nest(
                        "/api/admin",
                        pierre_routes_agents::build_agents_admin_router::<ServerContext>()
                            .with_state(Arc::clone(resources)),
                    )
                    .layer(from_fn_with_state(
                        audit_recorder(resources),
                        record_admin_writes::<ServerContext>,
                    )),
            );

        #[cfg(feature = "client-store")]
        let app = app.merge(
            pierre_routes_agents::build_store_router::<ServerContext>()
                .with_state(Arc::clone(resources)),
        );

        #[cfg(feature = "client-oauth-apps")]
        let app = app
            .merge(UserOAuthAppRoutes::routes::<ServerContext>().with_state(Arc::clone(resources)));

        #[cfg(feature = "client-groups")]
        let app = {
            use pierre_routes_groups::group_analytics::GroupAnalyticsRoutes;
            use pierre_routes_groups::{CoachReadRoutes, DelegatedConnectionRoutes, GroupRoutes};
            app.merge(GroupRoutes::routes(Arc::clone(resources)))
                .merge(GroupAnalyticsRoutes::routes(Arc::clone(resources)))
                .merge(DelegatedConnectionRoutes::routes(Arc::clone(resources)))
                .merge(CoachReadRoutes::routes(Arc::clone(resources)))
        };

        // ═══════════════════════════════════════════════════════════════
        // CLIENT-ADMIN ROUTES
        // ═══════════════════════════════════════════════════════════════

        #[cfg(feature = "client-admin-ui")]
        let app = app.merge(WebAdminRoutes::routes(resources.web_admin_context()).layer(
            from_fn_with_state(
                audit_recorder(resources),
                record_admin_writes::<ServerContext>,
            ),
        ));

        #[cfg(feature = "client-api-keys")]
        let app = app.merge(ApiKeyRoutes::routes(Arc::clone(resources)));

        #[cfg(feature = "client-impersonation")]
        let app = app.merge(ImpersonationRoutes::routes(Arc::clone(resources)).layer(
            from_fn_with_state(
                audit_recorder(resources),
                record_admin_writes::<ServerContext>,
            ),
        ));

        #[cfg(feature = "client-llm-settings")]
        let app = app.merge(LlmSettingsRoutes::routes::<ServerContext>(Arc::clone(
            resources,
        )));

        // ═══════════════════════════════════════════════════════════════
        // OTHER CLIENT ROUTES
        // ═══════════════════════════════════════════════════════════════

        #[cfg(feature = "client-mcp-tokens")]
        let app = app.merge(UserMcpTokenRoutes::routes(Arc::clone(resources)));

        #[cfg(feature = "client-messaging")]
        let app = {
            use crate::routes::messaging::MessagingRoutes;
            app.merge(MessagingRoutes::routes(Arc::clone(resources)))
        };

        #[cfg(feature = "client-notifications")]
        let app = {
            use pierre_routes_groups::NotificationRoutes;
            app.merge(NotificationRoutes::routes(Arc::clone(resources)))
        };

        // ═══════════════════════════════════════════════════════════════
        // SETTINGS FRESHNESS LAYER
        // ═══════════════════════════════════════════════════════════════
        // The first request to find this instance's Guardian and harness
        // policy older than its bound re-reads both rows before it runs, so
        // an admin save on another instance reaches this one without a timer
        // that would not tick between requests under `cpu_idle` (ADR-037).
        let app = app
            .layer(from_fn_with_state(
                Arc::new(SettingsFreshness::of(resources)),
                settings_freshness_middleware,
            ))
            .merge(health_routes);

        // ═══════════════════════════════════════════════════════════════
        // CSRF PROTECTION LAYER
        // ═══════════════════════════════════════════════════════════════
        // Applied globally but only activates for cookie-authenticated
        // state-changing requests (POST/PUT/DELETE/PATCH). Bearer token
        // and API key requests pass through without CSRF validation.
        let app = app.layer(from_fn_with_state(
            Arc::clone(resources),
            csrf_protection_layer,
        ));

        // ═══════════════════════════════════════════════════════════════
        // TRANSPORT DECLARATION LAYER
        // ═══════════════════════════════════════════════════════════════
        // Every route reads under the transport its request's credential
        // names: an API key is a caller outside Dravr's apps, so a provider
        // whose terms keep its data first-party is withheld from it
        // (carnet#724).
        let app = app.layer(middleware::from_fn(declare_request_transport));

        // ═══════════════════════════════════════════════════════════════
        // SUPPORT SESSION LAYER
        // ═══════════════════════════════════════════════════════════════
        // A request an admin makes acting as a user on the web is served in
        // its support session, so every read it records on a member's record
        // names the admin, not the coach (carnet#1511).
        app.layer(from_fn_with_state(
            Arc::clone(&resources.auth.auth_middleware),
            declare_support_session,
        ))
    }

    /// Create the health check route for Axum.
    ///
    /// `/health` is the cheap liveness probe (always 200 when the process is
    /// up). The Docker `HEALTHCHECK` and Cloud Run's startup probe hit it; it
    /// stays free of dependency round-trips so a slow LLM never restarts a
    /// healthy server.
    fn create_axum_health_routes() -> Router {
        use axum::{routing::get, Json};

        async fn health_handler() -> Json<serde_json::Value> {
            Json(serde_json::json!({
                "status": "ok",
                "service": PIERRE_MCP_SERVER
            }))
        }

        Router::new().route("/health", get(health_handler))
    }
}
