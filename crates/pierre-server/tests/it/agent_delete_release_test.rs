// ABOUTME: Deleting an agent lets go of what runs on it: conversations follow their group or the origin, groups move or refuse
// ABOUTME: The owner's delete, the system-agent delete and an edit making an agent coach-facing, on the lane's engine
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1923 and carnet#1924. An owner may always delete a private agent:
//! the groups running it, of any tenant and archived ones included, move to
//! its origin when they may run it, else to the deployment's default, the
//! first athlete-facing system agent. With no such agent the delete is
//! refused and nothing moves. A system agent never moves a group: an admin
//! chooses where it goes first. What is handed to an origin goes only to
//! people who can read it, and an agent a group runs never becomes
//! coach-facing under it (carnet#910).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers::axum_test::AxumTestRequest;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::ErrorCode;
use pierre_core::models::agents::{
    first_athlete_facing, Agent, AgentCategory, AgentVisibility, CreateAgentRequest,
    CreateSystemAgentRequest, UpdateAgentRequest,
};
use pierre_core::models::groups::{GroupDigestMode, GroupRespondMode, UpdateGroupRequest};
use pierre_core::models::{CoachingGroup, ConversationSubject, TenantId, User};
use pierre_core::permissions::UserRole;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::NewSubjectConversation;
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_agents::{build_agents_admin_router, build_agents_router};
use pierre_test_support::db::create_concurrent_test_db;
use serde_json::json;
use tokio::time;
use uuid::Uuid;

/// Two users of two tenants: the owner whose agent is deleted, and a member
/// of the group it runs, who acts from their own tenant.
struct World {
    repos: Arc<RepositoryRegistry>,
    owner: Uuid,
    owner_tenant: TenantId,
    member: Uuid,
    member_tenant: TenantId,
}

async fn user(database: &Database, label: &str) -> (Uuid, TenantId) {
    let (user_id, _user, tenant_id) = common::create_test_user_with_plan(
        database,
        &format!("{label}-{}@release.test", Uuid::new_v4()),
        "starter",
    )
    .await
    .unwrap();
    (user_id, tenant_id)
}

async fn world() -> World {
    let database = common::create_test_database().await.unwrap();
    let (owner, owner_tenant) = user(&database, "owner").await;
    let (member, member_tenant) = user(&database, "member").await;
    World {
        repos: Arc::clone(database.repositories()),
        owner,
        owner_tenant,
        member,
        member_tenant,
    }
}

async fn own_agent(
    repos: &RepositoryRegistry,
    owner: Uuid,
    tenant: TenantId,
    title: &str,
) -> String {
    let request: CreateAgentRequest = serde_json::from_value(json!({
        "title": title,
        "system_prompt": "You coach.",
        "category": "training",
        "tags": ["own"],
    }))
    .unwrap();
    repos
        .agents
        .create(owner, tenant, &request)
        .await
        .unwrap()
        .id
        .to_string()
}

async fn system_agent(
    repos: &RepositoryRegistry,
    admin: Uuid,
    tenant: TenantId,
    title: &str,
    tags: &[&str],
) -> String {
    repos
        .agents
        .create_system_agent(
            admin,
            tenant,
            &CreateSystemAgentRequest {
                title: title.to_owned(),
                description: None,
                system_prompt: "You coach everyone.".to_owned(),
                category: AgentCategory::Training,
                tags: tags.iter().map(|&tag| tag.to_owned()).collect(),
                visibility: AgentVisibility::Tenant,
                sample_prompts: vec![],
            },
        )
        .await
        .unwrap()
        .id
        .to_string()
}

async fn group(repos: &RepositoryRegistry, owner: Uuid, tenant: TenantId, agent: &str) -> Uuid {
    let now = Timestamp::now();
    repos
        .groups
        .create_group(
            tenant,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: tenant.to_string(),
                name: "Release crew".to_owned(),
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
            },
        )
        .await
        .unwrap()
        .id
}

async fn group_agent(repos: &RepositoryRegistry, id: Uuid, tenant: TenantId) -> String {
    repos
        .groups
        .get_group(&id.to_string(), tenant)
        .await
        .unwrap()
        .expect("the group survives the delete")
        .agent_id
}

/// A conversation of `user` on `agent`, in `group`'s room when one is given.
async fn conversation(
    repos: &RepositoryRegistry,
    user: Uuid,
    tenant: TenantId,
    agent: &str,
    group: Option<Uuid>,
) -> String {
    let group = group.map(|id| id.to_string());
    repos
        .chat
        .create_conversation(
            &user.to_string(),
            tenant,
            "Release",
            "test-model",
            Some(agent),
            group.as_deref(),
        )
        .await
        .unwrap()
        .id
}

async fn conversation_agent(
    repos: &RepositoryRegistry,
    id: &str,
    user: Uuid,
    tenant: TenantId,
) -> Option<String> {
    repos
        .chat
        .get_conversation(id, &user.to_string(), tenant)
        .await
        .unwrap()
        .expect("the conversation survives the delete")
        .agent_id
}

/// Put the member in the owner's tenant.
async fn as_tenant_mate(w: &World) {
    w.repos
        .users
        .update_tenant_id(w.member, w.owner_tenant)
        .await
        .unwrap();
}

