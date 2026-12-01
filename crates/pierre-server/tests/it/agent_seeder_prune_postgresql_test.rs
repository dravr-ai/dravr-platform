// ABOUTME: PostgreSQL-lane test for the agent seeder's prune pass — the listing query is a separate statement
// ABOUTME: A tenant_id cast or a boolean literal wrong on PG hides on SQLite, so the deletion is proven on both
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `PostgreSQL` agent-seeder prune test.
//
// This `//!` must precede the crate-level `#![cfg]`: when the feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so without
// a surviving crate doc the command-line `-D warnings` trips `missing_docs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "postgresql")]

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::ErrorCode;
use pierre_core::models::agents::Agent;
use pierre_core::models::groups::{GroupDigestMode, GroupRespondMode, UpdateGroupRequest};
use pierre_core::models::{
    AgentCategory, AgentVisibility, CoachingGroup, CreateSystemAgentRequest, TenantId,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::AgentHandOver;
use pierre_database::RepositoryRegistry;
use pierre_seeders::agents::{self, SeedArgs};
use pierre_seeders::bootstrap::{self, SeedArgs as BootstrapArgs};
use pierre_test_support::db::create_test_db;
use tempfile::TempDir;
use tokio::time;
use uuid::Uuid;

const KEPT: &str = "kept-coach";
const RETIRED: &str = "retired-coach";

fn write_agent(checkout: &Path, slug: &str, replaces: Option<&str>) {
    write_tagged_agent(checkout, slug, replaces, "prune");
}

/// [`write_agent`] under the one tag `tag`.
fn write_tagged_agent(checkout: &Path, slug: &str, replaces: Option<&str>, tag: &str) {
    let dir = checkout.join("mobility").join(slug);
    fs::create_dir_all(&dir).unwrap();
    let replaces = replaces.map_or_else(String::new, |r| format!("replaces: [{r}]\n"));
    fs::write(
        dir.join("en.md"),
        format!(
            "---\nname: {slug}\ntitle: {slug} title\ncategory: mobility\ntags: [{tag}]\n\
             prerequisites:\n  providers: []\n  min_activities: 0\n  activity_types: []\n\
             visibility: tenant\n{replaces}---\n\n## Purpose\nA coach that exercises the prune pass.\n\n\
             ## Instructions\nYou are {slug}. Say so.\n"
        ),
    )
    .unwrap();
}

async fn seed(repos: &RepositoryRegistry, checkout: &Path) -> bool {
    agents::run(
        SeedArgs {
            agents_dir: checkout.to_path_buf(),
            dry_run: false,
        },
        repos,
    )
    .await
    .is_ok()
}

async fn agent_id(repos: &RepositoryRegistry, slug: &str, tenant: TenantId) -> Option<String> {
    repos
        .seeder
        .seed_find_agent_by_slug(slug, &tenant.to_string())
        .await
        .unwrap()
        .map(|(id, _)| id)
}

/// The prune listing casts `tenant_id` to UUID and compares `is_system` to a
/// boolean — both PG-only spellings. Prove the retired agent goes, the kept one
/// stays, and an admin-authored system agent in the same tenant is untouched.
#[tokio::test]
async fn test_pg_retired_catalogue_agent_is_deleted_and_others_survive() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    bootstrap::run(
        BootstrapArgs {
            admin_email: "admin@dravr.ai".to_owned(),
            admin_password: "AdminPass123!".to_owned(),
            demo_password: None,
        },
        repos,
    )
    .await
    .unwrap();
    let admin = repos
        .seeder
        .seed_get_admin_user()
        .await
        .unwrap()
        .expect("bootstrap seeds an admin on PG");
    let tenant = TenantId::parse_str(
        &repos
            .seeder
            .seed_get_user_tenant(admin.id)
            .await
            .unwrap()
            .expect("the admin has a tenant"),
    )
    .unwrap();
    let admin_coach = repos
        .agents
        .create_system_agent(
            admin.id,
            tenant,
            &CreateSystemAgentRequest {
                title: "Console coach".to_owned(),
                description: None,
                system_prompt: "You were written in the admin console.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                visibility: AgentVisibility::Tenant,
            },
        )
        .await
        .unwrap();

    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(repos, checkout.path()).await);
    let kept = agent_id(repos, KEPT, tenant)
        .await
        .expect("the kept coach is seeded on PG");
    let retired = agent_id(repos, RETIRED, tenant)
        .await
        .expect("the retired coach is seeded on PG while its file exists");
    assert!(
        repos
            .store_listings
            .get_listing(&retired)
            .await
            .unwrap()
            .is_some(),
        "a seeded coach is published to the store on PG"
    );

    fs::remove_dir_all(checkout.path().join("mobility").join(RETIRED)).unwrap();
    assert!(seed(repos, checkout.path()).await);

    assert_eq!(
        agent_id(repos, RETIRED, tenant).await,
        None,
        "the retired coach is deleted on PG once its directory is gone"
    );
    assert!(
        repos
            .store_listings
            .get_listing(&retired)
            .await
            .unwrap()
            .is_none(),
        "its store listing cascades on PG"
    );
    assert_eq!(
        agent_id(repos, KEPT, tenant).await.as_deref(),
        Some(kept.as_str()),
        "the surviving coach keeps its row on PG"
    );
    assert!(
        repos
            .agents
            .get_system_agent(&admin_coach.id.to_string(), tenant)
            .await
            .unwrap()
            .is_some(),
        "an admin-authored system agent survives the prune on PG"
    );
}

