// ABOUTME: Decides what a shared room is left seeing after a member is answered privately
// ABOUTME: A slash command's echo is deleted where the channel allows it; a free-text question never is

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "client-messaging")]

use std::fmt;
use std::sync::Arc;

use dravr_canot::channel::MessagingChannel;
use dravr_canot::turn::ConversationTurnId as CanotTurnId;
use pierre_contremaitre::messaging_strings::{
    KEY_PRIVATELY_APP_FALLBACK, KEY_PRIVATELY_SLACK_ONLY_YOU, KEY_SLASH_ANSWERED_PRIVATELY,
};
use pierre_core::errors::messaging::MessagingError;
use pierre_core::models::messaging::{ChannelType, MessageContent, OutgoingMessage};
use pierre_core::models::TenantId;
use pierre_database::backends::MessagingRepository;
use tracing::{debug, info};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;

use super::dispatch::load_channel_config;
use pierre_services::locale::resolve_channel_locale;

/// Best-effort removal of a user's slash-command echo from a shared room.
///
/// When a slash command arrives in a shared room the reply is delivered
/// privately to the caller (see `slash_reply_should_be_private`). This deletes
/// the original command message so the room never shows it. Failures (bot not
/// an admin with delete rights, message already gone, channel can't delete)
/// never affect the turn — the command was still handled and answered privately.
///
/// The outcome decides what the room is left looking at, so it is reported
/// rather than swallowed. `None` means the echo is gone: the room shows nothing
/// and needs nothing. `Some(reason)` means it is still on screen — the room
/// shows a command with no answer, the caller is owed a word about where the
/// answer went (see [`KEY_SLASH_ANSWERED_PRIVATELY`]), and `reason` says why it
/// survived, for the admin log.
async fn delete_room_command_echo(
    db: &dyn MessagingRepository,
    tenant_id: TenantId,
    channel: &str,
    adapter: &Arc<dyn MessagingChannel>,
    room_id: &str,
    channel_message_id: &str,
) -> Option<String> {
    let Some(config) = load_channel_config(db, tenant_id, channel).await else {
        return Some("channel config unavailable".to_owned());
    };
    if let Err(e) = adapter
        .delete_message(room_id, channel_message_id, &config)
        .await
    {
        debug!(
            channel = %channel,
            error = %e,
            "Could not delete slash-command echo from room (bot may lack admin rights)"
        );
        return Some(deletion_failure_label(&e));
    }
    None
}

/// A bounded, secret-free description of why a deletion did not happen.
///
/// The error itself is not safe to log above debug: a transport failure renders
/// the request URL, and a Telegram URL carries the bot token in its path. This
/// maps each failure to a fixed phrase, plus the HTTP status where the channel
/// supplied one — enough to tell "the bot lacks admin rights" from "this
/// channel cannot delete at all" without putting a credential in the log.
pub(super) fn deletion_failure_label(error: &MessagingError) -> String {
    match error {
        MessagingError::OperationNotSupported { .. } => {
            "channel has no message-deletion API".to_owned()
        }
        MessagingError::ChannelApiError { status_code, .. } => {
            format!("channel API refused it (HTTP {status_code})")
        }
        MessagingError::ChannelNotConfigured { .. } => "channel not configured".to_owned(),
        _ => "delete request failed".to_owned(),
    }
}

/// Everything [`settle_room_echo`] needs to decide what a room is left seeing.
pub struct RoomEchoSettlement<'a> {
    /// Server context: strings registry and locale resolution.
    pub resources: &'a ServerContext,
    /// Messaging repository, for the channel config the delete needs.
    pub db: &'a dyn MessagingRepository,
    /// Tenant owning the channel config.
    pub tenant_id: TenantId,
    /// Channel slug (`"telegram"`, `"slack"`, …).
    pub channel: &'a str,
    /// Strongly-typed channel kind, for addressing the notice.
    pub channel_type: ChannelType,
    /// Adapter that performs the delete.
    pub adapter: &'a Arc<dyn MessagingChannel>,
    /// The shared room the command arrived in.
    pub room_id: &'a str,
    /// The command message to remove.
    pub channel_message_id: &'a str,
    /// Pierre user id of the caller, for their locale.
    pub user_id: &'a str,
    /// Channel-native id of the caller, for their locale.
    pub sender_id: &'a str,
}

