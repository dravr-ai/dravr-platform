// ABOUTME: Server implementation for serving users with isolated data access
// ABOUTME: Production-ready server with authentication and user isolation capabilities
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![recursion_limit = "256"]
#![deny(unsafe_code)]
// A pub item this binary never uses is reachable from nowhere: the lint is
// crate-level because a library's test harness is a binary too, where it
// would flag every pub item the unit tests do not call.
#![deny(dead_code_pub_in_binary)]

//! # Dravr API Server Binary
//!
//! This binary starts the multi-protocol Dravr API with user authentication,
//! secure token storage, and database management.

use clap::{error::ErrorKind, Parser};
use dravr_barrage::blob::BlobStore;
use dravr_barrage::keyed::Signer;
use dravr_tronc::dates::Timestamp;
use dravr_tronc::mcp::transport::stdio;
use pierre_auth::apple_oidc::AppleOidcClient;
use pierre_auth::auth::AuthManager;
use pierre_auth::firebase_identity::FirebaseIdentityDeleter;
use pierre_auth::key_management::KeyManager;
use pierre_cache::Cache;
use pierre_config::database::DatabaseUrl;
use pierre_config::environment::{ServerConfig, TokioRuntimeConfig};
#[cfg(feature = "client-messaging")]
use pierre_config::timeouts::ServerTimeouts;
use pierre_contremaitre::ContremaitreConfig;
use pierre_core::billing::stripe::StripeProvider;
use pierre_core::billing::BillingProvider;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::redaction::redact_url;
use pierre_database::backends::factory::Database;
use pierre_database::backends::shared::key_material::KeyStoreQueue;
use pierre_database::RepositoryRegistry;
use pierre_llm::config::LlmChain;
use pierre_mcp_server::analytics_sink::{PierreAnalyticsProvider, PierreNotifyEnricher};
use pierre_mcp_server::cache::cache_from_env;
#[cfg(feature = "client-messaging")]
use pierre_mcp_server::routes::messaging::slack_actions::OpsDecisionActions;
use pierre_mcp_server::services::turn_lifecycle::{
    run_to_exit, serve_until_drained, shutdown_signal,
};
use pierre_mcp_server::startup_banner::display_available_endpoints;
use pierre_mcp_server::tls::install_process_crypto_provider;
use pierre_mcp_server::{
    constants::init_server_config,
    features::FeatureConfig,
    mcp::{
        host_seams::build_mcp_server,
        multitenant::ProviderToolRouter,
        resources::{ServerContext, ServerContextOptions},
    },
    utils::http_client::initialize_http_clients,
};
use pierre_services::admin_settings::get_auto_approval_settings;
use pierre_services::agent_package_repair::repair_stored_flavours;
#[cfg(feature = "client-messaging")]
use pierre_services::channel_adapters::ConfigChannelAdapters;
use pierre_services::chat_provider_factory::{
    record_tier_checks, run_boot_llm_probe, spawn_periodic_llm_probe,
};
use pierre_services::llm_usage_recorder::LlmUsageSink;
use pierre_services::server_lifecycle;
use secrecy::ExposeSecret;

type Result<T> = AppResult<T>;
use std::{env, result, sync::Arc};

use pierre_mcp_server::services::archive_import::ArchiveImports;
use pierre_mcp_server::services::originals::blob_store_from_env;
#[cfg(feature = "client-messaging")]
use pierre_mcp_server::services::turn_runner::TurnRunner;
use pierre_services::barrage_live_store::{record_stores, RecordStores};
use tokio::runtime::{Builder, Runtime};
use tracing::{error, info, warn};

#[path = "pierre-mcp-server/env_validation.rs"]
mod env_validation;
use env_validation::validate_required_environment;
/// Command-line arguments for the Dravr MCP server
#[derive(Debug, Parser)]
#[command(name = "pierre-mcp-server")]
#[command(version = env!("CARGO_PKG_VERSION"))]
#[command(about = "Dravr API - Multi-protocol fitness data API for LLMs")]
pub struct Args {
    /// Configuration file path for providers
    #[arg(short, long)]
    config: Option<String>,

    /// Override HTTP port
    #[arg(long)]
    http_port: Option<u16>,

    /// Run in stdio-only mode (disables HTTP/SSE transports)
    #[arg(long)]
    stdio: bool,
}

// Provider-synthetic defense-in-depth: the actual prod safety is
// 1. `default_provider()` returns `Option<String>` (no implicit fallback to synthetic),
// 2. The `production-providers` Cargo feature explicitly excludes `provider-synthetic`.
// A `compile_error!` gate here turned out to be too aggressive — CI integration tests
// build `--release` with default features (which include `provider-synthetic`), and
// the gate fired on every CI run blocking the actual fix from shipping. Re-add as a
// runtime warning if a dedicated `production` cfg lands.

fn main() -> Result<()> {
    // Before anything can build a rustls config: two providers are linked, so
    // a builder that names none needs this default (carnet#1962).
    install_process_crypto_provider();

    let args = parse_args_or_default();

    // Load runtime config first to build the Tokio runtime
    let runtime_config = TokioRuntimeConfig::from_env();
    let runtime = build_tokio_runtime(&runtime_config)?;

    // Run the async server on our configured runtime, then shut the runtime
    // down without waiting on the background work it still holds.
    run_to_exit(runtime, async {
        let config = setup_configuration(&args)?;
        let result = bootstrap_server(config, args.stdio).await;
        // Flush buffered OTLP spans/metrics before exit. No-op unless the
        // `telemetry` feature is compiled in and the pipeline activated.
        // Runs inside the runtime so batch exporters can drain their workers.
        pierre_logging::shutdown_telemetry();
        result
    })
}

