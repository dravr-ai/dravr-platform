// ABOUTME: A slash command whose effect outlives the credential that typed it runs on Dravr's own surfaces only
// ABOUTME: Refused over an API key with nothing changed, typed or tapped, and served on the athlete's own session

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! An API key talks to the agent and runs the commands that read. Deleting
//! the account, joining a group and turning a consent on stay after the key
//! is revoked, so `CommandHandler::outlives_support_session` answers for them
//! and the chat refuses them over the key. Each test types the command over
//! the key first, on a thread the key opened, then on the athlete's own
//! session. The linked chat's own `/deleteaccount` is pinned by
//! `messaging_delete_account_test`.

use std::sync::Arc;

use axum::http::StatusCode;
use axum::Router;
use pierre_core::models::agents::CreateAgentRequest;
use pierre_core::models::groups::{CreateGroupRequest, GroupInviteKind};
use pierre_core::models::{TenantId, COMMAND_FINISH_REASON};
use pierre_groups::strategies::tier::ProfessionalTierStrategy;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::{ChatRoutes, ConversationResponse, TurnResponse};
use pierre_tool_runtime::first_party_tools::EXTERNAL_TRANSPORT_REASON;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::{
    create_api_key_thread, create_test_server_resources, create_test_user_with_plan,
    generate_test_token, issue_test_api_key,
};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};

/// An athlete with a signed-in session and an API key, on the chat routes.
struct Athlete {
    resources: Arc<ServerContext>,
    router: Router,
    id: Uuid,
    tenant: TenantId,
    session: String,
    key: String,
}

async fn athlete(resources: &Arc<ServerContext>, email: &str) -> Athlete {
    let database = &resources.agent.database;
    let (id, user, tenant) = create_test_user_with_plan(database, email, "professional")
        .await
        .unwrap();
    Athlete {
        router: ChatRoutes::routes(Arc::clone(resources)),
        id,
        tenant,
        session: format!("Bearer {}", generate_test_token(resources, &user).await),
        key: issue_test_api_key(database, id, "script").await.unwrap(),
        resources: Arc::clone(resources),
    }
}

impl Athlete {
    /// A thread opened over `credential` as the create route opens one.
    async fn open(&self, credential: &str, body: &Value) -> String {
        let response = AxumTestRequest::post("/api/chat/conversations")
            .header("authorization", credential)
            .json(body)
            .send(self.router.clone())
            .await;
        assert_eq!(
            response.status_code(),
            StatusCode::CREATED,
            "test setup bug: the thread was not opened: {}",
            response.body_text()
        );
        response.json::<ConversationResponse>().id
    }

    async fn key_thread(&self) -> String {
        create_api_key_thread(&self.resources, self.id, self.tenant, "Script")
            .await
            .unwrap()
    }

    async fn say(&self, credential: &str, thread: &str, text: &str) -> AxumTestResponse {
        AxumTestRequest::post(&format!("/api/chat/conversations/{thread}/messages"))
            .header("authorization", credential)
            .json(&json!({ "content": text }))
            .send(self.router.clone())
            .await
    }

    async fn messages_in(&self, thread: &str) -> usize {
        self.resources
            .common
            .repos
            .chat
            .get_messages(thread, &self.id.to_string(), self.tenant)
            .await
            .unwrap()
            .len()
    }

    /// Whether the account exists, and its analytics consent when it does.
    async fn analytics_consent(&self) -> Option<bool> {
        self.resources
            .common
            .repos
            .users
            .get_global(self.id)
            .await
            .unwrap()
            .map(|user| user.analytics_consent)
    }
}

fn assert_refused(response: &AxumTestResponse, text: &str) {
    let body = response.body_text();
    assert_eq!(
        response.status_code(),
        StatusCode::FORBIDDEN,
        "bug: `{text}` ran over an API key: {body}"
    );
    assert!(
        body.contains(EXTERNAL_TRANSPORT_REASON),
        "bug: the refusal of `{text}` does not carry its reason: {body}"
    );
}

fn assert_ran(response: AxumTestResponse, text: &str) {
    assert_eq!(
        response.status_code(),
        StatusCode::OK,
        "bug: `{text}` was refused: {}",
        response.body_text()
    );
    let turn: TurnResponse = response.json();
    assert_eq!(
        turn.assistant.finish_reason.as_deref(),
        Some(COMMAND_FINISH_REASON),
        "bug: `{text}` was not answered as a command"
    );
}

