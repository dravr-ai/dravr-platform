// ABOUTME: 8 composed slice structs that partition ServerContext's 52 Arc fields into semantic groups
// ABOUTME: Each slice owns the Arcs for one subsystem; ServerContext = composition of all slices
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # `ServerContext` slices
//!
//! `ServerContext` (in `context.rs`) is the canonical DI container. Internally it
//! is composed of the 8 slice structs defined in this file. Each slice groups
//! the Arc handles that belong to one logical subsystem so the container's
//! field surface is semantically navigable (`ctx.auth.auth_manager`,
//! `ctx.fitness.provider_registry`) instead of one flat 50-field struct.
//!
//! ## Partition map (52 fields → 8 slices)
//!
//! - `CommonSlice` — the master repository registry (satisfies the `*Ctx` trait
//!   `repos() -> &Arc<RepositoryRegistry>` surface) plus shared/cross-cutting
//!   handles: cache, config, redaction config, email service, LLM provider
//!   pair, LLM health, messaging registry, notification service, group service,
//!   scheduler abort handles, slash command registries.
//! - `AuthSlice` — authentication + authorization + per-tenant OAuth: auth
//!   manager, JWKS manager, auth middleware, CSRF manager, Firebase auth,
//!   `OAuth2` rate limiter, admin JWT secret, tenant OAuth client, OAuth
//!   notification sender, hosted sign-in nonce store + mint rate limiter. Also
//!   carries an `AuthRepos` view-struct projection.
//! - `AgentSlice` — agent generation context: database handle (still needed
//!   for migrations / pool access by `NotificationService` / `AdminConfigService`),
//!   admin config service. Also carries an `AgentRepos` view-struct projection.
//! - `FitnessSlice` — fitness data and intelligence: provider registry,
//!   activity intelligence, sync orchestrator and its abort handle, cageux /
//!   harness / persona contract config registries. Also carries a
//!   `FitnessRepos` view-struct projection.
//! - `SseSlice` — streaming transports: the AG-UI run registry.
//! - `A2ASlice` — agent-to-agent client manager and A2A system user service.
//! - `BillingSlice` — billing provider. Also carries a `UsageRepos` view-struct
//!   projection.
//! - `McpSlice` — MCP tool dispatch internals: tool registry, tool description
//!   registry, evidence registry, tool selection service, prompt registry,
//!   messaging-strings registry, contremaitre config.
//!
//! ## View-struct projections
//!
//! Slices that semantically partition repository access (`AuthSlice`,
//! `AgentSlice`, `FitnessSlice`, `BillingSlice`) carry a typed view-struct
//! projection (`AuthRepos`, `AgentRepos`, `FitnessRepos`, `UsageRepos`) built
//! at construction time via [`RepositoryRegistry::auth_repos`] etc. These are
//! cheap Arc clones of the same underlying repository state — narrower typed
//! surface, identical data. They are positioned for a future per-view trait
//! migration; today's trait surface still goes through `CommonSlice.repos`.

