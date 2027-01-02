// ABOUTME: AdminApiContext + AdminApiContextInit — focused-context bundle for admin routes
// ABOUTME: Constructed by the composition root, passed by Arc to every admin handler
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Admin API context — the focused state bundle the admin route group consumes.
//!
//! Lifted from `crate::routes::admin::mod` in `pierre-server`; the `pierre-server`
//! composition root constructs an [`AdminApiContext`] from its `ServerContext`
//! fields and passes `Arc<AdminApiContext>` to the [`crate::routes::AdminRoutes`]
//! constructor. No `Arc<ServerContext>` ever leaks into a handler.

use std::fmt;
use std::sync::Arc;

use dravr_barrage::record_log::RecordLog;
use pierre_auth::apple_oidc::AppleOidcClient;
use pierre_auth::auth::AuthManager;
use pierre_auth::config::oauth::OAuthConfig;
use pierre_auth::config::rate_limit::RateLimitConfig;
use pierre_auth::firebase_identity::FirebaseIdentityDeleter;
use pierre_auth::oauth2_server::rate_limiting::OAuth2RateLimiter;
use pierre_cache::Cache;
use pierre_config::environment::DEFAULT_WEBSITE_BASE_URL;
use pierre_config::mcp::AppBehaviorConfig;
use pierre_contremaitre::harness_config_registry::HarnessConfigRegistry;
use pierre_contremaitre::{
    cageux_config::CageuxConfigRegistry, persona_contracts::PersonaContractRegistry,
    ContremaitreConfig, EvidenceRegistry, MessagingStringsRegistry, PromptRegistry,
    ToolDescriptionRegistry, TrainingCatalogueRegistry,
};
use pierre_database::backends::factory::Database;
use pierre_database::repositories::ProviderPurge;
use pierre_database::RepositoryRegistry;
use pierre_email::ResendEmailService;
use pierre_groups::GroupService;
use pierre_providers::originals::OriginalsStore;
use pierre_runtime_context::AdminConfigLookup;
use pierre_services::account_reset::AccountArchiveEraser;
use pierre_services::admin_step_up::AdminStepUp;
use pierre_services::coach_access::CoachAccessNotices;
use pierre_services::live_activities::LiveActivityStore;
use pierre_services::product_update_contacts::ProductUpdateContacts;
use pierre_services::signed_in_session::SessionInstaller;
use pierre_services::user_approval::UserApprovalNotifier;
use pierre_services::user_removal::ProviderDisconnector;
use pierre_tool_runtime::guardian::GuardianConfigRegistry;
use tokio_util::task::TaskTracker;
use tracing::info;

use crate::auth::service::AdminAuthService;
use crate::auth::JwksManager;
use crate::handlers::website::WebsiteSignInLinks;