/// Move a group to a system agent, which anyone may choose.
async fn move_group(repos: &RepositoryRegistry, id: Uuid, tenant: TenantId, agent: &str) {
    let request: UpdateGroupRequest = serde_json::from_value(json!({ "agent_id": agent })).unwrap();
    repos
        .groups
        .update_group(&id.to_string(), tenant, &request, None)
        .await
        .unwrap()
        .expect("the tenant holds the group");
}

fn retagged(tags: &[&str]) -> UpdateAgentRequest {
    serde_json::from_value(json!({ "tags": tags })).unwrap()
}

/// The agent a group with no choice of its own runs, as the delete reads it.
async fn default_agent(repos: &RepositoryRegistry) -> String {
    let catalogue = repos.agents.list_catalogue_system_agents().await.unwrap();
    first_athlete_facing(&catalogue)
        .expect("fixture precondition: an athlete-facing system agent")
        .id
        .to_string()
}

// ============================================================================
// The owner's delete
// ============================================================================

/// A private agent with no origin: its groups of any tenant, archived ones
/// included, move to the default. A room's conversation is left unbound, so it
/// answers with whatever its group runs, and a subject thread takes its
/// group's agent. The owner's own conversation, in no group, is detached.
#[tokio::test]
async fn an_owners_delete_moves_every_group_and_its_conversations_to_the_default() {
    let w = world().await;
    let default = system_agent(&w.repos, w.owner, w.owner_tenant, "Everyone", &[]).await;
    system_agent(
        &w.repos,
        w.owner,
        w.owner_tenant,
        "Newer coach tool",
        &[Agent::COACH_TOOL_TAG],
    )
    .await;
    let agent = own_agent(&w.repos, w.owner, w.owner_tenant, "Mine").await;
    let home = group(&w.repos, w.owner, w.owner_tenant, &agent).await;
    assert!(w
        .repos
        .agents
        .assign_agent(&agent, w.member, w.owner)
        .await
        .unwrap());
    let away = group(&w.repos, w.member, w.member_tenant, &agent).await;
    let archived = group(&w.repos, w.owner, w.owner_tenant, &agent).await;
    assert!(w
        .repos
        .groups
        .delete_group(&archived.to_string(), w.owner_tenant)
        .await
        .unwrap());
    let room = conversation(&w.repos, w.member, w.member_tenant, &agent, Some(away)).await;
    let alone = conversation(&w.repos, w.owner, w.owner_tenant, &agent, None).await;
    let owner_key = w.owner.to_string();
    let subject = w
        .repos
        .chat
        .open_subject_conversation(&NewSubjectConversation {
            user_id: &owner_key,
            tenant_id: w.owner_tenant,
            title: "About the member",
            model: "test-model",
            agent_id: &agent,
            subject: ConversationSubject {
                athlete_user_id: w.member,
                group_id: home,
            },
        })
        .await
        .unwrap()
        .conversation
        .id;

    assert!(w
        .repos
        .agents
        .delete(&agent, w.owner, w.owner_tenant)
        .await
        .unwrap());

    for (id, tenant) in [
        (home, w.owner_tenant),
        (away, w.member_tenant),
        (archived, w.owner_tenant),
    ] {
        assert_eq!(
            group_agent(&w.repos, id, tenant).await,
            default,
            "bug: a group of the deleted agent does not run the default"
        );
    }
    assert_eq!(
        conversation_agent(&w.repos, &room, w.member, w.member_tenant).await,
        None,
        "bug: the room's conversation is pinned to one agent instead of its group's"
    );
    assert_eq!(
        conversation_agent(&w.repos, &subject, w.owner, w.owner_tenant).await,
        Some(default),
        "bug: the coach's thread does not run its group's agent"
    );
    assert_eq!(
        conversation_agent(&w.repos, &alone, w.owner, w.owner_tenant).await,
        None,
        "bug: a conversation in no group was given an agent nobody chose"
    );
}

/// A fork's group takes the origin it may run before the default.
#[tokio::test]
async fn a_forks_group_prefers_its_origin_to_the_default() {
    let w = world().await;
    let first = system_agent(&w.repos, w.owner, w.owner_tenant, "First", &[]).await;
    let second = system_agent(&w.repos, w.owner, w.owner_tenant, "Second", &[]).await;
    let default = default_agent(&w.repos).await;
    // Whichever is not the default, so the two outcomes cannot be confused.
    let origin = if default == first { second } else { first };
    let copy = w
        .repos
        .agents
        .fork_agent(&origin, w.owner, w.owner_tenant)
        .await
        .unwrap()
        .id
        .to_string();
    let home = group(&w.repos, w.owner, w.owner_tenant, &copy).await;
    let room = conversation(&w.repos, w.owner, w.owner_tenant, &copy, Some(home)).await;

    assert!(w
        .repos
        .agents
        .delete(&copy, w.owner, w.owner_tenant)
        .await
        .unwrap());

    assert_eq!(
        group_agent(&w.repos, home, w.owner_tenant).await,
        origin,
        "bug: the group skipped the origin it may run"
    );
    assert_eq!(
        conversation_agent(&w.repos, &room, w.owner, w.owner_tenant).await,
        None,
        "bug: the room's conversation is pinned to one agent instead of its group's"
    );
}

