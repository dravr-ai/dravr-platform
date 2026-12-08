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
use pierre_memory::CompactionBlock;
use pierre_providers::ai_scope;

use crate::hooks::{PipelineHooks, RecordedTurn};
use crate::surface_profile::SurfaceId;
use crate::turn::{TurnInput, UserMessageResult};
use crate::turn_stop::question_blocks;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::groups::{NewGroupTranscriptEntry, TranscriptOrigin, TranscriptSpeaker};
use pierre_core::models::{AddMessageParams, CarriedRead, RoomQuote, TenantId, TurnOrigin};
use pierre_core::uuid_utils::parse_uuid;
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
    let message = database
        .add_message_about(&user_msg_params, quoted.as_slice())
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
/// (`replay`, as `history_scope` resolves it; carnet#1174, carnet#1422).
/// That rule is in the statement, so `limit` counts only rows the turn may
/// replay.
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
    since_last_divider(&mut history);
    if ai_scope::declared_transport() == Some(Transport::A2a) {
        // Read before a command turn's rows go, so a tool row still finds the
        // user line of the turn that wrote it.
        let off = rows_written_off_a2a(&history);
        history = history
            .into_iter()
            .zip(off)
            .filter(|(row, written_off)| current == Some(row.id.as_str()) || !written_off)
            .map(|(row, _)| row)
            .collect();
    }
    history.retain(|row| !row.is_command_turn());
    // A row derived from first-party-only data never reaches an external
    // turn's prompt; on Dravr's own surfaces it does, and stamps the turn
    // that replays it (carnet#769).
    ai_scope::retain_admitted(&mut history, |row| row.transport_policy);
    // Nor does a row drawn from data whose AI consent the athlete withdrew
    // or never gave (carnet#1157); a replayed row's keys taint the turn.
    ai_scope::retain_consented(&mut history, |row| &row.ai_consent_sources, false);
    Ok(history)
}

/// Every member read the running turn made so far, with how it was made:
/// what a row drawn from it carries beside it, one read or several, in the
/// one carrier (carnet#1422, carnet#1511 call 19). None outside a turn.
pub(crate) fn turn_reads() -> Vec<CarriedRead> {
    ai_scope::current_provenance()
        .map_or_default(|provenance| provenance.carried_reads())
        .into_iter()
        .collect()
}

/// Which of `rows` (oldest first) a turn over a surface other than A2A wrote:
/// an in-app or messaging turn, which a row's `channel_type` names.
///
/// Before carnet#1966 Dravr's own apps could post on an A2A agent's thread,
/// and the reply an in-app turn wrote there was built from the agent's memory
/// (T3); replayed into the agent's next turn, it would reach that outside app.
/// Every A2A turn stamps its rows `a2a`, so a row stamped with another channel
/// is such a turn's, user line and reply alike. A row with no channel (a
/// platform post, or one written before the column) names no turn and is
/// kept: the stored data cannot tell whose it was.
///
/// A `tool_call` or `tool_result` row is stored with no channel
/// (`recorders`), yet it is a turn's as much as its reply: a
/// `recall_user_memory` result an in-app turn wrote is the memory itself. So
/// a tool row with no channel takes the channel of the nearest earlier `user`
/// row in `rows`, the line that opened its turn. One with no `user` row
/// before it in `rows` cannot be traced to a turn and counts as written off
/// A2A: dropping a tool result loses the agent a little context, replaying an
/// in-app one would hand it the memory.
fn rows_written_off_a2a(rows: &[MessageRecord]) -> Vec<bool> {
    let a2a = SurfaceId::A2a.wire_channel();
    let mut seen_user = false;
    // The channel of the nearest earlier user row.
    let mut turn_channel: Option<&str> = None;
    rows.iter()
        .map(|row| {
            if row.role == "user" {
                seen_user = true;
                turn_channel = row.channel_type.as_deref();
            }
            let channel = match row.channel_type.as_deref() {
                None if is_tool_row(row) => {
                    if !seen_user {
                        return true;
                    }
                    turn_channel
                }
                channel => channel,
            };
            channel.is_some_and(|channel| channel != a2a)
        })
        .collect()
}

/// Whether `row` records a tool call or its result rather than a line of the
/// conversation.
fn is_tool_row(row: &MessageRecord) -> bool {
    row.role == "tool_call" || row.role == "tool_result"
}

