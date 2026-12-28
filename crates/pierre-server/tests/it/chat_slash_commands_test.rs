// ABOUTME: Integration tests for slash-command handling on the /api/chat/.../messages endpoint
// ABOUTME: Asserts web and mobile chat use the same dispatcher as the messaging channels
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;
use pierre_test_support::account::accept_current_terms;

use async_trait::async_trait;
use axum::http::StatusCode;
use common::{create_test_server_resources, create_test_server_resources_with_chat_provider};
use futures_util::stream;
use helpers::agent_fixtures::{install_catalogue_agent, publish_catalogue_agent};
use helpers::axum_test::AxumTestRequest;
use pierre_chat_pipeline::stages::persistence::get_conversation_history;
use pierre_contremaitre::messaging_strings::{
    KEY_AGENT_ASSIGN_FORBIDDEN, KEY_AGENT_CREATE_CARD_TITLE, KEY_AGENT_CREATE_DISCARDED,
    KEY_AGENT_CREATE_EMPTY, KEY_AGENT_CREATE_QUOTA, KEY_AGENT_REMOVE_GROUP_THREAD,
    KEY_AGENT_REMOVE_NOTHING, KEY_GUARDIAN_CONFIRM_NOT_FOUND,
};
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatMessage, ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, MessageRole,
    StreamChunk, TokenUsage,
};
use pierre_core::models::agents::{
    Agent, AgentCategory, AgentVisibility, CreateAgentRequest, CreateSystemAgentRequest,
    ListAgentsFilter,
};
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
};
use pierre_core::models::{AddMessageParams, COMMAND_FINISH_REASON};
use pierre_core::models::{ConnectionType, TenantId};
use pierre_core::models::{OnboardingState, Tenant, User, UserStatus};
use pierre_core::transport::TransportPolicy;
use pierre_core::usage_log;
use pierre_database::repositories::MemberReplay;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::{
    ChatMessageAction, ChatRoutes, ConversationListResponse, ConversationResponse,
    MessagesListResponse, ReplyBlockResponse, TurnResponse,
};
use pierre_test_support::log_capture::{capture_target, drain};

/// The controls a turn carries, or an empty slice when it carries none.
fn turn_actions(body: &TurnResponse) -> Vec<&ChatMessageAction> {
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
fn turn_actions_title(body: &TurnResponse) -> Option<&str> {
    body.assistant.blocks.iter().find_map(|block| match block {
        ReplyBlockResponse::Actions { title, .. } => title.as_deref(),
        _ => None,
    })
}
use dravr_tronc::dates::Timestamp;
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::task::spawn_blocking;
use uuid::Uuid;

/// Telegram's ceiling on a button's callback data; every postback a card
/// carries must fit, or the channel rejects the whole card.
const TELEGRAM_CALLBACK_DATA_MAX: usize = 64;

/// The persona the mock model proposes, fenced the way real models fence
/// JSON they were asked to return bare.
const PROPOSAL_JSON: &str = "```json\n{\"title\":\"Coach Tempo\",\
\"description\":\"Tempo runs for the marathon build.\",\
\"system_prompt\":\"You are a tempo-run coach.\",\
\"category\":\"training\",\"tags\":[\"tempo\",\"marathon\"]}\n```";

/// Answers every completion with [`PROPOSAL_JSON`] and keeps what it was
/// asked, so a test reads the excerpt the model was given rather than
/// inferring it from the reply.
///
/// Mock is test-only: the model boundary is the assertion point itself.
struct ProposalLlm {
    requests: Mutex<Vec<Vec<ChatMessage>>>,
}

impl ProposalLlm {
    fn new() -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The user message of the only completion requested so far.
    fn only_user_prompt(&self) -> String {
        let requests = self.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "exactly one completion expected");
        requests[0]
            .iter()
            .find(|m| matches!(m.role, MessageRole::User))
            .map(|m| m.content.clone())
            .expect("the proposal request carries a user message")
    }
}

#[async_trait]
impl LlmProvider for ProposalLlm {
    fn name(&self) -> &'static str {
        "proposal_mock"
    }
    fn display_name(&self) -> &'static str {
        "Proposal mock LLM"
    }
    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::SYSTEM_MESSAGES
    }
    fn default_model(&self) -> &'static str {
        "mock-model"
    }
    fn available_models(&self) -> &[String] {
        &[]
    }

    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
        self.requests.lock().unwrap().push(request.messages.clone());
        Ok(ChatResponse {
            replay_blocks: None,
            content: PROPOSAL_JSON.to_owned(),
            model: "mock-model".to_owned(),
            usage: Some(TokenUsage::new(12, 6, 18)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, request: &ChatRequest) -> Result<ChatStream, AppError> {
        self.requests.lock().unwrap().push(request.messages.clone());
        let chunk = StreamChunk {
            delta: PROPOSAL_JSON.to_owned(),
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        };
        Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

async fn seed_user_tenant(resources: &Arc<ServerContext>, email: &str) -> (Uuid, TenantId, String) {
    let password_hash = spawn_blocking(|| bcrypt::hash("Pass123!", bcrypt::DEFAULT_COST).unwrap())
        .await
        .unwrap();

    let mut user = User::new(
        email.to_owned(),
        password_hash,
        Some("Chat Cmd Test".to_owned()),
    );
    user.user_status = UserStatus::Active;
    user.approved_by = Some(user.id);
    user.approved_at = Some(Timestamp::now());

    let user_id = user.id;
    resources.common.repos.users.create(&user).await.unwrap();
    accept_current_terms(&resources.common.repos, user.id)
        .await
        .unwrap();

    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: "Chat Cmd Tenant".to_owned(),
        slug: format!("chat-cmd-{tenant_id}"),
        domain: None,
        plan: "professional".to_owned(),
        owner_user_id: user_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    // tenants.create() adds the owner to tenant_users automatically.
    resources
        .common
        .repos
        .tenants
        .create(&tenant)
        .await
        .unwrap();
    // Legacy tenant_id column mirrors tenant_users; keep them in sync
    // for the /api/chat endpoints that still read it.
    resources
        .common
        .repos
        .users
        .update_tenant_id(user_id, tenant_id)
        .await
        .unwrap();

    // Register a real (non-synthetic) provider so the onboarding gate
    // (the provider gate, removed in Phase 5) doesn't 403
    // before the slash dispatcher even runs. Slash commands don't consume
    // provider data, but the gate fires upstream of dispatch and counts
    // only non-synthetic connections.
    resources
        .common
        .repos
        .provider_connections
        .register_connection(user_id, tenant_id, "strava", &ConnectionType::OAuth, None)
        .await
        .unwrap();

    let token = resources
        .auth
        .auth_manager
        .generate_token(&user, &resources.auth.jwks_manager)
        .unwrap();

    (user_id, tenant_id, format!("Bearer {token}"))
}

async fn seed_agent(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    title: &str,
    description: &str,
) -> String {
    let request = CreateAgentRequest {
        title: title.to_owned(),
        description: Some(description.to_owned()),
        system_prompt: "You are a test coach.".to_owned(),
        category: AgentCategory::Training,
        tags: vec![],
        sample_prompts: vec![],
        startup_query: None,
        data_requirements: None,
        purpose: None,
        when_to_use: None,
        instructions: None,
        example_inputs: None,
        example_outputs: None,
        success_criteria: None,
        max_tool_iterations: None,
    };
    let agent = resources
        .common
        .repos
        .agents
        .create(user_id, tenant_id, &request)
        .await
        .unwrap();
    agent.id.to_string()
}

/// Put `user_id` in a coaching group with the given role, so `/help` resolves a
/// real membership the way the group handlers do.
async fn seed_group_membership(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    agent_id: &str,
    role: GroupRole,
) -> Uuid {
    let now = Timestamp::now();
    let group_id = Uuid::new_v4();
    let group = CoachingGroup {
        id: group_id,
        tenant_id: tenant_id.to_string(),
        name: "Help Filter Group".to_owned(),
        description: None,
        agent_id: agent_id.to_owned(),
        // owner_id must reference a real user (FK). It plays no part in the
        // filter either way: `caller_group_standing` reads the membership row's
        // `role`, which is what `role` below sets.
        owner_id: user_id,
        coach_user_id: None,
        peer_data_sharing: false,
        respond_mode: GroupRespondMode::default(),
        digest_mode: GroupDigestMode::Off,
        max_members: 20,
        is_active: true,
        channel_type: None,
        channel_chat_id: None,
        chat_connection: None,
        created_at: now,
        updated_at: now,
    };
    resources
        .common
        .repos
        .groups
        .create_group(tenant_id, &group)
        .await
        .unwrap();

    resources
        .common
        .repos
        .groups
        .add_member(&GroupMember {
            id: Uuid::new_v4(),
            group_id,
            user_id,
            tenant_id: tenant_id.to_string(),
            role,
            peer_sharing_consent: false,
            coach_sharing_consent: false,
            coach_sharing_consent_at: None,
            coach_consents: CoachConsents::default(),
            consent_given_at: now,
            joined_at: now,
            left_at: None,
            display_name: None,
        })
        .await
        .unwrap();

    group_id
}

/// A user of a tenant of their own who holds the Admin role in `group_id`,
/// which `group_tenant` owns: a member who joined from elsewhere.
async fn seed_admin_from_another_tenant(
    resources: &Arc<ServerContext>,
    email: &str,
    group_id: Uuid,
    group_tenant: TenantId,
) -> (Uuid, TenantId, String) {
    let (admin_id, admin_tenant, admin_auth) = seed_user_tenant(resources, email).await;
    assert_ne!(
        admin_tenant, group_tenant,
        "fixture bug: the admin must join from another tenant"
    );
    let now = Timestamp::now();
    resources
        .common
        .repos
        .groups
        .add_member(&GroupMember {
            id: Uuid::new_v4(),
            group_id,
            user_id: admin_id,
            tenant_id: group_tenant.to_string(),
            role: GroupRole::Admin,
            peer_sharing_consent: false,
            coach_sharing_consent: false,
            coach_sharing_consent_at: None,
            coach_consents: CoachConsents::default(),
            consent_given_at: now,
            joined_at: now,
            left_at: None,
            display_name: None,
        })
        .await
        .unwrap();
    (admin_id, admin_tenant, admin_auth)
}

/// Send `/help` and return the rendered listing.
async fn fetch_help(router: axum::Router, auth: &str) -> String {
    let conv_id = create_conversation(router.clone(), auth).await;
    help_in_conversation(router, auth, &conv_id).await
}

/// Send `/help` on an existing conversation and return the rendered listing.
///
/// Separate from [`fetch_help`] so a test can bind the conversation to a
/// specific group first, which pins which group `/help` treats as ambient
/// instead of leaving it to `list_groups_for_user`'s `updated_at DESC`.
async fn help_in_conversation(router: axum::Router, auth: &str, conv_id: &str) -> String {
    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", auth)
        .json(&json!({"content": "/help"}))
        .send(router)
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    let body: TurnResponse = resp.json();
    assert_eq!(
        body.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON)
    );
    body.assistant.message.content
}

/// Send `/help` from a fresh conversation bound to `group_id`, so the listing
/// answers for the caller's standing *in that group* — the thread names it,
/// the way a group room does. An unbound in-app thread names no group.
async fn help_in_group_thread(
    resources: &Arc<ServerContext>,
    router: axum::Router,
    auth: &str,
    tenant_id: TenantId,
    group_id: Uuid,
) -> String {
    let conv_id = create_conversation(router.clone(), auth).await;
    resources
        .common
        .repos
        .chat
        .set_conversation_group_id(&conv_id, Some(&group_id.to_string()), tenant_id)
        .await
        .unwrap();
    help_in_conversation(router, auth, &conv_id).await
}

async fn create_conversation(router: axum::Router, auth: &str) -> String {
    let resp = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", auth)
        .json(&json!({
            "title": "Cmd Test",
            "model": "gemini-1.5-flash"
        }))
        .send(router)
        .await;
    assert_eq!(resp.status_code(), StatusCode::CREATED);
    let conv: ConversationResponse = resp.json();
    conv.id
}

/// Send one slash command on `conv_id` and return the turn.
async fn send_command(router: axum::Router, auth: &str, conv_id: &str, text: &str) -> TurnResponse {
    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", auth)
        .json(&json!({"content": text}))
        .send(router)
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK, "{text}");
    let body: TurnResponse = resp.json();
    assert_eq!(
        body.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON),
        "{text} must be answered as a command"
    );
    body
}

