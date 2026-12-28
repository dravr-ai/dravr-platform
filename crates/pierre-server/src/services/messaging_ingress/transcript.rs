// ABOUTME: Ambient group-chatter capture into the shared group transcript read model
// ABOUTME: The one path unaddressed room messages take into the surface-neutral room view
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::transport::TransportPolicy;
use std::sync::Arc;

use tracing::{info, warn};
use uuid::Uuid;

use super::{content_body_text, ResolvedSession};
use crate::mcp::resources::ServerContext;
use pierre_core::models::groups::{NewGroupTranscriptEntry, TranscriptOrigin, TranscriptSpeaker};
use pierre_core::models::messaging::IncomingMessage;
use pierre_core::models::{ConversationRecord, TenantId};

/// Append an ambient (unaddressed) group message to the group's shared room
/// transcript.
///
/// Ambient chatter never runs a turn, so the chat-pipeline fan-out that
/// records addressed messages never sees it — this is its one path into the
/// surface-neutral read model that web and mobile members (and the ambient
/// prompt block) read. Best-effort like the surrounding capture: no reply
/// was owed on this message, so a failure is a transcript gap, not a
/// dropped answer.
///
/// Someone who left the group and still writes in its chat has nothing
/// recorded: the room is its members' (carnet#2195).
pub(super) async fn append_ambient_transcript_entry(
    resources: &Arc<ServerContext>,
    tenant_id: TenantId,
    session: &ResolvedSession,
    message: &IncomingMessage,
) {
    let Some(body) = content_body_text(&message.content).filter(|b| !b.is_empty()) else {
        return;
    };
    let Some(conversation) = ambient_conversation(resources, tenant_id, session).await else {
        return;
    };
    let Some(group_id) = conversation.group_id.as_deref() else {
        return;
    };
    let Ok(author_user_id) = Uuid::parse_str(&session.user_id) else {
        warn!(
            conversation_id = %session.conversation,
            "ambient transcript append: session user id is not a UUID; room entry lost"
        );
        return;
    };
    if !author_admitted(resources, group_id, author_user_id, tenant_id).await {
        return;
    }
    let tenant_str = tenant_id.to_string();
    let entry = NewGroupTranscriptEntry {
        group_id,
        tenant_id: &tenant_str,
        author_user_id,
        speaker: TranscriptSpeaker::Member,
        content: &body,
        source_conversation_id: None,
        source_message_id: Some(&message.channel_message_id),
        // A member's own words in the room, derived from no provider data
        // and drawn from no other member's.
        origin: TranscriptOrigin::of_thread_channel(&conversation.channel_type),
        transport_policy: TransportPolicy::AnyTransport,
        carried: &[],
    };
    if let Err(e) = resources
        .common
        .repos
        .groups
        .append_transcript_entry(&entry)
        .await
    {
        warn!(
            error = %e,
            group_id = %group_id,
            "ambient transcript append failed; room entry lost"
        );
    }
}

/// The conversation an ambient message arrived in, `None` when it is gone or
/// cannot be read.
async fn ambient_conversation(
    resources: &ServerContext,
    tenant_id: TenantId,
    session: &ResolvedSession,
) -> Option<ConversationRecord> {
    resources
        .common
        .repos
        .chat
        .get_conversation(&session.conversation, &session.user_id, tenant_id)
        .await
        .unwrap_or_else(|e| {
            warn!(
                error = %e,
                conversation_id = %session.conversation,
                "ambient transcript append: conversation lookup failed; room entry lost"
            );
            None
        })
}

/// Whether the author is in the group's room, as a live member or its coach.
/// A lookup that fails admits nobody.
async fn author_admitted(
    resources: &ServerContext,
    group_id: &str,
    author_user_id: Uuid,
    tenant_id: TenantId,
) -> bool {
    match resources
        .common
        .repos
        .groups
        .admits_member_or_coach(group_id, author_user_id, tenant_id)
        .await
    {
        Ok(true) => true,
        Ok(false) => {
            info!(
                group_id = %group_id,
                "ambient transcript append: the author may not read this group; nothing enters its room"
            );
            false
        }
        Err(e) => {
            warn!(
                error = %e,
                group_id = %group_id,
                "ambient transcript append: membership lookup failed; room entry lost"
            );
            false
        }
    }
}
