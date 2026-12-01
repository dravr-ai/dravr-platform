// ABOUTME: A private agent stays out of a tenant-mate's reach on every door: the room, /agent assign, the group routes
// ABOUTME: The reach matrix, the default agent's tie-break and a group bind meeting the agent's delete, on either engine
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1923, carnet#1924 and carnet#1926. Sharing a tenant with an agent's
//! owner gives no way to it: usage, a favourite and an activation are refused
//! and leave no row, so no later read, fork, `/agent assign`, `POST` or `PUT`
//! of a group is let through. The one exception is the agent a group runs,
//! which answers the group's members in their room and is named to them,
//! without becoming theirs anywhere else.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::recording_llm::RecordingProvider;

use std::sync::Arc;

use axum::http::StatusCode;
use axum::Router;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::agents::{
    first_athlete_facing, Agent, AgentCategory, AgentUserState, AgentVisibility,
    CreateAgentRequest, CreateSystemAgentRequest, ListAgentsFilter, UpdateAgentRequest,
};
use pierre_core::models::groups::{
    CoachingGroup, CreateGroupRequest, GroupDigestMode, GroupInviteKind, GroupRespondMode,
    UpdateGroupRequest,
};
use pierre_core::models::{TenantId, COMMAND_FINISH_REASON};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::SubjectThreads;
use pierre_database::RepositoryRegistry;
use pierre_groups::strategies::tier::ProfessionalTierStrategy;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::{ChatRoutes, ConversationResponse, TurnResponse};
use pierre_routes_agents::build_agents_router;
use pierre_routes_groups::GroupRoutes;
use pierre_services::default_agent::{group_default, own_thread_default};
use pierre_test_support::db::create_concurrent_test_db;
use serde_json::{json, Value};
use tokio::sync::Barrier;
use uuid::Uuid;

/// Carried by the group's private agent's prompt, and by nothing else.
const GROUP_MARKER: &str = "GROUP_PERSONA_MARKER";
/// Carried by the house agent every thread falls back to.
const HOUSE_MARKER: &str = "HOUSE_PERSONA_MARKER";
const REPLY: &str = "Keep the long run easy and eat early.";
const GROUP_NAME: &str = "Shared Trail Crew";

// ============================================================================
// Fixtures
// ============================================================================

/// A person acting in the owner's tenant.
struct Person {
    id: Uuid,
    auth: String,
}

/// An agent's owner and a tenant-mate who owns, and was assigned, none of it.
struct Club {
    resources: Arc<ServerContext>,
    provider: Arc<RecordingProvider>,
    tenant: TenantId,
    owner: Person,
    mate: Person,
}

async fn person(resources: &Arc<ServerContext>, label: &str, home: Option<TenantId>) -> Person {
    let (id, user, own_tenant) = common::create_test_user_with_plan(
        &resources.agent.database,
        &format!("{label}-{}@reach.test", Uuid::new_v4()),
        "professional",
    )
    .await
    .unwrap();
    let tenant = home.unwrap_or(own_tenant);
    if home.is_some() {
        resources
            .common
            .repos
            .users
            .update_tenant_id(id, tenant)
            .await
            .unwrap();
    }
    let token = resources
        .auth
        .auth_manager
        .generate_token_with_tenant(
            &user,
            &resources.auth.jwks_manager,
            Some(tenant.to_string()),
        )
        .unwrap();
    Person {
        id,
        auth: format!("Bearer {token}"),
    }
}

async fn club() -> Club {
    let provider = Arc::new(RecordingProvider::answering(REPLY));
    let resources = common::create_test_server_resources_with_chat_provider(provider.clone())
        .await
        .unwrap();
    let owner = person(&resources, "owner", None).await;
    let tenant = resources
        .common
        .repos
        .tenants
        .list_for_user(owner.id)
        .await
        .unwrap()
        .first()
        .expect("fixture precondition: the owner holds a tenant")
        .id;
    let mate = person(&resources, "mate", Some(tenant)).await;
    assert!(
        resources
            .common
            .repos
            .tenants
            .list_for_user(mate.id)
            .await
            .unwrap()
            .iter()
            .any(|held| held.id == tenant),
        "fixture precondition: the mate shares the owner's tenant"
    );
    Club {
        resources,
        provider,
        tenant,
        owner,
        mate,
    }
}

