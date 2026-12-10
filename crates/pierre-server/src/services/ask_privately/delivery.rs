// ABOUTME: Delivers the answer to a question asked privately, once its recorded turn stored the reply
// ABOUTME: In the app with a push naming no data; from a group chat, privately to the asker alone on that chat's channel

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Where a private answer goes (carnet#2048).
//!
//! The question's marker carries its reach ([`PrivateReach`]), so the run
//! that stored the reply delivers it, on whichever instance it ran:
//!
//! - **In the app** the reply lands unread in Home or the lane, and the asker
//!   is pushed that their agent wrote: the agent's name, never the words, so
//!   no data reaches a lock screen.
//! - **From a messaging group chat** the stored reply passes the per-reader
//!   rule the asker's transcript serves it under, is laid out for the
//!   channel, and is sent to the asker's own id through the private reply
//!   alone (`send_private_channel_response`): never to the room, and never
//!   through the retry queue, whose re-send is addressed to the room. On
//!   Slack, whose private reply is an ephemeral in the room's channel rather
//!   than a DM, a reply drawn from data a provider keeps to Dravr's members
//!   stays in the app. A reply not delivered whole goes to the app with the
//!   push, and the room is told the answer is in the app.
//!
//! The chat half ([`sent_privately`]) is also how a group chat's reply the
//! room may not read reaches its asker (design P4,
//! `messaging_ingress::dispatch::room_hold`): the same reply, already stored
//! with its reads in the asker's copy of the room, sent by the same rule.

use std::str::FromStr;
use std::sync::Arc;

use dravr_canot::channel::MessagingChannel;
use dravr_canot::turn::ConversationTurnId as CanotTurnId;
use pierre_chat_pipeline::stages::persistence::{answers_question, asked_privately};
use pierre_chat_pipeline::{ServedTurn, TurnEnvelope};
use pierre_contremaitre::messaging_strings::KEY_PRIVATELY_APP_FALLBACK;
use pierre_core::errors::AppResult;
use pierre_core::models::messaging::{ChannelType, MessageContent, OutgoingMessage};
use pierre_core::models::{PrivateReach, TenantId};
use pierre_database::repositories::ReadableReads;
use pierre_providers::ai_scope;
use pierre_services::transcript_reading::{screen_reads, TranscriptRoom};
use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::config_adapter_resolver;
use crate::services::messaging_ingress::block_render::render_reply;
use crate::services::messaging_ingress::outbound_send::{
    send_channel_response, send_private_channel_response, OutboundPersistSpec,
};
use crate::services::messaging_ingress::surface::messaging_render_profile;
use crate::services::platform_post::PostedReply;
use crate::services::post_delivery::{push_landed_post, LandedPush, PostAthlete};

/// Deliver the reply `served` stored for `user_id` when it answers a private question.
///
/// `tenant_id` is the asker's. Any other turn delivers nothing here, nor does
/// a private turn that stored no reply naming its question: a stopped or
/// withheld one.
pub(crate) async fn deliver_private_answer(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    served: &ServedTurn,
) {
    let ServedTurn::Pipeline(envelope) = served else {
        return;
    };
    let Some(private_ask) = asked_privately(&envelope.user_message) else {
        return;
    };
    if !envelope.posted || !answers_question(&envelope.assistant.message, &envelope.user_message.id)
    {
        info!(question_id = %envelope.user_message.id, "answer privately: no reply to the question was stored; nothing is delivered");
        return;
    }
    let asker = PostAthlete { user_id, tenant_id };
    match ChatReach::of(&private_ask.reach) {
        Some(chat) => deliver_in_chat(resources, asker, envelope, &chat).await,
        None => push_in_app(resources, asker, envelope).await,
    }
}

/// The group chat a question was asked from: as its reach names it, or as
/// the dispatch of a reply the room may not read holds it.
pub(crate) struct ChatReach<'reach> {
    /// The channel's slug (`"telegram"`, `"slack"`, …).
    pub(crate) channel: &'reach str,
    pub(crate) channel_type: ChannelType,
    /// The bot's tenant, whose channel config sends.
    pub(crate) channel_tenant: TenantId,
    /// The room, which is never sent the answer.
    pub(crate) room_chat_id: &'reach str,
    /// The asker's own id on the channel, which the answer is sent to.
    pub(crate) sender_channel_id: &'reach str,
    /// The forum topic the question was asked in, if any.
    pub(crate) thread_id: Option<&'reach str>,
}