#[cfg(feature = "protocol-a2a")]
use crate::a2a::client::A2AClientManager;
use crate::agui::RunRegistry as AgUiRunRegistry;
use crate::config::admin::AdminConfigService;
use crate::mcp::tool_def_sig::ToolDefSignatures;
use crate::services::archive_import::ArchiveImports;
use crate::services::lab_documents::PdfChild;
use crate::services::photograveur_client::PhotograveurClient;
use crate::services::turn_lifecycle::InFlightTurns;
use crate::services::turn_runner::TurnRunner;
use dravr_arpenteur::OwnOverpass;
use dravr_barrage::store::ActivityRecordStore;
#[cfg(feature = "slash-commands")]
use dravr_canot::commands::CommandRegistry;
#[cfg(feature = "client-messaging")]
use dravr_canot::ChannelRegistry;
use pierre_auth::admin::jwks::JwksManager;
use pierre_auth::auth::AuthManager;
use pierre_auth::dpop::DpopProofs;
use pierre_auth::firebase::FirebaseAuth;
use pierre_auth::human_check::HumanCheck;
use pierre_auth::oauth2_server::rate_limiting::OAuth2RateLimiter;
use pierre_auth::passkeys::PasskeyService;
use pierre_auth::security::csrf::CsrfTokenManager;
use pierre_cache::Cache;
#[cfg(feature = "slash-commands")]
use pierre_commands::CommandHandlerRegistry;
use pierre_config::environment::ServerConfig;
use pierre_contremaitre::cageux_config::CageuxConfigRegistry;
use pierre_contremaitre::harness_config_registry::HarnessConfigRegistry;
use pierre_contremaitre::persona_contracts::PersonaContractRegistry;
use pierre_contremaitre::{
    ContremaitreConfig, EvidenceRegistry, MessagingStringsRegistry, PromptRegistry,
    ToolDescriptionRegistry, TrainingCatalogueRegistry,
};
use pierre_core::billing::BillingProvider;
use pierre_database::backends::factory::Database;
use pierre_database::repositories::ProviderPurge;
use pierre_database::views::{AgentRepos, AuthRepos, FitnessRepos, UsageRepos};
use pierre_database::RepositoryRegistry;
use pierre_email::ResendEmailService;
use pierre_fitness_compute::weather_clients::WeatherClients;
use pierre_llm::health::LlmHealthState;
use pierre_llm::ChatProvider;
use pierre_llm::LlmProvider;
#[cfg(feature = "provider-sciotte")]
use pierre_middleware::provider_link_token::NonceStore;
use pierre_middleware::redaction::RedactionConfig;
use pierre_middleware::McpAuthMiddleware;
#[cfg(feature = "client-notifications")]
use pierre_notifications::NotificationService;
use pierre_providers::originals::OriginalsStore;
use pierre_providers::registry::ProviderRegistry;
use pierre_runtime_context::ProviderConnectLog;
#[cfg(feature = "client-messaging")]
use pierre_services::channel_adapters::ChannelAdapterFactory;
#[cfg(all(feature = "client-messaging", feature = "client-groups"))]
use pierre_services::group_chat_poster::GroupChatPoster;
#[cfg(feature = "health-sync")]
use pierre_services::health_sync::PierreSyncStorage;
use pierre_services::lab_document_model::LabReaderModel;
use pierre_services::live_activities::LiveActivityStore;
use pierre_services::originals_bundle::OriginalsBundleService;
use pierre_services::signup_domains::SignupDomains;
use pierre_services::tenant_chat_provider::TenantChatProviderCache;
use pierre_tool_runtime::guardian::GuardianConfigRegistry;
#[cfg(all(feature = "client-messaging", feature = "client-chat"))]
use pierre_tool_runtime::private_asker::PrivateAsker;
use pierre_tool_runtime::registry::ToolRegistry;
#[cfg(feature = "client-messaging")]
use pierre_tool_runtime::runtime::BackfillNotifier;
use pierre_tool_runtime::tool_selection::ToolSelectionService;
#[cfg(feature = "slash-commands")]
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
#[cfg(feature = "client-messaging")]
use std::sync::OnceLock;

#[cfg(feature = "client-messaging")]
use crate::services::platform_post::PlatformPost;
#[cfg(feature = "client-messaging")]
use crate::services::routine_engine::RoutineEngine;
use crate::services::session_landed::SessionLandedRouter;
use tokio::task::AbortHandle;

