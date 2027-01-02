// ABOUTME: Which bot a verified webhook is for when several stored configs hold the same credential
// ABOUTME: The deployment's bot first, then the Discord application the signed body names; a taken key is refused at write
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::http::StatusCode;
use pierre_database::backends::{MessagingRepository, UpsertChannelConfigParams};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::{create_test_server_resources, generate_test_token};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::channel_bots::{
    link_chat, post_webhook, shares_analytics, store_bot, workspace, Bot, BotScope, Workspace,
};
use crate::helpers::messaging_webhooks::{
    discord_webhook, signed_discord_webhook, telegram_webhook, ChannelSecrets,
    DISCORD_APPLICATION_ID,
};

/// The Discord user whose command the suites post.
const SENDER: &str = "80351110224678912";

/// The Telegram user whose command the suites post.
const TELEGRAM_SENDER: &str = "4242";

/// A Discord bot verifying with the suite's key for `application_id`.
fn discord_bot<'a>(secrets: &'a ChannelSecrets, application_id: &'a str) -> Bot<'a> {
    Bot {
        channel: "discord",
        webhook_secret: Some(&secrets.discord_public_key_hex),
        account_id: Some(application_id),
        token: None,
    }
}

/// `SENDER`'s `/privacy on`, posted as Discord posts it.
async fn send_privacy_on(
    resources: &Arc<ServerContext>,
    secrets: &ChannelSecrets,
) -> (StatusCode, Value) {
    post_webhook(
        resources,
        discord_webhook("/privacy on", 1, SENDER, secrets),
    )
    .await
}

/// PUT a Discord config for `owner`'s workspace at `path`.
async fn put_discord(
    resources: &Arc<ServerContext>,
    owner: Workspace,
    path: &str,
    webhook_secret: &str,
    application_id: &str,
) -> (StatusCode, Value) {
    let user = resources
        .common
        .repos
        .users
        .get_global(owner.user_id)
        .await
        .unwrap()
        .expect("the owner");
    let token = generate_test_token(resources, &user).await;
    let response = AxumTestRequest::put(path)
        .header("authorization", &format!("Bearer {token}"))
        .json(&json!({
            "enabled": true,
            "credentials": { "webhook_secret": webhook_secret, "account_id": application_id }
        }))
        .send(MessagingRoutes::routes(Arc::clone(resources)))
        .await;
    (response.status_code(), response.json())
}

/// The deployment's bot answers its own interactions whatever another
/// workspace stored, the endpoint check Discord makes included, and they run
/// as the account linked through it.
#[tokio::test]
async fn the_deployments_discord_bot_answers_beside_a_config_with_its_key() {
    let resources = create_test_server_resources().await.unwrap();
    let secrets = ChannelSecrets::generate();
    let other = workspace(&resources, "bot-identity-other@example.com").await;
    let platform = workspace(&resources, "bot-identity-platform@example.com").await;
    let athlete = workspace(&resources, "bot-identity-athlete@example.com").await;
    store_bot(
        &resources,
        other.tenant_id,
        BotScope::Workspace,
        discord_bot(&secrets, DISCORD_APPLICATION_ID),
    )
    .await;
    store_bot(
        &resources,
        platform.tenant_id,
        BotScope::Platform,
        discord_bot(&secrets, DISCORD_APPLICATION_ID),
    )
    .await;
    link_chat(
        &resources,
        other.tenant_id,
        "discord",
        SENDER,
        other.user_id,
    )
    .await;
    link_chat(
        &resources,
        platform.tenant_id,
        "discord",
        SENDER,
        athlete.user_id,
    )
    .await;

    let ping = signed_discord_webhook(
        json!({ "type": 1, "application_id": DISCORD_APPLICATION_ID }),
        &secrets,
    );
    let (status, answer) = post_webhook(&resources, ping).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, json!({ "type": 1 }), "the PING is answered");

    let (status, answer) = send_privacy_on(&resources, &secrets).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(
        shares_analytics(&resources, athlete.user_id).await,
        "bug: the command did not run as the athlete linked through the deployment's bot"
    );
    assert!(
        !shares_analytics(&resources, other.user_id).await,
        "bug: the deployment's interaction ran under another workspace"
    );
}

