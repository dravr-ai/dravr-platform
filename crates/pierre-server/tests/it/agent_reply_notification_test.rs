// ABOUTME: Drives a real in-app turn in an agent's thread over HTTP and reads the notifications the athlete holds
// ABOUTME: An unread reply badges its thread and raises nothing; reading a thread marks read the notifications opening it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An agent's reply in the in-app chat notifies no one, read or not
//! (carnet#1950): a reply the athlete has not opened shows in its thread, and
//! the thread's unread badge is the only sign of it.
//!
//! The notifications that do open a thread — a routine's post that landed in
//! the app — are marked read once the athlete reads that thread.

#![cfg(feature = "client-notifications")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use async_trait::async_trait;
use futures_util::stream;
use pierre_core::errors::AppError;
use pierre_core::models::agents::{AgentCategory, CreateAgentRequest};
use pierre_core::models::{TenantId, User};
use pierre_llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk, TokenUsage,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_notifications::models::Notification;
use pierre_notifications::triggers::trigger_routine_post;
use pierre_notifications::TenantId as CommereTenantId;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::Client;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::time::sleep;

/// The model's answer; its words do not matter here.
const REPLY: &str = "Caffeine lowers perceived effort, so a steady pace feels easier.";

/// A general question: it reads none of the athlete's data, so the model's
/// reply is what the turn serves.
const GENERAL_QUESTION: &str = "How does caffeine affect endurance?";

/// The agent bound to the thread, who writes the reply.
const AGENT_TITLE: &str = "Road Running Agent";

/// Longer than any wait for the athlete to read a reply before telling them
/// of it (the notification carnet#1950 removed waited five seconds), so a
/// notification raised late is still caught.
const PAST_ANY_GRACE: Duration = Duration::from_secs(8);

/// Answers every call with [`REPLY`].
struct FixedReplyProvider;

#[async_trait]
impl LlmProvider for FixedReplyProvider {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn display_name(&self) -> &'static str {
        "Fixed reply LLM (tests)"
    }

    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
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
            content: REPLY.to_owned(),
            model: "mock-model".to_owned(),
            usage: Some(TokenUsage::new(40, 12, 52)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
        let chunk = StreamChunk {
            delta: REPLY.to_owned(),
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        };
        Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// A server whose model answers [`REPLY`], its chat routes on a live listener,
/// and an athlete holding a session token there.
struct Athlete {
    resources: Arc<ServerContext>,
    base_url: String,
    user: User,
    token: String,
    tenant_id: TenantId,
}

impl Athlete {
    async fn boot(email: &str) -> Self {
        let resources: Arc<ServerContext> =
            common::create_test_server_resources_with_llm(Arc::new(FixedReplyProvider))
                .await
                .expect("server resources");
        let app = ChatRoutes::routes(Arc::clone(&resources));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr: SocketAddr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        let (user, token) = common::create_test_tenant_with_provider(&resources, email)
            .await
            .expect("create user + token + provider");
        let tenant_id = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()[0]
            .id;
        Self {
            resources,
            base_url: format!("http://{addr}"),
            user,
            token,
            tenant_id,
        }
    }

    /// Every notification the athlete holds right now, whatever its category,
    /// read or not.
    async fn notifications(&self) -> Vec<Notification> {
        self.resources
            .common
            .notification_service
            .as_ref()
            .expect("the server boots with its notification service")
            .list_notifications(
                self.user.id,
                CommereTenantId(self.tenant_id.as_uuid()),
                10,
                0,
                None,
                false,
            )
            .await
            .unwrap()
            .0
    }

    /// Raise the notification that a routine's post landed in thread
    /// `conversation_id`, through the server's own notification service.
    async fn routine_post_in(&self, conversation_id: &str) {
        let service = self
            .resources
            .common
            .notification_service
            .as_ref()
            .expect("the server boots with its notification service");
        trigger_routine_post(
            service,
            self.user.id,
            CommereTenantId(self.tenant_id.as_uuid()),
            conversation_id,
            AGENT_TITLE,
            None,
        )
        .await;
    }

    /// An agent the athlete authored, for a thread to be bound to.
    async fn agent(&self) -> String {
        let agent = self
            .resources
            .common
            .repos
            .agents
            .create(
                self.user.id,
                self.tenant_id,
                &CreateAgentRequest {
                    title: AGENT_TITLE.to_owned(),
                    description: Some("Answers the athlete's question".to_owned()),
                    system_prompt: "You answer endurance questions briefly.".to_owned(),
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
                },
            )
            .await
            .unwrap();
        agent.id.to_string()
    }

    /// Open a thread with `thread` as its creation body, returning its id.
    async fn thread(&self, thread: Value) -> String {
        let response = Client::new()
            .post(format!("{}/api/chat/conversations", self.base_url))
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .header(CONTENT_TYPE, "application/json")
            .json(&thread)
            .send()
            .await
            .expect("create conversation");
        assert!(
            response.status().is_success(),
            "test setup bug: the thread was refused: {}",
            response.status()
        );
        let created: Value = response.json().await.expect("conversation json");
        created["id"].as_str().expect("conversation id").to_owned()
    }

    /// Ask [`GENERAL_QUESTION`] in `conversation_id` from the athlete's app
    /// session, and check the response carries the reply.
    async fn ask(&self, conversation_id: &str) {
        let response = Client::new()
            .post(format!(
                "{}/api/chat/conversations/{conversation_id}/messages",
                self.base_url
            ))
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .header(CONTENT_TYPE, "application/json")
            .json(&json!({ "content": GENERAL_QUESTION }))
            .send()
            .await
            .expect("POST send_message");
        assert!(
            response.status().is_success(),
            "bug: the turn was refused: {}",
            response.status()
        );
        let turn: Value = response.json().await.expect("turn json");
        assert_eq!(
            turn["assistant"]["message"]["content"], REPLY,
            "bug: the turn did not serve the model's reply: {turn}"
        );
    }

    /// The thread's row in the athlete's conversation list.
    async fn listed(&self, conversation_id: &str) -> Value {
        let list: Value = Client::new()
            .get(format!("{}/api/chat/conversations", self.base_url))
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .send()
            .await
            .expect("GET conversations")
            .json()
            .await
            .expect("conversation list json");
        list["conversations"]
            .as_array()
            .expect("a conversation list")
            .iter()
            .find(|row| row["id"] == conversation_id)
            .cloned()
            .unwrap_or_else(|| panic!("bug: the thread is not listed: {list}"))
    }

    /// Read the newest window of `conversation_id`, as the open thread does.
    async fn read(&self, conversation_id: &str) {
        let response = Client::new()
            .get(format!(
                "{}/api/chat/conversations/{conversation_id}/messages",
                self.base_url
            ))
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .send()
            .await
            .expect("GET messages");
        assert!(
            response.status().is_success(),
            "bug: the athlete could not read their own thread: {}",
            response.status()
        );
    }
}

/// The notification in `rows` that opens thread `conversation_id`.
fn opening<'rows>(rows: &'rows [Notification], conversation_id: &str) -> &'rows Notification {
    rows.iter()
        .find(|row| {
            row.data
                .as_ref()
                .and_then(|data| data.get("id"))
                .and_then(Value::as_str)
                == Some(conversation_id)
        })
        .unwrap_or_else(|| panic!("bug: no notification opens {conversation_id}: {rows:?}"))
}