/// Render a messaging string in the platform default locale, which is the
/// locale every user seeded here answers in.
fn rendered(resources: &Arc<ServerContext>, key: &str, args: &[&str]) -> String {
    resources
        .mcp
        .messaging_strings_registry
        .render(key, "fr", args)
}

/// Publish "Recovery Coach" under a fresh author and install it for the
/// athlete; returns the catalogue agent's own id (an install puts the agent
/// itself on the team), which answers to `@recovery-coach`.
async fn install_recovery_agent(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
) -> String {
    let (author_id, author_tenant, _author_auth) =
        seed_user_tenant(resources, &format!("author-{user_id}@test.com")).await;
    let origin = publish_catalogue_agent(
        &resources.common.repos,
        author_id,
        author_tenant,
        "Recovery Coach",
        "You are the recovery coach.",
    )
    .await;
    let installed =
        install_catalogue_agent(&resources.common.repos, origin, user_id, tenant_id).await;
    assert_eq!(installed.handle.as_deref(), Some("recovery-coach"));
    installed.id.to_string()
}

/// A fresh conversation bound to `group_id`, the way a group chat is.
async fn group_conversation(
    resources: &Arc<ServerContext>,
    router: axum::Router,
    auth: &str,
    tenant_id: TenantId,
    group_id: Uuid,
) -> String {
    let conv_id = create_conversation(router, auth).await;
    resources
        .common
        .repos
        .chat
        .set_conversation_group_id(&conv_id, Some(&group_id.to_string()), tenant_id)
        .await
        .unwrap();
    conv_id
}

/// The agent the conversation row is bound to.
async fn conversation_agent(
    resources: &Arc<ServerContext>,
    conv_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Option<String> {
    resources
        .common
        .repos
        .chat
        .get_conversation(conv_id, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .expect("the conversation exists")
        .agent_id
}

/// The athlete's selection pointer.
async fn selected_agent(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Option<String> {
    resources
        .common
        .repos
        .tenants
        .get_selected_agent(tenant_id, user_id)
        .await
        .unwrap()
}

/// The agent a group is pointed at.
async fn group_agent(
    resources: &Arc<ServerContext>,
    group_id: Uuid,
    tenant_id: TenantId,
) -> String {
    resources
        .common
        .repos
        .groups
        .get_group(&group_id.to_string(), tenant_id)
        .await
        .unwrap()
        .expect("the group exists")
        .agent_id
}

/// Write a coaching exchange into `conv_id`, so there is something to draft
/// an agent from.
async fn seed_coaching_exchange(
    resources: &Arc<ServerContext>,
    conv_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) {
    let user_id = user_id.to_string();
    for (role, content) in [
        (
            "user",
            "Je prépare un marathon, comment placer mes sorties tempo ?",
        ),
        (
            "assistant",
            "Une sortie tempo par semaine, le jeudi, à allure semi-marathon.",
        ),
    ] {
        resources
            .common
            .repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: conv_id,
                user_id: &user_id,
                role,
                content,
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
    }
}

/// The athlete's agent count, read the way the quota reads it.
async fn agent_count(resources: &Arc<ServerContext>, user_id: Uuid, tenant_id: TenantId) -> u32 {
    resources
        .common
        .repos
        .agents
        .count(user_id, tenant_id)
        .await
        .unwrap()
}

#[tokio::test]
async fn agent_command_returns_card_with_actions_no_llm_call() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "web-chat@test.com").await;
    let agent = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Activity Analysis Agent",
        "Analyzes training data. What *not* to overlook.",
    )
    .await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;

    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .json(&json!({"content": "/coach"}))
        .send(router)
        .await;

    assert_eq!(resp.status_code(), StatusCode::OK);
    let body: TurnResponse = resp.json();

    // Command response marker is set so clients can skip LLM-specific UI.
    assert_eq!(
        body.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON)
    );
    // The card title labels the controls it belongs to rather than being
    // pre-folded onto the front of the body text.
    assert!(
        turn_actions_title(&body).is_some(),
        "expected a title on /coach's actions block"
    );
    // Actions populated with per-agent add buttons. An agent created here owns
    // no catalogue handle, so its button carries the id form.
    let actions = turn_actions(&body);
    assert!(!actions.is_empty(), "expected at least one coach action");
    assert_eq!(actions[0].action_type, "postback");
    assert_eq!(
        actions[0].value,
        format!("/agent add {agent}"),
        "an agent without a handle is added by id"
    );
    // Markdown emphasis stripped uniformly (same behaviour as messaging channels).
    assert!(
        !body.assistant.message.content.contains('*'),
        "command response must not contain literal markdown asterisks: {}",
        body.assistant.message.content
    );
    // No LLM tokens billed for a command turn.
    assert_eq!(body.telemetry.execution_time_ms, 0);
    assert_eq!(body.telemetry.model, "command");
}

