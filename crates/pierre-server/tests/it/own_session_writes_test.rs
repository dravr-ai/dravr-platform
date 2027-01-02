// ABOUTME: What outlives the credential that made it takes the account's own signed-in session, not an API key
// ABOUTME: Each route refuses the account's key with a 403 and nothing written, and serves the same request on its session

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! An API key ends when its owner revokes it. A linked chat, another
//! credential or a wider grant made with it would not end with it, so those
//! routes take the account's own signed-in session
//! (`AuthResult::require_own_session`).
//!
//! Every test sends one request twice on the same account: over its API key
//! it is refused and nothing is stored; on its session it is served. The
//! refusal is a `403`, since a `401` signs the caller's app out.

use std::sync::Arc;

use axum::http::StatusCode;
use dravr_tronc::dates::Timestamp;
use pierre_auth::auth::OWN_SESSION_REQUIRED;
use pierre_core::models::groups::CreateGroupRequest;
use pierre_core::models::{TenantId, User};
use pierre_groups::strategies::tier::ProfessionalTierStrategy;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::api_keys::ApiKeyRoutes;
use pierre_mcp_server::routes::user_mcp_tokens::UserMcpTokenRoutes;
use pierre_routes_a2a::{A2ARoutes, A2ARoutesState};
use pierre_routes_admin::llm_settings::LlmSettingsRoutes;
use pierre_routes_groups::GroupRoutes;
use pierre_routes_identity::UserOAuthAppRoutes;
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::{json, Value};

use crate::common::{create_test_server_resources, create_test_tenant, issue_test_api_key};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::coach_roster_fixtures::{coach, group_agent, join_at, person};

/// An account with a tenant, its signed-in session and an API key of its own.
struct Account {
    resources: Arc<ServerContext>,
    user: User,
    tenant: TenantId,
    session: String,
    key: String,
}

async fn account(label: &str) -> Account {
    let resources = create_test_server_resources().await.unwrap();
    let (user, token) = create_test_tenant(&resources, &format!("{label}@example.com"))
        .await
        .unwrap();
    let tenant = resources
        .common
        .repos
        .tenants
        .list_for_user(user.id)
        .await
        .unwrap()
        .first()
        .expect("test setup bug: the account has no tenant")
        .id;
    let key = issue_test_api_key(&resources.agent.database, user.id, label)
        .await
        .unwrap();
    Account {
        resources,
        user,
        tenant,
        session: format!("Bearer {token}"),
        key,
    }
}

/// Assert `response` is the refusal an API key gets where the account's own
/// session is needed to `what`.
fn assert_needs_session(response: &AxumTestResponse, what: &str) {
    let body = response.body_text();
    assert_eq!(
        response.status_code(),
        StatusCode::FORBIDDEN,
        "bug: an API key could {what}: {body}"
    );
    assert!(
        body.contains(OWN_SESSION_REQUIRED),
        "bug: the refusal does not say whose session can {what}: {body}"
    );
}

/// Assert the account's own session was served with `status`.
fn assert_served(response: &AxumTestResponse, status: StatusCode) {
    assert_eq!(
        response.status_code(),
        status,
        "bug: the account's own session was not served: {}",
        response.body_text()
    );
}

#[cfg(feature = "client-messaging")]
#[tokio::test]
async fn a_chat_app_is_linked_from_the_accounts_own_session() {
    use pierre_database::backends::{MessagingRepository, UpsertChannelConfigParams};
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use uuid::Uuid;

    let a = account("own-session-link").await;
    // Messenger: a deep-link channel whose destination is the configured
    // page, so starting a link reaches no channel API.
    let db: &dyn MessagingRepository = &*a.resources.common.repos.messaging;
    db.upsert_channel_config(&UpsertChannelConfigParams {
        id: &Uuid::new_v4().to_string(),
        tenant_id: a.tenant,
        channel_type: "messenger",
        api_key: Some("page-token"),
        api_secret: None,
        webhook_secret: None,
        verify_token: None,
        account_id: Some("page-1"),
        phone_number: None,
        bot_token: None,
        is_active: true,
    })
    .await
    .unwrap();
    let start = |credential: &str| {
        AxumTestRequest::post("/api/messaging/link/init/messenger")
            .header("authorization", credential)
            .send(MessagingRoutes::routes(Arc::clone(&a.resources)))
    };

    let refused = start(&a.key).await;
    assert_needs_session(&refused, "link a chat app");

    let served = start(&a.session).await;
    assert_served(&served, StatusCode::OK);
    let body: Value = served.json();
    assert!(
        body["code"].is_string(),
        "bug: the account's own link carries no code: {body}"
    );
}

