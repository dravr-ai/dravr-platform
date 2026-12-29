// ABOUTME: Team membership is an explicit choice: usage never joins the team, and a copy exists only when an athlete edits
// ABOUTME: Repository-level proofs of fork_agent, the membership writers and the owner-only edit, on whichever lane DATABASE_URL names
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1096 / carnet#1098. "On the team" is an `agent_assignments` row
//! with `is_member`; usage only counts. A catalogue agent is never copied by
//! an install — a copy (a fork) is made when an athlete edits an agent they
//! cannot change, and it takes their membership, counters and selection
//! with it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers::agent_fixtures::publish_catalogue_agent;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::ErrorCode;
use pierre_core::field_update::FieldUpdate;
use pierre_core::models::agents::{
    Agent, AgentAssignment, AgentCategory, AgentHandle, AgentVisibility, CreateAgentRequest,
    ListAgentsFilter, UpdateAgentRequest,
};
use pierre_core::models::groups::{GroupDigestMode, GroupRespondMode, UpdateGroupRequest};
use pierre_core::models::{CoachingGroup, TenantId};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::seed_models::SeedAgentTranslation;
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_concurrent_test_db;
use tokio::time;
use uuid::Uuid;

/// Every runtime column an edit could leave unset, planted on the origin by
/// SQL so the fork has something to carry. Literals only: both lanes read them.
const PLANT_RUNTIME_COLUMNS: &str = "UPDATE agents SET \
     purpose = 'Pace the tempo runs.', when_to_use = 'Before a tempo session.', \
     instructions = 'You pace tempo runs.', example_inputs = 'How fast?', \
     example_outputs = 'Hold 4:10/km.', success_criteria = 'Even splits.', \
     startup_query = 'Show my last tempo run', \
     data_requirements = '{\"athlete_profile\":true}', \
     prerequisites = '{\"providers\":[\"strava\"],\"min_activities\":3}', \
     visuals = 'pace_chart,zones', max_tool_iterations = 7, temperature = 0.25, \
     sample_prompts = '[\"Plan my tempo\"]' \
     WHERE id = $1";

/// A French overlay on the origin, which the fork must carry.
const PLANT_TRANSLATION: &str = "INSERT INTO agent_translations \
     (agent_id, locale, title, description, purpose, instructions, tags, sample_prompts, created_at, updated_at) \
     VALUES ($1, 'fr', 'Coach Tempo', 'Allure seuil', 'Rythmer le seuil.', 'Tu rythmes.', '[]', '[]', \
     '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00')";

const VISUALS_OF: &str = "SELECT visuals FROM agents WHERE id = $1";

async fn exec(database: &Database, sql: &'static str, agent_id: &str) {
    match database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(sql)
                .bind(agent_id)
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(sql)
                .bind(agent_id)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
}

/// Run a statement that names no agent.
async fn run(database: &Database, sql: &'static str) {
    match database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::raw_sql(sql).execute(db.pool()).await.unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::raw_sql(sql).execute(db.pool()).await.unwrap();
        }
    }
}

async fn visuals_of(database: &Database, agent_id: &str) -> Option<String> {
    match database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query_scalar(VISUALS_OF)
            .bind(agent_id)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(VISUALS_OF)
            .bind(agent_id)
            .fetch_one(db.pool())
            .await
            .unwrap(),
    }
}

/// A fresh database and a user owning a tenant of their own.
async fn user(database: &Database, label: &str) -> (Uuid, TenantId) {
    let (user_id, _user, tenant_id) = common::create_test_user_with_plan(
        database,
        &format!("{label}-{}@team.test", Uuid::new_v4()),
        "starter",
    )
    .await
    .unwrap();
    (user_id, tenant_id)
}

fn own_agent_request(title: &str) -> CreateAgentRequest {
    serde_json::from_value(serde_json::json!({
        "title": title,
        "system_prompt": format!("You are {title}."),
        "category": "training",
        "tags": ["own"],
    }))
    .unwrap()
}

async fn setup() -> (Arc<Database>, Arc<RepositoryRegistry>) {
    let database = common::create_test_database().await.unwrap();
    let repos = Arc::clone(database.repositories());
    (database, repos)
}

fn member_ids(assignments: &[AgentAssignment]) -> Vec<String> {
    assignments.iter().map(|a| a.user_id.clone()).collect()
}

// ============================================================================
// Usage is not membership
// ============================================================================

/// Opening a chat with a catalogue agent counts the use and nothing else: the
/// agent is in no team listing, `@handle` does not resolve it, and the Store
/// does not call it installed. Favouriting it, or activating it, is a choice
/// and does put it on the team; un-favouriting leaves the membership alone.
#[tokio::test]
async fn usage_never_joins_the_team_and_an_explicit_choice_does() {
    let (database, repos) = setup().await;
    let (author, author_tenant) = user(&database, "author").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let origin = publish_catalogue_agent(
        &repos,
        author,
        author_tenant,
        "Tempo Coach",
        "You are the tempo coach.",
    )
    .await;
    let id = origin.to_string();
    let handle = AgentHandle::parse("tempo-coach").unwrap();

    for _ in 0..2 {
        assert!(repos
            .agents
            .record_usage(&id, athlete, tenant)
            .await
            .unwrap());
    }
    assert!(repos
        .agents
        .list(athlete, tenant, &ListAgentsFilter::default())
        .await
        .unwrap()
        .iter()
        .all(|item| item.agent.id != origin));
    assert!(repos
        .agents
        .find_installed_by_handle(&handle, athlete, tenant)
        .await
        .unwrap()
        .is_none());
    assert!(repos
        .store_listings
        .get_installed_agents(athlete, tenant)
        .await
        .unwrap()
        .is_empty());
    assert!(repos.agents.list_assignments(&id).await.unwrap().is_empty());
    let state = repos
        .agents
        .get_user_preferences(&id, athlete)
        .await
        .unwrap();
    assert!(!state.is_member, "usage alone is not a membership");
    let (favorite, uses, last_used) = (state.is_favorite, state.use_count, state.last_used_at);
    assert!(!favorite);
    assert_eq!(uses, 2, "the uses are counted on the usage row");
    assert!(last_used.is_some());

    // Favouriting is a choice: the usage row becomes the membership.
    assert_eq!(
        repos
            .agents
            .toggle_favorite(&id, athlete, tenant)
            .await
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        member_ids(&repos.agents.list_assignments(&id).await.unwrap()),
        vec![athlete.to_string()]
    );
    let resolved = repos
        .agents
        .find_installed_by_handle(&handle, athlete, tenant)
        .await
        .unwrap()
        .expect("a favourite is on the team");
    assert_eq!(resolved.id, origin);
    let uses = repos
        .agents
        .get_user_preferences(&id, athlete)
        .await
        .unwrap()
        .use_count;
    assert_eq!(uses, 2, "joining keeps the counters");

    // Un-favouriting leaves them on the team.
    assert_eq!(
        repos
            .agents
            .toggle_favorite(&id, athlete, tenant)
            .await
            .unwrap(),
        Some(false)
    );
    assert_eq!(repos.agents.list_assignments(&id).await.unwrap().len(), 1);

    // Activating another catalogue agent is a choice as well.
    let other = publish_catalogue_agent(
        &repos,
        author,
        author_tenant,
        "Hill Coach",
        "You are the hill coach.",
    )
    .await;
    assert!(repos
        .agents
        .activate_agent(&other.to_string(), athlete, tenant)
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        member_ids(
            &repos
                .agents
                .list_assignments(&other.to_string())
                .await
                .unwrap()
        ),
        vec![athlete.to_string()]
    );
}

