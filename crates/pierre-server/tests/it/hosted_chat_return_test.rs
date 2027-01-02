// ABOUTME: A chat sign-in that finishes in another browser: the page left in the chat learns of it, the success page goes back to the chat
// ABOUTME: Pins the connected check's own-and-new rule and the success page's bot button (carnet#2061)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! On a phone, the provider's OAuth a chat's sign-in page falls back to can
//! leave the chat's in-app browser: the provider's app takes the consent and
//! returns to the default browser, where the connection lands (carnet#2061).
//! The page left in the chat asks `/api/providers/signin/connected` when it
//! comes back to the foreground, and the success page in the other browser
//! carries a button that opens the tenant's bot in the chat's app.
#![cfg(feature = "provider-sciotte")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common::{create_test_server_resources, create_test_user_with_email};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::hosted_signin::hosted_signin_session;
#[cfg(feature = "client-messaging")]
use crate::helpers::notify_capture::{capture_logs, named};

use std::sync::Arc;
use std::time::Duration;

use crate::helpers::starter_browser::owners_routes;
use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::{ConnectionType, TenantId};
#[cfg(feature = "client-messaging")]
use pierre_database::backends::UpsertChannelConfigParams;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::provider_link_token::{
    mint_link_token, MintProviderLinkTokenArgs, HOSTED_SIGNIN_PATH,
};
use pierre_routes_auth::chat_return::ChatReturn;
use pierre_routes_auth::AuthRoutesContext;
use serde_json::{json, Value};
use tokio::time;
use uuid::Uuid;

/// The bot the stub resolver names for the tenant it was built for.
const STUB_BOT_URL: &str = "https://t.me/dravr_stub_bot";

/// A resolver that names [`STUB_BOT_URL`] for one tenant's Telegram, and
/// nothing for any other tenant or channel.
#[derive(Debug)]
struct StubChatReturn {
    tenant: TenantId,
}

#[async_trait]
impl ChatReturn for StubChatReturn {
    async fn chat_url(&self, tenant_id: TenantId, channel: &str) -> Option<String> {
        (tenant_id == self.tenant && channel == "telegram").then(|| STUB_BOT_URL.to_owned())
    }
}

/// An athlete and the tenant they own.
async fn athlete(resources: &Arc<ServerContext>) -> (Uuid, TenantId) {
    let email = format!("chat-return-{}@example.com", Uuid::new_v4());
    let (user_id, _) = create_test_user_with_email(&resources.agent.database, &email)
        .await
        .unwrap();
    let tenant = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()[0]
        .id;
    (user_id, tenant)
}

/// The sign-in session a Telegram reconnect page for Strava embeds, minted
/// now: its `iat` is when the page opened.
fn page_session(resources: &Arc<ServerContext>, user_id: Uuid, tenant: TenantId) -> String {
    hosted_signin_session(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant.as_uuid(),
            provider: "sciotte",
            target: "strava",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
}

/// The signature the server puts beside the athlete's tenant for the way
/// back to `channel`, read from the hosted sign-in page a chat link opens:
/// the success URLs that page builds carry it.
async fn signature(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
    channel: &str,
) -> String {
    let link = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant.as_uuid(),
            provider: "sciotte",
            target: "strava",
            channel,
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
    .unwrap();
    let page = AxumTestRequest::get(&format!(
        "{HOSTED_SIGNIN_PATH}?token={}",
        urlencoding::encode(&link)
    ))
    .send(owners_routes(resources.auth_routes_context()))
    .await
    .text();
    let marker = "chatSig: \"";
    let Some(at) = page.find(marker) else {
        panic!("the sign-in page carries the signature: {page}");
    };
    let start = at + marker.len();
    let end = page[start..]
        .find('"')
        .expect("the signature string closes");
    page[start..start + end].to_owned()
}

/// What the page asks when it comes back to the foreground, with `bearer`.
async fn ask_connected(resources: &Arc<ServerContext>, bearer: &str) -> (u16, Value) {
    let resp = AxumTestRequest::post("/api/providers/signin/connected")
        .header("authorization", &format!("Bearer {bearer}"))
        .json(&json!({ "target": "strava" }))
        .send(owners_routes(resources.auth_routes_context()))
        .await;
    let status = resp.status();
    let text = resp.text();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// Store the athlete's own Strava session connection, stamped now.
async fn connect(resources: &Arc<ServerContext>, user_id: Uuid, tenant: TenantId) {
    connect_as(resources, user_id, tenant, &ConnectionType::Manual).await;
}

/// Store the athlete's Strava session connection of `kind`, stamped now.
async fn connect_as(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
    kind: &ConnectionType,
) {
    resources
        .common
        .repos
        .provider_connections
        .register_connection(user_id, tenant, "sciotte", kind, None)
        .await
        .unwrap();
}

/// A connection made after the page opened, in another browser, is what the
/// page left on its failure learns of.
#[tokio::test]
async fn the_page_learns_of_a_connection_made_after_it_opened() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant) = athlete(&resources).await;
    let session = page_session(&resources, user_id, tenant);

    let (status, before) = ask_connected(&resources, &session).await;
    assert_eq!(status, 200, "{before}");
    assert_eq!(
        before["connected"], false,
        "bug: nothing is connected yet and the page was told otherwise"
    );

    connect(&resources, user_id, tenant).await;
    let (status, after) = ask_connected(&resources, &session).await;
    assert_eq!(status, 200, "{after}");
    assert_eq!(
        after["connected"], true,
        "bug: the OAuth finished in another browser and the page never learns of it"
    );
}