/// Cross-cutting handles + the master repository registry.
///
/// `repos` here is the single source of truth that satisfies every
/// `pierre_runtime_context::*Ctx` impl's `fn repos() -> &Arc<RepositoryRegistry>`
/// accessor. The per-subsystem slices also carry typed view-struct projections
/// (`AuthRepos`, `AgentRepos`, …) built from the same registry, but only this
/// one is the canonical Arc.
#[derive(Clone)]
pub struct CommonSlice {
    /// Trait-object repository registry — the primary data access layer.
    pub repos: Arc<RepositoryRegistry>,
    /// Cache layer for performance optimization.
    pub cache: Arc<Cache>,
    /// The detached background turns this process still owes an answer for.
    ///
    /// A messaging webhook returns 200 before its LLM turn runs, so nothing
    /// in the request layer knows the turn exists. Every turn is spawned
    /// through this tracker instead, which is what lets shutdown await them
    /// and what lets a turn learn the instance is going away in time to
    /// close its status placeholder (registre#109).
    pub turns: Arc<InFlightTurns>,
    /// Where a messaging turn is started: in this process, or as a Cloud
    /// Tasks request this service receives, so an instance mid-turn is one
    /// Cloud Run waits for (registre#126). Chosen once at boot.
    pub turn_runner: Arc<TurnRunner>,
    /// Importing an athlete's own export (carnet#1218): dravr-barrage's
    /// stores, the guarded fetcher and the step runner, or the reason imports
    /// are not available on this deployment. Chosen once at boot.
    pub archive_imports: ArchiveImports,
    /// The one write path of every live provider read: barrage keeps the
    /// record, the cache readers read its projection (carnet#1482).
    pub live_activities: Arc<dyn LiveActivityStore>,
    /// The one activity record store: the live store and archive imports
    /// write it, the athlete's export reads it. Shared by every route.
    pub activity_records: Arc<dyn ActivityRecordStore>,
    /// Builds and hands out the athletes' originals bundles, over the blob
    /// store; `None` where none is placed. Shared by the routes and the sweep.
    pub originals_bundles: Option<Arc<OriginalsBundleService>>,
    /// The one provider data purge: the tables, then the live store's
    /// records of the provider (carnet#1482).
    pub provider_purge: Arc<dyn ProviderPurge>,
    /// Where each provider connect is recorded: the live store's log of the
    /// athlete (carnet#1542). Every connect path announces through it.
    pub connect_log: Arc<dyn ProviderConnectLog>,
    /// The files athletes uploaded, kept in the deployment's blob store
    /// (the one archive imports keep their originals in), or the reason no
    /// blob store is placed here. Chosen once at boot.
    pub originals: Arc<OriginalsStore>,
    /// The model the lab reader reads uploaded lab reports with, or none (the
    /// rules read): `LAB_READER_MODEL`, chosen once at boot (carnet#1544).
    pub lab_reader: LabReaderModel,
    /// The `pierre-pdf-text` child uploaded lab reports are read in, and the
    /// permits that keep one alive at a time: chosen once at boot
    /// (carnet#1544).
    pub pdf_child: PdfChild,
    /// Client for the photograveur press service.
    ///
    /// Disabled when `PHOTOGRAVEUR_URL` is unset, so a stack without the
    /// service runs identically and simply does not offer messaging charts.
    pub photograveur: Arc<PhotograveurClient>,
    /// Server configuration loaded from environment.
    pub config: Arc<ServerConfig>,
    /// Configuration for PII redaction in logs and responses.
    pub redaction_config: Arc<RedactionConfig>,
    /// Optional email service for transactional emails (password reset codes, etc.).
    pub email_service: Option<Arc<ResendEmailService>>,
    /// Optional LLM provider for insight validation and generation.
    pub llm_provider: Option<Arc<dyn LlmProvider>>,
    /// Pre-built [`ChatProvider`] singleton shared across chat/agent/health-probe.
    pub chat_provider: Option<Arc<ChatProvider>>,
    /// TTL cache of per-tenant chat providers built from stored BYO LLM keys.
    /// Empty for tenants on the system default; resolved lazily per turn.
    pub tenant_chat_providers: TenantChatProviderCache,
    /// Shared LLM startup-probe state — read by the chat pipeline before a turn.
    pub llm_health: Arc<LlmHealthState>,
    /// Multi-channel messaging registry for webhook routing.
    #[cfg(feature = "client-messaging")]
    pub messaging_registry: Arc<ChannelRegistry>,
    /// Notification service facade for dispatch, scheduling, and persistence.
    #[cfg(feature = "client-notifications")]
    pub notification_service: Option<Arc<NotificationService>>,
    /// Abort handle for the background notification scheduler task.
    #[cfg(feature = "client-notifications")]
    pub scheduler_abort_handle: Option<AbortHandle>,
    /// Abort handle for the background usage counter pruning task.
    pub pruning_abort_handle: Option<AbortHandle>,
    /// Group coaching service for context injection and group management.
    #[cfg(feature = "tools-groups")]
    pub group_service: Arc<pierre_groups::GroupService>,
    /// Messaging slash command registry (loaded from `commands/*.md`).
    #[cfg(feature = "slash-commands")]
    pub command_registry: Option<Arc<CommandRegistry>>,
    /// Argument signatures from the same `commands/*.md` frontmatter, keyed by
    /// command name. Loaded once with the registry so the command-catalogue
    /// route renders the signatures `/help` renders, rather than re-reading
    /// `PIERRE_COMMANDS_DIR` and drifting from the set the server serves.
    #[cfg(feature = "slash-commands")]
    pub command_arg_specs: Option<Arc<HashMap<String, String>>>,
    /// Messaging command handler registry.
    #[cfg(feature = "slash-commands")]
    pub command_handler_registry: Option<Arc<CommandHandlerRegistry>>,
    /// Names of the commands that act on their caller alone, from the same
    /// catalogue: what a shared room's menu marks as personal.
    #[cfg(feature = "slash-commands")]
    pub personal_commands: HashSet<String>,
}