/// Admin API context shared across all endpoints
///
/// Carries the full `RepositoryRegistry` because admin handlers span
/// every domain (auth/users, coaching, fitness, social, usage, content
/// — admin is the cross-cutting role by definition). Each handler
/// narrows to the view(s) it needs at the call site via the registry's
/// `auth_repos()` / `usage_repos()` / etc. accessors.
#[derive(Clone)]
pub struct AdminApiContext {
    /// Database connection for persistence operations (lifecycle, system settings, pool access)
    pub database: Arc<Database>,
    /// Repository registry for data access via trait objects
    pub repos: Arc<RepositoryRegistry>,
    /// Admin authentication service
    pub auth_service: AdminAuthService,
    /// Authentication manager for token operations
    pub auth_manager: Arc<AuthManager>,
    /// JWT secret for admin token validation
    pub admin_jwt_secret: String,
    /// JWKS manager for key rotation and validation
    pub jwks_manager: Arc<JwksManager>,
    /// Default monthly request limit for admin-provisioned API keys
    pub admin_api_key_monthly_limit: u32,
    /// Transactional email service for user lifecycle notifications (None when Resend is unconfigured)
    pub email_service: Option<Arc<ResendEmailService>>,
    /// Public frontend URL used to build sign-in links in outbound emails
    pub frontend_url: Option<String>,
    /// Public origin of the dravr.ai website, where docs sign-in links land
    /// (`ServerConfig::website_base_url`; the default until the composition
    /// root copies the configured value in)
    pub website_base_url: String,
    /// Work a route starts and does not await: the docs sign-in link's mint
    /// and mail, which run after the route has answered. The composition root
    /// hands in the server's in-flight tracker, so shutdown drains this work
    /// with the messaging turns; a tracker of its own until then.
    pub background: TaskTracker,
    /// Where the docs sign-in link's lookup, mint and mail are queued to run
    /// inside a request of their own (injected by the composition root where
    /// work is delivered by Cloud Tasks, carnet#1352; `None` runs them after
    /// the answer on [`Self::background`]).
    pub sign_in_links: Option<Arc<dyn WebsiteSignInLinks>>,
    /// Notifier that emails and messages a just-approved user across their
    /// linked channels (injected by the composition root; `None` until wired).
    pub approval_notifier: Option<Arc<dyn UserApprovalNotifier>>,
    /// What tells a coach how the console decided their coach-access
    /// request: the room line, the in-app notice and the email (carnet#1521;
    /// injected by the composition root, `None` until wired, in which case a
    /// decision reaches only the notify channel).
    pub coach_access_notices: Option<Arc<CoachAccessNotices>>,
    /// The provider-disconnect chokepoint, through which the admin user
    /// routes disconnect a provider for a user and revoke every grant before
    /// deleting one (injected by the composition root; `None` until wired, in
    /// which case those routes refuse rather than strand a grant upstream).
    pub provider_disconnector: Option<Arc<dyn ProviderDisconnector>>,
    /// Erases an account's imported history and uploaded files, which the
    /// account reset does itself before its wipe (injected by the
    /// composition root; `None` until wired, in which case the reset refuses
    /// rather than leave them behind).
    pub archive_eraser: Option<Arc<dyn AccountArchiveEraser>>,
    /// The passkey confirmation of a console action that yields a super-admin
    /// credential (the composition root injects it over the server's passkey
    /// ceremonies; until then each of those actions is refused).
    pub step_up: AdminStepUp,
    /// The store of the files athletes sent, which the Feedback screen reads
    /// a message's screenshot from (injected by the composition root; `None`
    /// until wired, in which case the screenshot route answers unavailable).
    pub originals: Option<Arc<OriginalsStore>>,
    /// The provider data purge the termination route deletes through: the
    /// tables and the activity store's records (injected by the composition
    /// root; `None` until wired, in which case the route refuses rather than
    /// leave the store's copy behind).
    pub provider_purge: Option<Arc<dyn ProviderPurge>>,
    /// The activity store every provider read is kept in, into which the
    /// cache adoption copies the rows cached before it (injected by the
    /// composition root; `None` until wired, in which case the adoption
    /// route refuses).
    pub live_activities: Option<Arc<dyn LiveActivityStore>>,
    /// The `record_log` the deletion receipts' anchor is checkpointed in.
    ///
    /// The receipts route serves the anchor's audit path from it (carnet#2044;
    /// injected by the composition root, `None` until wired, in which case the
    /// route serves no path and `verify-receipts` fails).
    pub record_log: Option<Arc<dyn RecordLog>>,
    /// The group service, through which an account reset archives the groups
    /// the account owns when asked to (injected by the composition root;
    /// `None` until wired, in which case such a reset refuses).
    pub group_service: Option<Arc<GroupService>>,
    /// Stores a signed-in session on an account and warms its data the way a
    /// login does, for the admin clone (injected by the composition root;
    /// `None` until wired, in which case the clone route refuses).
    pub session_installer: Option<Arc<dyn SessionInstaller>>,
    /// Meters the device-approval sign-in per client address and account
    /// (carnet#804). A process-local limiter until the composition root
    /// injects the server's shared one, so the page is never unmetered.
    pub sign_in_limiter: Arc<OAuth2RateLimiter>,
    /// Deletes a removed user's Firebase identity at Google (injected by the
    /// composition root when Firebase is configured; `None` leaves it there
    /// and the delete reports so).
    pub firebase_identity: Option<Arc<FirebaseIdentityDeleter>>,
    /// Revokes a removed user's Sign in with Apple authorization at Apple
    /// (injected by the composition root when Sign in with Apple is
    /// configured; `None` leaves it there and the delete reports so).
    pub apple_identity: Option<Arc<AppleOidcClient>>,
    /// Each person's What's New contact at Resend, which a user delete
    /// and an account reset both delete (carnet#2017; injected by
    /// the composition root when the server sends What's New email; `None`
    /// leaves them as they are).
    pub product_update_contacts: Option<Arc<ProductUpdateContacts>>,
    /// The server's response cache, which a user delete evicts the deleted
    /// user's entries from (injected by the composition root; `None` leaves
    /// them to expire with their TTL, and the delete reports so).
    pub cache: Option<Arc<Cache>>,
    /// The runtime admin configuration, which the cohort routes read a
    /// cohort's default end date from (injected by the composition root;
    /// `None` takes the compiled default, as a server without the service
    /// does).
    pub admin_config: Option<Arc<dyn AdminConfigLookup>>,
    /// Shared coaching harness config registry, mutated by the
    /// `PUT /admin/settings/harness` handler so subsequent chat turns
    /// pick up the new compaction / Tier 6 guardrail values without a
    /// server restart.
    pub harness_config_registry: Arc<HarnessConfigRegistry>,
    /// Shared Guardian policy registry, mutated by the
    /// `PUT /admin/settings/guardian` handler so subsequent tool dispatches
    /// enforce the new policy without a server restart.
    pub guardian_config_registry: Arc<GuardianConfigRegistry>,
    /// Hot-reloadable system + agent prompt registry consumed by
    /// `/api/admin/contremaitre/prompts*` and the manual sync endpoint.
    pub prompt_registry: Arc<PromptRegistry>,
    /// Tool description overlay registry (MCP tool schema rewrites).
    pub tool_description_registry: Arc<ToolDescriptionRegistry>,
    /// Claim verification evidence corpus registry.
    pub evidence_registry: Arc<EvidenceRegistry>,
    /// User-facing canned reply / messaging-strings registry.
    pub messaging_strings_registry: Arc<MessagingStringsRegistry>,
    /// Cageux sports-science config registry (runtime calibration values).
    pub cageux_config_registry: Arc<CageuxConfigRegistry>,
    /// Persona contract registry (voice/style guardrails per persona).
    pub persona_contract_registry: Arc<PersonaContractRegistry>,
    /// Training catalogue registry (workout bank, flavours, skeletons,
    /// selection table) the manual sync endpoint overlays.
    pub training_catalogue_registry: Arc<TrainingCatalogueRegistry>,
    /// Contremaitre GitHub sync configuration; `None` when contremaitre is
    /// disabled in the running binary.
    pub contremaitre_config: Option<ContremaitreConfig>,
    /// The server's app-behaviour config: the auto-approval handlers resolve
    /// the effective setting from it, since `AUTO_APPROVE_USERS` in the
    /// environment outranks the stored row.
    pub app_behavior: AppBehaviorConfig,
    /// Whether the self-serve register form's bot check is configured, as the
    /// sign-up settings report it (copied in by the composition root; `false`
    /// until then).
    pub human_check_configured: bool,
    /// The server's own OAuth apps (`ServerConfig::oauth`): the Strava pool
    /// routes count the env app's seats and keep it out of the pool by it
    /// (copied in by the composition root; no app until then).
    pub oauth: OAuthConfig,
    /// The server's public URL (`ServerConfig::base_url`), under which a
    /// device authorization's verification page is linked (copied in by the
    /// composition root; empty, so the link is relative, until then).
    pub base_url: String,
}