/// Build a Tokio runtime with configurable worker threads
fn build_tokio_runtime(config: &TokioRuntimeConfig) -> Result<Runtime> {
    let mut builder = Builder::new_multi_thread();

    // Configure worker threads if specified
    if let Some(workers) = config.worker_threads {
        builder.worker_threads(workers);
        eprintln!("Tokio runtime: {workers} worker threads (from TOKIO_WORKER_THREADS)");
    }

    // Configure thread stack size if specified
    if let Some(stack_size) = config.thread_stack_size {
        builder.thread_stack_size(stack_size);
        let stack_kb = stack_size / 1024;
        eprintln!("Tokio runtime: {stack_kb}KB thread stack (from TOKIO_THREAD_STACK_SIZE)");
    }

    // Configure thread naming
    builder.thread_name(&config.thread_name);

    // Enable drivers
    if config.enable_io {
        builder.enable_io();
    }
    if config.enable_time {
        builder.enable_time();
    }

    builder
        .build()
        .map_err(|e| AppError::internal(format!("Failed to build Tokio runtime: {e}")))
}

/// Parse command line arguments or use defaults on failure
fn parse_args_or_default() -> Args {
    match Args::try_parse() {
        Ok(args) => args,
        Err(e) => {
            // Handle --version and --help specially - they should print and exit
            if e.kind() == ErrorKind::DisplayVersion || e.kind() == ErrorKind::DisplayHelp {
                e.exit();
            }
            // For actual errors, use defaults
            eprintln!("Argument parsing failed: {e}");
            eprintln!("Using default configuration for production mode");
            Args {
                config: None,
                http_port: None,
                stdio: false,
            }
        }
    }
}

/// Setup server configuration from environment and arguments
fn setup_configuration(args: &Args) -> Result<ServerConfig> {
    // Validate required environment variables before loading config
    validate_required_environment()?;

    let mut config = ServerConfig::from_env()?;

    if let Some(http_port) = args.http_port {
        config.http_port = http_port;
    }

    // Register the PostHog analytics provider before logging init so the
    // NotifyLayer can attach the sink (active only when POSTHOG_API_KEY is set).
    pierre_logging::set_analytics_provider(Arc::new(PierreAnalyticsProvider));
    // Register the notify enricher so every Slack/PostHog event carries the
    // user's email (from the identity cache) and a display emoji, and a
    // coach-access request links the console that decides it.
    pierre_logging::set_notify_enricher(Arc::new(PierreNotifyEnricher::new(
        config.frontend_url.as_deref(),
    )));
    // Register the ops buttons: Approve/Reject under user.pending_approval,
    // Grant/Decline under coach_access.requested, Raise to Enterprise under
    // quota.limit_reached; the Slack interactivity route that answers them is
    // a messaging route.
    #[cfg(feature = "client-messaging")]
    pierre_logging::set_notify_actions(Arc::new(OpsDecisionActions));
    pierre_logging::init_from_env()?;
    info!("Starting Dravr API - Production Mode");
    info!("{}", config.summary());

    validate_oauth_providers(&config);

    Ok(config)
}

/// Validate OAuth provider credentials at startup
fn validate_oauth_providers(config: &ServerConfig) {
    info!("Validating OAuth provider credentials...");
    let all_valid = validate_all_providers(config);
    log_validation_result(all_valid);
}

/// Validate all OAuth providers and return combined result
fn validate_all_providers(config: &ServerConfig) -> bool {
    let strava_valid = config.oauth.strava.validate_and_log("strava");
    let garmin_valid = config.oauth.garmin.validate_and_log("garmin");
    strava_valid && garmin_valid
}

/// Log OAuth validation result
fn log_validation_result(all_valid: bool) {
    if all_valid {
        info!("OAuth credential validation passed for all enabled providers");
    } else {
        error!("OAuth credential validation failed - check client_id/client_secret configuration");
        error!("Hint: Compare secret_fingerprint with known good values to detect mismatches");
    }
}

/// Bootstrap the complete server with all dependencies
async fn bootstrap_server(config: ServerConfig, stdio_only: bool) -> Result<()> {
    // Validate feature configuration before any expensive initialization
    // The validate() function logs all enabled features
    FeatureConfig::validate()?;

    initialize_global_configs(&config)?;

    let (database, auth_manager, jwt_secret) = initialize_core_systems(&config).await?;
    let cache = initialize_cache().await?;
    let server = create_server(database, auth_manager, &jwt_secret, &config, cache).await?;
    run_server(server, &config, stdio_only).await
}

fn initialize_global_configs(config: &ServerConfig) -> Result<()> {
    initialize_http_clients(&config.http_client);
    info!("HTTP client configuration initialized");

    init_server_config()?;
    info!("Static server configuration initialized");

    Ok(())
}

async fn initialize_cache() -> Result<Cache> {
    let cache = cache_from_env().await?;
    info!("Cache initialized successfully");
    Ok(cache)
}

/// Initialize core systems (key management, database, auth)
async fn initialize_core_systems(config: &ServerConfig) -> Result<(Database, AuthManager, String)> {
    let (mut key_manager, database_encryption_key) = bootstrap_key_management()?;
    let database = initialize_database(config, database_encryption_key).await?;
    let mut queue = KeyStoreQueue::new(database.boot_deadline(), "dek");
    loop {
        match key_manager.complete_initialization(&database).await {
            Err(e) if queue.wait_after(&e).await => {}
            done => break done,
        }
    }?;
    info!("Two-tier key management system fully initialized");

    let repos = database.repositories();
    repair_package_flavours(repos).await;
    let jwt_secret_string = initialize_jwt_secret(&database, repos, config).await?;
    let auth_manager = create_auth_manager(config);

    Ok((database, auth_manager, jwt_secret_string))
}