/// `/agent` is the athlete's shelf, not the catalogue: the agents they
/// created and the ones they installed, each with the `@handle` that adds it,
/// and no system agent they never installed. Every button fits Telegram's
/// callback-data ceiling.
#[tokio::test]
async fn agent_list_shows_installed_agents_with_handles_and_no_uninstalled_system_agent() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "coach-list@test.com").await;
    let own = seed_agent(&resources, user_id, tenant_id, "My Own Coach", "Mine.").await;
    let installed = install_recovery_agent(&resources, user_id, tenant_id).await;
    // The thread is opened before the uninstalled agent exists: a thread
    // created without an agent is bound to the athlete's default one
    // (carnet#829), and the agent answering their thread is on their shelf.
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    // A system agent every tenant can see — visible to `/discover`, absent
    // from the shelf until it is installed.
    let uninstalled = resources
        .common
        .repos
        .agents
        .create_system_agent(
            user_id,
            tenant_id,
            &CreateSystemAgentRequest {
                title: "Global Strength Coach".to_owned(),
                description: Some("Strength for everyone.".to_owned()),
                system_prompt: "You are the strength coach.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                visibility: AgentVisibility::Global,
            },
        )
        .await
        .unwrap();

    let body = send_command(router, &auth, &conv_id, "/coach").await;

    let text = &body.assistant.message.content;
    assert!(
        text.contains("@recovery-coach"),
        "the installed coach shows its handle:\n{text}"
    );
    assert!(
        text.contains("My Own Coach"),
        "the athlete's own coach is listed:\n{text}"
    );
    assert!(
        !text.contains("Global Strength Coach"),
        "a system agent never installed is not on the shelf:\n{text}"
    );
    let values: Vec<&str> = turn_actions(&body)
        .iter()
        .map(|a| a.value.as_str())
        .collect();
    assert!(
        values.contains(&"/agent add @recovery-coach"),
        "got {values:?}"
    );
    assert!(
        values.contains(&format!("/agent add {own}").as_str()),
        "got {values:?}"
    );
    assert!(
        !values
            .iter()
            .any(|v| v.contains(&uninstalled.id.to_string())),
        "no button for a coach that is not on the shelf: {values:?}"
    );
    assert!(
        !values.contains(&format!("/agent add {installed}").as_str()),
        "a coach with a handle is added by handle, never by id: {values:?}"
    );
    for value in &values {
        assert!(
            value.len() <= TELEGRAM_CALLBACK_DATA_MAX,
            "{value} exceeds Telegram's callback-data ceiling"
        );
    }
}

/// An athlete answered by the default agent has joined none: `/agent`, which
/// Change agent sends, still offers the catalogue as a tap (carnet#2200).
#[tokio::test]
async fn an_empty_agent_list_offers_the_catalogue() {
    let resources = create_test_server_resources().await.unwrap();
    let (_user_id, _tenant_id, auth) = seed_user_tenant(&resources, "no-agent@test.com").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;

    let body = send_command(router, &auth, &conv_id, "/agent").await;

    let values: Vec<&str> = turn_actions(&body)
        .iter()
        .map(|a| a.value.as_str())
        .collect();
    assert_eq!(values, ["/discover"]);
}

/// carnet#1096/#1098: using a catalogue agent never puts it on the shelf.
/// An athlete who chatted with an agent they never installed finds it neither
/// in `/agent` nor by `/agent add @handle`.
#[tokio::test]
async fn agent_list_leaves_out_a_catalogue_agent_the_athlete_only_used() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "coach-used@test.com").await;
    let (author_id, author_tenant, _author_auth) =
        seed_user_tenant(&resources, "coach-used-author@test.com").await;
    let used = publish_catalogue_agent(
        &resources.common.repos,
        author_id,
        author_tenant,
        "Recovery Coach",
        "You are the recovery coach.",
    )
    .await;
    for _ in 0..3 {
        assert!(resources
            .common
            .repos
            .agents
            .record_usage(&used.to_string(), user_id, tenant_id)
            .await
            .unwrap());
    }
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    let bound = conversation_agent(&resources, &conv_id, user_id, tenant_id).await;

    let body = send_command(router.clone(), &auth, &conv_id, "/coach").await;
    let text = &body.assistant.message.content;
    assert!(
        !text.contains("Recovery Coach") && !text.contains("@recovery-coach"),
        "an agent the athlete only used is not on the shelf:\n{text}"
    );
    assert!(
        turn_actions(&body)
            .iter()
            .all(|a| !a.value.contains("recovery-coach") && !a.value.contains(&used.to_string())),
        "no button for an agent only used"
    );

    let body = send_command(router, &auth, &conv_id, "/coach add @recovery-coach").await;
    assert!(
        body.assistant.message.content.contains("@recovery-coach"),
        "the refusal names the handle: {}",
        body.assistant.message.content
    );
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id).await,
        bound,
        "an agent only used is not added by its handle"
    );
}

/// `/agent add <id>` — the form the list card sends for an agent without a
/// handle — moves the selection pointer and binds the conversation, and says
/// so without any "group" wording: an unbound thread is personal.
#[tokio::test]
async fn agent_add_by_id_in_chat_binds_the_conversation_and_the_selection() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "coach-add-id@test.com").await;
    let agent_id = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Polarized Training Coach",
        "Experts in training intensity distribution.",
    )
    .await;
    assert!(selected_agent(&resources, user_id, tenant_id)
        .await
        .is_none());

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    let body = send_command(router, &auth, &conv_id, &format!("/coach add {agent_id}")).await;

    let text = &body.assistant.message.content;
    assert!(
        text.contains("Polarized Training Coach"),
        "names the coach: {text}"
    );
    assert!(
        !text.to_lowercase().contains("group"),
        "a personal thread never mentions a group: {text}"
    );
    assert_eq!(
        selected_agent(&resources, user_id, tenant_id)
            .await
            .as_deref(),
        Some(agent_id.as_str())
    );
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id)
            .await
            .as_deref(),
        Some(agent_id.as_str()),
        "the conversation the command was typed in is bound"
    );
}

/// `/agent add @handle` binds the caller's installed agent; a handle nobody
/// installed — unknown, or a system agent still on the catalogue only — is
/// refused by name and binds nothing.
#[tokio::test]
async fn agent_add_by_handle_in_chat_binds_the_conversation() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "coach-add-handle@test.com").await;
    let installed_id = install_recovery_agent(&resources, user_id, tenant_id).await;
    let uninstalled_system = resources
        .common
        .repos
        .agents
        .create_system_agent(
            user_id,
            tenant_id,
            &CreateSystemAgentRequest {
                title: "Global Strength Coach".to_owned(),
                description: None,
                system_prompt: "You are the strength coach.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                visibility: AgentVisibility::Global,
            },
        )
        .await
        .unwrap();

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    // Created without an agent, the thread holds the athlete's own default —
    // here the tenant's system agent (carnet#829). A refused add leaves it be.
    let created_with = conversation_agent(&resources, &conv_id, user_id, tenant_id).await;
    assert_eq!(
        created_with.as_deref(),
        Some(uninstalled_system.id.to_string().as_str())
    );

    let body = send_command(router.clone(), &auth, &conv_id, "/coach add @nobody-here").await;
    assert!(
        body.assistant.message.content.contains("@nobody-here"),
        "the refusal names the handle: {}",
        body.assistant.message.content
    );
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id).await,
        created_with,
        "an unknown handle binds nothing"
    );

    // The id form is bounded by the shelf too: a system agent the athlete
    // never installed is refused even by id.
    let body = send_command(
        router.clone(),
        &auth,
        &conv_id,
        &format!("/coach add {}", uninstalled_system.id),
    )
    .await;
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id).await,
        created_with,
        "a coach off the shelf binds nothing: {}",
        body.assistant.message.content
    );

    let body = send_command(router, &auth, &conv_id, "/coach add @recovery-coach").await;
    assert!(
        body.assistant.message.content.contains("Recovery Coach"),
        "the confirmation names the coach: {}",
        body.assistant.message.content
    );
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id)
            .await
            .as_deref(),
        Some(installed_id.as_str()),
        "the conversation is bound to the installed agent"
    );
    assert_eq!(
        selected_agent(&resources, user_id, tenant_id)
            .await
            .as_deref(),
        Some(installed_id.as_str())
    );
}

/// In a group thread `/agent add` is a group setting: an owner points the
/// group at the agent — every member gets it — and the thread, which another
/// agent answered, follows the group from then on, while the owner's personal
/// selection is left alone.
#[tokio::test]
async fn agent_add_in_a_group_thread_by_an_owner_sets_the_group_agent_the_thread_follows() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "coach-add-owner@test.com").await;
    let first_coach = seed_agent(&resources, user_id, tenant_id, "First Coach", "First.").await;
    let group_id = seed_group_membership(
        &resources,
        user_id,
        tenant_id,
        &first_coach,
        GroupRole::Owner,
    )
    .await;
    let installed_id = install_recovery_agent(&resources, user_id, tenant_id).await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = group_conversation(&resources, router.clone(), &auth, tenant_id, group_id).await;
    let chosen = seed_agent(&resources, user_id, tenant_id, "Own Coach", "Own.").await;
    assert!(resources
        .common
        .repos
        .chat
        .set_conversation_agent_id(&conv_id, Some(&chosen), tenant_id)
        .await
        .unwrap());
    let body = send_command(router, &auth, &conv_id, "/coach add @recovery-coach").await;

    let text = &body.assistant.message.content;
    assert!(text.contains("Recovery Coach"), "names the coach: {text}");
    assert!(
        text.contains("Help Filter Group"),
        "names the group: {text}"
    );
    assert_eq!(
        group_agent(&resources, group_id, tenant_id).await,
        installed_id,
        "the group's coach changed"
    );
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id).await,
        None,
        "the group thread is bound to no agent of its own, so it runs the group's"
    );
    assert_eq!(
        selected_agent(&resources, user_id, tenant_id).await,
        None,
        "a group setting does not move the owner's personal selection"
    );
}

