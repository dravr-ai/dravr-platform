// ABOUTME: Integration tests for the chat route handlers
// ABOUTME: Tests conversation CRUD, messaging, and authentication flows
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use common::{
    create_test_server_resources, create_test_server_resources_with_llm, create_test_tenant,
    create_test_user, create_test_user_with_plan, spawn_chat_server, TestLlmProvider,
};
use helpers::axum_test::AxumTestRequest;
use pierre_config::constants::usage_quotas::DEFAULT_MAX_ACTIVE_CONVERSATIONS;
use pierre_contremaitre::messaging_strings::{DEFAULT_LOCALE, KEY_NEW_CONVERSATION_TITLE};
use pierre_core::models::agents::{AgentCategory, AgentVisibility, CreateSystemAgentRequest};
use pierre_mcp_server::routes::chat::{ChatRoutes, ConversationListResponse, ConversationResponse};

use axum::http::StatusCode;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::Client;
use serde_json::{json, Value};
use std::sync::Arc;

// ============================================================================
// Test Helpers
// ============================================================================

async fn setup_test_environment() -> (axum::Router, String) {
    let resources = create_test_server_resources().await.unwrap();
    let (_user_id, user) = create_test_user(&resources.agent.database).await.unwrap();

    // Generate a JWT token for the user
    let token = resources
        .auth
        .auth_manager
        .generate_token(&user, &resources.auth.jwks_manager)
        .unwrap();

    // Create the chat router
    let router = ChatRoutes::routes(resources);

    (router, format!("Bearer {token}"))
}

// ============================================================================
// Conversation CRUD Tests
// ============================================================================

#[tokio::test]
async fn test_create_conversation() {
    let (router, auth_token) = setup_test_environment().await;

    let response = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({
            "title": "Test Conversation",
            "model": "gemini-1.5-flash"
        }))
        .send(router)
        .await;

    assert_eq!(response.status_code(), StatusCode::CREATED);

    let conv: ConversationResponse = response.json();
    assert_eq!(conv.title, "Test Conversation");
    assert_eq!(conv.model, "gemini-1.5-flash");
    assert_eq!(conv.total_tokens, 0);
    assert!(conv.agent_id.is_none());
}

#[tokio::test]
async fn test_create_conversation_without_agent_defaults_to_none() {
    // Client-provided system_prompt strings were removed when we reified agent_id
    // on chat_conversations. New conversations default to agent_id = NULL and the
    // server falls back to the default Pierre prompt at runtime.
    let (router, auth_token) = setup_test_environment().await;

    let response = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({
            "title": "Fitness Chat",
            "model": "gemini-1.5-pro"
        }))
        .send(router)
        .await;

    assert_eq!(response.status_code(), StatusCode::CREATED);

    let conv: ConversationResponse = response.json();
    assert_eq!(conv.title, "Fitness Chat");
    assert_eq!(conv.model, "gemini-1.5-pro");
    assert!(conv.agent_id.is_none());
}

/// A client that sends no title gets one the way every forged thread does:
/// the agent's title when one is attached, else the untitled name in the
/// caller's language. The clients stopped inventing their own so the stored
/// title is the one both of them print.
#[tokio::test]
async fn test_create_conversation_without_title_is_named_by_the_server() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, user, tenant_id) =
        create_test_user_with_plan(&resources.agent.database, "named@example.com", "starter")
            .await
            .unwrap();
    let token = resources
        .auth
        .auth_manager
        .generate_token(&user, &resources.auth.jwks_manager)
        .unwrap();
    let auth_token = format!("Bearer {token}");
    let agent = resources
        .common
        .repos
        .agents
        .create_system_agent(
            user_id,
            tenant_id,
            &CreateSystemAgentRequest {
                title: "Agent Marathon".to_owned(),
                description: None,
                system_prompt: "Tu es un coach marathon.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                visibility: AgentVisibility::Global,
            },
        )
        .await
        .unwrap();
    let untitled = resources.mcp.messaging_strings_registry.render(
        KEY_NEW_CONVERSATION_TITLE,
        DEFAULT_LOCALE,
        &[],
    );
    assert!(
        !untitled.trim().is_empty(),
        "the catalogue names an untitled thread"
    );
    let router = ChatRoutes::routes(resources);

    let with_agent = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({ "agent_id": agent.id.to_string() }))
        .send(router.clone())
        .await;
    assert_eq!(with_agent.status_code(), StatusCode::CREATED);
    let conv: ConversationResponse = with_agent.json();
    assert_eq!(
        conv.title, "Agent Marathon",
        "a thread opened with an agent is named after it"
    );

    let without_agent = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({}))
        .send(router.clone())
        .await;
    assert_eq!(without_agent.status_code(), StatusCode::CREATED);
    let conv: ConversationResponse = without_agent.json();
    assert_eq!(
        conv.title, untitled,
        "a thread with nothing to be named after takes the untitled name"
    );

    let typed = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({ "agent_id": agent.id.to_string(), "title": "Bloc hivernal" }))
        .send(router)
        .await;
    assert_eq!(typed.status_code(), StatusCode::CREATED);
    let conv: ConversationResponse = typed.json();
    assert_eq!(
        conv.title, "Bloc hivernal",
        "a typed title wins over the rule"
    );
}