/// Rewrite the stored package flavours the kernel refuses for a ladder level
/// that allows no hard session yet opens a quality purpose, before any plan
/// reads them.
///
/// Never fatal: a flavour this cannot rewrite stays what it already was to
/// the resolver — a row it logs and skips.
async fn repair_package_flavours(repos: &RepositoryRegistry) {
    match repair_stored_flavours(repos).await {
        Ok(report) => info!(
            flavours_read = report.flavours_read,
            repaired = report.repaired.len(),
            unrepaired = report.unrepaired.len(),
            "Stored package flavours checked against the kernel"
        ),
        Err(e) => error!(
            error = %e,
            "Stored package flavour repair failed; a refused flavour stays skipped by the resolver"
        ),
    }
}

fn bootstrap_key_management() -> Result<(KeyManager, [u8; 32])> {
    let (key_manager, database_encryption_key) = KeyManager::bootstrap()?;
    info!("Two-tier key management system bootstrapped");
    Ok((key_manager, database_encryption_key))
}

async fn initialize_database(
    config: &ServerConfig,
    database_encryption_key: [u8; 32],
) -> Result<Database> {
    let database = Database::new(
        config.database.url.connection_string().expose_secret(),
        database_encryption_key.to_vec(),
        #[cfg(feature = "postgresql")]
        &config.database.postgres_pool,
    )
    .await?;
    info!(
        "Database initialized successfully: {}",
        database.backend_info()
    );
    info!(
        "Database URL: {}",
        redact_url(config.database.url.connection_string().expose_secret())
    );
    Ok(database)
}

/// Log startup warnings when no admin user is configured
fn log_missing_admin_warning(auto_approve: bool) {
    let oauth_behavior = if auto_approve {
        "auto-approve"
    } else {
        "pending"
    };
    error!(
        "No admin user configured! Email/password login unavailable. \
         Firebase/OAuth creates {oauth_behavior} users. Fix: cargo run --bin pierre-cli -- user create --email admin@example.com --password <password>"
    );
}

/// Check admin user status and log appropriate startup message
async fn check_admin_status(repos: &RepositoryRegistry, auto_approve: bool) {
    match repos.users.get_by_status("active", None).await {
        Ok(users) => {
            let admin_exists = users.iter().any(|u| u.role.is_admin());
            if admin_exists {
                info!("Admin user configured - server ready for authentication");
            } else {
                log_missing_admin_warning(auto_approve);
            }
        }
        Err(e) => {
            error!("Failed to check admin user status: {e}");
        }
    }
}

async fn initialize_jwt_secret(
    database: &Database,
    repos: &RepositoryRegistry,
    config: &ServerConfig,
) -> Result<String> {
    let jwt_secret_string = repos
        .security
        .get_or_create_system_secret("admin_jwt_secret")
        .await?;

    info!("Admin JWT secret ready for secure token generation");

    let auto_approval = get_auto_approval_settings(database, &config.app_behavior).await?;

    check_admin_status(repos, auto_approval.enabled).await;

    let domains = &config.app_behavior.auto_approve_domains;
    if !domains.is_empty() {
        info!(
            "Auto-approve domains: {} (users from these domains bypass approval)",
            domains.join(", ")
        );
    }

    Ok(jwt_secret_string)
}

fn create_auth_manager(config: &ServerConfig) -> AuthManager {
    #[allow(clippy::cast_possible_wrap)]
    {
        // Every `/oauth2/token` access token carries the metadata's `issuer`
        // (RFC 9068 §2.2); sessions keep the platform's own name.
        let auth_manager = AuthManager::new(config.auth.jwt_expiry_hours as i64)
            .with_oauth_issuer(config.oauth2_server.issuer_url.clone());
        info!("Authentication manager initialized with RS256");
        auth_manager
    }
}

/// Build the production [`pierre_llm::ChatProvider`] singleton ONCE at startup.
///
/// Every chat / agent / social / memory / health-probe caller shares this one
/// instance. For the Copilot backends this is what keeps a single runtime
/// subprocess + its in-memory GitHub→Copilot OAuth token cache warm across
/// the process lifetime once the first turn has started it — without it,
/// each call (and each recovery pass) would respawn the subprocess and re-run
/// the token exchange.
///
/// Returns `None` on initialization failure so the binary keeps booting;
/// the LLM health probe records the failure, and the per-call
/// fallback in `chat_provider_from_resources_arc` preserves the old
/// build-per-call behaviour for request paths.
async fn build_chat_provider_singleton(
    llm_chain: &LlmChain,
) -> Option<Arc<pierre_llm::ChatProvider>> {
    match pierre_llm::ChatProvider::from_chain(llm_chain).await {
        Ok(p) => {
            info!("ChatProvider singleton built; reused across all callers");
            Some(Arc::new(p))
        }
        Err(e) => {
            error!(
                error = %e,
                "ChatProvider::from_chain failed at startup; chat callers will fall back to per-call build"
            );
            None
        }
    }
}

/// Build the production billing provider from environment configuration.
///
/// When `STRIPE_SECRET_KEY` or `STRIPE_WEBHOOK_SECRET` is present, wires the
/// real `StripeProvider`, which also requires `STRIPE_PRICE_PROFESSIONAL` and
/// `STRIPE_PRICE_PROFESSIONAL_EXTRA_ATHLETE` (`STRIPE_PRICE_ENTERPRISE` and
/// `STRIPE_PROMOTION_FOUNDING50` are optional). When the Stripe environment
/// is absent, returns `None` so resources init falls back to the in-tree
/// `DummyProvider` for local dev.
///
/// # Errors
///
/// A partial Stripe configuration stops the boot. Falling back to the
/// `DummyProvider` there would send a paying user to its placeholder checkout
/// page and refuse every real webhook.
fn build_billing_provider() -> Result<Option<Arc<dyn BillingProvider>>> {
    let set = |key: &str| env::var(key).is_ok_and(|v| !v.trim().is_empty());
    if !set("STRIPE_SECRET_KEY") && !set("STRIPE_WEBHOOK_SECRET") {
        info!("Stripe billing not configured; using DummyProvider");
        return Ok(None);
    }

    let provider = StripeProvider::from_env().map_err(|e| {
        AppError::config(format!(
            "Stripe billing is partially configured, so the server will not start: {e}"
        ))
    })?;
    // secret_fingerprint() is a SHA-256 prefix, never the raw key.
    info!(
        secret_fingerprint = %provider.client_fingerprint(),
        "Stripe billing provider configured"
    );
    Ok(Some(Arc::new(provider)))
}