/// An athlete who left the thread before the reply landed: past any grace the
/// reply is still unread and badges the thread, and nothing is raised for it —
/// no inbox row, so no push and no linked chat. A routine's post raised next
/// in the same thread is listed, so the empty inbox was read where a
/// notification would have been.
#[tokio::test(flavor = "multi_thread")]
async fn an_unread_reply_raises_no_notification() {
    let athlete = Athlete::boot("agent-notice-unread@example.com").await;
    let agent_id = athlete.agent().await;
    let conversation_id = athlete
        .thread(json!({ "title": "Caffeine", "model": "mock-model", "agent_id": agent_id }))
        .await;
    athlete.ask(&conversation_id).await;

    sleep(PAST_ANY_GRACE).await;
    let row = athlete.listed(&conversation_id).await;
    assert_eq!(
        row["last_message"]["role"], "assistant",
        "test setup bug: the reply is not the thread's newest row: {row}"
    );
    assert!(
        row["unread_count"]
            .as_i64()
            .is_some_and(|unread| unread > 0),
        "bug: the reply no longer badges the thread it is unread in: {row}"
    );
    let rows = athlete.notifications().await;
    assert!(
        rows.is_empty(),
        "bug: an unread agent reply raised a notification: {rows:?}"
    );

    athlete.routine_post_in(&conversation_id).await;
    let rows = athlete.notifications().await;
    assert_eq!(
        rows.len(),
        1,
        "test setup bug: the inbox read is not the athlete's: {rows:?}"
    );
    assert_eq!(
        opening(&rows, &conversation_id).notification_type,
        "coach_message",
        "test setup bug: the routine's notification is not the agent message"
    );
}

/// Reading a thread marks read the notifications that open it, and only
/// those: another thread's stays unread in the inbox.
#[tokio::test(flavor = "multi_thread")]
async fn reading_a_thread_marks_its_notifications_read() {
    let athlete = Athlete::boot("agent-notice-clear@example.com").await;
    let read_thread = athlete
        .thread(json!({ "title": "Monday", "model": "mock-model" }))
        .await;
    let other_thread = athlete
        .thread(json!({ "title": "Tuesday", "model": "mock-model" }))
        .await;
    athlete.routine_post_in(&read_thread).await;
    athlete.routine_post_in(&other_thread).await;
    let rows = athlete.notifications().await;
    assert_eq!(
        rows.len(),
        2,
        "test setup bug: one notification per thread: {rows:?}"
    );
    assert!(
        rows.iter().all(|row| row.read_at.is_none()),
        "bug: a notification was read before its thread was: {rows:?}"
    );

    athlete.read(&read_thread).await;

    let rows = athlete.notifications().await;
    assert!(
        opening(&rows, &read_thread).read_at.is_some(),
        "bug: reading the thread left its notification unread: {rows:?}"
    );
    assert!(
        opening(&rows, &other_thread).read_at.is_none(),
        "bug: reading one thread marked another thread's notification read: {rows:?}"
    );
}
