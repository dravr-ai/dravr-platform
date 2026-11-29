// ABOUTME: Records what a person's notification door reads from the chat: a message or a tap, and a check-in answered there
// ABOUTME: A DM is activity in their personal room, a group chat in its group's room (carnet#1860)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Activity on the chat, for the notification door (carnet#1860).
//!
//! A Telegram bot is sent no read receipts, so the only thing the platform
//! sees of a person reading a room on the chat is what they send there: a
//! message, or a tap on one of the bot's buttons, which reaches ingress as a
//! message too. Every inbound message from a linked sender is recorded here,
//! before anything else answers it — an intake answer, a slash command and
//! ambient chatter in a group are all the person being on the chat.
//!
//! A DM counts as an answer to the day's check-in when the check-in was
//! posted earlier that day on the person's clock: the reply that day is the
//! answer, as the routines engine reads it (carnet#1099), unless it was
//! already answered with a tap in the app. The check-in then stays off the
//! app for the rest of the day.

use dravr_tronc::dates::Timestamp;
use pierre_core::models::messaging::IncomingMessage;
use pierre_core::models::{NotificationRoom, PostPurpose, TenantId};
use pierre_services::athlete_clock;
use pierre_services::notification_door::DoorResolver;
use std::sync::Arc;
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::check_in_answer;
use crate::services::post_delivery::PostAthlete;

/// Who sent an inbound message, and where it was read.
#[derive(Debug, Clone, Copy)]
pub(super) struct ChatSender<'sender> {
    /// The linked person.
    pub user_id: Uuid,
    /// The tenant they act in.
    pub user_tenant_id: TenantId,
    /// The tenant their messaging session lives under.
    pub session_tenant_id: TenantId,
    /// Their messaging session's conversation.
    pub conversation: &'sender str,
}

/// Record `message` from `sender` as activity on its room's chat, and as the
/// day's check-in answer when it is one. Best-effort: nothing here can fail
/// the message.
pub(super) async fn record(
    resources: &ServerContext,
    sender: ChatSender<'_>,
    message: &IncomingMessage,
) {
    let now = Timestamp::now();
    let doors = DoorResolver::new(Arc::clone(&resources.common.repos));
    let Some(room) = room_of(resources, sender, message).await else {
        return;
    };
    if room == NotificationRoom::Personal && answers_check_in(resources, sender, now).await {
        doors
            .record_check_in_answered_on_chat(sender.user_id, sender.user_tenant_id, room, now)
            .await;
        return;
    }
    doors
        .record_chat_activity(sender.user_id, sender.user_tenant_id, room, now)
        .await;
}

/// The room `message` was read in: the person's own for a DM, the group's
/// for a group chat bound to one; `None` for a group chat bound to no group
/// (logged when the lookup fails).
async fn room_of(
    resources: &ServerContext,
    sender: ChatSender<'_>,
    message: &IncomingMessage,
) -> Option<NotificationRoom> {
    if message.is_direct_message {
        return Some(NotificationRoom::Personal);
    }
    let conversation = resources
        .common
        .repos
        .chat
        .get_conversation(
            sender.conversation,
            &sender.user_id.to_string(),
            sender.session_tenant_id,
        )
        .await;
    match conversation {
        Ok(conversation) => conversation
            .and_then(|conversation| conversation.group_id)
            .and_then(|group_id| Uuid::parse_str(&group_id).ok())
            .map(NotificationRoom::Group),
        Err(e) => {
            warn!(error = %e, "notification door: the group chat's conversation is unreadable; its activity is not recorded");
            None
        }
    }
}

/// Whether a DM from `sender` at `now` answers the day's check-in: one was
/// posted earlier on their local day, and the app holds no tap answer for
/// it yet (carnet#1855), which would make the DM chatter about an answered
/// day. An unreadable claim reads as none.
async fn answers_check_in(
    resources: &ServerContext,
    sender: ChatSender<'_>,
    now: Timestamp,
) -> bool {
    let repos = &resources.common.repos;
    let posted = repos
        .platform_post_claims
        .platform_post_posted_at(
            sender.user_tenant_id,
            sender.user_id,
            PostPurpose::CheckIn.as_str(),
        )
        .await;
    match posted {
        Ok(Some(posted_at)) => {
            let zone = athlete_clock::athlete_zone(repos, sender.user_id).await;
            let today = zone.date_at(now);
            let athlete = PostAthlete {
                user_id: sender.user_id,
                tenant_id: sender.user_tenant_id,
            };
            posted_at <= now
                && zone.date_at(posted_at) == today
                && !check_in_answer::answered_on(resources, athlete, today).await
        }
        Ok(None) => false,
        Err(e) => {
            warn!(error = %e, "notification door: the check-in claim is unreadable; the message counts as activity only");
            false
        }
    }
}
