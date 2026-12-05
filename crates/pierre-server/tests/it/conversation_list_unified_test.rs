// ABOUTME: The unified conversation list over REST — kind facts, preview, unread badge, paging, read marker
// ABOUTME: One list for every thread a participant is in, whatever surface opened it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;
use pierre_core::permissions::scopes::OAuthScope;

use pierre_core::transport::Transport;
use pierre_core::transport::TransportPolicy;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use futures_util::stream;
use serde_json::json;
use tokio::time::sleep;
use uuid::Uuid;

use common::{
    create_test_server_resources, create_test_server_resources_with_llm,
    create_test_user_with_plan, generate_test_token,
};
use dravr_tronc::dates::Timestamp;
use helpers::agent_fixtures::{install_catalogue_agent, publish_catalogue_agent};
use helpers::axum_test::AxumTestRequest;
use helpers::room_reads::room_page;
use pierre_chat_pipeline::stages::persistence::get_conversation_history;
use pierre_chat_pipeline::stages::prompt_builder::build_llm_messages;
use pierre_chat_pipeline::{
    CommandPersistence, InputSource, PipelineHooks, ServedTurn, SurfaceId, SurfaceProfile,
    SurfaceRequest, TurnOrigin, TurnRequest,
};
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk, TokenUsage,
};
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
    NewGroupTranscriptEntry, TranscriptSpeaker,
};
use pierre_core::models::{
    AddMessageParams, AgentCategory, ConversationTurnId, CreateAgentRequest, TenantId,
    COMMAND_FINISH_REASON,
};
use pierre_database::repositories::MemberReplay;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::{
    ChatRoutes, ConversationListResponse, ConversationResponse, ConversationSummaryResponse,
    MessagesListResponse, TurnResponse, MAX_LIST_LIMIT,
};

/// One reply, real token counts, no tools — enough to run a coaching turn
/// through the real pipeline and watch what it does to the list.
struct ReplyingMockProvider;

const MOCK_REPLY: &str = "Ta semaine est bien dosée: garde le volume et dors davantage.";

