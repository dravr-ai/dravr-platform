// ABOUTME: Integration tests for /discover, /discover install, /group create and /group join over the web chat route
// ABOUTME: Content-asserting: real published agents, real groups and invites, every reply checked against the database
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;
use pierre_test_support::account::accept_current_terms;

use axum::http::StatusCode;
use common::{create_test_server_resources, generate_test_token};
use dravr_tronc::dates::Timestamp;
use helpers::agent_fixtures::{
    publish_catalogue_agent, publish_catalogue_agent_in, select_own_agent,
};
use helpers::axum_test::AxumTestRequest;
use helpers::notify_capture::{capture_notify, named, only};
use pierre_config::admin_types::{ConfigDataType, ConfigScope};
use pierre_contremaitre::messaging_strings::{
    KEY_DISCOVER_ADD_LABEL, KEY_DISCOVER_CARD_TITLE, KEY_DISCOVER_CATALOGUE_EMPTY,
    KEY_DISCOVER_EMPTY, KEY_DISCOVER_INSTALLED, KEY_DISCOVER_INSTALL_ALREADY,
    KEY_DISCOVER_INSTALL_UNKNOWN_HANDLE, KEY_DISCOVER_INSTALL_USAGE, KEY_DISCOVER_MORE_LABEL,
    KEY_GROUP_COACH_CONSENT_UPDATED, KEY_GROUP_COACH_JOINED_NOTICE, KEY_GROUP_COACH_SHARING_NAMED,
    KEY_GROUP_COACH_SHARING_PENDING, KEY_GROUP_CREATED, KEY_GROUP_CREATE_FORBIDDEN,
    KEY_GROUP_CREATE_NO_AGENT, KEY_GROUP_CREATE_USAGE, KEY_GROUP_INVITE_LABEL, KEY_GROUP_JOINED,
    KEY_GROUP_JOINED_AS_COACH, KEY_GROUP_JOIN_ALREADY_MEMBER, KEY_GROUP_JOIN_INVALID_CODE,
    KEY_GROUP_PEER_SHARING_OFF,
};
use pierre_core::models::agents::{AgentCategory, AgentHandle, CreateAgentRequest};
use pierre_core::models::groups::{CoachingGroup, CreateGroupRequest, GroupInviteKind, GroupRole};
use pierre_core::models::{
    default_locale, AddMessageParams, CoachAccessRequest, CoachAccessStatus, ConnectionType,
    Tenant, TenantId, User, UserStatus, COMMAND_FINISH_REASON,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::SubjectThreads;
use pierre_groups::creation_policy::GROUP_CREATION_POLICY_KEY;
use pierre_groups::strategies::tier::{tier_strategy_for, ProfessionalTierStrategy};
#[cfg(feature = "postgresql")]
use pierre_mcp_server::config::admin::postgres_manager::PostgresAdminConfigManager;
use pierre_mcp_server::config::admin::repository::SetOverrideParams;
use pierre_mcp_server::config::admin::{AdminConfigManager, AdminConfigRepository};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::{
    ChatMessageAction, ChatRoutes, ConversationResponse, OpenTopicResponse, ReplyBlockResponse,
    TurnResponse,
};
use pierre_services::admin_ops;
use pierre_services::answering_agent;
use pierre_services::trainingpeaks_accounts::revoke_roster_for_coach_connection;
use serde_json::json;
use std::sync::Arc;
use tokio::task::spawn_blocking;
use uuid::Uuid;

/// A tenant membership row, filed the way the invitation flows file it.
const INSERT_MEMBER: &str =
    "INSERT INTO tenant_users (id, tenant_id, user_id, role, invited_at, joined_at) \
     VALUES ($1, $2, $3, 'member', $4, $5)";

/// The model every test conversation is opened on; `/group create` copies it
/// onto the group conversation it files.
const MODEL: &str = "gemini-1.5-flash";
/// Telegram refuses a callback payload above this many bytes, so every
/// postback a card carries must fit.
const TELEGRAM_CALLBACK_LIMIT: usize = 64;
/// Admin-config category the group-creation policy is filed under.
const GROUP_PERMISSIONS_CATEGORY: &str = "group_permissions";

// ============================================================================
// Harness
// ============================================================================

/// An active user owning a tenant on `plan`, with a real provider connection
/// so the onboarding gate lets the slash dispatcher run. Returns the bearer
/// header ready to send.
async fn seed_user_tenant(
    resources: &Arc<ServerContext>,
    email: &str,
    plan: &str,
) -> (Uuid, TenantId, String) {
    let user = active_user(email, false).await;
    let user_id = user.id;
    resources.common.repos.users.create(&user).await.unwrap();
    accept_current_terms(&resources.common.repos, user.id)
        .await
        .unwrap();

    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: format!("Tenant of {email}"),
        slug: format!("discover-{tenant_id}"),
        domain: None,
        plan: plan.to_owned(),
        owner_user_id: user_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    // tenants.create() files the owner in tenant_users with the owner role.
    resources
        .common
        .repos
        .tenants
        .create(&tenant)
        .await
        .unwrap();
    let auth = finish_user(resources, &user, tenant_id).await;
    (user_id, tenant_id, auth)
}

/// The admin-config repository for whichever backend the test database is.
fn admin_config_repository(db: &Database) -> Box<dyn AdminConfigRepository> {
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => Box::new(AdminConfigManager::new(sqlite.pool().clone())),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => {
            Box::new(PostgresAdminConfigManager::new(pg.pool().clone()))
        }
    }
}

/// A plain member of an existing tenant — no owner or admin role, so the
/// tenant's `group_creation_policy` decides whether they may create groups.
/// `manages_roster` marks a roster-managing agent account.
async fn seed_tenant_member(
    resources: &Arc<ServerContext>,
    email: &str,
    tenant_id: TenantId,
    manages_roster: bool,
) -> (Uuid, String) {
    let user = active_user(email, manages_roster).await;
    let user_id = user.id;
    resources.common.repos.users.create(&user).await.unwrap();
    accept_current_terms(&resources.common.repos, user.id)
        .await
        .unwrap();

    // Membership rows are written by the invitation flows in production; the
    // repository exposes no direct writer, so the fixture files the row the
    // way those flows do.
    let now = Timestamp::now();
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(INSERT_MEMBER)
                .bind(Uuid::new_v4().to_string())
                .bind(tenant_id.to_string())
                .bind(user_id.to_string())
                .bind(now.to_rfc3339())
                .bind(now.to_rfc3339())
                .execute(db.pool())
                .await
                .unwrap();
        }
        // `tenant_users` keys are `uuid` columns and the timestamps are
        // `timestamptz` on PostgreSQL, so the binds carry the native types.
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(INSERT_MEMBER)
                .bind(Uuid::new_v4())
                .bind(tenant_id.as_uuid())
                .bind(user_id)
                .bind(now)
                .bind(now)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
    let auth = finish_user(resources, &user, tenant_id).await;
    (user_id, auth)
}

async fn active_user(email: &str, manages_roster: bool) -> User {
    let password_hash = spawn_blocking(|| bcrypt::hash("Pass123!", bcrypt::DEFAULT_COST).unwrap())
        .await
        .unwrap();
    let mut user = User::new(
        email.to_owned(),
        password_hash,
        Some("Discover Test".to_owned()),
    );
    user.user_status = UserStatus::Active;
    user.approved_by = Some(user.id);
    user.approved_at = Some(Timestamp::now());
    user.manages_roster = manages_roster;
    user
}