/// The re-point statements and the group FK are exercised on PG.
///
/// A merged agent hands its conversation and group to the successor, and a
/// group bound to an agent with no successor blocks the delete rather than
/// dangling.
#[tokio::test]
async fn test_pg_merged_agent_hands_over_and_orphan_group_blocks() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    bootstrap::run(
        BootstrapArgs {
            admin_email: "admin@dravr.ai".to_owned(),
            admin_password: "AdminPass123!".to_owned(),
            demo_password: None,
        },
        repos,
    )
    .await
    .unwrap();
    let admin = repos
        .seeder
        .seed_get_admin_user()
        .await
        .unwrap()
        .expect("bootstrap seeds an admin on PG");
    let tenant = TenantId::parse_str(
        &repos
            .seeder
            .seed_get_user_tenant(admin.id)
            .await
            .unwrap()
            .expect("the admin has a tenant"),
    )
    .unwrap();

    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    write_agent(checkout.path(), "orphaned-coach", None);
    assert!(seed(repos, checkout.path()).await);
    let kept = agent_id(repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(repos, RETIRED, tenant).await.unwrap();
    let orphaned = agent_id(repos, "orphaned-coach", tenant).await.unwrap();

    let conversation = repos
        .chat
        .create_conversation(
            &admin.id.to_string(),
            tenant,
            "Prune",
            "test-model",
            Some(&retired),
            None,
        )
        .await
        .unwrap()
        .id;
    let now = Timestamp::now();
    let group_for = |agent: &str| CoachingGroup {
        id: Uuid::new_v4(),
        tenant_id: tenant.to_string(),
        name: format!("group of {agent}"),
        description: None,
        agent_id: agent.to_owned(),
        owner_id: admin.id,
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
    };
    let orphan_conversation = repos
        .chat
        .create_conversation(
            &admin.id.to_string(),
            tenant,
            "Orphan",
            "test-model",
            Some(&orphaned),
            None,
        )
        .await
        .unwrap()
        .id;
    let merged_group = repos
        .groups
        .create_group(tenant, &group_for(&retired))
        .await
        .unwrap()
        .id;
    let orphan_group = repos
        .groups
        .create_group(tenant, &group_for(&orphaned))
        .await
        .unwrap()
        .id;

    write_agent(checkout.path(), KEPT, Some(RETIRED));
    fs::remove_dir_all(checkout.path().join("mobility").join(RETIRED)).unwrap();
    fs::remove_dir_all(checkout.path().join("mobility").join("orphaned-coach")).unwrap();
    assert!(
        !seed(repos, checkout.path()).await,
        "the orphaned group's blocked delete is reported"
    );

    assert_eq!(
        agent_id(repos, RETIRED, tenant).await,
        None,
        "the merged coach is gone on PG"
    );
    assert_eq!(
        repos
            .chat
            .get_conversation(&conversation, &admin.id.to_string(), tenant)
            .await
            .unwrap()
            .expect("the conversation survives")
            .agent_id
            .as_deref(),
        Some(kept.as_str()),
        "the conversation continues with the successor on PG"
    );
    assert_eq!(
        repos
            .groups
            .get_group(&merged_group.to_string(), tenant)
            .await
            .unwrap()
            .expect("the merged group survives")
            .agent_id,
        kept,
        "the group continues with the successor on PG"
    );
    assert_eq!(
        agent_id(repos, "orphaned-coach", tenant).await.as_deref(),
        Some(orphaned.as_str()),
        "a coach a group still needs stays on PG"
    );
    assert_eq!(
        repos
            .chat
            .get_conversation(&orphan_conversation, &admin.id.to_string(), tenant)
            .await
            .unwrap()
            .expect("the orphan's conversation survives")
            .agent_id
            .as_deref(),
        Some(orphaned.as_str()),
        "a blocked retirement detaches nothing on PG"
    );
    assert_eq!(
        repos
            .groups
            .get_group(&orphan_group.to_string(), tenant)
            .await
            .unwrap()
            .expect("the orphan group survives")
            .agent_id,
        orphaned
    );
}