/// `/group create` in a thread a coach-facing agent answers: the group takes
/// an athlete-facing agent, and the adopted thread, like the room a second
/// create files beside it, follows its group rather than the coach's agent
/// (carnet#910).
#[tokio::test]
async fn group_create_never_leaves_its_room_on_the_threads_coach_facing_agent() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "group-create-tool@test.com").await;
    let repos = &resources.common.repos;
    let request: CreateAgentRequest = serde_json::from_value(json!({
        "title": "Roster Builder",
        "system_prompt": "Review the coach's roster.",
        "category": "training",
        "tags": [Agent::COACH_TOOL_TAG],
    }))
    .unwrap();
    let coach_tool = repos
        .agents
        .create(user_id, tenant_id, &request)
        .await
        .unwrap()
        .id
        .to_string();
    let shared = seed_system_agent(&resources, user_id, tenant_id, "Shared Coach").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    assert!(repos
        .chat
        .set_conversation_agent_id(&conv_id, Some(&coach_tool), tenant_id)
        .await
        .unwrap());

    for name in ["Sunday Runners", "Second Wind"] {
        send_command(
            router.clone(),
            &auth,
            &conv_id,
            &format!("/group create {name}"),
        )
        .await;
        let group = repos
            .groups
            .list_groups_for_user(user_id)
            .await
            .unwrap()
            .into_iter()
            .find(|group| group.name == name)
            .expect("the group was created");
        assert_eq!(group.agent_id, shared, "{name} runs an athlete's agent");
        let room = repos
            .chat
            .find_group_conversation(&user_id.to_string(), tenant_id, &group.id.to_string())
            .await
            .unwrap()
            .expect("the creator holds the group's room");
        assert_eq!(room.agent_id, None, "{name}'s room follows its group");
        assert_eq!(
            room.id == conv_id,
            name == "Sunday Runners",
            "the first create adopts the thread, the second files a room beside it"
        );
    }
}

/// `/group join` files a room bound to no agent, so it runs whichever agent
/// the group's admins choose later.
#[tokio::test]
async fn group_join_files_a_room_that_follows_the_groups_agent() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (owner_id, owner_tenant, owner_auth) =
        seed_user_tenant(&resources, "join-follow-owner@test.com").await;
    let agent_id = seed_agent(&resources, owner_id, owner_tenant, "First Coach", "First.").await;
    let group_id = seed_group_membership(
        &resources,
        owner_id,
        owner_tenant,
        &agent_id,
        GroupRole::Owner,
    )
    .await
    .to_string();
    let (member_id, member_tenant, member_auth) =
        seed_user_tenant(&resources, "join-follow-member@test.com").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let owner_conv = create_conversation(router.clone(), &owner_auth).await;
    send_command(
        router.clone(),
        &owner_auth,
        &owner_conv,
        &format!("/group invite {group_id}"),
    )
    .await;
    let invites = repos.groups.list_invites(&group_id).await.unwrap();
    assert_eq!(invites.len(), 1, "fixture precondition: {invites:?}");
    let member_conv = create_conversation(router.clone(), &member_auth).await;
    send_command(
        router,
        &member_auth,
        &member_conv,
        &format!("/group join {}", invites[0].code),
    )
    .await;

    let room = repos
        .chat
        .find_group_conversation(&member_id.to_string(), member_tenant, &group_id)
        .await
        .unwrap()
        .expect("joining files the member's room");
    assert_eq!(room.agent_id, None, "the member's room follows the group");
}

/// A plain member may not change the group's agent: refused in their locale,
/// and nothing moves.
#[tokio::test]
async fn agent_add_in_a_group_thread_by_a_member_is_refused() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "coach-add-member@test.com").await;
    let first_coach = seed_agent(&resources, user_id, tenant_id, "First Coach", "First.").await;
    let group_id = seed_group_membership(
        &resources,
        user_id,
        tenant_id,
        &first_coach,
        GroupRole::Member,
    )
    .await;
    install_recovery_agent(&resources, user_id, tenant_id).await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = group_conversation(&resources, router.clone(), &auth, tenant_id, group_id).await;
    // The fixture opens the thread as the member's own before filing it under
    // the group, so it carries whatever the thread opened on; the refusal
    // must leave that as it was.
    let bound_before = conversation_agent(&resources, &conv_id, user_id, tenant_id).await;
    let body = send_command(router, &auth, &conv_id, "/coach add @recovery-coach").await;

    assert_eq!(
        body.assistant.message.content,
        rendered(&resources, KEY_AGENT_ASSIGN_FORBIDDEN, &[])
    );
    assert_eq!(
        group_agent(&resources, group_id, tenant_id).await,
        first_coach,
        "the group's coach is untouched"
    );
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id).await,
        bound_before,
        "nothing was bound"
    );
}

/// A system agent `user_id` made in `tenant_id`: one every tenant can run,
/// so a group of any tenant may take it.
async fn seed_system_agent(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    title: &str,
) -> String {
    resources
        .common
        .repos
        .agents
        .create_system_agent(
            user_id,
            tenant_id,
            &CreateSystemAgentRequest {
                title: title.to_owned(),
                description: None,
                system_prompt: "You coach the group.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                visibility: AgentVisibility::Global,
            },
        )
        .await
        .unwrap()
        .id
        .to_string()
}

/// A group whose owner's tenant owns it, and an admin who joined it from a
/// tenant of their own: the owner's tenant, the group, and the admin's id,
/// tenant and bearer.
struct CrossTenantAdmin {
    group_tenant: TenantId,
    group_id: Uuid,
    admin_id: Uuid,
    admin_tenant: TenantId,
    admin_auth: String,
}

async fn cross_tenant_admin(resources: &Arc<ServerContext>, prefix: &str) -> CrossTenantAdmin {
    let (owner_id, group_tenant, _owner_auth) =
        seed_user_tenant(resources, &format!("{prefix}-owner@test.com")).await;
    let first_coach = seed_agent(resources, owner_id, group_tenant, "First Coach", "First.").await;
    let group_id = seed_group_membership(
        resources,
        owner_id,
        group_tenant,
        &first_coach,
        GroupRole::Owner,
    )
    .await;
    let (admin_id, admin_tenant, admin_auth) = seed_admin_from_another_tenant(
        resources,
        &format!("{prefix}-admin@test.com"),
        group_id,
        group_tenant,
    )
    .await;
    CrossTenantAdmin {
        group_tenant,
        group_id,
        admin_id,
        admin_tenant,
        admin_auth,
    }
}

/// An admin's authority over a group is their role in it, whichever tenant
/// they joined from: `/agent assign` moves the group's agent under the
/// group's own tenant, as `PUT /api/groups/{group_id}` writes it
/// (carnet#1205).
#[tokio::test]
async fn agent_assign_by_an_admin_from_another_tenant_moves_the_groups_agent() {
    let resources = create_test_server_resources().await.unwrap();
    let fx = cross_tenant_admin(&resources, "assign").await;
    let shared = seed_system_agent(&resources, fx.admin_id, fx.admin_tenant, "Shared Coach").await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &fx.admin_auth).await;
    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &fx.admin_auth)
        .json(&json!({"content": format!("/agent assign {shared} {}", fx.group_id)}))
        .send(router)
        .await;

    assert!(
        resp.status_code().is_success(),
        "the group's admin moves its agent: {}",
        resp.body_text()
    );
    assert_eq!(
        group_agent(&resources, fx.group_id, fx.group_tenant).await,
        shared,
        "the group now answers with the assigned agent"
    );
}