/// The process-wide chat provider, or none for an in-memory (test) database.
///
/// In-memory (test) databases run headless: skip building the `ChatProvider` so a
/// test-spawned server never starts an interactive CLI provider (e.g. `copilot
/// --acp`, which blocks on browser OAuth). Tests that exercise chat inject a mock.
async fn startup_chat_provider(config: &ServerConfig) -> Option<Arc<pierre_llm::ChatProvider>> {
    if config.database.url.is_memory() {
        info!(
            "In-memory (test) database detected — skipping ChatProvider startup build (headless)"
        );
        return None;
    }
    build_chat_provider_singleton(&config.llm_chain).await
}

/// Create server instance with all resources
async fn create_server(
    database: Database,
    auth_manager: AuthManager,
    jwt_secret: &str,
    config: &ServerConfig,
    cache: Cache,
) -> Result<ProviderToolRouter> {
    let rsa_key_size = get_rsa_key_size();
    info!("Using {}-bit RSA keys for JWT signing", rsa_key_size);

    // Seed the messaging channel configs the configuration read from the
    // environment (idempotent upsert)
    #[cfg(feature = "client-messaging")]
    {
        use pierre_mcp_server::messaging_seed;
        let repos = database.repositories();
        messaging_seed::seed_from_config(repos, &config.channels, &config.webhooks).await;
        messaging_seed::key_bot_token_digests(repos).await;
    }

    let chat_provider_singleton = startup_chat_provider(config).await;
    let billing_provider = build_billing_provider()?;
    #[cfg(feature = "client-messaging")]
    let turn_runner = Some(select_turn_runner(&config.timeouts));
    #[cfg(not(feature = "client-messaging"))]
    let turn_runner = None;

    // After the platform's own migrations (the database is open) and before
    // any request: on Postgres the barrage schema migrates here.
    // Every live provider read is kept here; without it no read can be
    // stored, so the boot stops rather than run on a store it cannot keep.
    // Imports and the export share the same handle.
    let barrage = record_stores(&database, &config.database.url)
        .await
        .map_err(|reason| AppError::internal(format!("activity record store: {reason}")))?;
    let live_records = Arc::clone(&barrage.records);
    // The record_log checkpoint signer (carnet#1542): the Cloud KMS key, a
    // local key without KMS, or none on a KMS deployment that names no key.
    // An in-memory database starts no record_log worker, so it publishes no
    // key that would sign nothing.
    let checkpoint_signer = if config.database.url.is_memory() {
        None
    } else {
        use pierre_services::barrage_keys::{checkpoint_signer, PlatformKeyed};
        checkpoint_signer(&PlatformKeyed::of(&database)).await?
    };
    let (blobs, archive_imports) = select_original_stores(&barrage, &config.database.url).await;

    let resources_instance = ServerContext::new(
        database,
        auth_manager,
        jwt_secret,
        Arc::new(config.clone()),
        cache,
        ServerContextOptions {
            rsa_key_size_bits: Some(rsa_key_size),
            // Loaded from the store inside ServerContext::new; a failed read
            // of the signing keys stops the boot (carnet#696).
            jwks_manager: None,
            llm_provider: None, // The ChatProvider singleton serves LLM calls in production
            chat_provider: chat_provider_singleton,
            extra_tools: Vec::new(),
            billing_provider,
            turn_runner,
            archive_imports: Some(archive_imports),
            live_records: Some(Arc::clone(&live_records)),
            blobs: Some(blobs.clone()),
            lab_reader: None,
            pdf_text_bin: None,
            // The overlay the deployment's environment names, synced in the
            // background from the context's first poll tick.
            contremaitre: ContremaitreConfig::from_env(),
            // The production factory, named by this binary and by no
            // constructor of the options: the adapter each tenant's stored
            // channel config names.
            #[cfg(feature = "client-messaging")]
            channel_adapters: Arc::new(ConfigChannelAdapters),
        },
    )
    .await?;

    // Every published tool definition is signed by the checkpoint key
    // (`def_sig`, carnet#1543), installed before the first request; without a
    // signer, none is.
    if let Some(signer) = &checkpoint_signer {
        resources_instance
            .mcp
            .tool_def_sigs
            .install(Arc::clone(signer))?;
    }

    // Wired before any worker or request can start a turn.
    record_chain_tier_checks(&resources_instance);

    let resources =
        spawn_background_workers(resources_instance, &barrage, blobs.ok(), checkpoint_signer);
    run_boot_steps_before_bind(&resources).await;

    server_lifecycle::notify_started();

    // Initialize product analytics (PostHog or noop)
    pierre_mcp_server::init_analytics();

    Ok(ProviderToolRouter::new(resources))
}

