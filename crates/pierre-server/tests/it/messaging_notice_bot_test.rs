// ABOUTME: Which bot a proactive notice in a direct chat is sent through when several workspaces linked that chat
// ABOUTME: The athlete's own links decide: the bot that serves them first, else the latest they linked
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use pierre_core::models::TenantId;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::backfill_notifier::ServerBackfillNotifier;
use pierre_tool_runtime::runtime::{BackfillCompletion, BackfillNotifier};

use crate::common::create_test_server_resources;
use crate::helpers::channel_bots::{link_chat, store_bot, workspace, Bot, BotScope, Workspace};
use crate::messaging_fixtures::{
    seed_conversation, seed_session, strings, CapturingChannel, FakeResolver,
};

/// The athlete's Telegram chat.
const CHAT: &str = "710000001";

/// A Telegram bot sending with `token`.
const fn telegram_bot(token: &str) -> Bot<'_> {
    Bot {
        channel: "telegram",
        webhook_secret: Some("telegram-webhook-secret"),
        account_id: None,
        token: Some(token),
    }
}

/// A backfill notice for `athlete`, who asked in their direct chat: the
/// workspaces whose bot it was sent through.
async fn notice_senders(resources: &Arc<ServerContext>, athlete: Workspace) -> Vec<TenantId> {
    let db = &resources.agent.database;
    let user = athlete.user_id.to_string();
    let conversation = seed_conversation(db, &user, athlete.tenant_id).await;
    let session = seed_session(
        db,
        &user,
        athlete.tenant_id,
        "telegram",
        CHAT,
        Some(CHAT),
        &conversation,
    )
    .await;
    resources
        .common
        .repos
        .messaging
        .record_session_chat(athlete.tenant_id, &session, true)
        .await
        .unwrap();

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(Arc::<CapturingChannel>::clone(&channel)));
    let notifier = ServerBackfillNotifier::with_resolver(
        Arc::clone(&resources.common.repos),
        strings(),
        Arc::<FakeResolver>::clone(&resolver),
        Arc::from("notice-bot-link-secret"),
        "https://notifier.example".to_owned(),
    );
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            athlete.user_id,
            athlete.tenant_id,
            &conversation,
            "strava",
            1_700_000_000,
            12,
        ))
        .await;

    let sent = channel.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "one notice reaches the chat");
    assert_eq!(sent[0].recipient_id, CHAT, "it goes to the athlete's chat");
    let asked_of = resolver.resolved.lock().unwrap();
    asked_of.iter().map(|(tenant, _)| *tenant).collect()
}

/// A workspace with its own Telegram bot that linked [`CHAT`] to its own
/// account before anyone else did.
async fn earlier_linker(resources: &ServerContext) -> Workspace {
    let other = workspace(resources, "notice-other@example.com").await;
    store_bot(
        resources,
        other.tenant_id,
        BotScope::Workspace,
        telegram_bot("1:other"),
    )
    .await;
    link_chat(resources, other.tenant_id, "telegram", CHAT, other.user_id).await;
    other
}

/// The deployment's Telegram bot.
async fn platform_bot(resources: &ServerContext) -> Workspace {
    let platform = workspace(resources, "notice-platform@example.com").await;
    store_bot(
        resources,
        platform.tenant_id,
        BotScope::Platform,
        telegram_bot("2:platform"),
    )
    .await;
    platform
}

#[tokio::test]
async fn an_athlete_of_the_platform_bot_hears_from_the_platform_bot() {
    let resources = create_test_server_resources().await.unwrap();
    earlier_linker(&resources).await;
    let platform = platform_bot(&resources).await;
    let athlete = workspace(&resources, "notice-athlete@example.com").await;
    link_chat(
        &resources,
        platform.tenant_id,
        "telegram",
        CHAT,
        athlete.user_id,
    )
    .await;

    assert_eq!(
        notice_senders(&resources, athlete).await,
        vec![platform.tenant_id],
        "bug: another account's link chose the bot of this athlete's notice"
    );
}

#[tokio::test]
async fn an_athlete_of_a_workspace_bot_hears_from_that_bot() {
    let resources = create_test_server_resources().await.unwrap();
    earlier_linker(&resources).await;
    platform_bot(&resources).await;
    let athlete = workspace(&resources, "notice-own-bot@example.com").await;
    store_bot(
        &resources,
        athlete.tenant_id,
        BotScope::Workspace,
        telegram_bot("3:own"),
    )
    .await;
    link_chat(
        &resources,
        athlete.tenant_id,
        "telegram",
        CHAT,
        athlete.user_id,
    )
    .await;

    assert_eq!(
        notice_senders(&resources, athlete).await,
        vec![athlete.tenant_id],
        "bug: a workspace's own bot did not send its athlete's notice"
    );
}

/// The athlete linked one chat through two bots, the platform's first: the
/// one that serves them sends, not the latest linked.
#[tokio::test]
async fn an_athlete_linked_through_two_bots_hears_from_the_one_serving_them() {
    let resources = create_test_server_resources().await.unwrap();
    let platform = platform_bot(&resources).await;
    let other = workspace(&resources, "notice-second-bot@example.com").await;
    store_bot(
        &resources,
        other.tenant_id,
        BotScope::Workspace,
        telegram_bot("4:second"),
    )
    .await;
    let athlete = workspace(&resources, "notice-two-bots@example.com").await;
    for bot in [platform, other] {
        link_chat(&resources, bot.tenant_id, "telegram", CHAT, athlete.user_id).await;
    }

    assert_eq!(
        notice_senders(&resources, athlete).await,
        vec![platform.tenant_id],
        "bug: the bot serving the athlete did not send"
    );
}

/// With no bot serving the athlete's workspace, the latest they linked sends.
#[tokio::test]
async fn an_athlete_no_bot_serves_hears_from_the_latest_they_linked() {
    let resources = create_test_server_resources().await.unwrap();
    let athlete = workspace(&resources, "notice-latest@example.com").await;
    let mut linked = Vec::new();
    for (email, token) in [
        ("notice-bot-a@example.com", "5:a"),
        ("notice-bot-b@example.com", "6:b"),
    ] {
        let bot = workspace(&resources, email).await;
        store_bot(
            &resources,
            bot.tenant_id,
            BotScope::Workspace,
            telegram_bot(token),
        )
        .await;
        link_chat(&resources, bot.tenant_id, "telegram", CHAT, athlete.user_id).await;
        linked.push(bot.tenant_id);
    }

    assert_eq!(
        notice_senders(&resources, athlete).await,
        vec![linked[1]],
        "bug: the latest link did not decide"
    );
}