/// Between two platform-scope rows, the most recently seeded answers: an
/// admin change leaves the older one behind.
#[tokio::test]
async fn the_most_recently_seeded_platform_bot_answers() {
    let resources = create_test_server_resources().await.unwrap();
    let secrets = ChannelSecrets::generate();
    let former = workspace(&resources, "bot-identity-former@example.com").await;
    let current = workspace(&resources, "bot-identity-current@example.com").await;
    let athlete = workspace(&resources, "bot-identity-seeded@example.com").await;
    for admin in [former, current] {
        store_bot(
            &resources,
            admin.tenant_id,
            BotScope::Platform,
            Bot {
                channel: "telegram",
                webhook_secret: Some(&secrets.telegram_webhook_secret),
                account_id: None,
                token: Some("424242:SEEDED"),
            },
        )
        .await;
    }
    link_chat(
        &resources,
        current.tenant_id,
        "telegram",
        TELEGRAM_SENDER,
        athlete.user_id,
    )
    .await;

    let (status, answer) = post_webhook(
        &resources,
        telegram_webhook("/privacy on", 1, TELEGRAM_SENDER, &secrets),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(
        shares_analytics(&resources, athlete.user_id).await,
        "bug: the current platform bot did not answer beside the row it replaced"
    );
}

/// A workspace's own Discord bot keeps answering beside another config with
/// its key: the signed body names the application it is for. The stored id is
/// read trimmed.
#[tokio::test]
async fn a_workspaces_discord_bot_answers_for_the_application_the_body_names() {
    let resources = create_test_server_resources().await.unwrap();
    let secrets = ChannelSecrets::generate();
    let other = workspace(&resources, "bot-app-other@example.com").await;
    let owner = workspace(&resources, "bot-app-owner@example.com").await;
    let padded = format!(" {DISCORD_APPLICATION_ID}\n");
    store_bot(
        &resources,
        other.tenant_id,
        BotScope::Workspace,
        discord_bot(&secrets, "another-application"),
    )
    .await;
    store_bot(
        &resources,
        owner.tenant_id,
        BotScope::Workspace,
        discord_bot(&secrets, &padded),
    )
    .await;
    for holder in [other, owner] {
        link_chat(
            &resources,
            holder.tenant_id,
            "discord",
            SENDER,
            holder.user_id,
        )
        .await;
    }

    let (status, answer) = send_privacy_on(&resources, &secrets).await;

    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(
        shares_analytics(&resources, owner.user_id).await,
        "bug: the workspace whose application the body names was not served"
    );
    assert!(
        !shares_analytics(&resources, other.user_id).await,
        "bug: another application's config took the interaction"
    );
}

/// One config alone is served whatever application id it stores: a mistyped
/// one still receives its interactions.
#[tokio::test]
async fn a_single_discord_config_with_a_mistyped_application_id_is_served() {
    let resources = create_test_server_resources().await.unwrap();
    let secrets = ChannelSecrets::generate();
    let owner = workspace(&resources, "bot-app-mistyped@example.com").await;
    store_bot(
        &resources,
        owner.tenant_id,
        BotScope::Workspace,
        discord_bot(&secrets, "a-mistyped-id"),
    )
    .await;
    link_chat(
        &resources,
        owner.tenant_id,
        "discord",
        SENDER,
        owner.user_id,
    )
    .await;

    let (status, answer) = send_privacy_on(&resources, &secrets).await;

    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(
        shares_analytics(&resources, owner.user_id).await,
        "bug: a lone config was refused for its application id"
    );
}

/// Two workspaces holding one key and one application id stay refused:
/// nothing in the body tells them apart.
#[tokio::test]
async fn an_interaction_two_workspaces_claim_alike_is_refused() {
    let resources = create_test_server_resources().await.unwrap();
    let secrets = ChannelSecrets::generate();
    for email in ["bot-alike-a@example.com", "bot-alike-b@example.com"] {
        let holder = workspace(&resources, email).await;
        store_bot(
            &resources,
            holder.tenant_id,
            BotScope::Workspace,
            discord_bot(&secrets, DISCORD_APPLICATION_ID),
        )
        .await;
    }

    let (status, answer) = send_privacy_on(&resources, &secrets).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED, "{answer}");
}

/// The deployment's application stays the deployment's while its own config
/// is switched off: no workspace receives its interactions instead.
#[tokio::test]
async fn a_switched_off_platform_bot_hands_its_interactions_to_no_workspace() {
    let resources = create_test_server_resources().await.unwrap();
    let secrets = ChannelSecrets::generate();
    let other = workspace(&resources, "bot-off-other@example.com").await;
    let platform = workspace(&resources, "bot-off-platform@example.com").await;
    store_bot(
        &resources,
        other.tenant_id,
        BotScope::Workspace,
        discord_bot(&secrets, "another-application"),
    )
    .await;
    store_bot(
        &resources,
        platform.tenant_id,
        BotScope::Platform,
        discord_bot(&secrets, DISCORD_APPLICATION_ID),
    )
    .await;
    let messaging: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    messaging
        .upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: platform.tenant_id,
            channel_type: "discord",
            api_key: None,
            api_secret: None,
            webhook_secret: Some(&secrets.discord_public_key_hex),
            verify_token: None,
            account_id: Some(DISCORD_APPLICATION_ID),
            phone_number: None,
            bot_token: None,
            is_active: false,
        })
        .await
        .unwrap();

    let (status, answer) = send_privacy_on(&resources, &secrets).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED, "{answer}");
}