impl fmt::Debug for CommonSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("CommonSlice");
        d.field("turns", &self.turns)
            .field("turn_runner", &self.turn_runner)
            .field("archive_imports", &self.archive_imports)
            .field("originals", &self.originals)
            .field("photograveur", &self.photograveur)
            .field("config", &self.config)
            .field("redaction_config", &self.redaction_config)
            .field("chat_provider", &self.chat_provider)
            .field("pruning_abort_handle", &self.pruning_abort_handle);
        #[cfg(feature = "client-notifications")]
        d.field("scheduler_abort_handle", &self.scheduler_abort_handle);
        #[cfg(feature = "slash-commands")]
        d.field("command_registry", &self.command_registry)
            .field("command_arg_specs", &self.command_arg_specs);
        d.finish_non_exhaustive()
    }
}

/// Authentication and authorization subsystem.
///
/// Holds auth manager, JWKS, auth middleware, CSRF, Firebase, the `OAuth2` rate
/// limiter, the admin JWT secret, the per-tenant OAuth client, and (under
/// `provider-sciotte`) the hosted-login nonce store + mint rate limiter. Also
/// carries an [`AuthRepos`] projection for future per-view trait migration.
#[derive(Clone)]
pub struct AuthSlice {
    /// Authentication manager for user identity verification.
    pub auth_manager: Arc<AuthManager>,
    /// JSON Web Key Set manager for RS256 JWT signing and verification.
    pub jwks_manager: Arc<JwksManager>,
    /// Authentication middleware for MCP request validation.
    pub auth_middleware: Arc<McpAuthMiddleware>,
    /// CSRF token manager for request forgery protection.
    pub csrf_manager: Arc<CsrfTokenManager>,
    /// Firebase Authentication handler for social login (Google, Apple, etc.).
    pub firebase_auth: Option<Arc<FirebaseAuth>>,
    /// Rate limiter for `OAuth2` endpoints.
    pub oauth2_rate_limiter: Arc<OAuth2RateLimiter>,
    /// `DPoP` proof verification and replay memory (RFC 9449), shared by the
    /// token endpoint, PAR and the auth middleware.
    pub dpop_proofs: Arc<DpopProofs>,
    /// The bot check on the self-serve sign-up form; `None` when Turnstile's
    /// keys are not configured, and sign-up then runs unchecked.
    pub human_check: Option<Arc<dyn HumanCheck>>,
    /// The check on the domain of an address typed at sign-up; `None` on a
    /// server with no HTTPS public URL.
    pub mail_domains: Option<SignupDomains>,
    /// Secret key for admin JWT token generation.
    pub admin_jwt_secret: Arc<str>,
    /// Passkey ceremonies over the configured relying party (carnet#1849);
    /// `None` where the issuer is neither HTTPS nor localhost, which turns
    /// passkey enrolment off.
    pub passkeys: Option<Arc<PasskeyService>>,
    /// Cache-backed one-time nonce store for link-token page loads.
    #[cfg(feature = "provider-sciotte")]
    pub nonce_store: Arc<NonceStore<Cache>>,
    /// Auth-domain repository view (projection of [`CommonSlice::repos`]).
    pub repos: AuthRepos,
}

impl fmt::Debug for AuthSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthSlice")
            .field("admin_jwt_secret", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// Agent generation context.
///
/// `database` is retained for lifecycle (migrations, encryption key updates),
/// system settings, and pool access (`NotificationService`,
/// `AdminConfigService`); data access should go through repos instead.
#[derive(Clone)]
pub struct AgentSlice {
    /// Database connection pool for persistent storage operations.
    pub database: Arc<Database>,
    /// Admin configuration service for runtime parameter management.
    pub admin_config: Option<Arc<AdminConfigService>>,
    /// Agent-domain repository view (projection of [`CommonSlice::repos`]).
    pub repos: AgentRepos,
}

impl fmt::Debug for AgentSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentSlice")
            .field("admin_config", &self.admin_config)
            .finish_non_exhaustive()
    }
}

