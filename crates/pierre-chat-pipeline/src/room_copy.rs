// ABOUTME: A stored reply carried to its group's room history and connected chat, once each, whichever run gets that far
// ABOUTME: The run that writes the room entry is the one that posts; a run resuming a cut turn replays it from the stored row
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The group's copies of a reply (carnet#2140).
//!
//! A reply to a member's own post in a group's thread is stored on their
//! thread first, then copied into the group's room history, then posted into
//! the chat the group is connected to. A run can be cut or die between any
//! two of those steps.
//!
//! - **One task.** On a recorded turn the two copies are made by a task of
//!   their own ([`RecordedTurn::reply_stored`]), so a turn dropped after its
//!   reply is stored neither parts them nor cuts the post.
//! - **One poster.** A chat row is copied into the room under one id, so
//!   exactly one run writes the entry, and only that run posts. A run that
//!   died between the two leaves the chat without the reply: a reply posted
//!   twice is worse than one kept in the app, as for the question
//!   (carnet#2136).
//! - **Replayed from the row.** A run that takes the turn over finds the
//!   reply under the id the turn stores it as
//!   ([`ConversationTurnId::reply_id`](pierre_core::models::ConversationTurnId::reply_id))
//!   and copies it ([`copy_stored_reply`]): never the thread's latest row,
//!   which may be a notice or a post of the platform's own.
//! - **The platform's own replies stay out of the chat.** A walk's wrap-up or
//!   a scope refusal is in the room's history like any reply, and is never
//!   posted into the connected chat, whichever run copies it: its row says the
//!   platform wrote it ([`DETERMINISTIC_FINISH_REASON`]).
//!
//! [`RecordedTurn::reply_stored`]: crate::hooks::RecordedTurn::reply_stored

use pierre_core::errors::AppResult;
use pierre_core::models::groups::{NewGroupTranscriptEntry, TranscriptOrigin, TranscriptSpeaker};
use pierre_core::models::{CarriedRead, TenantId, TurnOrigin};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::database::{ConversationRecord, MessageRecord};
use pierre_database::repositories::CoachingGroupRepository;
use pierre_providers::ai_scope;
use tracing::info;

use crate::context::ChatPipelineContext;
use crate::hooks::{PipelineHooks, ReplyCopies};
use crate::room_relay;
use crate::stages::deterministic_reply::DETERMINISTIC_FINISH_REASON;
use crate::surface_profile::SurfaceId;

/// Fan a just-persisted user/assistant row out to the group's shared room
/// transcript when the conversation is group-bound. The entry carries the
/// row's stamp (carnet#769), so a room reader is held to the same terms as a
/// reader of the row itself.
///
/// The entry records every read the row was stored with, `carried`, as what
/// it carries (carnet#1511 call 19).
///
/// The entry is attributed to the conversation's member (`user_id`) for both
/// speakers: an agent row is the reply that member received, so consent
/// withholding hides the pair together. Shared with the turn service, which
/// fans out a room-visible slash-command turn the same way, so a plan posted
/// with `/plan share` is in the room history a later turn reads.
///
/// Returns whether this call wrote the entry: `false` when the row was already
/// copied, for a non-group conversation, and for a member who may no longer
/// read the group, whose thread keeps its row and whose room gets none
/// (carnet#2195).
///
/// # Errors
///
/// Returns database errors from the membership read and the transcript
/// append — the room transcript is turn persistence, and a silently missing
/// row would replay as a hole in every member's shared view.
pub(crate) async fn fan_out_to_group_transcript(
    groups: &dyn CoachingGroupRepository,
    conversation: &ConversationRecord,
    tenant_id: TenantId,
    user_id: &str,
    speaker: TranscriptSpeaker,
    (message, carried): (&MessageRecord, &[CarriedRead]),
) -> AppResult<bool> {
    let Some(group_id) = conversation.group_id.as_deref() else {
        return Ok(false);
    };
    let author = parse_uuid(user_id)?;
    if !groups
        .admits_member_or_coach(group_id, author, tenant_id)
        .await?
    {
        info!(group_id, message_id = %message.id, "the author may not read this group; the row stays in their own thread");
        return Ok(false);
    }
    let tenant_str = tenant_id.to_string();
    // The reads the row was stored with: the entry records them, so it is
    // read by its own record whatever becomes of the row (carnet#1511 call
    // 19).
    let entry = NewGroupTranscriptEntry {
        group_id,
        tenant_id: &tenant_str,
        author_user_id: author,
        speaker,
        content: &message.content,
        source_conversation_id: Some(&conversation.id),
        source_message_id: Some(&message.id),
        origin: TranscriptOrigin::of_thread_channel(&conversation.channel_type),
        transport_policy: message.transport_policy,
        carried,
    };
    groups.append_transcript_entry(&entry).await
}