/// A session saved before the page opened is not the sign-in this page made:
/// an abandoned OAuth must leave the page on its failure.
#[tokio::test]
async fn a_connection_older_than_the_page_is_not_its_sign_in() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant) = athlete(&resources).await;
    connect(&resources, user_id, tenant).await;
    // The session's `iat` is in whole seconds: open the page in a later one.
    time::sleep(Duration::from_millis(1100)).await;
    let session = page_session(&resources, user_id, tenant);

    let (status, answer) = ask_connected(&resources, &session).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(
        answer["connected"], false,
        "bug: a connection from before the page opened turned its failure into a success"
    );
}

/// A coach's delegated link, or a connection waiting for a reconnect, is not
/// the sign-in this page made, however recent.
#[tokio::test]
async fn a_delegated_or_dead_connection_is_not_the_pages_sign_in() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant) = athlete(&resources).await;
    let session = page_session(&resources, user_id, tenant);

    connect_as(&resources, user_id, tenant, &ConnectionType::Delegated).await;
    let (status, delegated) = ask_connected(&resources, &session).await;
    assert_eq!(status, 200, "{delegated}");
    assert_eq!(
        delegated["connected"], false,
        "bug: a coach's delegated link turned the page's failure into a success"
    );

    connect(&resources, user_id, tenant).await;
    resources
        .common
        .repos
        .provider_connections
        .mark_needs_reauth(
            user_id,
            tenant,
            "sciotte",
            Some("session_expired"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let (status, dead) = ask_connected(&resources, &session).await;
    assert_eq!(status, 200, "{dead}");
    assert_eq!(
        dead["connected"], false,
        "bug: a connection waiting for a reconnect turned the page's failure into a success"
    );
}

/// Only a hosted page's own sign-in session asks.
#[tokio::test]
async fn only_a_pages_sign_in_session_asks() {
    let resources = create_test_server_resources().await.unwrap();
    let (status, answer) = ask_connected(&resources, "not-a-session").await;
    assert_eq!(status, 401, "bug: a stranger was answered: {answer}");
}

/// The success page in another browser opens the tenant's bot in the chat's
/// app; with no tenant, or a channel with no bot, it offers no button. The
/// picker's sessionless OAuth return is that success page too.
#[tokio::test]
async fn the_success_page_opens_the_tenants_bot() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant) = athlete(&resources).await;
    let telegram_sig = signature(&resources, user_id, tenant, "telegram").await;
    let slack_sig = signature(&resources, user_id, tenant, "slack").await;
    let context = AuthRoutesContext {
        chat_return: Some(Arc::new(StubChatReturn { tenant })),
        ..resources.auth_routes_context()
    };
    let page = |path: String| {
        let routes = owners_routes(context.clone());
        // The picker's sessionless return reads the browser's language, as
        // a phone's browser sends it, rather than a `locale` in its URL.
        async move {
            AxumTestRequest::get(&path)
                .header("accept-language", "en")
                .send(routes)
                .await
                .text()
        }
    };

    for success in [
        "/providers/signin/success?",
        "/providers/connect/success?",
        "/providers/connect?p=page-in-another-browser&success=true&provider=strava&",
    ] {
        let signed = page(format!(
            "{success}channel=telegram&target=strava&locale=en&tenant={tenant}&chat_sig={telegram_sig}"
        ))
        .await;
        assert!(
            signed.contains(&format!("href=\"{STUB_BOT_URL}\"")),
            "bug: {success} offers no way back to the bot: {signed}"
        );
        assert!(
            signed.contains("Back to Telegram"),
            "bug: {success}'s button does not name the chat: {signed}"
        );

        for query in [
            // No tenant.
            "channel=telegram&target=strava&locale=en".to_owned(),
            // A tenant the server did not sign: a URL someone wrote by hand.
            format!("channel=telegram&target=strava&locale=en&tenant={tenant}"),
            format!("channel=telegram&target=strava&locale=en&tenant={tenant}&chat_sig=00ff"),
            // The tenant's signature for another chat.
            format!(
                "channel=telegram&target=strava&locale=en&tenant={tenant}&chat_sig={slack_sig}"
            ),
            // A signed chat with no bot to open.
            format!("channel=slack&target=strava&locale=en&tenant={tenant}&chat_sig={slack_sig}"),
        ] {
            let without = page(format!("{success}{query}")).await;
            assert!(
                !without.contains("t.me/"),
                "bug: {success}{query} offers a bot the server did not send it to: {without}"
            );
        }
    }
}