impl<'reach> ChatReach<'reach> {
    /// The chat `reach` names; `None` for an answer delivered in the app, and
    /// for a chat whose channel or tenant does not parse (logged), which
    /// then is delivered in the app too.
    fn of(reach: &'reach PrivateReach) -> Option<Self> {
        let PrivateReach::Chat {
            channel,
            channel_tenant_id,
            room_chat_id,
            sender_channel_id,
            thread_id,
        } = reach
        else {
            return None;
        };
        let parsed = ChannelType::from_str(channel)
            .ok()
            .zip(TenantId::parse_str(channel_tenant_id).ok());
        let Some((channel_type, channel_tenant)) = parsed else {
            warn!(channel = %channel, "answer privately: the question's chat does not parse; the answer is delivered in the app");
            return None;
        };
        Some(Self {
            channel,
            channel_type,
            channel_tenant,
            room_chat_id,
            sender_channel_id,
            thread_id: thread_id.as_deref(),
        })
    }

    /// `content` addressed to the room, as a private reply takes its
    /// message: the channel re-addresses it to the asker.
    fn message(&self, content: MessageContent, envelope: &TurnEnvelope) -> OutgoingMessage {
        OutgoingMessage {
            channel_type: self.channel_type,
            recipient_id: self.room_chat_id.to_owned(),
            content,
            turn_id: CanotTurnId(envelope.turn_id.0),
            reply_to: None,
            thread_id: self.thread_id.map(str::to_owned),
        }
    }
}

/// Send the answer privately on the chat; when it is not delivered whole,
/// push it in the app and tell the room it is there.
async fn deliver_in_chat(
    resources: &ServerContext,
    asker: PostAthlete,
    envelope: &TurnEnvelope,
    chat: &ChatReach<'_>,
) {
    let resolver = config_adapter_resolver(
        Arc::clone(&resources.common.repos),
        Arc::clone(&resources.mcp.channel_adapters),
    );
    let adapter = resolver
        .resolve(chat.channel_tenant, chat.channel, chat.channel_type)
        .await
        .map(|(adapter, _config)| adapter);
    let session_id = ledger_session(resources, chat).await;
    let delivered = match adapter.as_ref() {
        Some(adapter) => {
            sent_privately(
                resources,
                asker.user_id,
                envelope,
                chat,
                (adapter, session_id.as_deref()),
            )
            .await
        }
        None => false,
    };
    if delivered {
        info!(
            channel = chat.channel,
            "answer privately: sent to the asker alone on the chat"
        );
        return;
    }
    push_in_app(resources, asker, envelope).await;
    if let Some(adapter) = adapter.as_ref() {
        note_in_room(resources, envelope, chat, (adapter, session_id.as_deref())).await;
    }
}

/// Whether the reply `envelope` stored reached its asker `asker` privately
/// on the chat, every part of it, through the private reply alone: never
/// addressed to the room, never queued for a retry. `sender` is the chat's
/// adapter and the asker's session there, whose ledger records each part.
pub(crate) async fn sent_privately(
    resources: &ServerContext,
    asker: Uuid,
    envelope: &TurnEnvelope,
    chat: &ChatReach<'_>,
    sender: (&Arc<dyn MessagingChannel>, Option<&str>),
) -> bool {
    if !may_send_on_chat(resources, asker, envelope, chat).await {
        return false;
    }
    let rendered = render_reply(
        &messaging_render_profile(chat.channel_type, &envelope.locale).render,
        &envelope.assistant,
        envelope.answered_by.as_deref(),
        &resources.mcp.messaging_strings_registry,
        &envelope.locale,
    );
    if rendered.is_empty() {
        return false;
    }
    sent_every_part(resources, envelope, chat, sender, rendered.into_messages()).await
}