/// A stored reply, owning what its copies need, so they outlive the turn.
struct RoomCopy {
    surface: SurfaceId,
    conversation: ConversationRecord,
    tenant_id: TenantId,
    user_id: String,
    message: MessageRecord,
    /// The member reads the row was stored with.
    reads: Vec<CarriedRead>,
    /// Whether it was drawn from data kept to Dravr's members, which no chat
    /// is posted (carnet#1170).
    members_only: bool,
}

impl RoomCopy {
    /// Write the reply's room entry and, when this call is the one that wrote
    /// it, post the reply into the group's connected chat, unless the platform
    /// wrote it.
    async fn deliver(self, ctx: ChatPipelineContext) -> AppResult<()> {
        let written = fan_out_to_group_transcript(
            ctx.repos.groups.as_ref(),
            &self.conversation,
            self.tenant_id,
            &self.user_id,
            TranscriptSpeaker::Coach,
            (&self.message, &self.reads),
        )
        .await?;
        if !written {
            info!(message_id = %self.message.id, "this run wrote no room entry for the reply; it does not post it");
            return Ok(());
        }
        if self.message.finish_reason.as_deref() == Some(DETERMINISTIC_FINISH_REASON) {
            return Ok(());
        }
        // The reply to an app post in a group connected to a chat follows
        // that post into the chat, when the room may read it (carnet#1683).
        room_relay::relay_reply(
            &ctx,
            self.surface,
            (TurnOrigin::Athlete, self.members_only),
            &self.conversation,
            (&self.user_id, &self.message.id),
            &self.message.content,
        )
        .await;
        Ok(())
    }
}

/// Copy the reply the running turn just stored, `message` carrying `reads`,
/// into its group's room and connected chat.
///
/// Nothing in a thread bound to no group. Called for a reply to something
/// the athlete sent; a post the platform made on its own initiative is the
/// athlete's own coaching, which no room asked for. What the turn was drawn
/// from is read here, on the turn's own task, before the copies leave it.
///
/// # Errors
///
/// As [`fan_out_to_group_transcript`]; a chat that refuses the post is logged.
pub(crate) async fn copy_reply(
    ctx: &ChatPipelineContext,
    hooks: &PipelineHooks<'_>,
    surface: SurfaceId,
    conversation: &ConversationRecord,
    (tenant_id, user_id): (TenantId, &str),
    (message, reads): (&MessageRecord, &[CarriedRead]),
) -> AppResult<()> {
    if conversation.group_id.is_none() {
        return Ok(());
    }
    let copy = RoomCopy {
        surface,
        conversation: conversation.clone(),
        tenant_id,
        user_id: user_id.to_owned(),
        message: message.clone(),
        reads: reads.to_vec(),
        members_only: ai_scope::derived_members_only(),
    };
    let copies: ReplyCopies = Box::pin(copy.deliver(ctx.clone()));
    match hooks.recorded {
        Some(turn) => turn.reply_stored(copies).await,
        None => copies.await,
    }
}

/// Copy the reply an earlier run of a turn stored as `reply_id`, when one did,
/// into its group's room and connected chat, as that run would have.
///
/// Returns whether the turn has that reply. Run again it writes and posts
/// nothing twice. What the reply carries is read from its row, since the turn
/// that drew it is gone: its member reads, and whether it was drawn from data
/// kept to Dravr's members. A row kept to Dravr's own apps counts as that too:
/// not every such read names its source on the row, and a reply kept in the
/// app is better than one the chat should not have had.
///
/// # Errors
///
/// Returns database errors from the reads and from the transcript append.
pub async fn copy_stored_reply(
    ctx: &ChatPipelineContext,
    surface: SurfaceId,
    conversation: &ConversationRecord,
    (tenant_id, user_id): (TenantId, &str),
    reply_id: &str,
) -> AppResult<bool> {
    let chat = ctx.repos.chat.as_ref();
    let Some(message) = chat
        .get_message(&conversation.id, user_id, tenant_id, reply_id)
        .await?
    else {
        return Ok(false);
    };
    if conversation.group_id.is_none() {
        return Ok(true);
    }
    let reads = chat
        .list_message_reads(&conversation.id, user_id, tenant_id, reply_id)
        .await?
        .iter()
        .filter_map(|key| CarriedRead::from_key(key))
        .collect();
    let members_only = message.transport_policy.is_first_party_only()
        || ai_scope::names_members_only(&message.ai_consent_sources);
    RoomCopy {
        surface,
        conversation: conversation.clone(),
        tenant_id,
        user_id: user_id.to_owned(),
        message,
        reads,
        members_only,
    }
    .deliver(ctx.clone())
    .await?;
    Ok(true)
}
