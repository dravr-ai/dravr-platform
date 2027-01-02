// ABOUTME: Seed command dispatcher for pierre-cli
// ABOUTME: Routes `pierre-cli seed <domain>` subcommands to the appropriate seeder module

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use clap::Subcommand;
use pierre_auth::key_management::KeyManager;
use pierre_config::database::DatabaseUrl;
#[cfg(feature = "postgresql")]
use pierre_core::config::database::PostgresPoolConfig;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::redaction::redact_url;
use pierre_database::backends::factory::Database;
use pierre_database::RepositoryRegistry;
use pierre_llm::config::LlmChain;
use pierre_seeders::agents::{run as run_agents, SeedArgs as AgentsArgs};
use pierre_seeders::bootstrap::{run as run_bootstrap, SeedArgs as BootstrapArgs};
use pierre_seeders::coach_home::{run as run_coach_home, SeedArgs as CoachHomeArgs};
use pierre_seeders::coach_plan_thread::{
    run as run_coach_plan_thread, SeedArgs as CoachPlanThreadArgs,
};
use pierre_seeders::demo_data::{run as run_demo_data, SeedArgs as DemoDataArgs};
use pierre_seeders::directory_reviewer::{
    run as run_directory_reviewer, SeedArgs as DirectoryReviewerArgs,
};
use pierre_seeders::llm_usage::{run as run_llm_usage, SeedArgs as LlmUsageArgs};
use pierre_seeders::mobility::run as run_mobility;
use pierre_seeders::synthetic_activities::{
    run as run_synthetic_activities, SeedArgs as SyntheticActivitiesArgs,
};
use pierre_seeders::trainingpeaks_delegation::{
    run as run_trainingpeaks_delegation, SeedArgs as TrainingPeaksDelegationArgs,
};
use pierre_seeders::verdict_conversation::{
    run as run_verdict_conversation, SeedArgs as VerdictConversationArgs,
};
use pierre_services::barrage_live_store::{live_store, record_stores};
use pierre_services::live_activities::LiveActivityStore;
use tracing::info;

use crate::commands::key::keep_keyring_current;
use crate::commands::seed_target::refuse_dev_accounts_off_local;
use crate::helpers::jwks::initialize_jwks_manager;

#[non_exhaustive]
#[derive(Subcommand)]
pub(crate) enum SeedCommand {
    /// Create the admin, and the demo and test accounts when given a demo password (idempotent)
    Bootstrap(BootstrapArgs),

    /// Load agent definitions from markdown files, sync them to the database, and delete catalogue agents whose file is gone
    Agents(AgentsArgs),

    /// Populate a local database with realistic demo data for dashboard testing
    DemoData(DemoDataArgs),

    /// Populate the `llm_usage` table with realistic call data for analytics dashboards
    LlmUsage(LlmUsageArgs),

    /// Seed or refresh stretching exercises and yoga poses (idempotent)
    Mobility,

    /// Seed diverse synthetic activities for testing without OAuth providers
    SyntheticActivities(SyntheticActivitiesArgs),

    /// Seed a group whose coach proposed a TrainingPeaks link to a member, for the member-confirm flows
    TrainingpeaksDelegation(TrainingPeaksDelegationArgs),

    /// Seed a conversation whose reply carries a supported claim verdict with a DOI, for the verdict-sheet flows
    VerdictConversation(VerdictConversationArgs),

    /// Seed a coach's thread about one athlete whose plan card shows the coach's open draft, for the plan-thread flows
    CoachPlanThread(CoachPlanThreadArgs),

    /// Seed a coach holding 45 athletes in three groups, every Coach Home attention reason and season state among them (local database only)
    CoachHome(CoachHomeArgs),

    /// Seed the coach the connector-directory reviewers sign in with: one group, three members (password from `DIRECTORY_REVIEWER_PASSWORD`)
    DirectoryReviewer(DirectoryReviewerArgs),
}

