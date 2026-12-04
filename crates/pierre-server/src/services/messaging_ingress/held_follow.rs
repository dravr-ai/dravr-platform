// ABOUTME: A served DM turn sends on the routine posts held off the athlete's chats earlier today, once each
// ABOUTME: Read before the turn, sent after the reply under a lead-in; the take keeps two messages from sending one twice

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The messaging half of carnet#1949; the record and the layout are
//! [`crate::services::post_delivery`]'s.
//!
//! The posts are read before the athlete's message is served, and sent once
//! the agent has answered it, never in front of the answer. A group's chat
//! gets none: a held post is one athlete's.

use dravr_canot::turn::ConversationTurnId;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::messaging::{ChannelConfig, MessageContent, OutgoingMessage};
use tracing::info;

use super::addressing::reply_recipient;
use super::dispatch::send_outbound_response;
use super::PendingDispatch;
use crate::services::post_delivery::{held_and_unread, HeldPost, PostAthlete};

/// The athlete the DM is from, as the held posts are recorded for them.
fn athlete(dispatch: &PendingDispatch) -> PostAthlete {
    PostAthlete {
        user_id: dispatch.auth_result.user_id,
        tenant_id: dispatch.user_tenant_id,
    }
}

/// The posts held off the athlete's chats earlier today that this DM owes
/// them: none on a group's chat.
pub(super) async fn owed(dispatch: &PendingDispatch) -> Vec<HeldPost> {
    if dispatch.is_group_chat {
        return Vec::new();
    }
    held_and_unread(&dispatch.resources, athlete(dispatch), Timestamp::now()).await
}

/// Send each post in `owed` on the DM, after the reply: the lead-in and its
/// text, then its charts. A post another message took first, or one that
/// cannot be read now, is skipped; a part the channel fails is queued for
/// retry, as a reply's is.
pub(super) async fn send_owed(
    dispatch: &PendingDispatch,
    channel_config: &ChannelConfig,
    owed: Vec<HeldPost>,
) {
    let athlete = athlete(dispatch);
    for post in owed {
        // Laid out before it is taken: a post that cannot be read stays
        // recorded for the next message rather than being lost.
        let Some(rendered) = post
            .render(
                &dispatch.resources,
                athlete,
                dispatch.channel_type,
                &dispatch.locale,
            )
            .await
        else {
            continue;
        };
        if !post.take(&dispatch.resources, athlete).await {
            continue;
        }
        // One turn of its own, read apart from the reply it follows.
        let turn_id = ConversationTurnId::new();
        let parts = rendered
            .prose
            .into_iter()
            .map(|body| MessageContent::Text { body })
            .chain(rendered.attachments);
        for content in parts {
            send_outbound_response(
                dispatch,
                channel_config,
                &held_message(dispatch, turn_id, content),
                Some(post.message_id()),
            )
            .await;
        }
        info!(
            target: "notify",
            event = "messaging.held_post_sent",
            tenant_id = %athlete.tenant_id,
            channel = %dispatch.channel_type,
            purpose = post.purpose(),
            "held post sent on the chat"
        );
    }
}

/// One part of a held post, addressed to the DM. Not a reply to the
/// athlete's message: it is the post they missed, not an answer.
fn held_message(
    dispatch: &PendingDispatch,
    turn_id: ConversationTurnId,
    content: MessageContent,
) -> OutgoingMessage {
    OutgoingMessage {
        channel_type: dispatch.channel_type,
        recipient_id: reply_recipient(dispatch.conversation_id.as_deref(), &dispatch.sender_id)
            .to_owned(),
        content,
        turn_id,
        reply_to: None,
        thread_id: dispatch.thread_id.clone(),
    }
}