#[tokio::test]
async fn an_api_key_is_created_from_the_accounts_own_session() {
    let a = account("own-session-key").await;
    let create = |credential: &str| {
        AxumTestRequest::post("/api/keys")
            .header("authorization", credential)
            .json(&json!({ "name": "second", "description": "another key" }))
            .send(ApiKeyRoutes::routes(Arc::clone(&a.resources)))
    };
    let held = || async {
        a.resources
            .common
            .repos
            .api_keys
            .get_for_user(a.user.id)
            .await
            .unwrap()
            .len()
    };

    let refused = create(&a.key).await;
    assert_needs_session(&refused, "create an API key");
    assert_eq!(held().await, 1, "bug: the refused request stored a key");

    let served = create(&a.session).await;
    assert_served(&served, StatusCode::CREATED);
    assert_eq!(held().await, 2, "bug: the account's own key was not stored");

    let listed = AxumTestRequest::get("/api/keys")
        .header("authorization", &a.key)
        .send(ApiKeyRoutes::routes(Arc::clone(&a.resources)))
        .await;
    assert_eq!(
        listed.status_code(),
        StatusCode::OK,
        "bug: an API key no longer lists the account's keys: {}",
        listed.body_text()
    );
}

#[tokio::test]
async fn a_personal_mcp_token_is_created_from_the_accounts_own_session() {
    let a = account("own-session-mcp-token").await;
    let create = |credential: &str| {
        AxumTestRequest::post("/api/user/mcp-tokens")
            .header("authorization", credential)
            .json(&json!({ "name": "Claude Desktop" }))
            .send(UserMcpTokenRoutes::routes(Arc::clone(&a.resources)))
    };
    let held = || async {
        a.resources
            .common
            .repos
            .user_mcp_tokens
            .list_tokens(a.user.id)
            .await
            .unwrap()
            .len()
    };

    let refused = create(&a.key).await;
    assert_needs_session(&refused, "create a personal MCP token");
    assert_eq!(held().await, 0, "bug: the refused request stored a token");

    let served = create(&a.session).await;
    assert_served(&served, StatusCode::CREATED);
    assert_eq!(
        held().await,
        1,
        "bug: the account's own token was not stored"
    );
}

#[tokio::test]
async fn an_a2a_client_is_registered_from_the_accounts_own_session() {
    let a = account("own-session-a2a").await;
    let register = |credential: &str| {
        let tool_runtime: Arc<dyn ToolRuntime> = a.resources.clone();
        let routes = A2ARoutes::routes(A2ARoutesState {
            ctx: Arc::clone(&a.resources),
            client_manager: a.resources.a2a.a2a_client_manager.clone(),
            auth_middleware: a.resources.auth.auth_middleware.clone(),
            tool_runtime,
            coaching: None,
        });
        AxumTestRequest::post("/a2a/clients")
            .header("authorization", credential)
            .json(&json!({
                "name": "partner",
                "description": "a partner's agent",
                "capabilities": ["fitness-data-analysis"],
                "contact_email": "partner@example.com",
            }))
            .send(routes)
    };
    let held = || async {
        a.resources
            .common
            .repos
            .a2a
            .list_clients(&a.user.id)
            .await
            .unwrap()
            .len()
    };

    let refused = register(&a.key).await;
    assert_needs_session(&refused, "register an A2A client");
    assert_eq!(held().await, 0, "bug: the refused request stored a client");

    let served = register(&a.session).await;
    assert_served(&served, StatusCode::CREATED);
    assert_eq!(
        held().await,
        1,
        "bug: the account's own client was not stored"
    );
}

#[tokio::test]
async fn a_provider_app_is_registered_from_the_accounts_own_session() {
    let a = account("own-session-oauth-app").await;
    let register = |credential: &str| {
        AxumTestRequest::post("/api/users/oauth-apps")
            .header("authorization", credential)
            .json(&json!({
                "provider": "strava",
                "client_id": "own-app",
                "client_secret": "own-secret",
            }))
            .send(
                UserOAuthAppRoutes::routes::<ServerContext>().with_state(Arc::clone(&a.resources)),
            )
    };
    let held = || async {
        a.resources
            .common
            .repos
            .oauth_tokens
            .list_user_oauth_apps(a.user.id)
            .await
            .unwrap()
            .len()
    };

    let refused = register(&a.key).await;
    assert_needs_session(&refused, "register a provider app");
    assert_eq!(held().await, 0, "bug: the refused request stored an app");

    let served = register(&a.session).await;
    assert_served(&served, StatusCode::CREATED);
    assert_eq!(held().await, 1, "bug: the account's own app was not stored");
}

#[tokio::test]
async fn a_model_provider_key_is_stored_from_the_accounts_own_session() {
    let a = account("own-session-llm").await;
    let save = |credential: &str| {
        AxumTestRequest::put("/api/user/llm-settings")
            .header("authorization", credential)
            .json(&json!({ "provider": "groq", "api_key": "gsk-own", "scope": "user" }))
            .send(LlmSettingsRoutes::routes(Arc::clone(&a.resources)))
    };

    let refused = save(&a.key).await;
    assert_needs_session(&refused, "store a model provider's key");

    let served = save(&a.session).await;
    assert_served(&served, StatusCode::OK);
    let saved: Value = served.json();
    assert_eq!(
        saved["success"], true,
        "bug: the account's own key was not stored: {saved}"
    );
}