/// The hand-over's audience rules on PG: a coach-facing successor is refused
/// while a group runs the retired agent, with nothing moved, and takes neither
/// a room, nor an athlete's thread or selection, once none does.
#[tokio::test]
async fn test_pg_coach_facing_successor_takes_no_room_and_no_athletes_reference() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    bootstrap::run(
        BootstrapArgs {
            admin_email: "admin@dravr.ai".to_owned(),
            admin_password: "AdminPass123!".to_owned(),
            demo_password: None,
        },
        repos,
    )
    .await
    .unwrap();
    let athlete = repos
        .seeder
        .seed_get_admin_user()
        .await
        .unwrap()
        .expect("bootstrap seeds an admin on PG")
        .id;
    let tenant = TenantId::parse_str(
        &repos
            .seeder
            .seed_get_user_tenant(athlete)
            .await
            .unwrap()
            .expect("the admin has a tenant"),
    )
    .unwrap();
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    write_tagged_agent(
        checkout.path(),
        "coach-tool-agent",
        None,
        Agent::COACH_TOOL_TAG,
    );
    assert!(seed(repos, checkout.path()).await);
    let kept = agent_id(repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(repos, RETIRED, tenant).await.unwrap();
    let now = Timestamp::now();
    let group = repos
        .groups
        .create_group(
            tenant,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: tenant.to_string(),
                name: "Prune group".to_owned(),
                description: None,
                agent_id: retired.clone(),
                owner_id: athlete,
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
            },
        )
        .await
        .unwrap()
        .id
        .to_string();
    let mut held = Vec::new();
    for room in [None, Some(group.as_str())] {
        held.push(
            repos
                .chat
                .create_conversation(
                    &athlete.to_string(),
                    tenant,
                    "Prune",
                    "test-model",
                    Some(&retired),
                    room,
                )
                .await
                .unwrap()
                .id,
        );
    }
    repos
        .tenants
        .set_selected_agent(tenant, athlete, Some(&retired))
        .await
        .unwrap();

    write_tagged_agent(
        checkout.path(),
        "coach-tool-agent",
        Some(RETIRED),
        Agent::COACH_TOOL_TAG,
    );
    fs::remove_dir_all(checkout.path().join("mobility").join(RETIRED)).unwrap();
    assert!(
        !seed(repos, checkout.path()).await,
        "the refused retirement is reported on PG"
    );
    for id in &held {
        assert_eq!(
            repos
                .chat
                .get_conversation(id, &athlete.to_string(), tenant)
                .await
                .unwrap()
                .expect("the conversation survives")
                .agent_id
                .as_deref(),
            Some(retired.as_str()),
            "a refused retirement moves nothing on PG"
        );
    }

    let request: UpdateGroupRequest =
        serde_json::from_value(serde_json::json!({ "agent_id": kept })).unwrap();
    repos
        .groups
        .update_group(&group, tenant, &request, None)
        .await
        .unwrap()
        .expect("the group exists");
    assert!(seed(repos, checkout.path()).await);
    assert_eq!(agent_id(repos, RETIRED, tenant).await, None);
    for id in &held {
        assert_eq!(
            repos
                .chat
                .get_conversation(id, &athlete.to_string(), tenant)
                .await
                .unwrap()
                .expect("the conversation survives")
                .agent_id,
            None,
            "no room and no athlete's thread runs a coach-facing agent on PG"
        );
    }
    assert_eq!(
        repos
            .tenants
            .get_selected_agent(tenant, athlete)
            .await
            .unwrap(),
        None,
        "no athlete's selection moves to a coach-facing agent on PG"
    );
}