/// The server's own resolver: the success page opens the Messenger page the
/// tenant's active config names, and offers nothing for a disabled config.
#[cfg(feature = "client-messaging")]
#[tokio::test]
async fn the_servers_resolver_opens_the_tenants_active_bot_only() {
    let resources = create_test_server_resources().await.unwrap();
    let (active_user, active) = athlete(&resources).await;
    let (disabled_user, disabled) = athlete(&resources).await;
    for (tenant, page_id, is_active) in [
        (active, "1111111111", true),
        (disabled, "2222222222", false),
    ] {
        resources
            .common
            .repos
            .messaging
            .upsert_channel_config(&UpsertChannelConfigParams {
                id: &Uuid::new_v4().to_string(),
                tenant_id: tenant,
                channel_type: "messenger",
                api_key: Some("page-access-token"),
                api_secret: None,
                webhook_secret: Some("chat-return-secret"),
                verify_token: None,
                account_id: Some(page_id),
                phone_number: None,
                bot_token: None,
                is_active,
            })
            .await
            .unwrap();
    }
    let page = |user_id: Uuid, tenant: TenantId| {
        let resources = Arc::clone(&resources);
        async move {
            let sig = signature(&resources, user_id, tenant, "messenger").await;
            AxumTestRequest::get(&format!(
                "/providers/signin/success?channel=messenger&target=strava&locale=en&tenant={tenant}&chat_sig={sig}"
            ))
            .send(owners_routes(resources.auth_routes_context()))
            .await
            .text()
        }
    };

    let with_bot = page(active_user, active).await;
    assert!(
        with_bot.contains("href=\"https://m.me/1111111111\""),
        "bug: the success page does not open the tenant's own Messenger page: {with_bot}"
    );
    let disabled_page = page(disabled_user, disabled).await;
    assert!(
        !disabled_page.contains("m.me/"),
        "bug: the success page opens a disabled config's bot: {disabled_page}"
    );
}

/// The server's resolver remembers a bot lookup the channel's API refused
/// (carnet#2061): the success pages are public, so a second load of one
/// naming that tenant does not ask the API again.
#[cfg(feature = "client-messaging")]
#[tokio::test]
async fn a_refused_bot_lookup_is_not_asked_again() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant) = athlete(&resources).await;
    resources
        .common
        .repos
        .messaging
        .upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: tenant,
            channel_type: "telegram",
            api_key: None,
            api_secret: None,
            webhook_secret: Some("chat-return-secret"),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: Some("12345:CHAT_RETURN_REFUSED"),
            is_active: true,
        })
        .await
        .unwrap();
    let sig = signature(&resources, user_id, tenant, "telegram").await;
    // One router, as the server builds it once: the resolver it holds is
    // the one that remembers. The test context's adapters send the Bot API
    // lookup to a port that refuses it.
    let routes = owners_routes(resources.auth_routes_context());
    let url = format!(
        "/providers/signin/success?channel=telegram&target=strava&locale=en&tenant={tenant}&chat_sig={sig}"
    );

    let (logs, _guard) = capture_logs();
    for load in 1..=2 {
        let page = AxumTestRequest::get(&url).send(routes.clone()).await.text();
        assert!(
            !page.contains("t.me/"),
            "bug: load {load} offers a bot the API refused to name: {page}"
        );
    }
    let asked = named(&logs, "Could not name the bot for the way back to the chat");
    assert_eq!(
        asked.len(),
        1,
        "bug: the refused lookup was asked again on the second load, saw {asked:?}"
    );
}
