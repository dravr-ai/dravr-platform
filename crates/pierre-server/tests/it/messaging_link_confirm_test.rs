// ABOUTME: The chat link page links a chat account only once the athlete who signed in confirms it
// ABOUTME: Red if signing in alone writes the link, a confirmation links twice, or an unsigned one links at all (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::Router;
use pierre_core::models::TenantId;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use pierre_middleware::provider_link_token::mint_chat_link_confirm_token;
use serde_json::Value;
use uuid::Uuid;

use crate::common::create_test_server_resources;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::link_page;
use crate::messaging_link_auth_test::{
    add_user_to_tenant, create_channel_initiated_link_state, create_test_user_with_password,
    seed_tenant_with_owner,
};

const EMAIL: &str = "asked@example.com";
const PASSWORD: &str = "SecurePass123!";
const CHAT_ID: &str = "tg-asked-77";

/// A link code a Telegram chat was sent, and an athlete its bot serves.
struct Sent {
    resources: Arc<ServerContext>,
    tenant_id: TenantId,
    user_id: Uuid,
    code: String,
}

async fn sent() -> Sent {
    let resources = create_test_server_resources().await.unwrap();
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;
    let code = create_channel_initiated_link_state(
        resources.common.repos.messaging.as_ref(),
        tenant_id,
        "telegram",
        CHAT_ID,
        Some("Alice <b>"),
        false,
    )
    .await;
    let user_id = create_test_user_with_password(&resources, EMAIL, PASSWORD).await;
    add_user_to_tenant(&resources, user_id, tenant_id).await;
    Sent {
        resources,
        tenant_id,
        user_id,
        code,
    }
}

impl Sent {
    fn app(&self) -> Router {
        MessagingRoutes::routes(Arc::clone(&self.resources))
    }

    /// The page the athlete's sign-in answers with.
    async fn sign_in(&self) -> String {
        AxumTestRequest::post("/messaging/link/auth")
            .form(&[
                ("code", self.code.as_str()),
                ("email", EMAIL),
                ("password", PASSWORD),
                ("action", "login"),
            ])
            .send(self.app())
            .await
            .text()
    }

    async fn link(&self) -> Option<Value> {
        self.resources
            .common
            .repos
            .messaging
            .get_channel_link(self.tenant_id, "telegram", CHAT_ID)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn signing_in_names_both_accounts_and_links_nothing() {
    let sent = sent().await;

    let page = sent.sign_in().await;

    for named in [
        "Telegram",
        "Alice &lt;b&gt;",
        CHAT_ID,
        EMAIL,
        "read the data",
        "act as it",
    ] {
        assert!(
            page.contains(named),
            "bug: the page omits {named}, got: {page}"
        );
    }
    assert!(!page.contains("<h1>Account Linked!</h1>"), "got: {page}");
    assert!(
        sent.link().await.is_none(),
        "bug: signing in links the chat before the athlete confirms it"
    );
}

#[tokio::test]
async fn a_confirmation_links_the_account_that_signed_in_once() {
    let sent = sent().await;
    let page = sent.sign_in().await;

    let done = link_page::confirm(sent.app(), &page).await.text();
    assert!(done.contains("<h1>Account Linked!</h1>"), "got: {done}");
    let link = sent.link().await.expect("the confirmed link is made");
    assert_eq!(
        link["user_id"],
        sent.user_id.to_string(),
        "bug: the link names another account than the one that signed in"
    );

    let again = link_page::confirm(sent.app(), &page).await.text();
    assert!(
        again.contains("expired"),
        "bug: a confirmation links twice, got: {again}"
    );
}

#[tokio::test]
async fn a_confirmation_this_server_did_not_sign_links_nothing() {
    let sent = sent().await;
    let forged = mint_chat_link_confirm_token(sent.user_id, &sent.code, "another-secret").unwrap();

    for token in [forged.as_str(), sent.code.as_str(), ""] {
        let body = AxumTestRequest::post("/messaging/link/confirm")
            .form(&[("token", token)])
            .send(sent.app())
            .await
            .text();
        assert!(
            !body.contains("<h1>Account Linked!</h1>"),
            "bug: an unsigned confirmation linked, got: {body}"
        );
    }
    assert!(
        sent.link().await.is_none(),
        "bug: a refused confirmation made the link"
    );
    let state = sent
        .resources
        .common
        .repos
        .messaging
        .get_link_state(&sent.code)
        .await
        .unwrap();
    assert!(
        state.is_some(),
        "bug: a refused confirmation spends the code"
    );
}