/// Whether the stored reply may go to the asker on the chat: never a
/// members-only answer as a Slack ephemeral, which is read in the room's
/// channel, and never one their transcript withholds from them now.
async fn may_send_on_chat(
    resources: &ServerContext,
    asker: Uuid,
    envelope: &TurnEnvelope,
    chat: &ChatReach<'_>,
) -> bool {
    if never_an_ephemeral(
        chat.channel_type,
        &envelope.assistant.message.ai_consent_sources,
    ) {
        info!("answer privately: a members-only answer is never a Slack ephemeral; delivered in the app");
        return false;
    }
    if withheld_from(resources, asker, envelope).await {
        info!(
            "answer privately: the asker may not read the reply now; nothing is sent on the chat"
        );
        return false;
    }
    true
}

/// Whether a reply drawn from `sources` stays off `channel_type`'s private
/// reply: Slack's is an ephemeral read inside the room's own channel, so an
/// answer naming data a provider keeps to Dravr's members never becomes one.
///
/// A messaging group chat's own turn is never served such data
/// (`ai_scope::for_group_chat`), so a reply it stored names none; an answer
/// written in Home for a question asked from the chat can.
fn never_an_ephemeral(channel_type: ChannelType, sources: &[String]) -> bool {
    channel_type == ChannelType::Slack && ai_scope::names_members_only(sources)
}

/// Whether every one of `parts` reached the asker through the private reply;
/// the first that did not stops the rest.
async fn sent_every_part(
    resources: &ServerContext,
    envelope: &TurnEnvelope,
    chat: &ChatReach<'_>,
    (adapter, session_id): (&Arc<dyn MessagingChannel>, Option<&str>),
    parts: Vec<MessageContent>,
) -> bool {
    for content in parts {
        let sent = send_private_channel_response(
            resources,
            chat.channel_tenant,
            chat.channel,
            adapter,
            chat.message(content, envelope),
            chat.sender_channel_id,
            session_id.map(|session_id| ledger(resources, chat, session_id)),
        )
        .await;
        if !sent {
            warn!(channel = chat.channel, "answer privately: a part of the private reply did not arrive; delivered in the app");
            return false;
        }
    }
    true
}

/// Whether the asker's transcript withholds the reply from them now, by the
/// one per-reader rule, read under the tenant the conversation holding it is
/// stored under: their own for Home and the lane, the bot's for their copy
/// of a group chat. Undecided reads as withheld (logged).
async fn withheld_from(resources: &ServerContext, asker: Uuid, envelope: &TurnEnvelope) -> bool {
    let repos = &resources.common.repos;
    let conversation = &envelope.conversation;
    let decided: AppResult<bool> = async {
        let tenant = TenantId::parse_str(&conversation.tenant_id)?;
        let keys = screen_reads(repos, TranscriptRoom::of(conversation), asker, tenant).await?;
        repos
            .chat
            .message_withheld(
                &conversation.id,
                &asker.to_string(),
                tenant,
                &envelope.assistant.message.id,
                ReadableReads {
                    keys: &keys,
                    author: Some(asker),
                },
            )
            .await
    }
    .await;
    decided.unwrap_or_else(|e| {
        warn!(error = %e, "answer privately: whether the asker may read the reply could not be decided; it stays in the app");
        true
    })
}

