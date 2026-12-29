// ABOUTME: Ends a messaging turn with one plain sentence, written into the "thinking…" placeholder where one is open
// ABOUTME: Command answers, refusals, apologies and interruption notices all close the turn here, so none leaves it standing

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The line that ends a turn with no coaching reply to lay out.
//!
//! On a channel that streams status the athlete is looking at a "thinking…"
//! placeholder, and that text is only ever *replaced*. A turn that ends
//! beside it, with a message of its own, leaves it standing, and a standing
//! placeholder is indistinguishable from a slow answer: the athlete waits for
//! something that is never coming (registre#109). So whatever ends the turn
//! goes *into* the placeholder. Where there is none (`WhatsApp` and Messenger
//! cannot edit a sent message), or the edit is refused, it is a plain message.

use dravr_canot::turn::ConversationTurnId as CanotTurnId;
use pierre_core::models::messaging::{ChannelConfig, MessageContent, OutgoingMessage};

use super::super::addressing::{answer_reply_to, reply_recipient};
use super::super::agui::MessagingAgUiWiring;
use super::super::PendingDispatch;
use super::send_outbound_response;

/// End the turn with `line`: in the open placeholder, else as a message.
///
/// The edit itself ends the progress updates: canot's status adapter waits
/// for a status edit already on the wire, then drops every later one. The
/// consumer is not aborted first, since that would abandon the edit in
/// flight, which the channel may still apply over the line.
///
/// The line is no coaching answer, so no assistant message is pointed at and
/// an emoji on it rates nothing.
pub(super) async fn close_with_line(
    dispatch: &PendingDispatch,
    messaging_agui: Option<&MessagingAgUiWiring>,
    channel_config: &ChannelConfig,
    line: &str,
) {
    if let Some(wiring) = messaging_agui {
        if wiring.finalize_reply(line, dispatch, None).await {
            return;
        }
    }
    send_plain_reply(dispatch, channel_config, line).await;
}

/// Send one plain-text body back to the athlete, outside the envelope path.
///
/// Everything the platform says when the turn produced no reply to lay out: a
/// failure apology with its correlation id, a quota denial, the empty-reply
/// fallback, a slash command's untitled answer. Each of those is a finished
/// sentence already in the athlete's language, so there is nothing to render —
/// only to address and send.
pub(super) async fn send_plain_reply(
    dispatch: &PendingDispatch,
    channel_config: &ChannelConfig,
    body: &str,
) {
    let reply_target =
        reply_recipient(dispatch.conversation_id.as_deref(), &dispatch.sender_id).to_owned();

    let outgoing = OutgoingMessage {
        channel_type: dispatch.channel_type,
        recipient_id: reply_target,
        content: MessageContent::Text {
            body: body.to_owned(),
        },
        // Error replies emit a fresh turn id — the chat pipeline never
        // reached the point where a turn would have been recorded, so
        // there's no upstream id to thread. The platform records a
        // terminal failed turn under this id so admins can correlate.
        turn_id: CanotTurnId::new(),
        reply_to: answer_reply_to(
            dispatch.channel_type,
            &dispatch.channel_message_id,
            dispatch.thread_id.as_deref(),
        ),
        thread_id: dispatch.thread_id.clone(),
    };

    // Nothing here is a coaching answer — an apology, a quota denial, a slash
    // command's account state — so the row carries no assistant message id and
    // an emoji on it resolves to nothing to rate.
    send_outbound_response(dispatch, channel_config, &outgoing, None).await;
}
