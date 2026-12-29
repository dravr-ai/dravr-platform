// ABOUTME: Signing in on a chat's link page starts a link of the reader's own and never links the chat the page came from
// ABOUTME: Red if the sign-in links that chat, the started link is another account's, or a bot that is gone spends the code (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::Router;
use pierre_core::models::TenantId;
use pierre_database::backends::MessagingRepository;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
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
const CHAT_ID: &str = "fb-asked-77";

/// A link code a Messenger chat was sent, and an athlete its bot serves.
struct Sent {
    resources: Arc<ServerContext>,
    tenant_id: TenantId,
    user_id: Uuid,
    code: String,
}

/// [`Sent`], from a bot that is still there.
async fn sent() -> Sent {
    let sent = sent_by_a_bot_since_removed().await;
    link_page::messenger_bot(sent.db(), sent.tenant_id).await;
    sent
}

async fn sent_by_a_bot_since_removed() -> Sent {
    let resources = create_test_server_resources().await.unwrap();
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;
    let code = create_channel_initiated_link_state(
        resources.common.repos.messaging.as_ref(),
        tenant_id,
        "messenger",
        CHAT_ID,
        Some("Alice <b>"),
        false,
    )
    .await;
    let user_id = create_test_user_with_password(&resources, EMAIL, PASSWORD).await;
    add_user_to_tenant(&resources, user_id, tenant_id).await;
    link_page::word_the_page(&resources);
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

    fn db(&self) -> &dyn MessagingRepository {
        self.resources.common.repos.messaging.as_ref()
    }

    /// The chat the page's link was sent to is linked to nobody.
    async fn assert_senders_chat_unlinked(&self) {
        assert!(
            self.db()
                .get_channel_link(self.tenant_id, "messenger", CHAT_ID)
                .await
                .unwrap()
                .is_none(),
            "bug: signing in links the chat the page's link was sent to"
        );
    }

    async fn code_is_live(&self) -> bool {
        self.db()
            .get_link_state(&self.code)
            .await
            .unwrap()
            .is_some()
    }
}

#[tokio::test]
async fn signing_in_starts_a_link_of_the_readers_own() {
    let sent = sent().await;

    let page = sent.sign_in().await;

    link_page::assert_starts_own_link(sent.db(), &page, sent.tenant_id, "messenger", sent.user_id)
        .await;
    assert!(
        page.contains(&format!("Fixture: signed in as {EMAIL}, open Messenger")),
        "bug: the page does not say which account and which app, got: {page}"
    );
    assert!(
        page.contains(&format!("https://m.me/{}?ref=", link_page::MESSENGER_PAGE)),
        "bug: the page opens another bot than the one that sent it, got: {page}"
    );
    sent.assert_senders_chat_unlinked().await;
}

#[tokio::test]
async fn a_pages_code_starts_one_link() {
    let sent = sent().await;
    sent.sign_in().await;

    assert!(
        !sent.code_is_live().await,
        "bug: the page's code is still live after a sign-in on it"
    );
    let again = sent.sign_in().await;
    assert!(
        link_page::own_link_code(&again).is_none(),
        "bug: one code starts two links, got: {again}"
    );
    assert!(again.contains("expired"), "got: {again}");
}

#[tokio::test]
async fn a_bot_that_is_gone_starts_nothing_and_leaves_the_code() {
    let sent = sent_by_a_bot_since_removed().await;

    let page = sent.sign_in().await;

    assert!(
        link_page::own_link_code(&page).is_none(),
        "bug: a bot that is gone is linked to, got: {page}"
    );
    assert!(
        sent.code_is_live().await,
        "bug: a sign-in that starts nothing spends the code"
    );
    sent.assert_senders_chat_unlinked().await;
}