/// With only coach tools in the catalogue there is nothing a group may run:
/// the delete is refused and the group, its room and the owner's own
/// conversation stay on the agent.
#[tokio::test]
async fn with_no_athlete_facing_system_agent_the_delete_is_refused_and_nothing_moves() {
    let w = world().await;
    system_agent(
        &w.repos,
        w.owner,
        w.owner_tenant,
        "Coach tool",
        &[Agent::COACH_TOOL_TAG],
    )
    .await;
    let agent = own_agent(&w.repos, w.owner, w.owner_tenant, "Mine").await;
    let home = group(&w.repos, w.owner, w.owner_tenant, &agent).await;
    let room = conversation(&w.repos, w.owner, w.owner_tenant, &agent, Some(home)).await;
    let alone = conversation(&w.repos, w.owner, w.owner_tenant, &agent, None).await;

    let refused = w
        .repos
        .agents
        .delete(&agent, w.owner, w.owner_tenant)
        .await
        .expect_err("a group would be left without an agent");
    assert_eq!(refused.code, ErrorCode::InvalidInput);

    assert!(
        w.repos
            .agents
            .get_by_id(&agent, w.owner, w.owner_tenant)
            .await
            .unwrap()
            .is_some(),
        "bug: the refused delete removed the agent"
    );
    assert_eq!(group_agent(&w.repos, home, w.owner_tenant).await, agent);
    for id in [&room, &alone] {
        assert_eq!(
            conversation_agent(&w.repos, id, w.owner, w.owner_tenant).await,
            Some(agent.clone()),
            "bug: the refused delete moved a conversation"
        );
    }
}

/// A room whose group runs another agent, where the owner chose their copy of
/// a coach tool: the copy's origin takes the owner's own conversation and
/// never the room's, which the group's athletes read.
#[tokio::test]
async fn a_room_row_never_lands_on_a_coach_facing_origin() {
    let w = world().await;
    let house = system_agent(&w.repos, w.owner, w.owner_tenant, "Everyone", &[]).await;
    let coach_tool = system_agent(
        &w.repos,
        w.owner,
        w.owner_tenant,
        "Coach tool",
        &[Agent::COACH_TOOL_TAG],
    )
    .await;
    let copy = w
        .repos
        .agents
        .fork_agent(&coach_tool, w.owner, w.owner_tenant)
        .await
        .unwrap()
        .id
        .to_string();
    let home = group(&w.repos, w.owner, w.owner_tenant, &house).await;
    let room = conversation(&w.repos, w.owner, w.owner_tenant, &copy, Some(home)).await;
    let alone = conversation(&w.repos, w.owner, w.owner_tenant, &copy, None).await;

    assert!(w
        .repos
        .agents
        .delete(&copy, w.owner, w.owner_tenant)
        .await
        .unwrap());

    assert_eq!(
        conversation_agent(&w.repos, &room, w.owner, w.owner_tenant).await,
        None,
        "bug: a room's conversation landed on a coach-facing agent"
    );
    assert_eq!(
        conversation_agent(&w.repos, &alone, w.owner, w.owner_tenant).await,
        Some(coach_tool),
        "bug: the owner's own conversation lost its origin"
    );
    assert_eq!(
        group_agent(&w.repos, home, w.owner_tenant).await,
        house,
        "bug: a group the copy never ran was moved"
    );
}

/// The origin is a tenant-mate's private agent, which the member was once
/// assigned: forking it moved their membership onto the copy, so they can no
/// longer read it. Deleting the copy hands it nothing: the member's own
/// conversation is detached and their group runs the default.
#[tokio::test]
async fn a_copy_hands_nothing_to_an_origin_its_owner_cannot_read() {
    let w = world().await;
    as_tenant_mate(&w).await;
    let default = system_agent(&w.repos, w.owner, w.owner_tenant, "Everyone", &[]).await;
    let private = own_agent(&w.repos, w.owner, w.owner_tenant, "Private").await;
    assert!(w
        .repos
        .agents
        .assign_agent(&private, w.member, w.owner)
        .await
        .unwrap());
    let copy = w
        .repos
        .agents
        .fork_agent(&private, w.member, w.owner_tenant)
        .await
        .unwrap()
        .id
        .to_string();
    assert!(
        w.repos
            .agents
            .get_by_id(&private, w.member, w.owner_tenant)
            .await
            .unwrap()
            .is_none(),
        "fixture precondition: the fork took the membership with it"
    );
    let home = group(&w.repos, w.member, w.owner_tenant, &copy).await;
    let room = conversation(&w.repos, w.member, w.owner_tenant, &copy, Some(home)).await;
    let alone = conversation(&w.repos, w.member, w.owner_tenant, &copy, None).await;

    assert!(w
        .repos
        .agents
        .delete(&copy, w.member, w.owner_tenant)
        .await
        .unwrap());

    assert_eq!(
        group_agent(&w.repos, home, w.owner_tenant).await,
        default,
        "bug: the group runs an agent private to someone else"
    );
    for id in [&room, &alone] {
        assert_eq!(
            conversation_agent(&w.repos, id, w.member, w.owner_tenant).await,
            None,
            "bug: a conversation runs an agent private to someone else"
        );
    }
}