/// Dispatch a `Seed` subcommand to its seeder module.
///
/// Every variant but the two that write an encrypted token
/// (`SyntheticActivities`, `TrainingpeaksDelegation`) shares a single
/// lightweight `Database::init_for_seeding` connection (zero encryption key —
/// those seeders only touch reference data), avoiding the full `KeyManager`
/// bootstrap that user/token commands require.
///
/// A seeder whose accounts sign in with passwords of this public repository
/// is refused before any database is opened, unless the database is a local
/// one ([`refuse_dev_accounts_off_local`]).
pub(crate) async fn dispatch(action: SeedCommand, database_url: &str) -> AppResult<()> {
    refuse_dev_accounts_off_local(&action, database_url)?;
    match action {
        // synthetic-activities seeds an encrypted dev-fixture oauth_token, so it
        // needs the real DEK from KeyManager — the zero seeding key would write
        // a token the server can't decrypt, leaving the user "disconnected".
        SeedCommand::SyntheticActivities(args) => {
            let repos = keyed_repositories(database_url, "synthetic-activities").await?;
            run_synthetic_activities(args, &repos).await
        }
        // The coach's stand-in TrainingPeaks session is an encrypted token too.
        // The group threads get the model every new conversation gets from
        // the configured LLM provider, unless one is named.
        SeedCommand::TrainingpeaksDelegation(mut args) => {
            args.model = args.model.or_else(|| LlmChain::from_env().head_model());
            let repos = keyed_repositories(database_url, "trainingpeaks-delegation").await?;
            run_trainingpeaks_delegation(args, &repos).await
        }
        // The conversation is created with the model every new conversation
        // gets from the configured LLM provider, unless one is named.
        SeedCommand::VerdictConversation(mut args) => {
            args.model = args.model.or_else(|| LlmChain::from_env().head_model());
            dispatch_with_database(SeedCommand::VerdictConversation(args), database_url).await
        }
        // The coach's group thread and their thread about the athlete get the
        // same model, the way the verdict conversation does.
        SeedCommand::CoachPlanThread(mut args) => {
            args.model = args.model.or_else(|| LlmChain::from_env().head_model());
            dispatch_with_database(SeedCommand::CoachPlanThread(args), database_url).await
        }
        // The athletes are dev-fixture Strava athletes, whose token is
        // encrypted; the agent replies' conversations get the configured model.
        // Their sessions are kept in the activity store the server reads, on
        // the same database, which warms the cache with them.
        SeedCommand::CoachHome(mut args) => {
            args.model = args.model.or_else(|| LlmChain::from_env().head_model());
            let database = keyed_database(database_url, "coach-home").await?;
            let repos = Arc::clone(database.repositories());
            let live = live_activity_store(&database, database_url, &repos).await?;
            run_coach_home(args, &repos, live.as_ref()).await
        }
        // The members' sessions are kept in the activity store the server
        // reads, on the same database, which warms the cache with them; the
        // signing keypair is loaded first, as for every keyed seeder.
        SeedCommand::DirectoryReviewer(args) => {
            let database = keyed_database(database_url, "directory-reviewer").await?;
            let repos = Arc::clone(database.repositories());
            let live = live_activity_store(&database, database_url, &repos).await?;
            run_directory_reviewer(args, &repos, live.as_ref()).await
        }
        db_action => dispatch_with_database(db_action, database_url).await,
    }
}

/// Repositories over the full two-tier key management (the real DEK), for a
/// seeder that writes an encrypted `oauth_token`: the token then decrypts in
/// the server exactly like a real provider connection.
///
/// The signing keypair is loaded or stored before anything is seeded, as a
/// booting server does: a server refuses to mint a keypair on a database
/// that already holds ciphertext (carnet#703), so a seeder that wrote the
/// first ciphertext without one would leave a database no server can boot.
async fn keyed_repositories(
    database_url: &str,
    seeder: &str,
) -> AppResult<Arc<RepositoryRegistry>> {
    let database = keyed_database(database_url, seeder).await?;
    Ok(Arc::clone(database.repositories()))
}

/// The database [`keyed_repositories`] opens, for a seeder that also needs
/// its pool: the activity store's records live on it.
async fn keyed_database(database_url: &str, seeder: &str) -> AppResult<Database> {
    info!(
        "Connecting to database for {seeder} seeding (full key init): {}",
        redact_url(database_url)
    );
    let (mut key_manager, database_encryption_key) = KeyManager::bootstrap()?;
    let database = Database::new(
        database_url,
        database_encryption_key.to_vec(),
        #[cfg(feature = "postgresql")]
        &PostgresPoolConfig::default(),
    )
    .await?;
    key_manager.complete_initialization(&database).await?;
    keep_keyring_current(&key_manager, &database);
    initialize_jwks_manager(database.repositories()).await?;
    Ok(database)
}

/// The activity store a booting server opens on `database`
/// (`pierre_services::barrage_live_store`): the same record store, so what a
/// seeder keeps there the server serves, retains and purges as its own.
async fn live_activity_store(
    database: &Database,
    database_url: &str,
    repos: &Arc<RepositoryRegistry>,
) -> AppResult<Arc<dyn LiveActivityStore>> {
    let url = DatabaseUrl::parse_url(database_url)?;
    let records = record_stores(database, &url)
        .await
        .map_err(|reason| AppError::internal(format!("activity record store: {reason}")))?
        .records;
    // Seeded sessions keep no original, so the seeder's store needs no blobs.
    Ok(live_store(records, None, repos))
}

async fn dispatch_with_database(action: SeedCommand, database_url: &str) -> AppResult<()> {
    info!(
        "Connecting to database for seeding: {}",
        redact_url(database_url)
    );
    let db = Database::init_for_seeding(database_url).await?;
    let repos = db.repositories();

    match action {
        SeedCommand::Bootstrap(args) => run_bootstrap(args, repos).await,
        SeedCommand::Agents(args) => run_agents(args, repos).await,
        SeedCommand::DemoData(args) => run_demo_data(args, repos).await,
        SeedCommand::LlmUsage(args) => run_llm_usage(args, repos).await,
        SeedCommand::Mobility => run_mobility(repos).await,
        SeedCommand::VerdictConversation(args) => run_verdict_conversation(args, repos).await,
        SeedCommand::CoachPlanThread(args) => run_coach_plan_thread(args, repos).await,
        SeedCommand::SyntheticActivities(_)
        | SeedCommand::TrainingpeaksDelegation(_)
        | SeedCommand::CoachHome(_)
        | SeedCommand::DirectoryReviewer(_) => {
            unreachable!("token-writing seeders are handled by dispatch() with full key init")
        }
    }
}