/// Point the user at `tenant_id`, give them a non-synthetic provider
/// connection and mint their bearer header.
async fn finish_user(resources: &Arc<ServerContext>, user: &User, tenant_id: TenantId) -> String {
    let repos = &resources.common.repos;
    repos
        .users
        .update_tenant_id(user.id, tenant_id)
        .await
        .unwrap();
    repos
        .provider_connections
        .register_connection(user.id, tenant_id, "strava", &ConnectionType::OAuth, None)
        .await
        .unwrap();
    format!("Bearer {}", generate_test_token(resources, user).await)
}

/// A private agent owned by `user_id`, selected as their default so
/// `/group create` in an agent-less thread has an agent to build on.
async fn seed_selected_agent(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    title: &str,
) -> String {
    let request: CreateAgentRequest = serde_json::from_value(json!({
        "title": title,
        "description": null,
        "system_prompt": "You coach the group.",
    }))
    .unwrap();
    let agent = resources
        .common
        .repos
        .agents
        .create(user_id, tenant_id, &request)
        .await
        .unwrap();
    let agent_id = agent.id.to_string();
    resources
        .common
        .repos
        .tenants
        .set_selected_agent(tenant_id, user_id, Some(&agent_id))
        .await
        .unwrap();
    agent_id
}

async fn create_conversation(router: axum::Router, auth: &str) -> String {
    let resp = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", auth)
        .json(&json!({"title": "Cmd Test", "model": MODEL}))
        .send(router)
        .await;
    assert_eq!(resp.status_code(), StatusCode::CREATED);
    let conv: ConversationResponse = resp.json();
    conv.id
}

/// Send one slash command on a conversation and return the turn, asserting
/// it was answered as a command rather than handed to the LLM.
async fn send(router: axum::Router, auth: &str, conv_id: &str, text: &str) -> TurnResponse {
    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", auth)
        .json(&json!({"content": text}))
        .send(router)
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK, "`{text}` failed");
    let body: TurnResponse = resp.json();
    assert_eq!(
        body.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON),
        "`{text}` must be answered as a command"
    );
    body
}