/// An untitled thread reads in the athlete's language, and their first words
/// in it name it: a French athlete's "+" reads « Nouvelle discussion » until
/// they write, then what they wrote, as one plain line. Driven through the
/// real send route, so the turn's own stage does the naming.
#[tokio::test(flavor = "multi_thread")]
async fn test_untitled_thread_is_named_by_the_athletes_first_words() {
    let resources = create_test_server_resources_with_llm(Arc::new(
        TestLlmProvider::with_response("Réduis le volume, garde l'intensité.".to_owned()),
    ))
    .await
    .unwrap();
    let base_url = spawn_chat_server(&resources).await;
    let (user, token) = create_test_tenant(&resources, "first-words@example.com")
        .await
        .unwrap();
    resources
        .common
        .repos
        .users
        .update_locale(user.id, "fr")
        .await
        .unwrap();
    let untitled =
        resources
            .mcp
            .messaging_strings_registry
            .render(KEY_NEW_CONVERSATION_TITLE, "fr", &[]);
    let english =
        resources
            .mcp
            .messaging_strings_registry
            .render(KEY_NEW_CONVERSATION_TITLE, "en", &[]);
    assert_ne!(
        untitled, english,
        "test setup bug: the catalogue names an untitled thread alike in French and English, \
         so this test cannot tell them apart"
    );
    let client = Client::builder().no_gzip().build().unwrap();
    let bearer = format!("Bearer {token}");

    let created: Value = client
        .post(format!("{base_url}/api/chat/conversations"))
        .header(AUTHORIZATION, &bearer)
        .header(CONTENT_TYPE, "application/json")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        created["title"], untitled,
        "bug: an untitled thread is not named in the athlete's language: {created}"
    );
    let conversation = created["id"].as_str().unwrap();

    let sent = client
        .post(format!(
            "{base_url}/api/chat/conversations/{conversation}/messages"
        ))
        .header(AUTHORIZATION, &bearer)
        .header(CONTENT_TYPE, "application/json")
        .json(&json!({ "content": "Comment **affûter**\navant l'UTMB ?" }))
        .send()
        .await
        .unwrap();
    assert!(
        sent.status().is_success(),
        "bug: the turn answered {}",
        sent.status()
    );

    let read: Value = client
        .get(format!("{base_url}/api/chat/conversations/{conversation}"))
        .header(AUTHORIZATION, &bearer)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        read["title"], "Comment affûter avant l'UTMB ?",
        "bug: the athlete's first words did not name the untitled thread: {read}"
    );
}

#[tokio::test]
async fn test_list_conversations() {
    let (router, auth_token) = setup_test_environment().await;

    // Create a conversation first
    let create_response = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({
            "title": "Test Conversation",
            "model": "gemini-1.5-flash"
        }))
        .send(router.clone())
        .await;

    assert_eq!(create_response.status_code(), StatusCode::CREATED);

    // List conversations
    let list_response = AxumTestRequest::get("/api/chat/conversations")
        .header("authorization", &auth_token)
        .send(router)
        .await;

    assert_eq!(list_response.status_code(), StatusCode::OK);

    let list: ConversationListResponse = list_response.json();
    assert_eq!(list.total, 1);
    assert_eq!(list.conversations.len(), 1);
    let row = &list.conversations[0];
    assert_eq!(row.title, "Test Conversation");
    // A fresh thread: no turns, nothing unread, nothing to preview, no kind facts.
    assert_eq!(row.message_count, 0);
    assert_eq!(row.unread_count, 0);
    assert!(row.last_message.is_none());
    assert!(row.agent_handle.is_none() && row.agent_title.is_none());
    assert!(row.group_id.is_none() && row.group_name.is_none());
    assert_eq!(row.channel_type.as_deref(), Some("web"));
}

