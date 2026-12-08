// ABOUTME: Pins what the seeder repository writes against whichever backend DATABASE_URL names
// ABOUTME: Each test is a value the two backends once disagreed on, asserted through the app's own readers
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The seeder repository had no direct test on either backend: `demo_data`
//! swallowed insert errors with `.is_ok()`, and the one test of the agent
//! statements counted placeholders in their source text instead of running
//! them. Every test here seeds one row through `SeederRepository` and reads
//! it back the way the application does, so a value that lands differently
//! on `SQLite` and `PostgreSQL` fails on the wrong side. `create_test_db`
//! opens whichever `DATABASE_URL` names, so the same assertions cover both.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::mobility::{
    DifficultyLevel, StretchingCategory, StretchingExercise, YogaCategory, YogaPose, YogaPoseType,
};
use pierre_core::models::{ApiKey, ApiKeyTier, Tenant, TenantId, User};
use pierre_core::permissions::UserRole;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::SeedTable;
use pierre_database::seed_models::{
    SeedA2AClient, SeedA2AUsage, SeedAgent, SeedApiKey, SeedApiKeyUsage, SeedDemoUser, SeedTenant,
};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use sqlx::Row;
use uuid::Uuid;

/// A distinct user per call, so one test's rows cannot satisfy another's
/// assertions; the seeded tables carry a foreign key to `users`.
async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("seed-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Seeder Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

/// One text column of one row, read straight from the table on whichever
/// backend the test database is: for the columns no repository reader
/// exposes.
async fn text_cell(db: &Database, sql: &'static str, key: &str) -> String {
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => sqlx::query(sql)
            .bind(key)
            .fetch_one(sqlite.pool())
            .await
            .unwrap()
            .get(0),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => sqlx::query(sql)
            .bind(key)
            .fetch_one(pg.pool())
            .await
            .unwrap()
            .get(0),
    }
}

fn seed_api_key(user_id: Uuid, tier: &str, rate_limit: Option<i32>) -> SeedApiKey {
    let id = Uuid::new_v4();
    SeedApiKey {
        id,
        user_id,
        name: format!("seed-key-{id}"),
        description: "seeded for the repository test".to_owned(),
        key_hash: format!("{:064x}", id.as_u128()),
        key_prefix: format!("pk_{}", &id.simple().to_string()[..8]),
        tier: tier.to_owned(),
        rate_limit,
        expires_at: None,
        created_at: Timestamp::now(),
    }
}

fn seed_a2a_client(user_id: Uuid, capabilities: &str) -> SeedA2AClient {
    let id = Uuid::new_v4();
    SeedA2AClient {
        id,
        user_id,
        name: format!("seed-client-{id}"),
        description: "seeded for the repository test".to_owned(),
        capabilities: capabilities.to_owned(),
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    }
}