/// Fitness data and intelligence subsystem.
#[derive(Clone)]
pub struct FitnessSlice {
    /// Registry of fitness data providers (Strava, Garmin, WHOOP, Terra).
    pub provider_registry: Arc<ProviderRegistry>,
    /// The weather clients (history, forecast, place geocoder), built on the
    /// origins the deployment configuration's `weather_api` names.
    pub weather: Arc<WeatherClients>,
    /// Dravr's own Overpass instance route discovery asks before the public
    /// ones, with the one identity-token source every search shares, built
    /// from `external_services.overpass_self_hosted_*`; `None` when the
    /// deployment runs none (carnet#1940).
    pub own_overpass: Option<OwnOverpass>,
    /// Health data sync orchestrator for wearable provider synchronization.
    #[cfg(feature = "health-sync")]
    pub sync_orchestrator: Option<Arc<dravr_enforme::SyncOrchestrator>>,
    /// Storage adapter behind the sync orchestrator, kept so the
    /// AuthService-backed credential refresher can be injected post-Arc
    /// (see `services::health_sync_refresher`).
    #[cfg(feature = "health-sync")]
    pub sync_storage: Option<Arc<PierreSyncStorage>>,
    /// Abort handle for the background health data sync scheduler task.
    #[cfg(feature = "health-sync")]
    pub sync_scheduler_abort_handle: Option<AbortHandle>,
    /// Hot-swappable cageux intelligence config snapshot.
    pub cageux_config_registry: Arc<CageuxConfigRegistry>,
    /// Hot-swappable coaching harness config snapshot.
    pub harness_config_registry: Arc<HarnessConfigRegistry>,
    /// Hot-swappable Guardian policy snapshot (defaults ← DB doc ← env).
    pub guardian_config_registry: Arc<GuardianConfigRegistry>,
    /// Hot-swappable per-persona output-format conformance contracts.
    pub persona_contract_registry: Arc<PersonaContractRegistry>,
    /// Fitness-domain repository view (projection of [`CommonSlice::repos`]).
    pub repos: FitnessRepos,
}

impl fmt::Debug for FitnessSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("FitnessSlice");
        d.field("guardian_config_registry", &self.guardian_config_registry)
            .field("persona_contract_registry", &self.persona_contract_registry);
        #[cfg(feature = "health-sync")]
        d.field("sync_orchestrator", &self.sync_orchestrator)
            .field("sync_storage", &self.sync_storage)
            .field(
                "sync_scheduler_abort_handle",
                &self.sync_scheduler_abort_handle,
            );
        d.finish_non_exhaustive()
    }
}

/// Streaming transports.
#[derive(Clone)]
pub struct SseSlice {
    /// AG-UI run registry — chat pipeline publishes per-run broadcast channels here.
    pub agui_registry: Arc<AgUiRunRegistry>,
}

impl fmt::Debug for SseSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SseSlice").finish_non_exhaustive()
    }
}

/// Agent-to-agent protocol subsystem.
#[derive(Clone)]
pub struct A2ASlice {
    /// A2A protocol client manager for agent-to-agent communication.
    #[cfg(feature = "protocol-a2a")]
    pub a2a_client_manager: Arc<A2AClientManager>,
}

impl fmt::Debug for A2ASlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("A2ASlice").finish_non_exhaustive()
    }
}

/// Billing subsystem.
#[derive(Clone)]
pub struct BillingSlice {
    /// Pluggable billing provider (Stripe / `RevenueCat` / Dummy / …).
    pub billing_provider: Arc<dyn BillingProvider>,
    /// Usage-domain repository view (projection of [`CommonSlice::repos`]).
    pub repos: UsageRepos,
}

impl fmt::Debug for BillingSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BillingSlice").finish_non_exhaustive()
    }
}

