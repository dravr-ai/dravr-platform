// ABOUTME: Ends a queued messaging turn that a slash command answered, as a typed command's reply would be sent
// ABOUTME: A titled card keeps its buttons, and in a shared room a private command's answer goes to its caller alone

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A command typed into a channel is answered at the ingress. One a tapped
//! suggestion stood for is only known inside the turn, which has a status
//! placeholder to close and must keep the ingress's two promises: the card's
//! controls reach a channel that draws them, and a shared room never reads a
//! reply that is its caller's own.

use std::sync::Arc;

use pierre_chat_pipeline::{CommandTurn, RenderCapabilities};
use pierre_contremaitre::messaging_strings::{format_template, KEY_ERROR_GENERIC};
use pierre_core::models::messaging::ChannelConfig;
use tracing::{info, warn};

use super::super::agui::MessagingAgUiWiring;
use super::super::block_render::plain_prose;
use super::super::outbound_send::{send_private_channel_response, OutboundPersistSpec};
use super::super::room_echo::{settle_free_text, FreeTextSettlement, PrivateAnswer};
use super::super::slash::{command_body, command_content, slash_reply_should_be_private};
use super::super::turn_guard::new_correlation_id;
use super::super::PendingDispatch;
use super::closing_line::close_with_line;
use super::reply_delivery::deliver_card;
use super::{reply_message, send_welcome};

/// End the turn with a command's answer, then any welcome it posted.
///
/// A titled card the channel can draw goes out as one: words alone would list
/// the agents "Change agent" offers with nothing to tap. Any other answer is
/// its text, with its next steps listed under it, in the placeholder.
pub(super) async fn close_with_command(
    dispatch: &PendingDispatch,
    messaging_agui: Option<&MessagingAgUiWiring>,
    channel_config: &ChannelConfig,
    render: &RenderCapabilities,
    mut command: CommandTurn,
) {
    let strings = &dispatch.resources.mcp.messaging_strings_registry;
    let welcome = command.welcome.take();
    // A line that names no command is private too: it can name the caller's own
    // agent.
    if slash_reply_should_be_private(!dispatch.is_group_chat, command.command_name.as_deref()) {
        let line = if answered_caller_privately(dispatch, render, command).await {
            settle_free_text(FreeTextSettlement {
                resources: &dispatch.resources,
                channel_type: dispatch.channel_type,
                locale: &dispatch.locale,
                answer: PrivateAnswer::Delivered,
            })
        } else {
            undelivered_line(dispatch)
        };
        close_with_line(dispatch, messaging_agui, channel_config, &line).await;
    } else if command.card_title.is_some() && render.blocks.action_buttons {
        let card = command_content(render, strings, &dispatch.locale, command);
        deliver_card(dispatch, messaging_agui, channel_config, card).await;
    } else {
        let mut body = command_body(&command, strings, &dispatch.locale);
        // The placeholder shows text as typed, markup included.
        if command.is_rich_text {
            body = plain_prose(&body);
        }
        close_with_line(dispatch, messaging_agui, channel_config, &body).await;
    }
    send_welcome(dispatch, channel_config, render, welcome.as_ref()).await;
}

/// Send `command`'s answer to its caller, by the channel's private reply. It
/// is ledgered with no assistant row, as a private reply is never stored.
/// Answers whether every part reached them.
async fn answered_caller_privately(
    dispatch: &PendingDispatch,
    render: &RenderCapabilities,
    command: CommandTurn,
) -> bool {
    let strings = &dispatch.resources.mcp.messaging_strings_registry;
    let content = command_content(render, strings, &dispatch.locale, command);
    let mut message = reply_message(dispatch, dispatch.turn_id, content);
    // Its reader may not have the room message it would anchor to.
    message.reply_to = None;
    let ledger = OutboundPersistSpec {
        db: Arc::clone(&dispatch.resources.common.repos.messaging),
        session_tenant_id: dispatch.session_tenant_id,
        session_id: dispatch.session.session_id.clone(),
        chat_message_id: None,
    };
    send_private_channel_response(
        &dispatch.resources,
        dispatch.channel_tenant_id,
        &dispatch.channel,
        &dispatch.adapter,
        message,
        &dispatch.sender_id,
        Some(ledger),
    )
    .await
}

/// The room's line when the private answer did not arrive: the apology every
/// failed turn gets, since the answer is kept nowhere the caller could read it.
fn undelivered_line(dispatch: &PendingDispatch) -> String {
    let (correlation_id, short_id) = new_correlation_id();
    warn!(
        correlation_id = %correlation_id,
        channel = %dispatch.channel,
        "tapped command: the private reply did not arrive whole"
    );
    // The apology says the team was told.
    info!(
        target: "notify",
        event = "messaging.error",
        tenant_id = %dispatch.channel_tenant_id,
        channel = %dispatch.channel,
        error_type = "private_reply_undelivered",
        "messaging error"
    );
    let template = dispatch
        .resources
        .mcp
        .messaging_strings_registry
        .get(KEY_ERROR_GENERIC, &dispatch.locale);
    format_template(&template, &[&short_id])
}