async fn own_agent(
    repos: &RepositoryRegistry,
    owner: Uuid,
    tenant: TenantId,
    title: &str,
    prompt: &str,
) -> String {
    let request: CreateAgentRequest = serde_json::from_value(json!({
        "title": title,
        "system_prompt": prompt,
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
    prompt: &str,
) -> String {
    repos
        .agents
        .create_system_agent(
            admin,
            tenant,
            &CreateSystemAgentRequest {
                title: title.to_owned(),
                description: None,
                system_prompt: prompt.to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                visibility: AgentVisibility::Tenant,
                sample_prompts: vec![],
            },
        )
        .await
        .unwrap()
        .id
        .to_string()
}

/// A group row as the repository takes it, running `agent`.
fn group_on(agent: &str, owner: Uuid, tenant: TenantId) -> CoachingGroup {
    let now = Timestamp::now();
    CoachingGroup {
        id: Uuid::new_v4(),
        tenant_id: tenant.to_string(),
        name: GROUP_NAME.to_owned(),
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

fn run_agent(agent: &str) -> UpdateGroupRequest {
    serde_json::from_value(json!({ "agent_id": agent })).unwrap()
}

/// `fields` of a system agent changed, the rest kept.
fn agent_update(fields: Value) -> UpdateAgentRequest {
    serde_json::from_value(fields).unwrap()
}

async fn group_agent(repos: &RepositoryRegistry, id: Uuid, tenant: TenantId) -> String {
    repos
        .groups
        .get_group(&id.to_string(), tenant)
        .await
        .unwrap()
        .expect("the group exists")
        .agent_id
}

/// How many rows `user` holds on `agent`, usage-only ones included. No
/// repository read tells a missing row from one that counts nothing.
async fn assignment_rows(database: &Database, agent: &str, user: Uuid) -> i64 {
    const SQL: &str = "SELECT COUNT(*) FROM agent_assignments \
                       WHERE agent_id = $1 AND CAST(user_id AS TEXT) = $2";
    match database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query_scalar::<_, i64>(SQL)
            .bind(agent)
            .bind(user.to_string())
            .fetch_one(db.pool())
            .await
            .unwrap(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar::<_, i64>(SQL)
            .bind(agent)
            .bind(user.to_string())
            .fetch_one(db.pool())
            .await
            .unwrap(),
    }
}

impl Club {
    fn repos(&self) -> &RepositoryRegistry {
        &self.resources.common.repos
    }

    /// The agent and group routes, as the server mounts them.
    fn router(&self) -> Router {
        build_agents_router::<ServerContext>()
            .with_state(Arc::clone(&self.resources))
            .merge(GroupRoutes::routes(Arc::clone(&self.resources)))
    }

    /// A private agent of the owner's whose prompt carries `GROUP_MARKER`.
    async fn owners_agent(&self) -> String {
        own_agent(
            self.repos(),
            self.owner.id,
            self.tenant,
            "Owner's Trail Agent",
            &format!("{GROUP_MARKER}: you coach the crew."),
        )
        .await
    }

    async fn house_agent(&self) -> String {
        system_agent(
            self.repos(),
            self.owner.id,
            self.tenant,
            "House Agent",
            &format!("{HOUSE_MARKER}: you coach everyone."),
        )
        .await
    }

    /// A group `owner` owns in the shared tenant, running `agent`.
    async fn group(&self, owner: &Person, agent: &str) -> Uuid {
        self.resources
            .group_service()
            .create_group(
                &CreateGroupRequest {
                    name: GROUP_NAME.to_owned(),
                    description: None,
                    agent_id: agent.to_owned(),
                    max_members: None,
                    coach_user_id: None,
                },
                owner.id,
                self.tenant,
                &ProfessionalTierStrategy,
            )
            .await
            .unwrap()
            .id
    }

    async fn get_agent_status(&self, who: &Person, agent: &str) -> StatusCode {
        AxumTestRequest::get(&format!("/api/agents/{agent}"))
            .header("authorization", &who.auth)
            .send(self.router())
            .await
            .status_code()
    }

    /// Open a personal thread as `who`.
    async fn thread(&self, who: &Person) -> String {
        let response = AxumTestRequest::post("/api/chat/conversations")
            .header("authorization", &who.auth)
            .json(&json!({ "title": "Reach", "model": "mock-model" }))
            .send(ChatRoutes::routes(Arc::clone(&self.resources)))
            .await;
        assert_eq!(response.status_code(), StatusCode::CREATED);
        response.json::<ConversationResponse>().id
    }

    async fn say(&self, who: &Person, thread: &str, content: &str) -> AxumTestResponse {
        AxumTestRequest::post(&format!("/api/chat/conversations/{thread}/messages"))
            .header("authorization", &who.auth)
            .json(&json!({ "content": content }))
            .send(ChatRoutes::routes(Arc::clone(&self.resources)))
            .await
    }

    /// Run a slash command that answers, as `who`.
    async fn command(&self, who: &Person, thread: &str, text: &str) -> TurnResponse {
        let response = self.say(who, thread, text).await;
        assert_eq!(response.status_code(), StatusCode::OK, "{text}");
        let turn: TurnResponse = response.json();
        assert_eq!(
            turn.assistant.finish_reason.as_deref(),
            Some(COMMAND_FINISH_REASON),
            "{text} is answered as a command"
        );
        turn
    }

    /// Say `text` in `thread` as `who`, and the system prompts of the model
    /// calls that carried it.
    async fn prompts_for(&self, who: &Person, thread: &str, text: &str) -> Vec<String> {
        let before = self.provider.calls_so_far();
        let response = self.say(who, thread, text).await;
        assert_eq!(response.status_code(), StatusCode::OK, "{text}");
        self.provider
            .requests_since(before)
            .into_iter()
            .filter(|request| request.conversation.contains(text))
            .map(|request| request.system)
            .collect()
    }

    /// `who` tries every write that used to make an agent theirs. Each is
    /// refused, and none leaves a row behind.
    async fn assert_no_way_in(&self, who: &Person, agent: &str) {
        let usage = AxumTestRequest::post(&format!("/api/agents/{agent}/usage"))
            .header("authorization", &who.auth)
            .send(self.router())
            .await;
        assert_eq!(usage.status_code(), StatusCode::NOT_FOUND, "usage");
        let agents = &self.repos().agents;
        assert_eq!(
            agents
                .toggle_favorite(agent, who.id, self.tenant)
                .await
                .unwrap(),
            None,
            "favourite"
        );
        assert!(
            agents
                .activate_agent(agent, who.id, self.tenant)
                .await
                .unwrap()
                .is_none(),
            "activate"
        );
        assert_eq!(
            assignment_rows(&self.resources.agent.database, agent, who.id).await,
            0,
            "bug: a refused write left a row on the agent"
        );
        assert_eq!(
            self.get_agent_status(who, agent).await,
            StatusCode::NOT_FOUND
        );
    }
}

// ============================================================================
// The group's own agent, in its room
// ============================================================================

/// A tenant-mate joins the group and resets its room: the group's private
/// agent answers in both threads, and it is theirs nowhere else. The house
/// agent their own threads fall back to never answers the room.
#[tokio::test]
async fn a_same_tenant_member_who_resets_the_room_keeps_the_groups_agent_and_gains_no_reach() {
    let club = Box::pin(club()).await;
    let database = &club.resources.agent.database;
    club.house_agent().await;
    let agent = club.owners_agent().await;
    let group = club.group(&club.owner, &agent).await;
    let code = club
        .resources
        .group_service()
        .create_invite(
            group,
            club.owner.id,
            club.tenant,
            None,
            None,
            GroupInviteKind::Member,
        )
        .await
        .unwrap()
        .code;
    assert_eq!(
        club.get_agent_status(&club.owner, &agent).await,
        StatusCode::OK,
        "fixture precondition: the owner reads their agent"
    );
    assert_eq!(
        club.get_agent_status(&club.mate, &agent).await,
        StatusCode::NOT_FOUND,
        "fixture precondition: the mate cannot read it"
    );

    let thread = club.thread(&club.mate).await;
    club.command(&club.mate, &thread, &format!("/group join {code}"))
        .await;
    let chat = &club.repos().chat;
    let mate_key = club.mate.id.to_string();
    let rooms: Vec<String> = chat
        .list_conversations(
            &mate_key,
            club.tenant,
            50,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items
        .into_iter()
        .filter(|row| row.title == GROUP_NAME)
        .map(|row| row.id)
        .collect();
    assert_eq!(rooms.len(), 1, "joining files one room");
    assert_room_answers_with_the_groups_agent(&club, &rooms[0], "How long is the Sunday run?")
        .await;

    let turn = club.command(&club.mate, &rooms[0], "/reset").await;
    let fresh = turn
        .rotated_to_conversation_id
        .expect("a reset of a room moves the member to a fresh one");
    assert_ne!(fresh, rooms[0]);
    assert_eq!(
        chat.get_conversation(&fresh, &mate_key, club.tenant)
            .await
            .unwrap()
            .expect("the fresh room exists")
            .group_id,
        Some(group.to_string()),
        "the fresh thread is still the group's room"
    );
    assert_room_answers_with_the_groups_agent(&club, &fresh, "Should I eat before it?").await;

    assert_eq!(
        club.get_agent_status(&club.mate, &agent).await,
        StatusCode::NOT_FOUND,
        "bug: the room made the group's agent readable by itself"
    );
    assert_eq!(
        assignment_rows(database, &agent, club.mate.id).await,
        0,
        "bug: answering in the room put a row on the member"
    );
    // Named to its members, which is the room's one exception.
    let named: Value = AxumTestRequest::get(&format!("/api/groups/{group}"))
        .header("authorization", &club.mate.auth)
        .send(club.router())
        .await
        .json();
    assert_eq!(named["agent_title"], "Owner's Trail Agent");
}

async fn assert_room_answers_with_the_groups_agent(club: &Club, room: &str, text: &str) {
    let prompts = club.prompts_for(&club.mate, room, text).await;
    assert!(
        prompts.iter().any(|prompt| prompt.contains(GROUP_MARKER)),
        "bug: the group's agent did not answer {text:?} in its room"
    );
    assert!(
        prompts.iter().all(|prompt| !prompt.contains(HOUSE_MARKER)),
        "bug: the house agent answered {text:?} in the group's room"
    );
}

// ============================================================================
// Choosing a group's agent
// ============================================================================

/// `/agent assign` of a colleague's private agent reads as an unknown agent,
/// whatever the caller tried on it first, and the group keeps its own.
#[tokio::test]
async fn agent_assign_refuses_a_colleagues_private_agent() {
    let club = Box::pin(club()).await;
    let repos = club.repos();
    let colleagues = club.owners_agent().await;
    let first = own_agent(repos, club.mate.id, club.tenant, "First", "You coach.").await;
    let second = own_agent(repos, club.mate.id, club.tenant, "Second", "You coach.").await;
    let group = club.group(&club.mate, &first).await;
    club.assert_no_way_in(&club.mate, &colleagues).await;
    let thread = club.thread(&club.mate).await;

    let refused = club
        .say(
            &club.mate,
            &thread,
            &format!("/agent assign {colleagues} {group}"),
        )
        .await;

    let status = refused.status_code();
    let body = refused.text();
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        !body.contains("Owner's Trail Agent"),
        "bug: the refusal names the agent: {body}"
    );
    assert_eq!(group_agent(repos, group, club.tenant).await, first);
    assert_eq!(
        assignment_rows(&club.resources.agent.database, &colleagues, club.mate.id).await,
        0,
        "bug: the refused assign recorded a use of the agent"
    );

    // The same command on an agent the caller owns goes through, so the
    // refusal was about the agent.
    club.command(
        &club.mate,
        &thread,
        &format!("/agent assign {second} {group}"),
    )
    .await;
    assert_eq!(group_agent(repos, group, club.tenant).await, second);
}

/// Neither creating a group nor changing one takes a colleague's private
/// agent, whatever the caller tried on it first. The caller owns the tenant,
/// so the creation policy and their plan let them through to that check.
#[tokio::test]
async fn the_group_routes_refuse_a_colleagues_private_agent_after_every_attempt_on_it() {
    let club = Box::pin(club()).await;
    let repos = club.repos();
    let own = club.owners_agent().await;
    let colleagues = own_agent(repos, club.mate.id, club.tenant, "Mate's", "You coach.").await;
    club.assert_no_way_in(&club.owner, &colleagues).await;

    let create = |agent: &str| {
        AxumTestRequest::post("/api/groups")
            .header("authorization", &club.owner.auth)
            .json(&json!({ "name": GROUP_NAME, "agent_id": agent }))
            .send(club.router())
    };
    let refused = create(&colleagues).await;
    let status = refused.status_code();
    let body = refused.text();
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        repos
            .groups
            .count_groups_for_owner(club.owner.id, club.tenant)
            .await
            .unwrap(),
        0,
        "bug: the refused create left a group"
    );
    // The same body with the caller's own agent is accepted.
    let created = create(&own).await;
    assert_eq!(created.status_code(), StatusCode::CREATED);
    let created: Value = created.json();
    let group = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();

    let refused = AxumTestRequest::put(&format!("/api/groups/{group}"))
        .header("authorization", &club.owner.auth)
        .json(&json!({ "agent_id": &colleagues }))
        .send(club.router())
        .await;
    let status = refused.status_code();
    let body = refused.text();
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        group_agent(repos, group, club.tenant).await,
        own,
        "bug: the refused update moved the group"
    );
}

// ============================================================================
// Reach, per reader
// ============================================================================

/// Someone reading agents from `tenant`.
struct Reader {
    label: &'static str,
    id: Uuid,
    tenant: TenantId,
    /// Whether the fixture's private agent is theirs to reach.
    reaches_private: bool,
}

/// Who reaches a private agent and who reaches a system one, asked of every
/// door of the repository: the owner and an assigned tenant-mate reach the
/// private agent, a mate who was never assigned it, one whose assignment
/// ended and a stranger do not, and everyone reaches the system agent. Run on
/// each engine, whose ids and booleans are typed apart.
pub(crate) async fn assert_reach_matrix(database: &Database) {
    let repos = database.repositories();
    let member_of = |home: Option<TenantId>| async move {
        let (id, _user, own) = common::create_test_user_with_plan(
            database,
            &format!("reader-{}@reach.test", Uuid::new_v4()),
            "starter",
        )
        .await
        .unwrap();
        if let Some(tenant) = home {
            repos.users.update_tenant_id(id, tenant).await.unwrap();
        }
        (id, home.unwrap_or(own))
    };
    let (owner, club) = member_of(None).await;
    let (assigned, _) = member_of(Some(club)).await;
    let (former, _) = member_of(Some(club)).await;
    let (mate, _) = member_of(Some(club)).await;
    let (stranger, elsewhere) = member_of(None).await;
    assert_ne!(club, elsewhere, "fixture precondition: another tenant");

    let private = own_agent(repos, owner, club, "Private", "Mine.").await;
    let shared = system_agent(repos, owner, club, "Shared", "Everyone's.").await;
    for reader in [assigned, former] {
        assert!(repos
            .agents
            .assign_agent(&private, reader, owner)
            .await
            .unwrap());
    }
    assert!(repos.agents.unassign_agent(&private, former).await.unwrap());
    assert_eq!(
        assignment_rows(database, &private, former).await,
        1,
        "fixture precondition: an ended assignment keeps its row"
    );
    assert_eq!(assignment_rows(database, &private, mate).await, 0);

    let readers = [
        ("the owner", owner, club, true),
        ("an assigned mate", assigned, club, true),
        ("a formerly assigned mate", former, club, false),
        ("a mate", mate, club, false),
        ("a stranger", stranger, elsewhere, false),
    ]
    .map(|(label, id, tenant, reaches_private)| Reader {
        label,
        id,
        tenant,
        reaches_private,
    });
    // The private agent first: until then nobody selected anything.
    for reader in &readers {
        assert_private_reach(repos, &private, reader).await;
    }
    for reader in &readers {
        assert_reaches(repos, &shared, reader).await;
    }
    assert_no_row(database, &private, [mate, stranger]).await;
}

async fn assert_no_row(database: &Database, agent: &str, readers: [Uuid; 2]) {
    for reader in readers {
        assert_eq!(
            assignment_rows(database, agent, reader).await,
            0,
            "bug: a refused write left a row"
        );
    }
}

async fn reads(repos: &RepositoryRegistry, agent: &str, reader: &Reader) -> bool {
    repos
        .agents
        .get_by_id(agent, reader.id, reader.tenant)
        .await
        .unwrap()
        .is_some()
}

async fn assert_private_reach(repos: &RepositoryRegistry, agent: &str, reader: &Reader) {
    if reader.reaches_private {
        assert_reaches(repos, agent, reader).await;
    } else {
        assert_out_of_reach(repos, agent, reader).await;
    }
}

async fn assert_reaches(repos: &RepositoryRegistry, agent: &str, reader: &Reader) {
    let (agents, who) = (&repos.agents, reader.label);
    let (id, tenant) = (reader.id, reader.tenant);
    assert!(reads(repos, agent, reader).await, "{who} reads it");
    assert!(
        agents.record_usage(agent, id, tenant).await.unwrap(),
        "{who} uses it"
    );
    assert_eq!(
        agents.toggle_favorite(agent, id, tenant).await.unwrap(),
        Some(true),
        "{who} favourites it"
    );
    let activated = agents.activate_agent(agent, id, tenant).await.unwrap();
    assert_eq!(
        activated.map(|found| found.id.to_string()).as_deref(),
        Some(agent),
        "{who} activates it"
    );
    let active = agents.get_active_agent(id, tenant).await.unwrap();
    assert_eq!(
        active.map(|found| found.id.to_string()).as_deref(),
        Some(agent),
        "{who} talks to it"
    );
    let state = agents.get_user_preferences(agent, id).await.unwrap();
    assert_eq!(
        (state.is_member, state.is_favorite, state.use_count),
        (true, true, 1),
        "{who} holds it on their team, used once"
    );
}

async fn assert_out_of_reach(repos: &RepositoryRegistry, agent: &str, reader: &Reader) {
    let (agents, who) = (&repos.agents, reader.label);
    let (id, tenant) = (reader.id, reader.tenant);
    assert!(!reads(repos, agent, reader).await, "{who} reads it");
    assert!(
        !agents.record_usage(agent, id, tenant).await.unwrap(),
        "bug: {who} used it"
    );
    assert_eq!(
        agents.toggle_favorite(agent, id, tenant).await.unwrap(),
        None,
        "bug: {who} favourited it"
    );
    assert!(
        agents
            .activate_agent(agent, id, tenant)
            .await
            .unwrap()
            .is_none(),
        "bug: {who} activated it"
    );
    assert_eq!(
        agents
            .fork_agent(agent, id, tenant)
            .await
            .expect_err("an unreadable agent is not forked")
            .code,
        ErrorCode::ResourceNotFound,
        "{who}"
    );
    assert!(
        !reads(repos, agent, reader).await,
        "bug: what {who} tried made it readable"
    );
    assert!(
        agents.get_active_agent(id, tenant).await.unwrap().is_none(),
        "bug: {who} talks to it"
    );
    assert!(
        agents
            .list(id, tenant, &ListAgentsFilter::with_defaults())
            .await
            .unwrap()
            .iter()
            .all(|item| item.agent.id.to_string() != agent),
        "bug: {who} lists it"
    );
    assert_eq!(
        agents.get_user_preferences(agent, id).await.unwrap(),
        AgentUserState::default(),
        "bug: {who} holds state on it"
    );
}

#[tokio::test]
async fn only_the_owner_and_an_assigned_mate_reach_a_private_agent() {
    let database = common::create_test_database().await.unwrap();
    assert_reach_matrix(&database).await;
}

// ============================================================================
// The default agent
// ============================================================================

/// Every system agent gets the newest one's creation time, spelled as the
/// engine already stores it.
async fn tie_system_agents(database: &Database) {
    const SQL: &str = "UPDATE agents SET created_at = \
                       (SELECT MAX(created_at) FROM agents WHERE is_system = TRUE) \
                       WHERE is_system = TRUE";
    let rows = match database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query(SQL)
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query(SQL)
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
    };
    assert_eq!(
        rows,
        u64::try_from(TIED_AGENTS).unwrap(),
        "fixture precondition: every system agent is this test's"
    );
}

/// Enough agents that insertion order is never the id order by chance.
const TIED_AGENTS: usize = 8;

/// System agents created at one instant are listed in one order, the id's,
/// before and after a row among them is rewritten. The default every surface
/// reads off that list, the one an agent's delete moves its groups to
/// included, is therefore the same agent each time.
#[tokio::test]
async fn system_agents_created_at_one_instant_have_one_order_and_one_default() {
    let database = common::create_test_database().await.unwrap();
    let repos = database.repositories();
    let (admin, _user, tenant) =
        common::create_test_user_with_plan(&database, "tied@reach.test", "professional")
            .await
            .unwrap();
    let mut by_id = Vec::new();
    for n in 0..TIED_AGENTS {
        by_id.push(system_agent(repos, admin, tenant, &format!("Tied {n}"), "You coach.").await);
    }
    by_id.sort_unstable();
    tie_system_agents(&database).await;
    assert_eq!(catalogue_ids(repos).await, by_id);

    // A rewritten row moves in PostgreSQL's heap, the order an unsettled tie
    // would be read in. The first becomes a coach tool, so the default is the
    // second.
    for (id, fields) in [
        (&by_id[3], json!({ "title": "Rewritten" })),
        (&by_id[0], json!({ "tags": [Agent::COACH_TOOL_TAG] })),
    ] {
        assert!(repos
            .agents
            .update_system_agent(id, tenant, &agent_update(fields))
            .await
            .unwrap()
            .is_some());
    }
    assert_eq!(catalogue_ids(repos).await, by_id);
    let catalogue = repos.agents.list_catalogue_system_agents().await.unwrap();
    let default = Some(by_id[1].clone());
    assert_eq!(
        first_athlete_facing(&catalogue).map(|agent| agent.id.to_string()),
        default
    );
    assert_eq!(own_thread_default(&catalogue, false), default);
    assert_eq!(group_default(&catalogue, None), default);

    let private = own_agent(repos, admin, tenant, "Mine", "You coach.").await;
    let group = repos
        .groups
        .create_group(tenant, &group_on(&private, admin, tenant))
        .await
        .unwrap()
        .id;
    assert!(repos.agents.delete(&private, admin, tenant).await.unwrap());
    assert_eq!(
        Some(group_agent(repos, group, tenant).await),
        default,
        "bug: the delete read another default than every other surface"
    );
}

async fn catalogue_ids(repos: &RepositoryRegistry) -> Vec<String> {
    repos
        .agents
        .list_catalogue_system_agents()
        .await
        .unwrap()
        .iter()
        .map(|agent| agent.id.to_string())
        .collect()
}

// ============================================================================
// A group bind meeting the agent's delete
// ============================================================================

/// The caller's error, with nothing of the engine's in its text.
fn assert_typed(what: &str, error: &AppError) {
    assert!(
        !error.is_server_fault(),
        "bug: {what} failed as the server's own fault: {error}"
    );
    let text = error.to_string().to_lowercase();
    assert!(
        !text.contains("foreign key") && !text.contains("constraint"),
        "bug: {what} reports the engine's error: {error}"
    );
}

/// The bind that read the agent before its delete and writes after it, in
/// that order: creating a group on it and moving one to it are refused as the
/// caller's error, and neither writes anything.
#[tokio::test]
async fn binding_a_group_to_an_agent_deleted_since_the_check_is_a_typed_refusal() {
    let database = common::create_test_database().await.unwrap();
    let repos = database.repositories();
    let (owner, _user, tenant) =
        common::create_test_user_with_plan(&database, "stale-bind@reach.test", "professional")
            .await
            .unwrap();
    let house = system_agent(repos, owner, tenant, "House", "You coach.").await;
    let home = repos
        .groups
        .create_group(tenant, &group_on(&house, owner, tenant))
        .await
        .unwrap()
        .id;
    let agent = own_agent(repos, owner, tenant, "Mine", "You coach.").await;
    assert!(
        repos
            .agents
            .get_by_id(&agent, owner, tenant)
            .await
            .unwrap()
            .is_some(),
        "fixture precondition: the check reads the agent"
    );
    assert!(repos.agents.delete(&agent, owner, tenant).await.unwrap());

    let update = repos
        .groups
        .update_group(&home.to_string(), tenant, &run_agent(&agent), Some(owner))
        .await
        .expect_err("the agent is gone");
    assert_typed("the update", &update);
    assert_eq!(group_agent(repos, home, tenant).await, house);

    let late = group_on(&agent, owner, tenant);
    let create = repos
        .groups
        .create_group(tenant, &late)
        .await
        .expect_err("the agent is gone");
    assert_typed("the create", &create);
    assert!(
        repos
            .groups
            .get_group(&late.id.to_string(), tenant)
            .await
            .unwrap()
            .is_none(),
        "bug: the refused create left a group"
    );
}

/// Rounds of the race below; each takes a fresh agent.
const RACE_ROUNDS: usize = 12;

/// An owner deletes an agent while one group moves to it, another is created
/// on it and a third leaves it, on connections that overlap in the engine.
/// Whoever wins, no side sees a raw database error and no group is left on an
/// agent that is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_bind_racing_the_agents_delete_never_ends_in_a_database_error() {
    let database = create_concurrent_test_db().await.unwrap();
    let repos = Arc::clone(database.repositories());
    let (owner, _user, tenant) =
        common::create_test_user_with_plan(&database, "raced-bind@reach.test", "professional")
            .await
            .unwrap();
    let house = system_agent(&repos, owner, tenant, "House", "You coach.").await;
    let home = repos
        .groups
        .create_group(tenant, &group_on(&house, owner, tenant))
        .await
        .unwrap()
        .id;

    for round in 0..RACE_ROUNDS {
        let agent = own_agent(&repos, owner, tenant, "Raced", "You coach.").await;
        let raced = group_on(&agent, owner, tenant);
        let raced_id = raced.id;
        let leaving = repos
            .groups
            .create_group(tenant, &group_on(&agent, owner, tenant))
            .await
            .unwrap()
            .id;
        let start = Arc::new(Barrier::new(4));
        let delete = tokio::spawn({
            let (repos, start, agent) = (Arc::clone(&repos), Arc::clone(&start), agent.clone());
            async move {
                start.wait().await;
                repos.agents.delete(&agent, owner, tenant).await
            }
        });
        let update = tokio::spawn({
            let (repos, start, request) =
                (Arc::clone(&repos), Arc::clone(&start), run_agent(&agent));
            async move {
                start.wait().await;
                repos
                    .groups
                    .update_group(&home.to_string(), tenant, &request, Some(owner))
                    .await
            }
        });
        let leave = tokio::spawn({
            let (repos, start, request) =
                (Arc::clone(&repos), Arc::clone(&start), run_agent(&house));
            async move {
                start.wait().await;
                repos
                    .groups
                    .update_group(&leaving.to_string(), tenant, &request, Some(owner))
                    .await
            }
        });
        let create = tokio::spawn({
            let repos = Arc::clone(&repos);
            async move {
                start.wait().await;
                repos.groups.create_group(tenant, &raced).await
            }
        });
        let deleted = delete.await.unwrap();
        let updated = update.await.unwrap();
        let created = create.await.unwrap();
        let left = leave.await.unwrap();
        assert!(
            !matches!(deleted, Ok(false)),
            "round {round}: the delete did not find the agent it raced for"
        );
        for (what, error) in [
            ("the delete", deleted.as_ref().err()),
            ("the update", updated.as_ref().err()),
            ("the create", created.as_ref().err()),
            ("the group leaving", left.as_ref().err()),
        ] {
            if let Some(error) = error {
                assert_typed(&format!("round {round}: {what}"), error);
            }
        }

        assert_eq!(
            group_agent(&repos, leaving, tenant).await,
            house,
            "round {round}: the group left for the house agent, or the delete moved it there"
        );
        for group in [home, raced_id] {
            let Some(found) = repos
                .groups
                .get_group(&group.to_string(), tenant)
                .await
                .unwrap()
            else {
                assert!(created.is_err(), "round {round}: a created group is gone");
                continue;
            };
            assert!(
                repos
                    .agents
                    .get_group_agent(&found.agent_id, &group.to_string())
                    .await
                    .unwrap()
                    .is_some(),
                "bug: round {round}: a group runs an agent that does not exist"
            );
        }
        // Back to the house agent, so the next round moves it again.
        repos
            .groups
            .update_group(&home.to_string(), tenant, &run_agent(&house), Some(owner))
            .await
            .unwrap()
            .expect("the group survives every round");
    }
}