#[async_trait]
impl LlmProvider for ReplyingMockProvider {
    fn name(&self) -> &'static str {
        "replying_mock"
    }
    fn display_name(&self) -> &'static str {
        "Replying Mock LLM (list pin)"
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

    async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, AppError> {
        Ok(ChatResponse {
            replay_blocks: None,
            content: MOCK_REPLY.to_owned(),
            model: "mock-model".to_owned(),
            usage: Some(TokenUsage::new(25, 15, 40)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
        let chunk = StreamChunk {
            delta: String::new(),
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        };
        Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

struct Fixture {
    resources: Arc<ServerContext>,
    router: axum::Router,
    tenant_id: TenantId,
    owner_id: Uuid,
    owner_auth: String,
    /// Same tenant as the owner; gets added to threads.
    member_id: Uuid,
    member_auth: String,
    /// Same tenant as the owner; never added.
    stranger_auth: String,
}

/// An owner, a member and a stranger in one tenant, each with a token scoped
/// to it, so every refusal under test is a membership decision.
async fn setup_on(resources: Arc<ServerContext>) -> Fixture {
    let repos = resources.agent.database.repositories();
    let (owner_id, owner, _) = create_test_user_with_plan(
        &resources.agent.database,
        "list-owner@test.com",
        "professional",
    )
    .await
    .unwrap();
    let (member_id, member, _) = create_test_user_with_plan(
        &resources.agent.database,
        "list-member@test.com",
        "professional",
    )
    .await
    .unwrap();
    let (stranger_id, stranger, _) = create_test_user_with_plan(
        &resources.agent.database,
        "list-stranger@test.com",
        "professional",
    )
    .await
    .unwrap();

    let tenant_id = repos
        .tenants
        .list_for_user(owner_id)
        .await
        .unwrap()
        .first()
        .unwrap()
        .id;
    for id in [member_id, stranger_id] {
        repos.users.update_tenant_id(id, tenant_id).await.unwrap();
    }
    let tenant_token = |user| {
        format!(
            "Bearer {}",
            resources
                .auth
                .auth_manager
                .generate_token_with_tenant(
                    user,
                    &resources.auth.jwks_manager,
                    Some(tenant_id.to_string()),
                )
                .unwrap()
        )
    };
    let member_auth = tenant_token(&member);
    let stranger_auth = tenant_token(&stranger);
    let owner_auth = format!("Bearer {}", generate_test_token(&resources, &owner).await);
    let router = ChatRoutes::routes(Arc::clone(&resources));

    Fixture {
        resources,
        router,
        tenant_id,
        owner_id,
        owner_auth,
        member_id,
        member_auth,
        stranger_auth,
    }
}

async fn setup() -> Fixture {
    setup_on(create_test_server_resources().await.unwrap()).await
}

async fn create_conversation(fx: &Fixture, body: serde_json::Value) -> ConversationResponse {
    let resp = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &fx.owner_auth)
        .json(&body)
        .send(fx.router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::CREATED);
    resp.json()
}

/// Append one row straight through the repository — a row the list must
/// count and preview but that moved nobody's read marker.
async fn add_row(
    fx: &Fixture,
    conversation_id: &str,
    user_id: Uuid,
    role: &str,
    content: &str,
) -> String {
    fx.resources
        .common
        .repos
        .chat
        .add_message(&AddMessageParams {
            tenant_id: fx.tenant_id,
            conversation_id,
            user_id: &user_id.to_string(),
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
        .unwrap()
        .id
}

async fn list(fx: &Fixture, auth: &str, query: &str) -> ConversationListResponse {
    let resp = AxumTestRequest::get(&format!("/api/chat/conversations{query}"))
        .header("authorization", auth)
        .send(fx.router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    resp.json()
}

async fn row(fx: &Fixture, auth: &str, conversation_id: &str) -> ConversationSummaryResponse {
    list(fx, auth, "")
        .await
        .conversations
        .into_iter()
        .find(|c| c.id == conversation_id)
        .expect("the conversation is listed")
}

async fn add_member(fx: &Fixture, conversation_id: &str) {
    let resp = AxumTestRequest::post(&format!(
        "/api/chat/conversations/{conversation_id}/participants"
    ))
    .header("authorization", &fx.owner_auth)
    .json(&json!({ "user_id": fx.member_id.to_string() }))
    .send(fx.router.clone())
    .await;
    assert_eq!(resp.status_code(), StatusCode::CREATED);
}

async fn mark_read(
    fx: &Fixture,
    auth: &str,
    conversation_id: &str,
    body: Option<serde_json::Value>,
) -> StatusCode {
    let request = AxumTestRequest::post(&format!("/api/chat/conversations/{conversation_id}/read"))
        .header("authorization", auth);
    let request = match body {
        Some(body) => request.json(&body),
        None => request,
    };
    request.send(fx.router.clone()).await.status_code()
}

async fn mark_unread(fx: &Fixture, auth: &str, conversation_id: &str) -> StatusCode {
    AxumTestRequest::delete(&format!("/api/chat/conversations/{conversation_id}/read"))
        .header("authorization", auth)
        .send(fx.router.clone())
        .await
        .status_code()
}

/// A long markdown reply carrying a chart marker, the shape an agent's
/// persisted row has after the visual was lifted out of it.
const LONG_REPLY: &str =
    "Ta charge grimpe depuis trois semaines.\n\n⟦viz:0⟧\n\nC'est pourquoi on coupe jeudi:   \
     une sortie facile de quarante minutes, puis deux jours complets de repos avant la longue \
     sortie du dimanche, que l'on garde à l'allure conversationnelle du début à la fin.";

#[tokio::test]
async fn every_row_carries_its_kind_facts_preview_and_counts() {
    let fx = setup().await;
    let repos = &fx.resources.common.repos;

    // A catalogue agent, installed for the owner: the row shows its @handle.
    let origin = publish_catalogue_agent(
        repos,
        fx.owner_id,
        fx.tenant_id,
        "Recovery Coach",
        "You are the recovery coach.",
    )
    .await;
    let installed = install_catalogue_agent(repos, origin, fx.owner_id, fx.tenant_id).await;

    // A coaching group the owner belongs to: the row shows its name.
    let now = Timestamp::now();
    let group_id = Uuid::new_v4();
    repos
        .groups
        .create_group(
            fx.tenant_id,
            &CoachingGroup {
                id: group_id,
                tenant_id: fx.tenant_id.to_string(),
                name: "Marathon Squad".to_owned(),
                description: None,
                agent_id: installed.id.to_string(),
                owner_id: fx.owner_id,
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
            },
        )
        .await
        .unwrap();
    repos
        .groups
        .add_member(&GroupMember {
            id: Uuid::new_v4(),
            group_id,
            user_id: fx.owner_id,
            tenant_id: fx.tenant_id.to_string(),
            role: GroupRole::Owner,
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

    // Three threads of three kinds, oldest first.
    let telegram = create_conversation(&fx, json!({ "title": "Telegram coach" })).await;
    assert!(repos
        .chat
        .set_conversation_channel(
            &telegram.id,
            &fx.owner_id.to_string(),
            fx.tenant_id,
            "telegram"
        )
        .await
        .unwrap());
    let grouped = create_conversation(
        &fx,
        json!({ "title": "Squad talk", "group_id": group_id.to_string() }),
    )
    .await;
    let coached = create_conversation(
        &fx,
        json!({ "title": "Recovery", "agent_id": installed.id.to_string() }),
    )
    .await;
    add_row(
        &fx,
        &coached.id,
        fx.owner_id,
        "user",
        "Comment va ma charge?",
    )
    .await;
    add_row(
        &fx,
        &coached.id,
        fx.owner_id,
        "tool_result",
        "<tool_result>…</tool_result>",
    )
    .await;
    add_row(&fx, &coached.id, fx.owner_id, "assistant", LONG_REPLY).await;

    let page = list(&fx, &fx.owner_auth, "").await;
    assert_eq!(page.total, 3);
    let ids: Vec<&str> = page.conversations.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            coached.id.as_str(),
            grouped.id.as_str(),
            telegram.id.as_str()
        ],
        "newest activity first"
    );

    let agent_row = &page.conversations[0];
    assert_eq!(
        agent_row.agent_id.as_deref(),
        Some(installed.id.to_string().as_str())
    );
    assert_eq!(agent_row.agent_handle.as_deref(), Some("recovery-coach"));
    assert_eq!(agent_row.agent_title.as_deref(), Some("Recovery Coach"));
    assert_eq!(
        agent_row.message_count, 3,
        "the agent's welcome and the two turns count; the tool row is not a turn"
    );
    assert_eq!(
        agent_row.unread_count, 2,
        "the welcome was read on create; rows written behind the marker are unread"
    );
    assert_eq!(agent_row.channel_type.as_deref(), Some("web"));
    let preview = agent_row.last_message.as_ref().expect("the newest row");
    assert_eq!(preview.role, "assistant");
    assert!(
        !preview.preview.contains('⟦'),
        "markers are stripped: {}",
        preview.preview
    );
    assert!(
        !preview.preview.contains('\n'),
        "one line: {}",
        preview.preview
    );
    assert!(
        !preview.preview.contains("  "),
        "whitespace collapsed: {}",
        preview.preview
    );
    assert!(
        preview.preview.starts_with(
            "Ta charge grimpe depuis trois semaines. C'est pourquoi on coupe jeudi: une sortie"
        ),
        "{}",
        preview.preview
    );
    assert_eq!(
        preview.preview.chars().count(),
        120,
        "cut at 120 characters"
    );
    assert_ne!(preview.created_at, "");

    let group_row = &page.conversations[1];
    assert_eq!(
        group_row.group_id.as_deref(),
        Some(group_id.to_string().as_str())
    );
    assert_eq!(group_row.group_name.as_deref(), Some("Marathon Squad"));
    assert_eq!(group_row.agent_id, None, "the room is bound to no agent");
    assert_eq!(
        (
            group_row.agent_handle.as_deref(),
            group_row.agent_title.as_deref()
        ),
        (Some("recovery-coach"), Some("Recovery Coach")),
        "bug: an unbound room is not named by the agent its group runs"
    );
    assert!(group_row.last_message.is_none());
    assert_eq!(group_row.unread_count, 0);

    let telegram_row = &page.conversations[2];
    assert_eq!(telegram_row.channel_type.as_deref(), Some("telegram"));
    assert!(telegram_row.group_id.is_none());
}

#[tokio::test]
async fn paging_is_clamped_and_the_total_is_the_participants_count() {
    let fx = setup().await;
    for i in 1..=3 {
        create_conversation(&fx, json!({ "title": format!("Thread {i}") })).await;
    }
    // A thread the owner was added to counts in their total like their own.
    let shared = fx
        .resources
        .common
        .repos
        .chat
        .create_conversation(
            &fx.member_id.to_string(),
            fx.tenant_id,
            "Member's",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    fx.resources
        .common
        .repos
        .chat
        .add_participant(
            &shared.id,
            fx.tenant_id,
            &fx.owner_id.to_string(),
            &fx.member_id.to_string(),
        )
        .await
        .unwrap();

    let page = list(&fx, &fx.owner_auth, "?limit=2").await;
    assert_eq!(page.conversations.len(), 2);
    assert_eq!(page.total, 4);
    assert_eq!(
        page.conversations[0].id, shared.id,
        "the newest thread leads"
    );

    let page = list(&fx, &fx.owner_auth, "?limit=0&offset=-3").await;
    assert_eq!(
        page.conversations.len(),
        1,
        "limit clamps up to one, offset up to zero"
    );
    assert_eq!(page.total, 4);

    let page = list(
        &fx,
        &fx.owner_auth,
        &format!("?limit={}", MAX_LIST_LIMIT * 10),
    )
    .await;
    assert_eq!(
        page.conversations.len(),
        4,
        "an oversized limit is capped, not refused"
    );

    let page = list(&fx, &fx.owner_auth, "?limit=3&offset=3").await;
    assert_eq!(page.conversations.len(), 1);
    assert_eq!(page.total, 4);

    // The member's total is their own; the stranger's is nothing.
    assert_eq!(list(&fx, &fx.member_auth, "").await.total, 1);
    let empty = list(&fx, &fx.stranger_auth, "").await;
    assert_eq!(empty.total, 0);
    assert!(empty.conversations.is_empty());
}

#[tokio::test]
async fn reading_the_thread_and_the_read_routes_move_the_unread_badge() {
    let fx = setup().await;
    let conv = create_conversation(&fx, json!({ "title": "Badge" })).await;
    let first = add_row(&fx, &conv.id, fx.owner_id, "user", "one").await;
    add_row(&fx, &conv.id, fx.owner_id, "assistant", "two").await;
    assert_eq!(row(&fx, &fx.owner_auth, &conv.id).await.unread_count, 2);

    // A peek (a poll from a hidden tab) returns the rows but reads nothing,
    // so the thread keeps badging the rows the athlete has not seen.
    let resp = AxumTestRequest::get(&format!(
        "/api/chat/conversations/{}/messages?peek=true",
        conv.id
    ))
    .header("authorization", &fx.owner_auth)
    .send(fx.router.clone())
    .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::OK,
        "bug: a peek at the thread was refused"
    );
    assert_eq!(
        resp.json::<MessagesListResponse>().messages.len(),
        2,
        "bug: a peek did not return the thread's rows"
    );
    assert_eq!(
        row(&fx, &fx.owner_auth, &conv.id).await.unread_count,
        2,
        "bug: a peek from a hidden tab moved the read marker"
    );

    // Opening the thread reads it.
    let resp = AxumTestRequest::get(&format!("/api/chat/conversations/{}/messages", conv.id))
        .header("authorization", &fx.owner_auth)
        .send(fx.router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    assert_eq!(resp.json::<MessagesListResponse>().messages.len(), 2);
    assert_eq!(row(&fx, &fx.owner_auth, &conv.id).await.unread_count, 0);

    // A member added later has read nothing; what they post is new to the owner.
    add_member(&fx, &conv.id).await;
    assert_eq!(row(&fx, &fx.member_auth, &conv.id).await.unread_count, 2);
    add_row(&fx, &conv.id, fx.member_id, "user", "three from the member").await;
    let owner_row = row(&fx, &fx.owner_auth, &conv.id).await;
    assert_eq!(owner_row.unread_count, 1);
    assert_eq!(
        owner_row.last_message.as_ref().unwrap().preview,
        "three from the member"
    );
    assert_eq!(owner_row.last_message.as_ref().unwrap().role, "user");

    // POST …/read with no body: the whole thread.
    assert_eq!(
        mark_read(&fx, &fx.owner_auth, &conv.id, None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(row(&fx, &fx.owner_auth, &conv.id).await.unread_count, 0);
    // The owner's marker is the owner's alone — and a row written straight
    // through the repository moves nobody's, so the member's own post counts
    // for them too until they open the thread.
    assert_eq!(row(&fx, &fx.member_auth, &conv.id).await.unread_count, 3);

    // DELETE …/read: mark unread — every turn counts again.
    assert_eq!(
        mark_unread(&fx, &fx.owner_auth, &conv.id).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(row(&fx, &fx.owner_auth, &conv.id).await.unread_count, 3);

    // POST …/read up to a named row: the rows after it stay unread.
    assert_eq!(
        mark_read(
            &fx,
            &fx.owner_auth,
            &conv.id,
            Some(json!({ "up_to_message_id": first }))
        )
        .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(row(&fx, &fx.owner_auth, &conv.id).await.unread_count, 2);

    // A row that is not in this thread, and a stranger, are both 404.
    assert_eq!(
        mark_read(
            &fx,
            &fx.owner_auth,
            &conv.id,
            Some(json!({ "up_to_message_id": "not-a-row" }))
        )
        .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        mark_read(&fx, &fx.stranger_auth, &conv.id, None).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        mark_unread(&fx, &fx.stranger_auth, &conv.id).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        row(&fx, &fx.owner_auth, &conv.id).await.unread_count,
        2,
        "nothing above moved it"
    );
}

#[tokio::test]
async fn a_command_turn_is_read_by_its_author_and_new_to_the_other_participant() {
    let fx = setup().await;
    let conv = create_conversation(&fx, json!({ "title": "Commands" })).await;
    add_member(&fx, &conv.id).await;

    let resp = AxumTestRequest::post(&format!("/api/chat/conversations/{}/messages", conv.id))
        .header("authorization", &fx.owner_auth)
        .json(&json!({ "content": "/status" }))
        .send(fx.router.clone())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);
    let turn: TurnResponse = resp.json();
    assert_eq!(
        turn.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON)
    );

    let owner_row = row(&fx, &fx.owner_auth, &conv.id).await;
    assert_eq!(
        owner_row.message_count, 2,
        "the command line and its answer are turns"
    );
    assert_eq!(owner_row.unread_count, 0, "the author just read the answer");
    let member_row = row(&fx, &fx.member_auth, &conv.id).await;
    assert_eq!(member_row.unread_count, 2, "the other participant has not");
    assert_eq!(member_row.last_message.as_ref().unwrap().role, "assistant");

    // The command rows are transcript, not prompt: the loader every coaching
    // turn reads through skips them, and a real row loaded beside them replays
    // alone.
    add_row(&fx, &conv.id, fx.owner_id, "user", "et pour samedi?").await;
    let history = get_conversation_history(
        fx.resources.common.repos.chat.as_ref(),
        &conv.id,
        &fx.owner_id.to_string(),
        fx.tenant_id,
        50,
        MemberReplay::about_nobody(),
    )
    .await
    .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].content, "et pour samedi?");
    let every_row = fx
        .resources
        .common
        .repos
        .chat
        .get_messages(&conv.id, &fx.owner_id.to_string(), fx.tenant_id)
        .await
        .unwrap();
    assert_eq!(every_row.len(), 3, "the transcript keeps all three");
    let (messages, _) = build_llm_messages(None, &every_row);
    assert_eq!(messages.len(), 1);
    assert!(!messages[0].content.contains("/status"));
}

/// One coaching turn on a thread shared with a second member, served over
/// `transport`; returns the fixture, the thread and the reply's text.
async fn coaching_turn_over(
    transport: Transport,
    channel_type: &'static str,
) -> (Fixture, ConversationResponse, String) {
    let fx = setup_on(
        create_test_server_resources_with_llm(Arc::new(ReplyingMockProvider))
            .await
            .unwrap(),
    )
    .await;
    let conv = create_conversation(&fx, json!({ "title": "Turn", "model": "mock-model" })).await;
    add_member(&fx, &conv.id).await;

    let profile = SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::Web,
        locale: "fr".to_owned(),
        transport: None,
        prose_contract: None,
    });
    let ctx = fx.resources.chat_pipeline_context();
    let served = pierre_chat_pipeline::execute(
        &ctx,
        TurnRequest {
            origin: TurnOrigin::Athlete,
            input_source: InputSource::Typed,
            conversation_id: conv.id.clone(),
            user_id: fx.owner_id,
            conversation_tenant_id: fx.tenant_id,
            tool_tenant_id: fx.tenant_id,
            content: "Comment se présente ma semaine d'entraînement?".to_owned(),
            turn_id: ConversationTurnId::new(),
            ambient_context: None,
            quote: None,
            channel_type,
            transport,
            is_direct_message: true,
            ambient_group_fallback: false,
            command_persistence: CommandPersistence::Always,
            sender_id: None,
            caller: None,
            hooks: PipelineHooks::none(),
            grant: OAuthScope::self_grant(),
        },
        &profile,
    )
    .await
    .expect("the turn is served");
    let ServedTurn::Pipeline(envelope) = served else {
        panic!("a plain-prose turn runs the pipeline");
    };
    let reply = envelope.assistant.message.content.clone();
    assert!(
        !reply.trim().is_empty(),
        "the turn carries the coach's reply"
    );
    (fx, conv, reply)
}

#[tokio::test]
async fn an_app_turn_leaves_its_reply_unread_until_the_app_shows_it() {
    let (fx, conv, reply) = coaching_turn_over(Transport::WebApp, "web").await;

    // The author's own message is read; the reply waits for the app to put it
    // on screen, which advances the marker — the athlete may have left the
    // thread before it landed.
    let owner_row = row(&fx, &fx.owner_auth, &conv.id).await;
    assert_eq!(owner_row.message_count, 2);
    assert_eq!(
        owner_row.unread_count, 1,
        "only the reply is new to the author until their app shows it"
    );
    let newest = owner_row.last_message.as_ref().unwrap();
    assert_eq!(newest.role, "assistant");
    // The preview is the persisted reply's head, on one line.
    let one_line: String = reply.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        one_line.starts_with(newest.preview.as_str()),
        "preview {:?} is the head of {one_line:?}",
        newest.preview
    );

    let member_row = row(&fx, &fx.member_auth, &conv.id).await;
    assert_eq!(
        member_row.unread_count, 2,
        "both rows are new to the other participant"
    );
}

/// A messaging channel reports no reading, and the athlete read the reply
/// where it was delivered: the author's whole turn is read.
#[tokio::test]
async fn a_messaging_turn_reads_its_reply_for_its_author() {
    let (fx, conv, _) = coaching_turn_over(Transport::Messaging, "telegram").await;

    let owner_row = row(&fx, &fx.owner_auth, &conv.id).await;
    assert_eq!(
        owner_row.message_count, 2,
        "the turn stored the message and its reply"
    );
    assert_eq!(owner_row.unread_count, 0, "the author's own turn is read");
}

/// A list row is drawn as plain text on both clients — there is no markdown
/// renderer behind it — so the preview must carry words, not syntax.
///
/// Regression: `/help` replies opened with a `**Compte**` heading and the
/// sidebar showed the asterisks (observed on dev, 2026-09-02). The reply
/// itself renders correctly in the transcript; only the row was raw.
#[test]
fn a_list_preview_drops_the_formatting_a_row_cannot_render() {
    use pierre_mcp_server::routes::chat::preview_text;

    let preview = preview_text(
        "Commandes disponibles : **Compte**\n- /logout — Délier ce compte\n- `/privacy on`",
    );

    assert_eq!(
        preview, "Commandes disponibles : Compte - /logout — Délier ce compte - /privacy on",
        "the row must read as words: no asterisks, no backticks, one line"
    );
}

/// The markers a reply carries for the client's own renderer never belong in
/// a row either, and an athlete's stray asterisk is not formatting.
#[test]
fn a_list_preview_keeps_prose_the_athlete_typed() {
    use pierre_mcp_server::routes::chat::preview_text;

    assert_eq!(
        preview_text("⟦viz:0⟧ 5 x 400m* at threshold"),
        "5 x 400m* at threshold",
        "an unclosed marker is the athlete's own text and survives; the viz marker does not"
    );
}

/// A coaching group whose room the owner is a member of, and the owner's own
/// copy of it, opened through the conversation route.
async fn owner_room(fx: &Fixture, name: &str) -> (Uuid, ConversationResponse) {
    let repos = &fx.resources.common.repos;
    let agent_id = repos
        .agents
        .create(
            fx.owner_id,
            fx.tenant_id,
            &CreateAgentRequest {
                title: "Room Agent".to_owned(),
                description: None,
                system_prompt: "You are helpful".to_owned(),
                category: AgentCategory::Custom,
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
            },
        )
        .await
        .unwrap()
        .id
        .to_string();
    let now = Timestamp::now();
    let group_id = Uuid::new_v4();
    repos
        .groups
        .create_group(
            fx.tenant_id,
            &CoachingGroup {
                id: group_id,
                tenant_id: fx.tenant_id.to_string(),
                name: name.to_owned(),
                description: None,
                agent_id,
                owner_id: fx.owner_id,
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
            },
        )
        .await
        .unwrap();
    repos
        .groups
        .add_member(&GroupMember {
            id: Uuid::new_v4(),
            group_id,
            user_id: fx.owner_id,
            tenant_id: fx.tenant_id.to_string(),
            role: GroupRole::Owner,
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
    let room = create_conversation(
        fx,
        json!({ "title": name, "group_id": group_id.to_string() }),
    )
    .await;
    (group_id, room)
}

/// One entry of `group`'s room in the owner's words, and its id.
async fn room_entry(fx: &Fixture, group_id: Uuid, content: &str) -> Uuid {
    let repos = &fx.resources.common.repos;
    let group = group_id.to_string();
    repos
        .groups
        .append_transcript_entry(&NewGroupTranscriptEntry {
            group_id: &group,
            tenant_id: &fx.tenant_id.to_string(),
            author_user_id: fx.owner_id,
            speaker: TranscriptSpeaker::Member,
            content,
            source_conversation_id: None,
            source_message_id: None,
            origin: None,
            transport_policy: TransportPolicy::AnyTransport,
            carried: &[],
        })
        .await
        .unwrap();
    // The newest entry, read as its author reads it: their own words.
    room_page(repos, &group, fx.owner_id, None, 1)
        .await
        .unwrap()
        .first()
        .expect("the entry just written")
        .id
}

/// Rows written one after another land at distinct instants.
async fn next_instant() {
    sleep(Duration::from_millis(5)).await;
}

/// A room thread shows the room's transcript, so its reader marks read up to
/// a room entry (carnet#1988): the marker moves to that entry's instant,
/// covering the reader's own rows before it, and never moves back.
#[tokio::test]
async fn a_room_thread_marks_read_up_to_a_room_entry() {
    let fx = setup().await;
    let (group_id, room) = owner_room(&fx, "Lea's room").await;

    add_row(&fx, &room.id, fx.owner_id, "user", "before the entry").await;
    next_instant().await;
    let entry = room_entry(&fx, group_id, "Léa: séance faite").await;
    next_instant().await;
    let after = add_row(&fx, &room.id, fx.owner_id, "assistant", "after the entry").await;
    assert_eq!(
        row(&fx, &fx.owner_auth, &room.id).await.unread_count,
        2,
        "both own rows start unread"
    );

    assert_eq!(
        mark_read(
            &fx,
            &fx.owner_auth,
            &room.id,
            Some(json!({ "up_to_entry_id": entry.to_string() }))
        )
        .await,
        StatusCode::NO_CONTENT,
        "an entry of the conversation's own room marks"
    );
    assert_eq!(
        row(&fx, &fx.owner_auth, &room.id).await.unread_count,
        1,
        "the row before the entry is read, the one after it is not"
    );

    // Past the entry, then the entry again: the marker stays where it is.
    assert_eq!(
        mark_read(
            &fx,
            &fx.owner_auth,
            &room.id,
            Some(json!({ "up_to_message_id": after }))
        )
        .await,
        StatusCode::NO_CONTENT,
        "a message past the entry marks"
    );
    assert_eq!(
        mark_read(
            &fx,
            &fx.owner_auth,
            &room.id,
            Some(json!({ "up_to_entry_id": entry.to_string() }))
        )
        .await,
        StatusCode::NO_CONTENT,
        "re-marking an older entry is accepted"
    );
    assert_eq!(
        row(&fx, &fx.owner_auth, &room.id).await.unread_count,
        0,
        "an older entry never moves the marker back"
    );
}

/// Naming both a message and an entry is a 400; an entry of another room,
/// an id that is no entry, a thread tied to no room and a stranger are all
/// 404, and none of them moves the marker.
#[tokio::test]
async fn a_room_entry_mark_read_refuses_what_is_not_this_rooms() {
    let fx = setup().await;
    let (group_id, room) = owner_room(&fx, "Room A").await;
    let (other_group, _) = owner_room(&fx, "Room B").await;
    let message = add_row(&fx, &room.id, fx.owner_id, "user", "hello").await;
    next_instant().await;
    let entry = room_entry(&fx, group_id, "mine").await;
    let foreign = room_entry(&fx, other_group, "another room's").await;
    let solo = create_conversation(&fx, json!({ "title": "Not a room" })).await;

    assert_eq!(
        mark_read(
            &fx,
            &fx.owner_auth,
            &room.id,
            Some(json!({ "up_to_message_id": message, "up_to_entry_id": entry.to_string() }))
        )
        .await,
        StatusCode::BAD_REQUEST,
        "naming both a message and an entry is refused"
    );
    for (conversation, id) in [
        (&room.id, foreign.to_string()),
        (&room.id, Uuid::new_v4().to_string()),
        (&room.id, "not-an-entry".to_owned()),
        (&solo.id, entry.to_string()),
    ] {
        assert_eq!(
            mark_read(
                &fx,
                &fx.owner_auth,
                conversation,
                Some(json!({ "up_to_entry_id": id }))
            )
            .await,
            StatusCode::NOT_FOUND,
            "{id} on {conversation}"
        );
    }
    assert_eq!(
        mark_read(
            &fx,
            &fx.stranger_auth,
            &room.id,
            Some(json!({ "up_to_entry_id": entry.to_string() }))
        )
        .await,
        StatusCode::NOT_FOUND,
        "a stranger never learns the thread exists"
    );
    assert_eq!(
        row(&fx, &fx.owner_auth, &room.id).await.unread_count,
        1,
        "nothing above moved the marker"
    );
}
