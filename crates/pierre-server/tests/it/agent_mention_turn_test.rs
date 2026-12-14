// ABOUTME: A `@handle` mention hands one turn to an installed agent and nothing after it
// ABOUTME: Driven through the turn ladder on web and the Telegram webhook, asserting the prompt the model got
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `@handle` routes one turn — the `ultracode` shape.
//!
//! The assertion point is the system prompt the model actually received: a
//! `@recovery-agent` turn is assembled from the recovery agent's persona, the
//! next plain turn from the conversation's own agent, and the conversation row
//! never moves. Both the web ladder and a real Telegram webhook are driven,
//! because the two surfaces used to run separate ladders, and a mention
//! grammar that lived on one of them would have missed the other.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_core::transport::TransportPolicy;
use pierre_test_support::account::accept_current_terms;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::common::{create_test_server_resources_with_llm, generate_test_token};
use crate::helpers::agent_fixtures::{install_catalogue_agent, publish_catalogue_agent};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::coach_roster_fixtures::{coach, coached_group, group_agent, join, person};
use async_trait::async_trait;
use axum::http::StatusCode;
use dravr_tronc::dates::Timestamp;
use futures_util::stream;
use pierre_chat_pipeline::stages::agent_mention::{mention_candidates, strip_mention};
use pierre_chat_pipeline::{
    CommandPersistence, InputSource, PipelineHooks, ServedTurn, SurfaceId, SurfaceProfile,
    SurfaceRequest, TurnOrigin, TurnRequest,
};
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatMessage, ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, MessageRole,
    StreamChunk, TokenUsage,
};
use pierre_core::models::agents::{AgentCategory, AgentHandle, CreateAgentRequest};
use pierre_core::models::{
    AddMessageParams, AnsweringAgent, ConnectionType, ConversationTurnId, Tenant, TenantId, User,
    UserStatus,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::{ChatRoutes, MessagesListResponse, TurnResponse};
use serial_test::serial;
use tokio::task::spawn_blocking;
use tokio::time::sleep;
use uuid::Uuid;

/// Marker each persona's system prompt carries, so the assembled prompt says
/// which agent it was built from.
const RECOVERY_MARKER: &str = "RECOVERY_PERSONA_MARKER";
const TEMPO_MARKER: &str = "TEMPO_PERSONA_MARKER";
const STRENGTH_MARKER: &str = "STRENGTH_PERSONA_MARKER";

/// The message the athlete types, and what the model reads once the resolved
/// token is stripped.
const MENTION_TURN: &str = "@recovery-coach comment gérer ma récupération cette semaine ?";
const MENTION_TURN_FOR_MODEL: &str = "comment gérer ma récupération cette semaine ?";
const PLAIN_TURN: &str = "Et jeudi, quel tempo viser pour ma sortie longue ?";

type RequestLog = Arc<Mutex<Vec<Vec<ChatMessage>>>>;

/// Records every request the pipeline sends, so the test reads the prompt
/// the model was given rather than inferring it from the reply.
///
/// Mock is test-only: the LLM boundary is the assertion point itself.
struct CapturingLlm {
    requests: RequestLog,
}

impl CapturingLlm {
    fn new() -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn log(&self) -> RequestLog {
        Arc::clone(&self.requests)
    }

    fn record(&self, request: &ChatRequest) {
        self.requests.lock().unwrap().push(request.messages.clone());
    }
}

#[async_trait]
impl LlmProvider for CapturingLlm {
    fn name(&self) -> &'static str {
        "capturing_mock"
    }
    fn display_name(&self) -> &'static str {
        "Capturing mock LLM (mention pin)"
    }
    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::STREAMING
            | LlmCapabilities::FUNCTION_CALLING
            | LlmCapabilities::SYSTEM_MESSAGES
    }
    fn default_model(&self) -> &'static str {
        "mock-model"
    }
    fn available_models(&self) -> &[String] {
        &[]
    }

    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
        self.record(request);
        Ok(ChatResponse {
            replay_blocks: None,
            content: "Bien reçu, on regarde ça ensemble.".to_owned(),
            model: "mock-model".to_owned(),
            usage: Some(TokenUsage::new(12, 6, 18)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, request: &ChatRequest) -> Result<ChatStream, AppError> {
        self.record(request);
        let chunk = StreamChunk {
            delta: "Bien reçu, on regarde ça ensemble.".to_owned(),
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        };
        Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// The coaching request for one turn: the captured request carrying a user
/// message that is exactly `user_text`. Background extraction calls quote the
/// transcript inside a larger prompt, so they never match.
fn coaching_request(log: &RequestLog, user_text: &str) -> Option<Vec<ChatMessage>> {
    log.lock()
        .unwrap()
        .iter()
        .find(|messages| {
            messages
                .iter()
                .any(|m| matches!(m.role, MessageRole::User) && m.content == user_text)
        })
        .cloned()
}

/// Poll for the coaching request of a turn served on a background task.
async fn wait_for_coaching_request(log: &RequestLog, user_text: &str) -> Vec<ChatMessage> {
    for _ in 0..150 {
        if let Some(request) = coaching_request(log, user_text) {
            return request;
        }
        sleep(Duration::from_millis(200)).await;
    }
    panic!("no coaching request carrying {user_text:?} reached the model within 30s");
}

/// Every system message of a request, joined — the assembled prompt.
fn system_prompt(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .filter(|m| matches!(m.role, MessageRole::System))
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Create an active athlete owning their own tenant, with a synthetic
/// provider connection so the turn clears the onboarding gate.
async fn create_athlete(resources: &Arc<ServerContext>, email: &str) -> (Uuid, TenantId) {
    let password_hash =
        spawn_blocking(|| bcrypt::hash("Mention123!", bcrypt::DEFAULT_COST).unwrap())
            .await
            .unwrap();
    let mut user = User::new(
        email.to_owned(),
        password_hash,
        Some("Mention Athlete".to_owned()),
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
        name: format!("Tenant {email}"),
        slug: format!("tenant-{tenant_id}"),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: user_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    resources
        .common
        .repos
        .tenants
        .create(&tenant)
        .await
        .unwrap();
    resources
        .common
        .repos
        .users
        .update_tenant_id(user_id, tenant_id)
        .await
        .unwrap();
    resources
        .common
        .repos
        .provider_connections
        .register_connection(
            user_id,
            tenant_id,
            "synthetic",
            &ConnectionType::Synthetic,
            None,
        )
        .await
        .unwrap();
    (user_id, tenant_id)
}

/// An agent the athlete authored themselves — the kind a conversation is bound
/// to — carrying `system_prompt`.
async fn create_custom_agent(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    title: &str,
    system_prompt: &str,
) -> String {
    let request = CreateAgentRequest {
        title: title.to_owned(),
        description: Some(format!("{title} for the mention pin")),
        system_prompt: system_prompt.to_owned(),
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
    resources
        .common
        .repos
        .agents
        .create(user_id, tenant_id, &request)
        .await
        .unwrap()
        .id
        .to_string()
}

/// The agent the conversation row is bound to, read back from the store.
async fn conversation_agent(
    resources: &Arc<ServerContext>,
    conversation_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Option<String> {
    resources
        .common
        .repos
        .chat
        .get_conversation(conversation_id, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .expect("the conversation exists")
        .agent_id
}

/// The athlete's persisted messages, oldest first.
async fn persisted_user_rows(
    resources: &Arc<ServerContext>,
    conversation_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Vec<String> {
    resources
        .common
        .repos
        .chat
        .get_recent_messages(
            conversation_id,
            &user_id.to_string(),
            tenant_id,
            50,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap()
        .into_iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content)
        .collect()
}

/// The answering-agent ids stored on the athlete's assistant rows, oldest first.
async fn persisted_answering_agents(
    resources: &Arc<ServerContext>,
    conversation_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Vec<Option<String>> {
    resources
        .common
        .repos
        .chat
        .get_recent_messages(
            conversation_id,
            &user_id.to_string(),
            tenant_id,
            50,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap()
        .into_iter()
        .filter(|m| m.role == "assistant")
        .map(|m| m.answered_by.map(|answered| answered.agent_id))
        .collect()
}

/// Run one web turn through the ladder every surface uses, and return the
/// title of the agent the envelope says answered it.
async fn web_turn(
    resources: &Arc<ServerContext>,
    conversation_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
    content: &str,
) -> Option<String> {
    let profile = SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::Web,
        locale: "fr".to_owned(),
        transport: None,
        prose_contract: None,
    });
    let ctx = resources.chat_pipeline_context();
    let served = pierre_chat_pipeline::execute(
        &ctx,
        TurnRequest {
            origin: TurnOrigin::Athlete,
            input_source: InputSource::Typed,
            conversation_id: conversation_id.to_owned(),
            user_id,
            conversation_tenant_id: tenant_id,
            tool_tenant_id: tenant_id,
            content: content.to_owned(),
            turn_id: ConversationTurnId::new(),
            ambient_context: None,
            quote: None,
            channel_type: "web",
            transport: Transport::WebApp,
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
    .expect("the turn must be admitted and served");
    let ServedTurn::Pipeline(envelope) = served else {
        panic!("a plain-prose turn must run the pipeline");
    };
    envelope.answered_by
}

/// The grammar is `AgentHandle::parse`, opened by a `@` at a token boundary.
#[test]
fn mention_grammar_is_the_handle_grammar() {
    let handles = |text: &str| {
        mention_candidates(text)
            .iter()
            .map(|h| h.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(handles(MENTION_TURN), ["recovery-coach"]);
    assert_eq!(
        handles("Hey @recovery-coach, and (@strength_v2)!"),
        ["recovery-coach", "strength_v2"],
        "punctuation ends a token; a bracket opens one"
    );
    assert_eq!(
        handles("@recovery-coach @recovery-coach"),
        ["recovery-coach"],
        "no repeats"
    );
    assert!(
        handles("write to jf@dravr.ai").is_empty(),
        "an address is not a mention"
    );
    assert!(
        handles("@Recovery-Coach").is_empty(),
        "the grammar is CoachHandle::parse: lowercase only"
    );
    let found = handles("no mention here");
    assert!(found.is_empty(), "expected empty, got {found:?}");
}

/// Only the resolved token goes, and the gap it leaves is closed.
#[test]
fn stripping_removes_only_the_resolved_token_and_closes_the_gap() {
    let recovery = AgentHandle::parse("recovery-coach").unwrap();
    assert_eq!(
        strip_mention(MENTION_TURN, &recovery),
        MENTION_TURN_FOR_MODEL
    );
    assert_eq!(
        strip_mention("Hey @recovery-coach, how?", &recovery),
        "Hey, how?"
    );
    assert_eq!(strip_mention("ask @recovery-coach", &recovery), "ask");
    assert_eq!(
        strip_mention("@recovery-coach and @tempo-coach", &recovery),
        "and @tempo-coach",
        "another coach's token stays"
    );
    assert_eq!(
        strip_mention("@recovery-coach", &recovery),
        "@recovery-coach",
        "a bare summon is kept, an empty turn would be dropped"
    );
    assert_eq!(strip_mention("plain text", &recovery), "plain text");
}

/// The `ultracode` shape, end to end on the web ladder: the mentioned agent's
/// persona assembles the mentioned turn, the stripped text is what the model
/// reads while the raw text is what persists, the conversation row is never
/// written, and the next plain turn is the conversation's own agent again.
#[tokio::test]
#[serial]
async fn a_mention_routes_that_turn_only_and_the_next_turn_reverts() {
    let mock = CapturingLlm::new();
    let log = mock.log();
    let resources = create_test_server_resources_with_llm(Arc::new(mock))
        .await
        .unwrap();
    let repos = &resources.common.repos;

    let (author_id, author_tenant) = create_athlete(&resources, "mention-author@example.com").await;
    let (athlete_id, athlete_tenant) =
        create_athlete(&resources, "mention-athlete@example.com").await;

    let origin = publish_catalogue_agent(
        repos,
        author_id,
        author_tenant,
        "Recovery Coach",
        &format!("{RECOVERY_MARKER}: you are the recovery coach."),
    )
    .await;
    let installed = install_catalogue_agent(repos, origin, athlete_id, athlete_tenant).await;
    assert_eq!(installed.handle.as_deref(), Some("recovery-coach"));

    let tempo_id = create_custom_agent(
        &resources,
        athlete_id,
        athlete_tenant,
        "Tempo Coach",
        &format!("{TEMPO_MARKER}: you are the tempo coach."),
    )
    .await;
    let conversation = repos
        .chat
        .create_conversation(
            &athlete_id.to_string(),
            athlete_tenant,
            "mention pin",
            "mock-model",
            Some(&tempo_id),
            None,
        )
        .await
        .unwrap();

    // Turn 1 — addressed to the installed recovery agent.
    let answered_by = web_turn(
        &resources,
        &conversation.id,
        athlete_id,
        athlete_tenant,
        MENTION_TURN,
    )
    .await;
    assert_eq!(
        answered_by.as_deref(),
        Some(installed.title.as_str()),
        "the envelope names the mentioned agent, which is who the reply notification names"
    );
    assert_eq!(
        persisted_answering_agents(&resources, &conversation.id, athlete_id, athlete_tenant).await,
        vec![Some(installed.id.to_string())],
        "the stored reply row keeps the id of the agent that answered it (carnet#1836)"
    );
    let request = coaching_request(&log, MENTION_TURN_FOR_MODEL)
        .expect("the mentioned turn reaches the model with the token stripped");
    let prompt = system_prompt(&request);
    assert!(
        prompt.contains(RECOVERY_MARKER),
        "the mentioned coach's persona must assemble the turn: {prompt}"
    );
    assert!(
        !prompt.contains(TEMPO_MARKER),
        "the conversation's own coach must not leak into the mentioned turn: {prompt}"
    );
    assert!(
        prompt.contains("Answer as the recovery-coach agent"),
        "the voice anchor names the mentioned agent: {prompt}"
    );
    assert!(
        coaching_request(&log, MENTION_TURN).is_none(),
        "the raw token must not reach the model"
    );
    assert_eq!(
        persisted_user_rows(&resources, &conversation.id, athlete_id, athlete_tenant).await,
        vec![MENTION_TURN.to_owned()],
        "the persisted row keeps the athlete's raw text"
    );
    assert_eq!(
        conversation_agent(&resources, &conversation.id, athlete_id, athlete_tenant)
            .await
            .as_deref(),
        Some(tempo_id.as_str()),
        "a mention never writes the conversation's coach_id"
    );

    // Turn 2 — plain: the conversation's own agent is back.
    let answered_by = web_turn(
        &resources,
        &conversation.id,
        athlete_id,
        athlete_tenant,
        PLAIN_TURN,
    )
    .await;
    let tempo_title = repos
        .agents
        .get_by_id(&tempo_id, athlete_id, athlete_tenant)
        .await
        .unwrap()
        .expect("the athlete's own agent reads back")
        .title;
    assert_eq!(
        answered_by.as_deref(),
        Some(tempo_title.as_str()),
        "the envelope names the conversation's own agent again, not its title"
    );
    assert_eq!(
        persisted_answering_agents(&resources, &conversation.id, athlete_id, athlete_tenant).await,
        vec![Some(installed.id.to_string()), Some(tempo_id.clone())],
        "each stored reply keeps its own agent: the mention does not rewrite the next"
    );
    let request = coaching_request(&log, PLAIN_TURN).expect("the plain turn reaches the model");
    let prompt = system_prompt(&request);
    assert!(
        prompt.contains(TEMPO_MARKER),
        "the next turn reverts to the conversation's own coach: {prompt}"
    );
    assert!(
        !prompt.contains(RECOVERY_MARKER),
        "the mention must not outlive its turn: {prompt}"
    );
    assert_eq!(
        conversation_agent(&resources, &conversation.id, athlete_id, athlete_tenant)
            .await
            .as_deref(),
        Some(tempo_id.as_str())
    );
}

/// Over HTTP, the reply to a mention names the agent that answered it, on the
/// live turn and on the stored row the thread reads back, and the next plain
/// turn names the thread's own agent: the thread header alone said the wrong
/// one for a mentioned reply (carnet#1836).
#[tokio::test]
#[serial]
async fn the_http_reply_names_the_agent_that_answered() {
    let mock = CapturingLlm::new();
    let resources = create_test_server_resources_with_llm(Arc::new(mock))
        .await
        .unwrap();
    let repos = &resources.common.repos;

    let (author_id, author_tenant) = create_athlete(&resources, "http-author@example.com").await;
    let (athlete_id, athlete_tenant) = create_athlete(&resources, "http-athlete@example.com").await;
    let origin = publish_catalogue_agent(
        repos,
        author_id,
        author_tenant,
        "Recovery Coach",
        &format!("{RECOVERY_MARKER}: you are the recovery coach."),
    )
    .await;
    let installed = install_catalogue_agent(repos, origin, athlete_id, athlete_tenant).await;
    let tempo_id = create_custom_agent(
        &resources,
        athlete_id,
        athlete_tenant,
        "Tempo Coach",
        &format!("{TEMPO_MARKER}: you are the tempo coach."),
    )
    .await;
    let conversation = repos
        .chat
        .create_conversation(
            &athlete_id.to_string(),
            athlete_tenant,
            "mention over http",
            "mock-model",
            Some(&tempo_id),
            None,
        )
        .await
        .unwrap();

    let user = repos
        .users
        .get(athlete_id, athlete_tenant)
        .await
        .unwrap()
        .expect("the athlete exists");
    let auth = format!("Bearer {}", generate_test_token(&resources, &user).await);
    let router = ChatRoutes::routes(Arc::clone(&resources));
    let url = format!("/api/chat/conversations/{}/messages", conversation.id);

    let mentioned = AxumTestRequest::post(&url)
        .header("authorization", &auth)
        .json(&serde_json::json!({ "content": MENTION_TURN }))
        .send(router.clone())
        .await;
    assert_eq!(mentioned.status_code(), StatusCode::OK);
    let mentioned: TurnResponse = mentioned.json();
    assert_eq!(
        mentioned.assistant.message.answered_by.as_deref(),
        Some(installed.id.to_string().as_str()),
        "the live turn response carries the mentioned agent's id"
    );
    assert_eq!(
        mentioned.assistant.message.answered_by_title.as_deref(),
        Some(installed.title.as_str()),
        "and its title"
    );

    let plain = AxumTestRequest::post(&url)
        .header("authorization", &auth)
        .json(&serde_json::json!({ "content": PLAIN_TURN }))
        .send(router.clone())
        .await;
    assert_eq!(plain.status_code(), StatusCode::OK);
    let plain: TurnResponse = plain.json();
    assert_eq!(
        plain.assistant.message.answered_by.as_deref(),
        Some(tempo_id.as_str()),
        "the next turn carries the thread's own agent"
    );
    assert_eq!(
        plain.assistant.message.answered_by_title.as_deref(),
        Some("Tempo Coach")
    );

    let listed = AxumTestRequest::get(&url)
        .header("authorization", &auth)
        .send(router)
        .await;
    assert_eq!(listed.status_code(), StatusCode::OK);
    let listed: MessagesListResponse = listed.json();
    let replies: Vec<(Option<String>, Option<String>)> = listed
        .messages
        .into_iter()
        .filter(|m| m.role == "assistant")
        .map(|m| (m.answered_by, m.answered_by_title))
        .collect();
    assert_eq!(
        replies,
        vec![
            (
                Some(installed.id.to_string()),
                Some(installed.title.clone())
            ),
            (Some(tempo_id), Some("Tempo Coach".to_owned())),
        ],
        "the thread read back heads each reply with the agent that answered it"
    );
}

/// A mention resolves only against installed agents: a catalogue agent the
/// athlete never installed does not route, and neither does a handle nobody
/// owns. The turn proceeds with its text untouched.
#[tokio::test]
#[serial]
async fn a_mention_of_an_agent_that_is_not_installed_does_not_route() {
    let mock = CapturingLlm::new();
    let log = mock.log();
    let resources = create_test_server_resources_with_llm(Arc::new(mock))
        .await
        .unwrap();
    let repos = &resources.common.repos;

    let (author_id, author_tenant) =
        create_athlete(&resources, "uninstalled-author@example.com").await;
    let (athlete_id, athlete_tenant) =
        create_athlete(&resources, "uninstalled-athlete@example.com").await;

    // Published, so `strength-agent` exists in the catalogue — but the athlete
    // never installed it.
    publish_catalogue_agent(
        repos,
        author_id,
        author_tenant,
        "Strength Coach",
        &format!("{STRENGTH_MARKER}: you are the strength coach."),
    )
    .await;

    let tempo_id = create_custom_agent(
        &resources,
        athlete_id,
        athlete_tenant,
        "Tempo Coach",
        &format!("{TEMPO_MARKER}: you are the tempo coach."),
    )
    .await;
    let conversation = repos
        .chat
        .create_conversation(
            &athlete_id.to_string(),
            athlete_tenant,
            "uninstalled pin",
            "mock-model",
            Some(&tempo_id),
            None,
        )
        .await
        .unwrap();

    for text in [
        "@strength-coach quel plan de force pour la saison ?",
        "@nobody-here que penses-tu de ma semaine ?",
    ] {
        web_turn(
            &resources,
            &conversation.id,
            athlete_id,
            athlete_tenant,
            text,
        )
        .await;
        let request = coaching_request(&log, text)
            .unwrap_or_else(|| panic!("an unresolved mention reaches the model untouched: {text}"));
        let prompt = system_prompt(&request);
        assert!(
            prompt.contains(TEMPO_MARKER),
            "the conversation's own coach answers {text:?}: {prompt}"
        );
        assert!(
            !prompt.contains(STRENGTH_MARKER),
            "a coach the athlete never installed must not answer {text:?}: {prompt}"
        );
        assert_eq!(
            conversation_agent(&resources, &conversation.id, athlete_id, athlete_tenant)
                .await
                .as_deref(),
            Some(tempo_id.as_str())
        );
    }
}

#[cfg(feature = "client-messaging")]
mod messaging {
    use super::*;
    use crate::helpers::axum_test::AxumTestRequest;
    use axum::http::StatusCode;
    use pierre_database::backends::factory::DatabaseBackend;
    use pierre_database::backends::{
        CreateChannelLinkParams, MessagingRepository, UpsertChannelConfigParams,
    };
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use serde_json::json;

    const TG_SECRET: &str = "mention_pin_secret";
    const CHAT_ID: i64 = 771_001;

    /// The conversation id the messaging session points at, once it exists.
    async fn session_conversation_id(resources: &ServerContext, user_id: Uuid) -> Option<String> {
        // `messaging_sessions.user_id` is a `uuid` column on PostgreSQL and text
        // on SQLite; the cast lets one bound text id serve both.
        const SQL: &str = "SELECT pierre_conversation_id FROM messaging_sessions \
             WHERE CAST(user_id AS TEXT) = $1";
        let user = user_id.to_string();
        let row: Option<(Option<String>,)> = match resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_as(SQL)
                .bind(&user)
                .fetch_optional(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_as(SQL)
                .bind(&user)
                .fetch_optional(db.pool())
                .await
                .unwrap(),
        };
        row.and_then(|r| r.0)
    }

    /// Post one private-chat Telegram message through the real webhook.
    async fn send_telegram(resources: &Arc<ServerContext>, msg_id: i64, text: &str) {
        let router = MessagingRoutes::routes(Arc::clone(resources));
        let response = AxumTestRequest::post("/api/messaging/webhook/telegram")
            .header("content-type", "application/json")
            .header("x-telegram-bot-api-secret-token", TG_SECRET)
            .json(&json!({
                "update_id": 9_100 + msg_id,
                "message": {
                    "message_id": msg_id,
                    "date": Timestamp::now().epoch_seconds(),
                    "chat": { "id": CHAT_ID, "type": "private" },
                    "from": { "id": CHAT_ID, "is_bot": false, "first_name": "Mention" },
                    "text": text
                }
            }))
            .send(router)
            .await;
        assert_eq!(
            response.status_code(),
            StatusCode::OK,
            "webhooks always ack"
        );
    }

    /// The same two turns through Telegram: the mention grammar lives on the
    /// ladder, not on a surface, so a messaging channel routes exactly like
    /// web with no client change.
    #[tokio::test]
    #[serial]
    async fn a_mention_from_telegram_routes_exactly_like_web() {
        let mock = CapturingLlm::new();
        let log = mock.log();
        let resources = create_test_server_resources_with_llm(Arc::new(mock))
            .await
            .unwrap();
        let repos = &resources.common.repos;
        let db: &dyn MessagingRepository = &*repos.messaging;

        let (author_id, author_tenant) =
            create_athlete(&resources, "tg-mention-author@example.com").await;
        let (athlete_id, tenant_id) =
            create_athlete(&resources, "tg-mention-athlete@example.com").await;
        // A returning athlete: a fresh messaging conversation opens the platform
        // intake (profile type, then the PAR-Q) and reads the *next* inbound
        // message as its answer, which would swallow the plain turn below. An
        // athlete who already answered on web is left alone, and that is the
        // conversation a mention lands in.
        for step in ["profile_type", "parq"] {
            repos
                .user_onboarding
                .set_onboarding_step(
                    &athlete_id.to_string(),
                    step,
                    "complete",
                    None,
                    Some(&tenant_id.to_string()),
                )
                .await
                .unwrap();
        }

        let origin = publish_catalogue_agent(
            repos,
            author_id,
            author_tenant,
            "Recovery Coach",
            &format!("{RECOVERY_MARKER}: you are the recovery coach."),
        )
        .await;
        let installed = install_catalogue_agent(repos, origin, athlete_id, tenant_id).await;
        assert_eq!(installed.handle.as_deref(), Some("recovery-coach"));

        // The conversation's own agent, selected the way `/agent add` selects
        // it, so the messaging session binds it when it opens.
        let tempo_id = create_custom_agent(
            &resources,
            athlete_id,
            tenant_id,
            "Tempo Coach",
            &format!("{TEMPO_MARKER}: you are the tempo coach."),
        )
        .await;
        repos
            .agents
            .activate_agent(&tempo_id, athlete_id, tenant_id)
            .await
            .unwrap()
            .expect("activation resolves the coach");

        db.upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            channel_type: "telegram",
            api_key: None,
            api_secret: None,
            webhook_secret: Some(TG_SECRET),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: Some("12345:MENTION_BOT"),
            is_active: true,
        })
        .await
        .unwrap();
        db.create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: &athlete_id.to_string(),
            channel_type: "telegram",
            channel_user_id: &CHAT_ID.to_string(),
            display_name: Some("Mention Athlete"),
        })
        .await
        .unwrap();

        // Turn 1 — the mention.
        send_telegram(&resources, 1, MENTION_TURN).await;
        let request = wait_for_coaching_request(&log, MENTION_TURN_FOR_MODEL).await;
        let prompt = system_prompt(&request);
        assert!(
            prompt.contains(RECOVERY_MARKER),
            "the mentioned coach's persona must assemble the Telegram turn: {prompt}"
        );
        assert!(
            !prompt.contains(TEMPO_MARKER),
            "the conversation's own coach must not leak into the mentioned turn: {prompt}"
        );
        let conversation_id = session_conversation_id(&resources, athlete_id)
            .await
            .expect("turn 1 opened the session's conversation");
        assert_eq!(
            conversation_agent(&resources, &conversation_id, athlete_id, tenant_id)
                .await
                .as_deref(),
            Some(tempo_id.as_str()),
            "the session's conversation stays bound to the selected coach"
        );

        // Turn 2 — plain: the conversation's own agent again, same row.
        send_telegram(&resources, 2, PLAIN_TURN).await;
        let request = wait_for_coaching_request(&log, PLAIN_TURN).await;
        let prompt = system_prompt(&request);
        assert!(
            prompt.contains(TEMPO_MARKER),
            "the next Telegram turn reverts to the conversation's own coach: {prompt}"
        );
        assert!(
            !prompt.contains(RECOVERY_MARKER),
            "the mention must not outlive its turn: {prompt}"
        );
        assert_eq!(
            session_conversation_id(&resources, athlete_id)
                .await
                .as_deref(),
            Some(conversation_id.as_str()),
            "both turns ride the same conversation row"
        );
        assert_eq!(
            conversation_agent(&resources, &conversation_id, athlete_id, tenant_id)
                .await
                .as_deref(),
            Some(tempo_id.as_str())
        );
    }
}

/// A reply the group's own agent wrote keeps its title when a member of another
/// tenant reloads the room, while an agent that is neither the reader's, the
/// room's tenant's nor the group's stays unnamed: the lookup never crosses a
/// tenant line the live turn did not.
#[tokio::test]
#[serial]
async fn a_member_in_another_tenant_reads_the_group_agents_title_and_no_stranger() {
    let resources = create_test_server_resources_with_llm(Arc::new(CapturingLlm::new()))
        .await
        .unwrap();
    let repos = &resources.common.repos;

    let owner = coach(&resources, "group-owner@example.com", "Group Owner").await;
    let member = person(&resources, "group-member@example.com", "Group Member").await;
    assert_ne!(
        owner.tenant, member.tenant,
        "the case needs the reader outside the agent's tenant"
    );
    let agent_id = group_agent(&resources, &owner).await;
    let group = coached_group(&resources, owner.tenant, owner.id, &agent_id, "Squad").await;
    join(&resources, group, member.id, member.tenant, true).await;
    let stranger_id = create_custom_agent(
        &resources,
        owner.id,
        owner.tenant,
        "Stranger",
        "not the room's",
    )
    .await;

    let conversation = repos
        .chat
        .create_conversation(
            &member.id.to_string(),
            member.tenant,
            "Squad room",
            "mock-model",
            None,
            Some(&group.to_string()),
        )
        .await
        .unwrap();
    let member_id = member.id.to_string();
    for (content, answered_by) in [("room agent", &agent_id), ("stranger", &stranger_id)] {
        // Both were resolved in the room's tenant, which neither lives in.
        repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id: member.tenant,
                conversation_id: &conversation.id,
                user_id: &member_id,
                role: "assistant",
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
                answered_by: Some(AnsweringAgent {
                    agent_id: answered_by,
                    tenant_id: member.tenant,
                }),
                ai_consent_sources: &[],
            })
            .await
            .unwrap();
    }

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let listed = AxumTestRequest::get(&format!(
        "/api/chat/conversations/{}/messages",
        conversation.id
    ))
    .header("authorization", &member.auth)
    .send(router)
    .await;
    assert_eq!(listed.status_code(), StatusCode::OK);
    let listed: MessagesListResponse = listed.json();
    let titles: Vec<(String, Option<String>)> = listed
        .messages
        .into_iter()
        .filter(|m| m.role == "assistant")
        .map(|m| (m.content, m.answered_by_title))
        .collect();
    assert_eq!(
        titles,
        vec![
            ("room agent".to_owned(), Some("Group Agent".to_owned())),
            ("stranger".to_owned(), None),
        ],
        "bug: the reload drops the group agent's title, or names an agent outside every tenant the reader may read"
    );
}

/// A member of another tenant mentions an agent of their own in a room filed
/// under the coach's tenant. The row records the tenant the mention resolved
/// in, so the coach's reload reads the title there, and only there: the same
/// agent recorded under the coach's tenant, where it does not live, stays
/// unnamed.
#[tokio::test]
#[serial]
async fn a_mention_by_a_member_of_another_tenant_keeps_its_title_in_the_room() {
    let resources = create_test_server_resources_with_llm(Arc::new(CapturingLlm::new()))
        .await
        .unwrap();
    let repos = &resources.common.repos;

    let owner = coach(&resources, "mention-owner@example.com", "Mention Owner").await;
    let member = person(&resources, "mention-member@example.com", "Mention Member").await;
    assert_ne!(owner.tenant, member.tenant);
    let agent_id = group_agent(&resources, &owner).await;
    let group = coached_group(&resources, owner.tenant, owner.id, &agent_id, "Squad").await;
    join(&resources, group, member.id, member.tenant, true).await;
    let members_agent = create_custom_agent(
        &resources,
        member.id,
        member.tenant,
        "Member Coach",
        "theirs",
    )
    .await;

    let conversation = repos
        .chat
        .create_conversation(
            &owner.id.to_string(),
            owner.tenant,
            "Squad room",
            "mock-model",
            None,
            Some(&group.to_string()),
        )
        .await
        .unwrap();
    let owner_id = owner.id.to_string();
    for (content, resolved_in) in [
        ("where it lives", member.tenant),
        ("where it does not", owner.tenant),
    ] {
        repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id: owner.tenant,
                conversation_id: &conversation.id,
                user_id: &owner_id,
                role: "assistant",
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
                answered_by: Some(AnsweringAgent {
                    agent_id: &members_agent,
                    tenant_id: resolved_in,
                }),
                ai_consent_sources: &[],
            })
            .await
            .unwrap();
    }

    let router = ChatRoutes::routes(Arc::clone(&resources));
    let listed = AxumTestRequest::get(&format!(
        "/api/chat/conversations/{}/messages",
        conversation.id
    ))
    .header("authorization", &owner.auth)
    .send(router)
    .await;
    assert_eq!(listed.status_code(), StatusCode::OK);
    let listed: MessagesListResponse = listed.json();
    let titles: Vec<(String, Option<String>)> = listed
        .messages
        .into_iter()
        .filter(|m| m.role == "assistant")
        .map(|m| (m.content, m.answered_by_title))
        .collect();
    assert_eq!(
        titles,
        vec![
            ("where it lives".to_owned(), Some("Member Coach".to_owned())),
            ("where it does not".to_owned(), None),
        ],
        "bug: the reload loses a cross-tenant mention's title, or reads an agent in a tenant it does not live in"
    );
}