/// `api_key_usage.tool_name` was renamed to `endpoint` on `SQLite` in
/// 20260606000001; the `SQLite` seeder kept the old name, so every usage
/// insert failed and `demo_data` swallowed it — a `SQLite` demo database had
/// no API-key usage at all. Both usage tables must take a seeded row and
/// store the tool under `endpoint`.
#[tokio::test]
async fn usage_rows_land_under_endpoint_on_both_tables() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;

    let key = seed_api_key(user_id, "professional", Some(1000));
    repos.seeder.seed_insert_api_key(&key).await.unwrap();
    let keys_before = repos
        .seeder
        .seed_count_table(SeedTable::ApiKeyUsage)
        .await
        .unwrap();
    repos
        .seeder
        .seed_insert_api_key_usage(&SeedApiKeyUsage {
            id: Uuid::new_v4(),
            api_key_id: key.id,
            timestamp: Timestamp::now(),
            tool_name: "get_activities".to_owned(),
            status_code: 200,
            response_time_ms: 42,
        })
        .await
        .expect("an API-key usage row must insert on this backend");
    assert_eq!(
        repos
            .seeder
            .seed_count_table(SeedTable::ApiKeyUsage)
            .await
            .unwrap(),
        keys_before + 1,
        "one API-key usage row lands"
    );
    assert_eq!(
        text_cell(
            &db,
            "SELECT endpoint FROM api_key_usage WHERE api_key_id = $1",
            &key.id.to_string(),
        )
        .await,
        "get_activities",
        "the tool name is stored under endpoint"
    );

    let client = seed_a2a_client(user_id, r#"["chat"]"#);
    repos.seeder.seed_insert_a2a_client(&client).await.unwrap();
    let clients_before = repos
        .seeder
        .seed_count_table(SeedTable::A2AUsage)
        .await
        .unwrap();
    repos
        .seeder
        .seed_insert_a2a_usage(&SeedA2AUsage {
            id: Uuid::new_v4(),
            client_id: client.id,
            timestamp: Timestamp::now(),
            tool_name: "get_athlete".to_owned(),
            status_code: 201,
            response_time_ms: 7,
        })
        .await
        .expect("an A2A usage row must insert on this backend");
    assert_eq!(
        repos
            .seeder
            .seed_count_table(SeedTable::A2AUsage)
            .await
            .unwrap(),
        clients_before + 1,
        "one A2A usage row lands"
    );
    assert_eq!(
        text_cell(
            &db,
            "SELECT endpoint FROM a2a_usage WHERE client_id = $1",
            &client.id.to_string(),
        )
        .await,
        "get_athlete",
        "the tool name is stored under endpoint"
    );
}

fn seed_demo_user(status: &str) -> SeedDemoUser {
    let id = Uuid::new_v4();
    SeedDemoUser {
        id,
        email: format!("demo-{id}@example.com"),
        display_name: "Demo Tester".to_owned(),
        password_hash: "argon2-hash-placeholder".to_owned(),
        tier: "starter".to_owned(),
        status: status.to_owned(),
        role: UserRole::User,
        locale: "en".to_owned(),
        created_at: Timestamp::now(),
    }
}

/// `demo_data` seeds one suspended account. `SQLite` derived `is_active`
/// from the status; Postgres wrote `true` for every user, so the suspended
/// demo account was active there. The status decides on both.
#[tokio::test]
async fn demo_user_is_active_follows_its_status() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    for (status, expected) in [("active", true), ("pending", true), ("suspended", false)] {
        let user = seed_demo_user(status);
        repos.seeder.seed_insert_demo_user(&user).await.unwrap();
        let stored = repos
            .users
            .get_by_email(&user.email)
            .await
            .unwrap()
            .expect("seeded user reads back");
        assert_eq!(
            stored.is_active, expected,
            "a {status} demo user reads back is_active = {expected}"
        );
    }
}

/// An enterprise key seeded with `rate_limit: None` is an unlimited key —
/// every `None` in `demo_data` sits on an enterprise tier. `SQLite` stored
/// NULL, which its reader maps to unlimited; Postgres stored 1000, a limited
/// enterprise key, while its own `ApiKeyRepository::create` stores `i32::MAX`
/// for unlimited. The seeded key must read back exactly as a key the
/// application created as unlimited on the same backend.
#[tokio::test]
async fn enterprise_key_seeded_without_a_limit_reads_as_unlimited() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;

    let seeded = seed_api_key(user_id, "enterprise", None);
    repos.seeder.seed_insert_api_key(&seeded).await.unwrap();

    let created = ApiKey {
        id: Uuid::new_v4().to_string(),
        user_id,
        name: "created unlimited".to_owned(),
        key_prefix: "pk_created".to_owned(),
        key_hash: format!("{:064x}", Uuid::new_v4().as_u128()),
        description: None,
        tier: ApiKeyTier::Enterprise,
        rate_limit_requests: u32::MAX,
        rate_limit_window_seconds: 3600,
        is_active: true,
        last_used_at: None,
        expires_at: None,
        created_at: Timestamp::now(),
    };
    repos.api_keys.create(&created).await.unwrap();

    let keys = repos.api_keys.get_for_user(user_id).await.unwrap();
    let find = |id: &str| {
        keys.iter()
            .find(|k| k.id == id)
            .unwrap_or_else(|| panic!("key {id} reads back"))
    };
    let seeded_limit = find(&seeded.id.to_string()).rate_limit_requests;
    let created_limit = find(&created.id).rate_limit_requests;
    assert_eq!(
        seeded_limit, created_limit,
        "the seeded enterprise key must be as unlimited as one the application created"
    );
}