/// The in-app room of an admin who joined from another tenant is filed under
/// the admin's tenant, which does not own the group. The room's group is
/// still written where it lives: `/group respond mentions` changes it
/// (carnet#1205).
#[tokio::test]
async fn a_cross_tenant_admins_in_app_room_writes_the_group_it_names() {
    let resources = create_test_server_resources().await.unwrap();
    let fx = cross_tenant_admin(&resources, "room").await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = group_conversation(
        &resources,
        router.clone(),
        &fx.admin_auth,
        fx.admin_tenant,
        fx.group_id,
    )
    .await;
    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &fx.admin_auth)
        .json(&json!({"content": "/group respond mentions"}))
        .send(router)
        .await;

    assert!(
        resp.status_code().is_success(),
        "the admin's room writes its group: {}",
        resp.body_text()
    );
    let group = resources
        .common
        .repos
        .groups
        .get_group(&fx.group_id.to_string(), fx.group_tenant)
        .await
        .unwrap()
        .expect("the group exists");
    assert_eq!(
        group.respond_mode,
        GroupRespondMode::Mentions,
        "the group now answers only when addressed"
    );
}

/// `/group invite` in a cross-tenant admin's in-app room files the invite
/// under the group's own tenant, which its redemption reads as the group's,
/// never under the room's (the admin's) tenant (carnet#1205).
#[tokio::test]
async fn a_cross_tenant_admins_in_app_room_files_invites_under_the_groups_tenant() {
    let resources = create_test_server_resources().await.unwrap();
    let fx = cross_tenant_admin(&resources, "room-invite").await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = group_conversation(
        &resources,
        router.clone(),
        &fx.admin_auth,
        fx.admin_tenant,
        fx.group_id,
    )
    .await;
    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &fx.admin_auth)
        .json(&json!({"content": "/group invite"}))
        .send(router)
        .await;

    assert!(
        resp.status_code().is_success(),
        "the group's admin invites from their room: {}",
        resp.body_text()
    );
    let invites = resources
        .common
        .repos
        .groups
        .list_invites(&fx.group_id.to_string())
        .await
        .unwrap();
    assert_eq!(
        invites.len(),
        1,
        "exactly one invite was filed: {invites:?}"
    );
    assert_eq!(
        invites[0].tenant_id,
        fx.group_tenant.to_string(),
        "the invite is filed under the group's tenant, not the admin's"
    );
}

/// `/agent remove` detaches the conversation's agent and clears the
/// selection a messaging thread would otherwise re-apply on the next
/// message; a thread with no agent says so; a group thread is refused
/// because its agent is the group's.
#[tokio::test]
async fn agent_remove_in_chat_detaches_the_agent() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "coach-remove@test.com").await;
    let agent_id = seed_agent(&resources, user_id, tenant_id, "Removable Coach", "Bye.").await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    send_command(
        router.clone(),
        &auth,
        &conv_id,
        &format!("/coach add {agent_id}"),
    )
    .await;
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id)
            .await
            .as_deref(),
        Some(agent_id.as_str())
    );

    let body = send_command(router.clone(), &auth, &conv_id, "/coach remove").await;
    assert!(
        body.assistant.message.content.contains("Removable Coach"),
        "the confirmation names the coach: {}",
        body.assistant.message.content
    );
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id).await,
        None,
        "the conversation is detached"
    );
    assert_eq!(
        selected_agent(&resources, user_id, tenant_id).await,
        None,
        "the selection pointer is cleared too"
    );

    let body = send_command(router.clone(), &auth, &conv_id, "/coach remove").await;
    assert_eq!(
        body.assistant.message.content,
        rendered(&resources, KEY_AGENT_REMOVE_NOTHING, &[])
    );

    let group_id =
        seed_group_membership(&resources, user_id, tenant_id, &agent_id, GroupRole::Owner).await;
    let group_conv =
        group_conversation(&resources, router.clone(), &auth, tenant_id, group_id).await;
    let body = send_command(router, &auth, &group_conv, "/coach remove").await;
    assert_eq!(
        body.assistant.message.content,
        rendered(&resources, KEY_AGENT_REMOVE_GROUP_THREAD, &[])
    );
    assert_eq!(
        group_agent(&resources, group_id, tenant_id).await,
        agent_id,
        "a group thread's coach is the group's and stays"
    );
}

/// `/agent create` drafts a persona from the conversation's coaching turns —
/// never from the command lines — parks it behind a confirm/deny pair that
/// fits Telegram's buttons, and creates nothing until the athlete confirms.
/// Confirming creates the agent with its catalogue handle, binds the thread,
/// and spends the single-use token: a second confirm is refused.
#[tokio::test]
async fn agent_create_drafts_then_confirm_creates_and_binds_once() {
    let llm = Arc::new(ProposalLlm::new());
    let resources =
        create_test_server_resources_with_chat_provider(Arc::<ProposalLlm>::clone(&llm))
            .await
            .unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "coach-create@test.com").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    // A command turn sits in the transcript before the exchange: the draft
    // must be built from the coaching turns alone.
    send_command(router.clone(), &auth, &conv_id, "/status").await;
    seed_coaching_exchange(&resources, &conv_id, user_id, tenant_id).await;

    let body = send_command(router.clone(), &auth, &conv_id, "/coach create").await;

    assert_eq!(
        turn_actions_title(&body),
        Some(rendered(&resources, KEY_AGENT_CREATE_CARD_TITLE, &[]).as_str())
    );
    assert!(
        body.assistant.message.content.contains("Coach Tempo"),
        "the card shows the proposed title: {}",
        body.assistant.message.content
    );
    let actions = turn_actions(&body);
    assert_eq!(actions.len(), 2, "create and discard");
    let confirm = actions[0].value.clone();
    let deny = actions[1].value.clone();
    assert!(confirm.starts_with("/agent create confirm "), "{confirm}");
    assert!(deny.starts_with("/deny "), "{deny}");
    let token = confirm
        .trim_start_matches("/agent create confirm ")
        .to_owned();
    assert_eq!(
        deny,
        format!("/deny {token}"),
        "both buttons carry the same token"
    );
    for value in [&confirm, &deny] {
        assert!(
            value.len() <= TELEGRAM_CALLBACK_DATA_MAX,
            "{value} exceeds Telegram's callback-data ceiling"
        );
    }
    let prompt = llm.only_user_prompt();
    assert!(
        prompt.contains("sorties tempo"),
        "the excerpt reached the model: {prompt}"
    );
    assert!(
        !prompt.contains("/status") && !prompt.contains("/coach create"),
        "command turns never reach the proposal prompt: {prompt}"
    );
    assert_eq!(
        agent_count(&resources, user_id, tenant_id).await,
        0,
        "drafting creates nothing"
    );

    let body = send_command(router.clone(), &auth, &conv_id, &confirm).await;
    let text = &body.assistant.message.content;
    assert!(
        text.contains("Coach Tempo"),
        "names the created coach: {text}"
    );
    assert!(
        text.contains("@coach-tempo"),
        "teaches the coach's handle: {text}"
    );
    assert_eq!(agent_count(&resources, user_id, tenant_id).await, 1);
    let created = resources
        .common
        .repos
        .agents
        .list(user_id, tenant_id, &ListAgentsFilter::with_defaults())
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.agent)
        .find(|agent| agent.title == "Coach Tempo")
        .expect("the coach was created");
    assert_eq!(created.handle.as_deref(), Some("coach-tempo"));
    assert_eq!(created.category, AgentCategory::Training);
    assert_eq!(created.system_prompt, "You are a tempo-run coach.");
    assert_eq!(
        created.tags,
        vec!["tempo".to_owned(), "marathon".to_owned()]
    );
    let created_id = created.id.to_string();
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id)
            .await
            .as_deref(),
        Some(created_id.as_str()),
        "the new coach answers in this thread"
    );
    assert_eq!(
        selected_agent(&resources, user_id, tenant_id)
            .await
            .as_deref(),
        Some(created_id.as_str())
    );

    // The token was single-use.
    let body = send_command(router.clone(), &auth, &conv_id, &confirm).await;
    assert_eq!(
        body.assistant.message.content,
        rendered(&resources, KEY_GUARDIAN_CONFIRM_NOT_FOUND, &[])
    );
    assert_eq!(agent_count(&resources, user_id, tenant_id).await, 1);

    // The created agent is on the shelf under its handle, so `/agent add`
    // reaches it from any other thread.
    let other = create_conversation(router.clone(), &auth).await;
    send_command(router, &auth, &other, "/coach add @coach-tempo").await;
    assert_eq!(
        conversation_agent(&resources, &other, user_id, tenant_id)
            .await
            .as_deref(),
        Some(created_id.as_str())
    );
    assert_eq!(llm.calls(), 1, "one draft, one model call");
}

/// An empty conversation is refused before any model is asked.
#[tokio::test]
async fn agent_create_on_an_empty_conversation_is_refused_without_a_model_call() {
    let llm = Arc::new(ProposalLlm::new());
    let resources =
        create_test_server_resources_with_chat_provider(Arc::<ProposalLlm>::clone(&llm))
            .await
            .unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "coach-create-empty@test.com").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;

    let body = send_command(router, &auth, &conv_id, "/coach create").await;

    assert_eq!(
        body.assistant.message.content,
        rendered(&resources, KEY_AGENT_CREATE_EMPTY, &[])
    );
    assert!(turn_actions(&body).is_empty(), "nothing to confirm");
    assert_eq!(llm.calls(), 0, "no model call for an empty conversation");
    assert_eq!(agent_count(&resources, user_id, tenant_id).await, 0);
}

