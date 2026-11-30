// ABOUTME: The group respond-mode gate: which room messages are ambient chatter the agent stays out of
// ABOUTME: A mentions-mode room answers only what addresses the bot, a slash command, or a member mid-walk; the rest is captured silently
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use pierre_core::models::groups::GroupRespondMode;
use pierre_core::models::messaging::IncomingMessage;
use pierre_core::models::TenantId;
use pierre_database::backends::MessagingRepository;
use pierre_middleware::redaction::mask_recipient;
use tracing::{debug, warn};

use super::content::{content_body_text, content_type_label};
use super::session::{self, resolve_linked_session, ChannelChatRef};
use super::{
    door_activity, emit_message_received, emit_messaging_intent, store_inbound_message, transcript,
    PersistOutcome,
};
use crate::mcp::resources::ServerContext;

/// Resolve the respond mode of the coaching group bound to a channel chat.
///
/// No chat id, no group binding, or a lookup failure all resolve to
/// [`GroupRespondMode::All`] — the pre-feature behavior — so a transient DB
/// error can only ever make the agent chattier, never mute it.
async fn channel_group_respond_mode(
    resources: &ServerContext,
    tenant_id: TenantId,
    channel: &str,
    conversation_id: Option<&str>,
) -> GroupRespondMode {
    let Some(chat_id) = conversation_id.filter(|c| !c.is_empty()) else {
        return GroupRespondMode::All;
    };
    match resources
        .common
        .repos
        .groups
        .get_group_by_channel(tenant_id, channel, chat_id)
        .await
    {
        Ok(Some(group)) => group.respond_mode,
        Ok(None) => GroupRespondMode::All,
        Err(e) => {
            warn!(
                error = %e,
                channel = %channel,
                "respond-mode lookup failed; answering (fail-open to pre-feature behavior)"
            );
            GroupRespondMode::All
        }
    }
}

/// `true` when this inbound is ambient room conversation the agent must not
/// answer: a group-chat message in a mentions-mode group that neither
/// addresses the bot nor invokes a slash command.
pub(super) async fn is_ambient_group_message(
    resources: &ServerContext,
    tenant_id: TenantId,
    channel: &str,
    message: &IncomingMessage,
) -> bool {
    if message.is_direct_message || message.addressed_to_bot {
        return false;
    }
    // Slash commands stay live unaddressed — `/group respond all` must work
    // without a mention, or the owner could never leave mentions mode from
    // inside the chat. Their replies are already delivered privately in
    // shared rooms, so honoring them adds no room noise.
    if content_body_text(&message.content).is_some_and(|t| t.trim_start().starts_with('/')) {
        return false;
    }
    if channel_group_respond_mode(
        resources,
        tenant_id,
        channel,
        message.conversation_id.as_deref(),
    )
    .await
        != GroupRespondMode::Mentions
    {
        return false;
    }
    // A member mid guided walk answers the agent's question unaddressed — an
    // interview that demanded an @-mention per answer would shed its athlete
    // by question two. Only the walker is exempted: the lookup resolves the
    // SENDER's own room session (rooms are per-member), so everyone else's
    // unaddressed chatter stays silently captured.
    !session::sender_room_walk_is_active(
        resources,
        tenant_id,
        channel,
        &message.sender_id,
        message.conversation_id.as_deref(),
    )
    .await
}

/// Silently capture an ambient group message for the room transcript.
///
/// Mirrors the normal path's session resolution (auto-enrolling the sender
/// in the bound group) and inbound store, but sends NOTHING outbound and
/// never dispatches to the LLM. Senders who cannot resolve — unlinked,
/// pending, suspended, rate-limited, no session — are dropped silently: in
/// mentions mode the bot must not inject prompts into a busy human room.
/// The stored row later surfaces in the ambient transcript injected into
/// addressed group turns.
pub(super) async fn handle_ambient_group_message(
    resources: &Arc<ServerContext>,
    channel: &str,
    tenant_id: TenantId,
    message: &IncomingMessage,
) -> Result<PersistOutcome, ()> {
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();

    let Ok(auth_result) = resources
        .auth
        .auth_middleware
        .authenticate_channel(tenant_id, channel, &message.sender_id)
        .await
    else {
        debug!(
            sender_id = %message.sender_id,
            channel = %channel,
            "ambient group message from unresolvable sender; dropped silently"
        );
        return Ok(PersistOutcome::HandledNotStored);
    };

    let user_tenant_id = auth_result
        .active_tenant_id
        .map_or(tenant_id, TenantId::from_uuid);
    let chat_ref = ChannelChatRef {
        chat_id: message.conversation_id.as_deref(),
        chat_title: message.chat_title.as_deref(),
    };
    let session = match resolve_linked_session(
        resources,
        tenant_id,
        user_tenant_id,
        channel,
        &message.sender_id,
        chat_ref,
        message.is_direct_message,
    )
    .await
    {
        Ok(Some(session)) => session,
        Ok(None) => return Ok(PersistOutcome::HandledNotStored),
        Err(e) => {
            // Warn, not error: no user-visible reply was owed on this turn,
            // so this is a transcript gap rather than a dropped answer.
            warn!(
                error = %e,
                sender_id = %mask_recipient(&message.sender_id),
                channel = %channel,
                "ambient group message: session resolution failed; transcript row lost"
            );
            return Ok(PersistOutcome::HandledNotStored);
        }
    };

    // Group sessions live under the channel/bot tenant (`tenant_id` here) —
    // same rule as the dispatching path's `session_tenant_id`.
    if store_inbound_message(db, tenant_id, &session, channel, message)
        .await
        .is_err()
    {
        return Ok(PersistOutcome::HandledNotStored);
    }

    transcript::append_ambient_transcript_entry(resources, tenant_id, &session, message).await;
    door_activity::record(
        resources,
        door_activity::ChatSender {
            user_id: auth_result.user_id,
            user_tenant_id,
            session_tenant_id: tenant_id,
            conversation: &session.conversation,
        },
        message,
    )
    .await;

    emit_message_received(
        &session.user_id,
        tenant_id,
        channel,
        content_type_label(&message.content),
    );
    emit_messaging_intent(&session.user_id, tenant_id, channel, "ambient_group");
    Ok(PersistOutcome::StoredNoDispatch)
}