/// The seed's capabilities are a JSON list. `SQLite` stored that text in
/// its TEXT column; Postgres bound an empty array to its TEXT[] column and
/// dropped the list, so every demo A2A client had no capabilities there.
/// The client must read back with the seeded capabilities on both.
#[tokio::test]
async fn a2a_client_keeps_its_seeded_capabilities() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;

    let client = seed_a2a_client(user_id, r#"["chat", "analyze"]"#);
    repos.seeder.seed_insert_a2a_client(&client).await.unwrap();

    let stored = repos
        .a2a
        .get_client(&client.id.to_string())
        .await
        .unwrap()
        .expect("seeded A2A client reads back");
    assert_eq!(
        stored.capabilities,
        vec!["chat".to_owned(), "analyze".to_owned()],
        "the seeded capability list is what the client carries"
    );
    assert_eq!(stored.name, client.name);
    assert!(stored.is_active, "a seeded client is active");
}

/// The per-day quota of a seeded A2A client. `SQLite` wrote 3600 — the
/// API-key window-seconds constant, pasted into the wrong column — while
/// Postgres wrote 10000, the column default on both backends. No reader
/// exposes the column, so it is read straight from the table.
#[tokio::test]
async fn a2a_client_seeds_the_default_daily_quota() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;

    let client = seed_a2a_client(user_id, "[]");
    repos.seeder.seed_insert_a2a_client(&client).await.unwrap();

    let per_day = text_cell(
        &db,
        "SELECT CAST(rate_limit_per_day AS TEXT) FROM a2a_clients WHERE client_id = $1",
        &client.id.to_string(),
    )
    .await;
    assert_eq!(
        per_day, "10000",
        "a seeded client carries the default daily quota"
    );
}

/// A whole-second instant: Postgres keeps microseconds and `SQLite` keeps
/// what `to_rfc3339` wrote, so a value with no sub-second part round-trips
/// identically on both.
fn whole_second(offset: Elapsed) -> Timestamp {
    Timestamp::from_epoch_seconds((Timestamp::now() + offset).epoch_seconds()).unwrap()
}

fn stretching_exercise(id: &str, name: &str, at: Timestamp) -> StretchingExercise {
    StretchingExercise {
        id: id.to_owned(),
        name: name.to_owned(),
        description: "seeded for the repository test".to_owned(),
        category: StretchingCategory::Static,
        difficulty: DifficultyLevel::Beginner,
        primary_muscles: vec!["hamstrings".to_owned()],
        secondary_muscles: vec![],
        duration_seconds: 30,
        repetitions: None,
        sets: 1,
        recommended_for_activities: vec!["run".to_owned()],
        contraindications: vec![],
        instructions: vec!["reach".to_owned()],
        cues: vec![],
        image_url: None,
        video_url: None,
        created_at: at,
        updated_at: at,
    }
}

