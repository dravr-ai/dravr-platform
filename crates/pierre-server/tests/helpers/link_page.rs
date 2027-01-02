// ABOUTME: Drives the sign-in page a bot's link opens, and reads the link of the reader's own it answers with
// ABOUTME: For the suites that sign in on it in-process; the chat's side of that link is messaging_pairing_confirm_test
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Each suite uses its own part of it.
#![allow(dead_code)]

use axum::Router;
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_LINK_CHAT_BODY, KEY_HOSTED_LINK_CHAT_OPEN, KEY_HOSTED_LINK_CHAT_SCAN,
    KEY_HOSTED_LINK_CHAT_TITLE,
};
use pierre_core::models::TenantId;
use pierre_database::backends::{MessagingRepository, UpsertChannelConfigParams};
use pierre_mcp_server::mcp::resources::ServerContext;
use serde::Serialize;
use uuid::Uuid;

use super::axum_test::AxumTestRequest;

/// Give the page after the sign-in words of this suite's own, so what it pins
/// is what the page names and never how the catalogue puts it.
pub(crate) fn word_the_page(resources: &ServerContext) {
    for (key, text) in [
        (KEY_HOSTED_LINK_CHAT_TITLE, "Fixture: open {0}"),
        (
            KEY_HOSTED_LINK_CHAT_BODY,
            "Fixture: signed in as {0}, open {1}",
        ),
        (KEY_HOSTED_LINK_CHAT_OPEN, "Fixture: go to {0}"),
        (KEY_HOSTED_LINK_CHAT_SCAN, "Fixture: scan with {0}"),
    ] {
        resources.mcp.messaging_strings_registry.update(
            key,
            "en",
            text.to_owned(),
            "fixture".to_owned(),
        );
    }
}

/// The Messenger page [`messenger_bot`] is.
pub(crate) const MESSENGER_PAGE: &str = "104857600000";

/// Give `tenant_id` a Messenger bot. Its link is built from the config alone,
/// so no provider is asked for the bot's name.
pub(crate) async fn messenger_bot(db: &dyn MessagingRepository, tenant_id: TenantId) {
    db.upsert_channel_config(&UpsertChannelConfigParams {
        id: &Uuid::new_v4().to_string(),
        tenant_id,
        channel_type: "messenger",
        api_key: Some("link-page-token"),
        api_secret: Some("link-page-secret"),
        webhook_secret: Some("link-page-webhook-secret"),
        verify_token: None,
        account_id: Some(MESSENGER_PAGE),
        phone_number: None,
        bot_token: None,
        is_active: true,
    })
    .await
    .unwrap();
}

/// The page a sign-in or a sign-up with `form` answers with.
pub(crate) async fn sign_in<T: Serialize + Sync>(app: Router, form: &T) -> String {
    let page = AxumTestRequest::post("/messaging/link/auth")
        .form(form)
        .send(app)
        .await;
    assert_eq!(page.status(), 200, "{}", page.body_text());
    page.text()
}

/// The code of the link `page` sends its reader on with: a deep link's, or the
/// `state` of a provider's authorization. `None` when it sends them nowhere.
pub(crate) fn own_link_code(page: &str) -> Option<String> {
    let link = page
        .split(r#"class="btn btn-primary btn-block" href=""#)
        .nth(1)?
        .split('"')
        .next()?;
    ["?ref=", "?start=", "LINK%20", "state="]
        .iter()
        .find_map(|name| link.split(name).nth(1))
        .and_then(|rest| rest.split('&').next())
        .map(str::to_owned)
}

/// `page` starts a link of `user_id`'s own on `channel` through `bot_tenant`'s
/// bot, not yet redeemed by anybody.
pub(crate) async fn assert_starts_own_link(
    db: &dyn MessagingRepository,
    page: &str,
    bot_tenant: TenantId,
    channel: &str,
    user_id: Uuid,
) {
    let code = own_link_code(page)
        .unwrap_or_else(|| panic!("bug: the sign-in starts no link of the reader's own: {page}"));
    let state = db
        .get_link_state(&code)
        .await
        .unwrap()
        .expect("bug: the link the page shows is not live");
    assert_eq!(
        (
            state["user_id"].as_str(),
            state["tenant_id"].as_str(),
            state["channel_type"].as_str(),
            state["channel_user_id"].as_str(),
        ),
        (
            Some(user_id.to_string().as_str()),
            Some(bot_tenant.to_string().as_str()),
            Some(channel),
            None,
        ),
        "bug: the page's link is not the signed-in account's, through the bot that sent it, \
         open to the chat its reader opens it in"
    );
}