/// Push the asker that the answer landed in their app thread: who wrote,
/// never what.
pub(crate) async fn push_in_app(
    resources: &ServerContext,
    asker: PostAthlete,
    envelope: &TurnEnvelope,
) {
    // The push reads the stored reply as a landed post's; a pointer shows
    // nothing of it.
    let reply = PostedReply {
        assistant: envelope.assistant.clone(),
        answered_by: envelope.answered_by.clone(),
    };
    push_landed_post(
        resources,
        asker,
        &envelope.conversation.id,
        &reply,
        LandedPush::Pointer,
    )
    .await;
}

/// Tell the room the answer is in the app. A catalogue with no text for the
/// line sends nothing (logged).
async fn note_in_room(
    resources: &ServerContext,
    envelope: &TurnEnvelope,
    chat: &ChatReach<'_>,
    (adapter, session_id): (&Arc<dyn MessagingChannel>, Option<&str>),
) {
    let body = resources
        .mcp
        .messaging_strings_registry
        .get(KEY_PRIVATELY_APP_FALLBACK, &envelope.locale);
    if body.trim().is_empty() {
        warn!("answer privately: the app-fallback line has no text in the catalogue; the room hears nothing");
        return;
    }
    send_channel_response(
        resources,
        chat.channel_tenant,
        chat.channel,
        adapter,
        chat.message(MessageContent::Text { body }, envelope),
        session_id.map(|session_id| ledger(resources, chat, session_id)),
    )
    .await;
}

/// The asker's session on the chat, whose ledger records what is sent there;
/// `None` (logged when unreadable) sends with no ledger row.
async fn ledger_session(resources: &ServerContext, chat: &ChatReach<'_>) -> Option<String> {
    let session = resources
        .common
        .repos
        .messaging
        .get_session_by_channel_identity(
            chat.channel_tenant,
            chat.channel,
            chat.sender_channel_id,
            Some(chat.room_chat_id),
        )
        .await;
    match session {
        Ok(session) => session
            .as_ref()
            .and_then(|session| session.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        Err(e) => {
            warn!(error = %e, "answer privately: the asker's chat session could not be read; the sends are not ledgered");
            None
        }
    }
}

/// What a send on the chat writes to the ledger of the asker's session
/// `session_id`: no chat row is pointed at. What is sent privately is
/// recorded, not rated: it reaches the asker outside the room the session
/// keeps, and a private answer's reply is stored in Home, not in that session.
fn ledger(
    resources: &ServerContext,
    chat: &ChatReach<'_>,
    session_id: &str,
) -> OutboundPersistSpec {
    OutboundPersistSpec {
        db: Arc::clone(&resources.common.repos.messaging),
        session_tenant_id: chat.channel_tenant,
        session_id: session_id.to_owned(),
        chat_message_id: None,
    }
}

#[cfg(all(test, feature = "provider-garmin"))]
mod tests {
    use super::*;

    /// Every channel a group chat can be on.
    const CHANNELS: [ChannelType; 5] = [
        ChannelType::Telegram,
        ChannelType::Discord,
        ChannelType::WhatsApp,
        ChannelType::Messenger,
        ChannelType::Slack,
    ];

    /// On Slack alone, whose private reply is read in the room's channel, an
    /// answer naming data Garmin keeps to Dravr's members stays in the app,
    /// as an answer asked privately and a held room reply alike
    /// (carnet#2048, Phil's answer 5). Every other channel's private reply
    /// is a direct chat, and an answer naming no such data goes anywhere.
    #[test]
    fn only_slack_keeps_a_members_only_answer_off_its_private_reply() {
        let garmin = vec!["garmin".to_owned()];
        assert!(
            ai_scope::names_members_only(&garmin),
            "test setup bug: Garmin is not a members-only source in this build"
        );
        for channel_type in CHANNELS {
            assert_eq!(
                never_an_ephemeral(channel_type, &garmin),
                channel_type == ChannelType::Slack,
                "bug: a Garmin answer on {channel_type:?} is decided as if it were not"
            );
            assert!(
                !never_an_ephemeral(channel_type, &[]),
                "bug: an answer naming no members-only data is kept off {channel_type:?}"
            );
        }
    }
}