/// The origin was published, installed as a copy by a tenant-mate, then
/// unpublished. Uninstalling the copy detaches and falls to the default all
/// the same, and the origin's listing still gets its install back.
#[tokio::test]
async fn an_unpublished_origin_takes_nothing_and_gets_its_install_back() {
    let w = world().await;
    as_tenant_mate(&w).await;
    let default = system_agent(&w.repos, w.owner, w.owner_tenant, "Everyone", &[]).await;
    let origin = own_agent(&w.repos, w.owner, w.owner_tenant, "Offered").await;
    let listings = &w.repos.store_listings;
    listings
        .submit_for_review(&origin, w.owner, w.owner_tenant)
        .await
        .unwrap();
    listings
        .approve_agent(&origin, w.owner_tenant, Some(w.owner))
        .await
        .unwrap();
    let copy = listings
        .install_from_store(&origin, w.member, w.owner_tenant)
        .await
        .unwrap()
        .id
        .to_string();
    let home = group(&w.repos, w.member, w.owner_tenant, &copy).await;
    let alone = conversation(&w.repos, w.member, w.owner_tenant, &copy, None).await;
    let unpublished = listings
        .unpublish_agent(&origin, w.owner_tenant)
        .await
        .unwrap();
    assert_eq!(
        unpublished.listing.install_count, 1,
        "fixture precondition: the copy counted as an install"
    );

    assert_eq!(
        listings
            .uninstall_agent(&copy, w.member, w.owner_tenant)
            .await
            .unwrap(),
        origin
    );

    assert_eq!(
        group_agent(&w.repos, home, w.owner_tenant).await,
        default,
        "bug: the group runs an agent nobody offers any more"
    );
    assert_eq!(
        conversation_agent(&w.repos, &alone, w.member, w.owner_tenant).await,
        None,
        "bug: a conversation runs an agent nobody offers any more"
    );
    let listing = listings
        .get_listing(&origin)
        .await
        .unwrap()
        .expect("the origin keeps its listing");
    assert_eq!(
        listing.install_count, 0,
        "bug: the install was not counted back"
    );
}

/// An origin the deleting owner can read takes what is theirs, and only that:
/// another person's group and conversation on the copy, who cannot read the
/// origin, go to the default and are detached.
#[tokio::test]
async fn a_readable_private_origin_takes_only_what_belongs_to_its_readers() {
    let w = world().await;
    as_tenant_mate(&w).await;
    let default = system_agent(&w.repos, w.owner, w.owner_tenant, "Everyone", &[]).await;
    let private = own_agent(&w.repos, w.owner, w.owner_tenant, "Private").await;
    let assign = || w.repos.agents.assign_agent(&private, w.member, w.owner);
    assert!(assign().await.unwrap());
    let copy = w
        .repos
        .agents
        .fork_agent(&private, w.member, w.owner_tenant)
        .await
        .unwrap()
        .id
        .to_string();
    assert!(assign().await.unwrap(), "the origin is readable again");
    let other = w
        .repos
        .users
        .create(&User::new(
            format!("other-{}@release.test", Uuid::new_v4()),
            "hash".to_owned(),
            None,
        ))
        .await
        .unwrap();
    w.repos
        .users
        .update_tenant_id(other, w.owner_tenant)
        .await
        .unwrap();
    let mine = group(&w.repos, w.member, w.owner_tenant, &copy).await;
    assert!(w
        .repos
        .agents
        .assign_agent(&copy, other, w.member)
        .await
        .unwrap());
    let theirs = group(&w.repos, other, w.owner_tenant, &copy).await;
    let my_thread = conversation(&w.repos, w.member, w.owner_tenant, &copy, None).await;
    let their_thread = conversation(&w.repos, other, w.owner_tenant, &copy, None).await;

    assert!(w
        .repos
        .agents
        .delete(&copy, w.member, w.owner_tenant)
        .await
        .unwrap());

    assert_eq!(
        group_agent(&w.repos, mine, w.owner_tenant).await,
        private,
        "bug: the group skipped the origin its owner can read"
    );
    assert_eq!(
        conversation_agent(&w.repos, &my_thread, w.member, w.owner_tenant).await,
        Some(private),
        "bug: the conversation skipped the origin its owner can read"
    );
    assert_eq!(
        group_agent(&w.repos, theirs, w.owner_tenant).await,
        default,
        "bug: a group runs an agent its owner cannot read"
    );
    assert_eq!(
        conversation_agent(&w.repos, &their_thread, other, w.owner_tenant).await,
        None,
        "bug: a conversation runs an agent its owner cannot read"
    );
}

/// The admin who owns a system agent deletes it through their own agents: a
/// group running it refuses that too, however many agents it could move to.
#[tokio::test]
async fn an_owner_deleting_a_system_agent_a_group_runs_is_refused() {
    let w = world().await;
    system_agent(&w.repos, w.owner, w.owner_tenant, "Another", &[]).await;
    let agent = system_agent(&w.repos, w.owner, w.owner_tenant, "Shared", &[]).await;
    let away = group(&w.repos, w.member, w.member_tenant, &agent).await;

    let refused = w
        .repos
        .agents
        .delete(&agent, w.owner, w.owner_tenant)
        .await
        .expect_err("a group runs the system agent");
    assert_eq!(refused.code, ErrorCode::InvalidInput);
    assert_eq!(group_agent(&w.repos, away, w.member_tenant).await, agent);
}

// ============================================================================
// The system-agent delete
// ============================================================================