fn yoga_pose(id: &str, name: &str, at: Timestamp) -> YogaPose {
    YogaPose {
        id: id.to_owned(),
        english_name: name.to_owned(),
        sanskrit_name: None,
        description: "seeded for the repository test".to_owned(),
        benefits: vec!["calm".to_owned()],
        category: YogaCategory::Seated,
        difficulty: DifficultyLevel::Beginner,
        pose_type: YogaPoseType::Relaxation,
        primary_muscles: vec!["hips".to_owned()],
        secondary_muscles: vec![],
        chakras: vec![],
        hold_duration_seconds: 45,
        breath_guidance: None,
        recommended_for_activities: vec![],
        recommended_for_recovery: vec![],
        contraindications: vec![],
        instructions: vec!["sit".to_owned()],
        modifications: vec![],
        progressions: vec![],
        cues: vec![],
        warmup_poses: vec![],
        followup_poses: vec![],
        image_url: None,
        video_url: None,
        created_at: at,
        updated_at: at,
    }
}

/// Re-seeding a reference row refreshes its content and `updated_at` and
/// keeps its `created_at`. `SQLite` used INSERT OR REPLACE, which deletes
/// the row and inserts the new one — `created_at` moved on every seed run —
/// while Postgres updated in place. All three mobility reference tables
/// must behave as Postgres did.
#[tokio::test]
async fn reseeding_reference_rows_keeps_created_at() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let first = whole_second(Elapsed::ZERO);
    let second = whole_second(Elapsed::hours(1));
    let suffix = Uuid::new_v4().simple().to_string();

    let stretch_id = format!("stretch-{suffix}");
    repos
        .seeder
        .seed_upsert_stretching_exercise(&stretching_exercise(&stretch_id, "Hamstring", first))
        .await
        .unwrap();
    repos
        .seeder
        .seed_upsert_stretching_exercise(&stretching_exercise(
            &stretch_id,
            "Hamstring (standing)",
            second,
        ))
        .await
        .unwrap();
    let stretch = repos
        .mobility
        .get_stretching_exercise(&stretch_id)
        .await
        .unwrap()
        .expect("seeded exercise reads back");
    assert_eq!(
        stretch.name, "Hamstring (standing)",
        "the re-seed refreshes content"
    );
    assert_eq!(stretch.updated_at, second, "the re-seed moves updated_at");
    assert_eq!(stretch.created_at, first, "the re-seed keeps created_at");

    let pose_id = format!("pose-{suffix}");
    repos
        .seeder
        .seed_upsert_yoga_pose(&yoga_pose(&pose_id, "Easy Pose", first))
        .await
        .unwrap();
    repos
        .seeder
        .seed_upsert_yoga_pose(&yoga_pose(&pose_id, "Easy Pose (Sukhasana)", second))
        .await
        .unwrap();
    let pose = repos
        .mobility
        .get_yoga_pose(&pose_id)
        .await
        .unwrap()
        .expect("seeded pose reads back");
    assert_eq!(pose.english_name, "Easy Pose (Sukhasana)");
    assert_eq!(pose.updated_at, second);
    assert_eq!(pose.created_at, first, "the re-seed keeps created_at");
}