/// An admin assignment promotes a usage row rather than adding a second one,
/// and taking the agent off the user's team keeps the counters.
#[tokio::test]
async fn an_assignment_promotes_the_usage_row_and_unassigning_keeps_its_counters() {
    let (database, repos) = setup().await;
    let (admin, admin_tenant) = user(&database, "admin").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let origin = publish_catalogue_agent(
        &repos,
        admin,
        admin_tenant,
        "Recovery Coach",
        "You recover.",
    )
    .await;
    let id = origin.to_string();

    for _ in 0..3 {
        assert!(repos
            .agents
            .record_usage(&id, athlete, tenant)
            .await
            .unwrap());
    }
    assert!(
        repos
            .agents
            .assign_agent(&id, athlete, admin)
            .await
            .unwrap(),
        "the usage row becomes a membership"
    );
    assert!(
        !repos
            .agents
            .assign_agent(&id, athlete, admin)
            .await
            .unwrap(),
        "already a member"
    );
    let members = repos.agents.list_assignments(&id).await.unwrap();
    assert_eq!(member_ids(&members), vec![athlete.to_string()]);
    assert_eq!(members[0].assigned_by.as_deref(), Some(&*admin.to_string()));

    assert!(repos.agents.unassign_agent(&id, athlete).await.unwrap());
    assert!(
        !repos.agents.unassign_agent(&id, athlete).await.unwrap(),
        "no membership left to end"
    );
    assert!(repos.agents.list_assignments(&id).await.unwrap().is_empty());
    let state = repos
        .agents
        .get_user_preferences(&id, athlete)
        .await
        .unwrap();
    let (uses, last_used) = (state.use_count, state.last_used_at);
    assert_eq!(uses, 3, "leaving the team keeps the usage counters");
    assert!(last_used.is_some());
}

/// A Store install of a catalogue agent writes no agents row, and a used
/// agent becomes a membership with its counters kept.
#[tokio::test]
async fn installing_a_catalogue_agent_writes_no_agent_row_and_promotes_its_usage() {
    let (database, repos) = setup().await;
    let (author, author_tenant) = user(&database, "author").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let origin =
        publish_catalogue_agent(&repos, author, author_tenant, "Fuel Coach", "You fuel.").await;
    let id = origin.to_string();
    assert!(repos
        .agents
        .record_usage(&id, athlete, tenant)
        .await
        .unwrap());
    let owned = repos.agents.count(athlete, tenant).await.unwrap();

    let installed = repos
        .store_listings
        .install_from_store(&id, athlete, tenant)
        .await
        .unwrap();
    assert_eq!(installed.id, origin);
    assert_eq!(repos.agents.count(athlete, tenant).await.unwrap(), owned);
    let uses = repos
        .agents
        .get_user_preferences(&id, athlete)
        .await
        .unwrap()
        .use_count;
    assert_eq!(uses, 1, "the usage row became the membership");
    assert_eq!(
        repos
            .store_listings
            .get_listing(&id)
            .await
            .unwrap()
            .unwrap()
            .install_count,
        1
    );

    let again = repos
        .store_listings
        .install_from_store(&id, athlete, tenant)
        .await
        .expect_err("a member is already installed");
    assert_eq!(again.code, ErrorCode::InvalidInput);
    assert_eq!(
        repos
            .store_listings
            .get_listing(&id)
            .await
            .unwrap()
            .unwrap()
            .install_count,
        1,
        "a refused install is not counted"
    );
}

// ============================================================================
// Fork on edit
// ============================================================================

