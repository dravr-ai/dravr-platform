// ABOUTME: Conversation and message persistence stages — create, verify ownership, append, retrieve
// ABOUTME: Single entry point both routes/chat and messaging_ingress use to open a new conversation
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Conversation and message persistence.
//!
//! Four responsibilities:
//!
//! 1. Create conversation — validates the model selection against the
//!    `PIERRE_LLM_CHAIN` head's model, persists the new conversation record.
//! 2. Persist user message — verifies conversation ownership (tenant +
//!    user), persists the user turn before LLM dispatch (crash-safe: a
//!    server failure mid-dispatch still leaves the user's question visible
//!    on reload).
//! 3. Get conversation history — retrieves the recent messages for the
//!    conversation, ordered oldest-first, for LLM context assembly. Slash
//!    command rows are left out here: they are transcript, never prompt.
//! 4. Persist assistant response — appends the LLM reply with full
//!    token usage and model metadata, then re-reads the conversation
//!    record so the caller can access updated `updated_at` / `summary`
//!    fields.
//! 5. Resolve a platform-composed turn — the same ownership check with no
//!    write at all, for a prompt the athlete did not send. See
//!    [`resolve_platform_turn`] and [`TurnOrigin`].
//!
//! Both message writers also fan the row out to the group's shared room
//! transcript (`group_transcript_entries`) when the conversation is
//! group-bound, so every surface's group turns land in one queryable,
//! consent-gated room view. The user-message writer advances the
//! participant's read marker past their own row, so an athlete's own message
//! never counts as unread for them, on every surface. The reply writer does
//! the same on a messaging channel, where the reply is read as it is
//! delivered, and leaves it to Dravr's own apps, which advance the marker
//! once the reply is on screen ([`app_reports_reading`]).
//!
//! A reply the platform posted on its own initiative ([`TurnOrigin::Platform`])
//! is the exception to both: nobody was in front of it when it landed, so it
//! stays unread until the athlete opens the thread, and it is one athlete's
//! own coaching, never a room's.

use pierre_core::transport::{Transport, TransportPolicy};
use pierre_database::database::repositories::ChatRepository;
use pierre_database::database::{ConversationRecord, MessageRecord};
use pierre_database::repositories::{CoachingGroupRepository, MemberReplay};
use pierre_providers::ai_scope;

use crate::hooks::{PipelineHooks, RecordedTurn};

mod replayable;
use super::plan_block::append_block;
use crate::turn::{TurnInput, UserMessageResult};
use crate::turn_stop::{markers, question_blocks};
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::groups::{NewGroupTranscriptEntry, TranscriptOrigin, TranscriptSpeaker};
use pierre_core::models::{
    AddMessageParams, AnswerTo, AskedPrivately, CarriedRead, CarriedReads, PersistedReplyBlock,
    RoomQuote, TenantId, TurnOrigin,
};
use pierre_core::uuid_utils::parse_uuid;
pub(crate) use replayable::{retain_a2a_blocks, retain_replayable};
use tracing::warn;
use uuid::Uuid;

/// Advance the participant's read marker past a row they just wrote or were
/// just shown. Best-effort: the row is already durable, and a marker that
/// failed to move costs one spurious unread badge, not the turn.
async fn advance_read_marker(
    database: &dyn ChatRepository,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    message_id: &str,
) {
    match database
        .mark_conversation_read(conversation_id, user_id, tenant_id, Some(message_id))
        .await
    {
        Ok(true) => {}
        Ok(false) => warn!(
            conversation_id,
            message_id, "read marker did not advance: the row is not visible to its own writer"
        ),
        Err(e) => {
            warn!(error = %e, conversation_id, "read marker could not advance after the turn");
        }
    }
}