#[cfg(feature = "client-messaging")]
#[tokio::test]
async fn a_bots_credentials_are_stored_from_the_owners_own_session() {
    use pierre_mcp_server::routes::messaging::MessagingRoutes;

    let a = account("own-session-bot").await;
    let configure = |credential: &str| {
        AxumTestRequest::put("/api/messaging/channels/telegram")
            .header("authorization", credential)
            .json(&json!({
                "enabled": true,
                "credentials": { "bot_token": "12345:ABC-DEF", "webhook_secret": "tg_secret" }
            }))
            .send(MessagingRoutes::routes(Arc::clone(&a.resources)))
    };

    let refused = configure(&a.key).await;
    assert_needs_session(&refused, "store a messaging bot's credentials");

    let served = configure(&a.session).await;
    assert_served(&served, StatusCode::OK);
}

/// Taking a held invite joins the group and shares with its coach. The app
/// asks on every load, so an account holding none is answered on its session.
#[tokio::test]
async fn a_held_invite_is_taken_from_the_accounts_own_session() {
    use pierre_mcp_server::routes::chat::ChatRoutes;

    let a = account("own-session-held-invite").await;
    let join = |credential: &str| {
        AxumTestRequest::post("/api/chat/groups/join")
            .header("authorization", credential)
            .send(ChatRoutes::routes(Arc::clone(&a.resources)))
    };

    let refused = join(&a.key).await;
    assert_needs_session(&refused, "take a held group invite");

    let served = join(&a.session).await;
    assert_served(&served, StatusCode::OK);
}

/// What widens who manages a group or reads its members: each is refused to
/// the owner's API key and served on their session, and the key still takes
/// each one back.
#[tokio::test]
async fn a_group_is_opened_wider_from_its_owners_own_session() {
    let resources = create_test_server_resources().await.unwrap();
    let owner = coach(&resources, "own-session-owner@example.com", "Casey").await;
    let member = person(&resources, "own-session-member@example.com", "Ben").await;
    let key = issue_test_api_key(&resources.agent.database, owner.id, "owner")
        .await
        .unwrap();
    let request = CreateGroupRequest {
        name: "Crew".to_owned(),
        description: None,
        agent_id: group_agent(&resources, &owner).await,
        max_members: None,
        coach_user_id: None,
    };
    let group = resources
        .group_service()
        .create_group(&request, owner.id, owner.tenant, &ProfessionalTierStrategy)
        .await
        .unwrap()
        .id;
    join_at(
        &resources,
        group,
        member.id,
        owner.tenant,
        false,
        Timestamp::now(),
    )
    .await;
    let send = |request: AxumTestRequest, credential: &str| {
        request
            .header("authorization", credential)
            .send(GroupRoutes::routes(Arc::clone(&resources)))
    };
    let base = format!("/api/groups/{group}");
    let settings = |on: bool| AxumTestRequest::put(&base).json(&json!({ "peer_data_sharing": on }));
    let role = |role: &str| {
        AxumTestRequest::put(&format!("{base}/members/{}/role", member.id))
            .json(&json!({ "role": role }))
    };
    let consent = |consent: bool| {
        AxumTestRequest::put(&format!("{base}/members/me/consent"))
            .json(&json!({ "consent": consent }))
    };
    let invite = || AxumTestRequest::post(&format!("{base}/invites")).json(&json!({}));
    let claim = || AxumTestRequest::put(&format!("{base}/coach"));

    let refused = [
        ("turn a group's sharing on", settings(true)),
        ("promote a member", role("admin")),
        ("grant peer sharing", consent(true)),
        ("mint a group invite", invite()),
        ("become a group's coach", claim()),
    ];
    for (what, request) in refused {
        assert_needs_session(&send(request, &key).await, what);
    }
    assert!(
        resources
            .group_service()
            .list_invites(&group.to_string())
            .await
            .unwrap()
            .is_empty(),
        "bug: a refused request minted an invite"
    );

    assert_served(&send(settings(true), &owner.auth).await, StatusCode::OK);
    assert_served(&send(role("admin"), &owner.auth).await, StatusCode::OK);
    assert_served(&send(consent(true), &owner.auth).await, StatusCode::OK);
    assert_served(&send(invite(), &owner.auth).await, StatusCode::CREATED);
    assert_served(&send(claim(), &owner.auth).await, StatusCode::OK);

    let narrowed = [
        ("turning a group's sharing off", settings(false)),
        ("a demotion", role("member")),
        ("withdrawing peer sharing", consent(false)),
        (
            "detaching the coach",
            AxumTestRequest::delete(&format!("{base}/coach")),
        ),
    ];
    for (what, request) in narrowed {
        let response = send(request, &key).await;
        assert!(
            response.status_code().is_success(),
            "bug: {what} is refused to the owner's API key: {}",
            response.body_text()
        );
    }
}