/// The mobility seeder mints a fresh id on every run while an earlier run
/// already wrote the catalogue, so a re-seed identifies a row by its name:
/// the row an earlier run wrote is refreshed in place — same id, same
/// `created_at` — and no second row appears under the fresh id.
#[tokio::test]
async fn reseeding_under_a_fresh_id_refreshes_the_row_carrying_the_name() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let first = whole_second(Elapsed::ZERO);
    let second = whole_second(Elapsed::hours(1));
    let suffix = Uuid::new_v4().simple().to_string();
    let name = format!("Outer Thigh Roll {suffix}");

    let earlier_id = format!("stretch-earlier-{suffix}");
    repos
        .seeder
        .seed_upsert_stretching_exercise(&stretching_exercise(&earlier_id, &name, first))
        .await
        .unwrap();
    let fresh_id = format!("stretch-fresh-{suffix}");
    let mut corrected = stretching_exercise(&fresh_id, &name, second);
    corrected.description = "corrected by the next seed run".to_owned();
    repos
        .seeder
        .seed_upsert_stretching_exercise(&corrected)
        .await
        .unwrap();

    let stretch = repos
        .mobility
        .get_stretching_exercise(&earlier_id)
        .await
        .unwrap()
        .expect("the earlier row is still there");
    assert_eq!(stretch.description, "corrected by the next seed run");
    assert_eq!(stretch.updated_at, second, "the re-seed moves updated_at");
    assert_eq!(stretch.created_at, first, "the re-seed keeps created_at");
    assert!(
        repos
            .mobility
            .get_stretching_exercise(&fresh_id)
            .await
            .unwrap()
            .is_none(),
        "no second row is written under the fresh id"
    );

    let pose_name = format!("Reclined Twist {suffix}");
    let earlier_pose = format!("pose-earlier-{suffix}");
    repos
        .seeder
        .seed_upsert_yoga_pose(&yoga_pose(&earlier_pose, &pose_name, first))
        .await
        .unwrap();
    let fresh_pose = format!("pose-fresh-{suffix}");
    let mut corrected_pose = yoga_pose(&fresh_pose, &pose_name, second);
    corrected_pose.description = "corrected by the next seed run".to_owned();
    repos
        .seeder
        .seed_upsert_yoga_pose(&corrected_pose)
        .await
        .unwrap();

    let pose = repos
        .mobility
        .get_yoga_pose(&earlier_pose)
        .await
        .unwrap()
        .expect("the earlier pose is still there");
    assert_eq!(pose.description, "corrected by the next seed run");
    assert_eq!(pose.created_at, first, "the re-seed keeps created_at");
    assert!(
        repos
            .mobility
            .get_yoga_pose(&fresh_pose)
            .await
            .unwrap()
            .is_none(),
        "no second pose is written under the fresh id"
    );
}

/// Every column the agent seed statements write, as text, in one fixed order.
const AGENT_ROW_SQL: &str = "SELECT \
    CAST(user_id AS TEXT), CAST(tenant_id AS TEXT), title, description, system_prompt, \
    category, tags, sample_prompts, CAST(token_count AS TEXT), visibility, slug, purpose, \
    when_to_use, instructions, example_inputs, example_outputs, success_criteria, \
    prerequisites, source_file, content_hash, startup_query, data_requirements, visuals, \
    source \
    FROM agents WHERE id = $1";

/// The row [`AGENT_ROW_SQL`] reads, column by column.
async fn agent_row(db: &Database, id: &str) -> Vec<Option<String>> {
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            let row = sqlx::query(AGENT_ROW_SQL)
                .bind(id)
                .fetch_one(sqlite.pool())
                .await
                .unwrap();
            (0..row.len()).map(|column| row.get(column)).collect()
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => {
            let row = sqlx::query(AGENT_ROW_SQL)
                .bind(id)
                .fetch_one(pg.pool())
                .await
                .unwrap();
            (0..row.len()).map(|column| row.get(column)).collect()
        }
    }
}

/// What [`agent_row`] must read back for `agent`: each field in the column it
/// belongs to, and the catalogue stamp both statements write.
fn expected_agent_row(agent: &SeedAgent) -> Vec<Option<String>> {
    vec![
        Some(agent.user_id.to_string()),
        Some(agent.tenant_id.to_string()),
        Some(agent.title.clone()),
        Some(agent.description.clone()),
        Some(agent.system_prompt.clone()),
        Some(agent.category.clone()),
        Some(agent.tags_json.clone()),
        Some(agent.sample_prompts_json.clone()),
        Some(agent.token_count.to_string()),
        Some(agent.visibility.clone()),
        Some(agent.slug.clone()),
        agent.purpose.clone(),
        agent.when_to_use.clone(),
        agent.instructions.clone(),
        agent.example_inputs.clone(),
        agent.example_outputs.clone(),
        agent.success_criteria.clone(),
        Some(agent.prerequisites_json.clone()),
        agent.source_file.clone(),
        agent.content_hash.clone(),
        agent.startup_query.clone(),
        agent.data_requirements.clone(),
        agent.visuals.clone(),
        Some("contremaitre".to_owned()),
    ]
}