/// Conversations alone never block it: those of every tenant are detached,
/// a selection of the agent is cleared and a fork of it loses its origin.
#[tokio::test]
async fn a_system_agent_only_conversations_run_is_deleted_and_detached() {
    let w = world().await;
    let agent = system_agent(&w.repos, w.owner, w.owner_tenant, "Shared", &[]).await;
    let home = conversation(&w.repos, w.owner, w.owner_tenant, &agent, None).await;
    let away = conversation(&w.repos, w.member, w.member_tenant, &agent, None).await;
    let copy = w
        .repos
        .agents
        .fork_agent(&agent, w.member, w.member_tenant)
        .await
        .unwrap()
        .id
        .to_string();
    assert!(w
        .repos
        .agents
        .activate_agent(&agent, w.owner, w.owner_tenant)
        .await
        .unwrap()
        .is_some());

    assert!(w
        .repos
        .agents
        .delete_system_agent(&agent, w.owner_tenant)
        .await
        .unwrap());

    assert_eq!(
        conversation_agent(&w.repos, &home, w.owner, w.owner_tenant).await,
        None
    );
    assert_eq!(
        conversation_agent(&w.repos, &away, w.member, w.member_tenant).await,
        None
    );
    let fork = w
        .repos
        .agents
        .get_by_id(&copy, w.member, w.member_tenant)
        .await
        .unwrap()
        .expect("the member's copy outlives its origin");
    assert_eq!(fork.forked_from, None);
    assert!(
        w.repos
            .agents
            .get_active_agent(w.owner, w.owner_tenant)
            .await
            .unwrap()
            .is_none(),
        "bug: a selection still names the deleted agent"
    );
}

/// A group of another tenant running it refuses the delete, live or archived,
/// and the conversations on it stay: nothing was detached on the way.
#[tokio::test]
async fn a_system_agent_a_group_runs_is_refused_with_nothing_detached() {
    let w = world().await;
    system_agent(&w.repos, w.owner, w.owner_tenant, "Another", &[]).await;
    let agent = system_agent(&w.repos, w.owner, w.owner_tenant, "Shared", &[]).await;
    let away = group(&w.repos, w.member, w.member_tenant, &agent).await;
    let alone = conversation(&w.repos, w.owner, w.owner_tenant, &agent, None).await;

    for archived in [false, true] {
        if archived {
            assert!(w
                .repos
                .groups
                .delete_group(&away.to_string(), w.member_tenant)
                .await
                .unwrap());
        }
        let refused = w
            .repos
            .agents
            .delete_system_agent(&agent, w.owner_tenant)
            .await
            .expect_err("a group runs the system agent");
        assert_eq!(refused.code, ErrorCode::InvalidInput, "{refused}");
        assert_eq!(group_agent(&w.repos, away, w.member_tenant).await, agent);
        assert_eq!(
            conversation_agent(&w.repos, &alone, w.owner, w.owner_tenant).await,
            Some(agent.clone()),
            "bug: the refused delete detached a conversation"
        );
        assert!(
            w.repos
                .agents
                .get_system_agent(&agent, w.owner_tenant)
                .await
                .unwrap()
                .is_some(),
            "bug: the refused delete removed the agent"
        );
    }
}

/// The release is keyed by the agent id alone, so an id the admin's tenant
/// does not hold as a system agent answers "not found" before it runs.
#[tokio::test]
async fn a_system_delete_of_an_agent_the_tenant_does_not_hold_touches_nothing() {
    let w = world().await;
    let private = own_agent(&w.repos, w.member, w.member_tenant, "Mine").await;
    let foreign = system_agent(&w.repos, w.member, w.member_tenant, "Theirs", &[]).await;
    for agent in [&private, &foreign] {
        let held = group(&w.repos, w.member, w.member_tenant, agent).await;
        let alone = conversation(&w.repos, w.member, w.member_tenant, agent, None).await;
        assert!(!w
            .repos
            .agents
            .delete_system_agent(agent, w.owner_tenant)
            .await
            .unwrap());
        assert_eq!(&group_agent(&w.repos, held, w.member_tenant).await, agent);
        assert_eq!(
            conversation_agent(&w.repos, &alone, w.member, w.member_tenant)
                .await
                .as_ref(),
            Some(agent)
        );
    }
}