/// Keep of `blocks` the compaction summaries an A2A agent's turn may splice:
/// none covering a row another surface's turn wrote (carnet#1966).
///
/// A summary restates the rows it covers, so one spanning an in-app reply
/// carries what [`get_conversation_history`] drops from the turn. A block
/// whose range is no longer on file cannot be vouched for and is dropped too.
/// A no-op on every other transport, and for a thread with no block.
///
/// # Errors
///
/// The repository error when the thread's rows cannot be read.
pub(crate) async fn retain_a2a_blocks(
    database: &dyn ChatRepository,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    blocks: &mut Vec<CompactionBlock>,
) -> AppResult<()> {
    if blocks.is_empty() || ai_scope::declared_transport() != Some(Transport::A2a) {
        return Ok(());
    }
    let rows = database
        .get_messages(conversation_id, user_id, tenant_id)
        .await?;
    // Read once for the thread: every block asks about the same rows.
    let written_off = rows_written_off_a2a(&rows);
    blocks.retain(|block| covers_only_a2a_rows(&rows, &written_off, block));
    Ok(())
}

/// Whether every row of `rows` (oldest first) that `block` covers was written
/// by an A2A turn or by none: false for a range not on file.
///
/// `written_off` is [`rows_written_off_a2a`] of the whole thread, so a tool
/// row the block covers takes the channel of its turn's user line even when
/// that line is before the block (carnet#1966). The caller computes it once
/// for every block of the thread rather than once per block.
fn covers_only_a2a_rows(
    rows: &[MessageRecord],
    written_off: &[bool],
    block: &CompactionBlock,
) -> bool {
    let first = rows.iter().position(|row| row.id == block.first_message_id);
    let last = rows.iter().position(|row| row.id == block.last_message_id);
    match (first, last) {
        (Some(first), Some(last)) => written_off
            .get(first..=last)
            .is_some_and(|covered| !covered.contains(&true)),
        _ => false,
    }
}

/// Drop every row up to and including the newest divider in `history`, which
/// is in chronological order. A window with no divider is kept whole: either
/// the thread has none, or the newest one is older than the window, and every
/// row loaded is then after it.
fn since_last_divider(history: &mut Vec<MessageRecord>) {
    if let Some(divider) = history.iter().rposition(MessageRecord::is_divider) {
        history.drain(..=divider);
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
        members: Vec::new(),
        recorded: None,
    };
    persist_assistant_response_about(database, groups, params, &write, tenant_id, origin).await
}