#[tokio::test]
async fn an_account_is_deleted_from_its_own_session_only() {
    let resources = create_test_server_resources().await.unwrap();
    let email = "outside-delete@example.com";
    let a = athlete(&resources, email).await;
    let thread = a.key_thread().await;
    let delete = format!("/deleteaccount {email}");

    let refused = a.say(&a.key, &thread, &delete).await;
    assert_refused(&refused, &delete);
    assert_eq!(
        a.messages_in(&thread).await,
        0,
        "bug: the refused command was written to the thread"
    );
    let warning = a.say(&a.key, &thread, "/deleteaccount").await;
    assert_refused(&warning, "/deleteaccount");
    assert!(
        !warning.body_text().contains(email),
        "bug: the refused warning still named the account's email"
    );
    assert!(
        a.analytics_consent().await.is_some(),
        "bug: an API key deleted the account"
    );

    let own = a.open(&a.session, &json!({ "title": "Mine" })).await;
    assert_ran(
        a.say(&a.session, &own, "/deleteaccount").await,
        "/deleteaccount",
    );
    assert_ran(a.say(&a.session, &own, &delete).await, &delete);
    assert!(
        a.analytics_consent().await.is_none(),
        "bug: the athlete's own session no longer deletes the account"
    );
}

#[tokio::test]
async fn a_group_is_joined_from_the_athletes_own_session_only() {
    let resources = create_test_server_resources().await.unwrap();
    let owner = athlete(&resources, "outside-join-owner@example.com").await;
    let (group_id, code) = group_with_invite(&owner).await;
    let member = athlete(&resources, "outside-join-member@example.com").await;
    let joined = || async {
        resources
            .common
            .repos
            .groups
            .get_member(&group_id.to_string(), member.id)
            .await
            .unwrap()
            .is_some()
    };
    let join = format!("/group join {code}");

    let thread = member.key_thread().await;
    assert_refused(&member.say(&member.key, &thread, &join).await, &join);
    assert!(!joined().await, "bug: an API key joined a group");

    let own = member
        .open(&member.session, &json!({ "title": "Mine" }))
        .await;
    assert_ran(member.say(&member.session, &own, &join).await, &join);
    assert!(
        joined().await,
        "bug: the athlete's own session no longer joins a group"
    );
}

#[tokio::test]
async fn a_consent_is_turned_on_from_the_athletes_own_session_only() {
    let resources = create_test_server_resources().await.unwrap();
    let a = athlete(&resources, "outside-privacy@example.com").await;
    let thread = a.key_thread().await;

    // A read, and a withdrawal, which narrows who receives the data.
    for text in ["/help", "/privacy off"] {
        assert_ran(a.say(&a.key, &thread, text).await, text);
    }
    let on = "/privacy on";
    assert_refused(&a.say(&a.key, &thread, on).await, on);
    assert_eq!(
        a.analytics_consent().await,
        Some(false),
        "bug: an API key gave the consent"
    );

    let own = a.open(&a.session, &json!({ "title": "Mine" })).await;
    assert_ran(a.say(&a.session, &own, on).await, on);
    assert_eq!(
        a.analytics_consent().await,
        Some(true),
        "bug: the athlete's own session no longer gives it"
    );
}

/// A tapped suggestion becomes the words it stands for inside the pipeline,
/// after the chat route read the postback: the dispatcher refuses it there.
#[tokio::test]
async fn a_tapped_command_is_refused_as_a_typed_one_is() {
    let resources = create_test_server_resources().await.unwrap();
    let a = athlete(&resources, "outside-tap@example.com").await;
    let agent = agent(&a, &json!(["/privacy on"])).await;
    let body = json!({ "title": "Tap", "agent_id": agent });
    // The first Example Input, tapped in the first slot.
    let tap = "ex:0:0";

    let thread = a.open(&a.key, &body).await;
    assert_refused(&a.say(&a.key, &thread, tap).await, tap);
    assert_eq!(
        a.analytics_consent().await,
        Some(false),
        "bug: a tap over an API key gave the consent"
    );

    let own = a.open(&a.session, &body).await;
    assert_ran(a.say(&a.session, &own, tap).await, tap);
    assert_eq!(
        a.analytics_consent().await,
        Some(true),
        "bug: the athlete's own tap no longer gives it"
    );
}

/// An agent of `owner`'s suggesting `sample_prompts`; returns its id.
async fn agent(owner: &Athlete, sample_prompts: &Value) -> String {
    let request: CreateAgentRequest = serde_json::from_value(json!({
        "title": "Group Coach",
        "description": null,
        "system_prompt": "You coach.",
        "sample_prompts": sample_prompts,
    }))
    .unwrap();
    owner
        .resources
        .common
        .repos
        .agents
        .create(owner.id, owner.tenant, &request)
        .await
        .unwrap()
        .id
        .to_string()
}

/// A group `owner` owns with one open member invite: its id and the code.
async fn group_with_invite(owner: &Athlete) -> (Uuid, String) {
    let request = CreateGroupRequest {
        name: "Crew".to_owned(),
        description: None,
        agent_id: agent(owner, &json!([])).await,
        max_members: None,
        coach_user_id: None,
    };
    let service = owner.resources.group_service();
    let group = service
        .create_group(&request, owner.id, owner.tenant, &ProfessionalTierStrategy)
        .await
        .unwrap();
    let invite = service
        .create_invite(
            group.id,
            owner.id,
            owner.tenant,
            None,
            None,
            GroupInviteKind::Member,
        )
        .await
        .unwrap();
    (group.id, invite.code)
}