/// The messaging turn runner the environment selects (registre#126).
///
/// A Cloud Tasks configuration missing a piece is refused here, at boot,
/// rather than booting into a mode that would enqueue turns nowhere.
#[cfg(feature = "client-messaging")]
fn select_turn_runner(timeouts: &ServerTimeouts) -> Arc<TurnRunner> {
    use pierre_mcp_server::services::turn_runner::turn_watchdog;
    use std::process;

    let runner = TurnRunner::from_env(turn_watchdog(timeouts)).unwrap_or_else(|e| {
        error!(error = %e, "messaging turn runner configuration refused");
        process::exit(1)
    });
    info!(runner = runner.label(), "Messaging turn runner selected");
    Arc::new(runner)
}

/// Log the live refresh-token families that name no grant (carnet#1550).
///
/// Each tenant is read on its own: one line per tenant, client and user, with
/// how many families each holds; never a token or family id.
async fn report_ungranted_refresh_families(repos: &RepositoryRegistry) {
    let tenants = match repos.tenants.get_all().await {
        Ok(tenants) => tenants,
        Err(e) => {
            warn!(error = %e, "Could not list the tenants to read refresh tokens without a grant");
            return;
        }
    };
    let now = Timestamp::now();
    let mut groups = 0_usize;
    for tenant in &tenants {
        groups +=
            report_tenant_ungranted_refresh_families(repos, &tenant.id.to_string(), now).await;
    }
    info!(
        groups,
        tenants = tenants.len(),
        "Refresh-token grant backfill: groups left without a grant"
    );
}

/// Log `tenant_id`'s live refresh-token families that name no grant, one
/// line per client and user; returns how many such groups it logged (0 when
/// the read fails, which is logged instead).
async fn report_tenant_ungranted_refresh_families(
    repos: &RepositoryRegistry,
    tenant_id: &str,
    now: Timestamp,
) -> usize {
    let left = match repos
        .oauth2_server
        .refresh_families_without_grant(tenant_id, now)
        .await
    {
        Ok(left) => left,
        Err(e) => {
            warn!(
                tenant_id = %tenant_id,
                error = %e,
                "Could not read refresh tokens without a grant"
            );
            return 0;
        }
    };
    for group in &left {
        info!(
            tenant_id = %group.tenant_id,
            client_id = %group.client_id,
            user_id = %group.user_id,
            families = group.families,
            "Live refresh-token families with no named grant: the grant backfill matched none, or several"
        );
    }
    left.len()
}

/// The deployment's blob store, which keeps every original file (an import's
/// recordings and the files athletes upload), and the archive imports on it.
async fn select_original_stores(
    barrage: &RecordStores,
    url: &DatabaseUrl,
) -> (result::Result<Arc<dyn BlobStore>, String>, ArchiveImports) {
    let blobs = blob_store_from_env(url).await;
    if let Err(reason) = &blobs {
        warn!(reason = %reason, "No blob store: uploads and archive imports are not available");
    }
    let archive_imports = ArchiveImports::from_env(barrage, blobs.clone());
    (blobs, archive_imports)
}

/// The boot steps that reach outside the process, awaited before `run_server`
/// binds the listener: the LLM probe and, with messaging, the publish of the
/// slash-command menus.
///
/// Startup is the one time Cloud Run guarantees this instance CPU under
/// `cpu_idle` (ADR-037); a task left running past it only progresses while
/// some later request is served. The two run concurrently, so the boot waits
/// for the slower one rather than for both in turn, and each carries its own
/// bound: neither can keep the server from binding.
async fn run_boot_steps_before_bind(resources: &ServerContext) {
    #[cfg(feature = "client-messaging")]
    {
        use pierre_mcp_server::services::channel_menus::{
            publish_channel_menus, ChannelMenuTargets,
        };
        // A step of this binary's boot and of nothing else: a context built
        // anywhere else publishes to no one. It no-ops for a channel the
        // deployment does not run.
        let targets = ChannelMenuTargets::from_config(&resources.common.config.channels);
        tokio::join!(
            probe_llm_before_bind(resources),
            publish_channel_menus(resources, targets),
        );
    }
    #[cfg(not(feature = "client-messaging"))]
    probe_llm_before_bind(resources).await;
}

/// The LLM boot probe, awaited before `run_server` binds the listener.
///
/// It populates `llm_health` so the chat pipeline's turn gate reflects it,
/// and runs here while startup CPU is guaranteed: under Cloud Run's
/// `cpu_idle` a task spawned to run after startup is throttled between
/// requests (carnet#1352). It asks only the tiers that answer over HTTP,
/// concurrently and within `BOOT_PROBE_BUDGET`, so no Copilot or CLI child is
/// started off-request; those start inside the first turn that reaches them,
/// and recovery from an `Unhealthy` boot runs in the turn gate. A failure
/// refuses turns, never the Cloud Run startup probe, which hits `/health`.
///
/// Skipped for in-memory (test) servers, whose providers are test doubles.
async fn probe_llm_before_bind(resources: &ServerContext) {
    if resources.common.config.database.url.is_memory() {
        info!("In-memory (test) database detected — skipping LLM health probe (headless)");
        return;
    }
    run_boot_llm_probe(
        &resources.common.config.llm_chain,
        &resources.common.llm_health,
        resources.common.chat_provider.as_ref(),
        &LlmUsageSink::new(Arc::clone(&resources.common.repos.llm_usage)),
    )
    .await;
}

/// Spawn background workers (messaging outbound, Discord, Slack), returning shared resources
/// The chain's own second opinion on a tier that rejected a call is a billed
/// probe: it writes its row through the usage ledger (carnet#2025).
fn record_chain_tier_checks(resources: &ServerContext) {
    if let Some(provider) = resources.common.chat_provider.as_ref() {
        let usage = LlmUsageSink::new(Arc::clone(&resources.common.repos.llm_usage));
        let wired = record_tier_checks(provider, &usage);
        info!(wired, "LLM chain tier checks recorded on the usage ledger");
    }
}

