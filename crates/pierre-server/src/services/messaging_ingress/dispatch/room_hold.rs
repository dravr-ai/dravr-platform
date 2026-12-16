// ABOUTME: A group chat's reply that draws on a member's data the room may not read goes to its asker privately
// ABOUTME: Held by room_relay::reply_held_from_chat; sent by the private answer's chat rule, else kept in the app

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A messaging group chat bound to a coaching group is read by everyone in
//! it the moment a reply is posted, so no per-reader rule can withhold a row
//! there the way the app's transcript does. A reply stored about a member
//! the room may not read (one who shares with the coach alone, say) is
//! therefore never posted to the room. The rule is
//! `room_relay::reply_held_from_chat`, which decides each read the reply was
//! stored with by the room reader's rule (carnet#1511 design calls 6 and 19).
//!
//! The coach's member cards in such a chat are already the room's own
//! (`prompt_builder::resolve_group_context`), so what is held is a reply
//! whose turn read such a member some other way: a tool call naming them.
//!
//! A held reply is its asker's own answer, stored with its reads in their
//! copy of the room, so it is answered privately as it was stored, with no
//! second turn (carnet#2048 design P4):
//!
//! 1. **Sent to the asker alone**, by the private answer's chat rule
//!    (`ask_privately::sent_privately`): the channel's private reply to
//!    their own id on the chat, never to the room, and never queued for a
//!    retry, whose re-send is addressed to the room; never a members-only
//!    answer as a Slack ephemeral, which is read in the room's channel; never
//!    a reply their own transcript withholds from them.
//! 2. **Kept in the app**, with a push naming no data, when it is not
//!    delivered whole, or when `answer_privately` is switched off for them:
//!    the switch that decides whether they are answered privately at all.
//! 3. **The room is told which**, in one line ([`settle_free_text`]) that
//!    closes the status placeholder where one is open. The question is never
//!    deleted: it is the member's own words, said in front of the room.

use pierre_chat_pipeline::room_relay::reply_held_from_chat;
use pierre_chat_pipeline::TurnEnvelope;
use pierre_core::models::messaging::ChannelConfig;
use pierre_tool_runtime::guardian::caller_tool_enabled;
use pierre_tool_runtime::implementations::answer_privately::ANSWER_PRIVATELY_TOOL;
use tracing::{info, warn};

use super::super::agui::MessagingAgUiWiring;
use super::super::room_echo::{settle_free_text, FreeTextSettlement, PrivateAnswer};
use super::super::PendingDispatch;
use super::send_plain_reply;
use crate::services::ask_privately::{push_in_app, sent_privately, ChatReach, PrivateReply};
use crate::services::post_delivery::PostAthlete;
use crate::tools::runtime_adapter::into_runtime;

/// Whether `envelope`'s reply was held from `dispatch`'s group chat: a
/// group chat turn whose reply the room may not read. When it was, it has
/// been sent to its asker privately or kept in the app, and the room has
/// been told which, closing the status placeholder when one is open.
pub(super) async fn held_from_the_room(
    dispatch: &PendingDispatch,
    messaging_agui: Option<&MessagingAgUiWiring>,
    channel_config: &ChannelConfig,
    envelope: &TurnEnvelope,
) -> bool {
    if !dispatch.is_group_chat {
        return false;
    }
    let ctx = dispatch.resources.chat_pipeline_context();
    let reply = &envelope.assistant.message;
    if !reply_held_from_chat(
        &ctx,
        &envelope.conversation,
        dispatch.auth_result.user_id,
        &reply.id,
        reply.about_user_id,
    )
    .await
    {
        return false;
    }
    let answer = answered_privately(dispatch, envelope).await;
    info!(
        conversation_id = %envelope.conversation.id,
        channel = %dispatch.channel,
        answer = ?answer,
        "group chat reply draws on a member the room may not read; not posted to the room"
    );
    if answer == PrivateAnswer::InTheApp {
        let asker = PostAthlete {
            user_id: dispatch.auth_result.user_id,
            tenant_id: dispatch.user_tenant_id,
        };
        push_in_app(&dispatch.resources, asker, &PrivateReply::of(envelope)).await;
    }
    let line = settle_free_text(FreeTextSettlement {
        resources: &dispatch.resources,
        channel_type: dispatch.channel_type,
        locale: &envelope.locale,
        answer,
    });
    // The line is no answer: no assistant row is pointed at for a reaction.
    let finalized = match messaging_agui {
        Some(wiring) => wiring.finalize_reply(&line, dispatch, None).await,
        None => false,
    };
    if !finalized {
        send_plain_reply(dispatch, channel_config, &line).await;
    }
    true
}

/// Where the held reply `envelope` stored went: to its asker privately on
/// the chat, every part of it, or into the app.
async fn answered_privately(dispatch: &PendingDispatch, envelope: &TurnEnvelope) -> PrivateAnswer {
    let asker = dispatch.auth_result.user_id;
    // The tenant the asker's tools run under, as their turn's listing reads
    // the switch.
    if !caller_tool_enabled(
        &into_runtime(&dispatch.resources),
        dispatch.user_tenant_id,
        asker,
        ANSWER_PRIVATELY_TOOL,
    )
    .await
    {
        info!("held group chat reply: answer_privately is switched off for the asker; kept in the app");
        return PrivateAnswer::InTheApp;
    }
    let Some(room_chat_id) = dispatch
        .conversation_id
        .as_deref()
        .filter(|room| !room.is_empty())
    else {
        warn!(channel = %dispatch.channel, "held group chat reply: the chat names no room to answer privately from; kept in the app");
        return PrivateAnswer::InTheApp;
    };
    let chat = ChatReach {
        channel: &dispatch.channel,
        channel_type: dispatch.channel_type,
        channel_tenant: dispatch.channel_tenant_id,
        room_chat_id,
        sender_channel_id: &dispatch.sender_id,
        thread_id: dispatch.thread_id.as_deref(),
    };
    let sender = (
        &dispatch.adapter,
        Some(dispatch.session.session_id.as_str()),
    );
    let reply = PrivateReply::of(envelope);
    if sent_privately(&dispatch.resources, asker, &reply, &chat, sender).await {
        PrivateAnswer::Delivered
    } else {
        PrivateAnswer::InTheApp
    }
}