/// `/deny <token>` drops a draft: nothing is created, and the token is spent.
#[tokio::test]
async fn deny_discards_an_agent_draft() {
    let llm = Arc::new(ProposalLlm::new());
    let resources =
        create_test_server_resources_with_chat_provider(Arc::<ProposalLlm>::clone(&llm))
            .await
            .unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "coach-create-deny@test.com").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    seed_coaching_exchange(&resources, &conv_id, user_id, tenant_id).await;

    let body = send_command(router.clone(), &auth, &conv_id, "/coach create").await;
    let actions = turn_actions(&body);
    let confirm = actions[0].value.clone();
    let deny = actions[1].value.clone();

    let body = send_command(router.clone(), &auth, &conv_id, &deny).await;
    assert_eq!(
        body.assistant.message.content,
        rendered(&resources, KEY_AGENT_CREATE_DISCARDED, &[])
    );
    let body = send_command(router, &auth, &conv_id, &confirm).await;
    assert_eq!(
        body.assistant.message.content,
        rendered(&resources, KEY_GUARDIAN_CONFIRM_NOT_FOUND, &[]),
        "a discarded draft cannot be confirmed"
    );
    assert_eq!(agent_count(&resources, user_id, tenant_id).await, 0);
}

/// The confirm step enforces the same per-user agent cap as `POST /api/agents`:
/// at the cap, the draft is refused with the numbers and nothing is created.
#[tokio::test]
async fn agent_create_confirm_is_refused_at_the_agent_quota() {
    let llm = Arc::new(ProposalLlm::new());
    let resources =
        create_test_server_resources_with_chat_provider(Arc::<ProposalLlm>::clone(&llm))
            .await
            .unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "coach-create-quota@test.com").await;
    // The compiled-in cap is three agents per athlete.
    for n in 1..=3 {
        seed_agent(
            &resources,
            user_id,
            tenant_id,
            &format!("Coach {n}"),
            "Full.",
        )
        .await;
    }
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    seed_coaching_exchange(&resources, &conv_id, user_id, tenant_id).await;

    let body = send_command(router.clone(), &auth, &conv_id, "/coach create").await;
    let confirm = turn_actions(&body)[0].value.clone();
    let (usage_lines, usage_guard) = capture_target(usage_log::TARGET);
    let body = send_command(router, &auth, &conv_id, &confirm).await;
    drop(usage_guard);

    assert_eq!(
        body.assistant.message.content,
        rendered(&resources, KEY_AGENT_CREATE_QUOTA, &["3", "3"])
    );
    // The refused draft is logged as the athlete's coach cap, with the
    // count that met it (carnet#1630).
    let lines: Vec<_> = drain(&usage_lines)
        .into_iter()
        .filter(|line| line.get("event").map(String::as_str) == Some(usage_log::LIMIT_REACHED))
        .collect();
    assert_eq!(lines.len(), 1, "one usage line per refusal: {lines:?}");
    let line = &lines[0];
    assert_eq!(
        line.get("user_id").map(String::as_str),
        Some(user_id.to_string().as_str()),
        "the line names the refused athlete: {line:?}"
    );
    assert_eq!(
        line.get("tenant_id").map(String::as_str),
        Some(tenant_id.to_string().as_str()),
        "the line names the athlete's tenant: {line:?}"
    );
    assert_eq!(
        line.get("limit_type").map(String::as_str),
        Some("max_coaches_per_user"),
        "the line names the coach cap: {line:?}"
    );
    assert_eq!(
        line.get("current").map(String::as_str),
        Some("3"),
        "three coaches are held: {line:?}"
    );
    assert_eq!(
        line.get("limit").map(String::as_str),
        Some("3"),
        "the cap is three coaches: {line:?}"
    );
    assert_eq!(
        line.get("surface").map(String::as_str),
        Some("web"),
        "the draft was confirmed in the web chat: {line:?}"
    );
    assert_eq!(agent_count(&resources, user_id, tenant_id).await, 3);
    assert_eq!(
        conversation_agent(&resources, &conv_id, user_id, tenant_id).await,
        None
    );
}

#[tokio::test]
async fn unknown_slash_command_short_circuits_before_llm() {
    let resources = create_test_server_resources().await.unwrap();
    let (_uid, _tid, auth) = seed_user_tenant(&resources, "unknown-cmd@test.com").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;

    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .json(&json!({"content": "/notarealcommand"}))
        .send(router)
        .await;

    assert_eq!(resp.status_code(), StatusCode::OK);
    let body: TurnResponse = resp.json();
    assert_eq!(
        body.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON)
    );
    // No card, no actions — unknown commands render as plain localized text.
    assert!(turn_actions_title(&body).is_none());
    assert!(turn_actions(&body).is_empty());
    assert_eq!(body.telemetry.model, "command");
}

#[tokio::test]
async fn client_platform_header_shapes_channel_type_without_breaking() {
    // Web and mobile currently share the same dispatch semantics, but
    // the X-Client-Platform header still rides through the pipeline for
    // analytics. Smoke-test that mobile flag is accepted (no 400).
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "mobile-cmd@test.com").await;
    let _coach = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Recovery Coach",
        "Rest-day specialist.",
    )
    .await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;

    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .header("x-client-platform", "mobile")
        .json(&json!({"content": "/coach"}))
        .send(router)
        .await;

    assert_eq!(resp.status_code(), StatusCode::OK);
    let body: TurnResponse = resp.json();
    assert_eq!(
        body.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON)
    );
}

/// A command turn is transcript, like Telegram keeps a bot's answer: both rows
/// land, stamped `command`, under the ids the response reports — so a reload
/// shows the same exchange the athlete just saw — and neither row ever reaches
/// the prompt of the next coaching turn.
#[tokio::test]
async fn slash_command_turn_is_persisted_to_history_and_kept_out_of_the_prompt() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "persisted-cmd@test.com").await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;

    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .json(&json!({"content": "/status"}))
        .send(router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    let body: TurnResponse = resp.json();
    assert_eq!(
        body.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON)
    );
    assert_eq!(
        body.user_message.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON),
        "the athlete's own line is stamped too"
    );

    // Both rows landed, under the ids the turn reported.
    let history = resources
        .common
        .repos
        .chat
        .get_messages(&conv_id, &user_id.to_string(), tenant_id)
        .await
        .unwrap();
    assert_eq!(history.len(), 2, "the command line and its answer");
    assert_eq!(history[0].id, body.user_message.id);
    assert_eq!(history[0].role, "user");
    assert_eq!(history[0].content, "/status");
    assert_eq!(
        history[0].finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON)
    );
    assert_eq!(history[1].id, body.assistant.message.id);
    assert_eq!(history[1].role, "assistant");
    assert_eq!(history[1].content, body.assistant.message.content);
    assert_eq!(
        history[1].finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON)
    );
    assert_eq!(
        body.conversation_updated_at,
        resources
            .common
            .repos
            .chat
            .get_conversation(&conv_id, &user_id.to_string(), tenant_id)
            .await
            .unwrap()
            .unwrap()
            .updated_at,
        "the turn reports the conversation as the persisted rows left it"
    );

    // The read path carries the stamp, so a client tells the rows apart on
    // reload the way it does on the live turn.
    let resp = AxumTestRequest::get(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .send(router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    let listing: MessagesListResponse = resp.json();
    assert_eq!(listing.messages.len(), 2);
    assert!(listing
        .messages
        .iter()
        .all(|m| m.finish_reason.as_deref() == Some(COMMAND_FINISH_REASON)));

    // The transcript holds the turn; the prompt never does. The history loader
    // every coaching turn reads through is blind to both rows, while an
    // ordinary user row loaded the same way comes through.
    let prompt_history = get_conversation_history(
        resources.common.repos.chat.as_ref(),
        &conv_id,
        &user_id.to_string(),
        tenant_id,
        50,
        MemberReplay::about_nobody(),
    )
    .await
    .unwrap();
    assert!(
        prompt_history.is_empty(),
        "command rows must not reach the prompt, found {} row(s)",
        prompt_history.len()
    );

    // The caller just read their own answer: no unread badge on the row, and
    // the reply is the row's preview.
    let resp = AxumTestRequest::get("/api/chat/conversations")
        .header("authorization", &auth)
        .send(router)
        .await;
    let list: ConversationListResponse = resp.json();
    let row = list.conversations.iter().find(|c| c.id == conv_id).unwrap();
    assert_eq!(row.unread_count, 0);
    assert_eq!(row.message_count, 2);
    // The preview is the reply's head on one line: whitespace runs collapsed.
    let preview = &row.last_message.as_ref().unwrap().preview;
    let one_line = body
        .assistant
        .message
        .content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        one_line.starts_with(preview.as_str()),
        "the row preview is the head of the command reply: {preview}"
    );
}