/// A conversation being put on the agent as it is deleted: the delete waits
/// for it and lets it go, instead of failing on it with a refusal about a
/// coaching group no one has.
#[tokio::test]
async fn a_delete_waits_for_a_conversation_being_put_on_the_agent() {
    const BIND_SQL: &str = "UPDATE chat_conversations SET agent_id = $1 WHERE id = $2";
    let database = create_concurrent_test_db().await.unwrap();
    let (owner, tenant) = user(&database, "racer").await;
    let repos = Arc::clone(database.repositories());
    let agent = own_agent(&repos, owner, tenant, "Mine").await;
    let thread = repos
        .chat
        .create_conversation(&owner.to_string(), tenant, "Race", "test-model", None, None)
        .await
        .unwrap()
        .id;
    let delete = {
        let (repos, agent) = (Arc::clone(&repos), agent.clone());
        async move { repos.agents.delete(&agent, owner, tenant).await }
    };

    // The binding is written and not yet committed while the delete runs.
    let deleting = match database.backend() {
        DatabaseBackend::SQLite(db) => {
            let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query(BIND_SQL)
                .bind(&agent)
                .bind(&thread)
                .execute(&mut *tx)
                .await
                .unwrap();
            let deleting = tokio::spawn(delete);
            time::sleep(Duration::from_millis(300)).await;
            tx.commit().await.unwrap();
            deleting
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            let mut tx = db.pool().begin().await.unwrap();
            sqlx::query(BIND_SQL)
                .bind(&agent)
                .bind(&thread)
                .execute(&mut *tx)
                .await
                .unwrap();
            let deleting = tokio::spawn(delete);
            time::sleep(Duration::from_millis(300)).await;
            tx.commit().await.unwrap();
            deleting
        }
    };

    assert!(
        deleting
            .await
            .unwrap()
            .expect("the delete waits instead of failing"),
        "bug: the agent was not deleted"
    );
    assert_eq!(
        conversation_agent(&repos, &thread, owner, tenant).await,
        None,
        "bug: the conversation names a deleted agent"
    );
}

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

/// The origin is deleted while its fork is: the fork's delete takes the origin
/// first, as the origin's own does, so it waits and finds it gone instead of
/// each waiting on the other's rows.
#[tokio::test]
async fn deleting_a_fork_waits_for_its_origins_delete() {
    let database = create_concurrent_test_db().await.unwrap();
    let (owner, tenant) = user(&database, "forker").await;
    let repos = Arc::clone(database.repositories());
    let origin = system_agent(&repos, owner, tenant, "Everyone", &[]).await;
    let copy = repos
        .agents
        .fork_agent(&origin, owner, tenant)
        .await
        .unwrap()
        .id
        .to_string();
    let thread = conversation(&repos, owner, tenant, &copy, None).await;
    let delete = {
        let (repos, copy) = (Arc::clone(&repos), copy.clone());
        async move { repos.agents.delete(&copy, owner, tenant).await }
    };

    let deleted = while_held(
        &database,
        &origin,
        &[],
        &["DELETE FROM agents WHERE id = $1"],
        delete,
    )
    .await;

    assert!(
        deleted.expect("the delete waits instead of failing"),
        "bug: the fork was not deleted"
    );
    assert_eq!(
        conversation_agent(&repos, &thread, owner, tenant).await,
        None,
        "bug: the conversation names a deleted agent"
    );
}

/// The agent the groups would go to becomes a coach tool while they move: the
/// fork's origin, then the deployment's default. The delete reads either only
/// once the edit has landed, so each group goes to the next agent its athletes
/// may be answered by.
#[tokio::test]
async fn a_delete_reads_where_its_groups_go_once_an_edit_of_it_lands() {
    const RETAG_SQL: &str = "UPDATE agents SET tags = '[\"coach-tool\"]' WHERE id = $1";
    let database = create_concurrent_test_db().await.unwrap();
    let (owner, tenant) = user(&database, "mover").await;
    let repos = Arc::clone(database.repositories());
    let house = system_agent(&repos, owner, tenant, "Everyone", &[]).await;
    for forks in [true, false] {
        let edited = system_agent(&repos, owner, tenant, &format!("Newer {forks}"), &[]).await;
        assert_eq!(
            default_agent(&repos).await,
            edited,
            "fixture precondition: the newest system agent is the default"
        );
        let agent = if forks {
            repos
                .agents
                .fork_agent(&edited, owner, tenant)
                .await
                .unwrap()
                .id
                .to_string()
        } else {
            own_agent(&repos, owner, tenant, "Mine").await
        };
        let home = group(&repos, owner, tenant, &agent).await;
        let delete = {
            let (repos, agent) = (Arc::clone(&repos), agent.clone());
            async move { repos.agents.delete(&agent, owner, tenant).await }
        };

        let deleted = while_held(&database, &edited, &[RETAG_SQL], &[], delete).await;

        assert!(deleted.unwrap(), "bug: the agent was not deleted");
        assert_eq!(
            group_agent(&repos, home, tenant).await,
            house,
            "bug: a group's athletes are answered by a coach tool"
        );
    }
}

// ============================================================================
// An edit that makes an agent coach-facing
// ============================================================================