impl fmt::Debug for AdminApiContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdminApiContext")
            .field("database", &self.database)
            .field("repos", &self.repos)
            .field("auth_service", &self.auth_service)
            .field("auth_manager", &self.auth_manager)
            .field("admin_jwt_secret", &"[REDACTED]")
            .field("jwks_manager", &self.jwks_manager)
            .field(
                "admin_api_key_monthly_limit",
                &self.admin_api_key_monthly_limit,
            )
            .field("email_service", &self.email_service)
            .field("frontend_url", &self.frontend_url)
            .field("website_base_url", &self.website_base_url)
            .field("background", &self.background)
            .field("sign_in_links", &self.sign_in_links)
            .field("sign_in_limiter", &self.sign_in_limiter)
            .field("step_up", &self.step_up)
            .field("firebase_identity", &self.firebase_identity)
            .field("product_update_contacts", &self.product_update_contacts)
            .field("cache", &self.cache)
            .field("admin_config", &self.admin_config.is_some())
            .field("harness_config_registry", &self.harness_config_registry)
            .field("prompt_registry", &self.prompt_registry)
            .field("tool_description_registry", &self.tool_description_registry)
            .field("evidence_registry", &self.evidence_registry)
            .field(
                "messaging_strings_registry",
                &self.messaging_strings_registry,
            )
            .field("cageux_config_registry", &self.cageux_config_registry)
            .field("persona_contract_registry", &self.persona_contract_registry)
            .field(
                "training_catalogue_registry",
                &self.training_catalogue_registry,
            )
            .field("contremaitre_config", &self.contremaitre_config)
            .field("app_behavior", &self.app_behavior)
            .field("human_check_configured", &self.human_check_configured)
            .field("oauth", &self.oauth)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// Initial wiring required to construct an [`AdminApiContext`].