/// The fork runs exactly as the origin did: every content and runtime column
/// and the translation overlays come along, the copy is private, not system,
/// `custom`, and carries the origin's handle. The athlete's row — membership,
/// counters, favourite — and their selection move onto it.
#[tokio::test]
async fn a_fork_copies_every_runtime_column_and_takes_the_membership_and_selection() {
    let (database, repos) = setup().await;
    let (author, author_tenant) = user(&database, "author").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let origin_uuid = publish_catalogue_agent(
        &repos,
        author,
        author_tenant,
        "Tempo Coach",
        "You are the tempo coach.",
    )
    .await;
    let origin_id = origin_uuid.to_string();
    exec(&database, PLANT_RUNTIME_COLUMNS, &origin_id).await;
    exec(&database, PLANT_TRANSLATION, &origin_id).await;
    let origin = repos
        .agents
        .get_by_id(&origin_id, athlete, tenant)
        .await
        .unwrap()
        .expect("a catalogue agent is visible to every athlete");
    assert!(origin.is_system);
    assert_eq!(origin.max_tool_iterations, Some(7), "the plant landed");

    repos
        .store_listings
        .install_from_store(&origin_id, athlete, tenant)
        .await
        .unwrap();
    for _ in 0..2 {
        repos
            .agents
            .record_usage(&origin_id, athlete, tenant)
            .await
            .unwrap();
    }
    repos
        .agents
        .toggle_favorite(&origin_id, athlete, tenant)
        .await
        .unwrap();
    repos
        .agents
        .activate_agent(&origin_id, athlete, tenant)
        .await
        .unwrap();

    let copy = repos
        .agents
        .fork_agent(&origin_id, athlete, tenant)
        .await
        .unwrap();
    let copy_id = copy.id.to_string();

    assert_ne!(copy.id, origin.id);
    assert_eq!(copy.forked_from, Some(origin.id));
    assert_eq!(copy.user_id, athlete);
    assert_eq!(copy.tenant_id, tenant.to_string());
    assert!(!copy.is_system);
    assert_eq!(copy.visibility, AgentVisibility::Private);
    assert_eq!(copy.source, "custom", "the athlete owns the text now");
    assert_eq!(copy.handle, origin.handle);
    assert_eq!(copy.handle.as_deref(), Some("tempo-coach"));

    assert_eq!(copy.title, origin.title);
    assert_eq!(copy.description, origin.description);
    assert_eq!(copy.system_prompt, origin.system_prompt);
    assert_eq!(copy.category, origin.category);
    assert_eq!(copy.tags, origin.tags);
    assert_eq!(copy.sample_prompts, origin.sample_prompts);
    assert_eq!(copy.token_count, origin.token_count);
    assert_eq!(copy.purpose, origin.purpose);
    assert_eq!(copy.when_to_use, origin.when_to_use);
    assert_eq!(copy.instructions, origin.instructions);
    assert_eq!(copy.example_inputs, origin.example_inputs);
    assert_eq!(copy.example_outputs, origin.example_outputs);
    assert_eq!(copy.success_criteria, origin.success_criteria);
    assert_eq!(copy.startup_query, origin.startup_query);
    assert_eq!(
        serde_json::to_value(&copy.data_requirements).unwrap(),
        serde_json::to_value(&origin.data_requirements).unwrap()
    );
    assert!(origin.data_requirements.is_some());
    assert_eq!(
        serde_json::to_value(&copy.prerequisites).unwrap(),
        serde_json::to_value(&origin.prerequisites).unwrap()
    );
    assert_eq!(copy.max_tool_iterations, origin.max_tool_iterations);
    assert_eq!(copy.temperature, origin.temperature);
    assert!(origin.temperature.is_some());
    assert_eq!(
        visuals_of(&database, &copy_id).await.as_deref(),
        Some("pace_chart,zones")
    );

    let mut translated = vec![copy.clone()];
    repos
        .agents
        .translate_agents(&mut translated, "fr")
        .await
        .unwrap();
    assert_eq!(
        translated[0].title, "Coach Tempo",
        "the overlays came along"
    );

    // The membership, counters and favourite moved; the origin holds no row.
    assert!(repos
        .agents
        .list_assignments(&origin_id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        member_ids(&repos.agents.list_assignments(&copy_id).await.unwrap()),
        vec![athlete.to_string()]
    );
    let team = repos
        .agents
        .list(athlete, tenant, &ListAgentsFilter::default())
        .await
        .unwrap();
    let item = team
        .iter()
        .find(|item| item.agent.id == copy.id)
        .expect("the copy is on the team");
    assert!(item.is_assigned);
    assert!(item.is_favorite);
    assert!(item.is_active, "the selection followed the fork");
    assert_eq!(item.use_count, 2);
    assert!(team.iter().all(|item| item.agent.id != origin.id));
    assert_eq!(
        repos
            .tenants
            .get_selected_agent(tenant, athlete)
            .await
            .unwrap()
            .as_deref(),
        Some(copy_id.as_str())
    );
    let installed: Vec<Uuid> = repos
        .store_listings
        .get_installed_agents(athlete, tenant)
        .await
        .unwrap()
        .iter()
        .map(|a| a.id)
        .collect();
    assert_eq!(installed, vec![copy.id], "the copy replaced the membership");
    assert_eq!(
        repos
            .store_listings
            .get_listing(&origin_id)
            .await
            .unwrap()
            .unwrap()
            .install_count,
        1,
        "a member's fork moves their install, it adds none"
    );
}

/// `agent`'s words as a reader in `locale` meets them: title, description,
/// purpose, instructions, tags, sample prompts.
async fn words_in(repos: &RepositoryRegistry, agent: &Agent, locale: &str) -> [String; 6] {
    let mut read = [agent.clone()];
    repos
        .agents
        .translate_agents(&mut read, locale)
        .await
        .unwrap();
    let [agent] = read;
    [
        agent.title,
        agent.description.unwrap_or_default(),
        agent.purpose.unwrap_or_default(),
        agent.instructions.unwrap_or_default(),
        agent.tags.join(","),
        agent.sample_prompts.join(","),
    ]
}

/// Give `agent_id` an overlay in `locale` whose six fields each say so.
async fn overlay(repos: &RepositoryRegistry, agent_id: Uuid, locale: &str) {
    let word = |field: &str| format!("{field} {locale}");
    repos
        .seeder
        .seed_upsert_agent_translation(&SeedAgentTranslation {
            agent_id: agent_id.to_string(),
            locale: locale.to_owned(),
            title: Some(word("title")),
            description: Some(word("description")),
            purpose: Some(word("purpose")),
            instructions: Some(word("instructions")),
            source_sha: None,
            tags: Some(vec![word("tag")]),
            sample_prompts: Some(vec![word("prompt")]),
        })
        .await
        .unwrap();
}

/// A copy carries its origin's translations. What its owner then writes is read
/// in every language, and what they left alone keeps its translation.
#[tokio::test]
async fn an_owners_edit_of_a_copy_is_read_in_every_language() {
    let (database, repos) = setup().await;
    let (author, author_tenant) = user(&database, "author").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let origin =
        publish_catalogue_agent(&repos, author, author_tenant, "Hill Coach", "You climb.").await;
    for locale in ["fr", "es"] {
        overlay(&repos, origin, locale).await;
    }
    let copy = repos
        .agents
        .fork_agent(&origin.to_string(), athlete, tenant)
        .await
        .unwrap();
    let copy_id = copy.id.to_string();
    let edit = |request: serde_json::Value| {
        let request: UpdateAgentRequest = serde_json::from_value(request).unwrap();
        let (agents, id) = (Arc::clone(&repos.agents), copy_id.clone());
        async move {
            agents
                .update(&id, athlete, tenant, &request, None)
                .await
                .unwrap()
                .expect("the owner edits their copy")
        }
    };

    let renamed = edit(serde_json::json!({ "title": "Mes côtes" })).await;
    for locale in ["fr", "es"] {
        assert_eq!(
            words_in(&repos, &renamed, locale).await,
            [
                "Mes côtes".to_owned(),
                format!("description {locale}"),
                format!("purpose {locale}"),
                format!("instructions {locale}"),
                format!("tag {locale}"),
                format!("prompt {locale}"),
            ],
            "bug: a rename is read in {locale} as the name it replaced, or took other words along"
        );
    }

    let rewritten = edit(serde_json::json!({
        "description": "my description",
        "purpose": "my purpose",
        "instructions": "my instructions",
        "tags": ["mine"],
        "sample_prompts": ["my prompt"],
    }))
    .await;
    for locale in ["fr", "es"] {
        assert_eq!(
            words_in(&repos, &rewritten, locale).await,
            [
                "Mes côtes",
                "my description",
                "my purpose",
                "my instructions",
                "mine",
                "my prompt"
            ],
            "bug: a field the owner rewrote is not read in {locale} as they wrote it"
        );
    }

    // A revert restores the first version's words and its prompt, which the
    // instructions follow; the purpose stays as it stands.
    let reverted = repos
        .agents
        .revert_to_version(&copy_id, 1, athlete, tenant)
        .await
        .unwrap();
    assert_eq!(
        words_in(&repos, &reverted, "fr").await,
        words_in(&repos, &reverted, "en").await,
        "bug: a revert left the undone words in French"
    );
    assert_eq!(reverted.title, "Hill Coach");

    let catalogue = repos
        .agents
        .get_by_id(&origin.to_string(), author, author_tenant)
        .await
        .unwrap()
        .expect("the origin is still there");
    assert_eq!(
        words_in(&repos, &catalogue, "fr").await[0],
        "title fr",
        "bug: editing a copy rewrote the catalogue agent's translation"
    );
}

/// The prompt an owner writes is the one their copy answers on, though the copy
/// carries its origin's instructions, and the two texts never part.
#[tokio::test]
async fn an_owners_prompt_replaces_the_instructions_their_copy_carried() {
    let (database, repos) = setup().await;
    let (author, author_tenant) = user(&database, "author").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let origin =
        publish_catalogue_agent(&repos, author, author_tenant, "Hill Coach", "You climb.").await;
    let origin_id = origin.to_string();
    let request =
        |body: serde_json::Value| -> UpdateAgentRequest { serde_json::from_value(body).unwrap() };
    let texts = |agent: &Agent| {
        (
            agent.system_prompt.clone(),
            agent.instructions.clone().unwrap_or_default(),
        )
    };
    let both = |text: &str| (text.to_owned(), text.to_owned());

    let sectioned = repos
        .agents
        .update(
            &origin_id,
            author,
            author_tenant,
            &request(serde_json::json!({ "instructions": "You climb." })),
            None,
        )
        .await
        .unwrap()
        .expect("the author owns the row");
    assert_eq!(texts(&sectioned), both("You climb."));
    overlay(&repos, origin, "fr").await;
    let copy_id = repos
        .agents
        .fork_agent(&origin_id, athlete, tenant)
        .await
        .unwrap()
        .id
        .to_string();

    for (prompt, body) in [
        // What the `update_agent` tool sends.
        (
            "You descend.",
            serde_json::json!({ "system_prompt": "You descend." }),
        ),
        // What a form that echoes the stored sections sends.
        (
            "You rest.",
            serde_json::json!({ "system_prompt": "You rest.", "instructions": "You descend." }),
        ),
    ] {
        let edited = repos
            .agents
            .update(&copy_id, athlete, tenant, &request(body), None)
            .await
            .unwrap()
            .expect("the owner edits their copy");
        assert_eq!(
            texts(&edited),
            both(prompt),
            "bug: the owner's prompt was dropped"
        );
        assert_eq!(
            words_in(&repos, &edited, "fr").await[3],
            prompt,
            "bug: French still reads the instructions the prompt replaced"
        );
    }

    let reverted = repos
        .agents
        .revert_to_version(&copy_id, 1, athlete, tenant)
        .await
        .unwrap();
    assert_eq!(texts(&reverted), both("You climb."));
    assert_eq!(words_in(&repos, &reverted, "fr").await[3], "You climb.");
    let renamed = repos
        .agents
        .update(
            &copy_id,
            athlete,
            tenant,
            &request(serde_json::json!({ "title": "Mes côtes" })),
            None,
        )
        .await
        .unwrap()
        .expect("the owner edits their copy");
    assert_eq!(
        texts(&renamed),
        both("You climb."),
        "bug: a rename undid the revert"
    );

    let administered = repos
        .agents
        .update_system_agent(
            &origin_id,
            author_tenant,
            &request(serde_json::json!({ "system_prompt": "You climb well." })),
        )
        .await
        .unwrap()
        .expect("the catalogue agent is the tenant's");
    assert_eq!(texts(&administered), both("You climb well."));
    let blanked = repos
        .agents
        .update_system_agent(
            &origin_id,
            author_tenant,
            &request(serde_json::json!({ "system_prompt": "" })),
        )
        .await
        .unwrap()
        .expect("the catalogue agent is the tenant's");
    assert_eq!(texts(&blanked), both("You climb well."));
}

/// A catalogue agent's translations come from its files: an edit of its own
/// row leaves them alone.
#[tokio::test]
async fn an_edit_of_a_catalogue_agent_keeps_its_translations() {
    let (database, repos) = setup().await;
    let (author, tenant) = user(&database, "author").await;
    let origin = publish_catalogue_agent(&repos, author, tenant, "Hill Coach", "You climb.").await;
    overlay(&repos, origin, "fr").await;

    let rename: UpdateAgentRequest =
        serde_json::from_value(serde_json::json!({ "title": "Climbing Coach" })).unwrap();
    let renamed = repos
        .agents
        .update(&origin.to_string(), author, tenant, &rename, None)
        .await
        .unwrap()
        .expect("the author owns the row");
    assert_eq!(renamed.title, "Climbing Coach");
    assert_eq!(words_in(&repos, &renamed, "fr").await[0], "title fr");
}

/// An overlay that leaves a field null leaves the agent's own word visible.
#[tokio::test]
async fn a_null_overlay_field_reads_the_agents_own_word() {
    let (database, repos) = setup().await;
    let (author, tenant) = user(&database, "author").await;
    let origin = publish_catalogue_agent(&repos, author, tenant, "Hill Coach", "You climb.").await;
    repos
        .seeder
        .seed_upsert_agent_translation(&SeedAgentTranslation {
            agent_id: origin.to_string(),
            locale: "fr".to_owned(),
            title: None,
            description: None,
            purpose: Some("Grimper".to_owned()),
            instructions: None,
            source_sha: None,
            tags: None,
            sample_prompts: None,
        })
        .await
        .unwrap();
    let agent = repos
        .agents
        .get_by_id(&origin.to_string(), author, tenant)
        .await
        .unwrap()
        .expect("the author reads it");
    let words = words_in(&repos, &agent, "fr").await;
    assert_eq!(
        words[..3],
        ["Hill Coach", "Description for Hill Coach", "Grimper"],
        "bug: a null overlay blanked the agent's own words"
    );
}

/// Forking twice returns the same copy; forking one's own agent returns it.
#[tokio::test]
async fn a_fork_is_made_once_and_an_own_agent_is_already_editable() {
    let (database, repos) = setup().await;
    let (author, author_tenant) = user(&database, "author").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let origin =
        publish_catalogue_agent(&repos, author, author_tenant, "Hill Coach", "You climb.").await;
    let origin_id = origin.to_string();

    let first = repos
        .agents
        .fork_agent(&origin_id, athlete, tenant)
        .await
        .unwrap();
    let second = repos
        .agents
        .fork_agent(&origin_id, athlete, tenant)
        .await
        .unwrap();
    assert_eq!(first.id, second.id, "one copy per origin and tenant");
    assert_eq!(repos.agents.count(athlete, tenant).await.unwrap(), 1);
    assert_eq!(
        member_ids(
            &repos
                .agents
                .list_assignments(&first.id.to_string())
                .await
                .unwrap()
        ),
        vec![athlete.to_string()],
        "an athlete who held no row gets a membership on the copy"
    );

    let of_copy = repos
        .agents
        .fork_agent(&first.id.to_string(), athlete, tenant)
        .await
        .unwrap();
    assert_eq!(of_copy.id, first.id, "a copy is already theirs to edit");

    let own = repos
        .agents
        .create(athlete, tenant, &own_agent_request("My Coach"))
        .await
        .unwrap();
    let forked_own = repos
        .agents
        .fork_agent(&own.id.to_string(), athlete, tenant)
        .await
        .unwrap();
    assert_eq!(forked_own.id, own.id);
    assert_eq!(forked_own.forked_from, None);
}

/// An agent the user cannot see is not forked, and neither is one they can
/// see but that their tenant cannot run.
#[tokio::test]
async fn a_fork_of_an_agent_the_user_cannot_reach_is_not_found() {
    let (database, repos) = setup().await;
    let (owner, owner_tenant) = user(&database, "owner").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let private = repos
        .agents
        .create(owner, owner_tenant, &own_agent_request("Private Coach"))
        .await
        .unwrap();
    let private_id = private.id.to_string();

    let err = repos
        .agents
        .fork_agent(&private_id, athlete, tenant)
        .await
        .expect_err("another user's private agent is invisible");
    assert_eq!(err.code, ErrorCode::ResourceNotFound);

    // Assigned to the athlete, so visible — but it belongs to another tenant.
    repos
        .agents
        .assign_agent(&private_id, athlete, owner)
        .await
        .unwrap();
    let err = repos
        .agents
        .fork_agent(&private_id, athlete, tenant)
        .await
        .expect_err("not reachable from the athlete's tenant");
    assert_eq!(err.code, ErrorCode::ResourceNotFound);
    assert_eq!(repos.agents.count(athlete, tenant).await.unwrap(), 0);
}

/// A tenant-mate's private agent is out of reach: using, favouriting or
/// activating it answers as an unknown id does and writes no row, so nothing
/// reads it afterwards (carnet#1926). Its owner, a member an admin assigned
/// and anyone on a system agent still pass all three.
#[tokio::test]
async fn a_tenant_mates_private_agent_is_out_of_reach() {
    let (database, repos) = setup().await;
    let (owner, tenant) = user(&database, "owner").await;
    let (mate, _) = user(&database, "mate").await;
    let (assigned, _) = user(&database, "assigned").await;
    for colleague in [mate, assigned] {
        repos
            .users
            .update_tenant_id(colleague, tenant)
            .await
            .unwrap();
    }
    let private = repos
        .agents
        .create(owner, tenant, &own_agent_request("Private Coach"))
        .await
        .unwrap()
        .id
        .to_string();

    assert!(!repos
        .agents
        .record_usage(&private, mate, tenant)
        .await
        .unwrap());
    assert_eq!(
        repos
            .agents
            .toggle_favorite(&private, mate, tenant)
            .await
            .unwrap(),
        None
    );
    assert!(repos
        .agents
        .activate_agent(&private, mate, tenant)
        .await
        .unwrap()
        .is_none());
    let state = repos
        .agents
        .get_user_preferences(&private, mate)
        .await
        .unwrap();
    assert!(
        !state.is_member && !state.is_favorite,
        "bug: a row was written"
    );
    assert_eq!(state.use_count, 0, "bug: a use was counted");
    assert!(repos
        .agents
        .get_by_id(&private, mate, tenant)
        .await
        .unwrap()
        .is_none());
    assert!(repos
        .agents
        .get_active_agent(mate, tenant)
        .await
        .unwrap()
        .is_none());

    let (seeder, seed_tenant) = user(&database, "seeder").await;
    let system =
        publish_catalogue_agent(&repos, seeder, seed_tenant, "Everyone", "You coach.").await;
    let system = system.to_string();
    repos
        .agents
        .assign_agent(&private, assigned, owner)
        .await
        .unwrap();
    for (caller, agent) in [(owner, &private), (assigned, &private), (mate, &system)] {
        assert!(repos
            .agents
            .record_usage(agent, caller, tenant)
            .await
            .unwrap());
        assert_eq!(
            repos
                .agents
                .toggle_favorite(agent, caller, tenant)
                .await
                .unwrap(),
            Some(true)
        );
        assert!(repos
            .agents
            .activate_agent(agent, caller, tenant)
            .await
            .unwrap()
            .is_some());
    }
}

/// A row that is no membership reads nothing: the agent an admin took off a
/// user's team is gone from their reads, the one they had selected included,
/// while a system agent stays readable whatever the row says (carnet#1926).
#[tokio::test]
async fn a_row_that_is_not_a_membership_never_reads_an_agent() {
    let (database, repos) = setup().await;
    let (owner, tenant) = user(&database, "owner").await;
    let (mate, _) = user(&database, "mate").await;
    repos.users.update_tenant_id(mate, tenant).await.unwrap();
    let private = repos
        .agents
        .create(owner, tenant, &own_agent_request("Private Coach"))
        .await
        .unwrap()
        .id
        .to_string();
    repos
        .agents
        .assign_agent(&private, mate, owner)
        .await
        .unwrap();
    assert!(repos
        .agents
        .activate_agent(&private, mate, tenant)
        .await
        .unwrap()
        .is_some());
    assert!(repos
        .agents
        .get_by_id(&private, mate, tenant)
        .await
        .unwrap()
        .is_some());

    assert!(repos.agents.unassign_agent(&private, mate).await.unwrap());
    assert!(
        repos
            .agents
            .get_by_id(&private, mate, tenant)
            .await
            .unwrap()
            .is_none(),
        "bug: a usage row reads a private agent"
    );
    assert!(
        repos
            .agents
            .get_active_agent(mate, tenant)
            .await
            .unwrap()
            .is_none(),
        "bug: a stale selection reads a private agent"
    );

    let system = publish_catalogue_agent(&repos, owner, tenant, "Everyone", "You coach.").await;
    let system = system.to_string();
    repos
        .agents
        .assign_agent(&system, mate, owner)
        .await
        .unwrap();
    assert!(repos.agents.unassign_agent(&system, mate).await.unwrap());
    assert!(repos
        .agents
        .get_by_id(&system, mate, tenant)
        .await
        .unwrap()
        .is_some());
}

/// An owner's private agent and a tenant-mate it was assigned to, who selected
/// it and talks to it in a thread of their own and in a group's room.
struct Shared {
    owner: Uuid,
    mate: Uuid,
    tenant: TenantId,
    agent: String,
    group: String,
    thread: String,
    room: String,
}

/// A live group `owner` runs on `agent`, not stored yet.
fn crew(owner: Uuid, tenant: TenantId, agent: &str) -> CoachingGroup {
    let now = Timestamp::now();
    CoachingGroup {
        id: Uuid::new_v4(),
        tenant_id: tenant.to_string(),
        name: "Team crew".to_owned(),
        description: None,
        agent_id: agent.to_owned(),
        owner_id: owner,
        coach_user_id: None,
        peer_data_sharing: false,
        respond_mode: GroupRespondMode::default(),
        digest_mode: GroupDigestMode::Off,
        max_members: 10,
        is_active: true,
        channel_type: None,
        channel_chat_id: None,
        chat_connection: None,
        created_at: now,
        updated_at: now,
    }
}

/// A group update naming `agent`, with a new name.
fn run_agent(agent: &str) -> UpdateGroupRequest {
    serde_json::from_value(serde_json::json!({ "agent_id": agent, "name": "Renamed" })).unwrap()
}

async fn shared_agent(database: &Database, repos: &RepositoryRegistry) -> Shared {
    let (owner, tenant) = user(database, "owner").await;
    let (mate, _) = user(database, "mate").await;
    repos.users.update_tenant_id(mate, tenant).await.unwrap();
    let agent = repos
        .agents
        .create(owner, tenant, &own_agent_request("Private Coach"))
        .await
        .unwrap()
        .id
        .to_string();
    assert!(repos
        .agents
        .assign_agent(&agent, mate, owner)
        .await
        .unwrap());
    assert!(repos
        .agents
        .activate_agent(&agent, mate, tenant)
        .await
        .unwrap()
        .is_some());
    let group = repos
        .groups
        .create_group(tenant, &crew(owner, tenant, &agent))
        .await
        .unwrap()
        .id
        .to_string();
    let mut threads = Vec::new();
    for in_room in [None, Some(group.as_str())] {
        threads.push(
            repos
                .chat
                .create_conversation(
                    &mate.to_string(),
                    tenant,
                    "Thread",
                    "test-model",
                    Some(&agent),
                    in_room,
                )
                .await
                .unwrap()
                .id,
        );
    }
    let room = threads.pop().unwrap();
    let thread = threads.pop().unwrap();
    Shared {
        owner,
        mate,
        tenant,
        agent,
        group,
        thread,
        room,
    }
}

impl Shared {
    async fn bound(&self, repos: &RepositoryRegistry, conversation: &str) -> Option<String> {
        repos
            .chat
            .get_conversation(conversation, &self.mate.to_string(), self.tenant)
            .await
            .unwrap()
            .expect("the conversation outlives the membership")
            .agent_id
    }

    /// The mate holds nothing on the agent any more. Giving the access back
    /// brings no selection with it, which shows the pointer itself is gone and
    /// not merely hidden. The room's thread is its group's matter.
    async fn assert_released(&self, repos: &RepositoryRegistry, how: &str) {
        assert_eq!(
            self.bound(repos, &self.thread).await,
            None,
            "bug: {how} left the mate's own thread on the agent"
        );
        assert_eq!(
            self.bound(repos, &self.room).await.as_deref(),
            Some(self.agent.as_str()),
            "bug: {how} unbound a room from its group's agent"
        );
        assert!(repos
            .agents
            .assign_agent(&self.agent, self.mate, self.owner)
            .await
            .unwrap());
        assert!(
            repos
                .agents
                .get_active_agent(self.mate, self.tenant)
                .await
                .unwrap()
                .is_none(),
            "bug: {how} left the agent selected"
        );
    }
}

/// Ending a membership takes the selection and the own thread with it, whether
/// an admin ends it or the member leaves in the Store.
#[tokio::test]
async fn losing_an_agent_clears_its_selection_and_detaches_own_threads() {
    let (database, repos) = setup().await;
    let unassigned = shared_agent(&database, &repos).await;
    assert!(repos
        .agents
        .unassign_agent(&unassigned.agent, unassigned.mate)
        .await
        .unwrap());
    unassigned.assert_released(&repos, "an unassignment").await;

    let left = shared_agent(&database, &repos).await;
    assert_eq!(
        repos
            .store_listings
            .uninstall_agent(&left.agent, left.mate, left.tenant)
            .await
            .unwrap(),
        left.agent
    );
    left.assert_released(&repos, "a Store leave").await;
}

/// A system agent is read without a membership, so ending one leaves the
/// selection and the threads on it, and the others on a private agent keep
/// theirs when one member loses it.
#[tokio::test]
async fn losing_a_membership_releases_only_whoever_lost_the_agent() {
    let (database, repos) = setup().await;
    let shared = shared_agent(&database, &repos).await;
    let (owner, mate, tenant) = (shared.owner, shared.mate, shared.tenant);
    let owner_key = owner.to_string();
    let owners_thread = repos
        .chat
        .create_conversation(
            &owner_key,
            tenant,
            "Mine",
            "test-model",
            Some(&shared.agent),
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(repos
        .agents
        .activate_agent(&shared.agent, owner, tenant)
        .await
        .unwrap()
        .is_some());
    assert!(repos
        .agents
        .unassign_agent(&shared.agent, mate)
        .await
        .unwrap());
    let selected = repos.agents.get_active_agent(owner, tenant).await.unwrap();
    assert_eq!(
        selected.map(|agent| agent.id.to_string()),
        Some(shared.agent.clone()),
        "bug: the owner's own selection was cleared"
    );
    assert_eq!(
        repos
            .chat
            .get_conversation(&owners_thread, &owner_key, tenant)
            .await
            .unwrap()
            .unwrap()
            .agent_id,
        Some(shared.agent.clone()),
        "bug: the owner's own thread was detached"
    );

    let system = publish_catalogue_agent(&repos, owner, tenant, "Everyone", "You coach.").await;
    let system = system.to_string();
    assert!(repos
        .agents
        .activate_agent(&system, mate, tenant)
        .await
        .unwrap()
        .is_some());
    let on_system = repos
        .chat
        .create_conversation(
            &mate.to_string(),
            tenant,
            "Everyone's",
            "test-model",
            Some(&system),
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(repos.agents.unassign_agent(&system, mate).await.unwrap());
    let selected = repos.agents.get_active_agent(mate, tenant).await.unwrap();
    assert_eq!(
        selected.map(|agent| agent.id.to_string()),
        Some(system.clone()),
        "bug: a system agent needs no membership to stay selected"
    );
    assert_eq!(shared.bound(&repos, &on_system).await, Some(system));
}

/// While a user's agent is published, a membership someone gave themselves on
/// it stands. Unpublishing ends it, with its install, its selection and its
/// thread; an access somebody else assigned stands (carnet#1926).
#[tokio::test]
async fn unpublishing_ends_the_memberships_people_gave_themselves() {
    let (database, repos) = setup().await;
    let shared = shared_agent(&database, &repos).await;
    let (owner, tenant) = (shared.owner, shared.tenant);
    let (assigned, _) = user(&database, "assigned").await;
    repos
        .users
        .update_tenant_id(assigned, tenant)
        .await
        .unwrap();
    // The mate's row as a self-join left it: assigned by themselves.
    assert!(repos
        .agents
        .unassign_agent(&shared.agent, shared.mate)
        .await
        .unwrap());
    repos
        .store_listings
        .submit_for_review(&shared.agent, owner, tenant)
        .await
        .unwrap();
    repos
        .store_listings
        .approve_agent(&shared.agent, tenant, Some(owner))
        .await
        .unwrap();
    for (member, by) in [(shared.mate, shared.mate), (assigned, owner)] {
        assert!(repos
            .agents
            .assign_agent(&shared.agent, member, by)
            .await
            .unwrap());
    }
    assert!(repos
        .agents
        .activate_agent(&shared.agent, shared.mate, tenant)
        .await
        .unwrap()
        .is_some());
    repos
        .chat
        .set_conversation_agent_id(&shared.thread, Some(&shared.agent), tenant)
        .await
        .unwrap();

    let unpublished = repos
        .store_listings
        .unpublish_agent(&shared.agent, tenant)
        .await
        .unwrap();

    assert_eq!(
        unpublished.listing.install_count, 1,
        "bug: the ended membership is still counted, or the assigned one is not"
    );
    for (member, reads) in [(shared.mate, false), (assigned, true), (owner, true)] {
        assert_eq!(
            repos
                .agents
                .get_by_id(&shared.agent, member, tenant)
                .await
                .unwrap()
                .is_some(),
            reads,
            "bug: the wrong people read an unpublished agent"
        );
    }
    shared.assert_released(&repos, "an unpublish").await;
}

/// Ends the membership somebody else gave on an agent, as an admin does.
const END_ASSIGNED: &str = "UPDATE agent_assignments SET is_member = FALSE \
     WHERE agent_id = $1 AND assigned_by <> user_id";

/// Run `write` beside a transaction that holds `agent` as every write ending a
/// membership of it, editing it or deleting it does, runs `before` (each bound
/// to the agent) while the write starts and `after` once it waits, then
/// commits: the write's outcome. A write that does not wait fails the test.
async fn while_held<F>(
    database: &Database,
    agent: &str,
    before: &[&'static str],
    after: &[&'static str],
    write: F,
) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match database.backend() {
        DatabaseBackend::SQLite(db) => {
            let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
            for &statement in before {
                sqlx::query(statement)
                    .bind(agent)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            let writing = tokio::spawn(write);
            time::sleep(Duration::from_millis(300)).await;
            assert!(!writing.is_finished(), "bug: the write did not wait");
            for &statement in after {
                sqlx::query(statement)
                    .bind(agent)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            tx.commit().await.unwrap();
            writing.await.unwrap()
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            let mut tx = db.pool().begin().await.unwrap();
            sqlx::query("SELECT id FROM agents WHERE id = $1 FOR UPDATE")
                .bind(agent)
                .execute(&mut *tx)
                .await
                .unwrap();
            for &statement in before {
                sqlx::query(statement)
                    .bind(agent)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            let writing = tokio::spawn(write);
            time::sleep(Duration::from_millis(300)).await;
            assert!(!writing.is_finished(), "bug: the write did not wait");
            for &statement in after {
                sqlx::query(statement)
                    .bind(agent)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            tx.commit().await.unwrap();
            writing.await.unwrap()
        }
    }
}

/// The membership ends, with its selection, while the member's own favourite or
/// activation of the agent is on its way. The choice was theirs to make when it
/// was asked and is not once it is written: it answers as an unknown agent does
/// and gives nothing back (carnet#1926).
#[tokio::test]
async fn a_choice_in_flight_never_undoes_the_end_of_a_membership() {
    const END: [&str; 2] = [
        END_ASSIGNED,
        "UPDATE tenant_users SET selected_agent_id = NULL WHERE selected_agent_id = $1",
    ];
    let database = create_concurrent_test_db().await.unwrap();
    let repos = Arc::clone(database.repositories());
    for activates in [false, true] {
        let shared = shared_agent(&database, &repos).await;
        let (agent, mate, tenant) = (shared.agent.clone(), shared.mate, shared.tenant);
        let choice = {
            let (repos, agent) = (Arc::clone(&repos), agent.clone());
            async move {
                if activates {
                    let chosen = repos.agents.activate_agent(&agent, mate, tenant).await;
                    return chosen.map(|found| found.is_some());
                }
                let chosen = repos.agents.toggle_favorite(&agent, mate, tenant).await;
                chosen.map(|found| found.is_some())
            }
        };

        let reached = while_held(&database, &agent, &END, &[], choice).await;

        assert!(
            !reached.unwrap(),
            "bug: the choice reached an agent the caller had lost"
        );
        let state = repos
            .agents
            .get_user_preferences(&agent, mate)
            .await
            .unwrap();
        assert!(
            !state.is_member && !state.is_favorite,
            "bug: the choice gave the membership back"
        );
        assert!(
            repos
                .agents
                .get_by_id(&agent, mate, tenant)
                .await
                .unwrap()
                .is_none(),
            "bug: a private agent nobody gave them is readable"
        );
        // Reading it again brings no selection back: the pointer is gone, not
        // merely hidden.
        assert!(repos
            .agents
            .assign_agent(&agent, mate, shared.owner)
            .await
            .unwrap());
        assert!(
            repos
                .agents
                .get_active_agent(mate, tenant)
                .await
                .unwrap()
                .is_none(),
            "bug: the choice selected the agent again"
        );
    }
}

/// The membership ends while the member's group is being put on the agent: the
/// choice answers as one of an unknown agent does, the group keeps its agent
/// and its name, and no group is created on it (carnet#1926).
#[tokio::test]
async fn a_group_is_never_put_on_an_agent_its_chooser_lost_meanwhile() {
    let database = create_concurrent_test_db().await.unwrap();
    let repos = Arc::clone(database.repositories());
    for creates in [false, true] {
        let shared = shared_agent(&database, &repos).await;
        let (agent, mate, tenant) = (shared.agent.clone(), shared.mate, shared.tenant);
        let house = publish_catalogue_agent(
            &repos,
            shared.owner,
            tenant,
            &format!("House {creates}"),
            "You coach.",
        )
        .await
        .to_string();
        let home = repos
            .groups
            .create_group(tenant, &crew(mate, tenant, &house))
            .await
            .unwrap()
            .id
            .to_string();
        let raced = crew(mate, tenant, &agent);
        let raced_id = raced.id.to_string();
        let choice = {
            let (repos, home, request) = (Arc::clone(&repos), home.clone(), run_agent(&agent));
            async move {
                if creates {
                    return repos.groups.create_group(tenant, &raced).await.map(Some);
                }
                repos
                    .groups
                    .update_group(&home, tenant, &request, Some(mate))
                    .await
            }
        };

        let refused = while_held(&database, &agent, &[END_ASSIGNED], &[], choice)
            .await
            .expect_err("bug: the group runs an agent its chooser had lost");

        assert_eq!(refused.code, ErrorCode::ResourceNotFound, "{refused}");
        let kept = repos
            .groups
            .get_group(&home, tenant)
            .await
            .unwrap()
            .expect("the group exists");
        assert_eq!(kept.agent_id, house, "bug: a refused choice moved it");
        assert_eq!(kept.name, "Team crew", "bug: part of it was written");
        assert!(
            repos
                .groups
                .get_group(&raced_id, tenant)
                .await
                .unwrap()
                .is_none(),
            "bug: the refused create left a group"
        );
    }
}

/// Whoever moves a group to an agent reads it. Naming the one it runs already
/// is no choice, so an admin who does not read it may, and a change nobody
/// chose takes a system agent only.
#[tokio::test]
async fn only_a_reader_of_an_agent_puts_a_group_on_it() {
    let (database, repos) = setup().await;
    let shared = shared_agent(&database, &repos).await;
    let (tenant, agent, group) = (shared.tenant, &shared.agent, shared.group.as_str());
    let (stranger, _) = user(&database, "stranger").await;
    let house = publish_catalogue_agent(&repos, shared.owner, tenant, "House", "You coach.")
        .await
        .to_string();
    let update = |request: UpdateGroupRequest, chooser: Option<Uuid>| {
        let repos = Arc::clone(&repos);
        async move {
            let updated = repos
                .groups
                .update_group(group, tenant, &request, chooser)
                .await;
            updated.map(|found| found.expect("the tenant holds the group").agent_id)
        }
    };

    for chooser in [Some(stranger), None] {
        let resent = update(run_agent(agent), chooser).await.unwrap();
        assert_eq!(&resent, agent, "bug: the current agent is refused");
    }
    assert_eq!(update(run_agent(&house), None).await.unwrap(), house);
    for chooser in [Some(stranger), None] {
        let refused = update(run_agent(agent), chooser)
            .await
            .expect_err("bug: a chooser who does not read the agent chose it");
        assert_eq!(refused.code, ErrorCode::ResourceNotFound, "{refused}");
    }
    for chooser in [shared.mate, shared.owner] {
        assert_eq!(
            &update(run_agent(agent), Some(chooser)).await.unwrap(),
            agent
        );
        update(run_agent(&house), Some(chooser)).await.unwrap();
    }
}

/// The membership ends while the member's copy of the agent is being made:
/// there is nothing left for them to copy (carnet#1926).
#[tokio::test]
async fn a_fork_in_flight_copies_nothing_its_caller_lost_meanwhile() {
    let database = create_concurrent_test_db().await.unwrap();
    let repos = Arc::clone(database.repositories());
    let shared = shared_agent(&database, &repos).await;
    let (agent, mate, tenant) = (shared.agent.clone(), shared.mate, shared.tenant);
    let before = repos.agents.count(mate, tenant).await.unwrap();
    let fork = {
        let (repos, agent) = (Arc::clone(&repos), agent.clone());
        async move { repos.agents.fork_agent(&agent, mate, tenant).await }
    };

    let refused = while_held(&database, &agent, &[END_ASSIGNED], &[], fork)
        .await
        .expect_err("bug: a private agent the caller had lost was copied");

    assert_eq!(refused.code, ErrorCode::ResourceNotFound, "{refused}");
    assert_eq!(
        repos.agents.count(mate, tenant).await.unwrap(),
        before,
        "bug: the refused fork left a copy"
    );
}

/// A Store leave and the install it takes back are one write: when the listing
/// cannot be written the membership stands, still counted, so no recount falls
/// between the two.
#[tokio::test]
async fn a_store_leave_ends_the_membership_and_its_install_together() {
    let (database, repos) = setup().await;
    let shared = shared_agent(&database, &repos).await;
    let (agent, mate, tenant) = (shared.agent.as_str(), shared.mate, shared.tenant);
    let listings = &repos.store_listings;
    assert!(repos.agents.unassign_agent(agent, mate).await.unwrap());
    listings
        .submit_for_review(agent, shared.owner, tenant)
        .await
        .unwrap();
    listings
        .approve_agent(agent, tenant, Some(shared.owner))
        .await
        .unwrap();
    assert!(repos
        .agents
        .assign_agent(agent, mate, shared.owner)
        .await
        .unwrap());
    let state = || async {
        let member = repos
            .agents
            .get_user_preferences(agent, mate)
            .await
            .unwrap()
            .is_member;
        let listing = listings.get_listing(agent).await.unwrap();
        (member, listing.expect("the agent is listed").install_count)
    };
    assert_eq!(state().await, (true, 1), "fixture precondition");

    // The listing's count, and nothing of the membership, refuses a write.
    run(
        &database,
        "ALTER TABLE store_listings RENAME COLUMN install_count TO withheld_count",
    )
    .await;
    let failed = listings.uninstall_agent(agent, mate, tenant).await;
    run(
        &database,
        "ALTER TABLE store_listings RENAME COLUMN withheld_count TO install_count",
    )
    .await;
    assert!(failed.is_err(), "fixture precondition: the count refuses");
    assert_eq!(
        state().await,
        (true, 1),
        "bug: the membership ended without its install"
    );

    listings.uninstall_agent(agent, mate, tenant).await.unwrap();
    assert_eq!(state().await, (false, 0));
}

/// Every write that ends a membership takes the agent first, as its delete
/// does: it waits for one in flight before touching anything the delete will,
/// so neither waits on the other.
#[tokio::test]
async fn ending_a_membership_takes_the_agent_before_anything_else() {
    type Ending = Pin<Box<dyn Future<Output = bool> + Send>>;
    let database = create_concurrent_test_db().await.unwrap();
    let repos = Arc::clone(database.repositories());
    for how in ["unassign", "leave", "unpublish"] {
        let shared = shared_agent(&database, &repos).await;
        let (agent, mate, tenant) = (shared.agent.clone(), shared.mate, shared.tenant);
        let listings = &repos.store_listings;
        listings
            .submit_for_review(&agent, shared.owner, tenant)
            .await
            .unwrap();
        listings
            .approve_agent(&agent, tenant, Some(shared.owner))
            .await
            .unwrap();
        let (writer, held) = (Arc::clone(&repos), agent.clone());
        let write: Ending = match how {
            "unassign" => {
                Box::pin(async move { writer.agents.unassign_agent(&held, mate).await.unwrap() })
            }
            "leave" => Box::pin(async move {
                let left = writer.store_listings.uninstall_agent(&held, mate, tenant);
                left.await.unwrap() == held
            }),
            _ => Box::pin(async move {
                let draft = writer.store_listings.unpublish_agent(&held, tenant);
                draft.await.unwrap().listing.published_at.is_none()
            }),
        };

        assert!(
            while_held(&database, &agent, &[], &[], write).await,
            "bug: {how} did not go through"
        );
    }
}

/// Two people joined the agent while it was no listing, which counts nothing,
/// and two others installed it once it was one. Unpublishing ends the joins and
/// leaves the installs counted, whatever the joins were.
#[tokio::test]
async fn unpublishing_never_takes_back_an_install_it_never_counted() {
    let (database, repos) = setup().await;
    let (owner, tenant) = user(&database, "owner").await;
    let agent = repos
        .agents
        .create(owner, tenant, &own_agent_request("Drafted Coach"))
        .await
        .unwrap()
        .id
        .to_string();
    for label in ["first-mate", "second-mate"] {
        let (mate, _) = user(&database, label).await;
        repos.users.update_tenant_id(mate, tenant).await.unwrap();
        assert!(repos.agents.assign_agent(&agent, mate, mate).await.unwrap());
    }
    let listings = &repos.store_listings;
    listings
        .submit_for_review(&agent, owner, tenant)
        .await
        .unwrap();
    listings
        .approve_agent(&agent, tenant, Some(owner))
        .await
        .unwrap();
    for label in ["first-installer", "second-installer"] {
        let (installer, home) = user(&database, label).await;
        listings
            .install_from_store(&agent, installer, home)
            .await
            .unwrap();
    }
    let counted = listings
        .get_listing(&agent)
        .await
        .unwrap()
        .expect("the agent is listed")
        .install_count;
    assert_eq!(counted, 2, "fixture precondition: only the copies counted");

    let unpublished = listings.unpublish_agent(&agent, tenant).await.unwrap();

    assert_eq!(
        unpublished.listing.install_count, 2,
        "bug: two live copies are no longer counted"
    );
}

/// The hidden list reads as the agent itself does: a hide row left from an
/// ended membership names nothing, while a system agent the user hid is
/// listed whichever tenant holds it.
#[tokio::test]
async fn the_hidden_list_names_only_agents_the_user_can_read() {
    let (database, repos) = setup().await;
    let shared = shared_agent(&database, &repos).await;
    let (seeder, seed_tenant) = user(&database, "seeder").await;
    let system =
        publish_catalogue_agent(&repos, seeder, seed_tenant, "Everyone", "You coach.").await;
    let system = system.to_string();
    for agent in [&shared.agent, &system] {
        assert!(repos
            .agents
            .hide_agent(agent, shared.mate, shared.tenant)
            .await
            .unwrap());
    }
    let hidden = || async {
        let mut ids: Vec<String> = repos
            .agents
            .list_hidden_agents(shared.mate, shared.tenant)
            .await
            .unwrap()
            .iter()
            .map(|agent| agent.id.to_string())
            .collect();
        ids.sort();
        ids
    };
    let mut both = vec![shared.agent.clone(), system.clone()];
    both.sort();
    assert_eq!(hidden().await, both);

    assert!(repos
        .agents
        .unassign_agent(&shared.agent, shared.mate)
        .await
        .unwrap());
    assert_eq!(
        hidden().await,
        vec![system],
        "bug: the list names a private agent the user lost"
    );
}

/// An agent deleted between a writer's check and its write is refused by the
/// foreign key: the caller reads the not-found an unknown agent gets, not a
/// database fault.
#[tokio::test]
async fn a_write_naming_a_deleted_agent_is_not_found() {
    let (database, repos) = setup().await;
    let (admin, tenant) = user(&database, "admin").await;
    let agent = repos
        .agents
        .create(admin, tenant, &own_agent_request("Short-lived"))
        .await
        .unwrap()
        .id
        .to_string();
    assert!(repos.agents.delete(&agent, admin, tenant).await.unwrap());

    let refused = repos
        .agents
        .assign_agent(&agent, admin, admin)
        .await
        .expect_err("the agent is gone");
    assert_eq!(refused.code, ErrorCode::ResourceNotFound, "{refused}");
    let refused = repos
        .tenants
        .set_selected_agent(tenant, admin, Some(&agent))
        .await
        .expect_err("the agent is gone");
    assert_eq!(refused.code, ErrorCode::ResourceNotFound, "{refused}");
}

// ============================================================================
// Only the owner edits
// ============================================================================

/// An edit of an agent the caller can see but does not own is refused before
/// anything is written: no change, and no version row on the owner's history.
#[tokio::test]
async fn an_edit_of_an_agent_the_user_does_not_own_writes_nothing() {
    let (database, repos) = setup().await;
    let (author, author_tenant) = user(&database, "author").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let origin = publish_catalogue_agent(
        &repos,
        author,
        author_tenant,
        "Tempo Coach",
        "You are the tempo coach.",
    )
    .await;
    let origin_id = origin.to_string();
    repos
        .store_listings
        .install_from_store(&origin_id, athlete, tenant)
        .await
        .unwrap();
    let versions_before = repos
        .agents
        .get_versions(&origin_id, author_tenant, 50)
        .await
        .unwrap()
        .len();

    let edit = UpdateAgentRequest {
        title: Some("Hijacked".to_owned()),
        description: None,
        system_prompt: Some("You are someone else.".to_owned()),
        category: None,
        tags: None,
        sample_prompts: None,
        startup_query: None,
        data_requirements: None,
        purpose: None,
        when_to_use: None,
        instructions: None,
        example_inputs: None,
        example_outputs: None,
        success_criteria: None,
        max_tool_iterations: FieldUpdate::Keep,
    };
    let refused = repos
        .agents
        .update(&origin_id, athlete, tenant, &edit, None)
        .await
        .unwrap();
    assert!(refused.is_none(), "the athlete does not own it");

    assert_eq!(
        repos
            .agents
            .get_versions(&origin_id, author_tenant, 50)
            .await
            .unwrap()
            .len(),
        versions_before,
        "a refused edit leaves no version behind"
    );
    let unchanged = repos
        .agents
        .get_by_id(&origin_id, athlete, tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.title, "Tempo Coach");
    assert_eq!(unchanged.category, AgentCategory::Training);

    // The way to edit it is a fork, which the athlete may change.
    let copy = repos
        .agents
        .fork_agent(&origin_id, athlete, tenant)
        .await
        .unwrap();
    let edited = repos
        .agents
        .update(&copy.id.to_string(), athlete, tenant, &edit, None)
        .await
        .unwrap()
        .expect("the athlete owns the fork");
    assert_eq!(edited.title, "Hijacked");
    let origin_after = repos
        .agents
        .get_by_id(&origin_id, athlete, tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(origin_after.title, "Tempo Coach", "the origin is untouched");
}

// ============================================================================
// Deleting an agent lets go of what ran on it
// ============================================================================

/// `chat_conversations.agent_id` has no `ON DELETE` rule, so a delete that
/// left a conversation on the agent failed outright. Deleting an edited copy
/// from the editor hands its conversation to the catalogue agent it was
/// forked from and gives that listing its install back; deleting an agent of
/// the athlete's own detaches its conversation.
#[tokio::test]
async fn deleting_an_agent_hands_its_conversations_on_instead_of_failing() {
    let (database, repos) = setup().await;
    let (author, author_tenant) = user(&database, "author").await;
    let (athlete, tenant) = user(&database, "athlete").await;
    let origin =
        publish_catalogue_agent(&repos, author, author_tenant, "Tempo Coach", "You pace.").await;
    let origin_id = origin.to_string();
    let athlete_key = athlete.to_string();

    let copy = repos
        .agents
        .fork_agent(&origin_id, athlete, tenant)
        .await
        .unwrap();
    let copy_id = copy.id.to_string();
    let on_copy = repos
        .chat
        .create_conversation(
            &athlete_key,
            tenant,
            "On the copy",
            "test-model",
            Some(&copy_id),
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(repos
        .agents
        .delete(&copy_id, athlete, tenant)
        .await
        .unwrap());
    let moved = repos
        .chat
        .get_conversation(&on_copy, &athlete_key, tenant)
        .await
        .unwrap()
        .expect("the conversation survives the delete");
    assert_eq!(moved.agent_id.as_deref(), Some(origin_id.as_str()));

    let own = repos
        .agents
        .create(athlete, tenant, &own_agent_request("My Coach"))
        .await
        .unwrap();
    let own_id = own.id.to_string();
    let on_own = repos
        .chat
        .create_conversation(
            &athlete_key,
            tenant,
            "On my agent",
            "test-model",
            Some(&own_id),
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(repos.agents.delete(&own_id, athlete, tenant).await.unwrap());
    let detached = repos
        .chat
        .get_conversation(&on_own, &athlete_key, tenant)
        .await
        .unwrap()
        .expect("the conversation survives the delete");
    assert_eq!(detached.agent_id, None);

    assert!(
        !repos
            .agents
            .delete(&origin_id, athlete, tenant)
            .await
            .unwrap(),
        "an agent the athlete does not own is not deleted"
    );
}
