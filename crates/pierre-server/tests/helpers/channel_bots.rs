// ABOUTME: Workspaces, the messaging bots they or the deployment hold, and the chat identities linked through them
// ABOUTME: Shared by the suites asserting which workspace's bot a webhook, a reaction, a tap or a notice belongs to
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(dead_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::http::StatusCode;
use pierre_core::models::TenantId;
use pierre_database::backends::{
    CreateChannelLinkParams, MessagingRepository, UpsertChannelConfigParams,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use serde_json::Value;
use uuid::Uuid;

use super::axum_test::AxumTestRequest;
use super::messaging_webhooks::WebhookRequest;
use crate::common::create_test_user_with_plan;

/// An active account that accepted the Terms, and the workspace it owns.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Workspace {
    pub user_id: Uuid,
    pub tenant_id: TenantId,
}

/// Create an account at `email` with a workspace of its own.
pub(crate) async fn workspace(resources: &ServerContext, email: &str) -> Workspace {
    let (user_id, _user, tenant_id) =
        create_test_user_with_plan(&resources.agent.database, email, "starter")
            .await
            .unwrap();
    Workspace { user_id, tenant_id }
}

/// Whose bot a stored config is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BotScope {
    /// The deployment's own, seeded from its environment.
    Platform,
    /// One a workspace brought.
    Workspace,
}

/// The credentials a stored bot config carries.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Bot<'a> {
    pub channel: &'a str,
    /// The signing secret, or Discord's public key.
    pub webhook_secret: Option<&'a str>,
    /// Discord's application id.
    pub account_id: Option<&'a str>,
    /// The token the bot sends with: Slack stores it as the API key, every
    /// other channel here as the bot token.
    pub token: Option<&'a str>,
}

/// Store `bot` under `tenant_id`, active, in `scope`.
pub(crate) async fn store_bot(
    resources: &ServerContext,
    tenant_id: TenantId,
    scope: BotScope,
    bot: Bot<'_>,
) {
    let messaging: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let (api_key, bot_token) = if bot.channel == "slack" {
        (bot.token, None)
    } else {
        (None, bot.token)
    };
    messaging
        .upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            channel_type: bot.channel,
            api_key,
            api_secret: None,
            webhook_secret: bot.webhook_secret,
            verify_token: None,
            account_id: bot.account_id,
            phone_number: None,
            bot_token,
            is_active: true,
        })
        .await
        .unwrap();
    if scope == BotScope::Platform {
        assert!(
            messaging
                .mark_channel_config_platform_scope(tenant_id, bot.channel)
                .await
                .unwrap(),
            "the config just stored is the one marked"
        );
    }
}

/// Link `channel_user_id` to `user_id` through the bot `bot_tenant` holds,
/// the row the link flow writes.
pub(crate) async fn link_chat(
    resources: &ServerContext,
    bot_tenant: TenantId,
    channel: &str,
    channel_user_id: &str,
    user_id: Uuid,
) {
    let messaging: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    messaging
        .create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: bot_tenant,
            user_id: &user_id.to_string(),
            channel_type: channel,
            channel_user_id,
            display_name: None,
        })
        .await
        .unwrap();
}

/// Post `request` to the webhook route: its status and answer.
pub(crate) async fn post_webhook(
    resources: &Arc<ServerContext>,
    request: WebhookRequest,
) -> (StatusCode, Value) {
    let mut call = AxumTestRequest::post(&request.path);
    for (name, value) in &request.headers {
        call = call.header(name, value);
    }
    let response = call
        .json(&request.body_value)
        .send(MessagingRoutes::routes(Arc::clone(resources)))
        .await;
    (response.status_code(), response.json())
}

/// Whether `user_id` turned analytics sharing on: what `/privacy on` writes,
/// so which account a command ran as.
pub(crate) async fn shares_analytics(resources: &ServerContext, user_id: Uuid) -> bool {
    resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await
        .unwrap()
        .expect("the account")
        .analytics_consent
}

/// The workspace of the deployment's own Slack bot, whose config holds
/// `signing_secret`: every Slack identity a suite taps with is linked there,
/// whatever workspace its account lives in. Created on the first call.
pub(crate) async fn deployment_slack_bot(
    resources: &ServerContext,
    signing_secret: &str,
) -> TenantId {
    let messaging: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let stored = messaging
        .get_configs_by_channel_type("slack")
        .await
        .unwrap();
    if let Some(config) = stored
        .iter()
        .find(|config| config["platform_scope"] == true)
    {
        let tenant_id = config["tenant_id"]
            .as_str()
            .expect("a config names its tenant");
        return TenantId::parse_str(tenant_id).unwrap();
    }
    let deployment = workspace(resources, "deployment-slack-bot@example.com").await;
    store_bot(
        resources,
        deployment.tenant_id,
        BotScope::Platform,
        Bot {
            channel: "slack",
            webhook_secret: Some(signing_secret),
            account_id: None,
            token: Some("xoxb-deployment-slack-bot"),
        },
    )
    .await;
    deployment.tenant_id
}