/// What a reply is written with: the member reads it carries, and the
/// recorded turn whose lease it is written behind, when the turn is one
/// another run may take over (carnet#1352).
pub(crate) struct ReplyWrite<'a> {
    members: Vec<CarriedRead>,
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
    let members = write.members.as_slice();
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
            (&message, members),
        )
        .await?;
    }

    Ok((message, conversation))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::DIVIDER_FINISH_REASON;

    fn row(id: &str, role: &str, finish_reason: Option<&str>) -> MessageRecord {
        MessageRecord {
            id: id.to_owned(),
            conversation_id: "thread".to_owned(),
            role: role.to_owned(),
            content: String::new(),
            token_count: None,
            prompt_tokens: None,
            model: None,
            finish_reason: finish_reason.map(str::to_owned),
            content_blocks: None,
            created_at: String::new(),
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: Vec::new(),
        }
    }

    fn ids(history: &[MessageRecord]) -> Vec<&str> {
        history.iter().map(|m| m.id.as_str()).collect()
    }

    fn row_over(id: &str, channel: Option<&str>) -> MessageRecord {
        MessageRecord {
            channel_type: channel.map(str::to_owned),
            ..row(id, "assistant", None)
        }
    }

    fn block(first: &str, last: &str) -> CompactionBlock {
        CompactionBlock {
            id: "b".to_owned(),
            tenant_id: String::new(),
            conversation_id: "thread".to_owned(),
            summary: String::new(),
            summary_tokens: 0,
            original_tokens: 0,
            first_message_id: first.to_owned(),
            last_message_id: last.to_owned(),
            created_at: Timestamp::now(),
            transport_policy: TransportPolicy::AnyTransport,
            about_user_id: None,
            audience_recorded: true,
            ai_consent_sources: Vec::new(),
        }
    }

    /// carnet#1966: an A2A turn's rows and a row no turn wrote are the
    /// agent's to replay; one an in-app or messaging turn wrote is not.
    #[test]
    fn only_a_row_another_surface_wrote_is_off_a2a() {
        assert_eq!(
            rows_written_off_a2a(&[row_over("a", Some("a2a")), row_over("p", None)]),
            [false, false],
            "bug: an A2A turn's row or one no turn wrote is kept from the agent"
        );
        for channel in ["web", "mobile", "telegram"] {
            assert_eq!(
                rows_written_off_a2a(&[row_over("w", Some(channel))]),
                [true],
                "bug: a {channel} turn's row is replayed into an A2A turn"
            );
        }
    }

    fn user_over(id: &str, channel: Option<&str>) -> MessageRecord {
        MessageRecord {
            channel_type: channel.map(str::to_owned),
            ..row(id, "user", None)
        }
    }

    /// carnet#1966: a tool row takes the channel of the nearest earlier user
    /// row.
    ///
    /// It is stored with no channel and is its turn's; one no user row
    /// precedes cannot be traced and is not replayed over A2A.
    #[test]
    fn a_tool_row_is_written_by_the_turn_its_user_row_opened() {
        let rows = [
            row("orphan", "tool_result", None),
            user_over("q1", Some("a2a")),
            row("c1", "tool_call", None),
            row("r1", "tool_result", None),
            user_over("q2", Some("web")),
            row("c2", "tool_call", None),
            row("r2", "tool_result", None),
            row_over("p", None),
            user_over("q3", None),
            row("r3", "tool_result", None),
        ];
        assert_eq!(
            rows_written_off_a2a(&rows),
            [true, false, false, false, true, true, true, false, false, false],
            "bug: a tool row is not read as written by the turn its user row opened"
        );
    }

    /// carnet#1966: a summary covering only the tool rows of an in-app turn
    /// restates them, and is not spliced into an A2A turn.
    #[test]
    fn a_summary_of_an_in_app_turns_tool_rows_is_not_spliced() {
        let rows = [
            user_over("q1", Some("a2a")),
            row("r1", "tool_result", None),
            user_over("q2", Some("web")),
            row("r2", "tool_result", None),
        ];
        let off = rows_written_off_a2a(&rows);
        let spliced = |first, last| covers_only_a2a_rows(&rows, &off, &block(first, last));
        assert!(spliced("r1", "r1"), "bug: an A2A tool row is dropped");
        assert!(!spliced("r2", "r2"), "bug: an in-app tool row is spliced");
    }

    /// carnet#1966: a summary spanning an in-app row is never spliced into an
    /// A2A turn, nor one whose range is no longer on file.
    #[test]
    fn an_a2a_turn_splices_only_a_summary_of_a2a_rows() {
        let rows = [
            row_over("a1", Some("a2a")),
            row_over("p1", None),
            row_over("a2", Some("a2a")),
            row_over("w1", Some("web")),
            row_over("a3", Some("a2a")),
        ];
        let off = rows_written_off_a2a(&rows);
        let spliced = |first, last| covers_only_a2a_rows(&rows, &off, &block(first, last));
        assert!(spliced("a1", "a2"), "bug: an A2A-only summary is dropped");
        for (first, last) in [("a2", "a3"), ("w1", "w1"), ("gone", "a2"), ("a3", "a1")] {
            assert!(!spliced(first, last), "bug: {first}..{last} is spliced");
        }
    }

    #[test]
    fn a_topic_starts_after_the_newest_divider() {
        let mut history = vec![
            row("q1", "user", None),
            row("a1", "assistant", None),
            row("d1", "system", Some(DIVIDER_FINISH_REASON)),
            row("q2", "user", None),
            row("d2", "system", Some(DIVIDER_FINISH_REASON)),
            row("q3", "user", None),
            row("a3", "assistant", None),
        ];
        since_last_divider(&mut history);
        assert_eq!(ids(&history), ["q3", "a3"]);
    }

    #[test]
    fn a_window_without_a_divider_is_kept_whole() {
        let mut history = vec![row("q1", "user", None), row("a1", "assistant", None)];
        since_last_divider(&mut history);
        assert_eq!(ids(&history), ["q1", "a1"]);
    }

    #[test]
    fn a_divider_with_nothing_after_it_leaves_an_empty_topic() {
        let mut history = vec![
            row("q1", "user", None),
            row("d1", "system", Some(DIVIDER_FINISH_REASON)),
        ];
        since_last_divider(&mut history);
        assert!(history.is_empty());
    }

    /// A thread with one athlete question in it, and the store behind it.
    mod recorded {
        use std::sync::atomic::{AtomicBool, Ordering};

        use async_trait::async_trait;
        use pierre_core::models::{ConversationTurnId, InputSource, UsageAttribution};
        use pierre_database::backends::factory::Database;
        use pierre_database::repositories::{ReplyFence, ResumableTurnRow, TurnClaim, TurnLease};
        use pierre_test_support::db::create_test_db;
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
                let conversation = db
                    .repositories()
                    .chat
                    .create_conversation(&user_id, tenant, "recorded", "mock-model", None, None)
                    .await
                    .unwrap();
                Self {
                    db,
                    tenant,
                    user_id,
                    conversation_id: conversation.id,
                }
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

            async fn question_stored(&self, _message_id: &str) {}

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
                members: Vec::new(),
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
    }
}