/// The owner's edit is refused with nothing written while a group runs the
/// agent. Once the group has moved, the edit lands and takes the agent out of
/// the rooms a member chose it in; the owner's own thread keeps it.
#[tokio::test]
async fn an_owners_edit_never_puts_a_coach_tool_in_front_of_a_group() {
    let w = world().await;
    let house = system_agent(&w.repos, w.owner, w.owner_tenant, "Everyone", &[]).await;
    let agent = own_agent(&w.repos, w.owner, w.owner_tenant, "Mine").await;
    let home = group(&w.repos, w.owner, w.owner_tenant, &agent).await;
    let elsewhere = group(&w.repos, w.owner, w.owner_tenant, &house).await;
    let room = conversation(&w.repos, w.owner, w.owner_tenant, &agent, Some(elsewhere)).await;
    let alone = conversation(&w.repos, w.owner, w.owner_tenant, &agent, None).await;
    let retag = retagged(&["own", Agent::COACH_TOOL_TAG]);

    let refused = w
        .repos
        .agents
        .update(&agent, w.owner, w.owner_tenant, &retag, None)
        .await
        .expect_err("a group runs the agent");
    assert_eq!(refused.code, ErrorCode::InvalidInput, "{refused}");
    let stored = w
        .repos
        .agents
        .get_by_id(&agent, w.owner, w.owner_tenant)
        .await
        .unwrap()
        .expect("the agent is still there");
    assert_eq!(stored.tags, vec!["own".to_owned()], "bug: the edit landed");
    assert_eq!(
        w.repos.agents.get_current_version(&agent).await.unwrap(),
        0,
        "bug: the refused edit left a version"
    );
    assert_eq!(
        conversation_agent(&w.repos, &room, w.owner, w.owner_tenant).await,
        Some(agent.clone()),
        "bug: the refused edit unbound a room"
    );

    move_group(&w.repos, home, w.owner_tenant, &house).await;
    let edited = w
        .repos
        .agents
        .update(&agent, w.owner, w.owner_tenant, &retag, None)
        .await
        .unwrap()
        .expect("the owner edits their agent");
    assert!(edited.is_coach_facing());
    assert_eq!(
        conversation_agent(&w.repos, &room, w.owner, w.owner_tenant).await,
        None,
        "bug: a room's athletes are still answered by a coach tool"
    );
    assert_eq!(
        conversation_agent(&w.repos, &alone, w.owner, w.owner_tenant).await,
        Some(agent.clone()),
        "bug: the owner's own thread lost its agent"
    );

    // Already coach-facing: an edit that leaves it so is no such change.
    let versions = w.repos.agents.get_current_version(&agent).await.unwrap();
    assert!(w
        .repos
        .agents
        .update(
            &agent,
            w.owner,
            w.owner_tenant,
            &retagged(&[Agent::COACH_TOOL_TAG]),
            None
        )
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        w.repos.agents.get_current_version(&agent).await.unwrap(),
        versions + 1
    );
}

/// A revert is an edit: going back to a version that was coach-facing is
/// refused while a group runs the agent, with nothing written.
#[tokio::test]
async fn a_revert_never_puts_a_coach_tool_in_front_of_a_group() {
    let w = world().await;
    let agent = own_agent(&w.repos, w.owner, w.owner_tenant, "Mine").await;
    for tags in [&[Agent::COACH_TOOL_TAG][..], &["own"]] {
        assert!(w
            .repos
            .agents
            .update(&agent, w.owner, w.owner_tenant, &retagged(tags), None)
            .await
            .unwrap()
            .is_some());
    }
    group(&w.repos, w.owner, w.owner_tenant, &agent).await;

    // Version 2 is what the second edit replaced: the coach tool.
    let refused = w
        .repos
        .agents
        .revert_to_version(&agent, 2, w.owner, w.owner_tenant)
        .await
        .expect_err("a group runs the agent");
    assert_eq!(refused.code, ErrorCode::InvalidInput, "{refused}");
    let stored = w
        .repos
        .agents
        .get_by_id(&agent, w.owner, w.owner_tenant)
        .await
        .unwrap()
        .expect("the agent is still there");
    assert_eq!(
        stored.tags,
        vec!["own".to_owned()],
        "bug: the revert landed"
    );
    assert_eq!(
        w.repos.agents.get_current_version(&agent).await.unwrap(),
        2,
        "bug: the refused revert left a version"
    );

    // Version 1 was not coach-facing, so it is free to come back.
    assert_eq!(
        w.repos
            .agents
            .revert_to_version(&agent, 1, w.owner, w.owner_tenant)
            .await
            .unwrap()
            .tags,
        vec!["own".to_owned()]
    );
}

/// An admin's edit of a system agent a group of another tenant runs is refused
/// the same way.
#[tokio::test]
async fn an_admins_edit_never_puts_a_coach_tool_in_front_of_a_group() {
    let w = world().await;
    let house = system_agent(&w.repos, w.owner, w.owner_tenant, "Everyone", &[]).await;
    let shared = system_agent(&w.repos, w.owner, w.owner_tenant, "Shared", &["own"]).await;
    let away = group(&w.repos, w.member, w.member_tenant, &shared).await;
    let retag = retagged(&[Agent::COACH_TOOL_TAG]);

    let refused = w
        .repos
        .agents
        .update_system_agent(&shared, w.owner_tenant, &retag)
        .await
        .expect_err("a group runs the system agent");
    assert_eq!(refused.code, ErrorCode::InvalidInput, "{refused}");
    let stored = w
        .repos
        .agents
        .get_system_agent(&shared, w.owner_tenant)
        .await
        .unwrap()
        .expect("the agent is still there");
    assert_eq!(stored.tags, vec!["own".to_owned()], "bug: the edit landed");
    assert_eq!(
        w.repos.agents.get_current_version(&shared).await.unwrap(),
        0,
        "bug: the refused edit left a version"
    );

    move_group(&w.repos, away, w.member_tenant, &house).await;
    assert!(w
        .repos
        .agents
        .update_system_agent(&shared, w.owner_tenant, &retag)
        .await
        .unwrap()
        .expect("the admin edits the agent")
        .is_coach_facing());
}

