// ABOUTME: Starts a chat link for a known Dravr account: the code, the bot link that carries it, and its QR
// ABOUTME: Settings starts one, and so does the page a bot's link opens, for whoever signed in on it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Linking the chat app an athlete holds (carnet#2197).
//!
//! A bot answers a chat it does not know with a link to a sign-in page, and
//! that link names the chat it was sent to. Whoever signs in on it may have
//! been handed it by someone else, so the page never links that chat. It
//! starts a link of its own for the account that signed in, as Settings does:
//! the athlete opens it in their own app, the bot names the account it would
//! link that chat to, and their yes there links it.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::AppError;
use pierre_core::models::messaging::{ChannelType, LinkingMethod, LINK_CODE_TTL_MINUTES};
use pierre_core::models::TenantId;
use pierre_database::backends::{CreateLinkStateParams, MessagingRepository};
use pierre_services::channel_adapters::ChannelAdapterFactory;
use serde_json::Value;
use std::str::FromStr;
use tracing::info;
use uuid::Uuid;

use super::destination::{build_linking_url, can_complete_a_link};
use super::{channel_config_is_active, generate_link_code, qr_svg_for, LinkInitResponse};
use crate::mcp::resources::ServerContext;

/// The bot a link goes through.
pub(super) struct Bot<'a> {
    /// The chat app it is on.
    pub channel_type: ChannelType,
    /// The tenant its config belongs to, which the link is stored under.
    pub tenant_id: TenantId,
    /// Its stored config.
    pub config: &'a Value,
}

/// Start a link of `user_id`'s account through `bot`.
///
/// # Errors
///
/// Returns an error when the config names no bot to link to, or the code
/// cannot be stored. Neither leaves a redeemable code behind.
pub(super) async fn start_link(
    resources: &ServerContext,
    adapters: &dyn ChannelAdapterFactory,
    bot: &Bot<'_>,
    user_id: Uuid,
) -> Result<LinkInitResponse, AppError> {
    let channel = bot.channel_type.to_string();
    let method = bot.channel_type.linking_method();
    let code = generate_link_code();
    let expires_at = (Timestamp::now() + Elapsed::minutes(LINK_CODE_TTL_MINUTES)).to_rfc3339();

    // Build the URL before storing the code, so a config that cannot produce
    // one leaves no redeemable state behind.
    let linking_url = build_linking_url(
        bot.channel_type,
        &code,
        bot.config,
        &resources.common.config.base_url,
        resources
            .common
            .config
            .external_services
            .meta_graph_api_base
            .as_deref(),
        adapters,
    )
    .await?;

    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    db.create_link_state(&CreateLinkStateParams {
        id: &Uuid::new_v4().to_string(),
        tenant_id: bot.tenant_id,
        user_id: Some(&user_id.to_string()),
        channel_type: &channel,
        code: &code,
        method: &method.to_string(),
        channel_user_id: None,
        sender_name: None,
        expires_at: &expires_at,
    })
    .await?;
    info!(
        channel = %channel,
        method = %method,
        user_id = %user_id,
        "Initiated channel linking"
    );

    // QR and code only for the channels that open a chat: an OAuth link goes
    // on in the same browser.
    let (code, qr_svg) = match method {
        LinkingMethod::DeepLink => (Some(code), qr_svg_for(&linking_url)),
        LinkingMethod::OAuth => (None, None),
    };
    Ok(LinkInitResponse {
        channel,
        method: method.to_string(),
        code,
        linking_url,
        expires_at,
        qr_svg,
    })
}

/// Start a link for `user_id`, who signed in on the page of link code
/// `page_code`, through the bot that sent it, and spend that code.
///
/// # Errors
///
/// Returns an error when the bot is gone, is switched off or lacks what a link
/// needs ([`can_complete_a_link`]), which leaves the page's code live, or when
/// that code was spent meanwhile.
pub(super) async fn link_own_chat(
    resources: &ServerContext,
    adapters: &dyn ChannelAdapterFactory,
    page_code: &str,
    channel: &str,
    bot_tenant_id: TenantId,
    user_id: Uuid,
) -> Result<LinkInitResponse, AppError> {
    let channel_type = ChannelType::from_str(channel)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {channel}")))?;
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let config = db
        .get_channel_config(bot_tenant_id, channel)
        .await?
        .filter(channel_config_is_active)
        .filter(|config| can_complete_a_link(channel_type, config))
        .ok_or_else(|| {
            AppError::not_found(format!(
                "a {channel} bot this link can be completed through"
            ))
        })?;
    let bot = Bot {
        channel_type,
        tenant_id: bot_tenant_id,
        config: &config,
    };
    let link = start_link(resources, adapters, &bot, user_id).await?;
    db.complete_link_state(page_code, &user_id.to_string())
        .await?;
    Ok(link)
}