/// A card's controls survive the reload: `/agent` is answered with buttons,
/// and reading the thread back returns the same buttons on the persisted row.
#[tokio::test]
async fn agent_command_persists_its_actions_for_reload() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "persisted-card@test.com").await;
    let _coach = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Persisted Card Coach",
        "Keeps its buttons.",
    )
    .await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;

    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .json(&json!({"content": "/coach"}))
        .send(router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    let body: TurnResponse = resp.json();
    let live_title = turn_actions_title(&body).map(ToOwned::to_owned);
    let live_actions: Vec<(String, String, String)> = turn_actions(&body)
        .into_iter()
        .map(|a| (a.label.clone(), a.action_type.clone(), a.value.clone()))
        .collect();
    assert!(!live_actions.is_empty(), "the picker carries buttons");

    let resp = AxumTestRequest::get(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .send(router)
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    let listing: MessagesListResponse = resp.json();
    let reply = listing
        .messages
        .iter()
        .find(|m| m.role == "assistant")
        .expect("the persisted reply");
    assert_eq!(reply.id, body.assistant.message.id);
    let stored = reply
        .actions
        .as_ref()
        .expect("the reply keeps its controls");
    assert_eq!(stored.title, live_title);
    let stored_actions: Vec<(String, String, String)> = stored
        .actions
        .iter()
        .map(|a| (a.label.clone(), a.action_type.clone(), a.value.clone()))
        .collect();
    assert_eq!(stored_actions, live_actions);
    assert!(
        reply.scene_blocks.is_none(),
        "controls are not visuals: nothing for photograveur to resolve"
    );
}

/// An owner typing alone is offered nothing that acts on "the group": a solo
/// thread names no group, and the messaging DM's ambient fallback — the first
/// group the athlete belongs to — is off in the app. `/group members` acts on
/// the thread's group too. The commands that read the athlete's own groups
/// stay.
#[tokio::test]
async fn owner_in_a_solo_thread_is_not_offered_group_management() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "help-solo-owner@test.com").await;
    let agent_id = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Solo Thread Coach",
        "Coaches a group.",
    )
    .await;
    seed_group_membership(&resources, user_id, tenant_id, &agent_id, GroupRole::Owner).await;
    let router = ChatRoutes::routes(Arc::clone(&resources));

    let text = fetch_help(router, &auth).await;

    for hidden in [
        "/group invite",
        "/group agent",
        "/group respond",
        "/group digest",
        "/group members",
    ] {
        assert!(
            !text.contains(hidden),
            "`{hidden}` acts on the thread's group, and a solo thread has none:\n{text}"
        );
    }
    // `/group consent` in a solo thread withdraws from every group the athlete
    // belongs to, or asks which one to grant (carnet#1168).
    for shown in [
        "/group status",
        "/group leave",
        "/agent assign",
        "/group consent",
    ] {
        assert!(
            text.contains(shown),
            "`{shown}` reads the athlete's own groups, so it stays listed:\n{text}"
        );
    }
}

#[tokio::test]
async fn pillars_command_activates_onboarding_mode_no_llm_call() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "context-cmd@test.com").await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;

    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .json(&json!({"content": "/pillars"}))
        .send(router)
        .await;

    assert_eq!(resp.status_code(), StatusCode::OK);
    let body: TurnResponse = resp.json();

    // Deterministic command dispatch — no LLM turn, marked so clients skip
    // streaming UI. The greeting opens the guided walk on the North Star.
    assert_eq!(
        body.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON),
        "/pillars must dispatch as a command"
    );
    assert!(
        body.assistant.message.content.contains("North Star"),
        "expected the onboarding greeting, got: {}",
        body.assistant.message.content
    );

    // The handler flips the conversation into onboarding mode: subsequent
    // (non-command) turns run the guided pillar walk until coverage completes.
    let conv = resources
        .common
        .repos
        .chat
        .get_conversation(&conv_id, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .expect("conversation exists");
    assert!(
        OnboardingState::from_column(conv.onboarding_state.as_deref()).is_some(),
        "/pillars must activate onboarding_state on the conversation"
    );
}

/// An athlete who belongs to no group is shown no group commands.
///
/// Every one of them resolves a group before doing anything, so for this user
/// they can only answer "you are not a member of a group" — listing them
/// teaches nothing and reads as a broken bot.
#[tokio::test]
async fn help_hides_group_commands_from_an_athlete_with_no_group() {
    let resources = create_test_server_resources().await.unwrap();
    let (_uid, _tid, auth) = seed_user_tenant(&resources, "help-nogroup@test.com").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));

    let text = fetch_help(router, &auth).await;

    for hidden in [
        "/group consent",
        "/group invite",
        "/group members",
        "/group respond",
        "/group digest",
        "/group status",
        "/group leave",
        "/group agent",
        "/agent assign",
    ] {
        assert!(
            !text.contains(hidden),
            "`{hidden}` needs a group this athlete does not have:\n{text}"
        );
    }
    // The domain survives with exactly the commands that need no group: the
    // list (possibly empty) and the two ways into one — creating a group and
    // joining one by invite code.
    // Each command is a `- /command …` list item.
    let group_commands: Vec<&str> = text
        .lines()
        .filter_map(|l| {
            l.trim_start()
                .trim_start_matches("- ")
                .strip_prefix("/group")
        })
        .map(|rest| rest.split(" — ").next().unwrap_or(rest).trim())
        .map(|args| args.split_whitespace().next().unwrap_or(""))
        .collect();
    assert_eq!(
        group_commands,
        vec!["", "create", "join"],
        "only `/group`, `/group create` and `/group join` survive for a groupless athlete:\n{text}"
    );
    // Everything that does not need a group is untouched.
    for shown in ["/status", "/plan", "/agent ", "/pillars", "/timezone"] {
        assert!(
            text.contains(shown),
            "`{shown}` must still be listed:\n{text}"
        );
    }
}

/// A plain member sees the member-level group commands and none of the
/// admin-only ones — those whose handlers check `can_modify_settings` /
/// `can_manage_members` before acting (`/group digest` also admits the
/// group's attached human coach, which a plain member is not).
#[tokio::test]
async fn help_hides_admin_only_commands_from_a_plain_group_member() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "help-member@test.com").await;
    let agent_id = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Group Coach",
        "Coaches a group.",
    )
    .await;
    let group_id =
        seed_group_membership(&resources, user_id, tenant_id, &agent_id, GroupRole::Member).await;
    let router = ChatRoutes::routes(Arc::clone(&resources));

    let text = help_in_group_thread(&resources, router, &auth, tenant_id, group_id).await;

    for shown in [
        "/group consent",
        "/group members",
        "/group status",
        "/group leave",
    ] {
        assert!(
            text.contains(shown),
            "a member can run `{shown}`, so it must be listed:\n{text}"
        );
    }
    for hidden in [
        "/group invite",
        "/group agent",
        "/group respond",
        "/group digest",
        "/agent assign",
    ] {
        assert!(
            !text.contains(hidden),
            "`{hidden}` is owner/admin only and must not be listed for a member:\n{text}"
        );
    }
}

/// The group owner sees the admin-only commands the member does not.
#[tokio::test]
async fn help_shows_admin_only_commands_to_a_group_owner() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "help-owner@test.com").await;
    let agent_id = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Owned Group Coach",
        "Coaches a group.",
    )
    .await;
    let group_id =
        seed_group_membership(&resources, user_id, tenant_id, &agent_id, GroupRole::Owner).await;
    let router = ChatRoutes::routes(Arc::clone(&resources));

    let text = help_in_group_thread(&resources, router, &auth, tenant_id, group_id).await;

    for shown in [
        "/group invite",
        "/group agent agent-name",
        "/group respond mentions|all",
        "/group digest off|chat|managers",
        "/agent assign agent-id group-id",
        "/group consent [coach] yes|no",
    ] {
        assert!(
            text.contains(shown),
            "an owner can run `{shown}`, so it must be listed:\n{text}"
        );
    }
}