#[tokio::test]
async fn test_list_conversations_clamps_page_bounds_and_reports_the_real_total() {
    let (router, auth_token) = setup_test_environment().await;

    for i in 1..=3 {
        let created = AxumTestRequest::post("/api/chat/conversations")
            .header("authorization", &auth_token)
            .json(&json!({ "title": format!("Conv {i}"), "model": "gemini-1.5-flash" }))
            .send(router.clone())
            .await;
        assert_eq!(created.status_code(), StatusCode::CREATED);
    }

    // `total` is the caller's count, whatever the page size.
    let page: ConversationListResponse = AxumTestRequest::get("/api/chat/conversations?limit=2")
        .header("authorization", &auth_token)
        .send(router.clone())
        .await
        .json();
    assert_eq!(page.conversations.len(), 2);
    assert_eq!(page.total, 3);

    // A zero or negative limit is the smallest page, not an empty one; an
    // oversized limit is capped rather than refused.
    let page: ConversationListResponse = AxumTestRequest::get("/api/chat/conversations?limit=0")
        .header("authorization", &auth_token)
        .send(router.clone())
        .await
        .json();
    assert_eq!(page.conversations.len(), 1);
    assert_eq!(page.total, 3);
    let page: ConversationListResponse =
        AxumTestRequest::get("/api/chat/conversations?limit=100000&offset=-7")
            .header("authorization", &auth_token)
            .send(router.clone())
            .await
            .json();
    assert_eq!(
        page.conversations.len(),
        3,
        "a negative offset reads as the first page"
    );
    assert_eq!(page.total, 3);

    // The last page is short, and still reports the whole.
    let page: ConversationListResponse =
        AxumTestRequest::get("/api/chat/conversations?limit=2&offset=2")
            .header("authorization", &auth_token)
            .send(router)
            .await
            .json();
    assert_eq!(page.conversations.len(), 1);
    assert_eq!(page.total, 3);
}

#[tokio::test]
async fn test_get_conversation() {
    let (router, auth_token) = setup_test_environment().await;

    // Create a conversation first
    let create_response = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({
            "title": "Get Test Conv",
            "model": "gemini-1.5-flash"
        }))
        .send(router.clone())
        .await;

    let created: ConversationResponse = create_response.json();

    // Get the conversation
    let get_response = AxumTestRequest::get(&format!("/api/chat/conversations/{}", created.id))
        .header("authorization", &auth_token)
        .send(router)
        .await;

    assert_eq!(get_response.status_code(), StatusCode::OK);

    let conv: ConversationResponse = get_response.json();
    assert_eq!(conv.id, created.id);
    assert_eq!(conv.title, "Get Test Conv");
}

#[tokio::test]
async fn test_update_conversation_title() {
    let (router, auth_token) = setup_test_environment().await;

    // Create a conversation first
    let create_response = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({
            "title": "Original Title",
            "model": "gemini-1.5-flash"
        }))
        .send(router.clone())
        .await;

    let created: ConversationResponse = create_response.json();

    // Update the title
    let update_response = AxumTestRequest::put(&format!("/api/chat/conversations/{}", created.id))
        .header("authorization", &auth_token)
        .json(&json!({
            "title": "Updated Title"
        }))
        .send(router.clone())
        .await;

    assert_eq!(update_response.status_code(), StatusCode::OK);

    // Verify the update
    let get_response = AxumTestRequest::get(&format!("/api/chat/conversations/{}", created.id))
        .header("authorization", &auth_token)
        .send(router)
        .await;

    let conv: ConversationResponse = get_response.json();
    assert_eq!(conv.title, "Updated Title");
}

#[tokio::test]
async fn test_delete_conversation() {
    let (router, auth_token) = setup_test_environment().await;

    // Create a conversation first
    let create_response = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({
            "title": "To Delete",
            "model": "gemini-1.5-flash"
        }))
        .send(router.clone())
        .await;

    let created: ConversationResponse = create_response.json();

    // Delete the conversation
    let delete_response =
        AxumTestRequest::delete(&format!("/api/chat/conversations/{}", created.id))
            .header("authorization", &auth_token)
            .send(router.clone())
            .await;

    assert_eq!(delete_response.status_code(), StatusCode::NO_CONTENT);

    // Verify deletion - should return 404
    let get_response = AxumTestRequest::get(&format!("/api/chat/conversations/{}", created.id))
        .header("authorization", &auth_token)
        .send(router)
        .await;

    assert_eq!(get_response.status_code(), StatusCode::NOT_FOUND);
}

// ============================================================================
// Authentication Tests
// ============================================================================

#[tokio::test]
async fn test_create_conversation_unauthorized() {
    let (router, _) = setup_test_environment().await;

    let response = AxumTestRequest::post("/api/chat/conversations")
        .json(&json!({
            "title": "Test Conversation"
        }))
        .send(router)
        .await;

    // Should fail with 401 Unauthorized
    assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_create_conversation_invalid_token() {
    let (router, _) = setup_test_environment().await;

    let response = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", "Bearer invalid_token")
        .json(&json!({
            "title": "Test Conversation"
        }))
        .send(router)
        .await;

    // Should fail with 401 Unauthorized
    assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);
}