/// A catalogue agent whose every field holds a value no other field holds, so
/// a bind that lands one column over reads back as the wrong text.
fn seed_agent(user_id: Uuid, tenant_id: TenantId, mark: &str) -> SeedAgent {
    let id = Uuid::new_v4().to_string();
    let now = Timestamp::now();
    SeedAgent {
        slug: format!("agent-{id}"),
        id,
        user_id,
        tenant_id,
        title: format!("title {mark}"),
        description: format!("description {mark}"),
        system_prompt: format!("system prompt {mark}"),
        category: "training".to_owned(),
        tags_json: format!(r#"["tag {mark}"]"#),
        sample_prompts_json: format!(r#"["sample {mark}"]"#),
        token_count: 4_242,
        visibility: "tenant".to_owned(),
        purpose: Some(format!("purpose {mark}")),
        when_to_use: Some(format!("when to use {mark}")),
        instructions: Some(format!("instructions {mark}")),
        example_inputs: Some(format!("example inputs {mark}")),
        example_outputs: Some(format!("example outputs {mark}")),
        success_criteria: Some(format!("success criteria {mark}")),
        prerequisites_json: format!(r#"["prerequisite {mark}"]"#),
        source_file: Some(format!("agents/{mark}/en.md")),
        content_hash: Some(format!("hash-{mark}")),
        startup_query: Some(format!("startup query {mark}")),
        data_requirements: Some(format!(r#"{{"requires":"{mark}"}}"#)),
        visuals: Some(format!("chart,{mark}")),
        created_at: now,
        updated_at: now,
    }
}

/// The agent insert and update each bind two dozen values by position, and a
/// column added to one clause but not its neighbour used to surface only on a
/// live seed against `PostgreSQL`, which gates the deploy: on 2026-08-14
/// `visuals` joined the column list while VALUES still ended at `$26`. A
/// later edit had the UPDATE's WHERE reuse an assignment's placeholder, so it
/// matched on the wrong value.
///
/// Both are asserted by running the statements: every field must come back
/// from the column it was written to, an update must change exactly the row
/// it names, and a neighbouring agent must be left as it was.
#[tokio::test]
async fn an_agent_seed_lands_every_field_in_its_own_column_and_updates_only_its_row() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let tenant = Tenant::new(
        "Seeder Tenant".to_owned(),
        format!("seeder-tenant-{}", Uuid::new_v4()),
        None,
        "starter".to_owned(),
        user_id,
    );
    repos.tenants.create(&tenant).await.unwrap();

    let agent = seed_agent(user_id, tenant.id, "first");
    let neighbour = seed_agent(user_id, tenant.id, "neighbour");
    repos.seeder.seed_insert_agent(&agent).await.unwrap();
    repos.seeder.seed_insert_agent(&neighbour).await.unwrap();

    assert_eq!(
        agent_row(&db, &agent.id).await,
        expected_agent_row(&agent),
        "the insert writes each field to its own column"
    );

    // The refresh a re-seed performs: same id and slug, every other field new.
    let refreshed = SeedAgent {
        id: agent.id.clone(),
        slug: agent.slug.clone(),
        category: "recovery".to_owned(),
        visibility: "global".to_owned(),
        token_count: 9_001,
        ..seed_agent(user_id, tenant.id, "refreshed")
    };
    repos.seeder.seed_update_agent(&refreshed).await.unwrap();

    assert_eq!(
        agent_row(&db, &agent.id).await,
        expected_agent_row(&refreshed),
        "the update writes each field to its own column of the row it names"
    );
    assert_eq!(
        agent_row(&db, &neighbour.id).await,
        expected_agent_row(&neighbour),
        "an update keyed on one agent leaves every other agent untouched"
    );
}

/// A new account's personal tenant, under a slug of its own.
fn account_tenant(owner: Uuid) -> SeedTenant {
    let now = Timestamp::now();
    SeedTenant {
        id: Uuid::new_v4(),
        name: "Seeded Workspace".to_owned(),
        slug: format!("seed-account-{}", owner.simple()),
        plan: "starter".to_owned(),
        owner_user_id: owner,
        created_at: now,
        updated_at: now,
    }
}

/// Two runs creating one account race between their existence check and
/// the insert. The one that loses writes nothing: the account keeps the
/// password the winner set, and no tenant is left without its owner.
#[tokio::test]
async fn creating_an_account_at_a_taken_email_changes_nothing() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let first = SeedDemoUser {
        password_hash: "first-run-hash".to_owned(),
        ..seed_demo_user("active")
    };
    let first_tenant = account_tenant(first.id);
    assert!(
        repos
            .seeder
            .seed_create_account(&first, &first_tenant)
            .await
            .unwrap(),
        "the first run creates the account"
    );
    let second = SeedDemoUser {
        id: Uuid::new_v4(),
        email: first.email.clone(),
        password_hash: "second-run-hash".to_owned(),
        ..seed_demo_user("active")
    };
    let second_tenant = account_tenant(second.id);
    let created = repos
        .seeder
        .seed_create_account(&second, &second_tenant)
        .await
        .unwrap();

    let stored = repos
        .users
        .get_by_email(&first.email)
        .await
        .unwrap()
        .expect("the account reads back");
    assert_eq!(
        (stored.id, stored.password_hash.as_str()),
        (first.id, "first-run-hash"),
        "the account keeps the first run's id and password"
    );
    assert!(
        repos
            .tenants
            .get_by_slug(&second_tenant.slug)
            .await
            .is_err(),
        "the losing run leaves no tenant behind"
    );
    assert!(!created, "the losing run is told the email is taken");
    assert_eq!(
        repos
            .tenants
            .get_by_slug(&first_tenant.slug)
            .await
            .unwrap()
            .id,
        TenantId::from_uuid(first_tenant.id),
        "the account owns the tenant the first run made"
    );
}

/// The email a racing run stored, in the case it came in: only the
/// case-insensitive unique index (`idx_users_email_lower`) tells it from the
/// losing run's, as on PostgreSQL a concurrent insert of the same normalized
/// email meets that index, not the `email` constraint, first.
async fn store_email_upper(db: &Database, user: Uuid) {
    let sql = "UPDATE users SET email = upper(email) WHERE id = $1";
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query(sql)
                .bind(user.to_string())
                .execute(sqlite.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => {
            sqlx::query(sql)
                .bind(user)
                .execute(pg.pool())
                .await
                .unwrap();
        }
    }
}

/// The losing run of a race is told the email is taken whichever unique
/// index catches it: an account held at the same email in another case
/// fails the case-insensitive index, not the `email` constraint, and the
/// run still writes nothing and answers `false` rather than erroring.
#[tokio::test]
async fn an_account_held_in_another_case_is_taken_not_an_error() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let first = seed_demo_user("active");
    assert!(
        repos
            .seeder
            .seed_create_account(&first, &account_tenant(first.id))
            .await
            .unwrap(),
        "the first account is created"
    );
    store_email_upper(&db, first.id).await;
    let second = SeedDemoUser {
        id: Uuid::new_v4(),
        email: first.email.clone(),
        ..seed_demo_user("active")
    };
    let second_tenant = account_tenant(second.id);
    let created = repos
        .seeder
        .seed_create_account(&second, &second_tenant)
        .await
        .expect("a taken email is an answer, not an error");
    assert!(!created, "the losing run is told the email is taken");
    assert!(
        repos
            .tenants
            .get_by_slug(&second_tenant.slug)
            .await
            .is_err(),
        "the losing run leaves no tenant behind"
    );
}