impl fmt::Debug for RoomEchoSettlement<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomEchoSettlement")
            .field("resources", &self.resources)
            .field("tenant_id", &self.tenant_id)
            .field("channel", &self.channel)
            .field("channel_type", &self.channel_type)
            .field("room_id", &self.room_id)
            .field("channel_message_id", &self.channel_message_id)
            .field("user_id", &self.user_id)
            .field("sender_id", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// Remove the command echo, and say where the answer went if it could not be.
///
/// Returns the room-visible notice to send, or `None` when the echo was
/// deleted and the room, showing nothing at all, needs nothing.
pub async fn settle_room_echo(args: RoomEchoSettlement<'_>) -> Option<OutgoingMessage> {
    let RoomEchoSettlement {
        resources,
        db,
        tenant_id,
        channel,
        channel_type,
        adapter,
        room_id,
        channel_message_id,
        user_id,
        sender_id,
    } = args;

    let survived =
        delete_room_command_echo(db, tenant_id, channel, adapter, room_id, channel_message_id)
            .await;

    // The one line that says what the room is now looking at. Without it the
    // whole settlement is invisible in production — the delete logs only at
    // debug and the notice send is fire-and-forget, so a room reported as
    // silent could not be told apart from one that was correctly answered.
    info!(
        channel = %channel,
        room_id = %room_id,
        echo_deleted = survived.is_none(),
        reason = survived.as_deref().unwrap_or("deleted"),
        "Settled slash-command echo in shared room"
    );

    // Still on screen: the room shows a command with no answer under it, so it
    // is owed the one line saying where the answer went.
    if survived.is_some() {
        return Some(
            answered_privately_notice(
                resources,
                tenant_id,
                channel_type,
                channel,
                user_id,
                sender_id,
                room_id,
            )
            .await,
        );
    }

    None
}

/// A room-visible note that the answer went to the caller's direct chat, or,
/// on Slack, to a reply only they can see ([`answered_privately_line`]).
///
/// Carries no part of the answer — a room is bound to a group that can hold
/// several athletes, which is the whole reason the reply was redirected. It says
/// only where to look.
///
/// Sent only when the command echo could not be deleted. With the echo gone the
/// room shows nothing and is owed nothing; with it still there the room shows a
/// member's command and no response, which reads as the bot ignoring them in
/// front of everyone. That is what a `/plan` in a group looked like on
/// 2026-08-29 — twice, while both answers sat delivered in the callers' DMs.
///
/// Addressed to the room, in the caller's locale: they are the one who needs to
/// know where their answer went.
pub async fn answered_privately_notice(
    resources: &ServerContext,
    tenant_id: TenantId,
    channel_type: ChannelType,
    channel: &str,
    user_id: &str,
    sender_id: &str,
    room_id: &str,
) -> OutgoingMessage {
    let locale = resolve_channel_locale(
        resources.common.repos.messaging.as_ref(),
        resources.common.repos.users.as_ref(),
        tenant_id,
        channel,
        sender_id,
        Uuid::parse_str(user_id).ok(),
    )
    .await;
    let body = answered_privately_line(resources, channel_type, &locale);

    OutgoingMessage {
        channel_type,
        recipient_id: room_id.to_owned(),
        content: MessageContent::Text { body },
        turn_id: CanotTurnId::new(),
        reply_to: None,
        thread_id: None,
    }
}

/// The line saying a member was answered privately, in `locale`.
///
/// Where it points depends on the channel's private reply: a direct chat on
/// Telegram, `WhatsApp`, Messenger and Discord, but on Slack an ephemeral
/// inside the room's own channel, which only they can see. Saying "it's in
/// our direct chat" there would send them looking for a chat that holds
/// nothing.
fn answered_privately_line(
    resources: &ServerContext,
    channel_type: ChannelType,
    locale: &str,
) -> String {
    let key = match channel_type {
        ChannelType::Slack => KEY_PRIVATELY_SLACK_ONLY_YOU,
        ChannelType::Telegram
        | ChannelType::Discord
        | ChannelType::WhatsApp
        | ChannelType::Messenger => KEY_SLASH_ANSWERED_PRIVATELY,
    };
    resources.mcp.messaging_strings_registry.get(key, locale)
}

/// Where a member's answer that a shared room may not read ended up
/// (carnet#2048 P4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivateAnswer {
    /// Every part of it reached the member privately on the chat.
    Delivered,
    /// It is in the Dravr app: it was not sent privately, or not every part
    /// of it arrived.
    InTheApp,
}

/// Everything [`settle_free_text`] needs to say what a room is left seeing.
#[derive(Debug, Clone, Copy)]
pub struct FreeTextSettlement<'settle> {
    /// Server context: the strings registry.
    pub resources: &'settle ServerContext,
    /// The room's channel, whose private reply decides what "privately" is.
    pub channel_type: ChannelType,
    /// The language the line is said in: the turn's, the language the member
    /// asked in.
    pub locale: &'settle str,
    /// Where the answer went.
    pub answer: PrivateAnswer,
}

/// The one line a shared room hears once a member's free-text question was
/// answered privately (carnet#2048 P4).
///
/// It says they were answered privately when every part reached them, and
/// that the answer is in the Dravr app otherwise: where the answer is, and
/// none of it.
///
/// Unlike [`settle_room_echo`], nothing is deleted, so it takes no adapter
/// and no message to delete. A command's echo is the bot's interaction to
/// tidy away; a free-text question is the member's own words, said in front
/// of the room, which stays theirs and the room's to read.
#[must_use]
pub fn settle_free_text(args: FreeTextSettlement<'_>) -> String {
    let FreeTextSettlement {
        resources,
        channel_type,
        locale,
        answer,
    } = args;
    match answer {
        PrivateAnswer::Delivered => answered_privately_line(resources, channel_type, locale),
        PrivateAnswer::InTheApp => resources
            .mcp
            .messaging_strings_registry
            .get(KEY_PRIVATELY_APP_FALLBACK, locale),
    }
}