/// MCP tool dispatch internals.
#[derive(Clone)]
pub struct McpSlice {
    /// Central registry for MCP tool discovery and execution.
    pub tool_registry: Arc<ToolRegistry>,
    /// Tool selection service for per-tenant MCP tool filtering.
    pub tool_selection: Arc<ToolSelectionService>,
    /// The signer of every published tool definition and the signatures it
    /// made (`def_sig`, carnet#1543): empty until the composition root
    /// installs the checkpoint signer, so a deployment without one publishes
    /// none.
    pub tool_def_sigs: Arc<ToolDefSignatures>,
    /// Prompt registry for hot-reloadable system prompts and agent personas.
    pub prompt_registry: Arc<PromptRegistry>,
    /// Tool description registry for hot-reloadable MCP tool schema overlays.
    pub tool_description_registry: Arc<ToolDescriptionRegistry>,
    /// Evidence registry for hot-reloadable claim verification corpus.
    pub evidence_registry: Arc<EvidenceRegistry>,
    /// Messaging strings registry for hot-reloadable user-facing canned replies.
    pub messaging_strings_registry: Arc<MessagingStringsRegistry>,
    /// Training catalogue registry — the hot-reloadable workout bank, flavours,
    /// season skeletons and selection table the agent prescribes from.
    pub training_catalogue_registry: Arc<TrainingCatalogueRegistry>,
    /// Best-effort notifier that pushes a "your historical backfill finished"
    /// notice back to the channel that triggered a background activity backfill.
    /// `None` when messaging is compiled out. Exposed to the detached backfill
    /// task through [`pierre_tool_runtime::runtime::ToolRuntime::backfill_notifier`].
    #[cfg(feature = "client-messaging")]
    pub backfill_notifier: Option<Arc<dyn BackfillNotifier>>,
    /// Builds the channel adapter a message is verified or sent through: the
    /// one factory the webhook routes, the messaging workers and every
    /// proactive sender of this context share.
    #[cfg(feature = "client-messaging")]
    pub channel_adapters: Arc<dyn ChannelAdapterFactory>,
    /// Posts into a group's own bound chat — the room post a coach's plan
    /// publish leaves there (carnet#1249). Exposed to the publish through
    /// [`pierre_tool_runtime::runtime::ToolRuntime::group_chat_poster`]. The
    /// weekly digest posts through a poster of the same kind, built over the
    /// routine engine's own adapters.
    #[cfg(all(feature = "client-messaging", feature = "client-groups"))]
    pub group_chat_poster: Arc<dyn GroupChatPoster>,
    /// The verified coach post the platform makes on its own initiative,
    /// shared (same `Arc`) with [`ServerBackfillNotifier`] so the
    /// backfill-completion push can answer in the agent's own words instead of
    /// a templated list. Empty until the composition root installs it
    /// post-`Arc` in `spawn_background_workers` (the post needs the
    /// `Arc<ServerContext>`, absent when the notifier is built). Mirrors the
    /// SSE protocol-factory install.
    #[cfg(feature = "client-messaging")]
    pub platform_post: Arc<OnceLock<Arc<dyn PlatformPost>>>,
    /// The routine engine (ADR-036): the routes it is reached through — a
    /// delivered wake, the admin reconcile, a changed check-in cadence — find
    /// it here. Empty until the composition root installs it post-`Arc`,
    /// beside the platform post it fires through.
    #[cfg(feature = "client-messaging")]
    pub routines: Arc<OnceLock<Arc<RoutineEngine>>>,
    /// Asks a question again in its asker's private place — their Home, or
    /// a coach's lane — as a turn of theirs (carnet#2048). Exposed to the
    /// chat tool that asks through
    /// [`pierre_tool_runtime::runtime::ToolRuntime::private_asker`]. Empty
    /// until the composition root installs it post-`Arc`, since the turn it
    /// starts needs the `Arc<ServerContext>`.
    #[cfg(all(feature = "client-messaging", feature = "client-chat"))]
    pub private_asker: Arc<OnceLock<Arc<dyn PrivateAsker>>>,
    /// Where a live write's landing goes (carnet#1486): exposed to every
    /// writer through
    /// [`pierre_tool_runtime::runtime::ToolRuntime::session_landed_sink`] and
    /// handed the Garmin push worker's landings. Sends the per-session digest
    /// until the composition root layers the coach's landing post on.
    pub session_landed: Arc<SessionLandedRouter>,
    /// Told once a provider connect lands an athlete's data, so the coach
    /// speaks first (carnet#831). Shared with every
    /// [`pierre_routes_auth::AuthRoutesContext`] built from this context, and
    /// empty until the composition root installs the poster post-`Arc`.
    #[cfg(feature = "protocol-rest")]
    pub first_sync: pierre_routes_auth::FirstSyncSlot,
    /// Contremaitre configuration for GitHub sync and webhook verification.
    pub contremaitre_config: Option<ContremaitreConfig>,
}

impl fmt::Debug for McpSlice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpSlice")
            .field("tool_registry", &self.tool_registry)
            .field("tool_selection", &self.tool_selection)
            .finish_non_exhaustive()
    }
}