// ============================================================================
// Conversation cap
// ============================================================================

/// The "+" button is refused at the registered cap with the numbers the
/// toast prints — `details.limit` is what the client interpolates, and
/// `details.current` is the owned-thread count the sidebar lets the athlete
/// delete from.
#[tokio::test]
async fn test_create_conversation_refuses_the_thread_past_the_default_cap() {
    let (router, auth_token) = setup_test_environment().await;
    let cap = usize::try_from(DEFAULT_MAX_ACTIVE_CONVERSATIONS).unwrap();

    for i in 1..=cap {
        let response = AxumTestRequest::post("/api/chat/conversations")
            .header("authorization", &auth_token)
            .json(&json!({ "title": format!("Conv {i}"), "model": "gemini-1.5-flash" }))
            .send(router.clone())
            .await;
        assert_eq!(
            response.status_code(),
            StatusCode::CREATED,
            "thread {i} of {cap} is within the cap"
        );
    }

    let refused = AxumTestRequest::post("/api/chat/conversations")
        .header("authorization", &auth_token)
        .json(&json!({ "title": "One too many", "model": "gemini-1.5-flash" }))
        .send(router.clone())
        .await;
    assert_eq!(refused.status_code(), StatusCode::TOO_MANY_REQUESTS);
    let body: Value = refused.json();
    assert_eq!(body["code"], "QuotaExceeded", "{body}");
    assert_eq!(
        body["details"]["limit_type"], "max_active_conversations",
        "{body}"
    );
    assert_eq!(
        body["details"]["limit"], DEFAULT_MAX_ACTIVE_CONVERSATIONS,
        "{body}"
    );
    assert_eq!(
        body["details"]["current"], DEFAULT_MAX_ACTIVE_CONVERSATIONS,
        "{body}"
    );

    // One row wider than the cap, so a refused thread that was created anyway
    // shows up as an extra row instead of falling off the page.
    let page = format!("/api/chat/conversations?limit={}", cap + 1);
    let listed: ConversationListResponse = AxumTestRequest::get(&page)
        .header("authorization", &auth_token)
        .send(router)
        .await
        .json();
    assert_eq!(
        listed.conversations.len(),
        cap,
        "the refused thread must not exist, and every counted thread is in the sidebar"
    );
}

// ============================================================================
// Pagination Tests
// ============================================================================

#[tokio::test]
async fn test_list_conversations_pagination() {
    let (router, auth_token) = setup_test_environment().await;

    // Create 2 conversations (within the default max_active_conversations=10 quota)
    for i in 1..=2 {
        AxumTestRequest::post("/api/chat/conversations")
            .header("authorization", &auth_token)
            .json(&json!({
                "title": format!("Conv {}", i),
                "model": "gemini-1.5-flash"
            }))
            .send(router.clone())
            .await;
    }

    // Get first page (limit=1)
    let page1_response = AxumTestRequest::get("/api/chat/conversations?limit=1&offset=0")
        .header("authorization", &auth_token)
        .send(router.clone())
        .await;

    let page1: ConversationListResponse = page1_response.json();
    assert_eq!(page1.conversations.len(), 1);

    // Get second page
    let page2_response = AxumTestRequest::get("/api/chat/conversations?limit=1&offset=1")
        .header("authorization", &auth_token)
        .send(router)
        .await;

    let page2: ConversationListResponse = page2_response.json();
    assert_eq!(page2.conversations.len(), 1);

    // Verify different conversations on each page
    assert_ne!(
        page1.conversations[0].id, page2.conversations[0].id,
        "Pagination should return different conversations"
    );
}

// ============================================================================
// Not Found Tests
// ============================================================================

#[tokio::test]
async fn test_get_nonexistent_conversation() {
    let (router, auth_token) = setup_test_environment().await;

    let response = AxumTestRequest::get("/api/chat/conversations/nonexistent-id")
        .header("authorization", &auth_token)
        .send(router)
        .await;

    assert_eq!(response.status_code(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_update_nonexistent_conversation() {
    let (router, auth_token) = setup_test_environment().await;

    let response = AxumTestRequest::put("/api/chat/conversations/nonexistent-id")
        .header("authorization", &auth_token)
        .json(&json!({
            "title": "New Title"
        }))
        .send(router)
        .await;

    assert_eq!(response.status_code(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_delete_nonexistent_conversation() {
    let (router, auth_token) = setup_test_environment().await;

    let response = AxumTestRequest::delete("/api/chat/conversations/nonexistent-id")
        .header("authorization", &auth_token)
        .send(router)
        .await;

    assert_eq!(response.status_code(), StatusCode::NOT_FOUND);
}