#[tokio::test]
async fn help_shows_argument_options_localized_headings_and_stable_order() {
    // /help is the only discovery surface for command arguments: a reader who
    // cannot see `yes|no` has no way to learn that /group consent takes one.
    // Pins all three properties of the rendered list — argument signatures,
    // localized domain headings, and deterministic ordering.
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "help-args@test.com").await;
    // Owner standing so every command is listed — the signatures, not the
    // role filter, are what this test pins.
    let agent_id = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Args Group Coach",
        "Coaches a group.",
    )
    .await;
    let group_id =
        seed_group_membership(&resources, user_id, tenant_id, &agent_id, GroupRole::Owner).await;
    let router = ChatRoutes::routes(Arc::clone(&resources));

    let text = help_in_group_thread(&resources, router, &auth, tenant_id, group_id).await;

    // Every command whose handler reads an argument advertises what it takes.
    for signature in [
        "/group consent [coach] yes|no",
        "/group respond mentions|all",
        "/group agent agent-name",
        "/plan [athlete] [week|today]",
        // Named, not a `pillar` placeholder: the athlete must be able to type
        // one of these without knowing the internal DB slugs.
        "/pillars [full|training|fuelling|sleep|mental|community|substances]",
        "/timezone area/city",
        "/agent add @handle",
        "/agent create [confirm token]",
        "/agent assign agent-id group-id",
        "/confirm action-id",
        "/deny action-id",
    ] {
        assert!(
            text.contains(signature),
            "/help must show `{signature}`, got:\n{text}"
        );
    }

    // Argument-free commands stay bare — no invented placeholder.
    assert!(
        text.contains("/status — ") && text.contains("/logout — "),
        "argument-free commands must render without a signature:\n{text}"
    );

    // Domain headings are localized (fr is the default locale) and bold, so
    // the in-app markdown renderers draw them as headings while a messaging
    // channel still reads them as a starred line. A raw domain slug in the
    // output means the heading has no messaging string.
    assert!(
        text.contains("**Entraînement**"),
        "training domain heading must be localized and bold:\n{text}"
    );
    // Descriptions come from the same five-locale registry as the headings —
    // a French reader gets a French line, not the frontmatter's English.
    assert!(
        text.contains("Afficher ton plan d'entraînement"),
        "command descriptions must be localized:\n{text}"
    );
    assert!(
        !text.contains("training:"),
        "raw domain slug leaked into /help:\n{text}"
    );

    // Commands are sorted within their domain — the registry stores them in a
    // HashMap, so an unsorted render reshuffles on every process start.
    // Compare the command halves, not whole lines: the em-dash separator sorts
    // after letters, so a whole-line sort is not the order commands are in.
    // Each command is one `- /command …` list item.
    let group_block: Vec<&str> = text
        .lines()
        .map(|l| l.trim_start().trim_start_matches("- "))
        .filter(|l| l.starts_with("/group"))
        .map(|l| l.trim().split(" — ").next().unwrap_or(l))
        .collect();
    assert!(
        group_block.len() >= 7,
        "expected the full /group block, got {group_block:?}"
    );
    let mut sorted = group_block.clone();
    sorted.sort_unstable();
    assert_eq!(
        group_block, sorted,
        "/help must list commands in a stable sorted order"
    );
}

/// `/agent assign` names its own group in the arguments, so an owner of *any*
/// group can run it — even from a room where they are only a plain member.
///
/// `/group invite`, `/group agent`, `/group respond` and `/group digest` resolve the
/// conversation's group and check the caller's role there, so the ambient role
/// decides them. `AgentAssignHandler` does not: it reads `get_member` on the
/// group id the caller typed. Deciding it on the ambient role hid a command
/// that works.
#[tokio::test]
async fn help_shows_agent_assign_to_an_owner_who_is_a_member_of_the_ambient_group() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) = seed_user_tenant(&resources, "help-two-groups@test.com").await;
    let agent_id = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Two Group Coach",
        "Coaches two groups.",
    )
    .await;

    // Owner of one group, plain member of another.
    seed_group_membership(&resources, user_id, tenant_id, &agent_id, GroupRole::Owner).await;
    let member_group =
        seed_group_membership(&resources, user_id, tenant_id, &agent_id, GroupRole::Member).await;

    // Bind the conversation to the group where the caller is only a member, so
    // the ambient role is Member no matter how the group list happens to sort.
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    resources
        .common
        .repos
        .chat
        .set_conversation_group_id(&conv_id, Some(&member_group.to_string()), tenant_id)
        .await
        .unwrap();

    let text = help_in_conversation(router, &auth, &conv_id).await;

    assert!(
        text.contains("/agent assign agent-id group-id"),
        "an owner of another group can run `/agent assign`, so it must be listed:\n{text}"
    );
    // The ambient-group commands are still filtered on the ambient role — this
    // is what proves the conversation resolved to the member group, and that
    // the fix did not simply widen the filter for everything.
    for hidden in [
        "/group invite",
        "/group agent",
        "/group respond",
        "/group digest",
    ] {
        assert!(
            !text.contains(hidden),
            "`{hidden}` acts on the ambient group, where this caller is only a member:\n{text}"
        );
    }
}

/// `/group status` and `/group leave` read `list_groups_for_user().first()`,
/// never the conversation's group — so belonging to *any* group is enough to
/// run them.
///
/// Deciding them on the conversation's group hid both from someone sitting
/// in a room bound to a group they are not a member of, even though the
/// commands would have answered about their own group. This is the same
/// defect class as `/agent assign`, in two more commands, and it is why
/// `/help` asks each handler instead of applying one shared rule to all of
/// them. `/group members` names who is who in the room's group, so it is
/// hidden with the other commands that act on it.
#[tokio::test]
async fn help_shows_own_group_commands_when_the_room_belongs_to_another_group() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant_id, auth) =
        seed_user_tenant(&resources, "help-foreign-room@test.com").await;
    let agent_id = seed_agent(
        &resources,
        user_id,
        tenant_id,
        "Foreign Room Coach",
        "Coaches a group.",
    )
    .await;

    // The caller's own group, which `/group status` would answer about.
    seed_group_membership(&resources, user_id, tenant_id, &agent_id, GroupRole::Member).await;

    // A second group the caller does NOT belong to, bound to the conversation.
    let (other_id, other_tenant, _) =
        seed_user_tenant(&resources, "help-room-owner@test.com").await;
    let foreign_agent = seed_agent(
        &resources,
        other_id,
        other_tenant,
        "Other Room Coach",
        "Coaches a group.",
    )
    .await;
    let foreign_group = seed_group_membership(
        &resources,
        other_id,
        tenant_id,
        &foreign_agent,
        GroupRole::Owner,
    )
    .await;

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;
    resources
        .common
        .repos
        .chat
        .set_conversation_group_id(&conv_id, Some(&foreign_group.to_string()), tenant_id)
        .await
        .unwrap();

    let text = help_in_conversation(router, &auth, &conv_id).await;

    for shown in ["/group status", "/group leave"] {
        assert!(
            text.contains(shown),
            "`{shown}` reads the caller's own group, so it must be listed even \
             though this room belongs to a group they are not in:\n{text}"
        );
    }
    // The commands that really do act on this room's group stay hidden — the
    // caller is not a member of it, so they would refuse.
    for hidden in [
        "/group invite",
        "/group agent",
        "/group respond",
        "/group digest",
        "/group consent",
        "/group members",
    ] {
        assert!(
            !text.contains(hidden),
            "`{hidden}` acts on this room's group, which the caller is not in:\n{text}"
        );
    }
}

/// A command answers in canot's rich-text dialect for the messaging channels
/// to render natively. The in-app surfaces parse markdown, so the same reply
/// must reach the web already re-expressed — live and in the persisted row —
/// or `/privacy` shows `<b>` tags and `/help` collapses into one paragraph.
#[tokio::test]
async fn command_replies_reach_the_web_as_markdown_and_persist_that_way() {
    let resources = create_test_server_resources().await.unwrap();
    let (_user_id, _tenant_id, auth) = seed_user_tenant(&resources, "cmd-markdown@test.com").await;
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let conv_id = create_conversation(router.clone(), &auth).await;

    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .json(&json!({"content": "/privacy"}))
        .send(router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    let body: TurnResponse = resp.json();
    assert_eq!(
        body.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON)
    );
    let live = body.assistant.message.content.clone();
    assert!(
        live.contains("**") && live.contains('`'),
        "the live reply must carry markdown emphasis and code, got:\n{live}"
    );
    assert!(
        !live.contains("<b>") && !live.contains("<code>"),
        "no rich-text tag may reach a markdown surface, got:\n{live}"
    );

    // The transcript row is what a reload draws; it holds the same text.
    let resp = AxumTestRequest::get(&format!("/api/chat/conversations/{conv_id}/messages"))
        .header("authorization", &auth)
        .send(router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    let stored: serde_json::Value = resp.json();
    let reply = stored["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("the command reply is persisted");
    let content = reply["content"].as_str().expect("content");
    assert!(
        content.contains("**") && !content.contains("<b>"),
        "the persisted row must hold the markdown form, got:\n{content}"
    );

    // `/help` is shaped so a markdown renderer keeps every command on its own
    // line: bold domain headings and one list item per command.
    let help = help_in_conversation(router, &auth, &conv_id).await;
    assert!(
        help.lines()
            .filter(|l| l.trim_start().starts_with("- /"))
            .count()
            >= 5,
        "/help must list commands as items, got:\n{help}"
    );
    assert!(
        help.contains("**"),
        "/help domain headings must be bold, got:\n{help}"
    );
}