/// The controls a turn carries, or none.
fn actions(body: &TurnResponse) -> Vec<&ChatMessageAction> {
    body.assistant
        .blocks
        .iter()
        .find_map(|block| match block {
            ReplyBlockResponse::Actions { actions, .. } => Some(actions.iter().collect()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The label above a turn's controls, when it carried one.
fn actions_title(body: &TurnResponse) -> Option<&str> {
    body.assistant.blocks.iter().find_map(|block| match block {
        ReplyBlockResponse::Actions { title, .. } => title.as_deref(),
        _ => None,
    })
}

/// The postback values of every install button on a `/discover` card.
fn install_postbacks(body: &TurnResponse) -> Vec<String> {
    actions(body)
        .iter()
        .filter(|a| a.value.starts_with("/discover install @"))
        .map(|a| a.value.clone())
        .collect()
}

/// The reply a test user reads: every seeded user keeps the default locale,
/// so the expected text is the registry's own rendering for it.
fn rendered(resources: &Arc<ServerContext>, key: &str, args: &[&str]) -> String {
    let locale = default_locale();
    resources
        .mcp
        .messaging_strings_registry
        .render(key, &locale, args)
}

/// The catalogue handle a published agent was assigned.
async fn handle_of(resources: &Arc<ServerContext>, agent_id: Uuid) -> String {
    resources
        .common
        .repos
        .store_listings
        .get_published_agent(&agent_id.to_string())
        .await
        .unwrap()
        .expect("published")
        .agent
        .handle
        .expect("a published coach owns a handle")
}

// ============================================================================
// /discover
// ============================================================================

#[tokio::test]
async fn discover_pages_the_catalogue_eight_at_a_time_with_install_buttons() {
    let resources = create_test_server_resources().await.unwrap();
    let (author_id, author_tenant, _) =
        seed_user_tenant(&resources, "discover-author@test.com", "professional").await;
    let (_user_id, _tenant_id, auth) =
        seed_user_tenant(&resources, "discover-list@test.com", "professional").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;

    // Nothing published yet: the bare command says so, with no buttons.
    let empty = send(router.clone(), &auth, &conv, "/discover").await;
    assert_eq!(
        empty.assistant.message.content,
        rendered(&resources, KEY_DISCOVER_CATALOGUE_EMPTY, &[])
    );
    assert!(actions(&empty).is_empty());

    let mut published = Vec::new();
    for n in 1..=9 {
        let id = publish_catalogue_agent(
            &resources.common.repos,
            author_id,
            author_tenant,
            &format!("Shelf Coach {n}"),
            "You are a shelf coach.",
        )
        .await;
        published.push(format!(
            "/discover install @{}",
            handle_of(&resources, id).await
        ));
    }

    let page = send(router.clone(), &auth, &conv, "/discover").await;
    assert_eq!(
        actions_title(&page),
        Some(rendered(&resources, KEY_DISCOVER_CARD_TITLE, &[]).as_str())
    );
    let first = install_postbacks(&page);
    assert_eq!(first.len(), 8, "eight coaches per card");
    for postback in &first {
        assert!(published.contains(postback), "unknown button {postback}");
        assert!(
            postback.len() <= TELEGRAM_CALLBACK_LIMIT,
            "{postback} exceeds Telegram's callback budget"
        );
        let handle = postback.trim_start_matches("/discover install @");
        assert!(
            page.assistant
                .message
                .content
                .contains(&format!("@{handle}")),
            "the card names @{handle}: {}",
            page.assistant.message.content
        );
    }
    let more = actions(&page)
        .into_iter()
        .find(|a| a.value.starts_with("/discover more"))
        .expect("a ninth coach means a More button");
    assert_eq!(more.value, "/discover more 8");
    assert_eq!(
        more.label,
        rendered(&resources, KEY_DISCOVER_MORE_LABEL, &[])
    );
    assert_eq!(actions(&page).len(), 9, "eight installs and one More");

    // The More button sends the next page: the one agent left, and no More.
    let next = send(router, &auth, &conv, &more.value).await;
    let second = install_postbacks(&next);
    assert_eq!(second.len(), 1, "one coach on the second page");
    assert!(
        !first.contains(&second[0]),
        "the second page holds the coach the first left out"
    );
    assert!(
        !actions(&next)
            .iter()
            .any(|a| a.value.starts_with("/discover more")),
        "the last page carries no More button"
    );
    let mut seen: Vec<String> = first.into_iter().chain(second).collect();
    seen.sort();
    published.sort();
    assert_eq!(
        seen, published,
        "both pages together are the whole catalogue"
    );
}

#[tokio::test]
async fn discover_filters_one_category_case_insensitively() {
    let resources = create_test_server_resources().await.unwrap();
    let (author_id, author_tenant, _) =
        seed_user_tenant(&resources, "category-author@test.com", "professional").await;
    let (_user_id, _tenant_id, auth) =
        seed_user_tenant(&resources, "category-list@test.com", "professional").await;
    let repos = &resources.common.repos;
    for title in ["Base Miles Coach", "Threshold Coach"] {
        publish_catalogue_agent_in(
            repos,
            author_id,
            author_tenant,
            title,
            "You train.",
            AgentCategory::Training,
        )
        .await;
    }
    let fuel = publish_catalogue_agent_in(
        repos,
        author_id,
        author_tenant,
        "Fuel Coach",
        "You feed.",
        AgentCategory::Nutrition,
    )
    .await;
    let fuel_handle = handle_of(&resources, fuel).await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;

    let nutrition = send(router.clone(), &auth, &conv, "/discover NUTRITION").await;
    assert_eq!(
        install_postbacks(&nutrition),
        vec![format!("/discover install @{fuel_handle}")],
        "the Nutrition shelf holds exactly the fuel coach"
    );
    assert!(nutrition.assistant.message.content.contains("Fuel Coach"));
    assert!(!nutrition
        .assistant
        .message
        .content
        .contains("Threshold Coach"));

    let training = send(router, &auth, &conv, "/discover training").await;
    assert_eq!(
        install_postbacks(&training).len(),
        2,
        "both training coaches"
    );
    assert!(!training.assistant.message.content.contains("Fuel Coach"));
}

#[tokio::test]
async fn discover_searches_when_the_words_are_not_a_category() {
    let resources = create_test_server_resources().await.unwrap();
    let (author_id, author_tenant, _) =
        seed_user_tenant(&resources, "search-author@test.com", "professional").await;
    let (_user_id, _tenant_id, auth) =
        seed_user_tenant(&resources, "search-list@test.com", "professional").await;
    let repos = &resources.common.repos;
    let taper = publish_catalogue_agent(
        repos,
        author_id,
        author_tenant,
        "Marathon Taper Coach",
        "You taper.",
    )
    .await;
    publish_catalogue_agent(
        repos,
        author_id,
        author_tenant,
        "Hill Repeats Coach",
        "You climb.",
    )
    .await;
    let taper_handle = handle_of(&resources, taper).await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;

    let hit = send(router.clone(), &auth, &conv, "/discover marathon taper").await;
    assert_eq!(
        install_postbacks(&hit),
        vec![format!("/discover install @{taper_handle}")],
        "a multi-word search matches on the title"
    );
    assert!(
        !actions(&hit)
            .iter()
            .any(|a| a.value.starts_with("/discover more")),
        "a search is never paged"
    );

    let miss = send(router, &auth, &conv, "/discover nothing like this").await;
    assert_eq!(
        miss.assistant.message.content,
        rendered(&resources, KEY_DISCOVER_EMPTY, &["nothing like this"])
    );
    assert!(actions(&miss).is_empty());
}

// ============================================================================
// /discover install
// ============================================================================

#[tokio::test]
async fn discover_install_by_handle_installs_once_and_teaches_agent_add() {
    let resources = create_test_server_resources().await.unwrap();
    let (author_id, author_tenant, _) =
        seed_user_tenant(&resources, "install-author@test.com", "professional").await;
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "install-user@test.com", "professional").await;
    select_own_agent(&resources.common.repos, user_id, tenant_id).await;
    let origin = publish_catalogue_agent(
        &resources.common.repos,
        author_id,
        author_tenant,
        "Recovery Coach",
        "You are the recovery coach.",
    )
    .await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;
    let (events, _guard) = capture_notify();

    let usage = send(router.clone(), &auth, &conv, "/discover install").await;
    assert_eq!(
        usage.assistant.message.content,
        rendered(&resources, KEY_DISCOVER_INSTALL_USAGE, &[])
    );
    let unknown = send(
        router.clone(),
        &auth,
        &conv,
        "/discover install @nobody-here",
    )
    .await;
    assert_eq!(
        unknown.assistant.message.content,
        rendered(
            &resources,
            KEY_DISCOVER_INSTALL_UNKNOWN_HANDLE,
            &["@nobody-here"]
        )
    );
    assert!(actions(&unknown).is_empty());
    assert!(
        named(&events, "agent.installed").is_empty(),
        "nothing was installed"
    );

    let installed = send(
        router.clone(),
        &auth,
        &conv,
        "/discover install @recovery-coach",
    )
    .await;
    assert_eq!(actions_title(&installed), Some("Recovery Coach"));
    assert_eq!(
        installed.assistant.message.content,
        rendered(
            &resources,
            KEY_DISCOVER_INSTALLED,
            &["Recovery Coach", "recovery-coach"]
        )
    );
    let buttons = actions(&installed);
    assert_eq!(buttons.len(), 1);
    assert_eq!(buttons[0].action_type, "postback");
    assert_eq!(buttons[0].value, "/agent add @recovery-coach");
    assert_eq!(
        buttons[0].label,
        rendered(&resources, KEY_DISCOVER_ADD_LABEL, &[])
    );

    let handle = AgentHandle::parse("recovery-coach").unwrap();
    let member = resources
        .common
        .repos
        .agents
        .find_installed_by_handle(&handle, user_id, tenant_id)
        .await
        .unwrap()
        .expect("the catalogue agent on the athlete's team resolves by handle");
    assert_eq!(member.id, origin, "installed as itself, never as a copy");
    assert_eq!(member.forked_from, None);
    assert_eq!(member.title, "Recovery Coach");
    let emitted = only(&events, "agent.installed");
    assert_eq!(emitted.field("user_id"), user_id.to_string());
    assert_eq!(emitted.field("tenant_id"), tenant_id.to_string());
    assert_eq!(emitted.field("agent_slug"), origin.to_string());

    // A second install is the same hint and no second membership.
    let again = send(router, &auth, &conv, "/discover install @recovery-coach").await;
    assert_eq!(
        again.assistant.message.content,
        rendered(
            &resources,
            KEY_DISCOVER_INSTALL_ALREADY,
            &["Recovery Coach", "recovery-coach"]
        )
    );
    assert_eq!(actions(&again)[0].value, "/agent add @recovery-coach");
    let library = resources
        .common
        .repos
        .store_listings
        .get_installed_agents(user_id, tenant_id)
        .await
        .unwrap();
    assert_eq!(
        library.iter().map(|a| a.id).collect::<Vec<_>>(),
        vec![origin],
        "one membership on the origin, however many times it is asked for"
    );
    assert_eq!(named(&events, "agent.installed").len(), 1, "counted once");
}

/// carnet#1098: an agent the athlete only chatted with is not installed, so
/// `/discover install` installs it — the usage row becomes the membership,
/// its counters kept — rather than answering "already installed".
#[tokio::test]
async fn discover_install_turns_an_agent_only_used_into_a_membership() {
    let resources = create_test_server_resources().await.unwrap();
    let (author_id, author_tenant, _) =
        seed_user_tenant(&resources, "used-author@test.com", "professional").await;
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "used-user@test.com", "professional").await;
    select_own_agent(&resources.common.repos, user_id, tenant_id).await;
    let origin = publish_catalogue_agent(
        &resources.common.repos,
        author_id,
        author_tenant,
        "Recovery Coach",
        "You are the recovery coach.",
    )
    .await;
    let repos = &resources.common.repos;
    for _ in 0..2 {
        assert!(repos
            .agents
            .record_usage(&origin.to_string(), user_id, tenant_id)
            .await
            .unwrap());
    }
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;
    let (events, _guard) = capture_notify();

    let installed = send(router, &auth, &conv, "/discover install @recovery-coach").await;
    assert_eq!(
        installed.assistant.message.content,
        rendered(
            &resources,
            KEY_DISCOVER_INSTALLED,
            &["Recovery Coach", "recovery-coach"]
        ),
        "using an agent is not having installed it"
    );
    assert_eq!(named(&events, "agent.installed").len(), 1);
    let library: Vec<_> = repos
        .store_listings
        .get_installed_agents(user_id, tenant_id)
        .await
        .unwrap()
        .iter()
        .map(|a| a.id)
        .collect();
    assert_eq!(library, vec![origin]);
    let state = repos
        .agents
        .get_user_preferences(&origin.to_string(), user_id)
        .await
        .unwrap();
    assert!(state.is_member, "the install made it a membership");
    let uses = state.use_count;
    assert_eq!(
        uses, 2,
        "the usage row became the membership, counters kept"
    );
}

// ============================================================================
// /group create
// ============================================================================

/// A thread `/reset` archived is adopted as the room like any other empty
/// one: the dispatcher reactivates it under the cap before `/group create`
/// runs, so the room holds a slot rather than being created uncapped beside it.
#[tokio::test]
async fn group_create_in_an_archived_empty_thread_adopts_it_and_takes_its_slot() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "group-archived@test.com", "professional").await;
    seed_selected_agent(&resources, user_id, tenant_id, "Club Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;
    let chat = &resources.common.repos.chat;
    let user = user_id.to_string();
    assert!(chat
        .archive_conversation(&conv, &user, tenant_id)
        .await
        .unwrap());
    assert_eq!(chat.count_conversations(&user, tenant_id).await.unwrap(), 0);

    send(router, &auth, &conv, "/group create Sunday Runners").await;

    let thread = chat
        .get_conversation(&conv, &user, tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        thread.group_id.is_some(),
        "the archived empty thread became the group chat"
    );
    assert_eq!(thread.title, "Sunday Runners");
    assert!(thread.archived_at.is_none(), "the room is active");
    assert_eq!(
        chat.count_conversations(&user, tenant_id).await.unwrap(),
        1,
        "the room holds exactly one slot, and no second thread was created"
    );
    assert_eq!(
        chat.list_conversations(
            &user,
            tenant_id,
            50,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All
        )
        .await
        .unwrap()
        .items
        .len(),
        1
    );
}

/// The personal thread is never adopted as a room, however empty: it is the
/// one Home opens and the coach posts into (carnet#840). The room is filed
/// beside it, and the thread stays the athlete's own. The answer stays there
/// too, so its invite button names the new group and works from Home, a
/// thread that names no group (carnet#1187).
#[tokio::test]
async fn group_create_in_the_personal_thread_files_the_room_beside_it() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "group-personal@test.com", "professional").await;
    seed_selected_agent(&resources, user_id, tenant_id, "Club Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    // "+" on Home opens the athlete's personal thread.
    let resp = AxumTestRequest::post("/api/chat/personal/topics")
        .header("authorization", &auth)
        .json(&json!({}))
        .send(router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::CREATED);
    let opened: OpenTopicResponse = resp.json();
    let personal = opened.conversation;
    assert!(personal.personal);

    let reply = send(
        router.clone(),
        &auth,
        &personal.id,
        "/group create Sunday Runners",
    )
    .await;
    assert!(
        reply.rotated_to_conversation_id.is_none(),
        "Home never opens a room, so the athlete stays on their personal thread"
    );

    let chat = &resources.common.repos.chat;
    let user = user_id.to_string();
    let thread = chat
        .get_conversation(&personal.id, &user, tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert!(thread.group_id.is_none(), "the personal thread is no room");
    assert!(
        thread.personal,
        "and it stays the athlete's personal thread"
    );
    let listed = chat
        .list_conversations(
            &user,
            tenant_id,
            50,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    let room = listed
        .iter()
        .find(|c| c.title == "Sunday Runners")
        .expect("the room got a conversation of its own");
    let group_id = room.group_id.as_deref().expect("the room is the group's");
    assert!(!room.personal);

    // Pressed on Home, the button invites to the group just made.
    let buttons = actions(&reply);
    assert_eq!(buttons.len(), 1, "the answer carries one invite button");
    assert_eq!(
        buttons[0].value,
        format!("/group invite {group_id}"),
        "the button names the group it invites to"
    );
    let invite = send(router, &auth, &personal.id, &buttons[0].value).await;
    let invites = resources
        .common
        .repos
        .groups
        .list_invites(group_id)
        .await
        .unwrap();
    assert_eq!(invites.len(), 1, "one invite, to the new group");
    let body = &invite.assistant.message.content;
    assert!(
        body.contains("Sunday Runners") && body.contains(&invites[0].code),
        "the invite names the group just created: {body}"
    );
}

#[tokio::test]
async fn group_create_in_a_fresh_thread_binds_it_to_the_new_group() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "group-create@test.com", "professional").await;
    let agent_id = seed_selected_agent(&resources, user_id, tenant_id, "Club Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;
    // Selected after the thread was bound: neither the thread nor the room it
    // becomes answers with it, so no group created there runs it.
    let selected = seed_selected_agent(&resources, user_id, tenant_id, "Other Coach").await;
    assert_ne!(selected, agent_id);
    let (events, _guard) = capture_notify();

    let reply = send(router.clone(), &auth, &conv, "/group create Sunday Runners").await;
    assert_eq!(actions_title(&reply), Some("Sunday Runners"));
    assert_eq!(
        reply.assistant.message.content,
        rendered(
            &resources,
            KEY_GROUP_CREATED,
            &["Sunday Runners", "Club Coach"]
        )
    );
    let buttons = actions(&reply);
    assert_eq!(buttons.len(), 1);
    assert_eq!(
        buttons[0].label,
        rendered(&resources, KEY_GROUP_INVITE_LABEL, &[])
    );

    let repos = &resources.common.repos;
    let thread = repos
        .chat
        .get_conversation(&conv, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    let group_id = thread
        .group_id
        .clone()
        .expect("the empty thread became the group chat");
    assert_eq!(
        buttons[0].value,
        format!("/group invite {group_id}"),
        "the button names the group it invites to"
    );
    assert_eq!(thread.agent_id, None, "the room follows its group's agent");
    assert_eq!(thread.title, "Sunday Runners");
    let group = repos
        .groups
        .get_group(&group_id, tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(group.agent_id, agent_id);
    let owner = repos
        .groups
        .get_member(&group_id, user_id)
        .await
        .unwrap()
        .expect("the creator is a member");
    assert_eq!(owner.role, GroupRole::Owner);
    let created = only(&events, "group.created");
    assert_eq!(created.field("group_id"), group_id);

    // The thread now has a group, so a second create files a new group
    // conversation beside it and leaves this one bound where it was.
    send(router, &auth, &conv, "/group create Second Wind").await;
    let listed = repos
        .chat
        .list_conversations(
            &user_id.to_string(),
            tenant_id,
            50,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    let second = listed
        .iter()
        .find(|c| c.title == "Second Wind")
        .expect("the second group got its own conversation");
    let second_record = repos
        .chat
        .get_conversation(&second.id, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        second_record.agent_id, None,
        "the room follows its group's agent"
    );
    let second_group = second_record
        .group_id
        .expect("the second conversation is its group's room");
    assert_ne!(second_group, group_id, "the second room is the new group's");
    let second_group = repos
        .groups
        .get_group(&second_group, tenant_id)
        .await
        .unwrap()
        .expect("the second group exists");
    assert_eq!(
        second_group.agent_id, agent_id,
        "bug: a group created in a room does not run the agent the room runs"
    );
    let unchanged = repos
        .chat
        .get_conversation(&conv, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.group_id.as_deref(), Some(group_id.as_str()));
    assert_eq!(named(&events, "group.created").len(), 2);
}

#[tokio::test]
async fn group_create_in_a_thread_with_history_files_a_group_conversation_beside_it() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "group-history@test.com", "professional").await;
    let agent_id = seed_selected_agent(&resources, user_id, tenant_id, "Evening Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;
    let repos = &resources.common.repos;
    repos
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv,
            user_id: &user_id.to_string(),
            role: "user",
            content: "How was my week?",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    send(router, &auth, &conv, "/group create Evening Club").await;

    let thread = repos
        .chat
        .get_conversation(&conv, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(thread.group_id, None, "a thread with history is left alone");
    assert_eq!(thread.title, "Cmd Test");
    let listed = repos
        .chat
        .list_conversations(
            &user_id.to_string(),
            tenant_id,
            50,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    let club = listed
        .iter()
        .find(|c| c.title == "Evening Club")
        .expect("the group got its own conversation");
    let record = repos
        .chat
        .get_conversation(&club.id, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    let group = repos
        .groups
        .get_group(record.group_id.as_deref().unwrap(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(group.name, "Evening Club");
    assert_eq!(group.agent_id, agent_id);
    assert_eq!(record.agent_id, None, "the room follows its group's agent");
    assert_eq!(
        record.model, MODEL,
        "the group conversation inherits the thread's model"
    );
}

/// `/group create` typed in a group chat — a coach in one group's room making
/// another — moves the coach onto the new group's chat and files the
/// command's answer there, never in the room it was typed in. Its invite
/// button then lives where `/group invite` resolves the new group, not the
/// one the coach was in (carnet#1186).
#[tokio::test]
async fn group_create_in_a_group_chat_moves_the_creator_and_its_answer_to_the_new_group() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "group-from-room@test.com", "professional").await;
    seed_selected_agent(&resources, user_id, tenant_id, "Club Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let room = create_conversation(router.clone(), &auth).await;
    let adopted = send(router.clone(), &auth, &room, "/group create First Club").await;
    assert!(
        adopted.rotated_to_conversation_id.is_none(),
        "an empty thread becomes the room in place"
    );
    let repos = &resources.common.repos;
    let user = user_id.to_string();
    let first_group = repos
        .chat
        .get_conversation(&room, &user, tenant_id)
        .await
        .unwrap()
        .unwrap()
        .group_id
        .expect("the thread is the first group's room");

    let reply = send(router.clone(), &auth, &room, "/group create Coacher JF").await;

    let created = reply
        .rotated_to_conversation_id
        .clone()
        .expect("the coach is moved onto the new group's chat");
    let record = repos
        .chat
        .get_conversation(&created, &user, tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        record.title, "Coacher JF",
        "the chat the coach is moved onto is the new group's, named after it"
    );
    let second_group = record
        .group_id
        .expect("the new chat is bound to the new group");
    assert_ne!(
        second_group, first_group,
        "the new chat is bound to the group just created, not the room's"
    );
    assert!(
        reply.welcome_message.is_none(),
        "the new chat's welcome is read with it, never drawn under the room"
    );

    let announced = rendered(&resources, KEY_GROUP_CREATED, &["Coacher JF", "Club Coach"]);
    let in_room = repos
        .chat
        .get_messages(&room, &user, tenant_id)
        .await
        .unwrap();
    assert!(
        in_room
            .iter()
            .all(|m| m.content != "/group create Coacher JF" && m.content != announced),
        "the room the command was typed in holds none of it"
    );
    let in_new = repos
        .chat
        .get_messages(&created, &user, tenant_id)
        .await
        .unwrap();
    let line = in_new
        .iter()
        .find(|m| m.content == "/group create Coacher JF")
        .expect("the command line is filed in the new chat");
    let answer = in_new
        .iter()
        .find(|m| m.content == announced)
        .expect("the answer is filed in the new chat");
    assert_eq!(
        line.id, reply.user_message.id,
        "the turn reports the line under the id it was filed with"
    );
    assert_eq!(
        answer.id, reply.assistant.message.id,
        "the turn reports the answer under the id it was filed with"
    );
    assert_eq!(
        line.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON),
        "the moved line is still stamped a command, so no prompt replays it"
    );
    assert_eq!(
        answer.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON),
        "the moved answer is still stamped a command, so no prompt replays it"
    );
    let button = format!("/group invite {second_group}");
    assert!(
        answer
            .content_blocks
            .as_deref()
            .is_some_and(|blocks| blocks.contains(&button)),
        "the invite button is kept with the answer"
    );

    // Pressed where it now lives, the button invites to the new group.
    let invite = send(router, &auth, &created, &button).await;
    let body = &invite.assistant.message.content;
    assert!(
        body.contains("Coacher JF"),
        "the invite names the group just created: {body}"
    );
    assert!(
        !body.contains("First Club"),
        "the invite is never for the room the command was typed in: {body}"
    );
}

/// `/group create` in a room answered by an agent the caller cannot read is
/// never refused for it: the group runs the caller's own selection while they
/// read it, else the catalogue's default.
#[tokio::test]
async fn group_create_in_a_room_on_an_unreadable_agent_runs_the_callers_own_or_the_default() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (owner_id, owner_tenant, _owner_auth) =
        seed_user_tenant(&resources, "unread-owner@test.com", "professional").await;
    let private = seed_selected_agent(&resources, owner_id, owner_tenant, "Trail Coach").await;
    let house = publish_catalogue_agent(repos, owner_id, owner_tenant, "House Agent", "You coach.")
        .await
        .to_string();
    let router = ChatRoutes::routes(Arc::clone(&resources));

    for selection in ["own", "none", "unreadable"] {
        // A group each: it holds its owner and one athlete.
        let (group_id, code) = seed_group_with_invite(
            &resources,
            owner_id,
            owner_tenant,
            &private,
            GroupInviteKind::Member,
        )
        .await;
        let (member, tenant, auth) = seed_user_tenant(
            &resources,
            &format!("unread-{selection}@test.com"),
            "professional",
        )
        .await;
        let conv = create_conversation(router.clone(), &auth).await;
        send(router.clone(), &auth, &conv, &format!("/group join {code}")).await;
        let expected = match selection {
            "own" => seed_selected_agent(&resources, member, tenant, "Own Coach").await,
            "unreadable" => {
                repos
                    .tenants
                    .set_selected_agent(tenant, member, Some(&private))
                    .await
                    .unwrap();
                house.clone()
            }
            _ => house.clone(),
        };
        let user = member.to_string();
        let room = repos
            .chat
            .find_group_conversation(&user, tenant, &group_id.to_string())
            .await
            .unwrap()
            .expect("joining files the member's room");
        assert_eq!(
            answering_agent::answering_agent(repos, &room, &user, tenant)
                .await
                .unwrap()
                .map(|agent| agent.id.to_string()),
            Some(private.clone()),
            "fixture precondition: the group's agent answers the room"
        );
        assert!(
            repos
                .agents
                .get_by_id(&private, member, tenant)
                .await
                .unwrap()
                .is_none(),
            "fixture precondition: the member cannot read it"
        );

        let reply = send(router.clone(), &auth, &room.id, "/group create Mine").await;
        let created = repos
            .groups
            .list_groups_for_user(member)
            .await
            .unwrap()
            .into_iter()
            .find(|group| group.name == "Mine")
            .unwrap_or_else(|| {
                panic!(
                    "bug: refused with selection {selection}: {}",
                    reply.assistant.message.content
                )
            });
        assert_eq!(created.agent_id, expected, "selection {selection}");
    }
}

#[tokio::test]
async fn group_create_refuses_without_a_name_or_an_agent() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, _tenant_id, auth) =
        seed_user_tenant(&resources, "group-refuse@test.com", "professional").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;

    let bare = send(router.clone(), &auth, &conv, "/group create").await;
    assert_eq!(
        bare.assistant.message.content,
        rendered(&resources, KEY_GROUP_CREATE_USAGE, &[])
    );
    let no_coach = send(router, &auth, &conv, "/group create Nameless Riders").await;
    assert_eq!(
        no_coach.assistant.message.content,
        rendered(&resources, KEY_GROUP_CREATE_NO_AGENT, &[])
    );
    assert!(actions(&no_coach).is_empty());
    let groups = resources
        .common
        .repos
        .groups
        .list_groups_for_user(user_id)
        .await
        .unwrap();
    assert!(groups.is_empty(), "no group without a coach");
}

#[tokio::test]
async fn group_create_on_a_starter_tenant_applies_the_starter_cap_like_the_rest_route() {
    // POST /api/groups resolves the tenant plan's tier and hands it to the
    // service, which refuses only a plan without group coaching. Starter
    // includes group coaching, so a Starter owner creates a group there — and
    // here, clamped to Starter's member cap.
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "group-starter@test.com", "starter").await;
    seed_selected_agent(&resources, user_id, tenant_id, "Starter Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;

    let reply = send(router, &auth, &conv, "/group create Starter Squad").await;
    assert_eq!(actions_title(&reply), Some("Starter Squad"));

    let repos = &resources.common.repos;
    let thread = repos
        .chat
        .get_conversation(&conv, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    let group = repos
        .groups
        .get_group(thread.group_id.as_deref().unwrap(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    let starter_cap = i32::try_from(tier_strategy_for("starter").max_members_per_group()).unwrap();
    assert_eq!(
        group.max_members, starter_cap,
        "clamped to the Starter tier"
    );
}

#[tokio::test]
async fn group_create_is_refused_by_the_policy_for_a_plain_member_until_the_tenant_opens_it() {
    let resources = create_test_server_resources().await.unwrap();
    let (owner_id, tenant_id, _owner_auth) =
        seed_user_tenant(&resources, "policy-owner@test.com", "professional").await;
    let (member_id, member_auth) =
        seed_tenant_member(&resources, "policy-member@test.com", tenant_id, false).await;
    seed_selected_agent(&resources, member_id, tenant_id, "Member Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &member_auth).await;
    let repos = &resources.common.repos;

    // The default policy reserves creation to the tenant's admins.
    let refused = send(
        router.clone(),
        &member_auth,
        &conv,
        "/group create Members Club",
    )
    .await;
    assert_eq!(
        refused.assistant.message.content,
        rendered(&resources, KEY_GROUP_CREATE_FORBIDDEN, &[])
    );
    assert!(actions(&refused).is_empty());
    assert!(repos
        .groups
        .list_groups_for_user(member_id)
        .await
        .unwrap()
        .is_empty());

    // The tenant opens creation to everyone — the same admin-config key the
    // REST create route and GET /api/groups/permissions read.
    let tenant = tenant_id.to_string();
    let owner = owner_id.to_string();
    let everyone = json!("everyone");
    admin_config_repository(&resources.agent.database)
        .set_override(SetOverrideParams {
            category: GROUP_PERMISSIONS_CATEGORY,
            key: GROUP_CREATION_POLICY_KEY,
            value: &everyone,
            data_type: ConfigDataType::Enum,
            admin_user_id: &owner,
            scope: ConfigScope::Tenant(&tenant),
            reason: Some("open group creation to every member"),
        })
        .await
        .unwrap();

    let created = send(router, &member_auth, &conv, "/group create Members Club").await;
    assert_eq!(actions_title(&created), Some("Members Club"));
    let groups = repos.groups.list_groups_for_user(member_id).await.unwrap();
    assert_eq!(groups.len(), 1);
    let group = repos
        .groups
        .get_group(&groups[0].id.to_string(), tenant_id)
        .await
        .unwrap()
        .expect("filed under the member's tenant");
    assert_eq!(group.owner_id, member_id);
}

/// The group a `/group create` sent in the fresh thread `conv` made: the
/// command binds that thread to it.
async fn group_bound_to(
    resources: &Arc<ServerContext>,
    conv: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> CoachingGroup {
    let repos = &resources.common.repos;
    let thread = repos
        .chat
        .get_conversation(conv, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    repos
        .groups
        .get_group(
            thread
                .group_id
                .as_deref()
                .expect("the thread became the room"),
            tenant_id,
        )
        .await
        .unwrap()
        .unwrap()
}

/// A coach who creates a group is its human coach at once, with no coach
/// invite to redeem, and still its owner.
#[tokio::test]
async fn group_create_by_a_coach_attaches_them_as_its_human_coach() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "group-coach@test.com", "professional").await;
    let repos = &resources.common.repos;
    repos.users.set_manages_roster(user_id, true).await.unwrap();
    seed_selected_agent(&resources, user_id, tenant_id, "Club Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;

    send(router, &auth, &conv, "/group create Les Rouleurs").await;

    let group = group_bound_to(&resources, &conv, user_id, tenant_id).await;
    assert_eq!(group.coach_user_id, Some(user_id));
    let owner = repos
        .groups
        .get_member(&group.id.to_string(), user_id)
        .await
        .unwrap()
        .expect("the creator is a member");
    assert_eq!(owner.role, GroupRole::Owner);
    assert_eq!(
        repos
            .groups
            .list_groups_coached_by(user_id)
            .await
            .unwrap()
            .len(),
        1,
        "the group is on the coach's roster"
    );
}

/// Neither an athlete nor a platform admin who is no coach takes the coach
/// seat by creating a group: it waits for a coach to redeem a coach invite.
#[tokio::test]
async fn group_create_by_a_non_coach_leaves_the_group_coachless() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    for (email, is_admin) in [
        ("group-athlete@test.com", false),
        ("group-admin@test.com", true),
    ] {
        let (user_id, tenant_id, auth) = seed_user_tenant(&resources, email, "professional").await;
        repos
            .users
            .set_admin_status(user_id, is_admin)
            .await
            .unwrap();
        seed_selected_agent(&resources, user_id, tenant_id, "Club Coach").await;
        let router = ChatRoutes::routes(Arc::clone(&resources));
        let conv = create_conversation(router.clone(), &auth).await;

        send(router, &auth, &conv, "/group create Sunday Runners").await;

        let group = group_bound_to(&resources, &conv, user_id, tenant_id).await;
        assert_eq!(group.coach_user_id, None, "{email} is not its coach");
    }
}

/// A coach whose coach access is still waiting gets the group they create
/// named on that request, so the grant attaches them to it.
#[tokio::test]
async fn group_create_by_a_coach_awaiting_access_names_it_on_their_request() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "group-pending@test.com", "professional").await;
    let repos = &resources.common.repos;
    assert!(repos
        .coach_access_requests
        .open(&CoachAccessRequest::pending(
            user_id,
            None,
            Timestamp::now()
        ))
        .await
        .unwrap());
    seed_selected_agent(&resources, user_id, tenant_id, "Club Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &auth).await;

    send(router, &auth, &conv, "/group create Les Rouleurs").await;

    let group = group_bound_to(&resources, &conv, user_id, tenant_id).await;
    assert_eq!(group.coach_user_id, None, "asking grants nothing");
    let request = repos
        .coach_access_requests
        .latest_for_user(user_id)
        .await
        .unwrap()
        .expect("the request stands");
    assert_eq!(request.status, CoachAccessStatus::Pending);
    assert_eq!(request.group_id, Some(group.id));
    assert_eq!(
        request.group_tenant_id.as_deref(),
        Some(tenant_id.to_string().as_str())
    );
}

// ============================================================================
// /group join
// ============================================================================

/// A group owned by `owner_id` with one open invite of `kind`; returns the
/// group id and the invite code.
async fn seed_group_with_invite(
    resources: &Arc<ServerContext>,
    owner_id: Uuid,
    tenant_id: TenantId,
    agent_id: &str,
    kind: GroupInviteKind,
) -> (Uuid, String) {
    let request = CreateGroupRequest {
        name: "Trail Crew".to_owned(),
        description: None,
        agent_id: agent_id.to_owned(),
        max_members: None,
        coach_user_id: None,
    };
    let group = resources
        .group_service()
        .create_group(&request, owner_id, tenant_id, &ProfessionalTierStrategy)
        .await
        .unwrap();
    let invite = resources
        .group_service()
        .create_invite(group.id, owner_id, tenant_id, None, None, kind)
        .await
        .unwrap();
    (group.id, invite.code)
}

#[tokio::test]
async fn group_join_by_code_adds_the_member_and_files_their_group_conversation() {
    let resources = create_test_server_resources().await.unwrap();
    let (owner_id, owner_tenant, _owner_auth) =
        seed_user_tenant(&resources, "join-owner@test.com", "professional").await;
    let agent_id = seed_selected_agent(&resources, owner_id, owner_tenant, "Trail Coach").await;
    let (group_id, code) = seed_group_with_invite(
        &resources,
        owner_id,
        owner_tenant,
        &agent_id,
        GroupInviteKind::Member,
    )
    .await;
    let (member_id, member_tenant, member_auth) =
        seed_user_tenant(&resources, "join-member@test.com", "professional").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv = create_conversation(router.clone(), &member_auth).await;
    let repos = &resources.common.repos;
    let (events, _guard) = capture_notify();

    let joined = send(
        router.clone(),
        &member_auth,
        &conv,
        &format!("/group join {code}"),
    )
    .await;
    assert_eq!(
        joined.assistant.message.content,
        format!(
            "{}\n\n{}",
            rendered(&resources, KEY_GROUP_JOINED, &["Trail Crew"]),
            rendered(&resources, KEY_GROUP_COACH_SHARING_PENDING, &[])
        )
    );
    let member = repos
        .groups
        .get_member(&group_id.to_string(), member_id)
        .await
        .unwrap()
        .expect("joined as a member");
    assert_eq!(member.role, GroupRole::Member);
    let joined_event = only(&events, "group.joined");
    assert_eq!(joined_event.field("group_id"), group_id.to_string());
    assert_eq!(joined_event.field("tenant_id"), owner_tenant.to_string());

    // The group is now in the member's own list, as their group-scoped
    // conversation under their own tenant.
    let listed = repos
        .chat
        .list_conversations(
            &member_id.to_string(),
            member_tenant,
            50,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    let rows: Vec<_> = listed.iter().filter(|c| c.title == "Trail Crew").collect();
    assert_eq!(rows.len(), 1, "one group conversation for the member");
    let record = repos
        .chat
        .get_conversation(&rows[0].id, &member_id.to_string(), member_tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        record.group_id.as_deref(),
        Some(group_id.to_string().as_str())
    );
    assert_eq!(record.agent_id, None, "the room follows its group's agent");
    let group = repos
        .groups
        .get_group(&group_id.to_string(), owner_tenant)
        .await
        .unwrap()
        .expect("the group exists");
    assert_eq!(
        group.agent_id, agent_id,
        "the group runs the owner's agent, so the member's room does"
    );
    assert_eq!(record.model, MODEL);

    // Joining twice names the group and files nothing more.
    let again = send(
        router.clone(),
        &member_auth,
        &conv,
        &format!("/group join {code}"),
    )
    .await;
    assert_eq!(
        again.assistant.message.content,
        rendered(&resources, KEY_GROUP_JOIN_ALREADY_MEMBER, &["Trail Crew"])
    );
    let listed = repos
        .chat
        .list_conversations(
            &member_id.to_string(),
            member_tenant,
            50,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    assert_eq!(listed.iter().filter(|c| c.title == "Trail Crew").count(), 1);
    assert_eq!(named(&events, "group.joined").len(), 1);

    // An unusable code gets the one fixed refusal, which never echoes it.
    for text in ["/group join", "/group join ZZZZ9999"] {
        let refused = send(router.clone(), &member_auth, &conv, text).await;
        assert_eq!(
            refused.assistant.message.content,
            rendered(&resources, KEY_GROUP_JOIN_INVALID_CODE, &[])
        );
        assert!(!refused.assistant.message.content.contains("ZZZZ9999"));
    }
}

#[tokio::test]
async fn group_join_with_a_coach_invite_attaches_an_eligible_roster_coach_only() {
    let resources = create_test_server_resources().await.unwrap();
    let (owner_id, owner_tenant, _owner_auth) =
        seed_user_tenant(&resources, "coachjoin-owner@test.com", "professional").await;
    let agent_id = seed_selected_agent(&resources, owner_id, owner_tenant, "Trail Coach").await;
    let (group_id, code) = seed_group_with_invite(
        &resources,
        owner_id,
        owner_tenant,
        &agent_id,
        GroupInviteKind::Coach,
    )
    .await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let repos = &resources.common.repos;

    // An athlete from another tenant is not eligible: the code reads as unusable.
    let (_outsider_id, _outsider_tenant, outsider_auth) =
        seed_user_tenant(&resources, "coachjoin-outsider@test.com", "professional").await;
    let outsider_conv = create_conversation(router.clone(), &outsider_auth).await;
    let refused = send(
        router.clone(),
        &outsider_auth,
        &outsider_conv,
        &format!("/group join {code}"),
    )
    .await;
    assert_eq!(
        refused.assistant.message.content,
        rendered(&resources, KEY_GROUP_JOIN_INVALID_CODE, &[])
    );
    assert!(!refused.assistant.message.content.contains(&code));
    let untouched = repos
        .groups
        .get_group(&group_id.to_string(), owner_tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(untouched.coach_user_id, None);

    // A roster-managing agent in the group's tenant is attached, not enrolled.
    let (coach_user_id, coach_auth) =
        seed_tenant_member(&resources, "coachjoin-coach@test.com", owner_tenant, true).await;
    let coach_conv = create_conversation(router.clone(), &coach_auth).await;
    let attached = send(
        router,
        &coach_auth,
        &coach_conv,
        &format!("/group join {code}"),
    )
    .await;
    assert_eq!(
        attached.assistant.message.content,
        rendered(&resources, KEY_GROUP_JOINED_AS_COACH, &["Trail Crew"])
    );
    let group = repos
        .groups
        .get_group(&group_id.to_string(), owner_tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(group.coach_user_id, Some(coach_user_id));
    assert!(repos
        .groups
        .get_member(&group_id.to_string(), coach_user_id)
        .await
        .unwrap()
        .is_none());
    // The coach is filed the group's chat as its creator is: the fresh thread
    // the code was typed in, holding only command rows, becomes it.
    let listed = repos
        .chat
        .list_conversations(
            &coach_user_id.to_string(),
            owner_tenant,
            50,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    let threads: Vec<_> = listed
        .iter()
        .filter(|c| c.group_id.as_deref() == Some(group_id.to_string().as_str()))
        .collect();
    assert_eq!(threads.len(), 1, "the coach gets one group thread");
    assert_eq!(threads[0].id, coach_conv);
    assert_eq!(threads[0].title, "Trail Crew");

    // Re-redeeming as the coach already attached files nothing more.
    let again = send(
        ChatRoutes::routes(Arc::clone(&resources)),
        &coach_auth,
        &coach_conv,
        &format!("/group join {code}"),
    )
    .await;
    assert_eq!(
        again.assistant.message.content,
        rendered(&resources, KEY_GROUP_JOINED_AS_COACH, &["Trail Crew"])
    );
    let relisted = repos
        .chat
        .list_conversations(
            &coach_user_id.to_string(),
            owner_tenant,
            50,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    assert_eq!(
        relisted
            .iter()
            .filter(|c| c.group_id.as_deref() == Some(group_id.to_string().as_str()))
            .count(),
        1
    );
}

/// A coach with no TrainingPeaks coach account — an Intervals.icu coach — is
/// refused a group's coach invite until an admin grants `manages_roster`
/// (carnet#643), is attached once it is granted, and keeps the grant through
/// the reconciler's revoke a TrainingPeaks disconnect runs.
#[tokio::test]
async fn an_admin_grant_lets_a_coach_without_trainingpeaks_join_as_coach() {
    let resources = create_test_server_resources().await.unwrap();
    let (owner_id, owner_tenant, _owner_auth) =
        seed_user_tenant(&resources, "granted-owner@test.com", "professional").await;
    let agent_id = seed_selected_agent(&resources, owner_id, owner_tenant, "Trail Coach").await;
    let (group_id, code) = seed_group_with_invite(
        &resources,
        owner_id,
        owner_tenant,
        &agent_id,
        GroupInviteKind::Coach,
    )
    .await;
    let repos = &resources.common.repos;
    let (coach_user_id, coach_auth) =
        seed_tenant_member(&resources, "granted-coach@test.com", owner_tenant, false).await;
    let coach_conv =
        create_conversation(ChatRoutes::routes(Arc::clone(&resources)), &coach_auth).await;

    let refused = send(
        ChatRoutes::routes(Arc::clone(&resources)),
        &coach_auth,
        &coach_conv,
        &format!("/group join {code}"),
    )
    .await;
    assert_eq!(
        refused.assistant.message.content,
        rendered(&resources, KEY_GROUP_JOIN_INVALID_CODE, &[]),
        "without the grant the coach invite reads as unusable"
    );

    admin_ops::set_user_manages_roster(repos, coach_user_id, true, Some(owner_id))
        .await
        .unwrap();
    let attached = send(
        ChatRoutes::routes(Arc::clone(&resources)),
        &coach_auth,
        &coach_conv,
        &format!("/group join {code}"),
    )
    .await;
    assert_eq!(
        attached.assistant.message.content,
        rendered(&resources, KEY_GROUP_JOINED_AS_COACH, &["Trail Crew"])
    );
    let group = repos
        .groups
        .get_group(&group_id.to_string(), owner_tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(group.coach_user_id, Some(coach_user_id));

    // The revoke a TrainingPeaks disconnect runs takes back only what a coach
    // connection earned; this grant is the admin's.
    revoke_roster_for_coach_connection(repos, coach_user_id, owner_tenant)
        .await
        .unwrap();
    assert!(
        repos
            .users
            .get_global(coach_user_id)
            .await
            .unwrap()
            .unwrap()
            .manages_roster,
        "the TrainingPeaks reconciler never revokes an admin grant"
    );
}

/// Joining a group shares the athlete's training with its coach, and both are
/// told (carnet#786): the athlete's join reply names the coach and the way to
/// revoke it, the coach's copy of the group's chat gets a notice, and
/// `/group consent coach no` revokes the coach's read without touching peer
/// sharing.
#[tokio::test]
async fn group_join_tells_the_athlete_and_the_coach_and_coach_sharing_can_be_revoked() {
    let resources = create_test_server_resources().await.unwrap();
    let (owner_id, owner_tenant, _owner_auth) =
        seed_user_tenant(&resources, "sharing-owner@test.com", "professional").await;
    let agent_id = seed_selected_agent(&resources, owner_id, owner_tenant, "Trail Coach").await;
    let (group_id, coach_code) = seed_group_with_invite(
        &resources,
        owner_id,
        owner_tenant,
        &agent_id,
        GroupInviteKind::Coach,
    )
    .await;
    let member_code = resources
        .group_service()
        .create_invite(
            group_id,
            owner_id,
            owner_tenant,
            None,
            None,
            GroupInviteKind::Member,
        )
        .await
        .unwrap()
        .code;
    let repos = &resources.common.repos;

    // The coach attaches and is filed the group's chat.
    let (coach_user_id, coach_auth) =
        seed_tenant_member(&resources, "sharing-coach@test.com", owner_tenant, true).await;
    let coach_conv =
        create_conversation(ChatRoutes::routes(Arc::clone(&resources)), &coach_auth).await;
    send(
        ChatRoutes::routes(Arc::clone(&resources)),
        &coach_auth,
        &coach_conv,
        &format!("/group join {coach_code}"),
    )
    .await;
    let coach_name = repos
        .users
        .get_global(coach_user_id)
        .await
        .unwrap()
        .unwrap()
        .display_name
        .unwrap();

    // The athlete joins: the reply welcomes them and says their data now
    // reaches the coach, naming the coach and the revoke command.
    let (athlete_id, athlete_tenant, athlete_auth) =
        seed_user_tenant(&resources, "sharing-athlete@test.com", "professional").await;
    let athlete_conv =
        create_conversation(ChatRoutes::routes(Arc::clone(&resources)), &athlete_auth).await;
    let joined = send(
        ChatRoutes::routes(Arc::clone(&resources)),
        &athlete_auth,
        &athlete_conv,
        &format!("/group join {member_code}"),
    )
    .await;
    let sharing_line = rendered(&resources, KEY_GROUP_COACH_SHARING_NAMED, &[&coach_name]);
    assert!(sharing_line.contains(&coach_name));
    assert!(sharing_line.contains("/group consent coach no"));
    assert_eq!(
        joined.assistant.message.content,
        format!(
            "{}\n\n{sharing_line}",
            rendered(&resources, KEY_GROUP_JOINED, &["Trail Crew"])
        )
    );

    // Membership carries the coach grant; peer sharing stays opt-in.
    let member = repos
        .groups
        .get_member(&group_id.to_string(), athlete_id)
        .await
        .unwrap()
        .expect("joined as a member");
    assert!(member.coach_sharing_consent);
    assert!(!member.peer_sharing_consent);

    // The coach is told in their copy of the group's chat.
    let athlete_name = repos
        .users
        .get_global(athlete_id)
        .await
        .unwrap()
        .unwrap()
        .display_name
        .unwrap();
    let notice = rendered(
        &resources,
        KEY_GROUP_COACH_JOINED_NOTICE,
        &[&athlete_name, "Trail Crew"],
    );
    assert!(notice.contains("Trail Crew"));
    let coach_rows = repos
        .chat
        .get_messages(&coach_conv, &coach_user_id.to_string(), owner_tenant)
        .await
        .unwrap();
    let notices = coach_rows
        .iter()
        .filter(|m| m.role == "assistant" && m.content == notice)
        .count();
    assert_eq!(notices, 1, "one join notice reaches the coach");

    // The athlete revokes coach sharing from their group conversation.
    let athlete_group_conv = repos
        .chat
        .find_group_conversation(
            &athlete_id.to_string(),
            athlete_tenant,
            &group_id.to_string(),
        )
        .await
        .unwrap()
        .expect("the join filed the athlete's group conversation");
    let revoked = send(
        ChatRoutes::routes(Arc::clone(&resources)),
        &athlete_auth,
        &athlete_group_conv.id,
        "/group consent coach no",
    )
    .await;
    assert_eq!(
        revoked.assistant.message.content,
        rendered(
            &resources,
            KEY_GROUP_COACH_CONSENT_UPDATED,
            &[
                &rendered(&resources, KEY_GROUP_PEER_SHARING_OFF, &[]),
                "Trail Crew"
            ]
        )
    );
    let member = repos
        .groups
        .get_member(&group_id.to_string(), athlete_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!member.coach_sharing_consent, "the coach grant is revoked");
    assert!(!member.peer_sharing_consent, "peer sharing is untouched");
}