///
/// Lives as a dedicated struct so [`AdminApiContext::new`] doesn't need a
/// sprawling positional argument list — all callers go through named fields.
pub struct AdminApiContextInit {
    /// Backing database handle
    pub database: Arc<Database>,
    /// Repository registry for admin queries
    pub repos: Arc<RepositoryRegistry>,
    /// Admin JWT signing secret
    pub jwt_secret: String,
    /// Shared auth manager
    pub auth_manager: Arc<AuthManager>,
    /// Shared JWKS manager
    pub jwks_manager: Arc<JwksManager>,
    /// Per-tenant monthly API-key limit for admin-provisioned keys
    pub admin_api_key_monthly_limit: u32,
    /// Harness config registry surfaced to admin eval flows
    pub harness_config_registry: Arc<HarnessConfigRegistry>,
    /// Guardian policy registry behind `PUT /admin/settings/guardian`
    pub guardian_config_registry: Arc<GuardianConfigRegistry>,
    /// Hot-reloadable system + agent prompt registry
    pub prompt_registry: Arc<PromptRegistry>,
    /// Tool description overlay registry
    pub tool_description_registry: Arc<ToolDescriptionRegistry>,
    /// Claim verification evidence corpus registry
    pub evidence_registry: Arc<EvidenceRegistry>,
    /// User-facing canned reply registry
    pub messaging_strings_registry: Arc<MessagingStringsRegistry>,
    /// Cageux sports-science config registry
    pub cageux_config_registry: Arc<CageuxConfigRegistry>,
    /// Persona contract registry
    pub persona_contract_registry: Arc<PersonaContractRegistry>,
    /// Training catalogue registry
    pub training_catalogue_registry: Arc<TrainingCatalogueRegistry>,
    /// Contremaitre GitHub sync configuration (None when disabled)
    pub contremaitre_config: Option<ContremaitreConfig>,
    /// App-behaviour config (auto-approval precedence)
    pub app_behavior: AppBehaviorConfig,
}

impl fmt::Debug for AdminApiContextInit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdminApiContextInit")
            .field("database", &self.database)
            .field("repos", &self.repos)
            .field("jwt_secret", &"[REDACTED]")
            .field("auth_manager", &self.auth_manager)
            .field("jwks_manager", &self.jwks_manager)
            .field(
                "admin_api_key_monthly_limit",
                &self.admin_api_key_monthly_limit,
            )
            .field("harness_config_registry", &self.harness_config_registry)
            .field("prompt_registry", &self.prompt_registry)
            .field("tool_description_registry", &self.tool_description_registry)
            .field("evidence_registry", &self.evidence_registry)
            .field(
                "messaging_strings_registry",
                &self.messaging_strings_registry,
            )
            .field("cageux_config_registry", &self.cageux_config_registry)
            .field("persona_contract_registry", &self.persona_contract_registry)
            .field(
                "training_catalogue_registry",
                &self.training_catalogue_registry,
            )
            .field("contremaitre_config", &self.contremaitre_config)
            .field("app_behavior", &self.app_behavior)
            .finish_non_exhaustive()
    }
}

impl AdminApiContext {
    /// Creates a new admin API context from the init bundle.
    #[must_use]
    pub fn new(init: AdminApiContextInit) -> Self {
        info!("AdminApiContext initialized with JWT signing key");
        let auth_service = AdminAuthService::new(
            Arc::clone(&init.repos.admin),
            Arc::clone(&init.repos.users),
            init.jwks_manager.clone(),
        );
        let step_up = AdminStepUp::new(Arc::clone(&init.repos), None);
        Self {
            database: init.database,
            repos: init.repos,
            auth_service,
            auth_manager: init.auth_manager,
            admin_jwt_secret: init.jwt_secret,
            jwks_manager: init.jwks_manager,
            admin_api_key_monthly_limit: init.admin_api_key_monthly_limit,
            email_service: None,
            frontend_url: None,
            website_base_url: DEFAULT_WEBSITE_BASE_URL.to_owned(),
            background: TaskTracker::new(),
            sign_in_links: None,
            approval_notifier: None,
            coach_access_notices: None,
            provider_disconnector: None,
            archive_eraser: None,
            step_up,
            originals: None,
            provider_purge: None,
            live_activities: None,
            record_log: None,
            group_service: None,
            session_installer: None,
            sign_in_limiter: Arc::new(OAuth2RateLimiter::new(
                None,
                OAuth2RateLimiter::local_window_store(),
                &RateLimitConfig::default(),
            )),
            firebase_identity: None,
            apple_identity: None,
            product_update_contacts: None,
            cache: None,
            admin_config: None,
            harness_config_registry: init.harness_config_registry,
            guardian_config_registry: init.guardian_config_registry,
            prompt_registry: init.prompt_registry,
            tool_description_registry: init.tool_description_registry,
            evidence_registry: init.evidence_registry,
            messaging_strings_registry: init.messaging_strings_registry,
            cageux_config_registry: init.cageux_config_registry,
            persona_contract_registry: init.persona_contract_registry,
            training_catalogue_registry: init.training_catalogue_registry,
            contremaitre_config: init.contremaitre_config,
            app_behavior: init.app_behavior,
            human_check_configured: false,
            oauth: OAuthConfig::default(),
            base_url: String::new(),
        }
    }
}