fn spawn_background_workers(
    resources_instance: ServerContext,
    barrage: &RecordStores,
    blobs: Option<Arc<dyn BlobStore>>,
    checkpoint_signer: Option<Arc<dyn Signer>>,
) -> Arc<ServerContext> {
    let resources = Arc::new(resources_instance);

    // Install the platform post on the backfill-completion notifier now that
    // the composition-root Arc<ServerContext> exists. The notifier is built
    // pre-Arc (inside ServerContext::new), so the post — which needs the Arc
    // to drive `pierre_chat_pipeline::execute` — is plumbed in here, holding a
    // Weak<ServerContext> to avoid a DI-graph cycle. Mirrors the SSE
    // protocol-factory install above. Lets a finished historical backfill push
    // a real in-persona agent answer instead of a templated activity list, and
    // lets the coach speak first once a connect lands an athlete's data
    // (carnet#831): the auth routes report connects to the first-sync poster,
    // which posts through the same handle, as do the check-in on the cadence
    // each athlete chose and the reaction to a workout a live sync landed.
    #[cfg(feature = "client-messaging")]
    {
        use pierre_mcp_server::services::platform_post::install_platform_post;
        use pierre_mcp_server::services::routine_engine::install_routine_engine;
        let platform_post = install_platform_post(&resources);
        // The one engine that decides when the platform speaks first
        // (ADR-036): the check-in and the persona digest fire on its wakes,
        // and the reaction to a synced workout (carnet#1486) on the landing
        // sink every live write reports to.
        install_routine_engine(&resources, Arc::clone(&platform_post));
        #[cfg(feature = "health-sync")]
        {
            use pierre_mcp_server::services::first_sync_post::install_first_sync_post;
            install_first_sync_post(&resources, platform_post);
        }
        #[cfg(not(feature = "health-sync"))]
        drop(platform_post);
    }

    // A question a room cannot answer is asked again in its asker's Home or
    // lane, as a turn of theirs (carnet#2048). The asker starts that turn,
    // so it too holds a Weak<ServerContext> installed now that the Arc
    // exists.
    #[cfg(all(feature = "client-messaging", feature = "client-chat"))]
    {
        use pierre_mcp_server::services::ask_privately::install_private_asker;
        install_private_asker(&resources);
    }

    // Install the AuthService-backed credential refresher on the health-sync
    // storage now that the composition-root Arc<ServerContext> exists. Routes
    // scheduled-sync credential reads through the same refresh-and-persist
    // path live tool calls use, so an expired provider token no longer fails
    // every sync until a user happens to trigger a live fetch.
    #[cfg(feature = "health-sync")]
    {
        use pierre_mcp_server::services::health_sync_refresher::install_health_sync_refresher;
        install_health_sync_refresher(&resources);
    }

    // The periodic synthetic LLM probe, only where an interval is configured
    // (dev sets 0, so nothing is spawned there). The boot probe itself is
    // awaited in create_server, before the listener binds.
    if !resources.common.config.database.url.is_memory() {
        spawn_periodic_llm_probe(
            &resources.common.config.llm_chain,
            Arc::clone(&resources.common.llm_health),
            resources.common.chat_provider.as_ref().map(Arc::clone),
            LlmUsageSink::new(Arc::clone(&resources.common.repos.llm_usage)),
        );
    }

    // Messaging background workers: the outbound retry queue, and the resume
    // sweeper for turns a drained instance left on file (registre#126).
    #[cfg(feature = "client-messaging")]
    {
        use pierre_mcp_server::services::messaging_ingress::workers::start_background_workers;
        start_background_workers(Arc::clone(&resources));
    }

    // Start the short-link sweeper (deletes expired reconnect/connect links
    // every few hours). The shortener mints a row per link and the chat
    // reconnect path mints on every expired-session turn by design, so without
    // this reclaim the short_links table grows unbounded.
    {
        use pierre_mcp_server::start_short_link_sweeper;
        start_short_link_sweeper(
            Arc::clone(&resources.common.repos.short_links),
            Arc::clone(&resources.common.repos.worker_runs),
        );
    }

    // Start the OAuth launch sweeper. A connect flow that dies between the
    // authorize redirect and the callback leaves an unconsumed state row and no
    // other trace: on 2026-09-10 that shape was invisible to every signal we
    // keep while users could not connect. This reports the count so a broken
    // launch pages someone instead of hiding.
    {
        use pierre_mcp_server::start_oauth_launch_sweeper;
        start_oauth_launch_sweeper(
            Arc::clone(&resources.common.repos.oauth_client_state),
            Arc::clone(&resources.common.repos.worker_runs),
        );
    }

    // Start the connect-stall sweep. An athlete who answered the first
    // onboarding step and never got a provider connected reported nothing:
    // on 2026-11-24 three athletes in six days were stuck at connect and none
    // of it reached anyone. Each is now reported once, 30 minutes on.
    {
        use pierre_mcp_server::start_connect_stall_sweeper;
        start_connect_stall_sweeper(
            Arc::clone(&resources.common.repos.user_onboarding),
            Arc::clone(&resources.common.repos.users),
            Arc::clone(&resources.common.repos.worker_runs),
        );
    }

    // Start the one retention sweep (carnet#1482, D8): an hourly pass that
    // expires provider activities in the activity store and provider wellness
    // in the platform's tables, under the policy `pierre-cli config set
    // activity_retention.*` holds. Both start unset, so nothing expires (D9).
    {
        use pierre_mcp_server::start_retention_sweep_worker;
        start_retention_sweep_worker(&resources, Arc::clone(&barrage.records), blobs.clone());
    }

    // Name, once per boot, the live refresh-token families the one-time grant
    // backfill (migration 20261126001550, carnet#1550) left without a grant:
    // no live grant matched their tenant, client and user, or several did.
    // They keep being admitted as before; the log says who they are, by
    // tenant, client and user only. Detached, as nothing waits on it; a
    // panic in the report is logged rather than lost with its handle.
    {
        let repos = resources.common.repos.clone();
        let report = tokio::spawn(async move { report_ungranted_refresh_families(&repos).await });
        tokio::spawn(async move {
            if let Err(e) = report.await {
                error!(error = %e, "The refresh-token grant report task failed");
            }
        });
    }

    // Start the record_log worker (carnet#1542): keys erasures and
    // tombstones, baselines unlogged records, renames content-named
    // originals and uploaded files to their keyed names where a blob store
    // keeps them, sweeps orphaned logs, and, with a signer, cuts the hourly
    // checkpoint anchoring the deletion receipt chain; then baselines, logs
    // and (with a signer) signs consent grant receipts (carnet#1544).
    // Skipped for an in-memory database like the other ledger workers.
    if !resources.common.config.database.url.is_memory() {
        use pierre_mcp_server::services::archive_import::ops;
        use pierre_services::record_log_worker::{
            start_record_log_worker, GrantReceiptOutbox, KeyedNameStores, RecordLogWorker,
        };
        let repos = &resources.common.repos;
        start_record_log_worker(
            Arc::new(
                RecordLogWorker::new(
                    Arc::clone(&barrage.records),
                    Arc::clone(&repos.import_tombstones),
                    Arc::clone(&repos.account_deletion),
                    Arc::clone(&repos.users),
                    // The issuer `/.well-known/did.json` names the key under, so a
                    // receipt's `kid` resolves to the published key.
                    GrantReceiptOutbox {
                        events: Arc::clone(&repos.oauth_grant_events),
                        issuer_url: resources.common.config.oauth2_server.issuer_url.clone(),
                    },
                    checkpoint_signer,
                    blobs.map(|blobs| {
                        let originals = barrage.with_blobs(blobs);
                        KeyedNameStores {
                            // Re-keys pre-v0.28 Apple ids and projects them as an
                            // import does, whether or not imports run here
                            // (carnet#1550).
                            apple_rekey: Some(ops::importer_over(&resources, originals.clone())),
                            originals,
                            uploads: Arc::clone(&resources.common.originals),
                        }
                    }),
                )
                // Outside clients' proposals: their ingest and review entries.
                .with_agent_records(Arc::clone(&repos.agent_written_records)),
            ),
            Arc::clone(&repos.worker_runs),
        );
    }

    // Start the identity deletion sweeper (carnet#798): retries, with
    // backoff, every deleted account's Firebase identity that Google did not
    // confirm deleting right after the account delete, and every Sign in with
    // Apple revocation Apple did not confirm before it (carnet#1882), and
    // raises one stuck past its alert threshold. Not started when neither
    // Firebase nor Sign in with Apple is configured.
    {
        use pierre_mcp_server::start_firebase_identity_sweeper;
        start_firebase_identity_sweeper(
            Arc::clone(&resources.common.repos.firebase_identity_deletions),
            FirebaseIdentityDeleter::from_config(&resources.common.config.firebase).map(Arc::new),
            AppleOidcClient::from_config(&resources.common.config.oauth2_server).map(Arc::new),
            Arc::clone(&resources.common.repos.worker_runs),
        );
    }

    // Start the OAuth 2.0 client registration sweeper. `/oauth2/register` is
    // anonymous (RFC 7591) and every row it wrote used to be kept forever; this
    // deletes registrations past their expiry grace and the ones no user ever
    // authorized, under the retention policy in the OAuth2 server config.
    {
        use pierre_mcp_server::start_oauth2_client_sweeper;
        start_oauth2_client_sweeper(
            Arc::clone(&resources.common.repos.oauth2_server),
            Arc::clone(&resources.common.repos.worker_runs),
            resources.common.config.oauth2_server.client_retention,
        );
    }

    // Start the Strava seat reclaimer (carnet#505): an hourly pass that frees
    // the OAuth seats of athletes idle past `strava_seat_reclaim.idle_days`,
    // warning each one first. The policy is runtime configuration
    // (`pierre-cli config set strava_seat_reclaim.*`), read every pass; it
    // ships in observe, which only logs who it would act on.
    {
        use pierre_mcp_server::start_seat_reclaim_worker;
        start_seat_reclaim_worker(&resources);
    }

    // Start the landing sweep (carnet#1352): every live write records the
    // workout it landed before returning, and this hands out again — or,
    // in-process, runs — a landing whose run never finished.
    {
        use pierre_mcp_server::services::session_landing_jobs::start_landing_sweeper;
        start_landing_sweeper(&resources);
    }

    // Start the Garmin push inbox sweep (carnet#1155): runs every pushed
    // batch an instance stored but did not finish (it died, or a run was
    // handed back with a backoff), and deletes processed rows after a day.
    #[cfg(all(feature = "health-sync", feature = "provider-garmin"))]
    {
        use pierre_mcp_server::start_garmin_push_worker;
        start_garmin_push_worker(&resources);
    }

    // Start the daily Garmin grant check (carnet#1454): renews each live
    // Garmin grant's token and flags one Garmin refused to renew, so a dead
    // grant reads "Reconnect" even for an athlete who records nothing.
    #[cfg(all(feature = "health-sync", feature = "provider-garmin"))]
    {
        use pierre_mcp_server::start_garmin_grant_refresh;
        start_garmin_grant_refresh(&resources);
    }

    // Start the personal-best seed (carnet#582): walks each Strava athlete's
    // whole history once, one streams request per past run, paced by the
    // background share of the shared Strava budget, so a personal record is
    // only ever announced against the athlete's all-time bests.
    #[cfg(feature = "health-sync")]
    {
        use pierre_mcp_server::start_personal_best_seed;
        start_personal_best_seed(&resources);
    }

    // Start the upload samples backfill (carnet#1219): writes the samples of
    // activities uploaded before uploads were decoded into the one sample
    // store, a bounded pass at a time, so their reads stop decoding the file.
    {
        use pierre_mcp_server::start_upload_streams_backfill;
        start_upload_streams_backfill(&resources);
    }

    // Start the athlete places worker (carnet#1484): every fifteen minutes,
    // recomputes the places of up to twenty athletes whose cached activities
    // changed since their last clustering, from their stored tracks only.
    {
        use pierre_mcp_server::start_places_worker;
        start_places_worker(&resources);
    }

    // Recompute every athlete's training history once after the rule their
    // workouts merge by changed (Athlete Data Consolidation S3): the rollup is
    // scored when computed, so days computed under the previous rule keep its
    // copy's load until recomputed.
    {
        use pierre_mcp_server::start_precedence_recompute;
        start_precedence_recompute(&resources);
    }

    // Promote every athlete's empty or unvouched resting heart rate, VO2max
    // and weight anchors from their own measurements once a week (DECISION 5);
    // a promotion that moves the numbers load is scored against recomputes
    // that athlete's stored history.
    #[cfg(feature = "tools-config")]
    {
        use pierre_mcp_server::start_anchor_promotion;
        start_anchor_promotion(&resources);
    }

    // Start key rotation (carnet#1347): every instance re-reads the keyset
    // each minute, and one instance runs the rotation controller, which does
    // nothing until the keyset is adopted (`pierre-cli key adopt`).
    {
        use pierre_mcp_server::start_key_rotation;
        start_key_rotation(&resources);
    }

    // Start the archive import sweeps (carnet#1218): imports never given their
    // link expire, and a deleted account's imported history and uploaded
    // files are erased from the blob store, where one is placed (elsewhere
    // the queue drains with nothing to erase).
    {
        use pierre_mcp_server::start_archive_import_sweeps;
        start_archive_import_sweeps(&resources);
        // The originals bundles' sweep: stalled builds failed, expired ones deleted.
        if let Some(bundles) = &resources.common.originals_bundles {
            use pierre_services::originals_bundle::start_originals_bundle_sweep;
            drop(start_originals_bundle_sweep(
                bundles,
                &resources.common.repos,
            ));
        }
    }

    // Start the MCP task sweeper (deletes expired mcp_tasks rows hourly). The
    // tasks extension stamps every handle with `expires_at_ms` and advertises
    // the same budget to the client as `ttlMs`; reads filter on it, but until
    // this ran nothing deleted the row, so the table grew unbounded and the
    // advertised TTL was a promise no code kept.
    {
        use pierre_mcp_server::start_mcp_task_sweeper;
        start_mcp_task_sweeper(
            Arc::clone(&resources.common.repos.mcp_tasks),
            Arc::clone(&resources.common.repos.worker_runs),
        );
    }

    // Coaching background workers: the outcome evaluator, archetype aggregation
    // and the resumes. Skipped for in-memory test servers.
    {
        use pierre_mcp_server::start_coaching_workers;
        start_coaching_workers(&resources);
    }

    // Start Discord Gateway WebSocket client for real-time message and reaction delivery
    #[cfg(feature = "client-messaging")]
    {
        use pierre_mcp_server::start_discord_gateway;
        start_discord_gateway(&resources);
    }

    // Start Slack Socket Mode WebSocket client for real-time Slack event delivery
    // (no-op when SLACK_APP_TOKEN is unset; webhook path remains the default)
    #[cfg(feature = "client-messaging")]
    {
        use pierre_mcp_server::start_slack_socket_mode;
        start_slack_socket_mode(&resources);
    }

    resources
}

