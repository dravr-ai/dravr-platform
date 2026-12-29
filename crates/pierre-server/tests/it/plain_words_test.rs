// ABOUTME: "help" and "change agent" written alone are answered by their card, with no model call
// ABOUTME: Pins the app, a messenger DM, the stored words, and that a longer message still reaches the agent

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#2208. Which words count is unit-tested beside them
//! (`pierre_commands::plain_words`); these tests hold the surfaces to it.

use std::sync::Arc;

use axum::http::StatusCode;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::{ChatRoutes, TurnResponse};
use serde_json::json;
use serial_test::serial;
use uuid::Uuid;

use crate::common::{
    create_test_server_resources_with_chat_provider, create_test_user_with_plan,
    generate_test_token,
};
use crate::helpers::agent_fixtures::select_own_agent;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::command_e2e::{CommandE2e, RouterLlm};
use crate::helpers::recording_llm::RecordingProvider;

struct App {
    resources: Arc<ServerContext>,
    provider: Arc<RecordingProvider>,
    auth: String,
    conversation: String,
}

async fn app() -> App {
    let provider = Arc::new(RecordingProvider::answering("Model reply."));
    let resources = create_test_server_resources_with_chat_provider(provider.clone())
        .await
        .unwrap();
    let email = format!("plain-words-{}@example.com", Uuid::new_v4());
    let (user_id, user, tenant_id) =
        create_test_user_with_plan(&resources.agent.database, &email, "professional")
            .await
            .unwrap();
    let repos = &resources.common.repos;
    select_own_agent(repos, user_id, tenant_id).await;
    let conversation = repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant_id,
            "Mine",
            "mock-model",
            None,
            None,
        )
        .await
        .unwrap()
        .id;
    let auth = format!("Bearer {}", generate_test_token(&resources, &user).await);
    App {
        resources,
        provider,
        auth,
        conversation,
    }
}

impl App {
    async fn say(&self, content: &str) -> TurnResponse {
        let path = format!("/api/chat/conversations/{}/messages", self.conversation);
        let response = AxumTestRequest::post(&path)
            .header("authorization", &self.auth)
            .json(&json!({ "content": content }))
            .send(ChatRoutes::routes(Arc::clone(&self.resources)))
            .await;
        assert_eq!(response.status_code(), StatusCode::OK, "{content}");
        response.json()
    }
}

#[tokio::test]
async fn an_ask_in_plain_words_answers_as_its_command_does() {
    let app = app().await;
    for (words, command) in [("Help!", "/help"), ("Changer d’agent ?", "/agent")] {
        let plain = app.say(words).await;
        let typed = app.say(command).await;
        assert_eq!(
            plain.assistant.finish_reason.as_deref(),
            Some("command"),
            "bug: {words} went to the model"
        );
        assert_eq!(
            plain.assistant.message.content, typed.assistant.message.content,
            "bug: {words} is not answered as {command} is"
        );
        assert_eq!(
            plain.user_message.content, words,
            "bug: the athlete's own words were rewritten in their thread"
        );
    }
    assert_eq!(
        app.provider.calls_so_far(),
        0,
        "bug: a card cost a model call"
    );
}

#[tokio::test]
async fn a_question_holding_the_words_reaches_the_agent() {
    let app = app().await;
    let turn = app.say("Can you help me change my long run?").await;
    assert_ne!(
        turn.assistant.finish_reason.as_deref(),
        Some("command"),
        "bug: a question was answered with a card"
    );
    assert!(app.provider.calls_so_far() > 0, "bug: no model ran");
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_messenger_dm_takes_plain_words_as_the_command() {
    let llm = RouterLlm::new();
    let resources = create_test_server_resources_with_chat_provider(Arc::<RouterLlm>::clone(&llm))
        .await
        .unwrap();
    let e2e = CommandE2e::start(resources, llm).await;
    let member = e2e.linked_member(false).await;
    for words in ["/status", "Ayuda", "Agent wechseln"] {
        let ack = e2e.send_dm(&member, words).await;
        assert_eq!(
            ack.messages_stored(),
            0,
            "bug: {words} was queued as a chat turn"
        );
    }
}