/// The re-seed's coach-facing guard on PG, whose row lock and transaction are
/// spelled apart from `SQLite`'s (carnet#1931): refused with nothing written
/// while a group runs the agent, and once none does it lands and unbinds the
/// rooms it answers.
#[tokio::test]
async fn test_pg_reseed_never_puts_a_coach_tool_in_front_of_a_group() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    bootstrap::run(
        BootstrapArgs {
            admin_email: "admin@dravr.ai".to_owned(),
            admin_password: "AdminPass123!".to_owned(),
            demo_password: None,
        },
        repos,
    )
    .await
    .unwrap();
    let admin = repos
        .seeder
        .seed_get_admin_user()
        .await
        .unwrap()
        .expect("bootstrap seeds an admin on PG")
        .id;
    let tenant = TenantId::parse_str(
        &repos
            .seeder
            .seed_get_user_tenant(admin)
            .await
            .unwrap()
            .expect("the admin has a tenant"),
    )
    .unwrap();
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(repos, checkout.path()).await);
    let kept = agent_id(repos, KEPT, tenant).await.unwrap();
    let retagged = agent_id(repos, RETIRED, tenant).await.unwrap();
    let now = Timestamp::now();
    let group = repos
        .groups
        .create_group(
            tenant,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: tenant.to_string(),
                name: "Reseed group".to_owned(),
                description: None,
                agent_id: retagged.clone(),
                owner_id: admin,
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
            },
        )
        .await
        .unwrap()
        .id
        .to_string();

    write_tagged_agent(checkout.path(), RETIRED, None, Agent::COACH_TOOL_TAG);
    assert!(
        !seed(repos, checkout.path()).await,
        "the refused update is reported on PG"
    );
    let stored = repos
        .agents
        .get_by_id(&retagged, admin, tenant)
        .await
        .unwrap()
        .expect("the agent is still there");
    assert_eq!(stored.tags, vec!["prune".to_owned()]);

    let request: UpdateGroupRequest =
        serde_json::from_value(serde_json::json!({ "agent_id": kept })).unwrap();
    repos
        .groups
        .update_group(&group, tenant, &request, None)
        .await
        .unwrap()
        .expect("the group exists");
    // Bound after the group moved, which would have unbound it.
    let room = repos
        .chat
        .create_conversation(
            &admin.to_string(),
            tenant,
            "Reseed",
            "test-model",
            Some(&retagged),
            Some(&group),
        )
        .await
        .unwrap()
        .id;
    assert!(seed(repos, checkout.path()).await);
    let stored = repos
        .agents
        .get_by_id(&retagged, admin, tenant)
        .await
        .unwrap()
        .expect("the agent is still there");
    assert!(stored.is_coach_facing(), "{:?}", stored.tags);
    assert_eq!(
        repos
            .chat
            .get_conversation(&room, &admin.to_string(), tenant)
            .await
            .unwrap()
            .expect("the conversation survives")
            .agent_id,
        None,
        "no room is answered by a coach tool on PG"
    );
}

/// The successor becomes a coach tool while the hand-over runs. The hand-over
/// holds it before its first statement asks, so it waits for the edit and is
/// refused whole, instead of moving the group onto what the edit leaves.
#[tokio::test]
async fn test_pg_hand_over_waits_for_the_edit_of_its_successor() {
    let db = create_test_db().await.unwrap();
    let repos = Arc::clone(db.repositories());
    bootstrap::run(
        BootstrapArgs {
            admin_email: "admin@dravr.ai".to_owned(),
            admin_password: "AdminPass123!".to_owned(),
            demo_password: None,
        },
        &repos,
    )
    .await
    .unwrap();
    let admin = repos
        .seeder
        .seed_get_admin_user()
        .await
        .unwrap()
        .expect("bootstrap seeds an admin on PG")
        .id;
    let tenant = TenantId::parse_str(
        &repos
            .seeder
            .seed_get_user_tenant(admin)
            .await
            .unwrap()
            .expect("the admin has a tenant"),
    )
    .unwrap();
    let checkout = TempDir::new().unwrap();
    write_agent(checkout.path(), KEPT, None);
    write_agent(checkout.path(), RETIRED, None);
    assert!(seed(&repos, checkout.path()).await);
    let kept = agent_id(&repos, KEPT, tenant).await.unwrap();
    let retired = agent_id(&repos, RETIRED, tenant).await.unwrap();
    let now = Timestamp::now();
    let group = repos
        .groups
        .create_group(
            tenant,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: tenant.to_string(),
                name: "Race group".to_owned(),
                description: None,
                agent_id: retired.clone(),
                owner_id: admin,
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
            },
        )
        .await
        .unwrap()
        .id
        .to_string();
    let DatabaseBackend::PostgreSQL(pg) = db.backend() else {
        panic!("this suite runs on PostgreSQL");
    };
    let mut edit = pg.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM agents WHERE id = $1 FOR UPDATE")
        .bind(&kept)
        .execute(&mut *edit)
        .await
        .unwrap();
    sqlx::query("UPDATE agents SET tags = '[\"coach-tool\"]' WHERE id = $1")
        .bind(&kept)
        .execute(&mut *edit)
        .await
        .unwrap();
    let handing_over = tokio::spawn({
        let (repos, kept, retired) = (Arc::clone(&repos), kept.clone(), retired.clone());
        async move {
            repos
                .seeder
                .seed_hand_over_agent(&AgentHandOver {
                    retired_id: &retired,
                    retired_slug: RETIRED,
                    successor_id: &kept,
                    successor_slug: KEPT,
                })
                .await
        }
    });
    time::sleep(Duration::from_millis(300)).await;
    edit.commit().await.unwrap();

    let refused = handing_over
        .await
        .unwrap()
        .expect_err("bug: the hand-over read the successor before the edit landed");
    assert_eq!(refused.code, ErrorCode::InvalidInput, "{refused}");
    let held = repos
        .groups
        .get_group(&group, tenant)
        .await
        .unwrap()
        .expect("the group exists");
    assert_eq!(held.agent_id, retired, "bug: a refused hand-over moved it");
}