/// Whether the turn is served to one of Dravr's own apps, which advance the
/// read marker themselves when a reply is on the athlete's screen: both the
/// web and the mobile thread mark it read as it lands while the athlete looks
/// at it, and not while the tab is hidden or the phone locked.
///
/// Read from the transport the turn declared ([`ai_scope::serve_over`]). A
/// reply written outside any turn — a stop or a failure notice, which the
/// athlete triggered from the thread — declares none.
fn app_reports_reading() -> bool {
    ai_scope::declared_transport().is_some_and(Transport::is_app_session)
}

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
/// withholding hides the pair together. Non-group conversations append
/// nothing. Shared with the turn service, which fans out a room-visible
/// slash-command turn the same way, so a plan posted with `/plan share` is
/// in the room history a later turn reads.
///
/// # Errors
///
/// Returns database errors from the transcript append — the room transcript
/// is turn persistence, and a silently missing row would replay as a hole in
/// every member's shared view.
pub(crate) async fn fan_out_to_group_transcript(
    groups: &dyn CoachingGroupRepository,
    conversation: &ConversationRecord,
    tenant_id: TenantId,
    user_id: &str,
    speaker: TranscriptSpeaker,
    (message, carried): (&MessageRecord, &[CarriedRead]),
) -> AppResult<()> {
    let Some(group_id) = conversation.group_id.as_deref() else {
        return Ok(());
    };
    let tenant_str = tenant_id.to_string();
    // The reads the row was stored with: the entry records them, so it is
    // read by its own record whatever becomes of the row (carnet#1511 call
    // 19).
    let entry = NewGroupTranscriptEntry {
        group_id,
        tenant_id: &tenant_str,
        author_user_id: parse_uuid(user_id)?,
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

/// Verify conversation ownership and persist the user message.
///
/// Business rules:
/// - Conversation must exist and belong to the user/tenant
/// - Message is persisted before LLM dispatch (crash-safe)
/// - The row takes the turn's id, and its room copy the row's, so a run that
///   resumes a turn cut on the way through writes neither again (carnet#2136)
/// - The room words the message quotes ride its own row, stamped no less
///   strictly than they are (carnet#1249), and the row and the turn name the
///   athlete who wrote them (carnet#1174)
/// - Group-bound conversations fan the row out to the shared room transcript
/// - Returns both message and conversation (for model/prompt access in LLM step)
///
/// # Errors
///
/// Returns `AppError::NotFound` if the conversation does not exist or
/// belongs to another user. Returns database errors on message persistence
/// failure.
pub async fn persist_user_message(
    database: &dyn ChatRepository,
    groups: &dyn CoachingGroupRepository,
    input: &TurnInput,
    channel: &str,
) -> AppResult<UserMessageResult> {
    let conversation_id = input.conversation_id.as_str();
    let user_id = input.user_id.as_str();
    let tenant_id = input.conversation_tenant_id;
    // Verify ownership and get conversation details
    let conversation = database
        .get_conversation(conversation_id, user_id, tenant_id)
        .await?
        .ok_or_else(|| AppError::not_found("Conversation not found"))?;

    // Persist user message before LLM dispatch. The row names its author:
    // `chat_messages` has no such column, and a stop request has to tell the
    // caller's own question from another participant's. A quote rides the
    // same rail, so every prompt that replays the row reads it, and none that
    // withholds the row can.
    let blocks = question_blocks(user_id, input.quote.as_ref());
    // The athlete's own words, derived from no provider data; a quote carries
    // the stamp of the room entry it copies, and the row may go only where
    // both may.
    let own = TransportPolicy::AnyTransport;
    let transport_policy = input
        .quote
        .as_ref()
        .map_or(own, |quote| own.strictest(quote.transport_policy));
    // A quote is the athlete's room words, read by the coach in their thread
    // about her through the coach's view, else through the room's peer
    // view: the row carrying them carries that read, and so does whatever
    // the turn derives from them (carnet#1174, carnet#1511 call 19).
    let quoted = input
        .quote
        .as_ref()
        .map(|quote| quote_read(&conversation, user_id, quote))
        .transpose()?;
    if let Some(read) = &quoted {
        ai_scope::note_member_read(read.clone());
    }
    let user_msg_params = AddMessageParams {
        tenant_id,
        conversation_id,
        user_id,
        role: "user",
        content: &input.content,
        token_count: None,
        finish_reason: None,
        prompt_tokens: None,
        model: None,
        content_blocks: blocks.as_deref(),
        transport_policy,
        channel_type: Some(channel),
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &[],
    };
    let carried = CarriedReads::made_here(quoted.clone());
    let message = database
        .add_question(&input.turn_id.to_string(), &user_msg_params, &carried)
        .await?;
    advance_read_marker(database, conversation_id, user_id, tenant_id, &message.id).await;

    fan_out_to_group_transcript(
        groups,
        &conversation,
        tenant_id,
        user_id,
        TranscriptSpeaker::Member,
        (&message, quoted.as_slice()),
    )
    .await?;

    Ok(UserMessageResult {
        message,
        conversation,
    })
}

/// Load the question an earlier run of this turn stored, for a run that
/// resumes it (carnet#1352).
///
/// Only once that run recorded it: a turn cut before then comes back through
/// [`persist_user_message`], which repeats safely.
///
/// The same ownership check [`persist_user_message`] makes, and nothing
/// written: the row, its read marker and its group transcript copy all landed
/// with the first run. The read a quote carries is noted again, since this run
/// draws on those room words exactly as the first one did.
///
/// # Errors
///
/// Returns `AppError::NotFound` when the conversation does not exist, the
/// user is not a participant, or the conversation holds no such row, and
/// database errors on a failed read.
pub async fn load_stored_question(
    database: &dyn ChatRepository,
    input: &TurnInput,
    message_id: &str,
) -> AppResult<UserMessageResult> {
    let conversation_id = input.conversation_id.as_str();
    let user_id = input.user_id.as_str();
    let tenant_id = input.conversation_tenant_id;
    let conversation = database
        .get_conversation(conversation_id, user_id, tenant_id)
        .await?
        .ok_or_else(|| AppError::not_found("Conversation not found"))?;
    let message = database
        .get_message(conversation_id, user_id, tenant_id, message_id)
        .await?
        .ok_or_else(|| AppError::not_found("The turn's stored question"))?;
    if let Some(quote) = input.quote.as_ref() {
        ai_scope::note_member_read(quote_read(&conversation, user_id, quote)?);
    }
    Ok(UserMessageResult {
        message,
        conversation,
    })
}

/// The read a quote of `quote`'s room words makes, in `conversation`, by
/// `sender`: the coach's view of the athlete in a coach's thread about them,
/// else the room's peer view of the conversation's group.
fn quote_read(
    conversation: &ConversationRecord,
    sender: &str,
    quote: &RoomQuote,
) -> AppResult<CarriedRead> {
    let author = parse_uuid(&quote.author_user_id)?;
    Ok(match conversation.subject() {
        Some(subject) => CarriedRead::coach(author, subject.group_id, parse_uuid(sender)?),
        None => CarriedRead::peer(
            author,
            conversation
                .group_id
                .as_deref()
                .map(parse_uuid)
                .transpose()?,
        ),
    })
}

/// Resolve the prompt a turn answers, persisting it only when the athlete sent it.
///
/// An athlete's message is written before dispatch, so a crash mid-turn still
/// leaves their question on the thread. The LLM health gate runs after this
/// write for the same reason: a turn refused while the provider is down keeps
/// the sender's words on file (carnet#1362). A platform-composed prompt is not
/// theirs to write: the row would be attributed to them in their own thread,
/// advance their read marker past a message they never saw, and fan out to a
/// group room they never posted in. It reaches the model through the history
/// instead — see [`append_platform_prompt`] — and only the reply is persisted,
/// because only the reply is real.
///
/// # Errors
///
/// Returns `AppError::NotFound` when the conversation does not exist or the
/// user is not a participant, on both paths, and database errors on a failed
/// write.
pub async fn resolve_turn_prompt(
    database: &dyn ChatRepository,
    groups: &dyn CoachingGroupRepository,
    input: &TurnInput,
    channel: &str,
) -> AppResult<UserMessageResult> {
    let conversation_id = input.conversation_id.as_str();
    let user_id = input.user_id.as_str();
    let tenant_id = input.conversation_tenant_id;
    let content = input.content.as_str();
    if input.origin.persists_user_row() {
        persist_user_message(database, groups, input, channel).await
    } else {
        resolve_platform_turn(database, conversation_id, user_id, tenant_id, content).await
    }
}

/// Put a platform-composed prompt in front of the model.
///
/// An athlete's message is already the last row of the loaded history, having
/// been written before the load. A platform-composed one was deliberately not
/// written, so it is appended here: the model has to read the question to
/// answer it, and this copy lives only for the length of the turn. A no-op on
/// an athlete turn, whose prompt is already there.
pub fn append_platform_prompt(
    history: &mut Vec<MessageRecord>,
    prompt: &MessageRecord,
    origin: TurnOrigin,
) {
    if !origin.persists_user_row() {
        history.push(prompt.clone());
    }
}

/// Resolve the conversation for a turn the platform composed, writing nothing.
///
/// The athlete-authored path ([`persist_user_message`]) writes the prompt as a
/// `user` row and returns it. A platform-authored turn must not: the row would
/// be attributed to the athlete in their own thread, advance their read marker
/// past a message they never saw, and fan out to a group room they never
/// posted in. So this performs the same ownership check and hands back an
/// unpersisted [`MessageRecord`] carrying the prompt, which the caller appends
/// to the loaded history so the model still reads the question.
///
/// The returned record's `id` is a fresh UUID that matches no row on purpose.
/// Nothing on the turn path writes it: the assistant reply, the verdicts and
/// the background learning all key on the ASSISTANT message id, and the
/// `@handle` rewrite that does read a user-message id is inert here, because a
/// platform-composed prompt never carries a mention.
///
/// # Errors
///
/// Returns `AppError::NotFound` when the conversation does not exist or the
/// user is not a participant — the same refusal the athlete path gives, so a
/// proactive turn cannot answer into a thread its subject cannot read.
pub async fn resolve_platform_turn(
    database: &dyn ChatRepository,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    content: &str,
) -> AppResult<UserMessageResult> {
    let conversation = database
        .get_conversation(conversation_id, user_id, tenant_id)
        .await?
        .ok_or_else(|| AppError::not_found("Conversation not found"))?;

    let message = MessageRecord {
        id: Uuid::new_v4().to_string(),
        conversation_id: conversation_id.to_owned(),
        role: "user".to_owned(),
        content: content.to_owned(),
        token_count: None,
        prompt_tokens: None,
        model: None,
        finish_reason: None,
        content_blocks: None,
        transport_policy: TransportPolicy::AnyTransport,
        created_at: Timestamp::now().to_rfc3339(),
        channel_type: None,
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: Vec::new(),
    };

    Ok(UserMessageResult {
        message,
        conversation,
    })
}

/// Get the per-turn conversation history for LLM context building.
///
/// Returns the most recent `limit` messages in chronological order. The load is
/// bounded (not the full unbounded history) so a long thread doesn't build a
/// thousand-message vector before compaction trims it to the cap; `limit` is
/// derived from the compaction message cap with headroom, and is always
/// `>= max_messages` so the message-count backstop still governs the in-prompt
/// size. Read-only: the full history remains available for the UI and export
/// paths via `get_messages`.
///
/// Slash-command rows never leave this loader: a `/agent` picker or a
/// `/status` listing is the platform talking, and replayed as history it
/// would teach the model to answer in the platform's voice. The rows stay in
/// the transcript the UI reads; only the prompt is blind to them.
/// [`super::prompt_builder`] drops them by the same stamp for any caller that
/// assembles messages from rows it loaded itself.
///
/// Nor does anything before the newest divider: "+" and `/reset` open a new
/// topic inside the personal thread instead of a new thread (carnet#840), and
/// the model starts that topic over exactly as it would a fresh conversation.
/// A compaction summary of an earlier topic falls out with the rows it
/// covers, since a block is spliced only when its last row is in the window.
///
/// Nor does a row about a group member the turn may not read, nor any row at
/// or after the first such row, which restates them, but the turn's own
/// (`replay`, as `history_scope` resolves it; carnet#1174, carnet#1422), nor
/// a row before the replay window or one whose read began outside it
/// (carnet#2041). Those rules are in the statement.
///
/// Nor does a notice (a coach's morning brief, carnet#1937), shown in the
/// transcript but never replayed. That rule is in the statement too, and
/// [`super::prompt_builder`] drops a notice by its stamp as well.
///
/// Nor, in an A2A agent's turn, does a row another surface's turn wrote,
/// the turn's own row aside (`rows_written_off_a2a`, carnet#1966).
///
/// # Errors
///
/// Returns database errors on message retrieval failure.
pub async fn get_conversation_history(
    database: &dyn ChatRepository,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    limit: i64,
    replay: MemberReplay<'_>,
) -> AppResult<Vec<MessageRecord>> {
    let current = replay.current;
    let mut history = database
        .get_recent_prompt_messages(
            conversation_id,
            user_id,
            tenant_id,
            limit,
            ai_scope::readable_policy(),
            replay,
        )
        .await?;
    retain_replayable(&mut history, current);
    Ok(history)
}

/// Every member read the running turn made so far, with how it was made and,
/// for a replayed one, where it began, and the unknown mark it replayed: what
/// a row drawn from it carries beside it, in the one carrier (carnet#1422,
/// carnet#1511 call 19, carnet#2041). None outside a turn.
pub(crate) fn turn_reads() -> CarriedReads {
    ai_scope::current_provenance().map_or_default(|provenance| provenance.carried())
}

/// The private ask a `user` row carries (carnet#2048).
///
/// Set when the row is a question asked again on its asker's behalf, in
/// their private place; it names the message they sent and how the answer
/// reaches them.
#[must_use]
pub fn asked_privately(question: &MessageRecord) -> Option<AskedPrivately> {
    if question.role != "user" {
        return None;
    }
    markers(question)
        .into_iter()
        .find_map(|marker| match marker {
            PersistedReplyBlock::AskedPrivately(asked) => Some(asked),
            _ => None,
        })
}

/// Whether `row` is the reply stored for the private question `question_id`.
///
/// An assistant row whose answer key names it. No other row landing in the
/// same conversation — a routine's post, a DM's reply — is taken for that
/// answer (carnet#2048).
#[must_use]
pub fn answers_question(row: &MessageRecord, question_id: &str) -> bool {
    row.role == "assistant"
        && markers(row).iter().any(|marker| {
            matches!(marker, PersistedReplyBlock::AnswerTo(AnswerTo { question_id: answered }) if answered == question_id)
        })
}

/// `content_blocks` for the reply to `question`, with the answer key naming
/// it when it was asked privately ([`asked_privately`]); unchanged for every
/// other question.
#[must_use]
pub(crate) fn with_answer_key(
    content_blocks: Option<String>,
    question: &MessageRecord,
) -> Option<String> {
    if asked_privately(question).is_none() {
        return content_blocks;
    }
    let key = PersistedReplyBlock::AnswerTo(AnswerTo {
        question_id: question.id.clone(),
    });
    match serde_json::to_value(key) {
        Ok(block) => append_block(content_blocks, block),
        Err(e) => {
            warn!(error = %e, question_id = %question.id, "the answer key could not be stored; the private question reads as unanswered");
            content_blocks
        }
    }
}

/// Persist the assistant's response message.
///
/// Called after LLM dispatch + tool execution completes. Returns the
/// persisted message record and updated conversation so the caller can
/// observe `updated_at` / `summary` fields that moved as a result.
///
/// A reply to something the athlete sent is fanned out, in a group-bound
/// conversation, to the shared room transcript, attributed to the member it
/// answered. It also advances their read marker past itself — they are in
/// front of it — except on Dravr's own apps: there the athlete may have left
/// the thread before the reply landed, and the app advances the marker itself
/// once the reply is on screen ([`app_reports_reading`]). The marker is then
/// what tells an unread reply, which badges the thread, from one they read.
/// A reply the platform posted on its own initiative (`origin` is
/// [`TurnOrigin::Platform`]) does neither: the athlete has not seen it, so it
/// stays unread and badges the conversation, and it is their own coaching,
/// which no room asked for.
///
/// # Errors
///
/// Returns `AppError::Internal` if the conversation cannot be retrieved
/// after saving. Returns database errors on message persistence failure.
pub async fn persist_assistant_response(
    database: &dyn ChatRepository,
    groups: &dyn CoachingGroupRepository,
    params: &AddMessageParams<'_>,
    tenant_id: TenantId,
    origin: TurnOrigin,
) -> AppResult<(MessageRecord, ConversationRecord)> {
    let write = ReplyWrite {
        members: CarriedReads::default(),
        recorded: None,
    };
    persist_assistant_response_about(database, groups, params, &write, tenant_id, origin).await
}

/// What a reply is written with: the member reads it carries, and the
/// recorded turn whose lease it is written behind, when the turn is one
/// another run may take over (carnet#1352).
pub(crate) struct ReplyWrite<'a> {
    members: CarriedReads,
    recorded: Option<&'a dyn RecordedTurn>,
}

impl<'a> ReplyWrite<'a> {
    /// The running turn's reply: every member read it made
    /// ([`turn_reads`]), behind its recorded row's lease when it has one.
    pub(crate) fn of_turn(hooks: &PipelineHooks<'a>) -> Self {
        Self {
            members: turn_reads(),
            recorded: hooks.recorded,
        }
    }
}

/// [`persist_assistant_response`] for a reply carrying `write`'s member
/// reads, behind its recorded turn's lease.
///
/// Stored with the reads in the row's own transaction
/// ([`ChatRepository::add_message_about`]): a reply that cannot be named
/// about them is not stored at all. A recorded turn's reply renews the row's
/// lease in that same transaction ([`ChatRepository::add_fenced_message_about`]),
/// so a run stalled past its lease that wakes after another run took the
/// turn over stores nothing, and the athlete never gets two replies.
///
/// # Errors
///
/// As [`persist_assistant_response`], the error naming a member, and
/// [`ErrorCode::ResourceLocked`] when another run holds the turn's row.
pub(crate) async fn persist_assistant_response_about(
    database: &dyn ChatRepository,
    groups: &dyn CoachingGroupRepository,
    params: &AddMessageParams<'_>,
    write: &ReplyWrite<'_>,
    tenant_id: TenantId,
    origin: TurnOrigin,
) -> AppResult<(MessageRecord, ConversationRecord)> {
    let members = &write.members;
    let message = match write.recorded {
        None => database.add_message_about(params, members).await?,
        Some(turn) => {
            let fenced = database
                .add_fenced_message_about(params, members, &turn.reply_fence())
                .await?;
            let Some(message) = fenced else {
                turn.lost_the_turn();
                warn!(
                    conversation_id = params.conversation_id,
                    "another run took this turn over; storing no reply"
                );
                return Err(AppError::new(
                    ErrorCode::ResourceLocked,
                    "turn superseded by another run",
                ));
            };
            message
        }
    };
    let answers_the_athlete = origin == TurnOrigin::Athlete;
    if answers_the_athlete && !app_reports_reading() {
        advance_read_marker(
            database,
            params.conversation_id,
            params.user_id,
            tenant_id,
            &message.id,
        )
        .await;
    }

    let conversation = database
        .get_conversation(params.conversation_id, params.user_id, tenant_id)
        .await?
        .ok_or_else(|| AppError::internal("Failed to get updated conversation"))?;

    if answers_the_athlete {
        fan_out_to_group_transcript(
            groups,
            &conversation,
            tenant_id,
            params.user_id,
            TranscriptSpeaker::Coach,
            (&message, members.reads()),
        )
        .await?;
    }

    Ok((message, conversation))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thread with one athlete question in it, and the store behind it.
    mod recorded {
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::hooks::QuestionRelay;
        use async_trait::async_trait;
        use pierre_core::models::groups::RoomTranscriptEntry;
        use pierre_core::models::{ConversationTurnId, InputSource, UsageAttribution};
        use pierre_database::backends::factory::Database;
        use pierre_database::repositories::{ReplyFence, ResumableTurnRow, TurnClaim, TurnLease};
        use pierre_services::member_reads::{readable_room_keys, Reader};
        use pierre_test_support::db::create_test_db;
        use pierre_test_support::delegation::{
            add_group_member, create_coachless_group, create_group_agent,
        };
        use pierre_test_support::garmin::create_athlete;
        use pierre_tool_runtime::tool_access::CallerRole;

        use super::*;
        use crate::envelope::QuotaState;

        struct Thread {
            db: Database,
            tenant: TenantId,
            user_id: String,
            conversation_id: String,
        }

        impl Thread {
            async fn open() -> Self {
                let db = create_test_db().await.unwrap();
                let (athlete, tenant) = create_athlete(db.repositories()).await.unwrap();
                let user_id = athlete.to_string();
                let conversation_id = conversation(&db, &user_id, tenant, None).await;
                Self {
                    db,
                    tenant,
                    user_id,
                    conversation_id,
                }
            }

            /// The same thread in a group's room, with the group.
            async fn open_in_room() -> (Self, Uuid) {
                let mut thread = Self::open().await;
                let repos = thread.db.repositories();
                let athlete = Uuid::parse_str(&thread.user_id).unwrap();
                let agent = create_group_agent(repos, athlete, thread.tenant)
                    .await
                    .unwrap();
                let group = create_coachless_group(repos, athlete, thread.tenant, &agent, "room")
                    .await
                    .unwrap();
                add_group_member(repos, group, athlete, thread.tenant)
                    .await
                    .unwrap();
                let room = Some(group.to_string());
                thread.conversation_id =
                    conversation(&thread.db, &thread.user_id, thread.tenant, room.as_deref()).await;
                (thread, group)
            }

            fn chat(&self) -> &dyn ChatRepository {
                self.db.repositories().chat.as_ref()
            }

            fn params<'a>(&'a self, role: &'a str, content: &'a str) -> AddMessageParams<'a> {
                AddMessageParams {
                    tenant_id: self.tenant,
                    conversation_id: &self.conversation_id,
                    user_id: &self.user_id,
                    role,
                    content,
                    token_count: None,
                    finish_reason: None,
                    prompt_tokens: None,
                    model: Some("mock-model"),
                    content_blocks: None,
                    transport_policy: TransportPolicy::AnyTransport,
                    channel_type: Some("web"),
                    about_user_id: None,
                    turn_attempted_write: None,
                    answered_by: None,
                    ai_consent_sources: &[],
                }
            }

            async fn rows(&self) -> Vec<MessageRecord> {
                self.chat()
                    .get_messages(&self.conversation_id, &self.user_id, self.tenant)
                    .await
                    .unwrap()
            }

            /// Record the thread's turn and lease it to `holder`.
            async fn held_by(&self, holder: &str) -> String {
                let tenant = self.tenant.to_string();
                let turn_id = Uuid::new_v4().to_string();
                let row = ResumableTurnRow {
                    id: Uuid::new_v4().to_string(),
                    tenant_id: tenant.clone(),
                    channel_tenant_id: tenant.clone(),
                    user_tenant_id: tenant,
                    session_id: self.conversation_id.clone(),
                    conversation: self.conversation_id.clone(),
                    user_id: self.user_id.clone(),
                    channel: "web".to_owned(),
                    sender_id: self.user_id.clone(),
                    conversation_id: None,
                    channel_message_id: turn_id.clone(),
                    thread_id: None,
                    text_content: "how was my week?".to_owned(),
                    is_group_chat: false,
                    locale: "en".to_owned(),
                    turn_id,
                    placeholder_message_id: None,
                    attempts: 0,
                    enqueue_seq: 0,
                    created_at_ms: 1_000,
                    surface: Some("web".to_owned()),
                    input_source: None,
                    question_message_id: None,
                    quote_entry_id: None,
                    write_dispatched_at_ms: None,
                };
                let turns = self.db.repositories().resumable_turns.as_ref();
                assert!(
                    turns.record_resumable_turn(&row).await.unwrap(),
                    "a fresh turn row is recorded"
                );
                let lease = TurnLease {
                    leased_by: holder,
                    now_ms: 10_000,
                    lease_until_ms: 100_000,
                    max_attempts: 2,
                };
                assert!(
                    matches!(
                        turns
                            .claim_resumable_turn(self.tenant, &row.id, &lease)
                            .await
                            .unwrap(),
                        TurnClaim::Claimed(_)
                    ),
                    "the holder claims the fresh turn row"
                );
                row.id
            }
        }

        /// A conversation of `user`'s, in `group`'s room when given.
        async fn conversation(
            db: &Database,
            user: &str,
            tenant: TenantId,
            group: Option<&str>,
        ) -> String {
            let chat = &db.repositories().chat;
            chat.create_conversation(user, tenant, "recorded", "mock-model", None, group)
                .await
                .unwrap()
                .id
        }

        /// The entries of `group`'s room the thread's athlete reads.
        async fn entries(thread: &Thread, group: Uuid) -> Vec<RoomTranscriptEntry> {
            let repos = thread.db.repositories();
            let athlete = Uuid::parse_str(&thread.user_id).unwrap();
            let keys = readable_room_keys(repos, Reader::Person(athlete), &[group])
                .await
                .unwrap();
            repos
                .groups
                .list_room_transcript_for(&group.to_string(), athlete, None, 50, &keys)
                .await
                .unwrap()
        }

        /// A run's hold on the thread's turn, as `holder` claimed it.
        struct Hold {
            tenant: TenantId,
            row_id: String,
            holder: &'static str,
            lost: AtomicBool,
        }

        #[async_trait]
        impl RecordedTurn for Hold {
            fn stored_question(&self) -> Option<&str> {
                None
            }

            async fn question_stored(&self, _message_id: &str, _relay: Option<QuestionRelay>) {}

            fn reply_fence(&self) -> ReplyFence<'_> {
                ReplyFence {
                    tenant_id: self.tenant,
                    row_id: &self.row_id,
                    leased_by: self.holder,
                    lease_until_ms: 200_000,
                }
            }

            fn lost_the_turn(&self) {
                self.lost.store(true, Ordering::SeqCst);
            }
        }

        async fn reply(thread: &Thread, hold: &Hold) -> AppResult<MessageRecord> {
            let write = ReplyWrite {
                members: CarriedReads::default(),
                recorded: Some(hold),
            };
            let groups = thread.db.repositories().groups.as_ref();
            persist_assistant_response_about(
                thread.chat(),
                groups,
                &thread.params("assistant", "212 W de moyenne."),
                &write,
                thread.tenant,
                TurnOrigin::Athlete,
            )
            .await
            .map(|(message, _)| message)
        }

        #[tokio::test]
        async fn a_recorded_turns_reply_is_stored_behind_its_lease() {
            let thread = Thread::open().await;
            let row_id = thread.held_by("run-a").await;

            let stalled = Hold {
                tenant: thread.tenant,
                row_id: row_id.clone(),
                holder: "run-b",
                lost: AtomicBool::new(false),
            };
            let refused = reply(&thread, &stalled)
                .await
                .expect_err("bug: a run that lost the row stored a reply");
            assert_eq!(
                refused.code,
                ErrorCode::ResourceLocked,
                "a reply from a run that lost the row is refused as locked"
            );
            assert!(
                stalled.lost.load(Ordering::SeqCst),
                "bug: the run is not told it lost the turn, so it closes it again"
            );
            assert!(thread.rows().await.is_empty(), "nothing was written");

            let holding = Hold {
                tenant: thread.tenant,
                row_id,
                holder: "run-a",
                lost: AtomicBool::new(false),
            };
            let stored = reply(&thread, &holding).await.unwrap();
            assert!(
                !holding.lost.load(Ordering::SeqCst),
                "the run still holding the row is not told it lost the turn"
            );
            let rows = thread.rows().await;
            assert_eq!(rows.len(), 1, "the holder's reply is the only row stored");
            assert_eq!(
                rows[0].id, stored.id,
                "the holder's reply is the one stored"
            );
        }

        fn input(thread: &Thread) -> TurnInput {
            TurnInput {
                conversation_id: thread.conversation_id.clone(),
                user_id: thread.user_id.clone(),
                conversation_tenant_id: thread.tenant,
                tool_tenant_id: thread.tenant,
                is_direct_message: true,
                content: "how was my week?".to_owned(),
                origin: TurnOrigin::Athlete,
                input_source: InputSource::Typed,
                turn_id: ConversationTurnId::new(),
                ambient_context: None,
                quote: None,
                quota: QuotaState::default(),
                mentioned_agent: None,
                steps_after: None,
                grant: Vec::new(),
                role: CallerRole::default(),
                served_outside: false,
                usage: UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
            }
        }

        #[tokio::test]
        async fn a_resumed_run_answers_the_stored_question_and_writes_nothing() {
            let thread = Thread::open().await;
            let asked = thread
                .chat()
                .add_message(&thread.params("user", "how was my week?"))
                .await
                .unwrap();

            let loaded = load_stored_question(thread.chat(), &input(&thread), &asked.id)
                .await
                .unwrap();
            assert_eq!(
                loaded.message.id, asked.id,
                "the stored row is the one answered"
            );
            assert_eq!(
                loaded.conversation.id, thread.conversation_id,
                "the stored question is loaded from its own thread"
            );
            assert_eq!(
                thread.rows().await.len(),
                1,
                "bug: a resumed run stored the athlete's question a second time"
            );

            let unknown = load_stored_question(thread.chat(), &input(&thread), "no-such-row")
                .await
                .expect_err("a question the thread does not hold is not answered");
            assert_eq!(
                unknown.code,
                ErrorCode::ResourceNotFound,
                "a question the thread does not hold reads as not found"
            );
        }

        #[tokio::test]
        async fn a_question_stored_again_by_its_resumed_run_is_one_row() {
            let (thread, group) = Thread::open_in_room().await;
            let groups = thread.db.repositories().groups.as_ref();
            let turn = input(&thread);
            let id = turn.turn_id.to_string();
            // The first run died once the row landed: no marker, no room copy.
            let params = thread.params("user", &turn.content);
            let none = CarriedReads::default();
            let chat = thread.chat();
            let cut = chat.add_question(&id, &params, &none).await.unwrap();
            assert_eq!(cut.id, id, "the question takes its turn's id");
            let asked_at = thread.rows().await[0].created_at.clone();

            for run in ["second", "third"] {
                let stored = persist_user_message(chat, groups, &turn, "web")
                    .await
                    .unwrap();
                assert_eq!(stored.message.id, id, "the {run} run answers the first row");
                let rows = thread.rows().await;
                assert_eq!(rows.len(), 1, "bug: the {run} run stored it again");
                assert_eq!(rows[0].created_at, asked_at, "bug: {run} run wrote it over");
                let room = entries(&thread, group).await;
                assert_eq!(room.len(), 1, "the {run} run leaves one room copy");
                assert_ne!(room[0].id.to_string(), id, "bug: it shows the row's id");
            }
            let (place, user) = (&thread.conversation_id, &thread.user_id);
            let read = chat.has_read_message(place, user, thread.tenant, &id).await;
            assert!(read.unwrap(), "bug: their own question is left unread");

            persist_user_message(chat, groups, &input(&thread), "web")
                .await
                .unwrap();
            assert_eq!(
                (
                    thread.rows().await.len(),
                    entries(&thread, group).await.len()
                ),
                (2, 2),
                "bug: the same words asked in another turn are dropped"
            );
        }

        #[tokio::test]
        async fn a_stranger_cannot_read_a_question_by_storing_over_it() {
            let thread = Thread::open().await;
            let asked = Uuid::new_v4().to_string();
            let params = thread.params("user", "how was my week?");
            let none = CarriedReads::default();
            let chat = thread.chat();
            chat.add_question(&asked, &params, &none).await.unwrap();

            let (other, tenant) = create_athlete(thread.db.repositories()).await.unwrap();
            let other = other.to_string();
            let intruding = AddMessageParams {
                user_id: &other,
                ..thread.params("user", "mine")
            };
            let own = conversation(&thread.db, &other, tenant, None).await;
            let from_own = AddMessageParams {
                tenant_id: tenant,
                conversation_id: &own,
                ..intruding
            };
            let fresh = Uuid::new_v4().to_string();
            for (id, params, case) in [
                (&asked, &intruding, "the thread, under its question's id"),
                (&fresh, &intruding, "the thread, under a fresh id"),
                (&asked, &from_own, "their own thread, under that id"),
            ] {
                let refused = chat
                    .add_question(id, params, &none)
                    .await
                    .expect_err("bug: a stranger's write was answered with a row");
                assert_eq!(refused.code, ErrorCode::ResourceNotFound, "{case}");
            }
            let rows = thread.rows().await;
            assert_eq!(rows.len(), 1, "bug: a stranger's row was stored");
            assert_eq!(rows[0].content, "how was my week?", "the row is untouched");
        }
    }

    /// The answer key a privately asked question's reply carries (carnet#2048).
    mod answer_key {
        use pierre_core::models::{PrivateReach, TURN_AUTHOR_BLOCK_TYPE};
        use serde_json::{json, Value};

        use super::*;

        fn row(id: &str, role: &str, content_blocks: Option<String>) -> MessageRecord {
            MessageRecord {
                id: id.to_owned(),
                conversation_id: "home".to_owned(),
                role: role.to_owned(),
                content: "what should I ride tomorrow?".to_owned(),
                token_count: None,
                prompt_tokens: None,
                model: None,
                finish_reason: None,
                content_blocks,
                created_at: Timestamp::now().to_rfc3339(),
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: Some("web".to_owned()),
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: Vec::new(),
            }
        }

        /// A question asked privately: its author's entry, then the ask.
        fn asked(id: &str) -> MessageRecord {
            let entries = [
                PersistedReplyBlock::TurnAuthor {
                    user_id: "asker".to_owned(),
                },
                PersistedReplyBlock::AskedPrivately(AskedPrivately {
                    origin_message_id: "origin-1".to_owned(),
                    reach: PrivateReach::App,
                }),
            ];
            row(
                id,
                "user",
                Some(serde_json::to_string(&entries).expect("test setup bug: markers encode")),
            )
        }

        #[test]
        fn a_reply_to_a_private_question_names_it_after_what_it_held() {
            let question = asked("q-1");
            assert_eq!(
                asked_privately(&question).map(|ask| ask.origin_message_id),
                Some("origin-1".to_owned()),
                "bug: the private ask is not read off its question"
            );
            let chart = json!([{ "type": "line", "title": "Load" }]).to_string();
            let stored = with_answer_key(Some(chart), &question).expect("the stored blocks");
            let entries: Vec<Value> = serde_json::from_str(&stored).expect("a JSON array");
            assert_eq!(
                entries,
                [
                    json!({ "type": "line", "title": "Load" }),
                    json!({ "type": "answer_to", "question_id": "q-1" }),
                ],
                "bug: the answer key is appended after what the reply held"
            );
            let reply = row("r-1", "assistant", Some(stored));
            assert!(
                answers_question(&reply, "q-1"),
                "bug: the keyed reply does not answer its question"
            );
            assert!(
                !answers_question(&reply, "q-2"),
                "bug: the keyed reply answers a question it does not name"
            );
        }

        #[test]
        fn only_a_private_question_gives_its_reply_a_key() {
            let author =
                json!([{ "type": TURN_AUTHOR_BLOCK_TYPE, "user_id": "asker" }]).to_string();
            let plain = row("q-plain", "user", Some(author));
            assert_eq!(
                asked_privately(&plain),
                None,
                "bug: a question typed in place reads as asked privately"
            );
            assert_eq!(
                with_answer_key(None, &plain),
                None,
                "bug: a reply to a question typed in place carries an answer key"
            );
            let routine_post = row("post-1", "assistant", None);
            assert!(
                !answers_question(&routine_post, "q-plain"),
                "bug: a row with no answer key is taken for an answer"
            );
            let asked_reply = row("r-2", "user", with_answer_key(None, &asked("q-3")));
            assert!(
                !answers_question(&asked_reply, "q-3"),
                "bug: a user row is taken for the answer"
            );
        }
    }
}