/// A group moved to an agent, or created on it, while an edit making that
/// agent coach-facing has not committed: the write waits for the edit and is
/// refused on the tags it left, not accepted on those it replaced
/// (carnet#1931).
#[tokio::test]
async fn a_group_write_waits_for_the_edit_making_its_agent_coach_facing() {
    const RETAG_SQL: &str = "UPDATE agents SET tags = $1 WHERE id = $2";
    let database = create_concurrent_test_db().await.unwrap();
    let (owner, tenant) = user(&database, "binder").await;
    let repos = Arc::clone(database.repositories());
    let house = system_agent(&repos, owner, tenant, "Everyone", &[]).await;
    let home = group(&repos, owner, tenant, &house).await;
    for create in [false, true] {
        let agent = own_agent(&repos, owner, tenant, &format!("Mine {create}")).await;
        let fresh = Uuid::new_v4();
        let bind = {
            let (repos, agent) = (Arc::clone(&repos), agent.clone());
            async move {
                let mut crew = repos
                    .groups
                    .get_group(&home.to_string(), tenant)
                    .await
                    .unwrap()
                    .expect("the group exists");
                if create {
                    crew.id = fresh;
                    crew.agent_id = agent;
                    return repos.groups.create_group(tenant, &crew).await.map(Some);
                }
                let request: UpdateGroupRequest =
                    serde_json::from_value(json!({ "agent_id": agent })).unwrap();
                repos
                    .groups
                    .update_group(&crew.id.to_string(), tenant, &request, Some(owner))
                    .await
            }
        };
        let tags = json!([Agent::COACH_TOOL_TAG]).to_string();

        // The edit holds the agent as every edit does, its tags written and
        // not yet committed while the group write runs.
        let binding = match database.backend() {
            DatabaseBackend::SQLite(db) => {
                let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
                sqlx::query(RETAG_SQL)
                    .bind(&tags)
                    .bind(&agent)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                let binding = tokio::spawn(bind);
                time::sleep(Duration::from_millis(300)).await;
                tx.commit().await.unwrap();
                binding
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => {
                let mut tx = db.pool().begin().await.unwrap();
                sqlx::query("SELECT id FROM agents WHERE id = $1 FOR UPDATE")
                    .bind(&agent)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                sqlx::query(RETAG_SQL)
                    .bind(&tags)
                    .bind(&agent)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                let binding = tokio::spawn(bind);
                time::sleep(Duration::from_millis(300)).await;
                tx.commit().await.unwrap();
                binding
            }
        };

        let refused = binding
            .await
            .unwrap()
            .expect_err("bug: a group runs a coach tool");
        assert_eq!(refused.code, ErrorCode::InvalidInput, "{refused}");
        assert_eq!(group_agent(&repos, home, tenant).await, house);
        assert!(
            repos
                .groups
                .get_group(&fresh.to_string(), tenant)
                .await
                .unwrap()
                .is_none(),
            "bug: a refused create left a group"
        );
    }
}

// ============================================================================
// Over HTTP
// ============================================================================

/// The owner's and the admin's agent routes, as the server mounts them. A
/// router is consumed by each send, so callers build one per request.
fn router(resources: &Arc<ServerContext>) -> axum::Router {
    axum::Router::new()
        .merge(build_agents_router::<ServerContext>())
        .nest("/api/admin", build_agents_admin_router::<ServerContext>())
        .with_state(Arc::clone(resources))
}

/// The admin console reads the refusal as a 400 with its reason, and deletes
/// an agent only conversations run; an owner's delete of a private agent a
/// group runs answers 204.
#[tokio::test]
async fn the_routes_answer_the_refusal_and_the_moved_group() {
    let resources = common::create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (admin_id, mut admin, tenant) = common::create_test_user_with_plan(
        &resources.agent.database,
        "release-admin@release.test",
        "starter",
    )
    .await
    .unwrap();
    admin.role = UserRole::Admin;
    repos.users.update(&admin).await.unwrap();
    let auth = format!(
        "Bearer {}",
        common::generate_test_token(&resources, &admin).await
    );
    let shared = system_agent(repos, admin_id, tenant, "Shared", &[]).await;
    let held = group(repos, admin_id, tenant, &shared).await;

    let refused = AxumTestRequest::delete(&format!("/api/admin/agents/{shared}"))
        .header("authorization", &auth)
        .send(router(&resources))
        .await;
    let status = refused.status_code();
    let body = refused.text();
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.contains("A coaching group still runs on this agent"),
        "{body}"
    );

    let chatted = system_agent(repos, admin_id, tenant, "Chatted", &[]).await;
    conversation(repos, admin_id, tenant, &chatted, None).await;
    let deleted = AxumTestRequest::delete(&format!("/api/admin/agents/{chatted}"))
        .header("authorization", &auth)
        .send(router(&resources))
        .await;
    assert_eq!(deleted.status_code(), StatusCode::NO_CONTENT);

    let mine = own_agent(repos, admin_id, tenant, "Mine").await;
    let mine_group = group(repos, admin_id, tenant, &mine).await;
    let moved = AxumTestRequest::delete(&format!("/api/agents/{mine}"))
        .header("authorization", &auth)
        .send(router(&resources))
        .await;
    assert_eq!(moved.status_code(), StatusCode::NO_CONTENT);
    let default = default_agent(repos).await;
    assert_eq!(group_agent(repos, mine_group, tenant).await, default);
    assert_eq!(group_agent(repos, held, tenant).await, shared);
}