/// A Discord key one workspace holds is refused to another, whatever letter
/// case it is typed in, on the path and in the key; its holder still saves it
/// again, and any other key is accepted.
#[tokio::test]
async fn a_discord_key_belongs_to_one_workspace() {
    const PATH: &str = "/api/messaging/channels/discord";
    let resources = create_test_server_resources().await.unwrap();
    let secrets = ChannelSecrets::generate();
    let owner = workspace(&resources, "bot-key-owner@example.com").await;
    let other = workspace(&resources, "bot-key-other@example.com").await;
    let key = &secrets.discord_public_key_hex;

    for _ in 0..2 {
        let (status, answer) = put_discord(&resources, owner, PATH, key, "its-app").await;
        assert_eq!(status, StatusCode::OK, "the owner saves its bot: {answer}");
    }
    for (path, taken) in [
        (PATH, key.clone()),
        (PATH, key.to_uppercase()),
        ("/api/messaging/channels/Discord", key.clone()),
    ] {
        let (status, answer) = put_discord(&resources, other, path, &taken, "another-app").await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "bug: {path} stored a key another workspace holds: {answer}"
        );
    }

    let own = ChannelSecrets::generate().discord_public_key_hex;
    let (status, answer) = put_discord(&resources, other, PATH, &own, "another-app").await;
    assert_eq!(status, StatusCode::OK, "a free key is accepted: {answer}");
}

/// The deployment's key is refused to a workspace even while the
/// deployment's bot is switched off.
#[tokio::test]
async fn the_key_of_a_switched_off_platform_bot_is_taken() {
    let resources = create_test_server_resources().await.unwrap();
    let secrets = ChannelSecrets::generate();
    let platform = workspace(&resources, "bot-key-platform@example.com").await;
    let other = workspace(&resources, "bot-key-claimant@example.com").await;
    let messaging: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    messaging
        .upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: platform.tenant_id,
            channel_type: "discord",
            api_key: None,
            api_secret: None,
            webhook_secret: Some(&secrets.discord_public_key_hex),
            verify_token: None,
            account_id: Some(DISCORD_APPLICATION_ID),
            phone_number: None,
            bot_token: None,
            is_active: false,
        })
        .await
        .unwrap();
    messaging
        .mark_channel_config_platform_scope(platform.tenant_id, "discord")
        .await
        .unwrap();

    let (status, answer) = put_discord(
        &resources,
        other,
        "/api/messaging/channels/discord",
        &secrets.discord_public_key_hex,
        "another-app",
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
}

/// A value that is no Ed25519 key verifies nothing Discord sends, so it is
/// refused when it is typed rather than found out by a silent bot.
#[tokio::test]
async fn a_discord_key_that_is_not_32_bytes_of_hex_is_refused() {
    let resources = create_test_server_resources().await.unwrap();
    let owner = workspace(&resources, "bot-key-shape@example.com").await;

    for malformed in ["not-hex".to_owned(), "ab".repeat(31), "ab".repeat(33)] {
        let (status, answer) = put_discord(
            &resources,
            owner,
            "/api/messaging/channels/discord",
            &malformed,
            "its-app",
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "bug: {malformed} was stored as a Discord key: {answer}"
        );
    }
}

/// A channel named in another letter case is the same channel: what is saved
/// there is read, and removed, under the channel's own name.
#[tokio::test]
async fn a_channel_config_is_stored_under_the_channels_own_name() {
    let resources = create_test_server_resources().await.unwrap();
    let secrets = ChannelSecrets::generate();
    let owner = workspace(&resources, "bot-case@example.com").await;
    let messaging: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();

    let (status, answer) = put_discord(
        &resources,
        owner,
        "/api/messaging/channels/Discord",
        &secrets.discord_public_key_hex,
        "its-app",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let stored = messaging
        .get_channel_config(owner.tenant_id, "discord")
        .await
        .unwrap()
        .expect("bug: the config was stored under another name");
    assert_eq!(stored["account_id"], "its-app");

    let user = resources
        .common
        .repos
        .users
        .get_global(owner.user_id)
        .await
        .unwrap()
        .expect("the owner");
    let token = generate_test_token(&resources, &user).await;
    let removed = AxumTestRequest::delete("/api/messaging/channels/DISCORD")
        .header("authorization", &format!("Bearer {token}"))
        .send(MessagingRoutes::routes(Arc::clone(&resources)))
        .await;
    assert_eq!(removed.status_code(), StatusCode::OK);
    assert!(
        messaging
            .get_channel_config(owner.tenant_id, "discord")
            .await
            .unwrap()
            .is_none(),
        "bug: the config outlived its removal"
    );
}