/// Get RSA key size from environment or use production default
fn get_rsa_key_size() -> usize {
    env::var("PIERRE_RSA_KEY_SIZE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4096)
}

/// Run the server after displaying endpoints
async fn run_server(
    server: ProviderToolRouter,
    config: &ServerConfig,
    stdio_only: bool,
) -> Result<()> {
    // The turns tracker outlives `server`, which each mode consumes.
    let turns = Arc::clone(&server.resources().common.turns);
    let serve = async move {
        if stdio_only {
            run_stdio_only_mode(server).await
        } else {
            run_http_mode(server, config).await
        }
    };
    serve_until_drained(serve, shutdown_signal(), &turns).await
}

/// Run server in stdio-only mode (no HTTP/SSE transports)
///
/// Drives the shared `dravr_tronc` MCP engine over stdin/stdout. The stdio
/// transport carries no HTTP bearer, so requests run under the anonymous
/// context: `tools/list` offers nothing, because `tools/call` needs a user and
/// a tenant, and only the public `resources/*` and `prompts/*` answer.
async fn run_stdio_only_mode(server: ProviderToolRouter) -> Result<()> {
    info!("Starting in stdio-only mode (HTTP/SSE transports disabled)");
    info!("Listening on stdin/stdout for MCP JSON-RPC messages");

    let mcp_server = build_mcp_server(server.resources());
    stdio::run(mcp_server).await.map_err(|e| {
        error!("Stdio transport error: {}", e);
        AppError::internal(format!("Stdio transport error: {e}"))
    })?;

    Ok(())
}

/// Run server in HTTP mode with all transports
async fn run_http_mode(server: ProviderToolRouter, config: &ServerConfig) -> Result<()> {
    info!(
        "Server starting on port {} (unified MCP and HTTP)",
        config.http_port
    );
    display_available_endpoints(config);
    info!("Ready to serve fitness data!");

    server.run(config.http_port).await.map_err(|e| {
        error!("Server error: {}", e);
        e
    })?;

    Ok(())
}
