// ABOUTME: What a clean room reads of its conversation: the person's own rows that drew on no one but them and the write's target
// ABOUTME: carnet#1511 A20's durable rows within the replay window, through the stored question, their reads noted first (carnet#2041)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::{BTreeSet, HashSet};

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{CarriedRead, RowPlace, TenantId};
use pierre_database::database::{ConversationRecord, MessageRecord};
use pierre_database::repositories::{
    RowRead, WindowCount, AUTHOR_READ_PREFIX, UNATTRIBUTED_READ_KEY, UNKNOWN_MARK_KEY,
};
use pierre_database::RepositoryRegistry;
use pierre_memory::CompactionBlock;
use pierre_providers::ai_scope;
use pierre_services::call_room::CallRoom;
use pierre_services::reply_attribution::garmin_attribution_lines;
use pierre_services::transcript_reading::{self, OwnRows};
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::derived_content;
use uuid::Uuid;

use super::super::history_scope::replays_recorded_only;
use super::super::persistence::{retain_a2a_blocks, retain_replayable};
use super::super::replay_window::{history_load_limit, ReplayWindow};
use super::super::subject_athlete;
use crate::ChatPipelineContext;

/// The conversation a clean room reads, as the turn that held its write
/// names it.
#[derive(Debug, Clone, Copy)]
pub(super) struct RoomThread<'thread> {
    /// The conversation.
    pub conversation_id: &'thread str,
    /// The tenant its row is filed under.
    pub tenant: TenantId,
    /// The person whose turn it is.
    pub caller: Uuid,
    /// The stored question the turn answers.
    pub question_id: &'thread str,
    /// Whether the turn is a direct message.
    pub is_direct_message: bool,
    /// The turn's seat.
    pub seat: TurnSeat,
}

/// What a clean room replays, oldest first, the stored question last, and
/// the summaries it may splice over them.
#[derive(Debug, Default)]
pub(super) struct RoomHistory {
    /// The rows.
    pub rows: Vec<MessageRecord>,
    /// The summaries.
    pub blocks: Vec<CompactionBlock>,
}

/// Why a clean room writes nothing before it runs.
pub(super) const QUOTES_ANOTHER: &str =
    "the message quotes another member's words, and what it asks for may draw on them";

/// The stored question `thread` answers, alone, its reads noted in the
/// running (fresh) scope: what a coach's own write from their thread about one
/// athlete is composed from, with no thread history (carnet#2041).
///
/// `Err(why)` when it quotes anyone but the caller and `target`.
///
/// # Errors
///
/// The repository error when the question or its reads cannot be read.
pub(super) async fn question_alone(
    repos: &RepositoryRegistry,
    thread: RoomThread<'_>,
    target: Uuid,
) -> AppResult<Result<RoomHistory, &'static str>> {
    let question = stored_question(repos, thread, target).await?;
    Ok(question.map(|question| RoomHistory {
        rows: vec![question],
        blocks: Vec::new(),
    }))
}

/// The stored question, its reads noted in the running scope; `Err(why)`
/// when it quotes anyone but the caller and `target`.
async fn stored_question(
    repos: &RepositoryRegistry,
    thread: RoomThread<'_>,
    target: Uuid,
) -> AppResult<Result<MessageRecord, &'static str>> {
    let reader = thread.caller.to_string();
    let Some(question) = repos
        .chat
        .get_message(
            thread.conversation_id,
            &reader,
            thread.tenant,
            thread.question_id,
        )
        .await?
    else {
        return Err(AppError::not_found("the stored question"));
    };
    let keys = repos
        .chat
        .list_message_reads(
            thread.conversation_id,
            &reader,
            thread.tenant,
            thread.question_id,
        )
        .await?;
    let place = place_of(&question)?;
    let mut reads = Vec::with_capacity(keys.len());
    for key in keys {
        match carried(&key, thread.caller, target) {
            Carried::Own => {}
            Carried::Target(read) => reads.push(read),
            Carried::Another => return Ok(Err(QUOTES_ANOTHER)),
        }
    }
    for read in reads {
        ai_scope::note_replayed_member_read(read, place.clone());
    }
    Ok(Ok(question))
}

/// Where `row` is in its conversation.
fn place_of(row: &MessageRecord) -> AppResult<RowPlace> {
    let at = Timestamp::parse_from_rfc3339(&row.created_at)
        .map_err(|e| AppError::internal(format!("a stored row's time does not parse: {e}")))?;
    Ok(RowPlace {
        at,
        id: row.id.clone(),
    })
}

/// What one read key a clean room's row carries is.
enum Carried {
    /// The caller's own data.
    Own,
    /// A read of the write's target.
    Target(CarriedRead),
    /// Anyone else, a mark no one can tell, or a key that cannot be read.
    Another,
}

/// What `key` reads, for `caller` writing onto `target`.
fn carried(key: &str, caller: Uuid, target: Uuid) -> Carried {
    if key == UNKNOWN_MARK_KEY || key == UNATTRIBUTED_READ_KEY {
        return Carried::Another;
    }
    if let Some(author) = key.strip_prefix(AUTHOR_READ_PREFIX) {
        return if Uuid::parse_str(author).is_ok_and(|author| author == caller) {
            Carried::Own
        } else {
            Carried::Another
        };
    }
    match CarriedRead::from_key(key) {
        Some(read) if read.member == caller => Carried::Own,
        Some(read) if read.member == target => Carried::Target(read),
        _ => Carried::Another,
    }
}

/// What a clean room writing onto `target` replays of `thread`
/// (carnet#2041): carnet#1511 A20's durable rows ([`transcript_reading::read_own_rows`])
/// with `target` beside the caller, from the turn's replay window on and
/// through its stored question.
///
/// The reads of every one of those rows are noted in the running (fresh)
/// scope before any filter keeps one from the prompt, save a row whose read
/// or mark began outside the window, at a row no longer on file, or that no
/// one can tell, which is dropped whole. The turn's own filters follow
/// ([`retain_replayable`], a first-party-only thread, a coach's thread the
/// gates refuse), and a summary splices only over rows the clean room
/// replays ([`ReplayWindow::splices`]).
///
/// `Err(why)` when the question quotes anyone but the caller and `target`.
///
/// # Errors
///
/// The repository error when the conversation, its rows or their reads
/// cannot be read.
pub(super) async fn read_room(
    ctx: &ChatPipelineContext,
    thread: RoomThread<'_>,
    target: Uuid,
) -> AppResult<Result<RoomHistory, &'static str>> {
    let repos = &ctx.repos;
    let reader = thread.caller.to_string();
    let conv = repos
        .chat
        .get_conversation(thread.conversation_id, &reader, thread.tenant)
        .await?
        .ok_or_else(|| AppError::not_found("Conversation"))?;
    let question = match stored_question(repos, thread, target).await? {
        Ok(question) => question,
        Err(why) => return Ok(Err(why)),
    };
    let room = CallRoom::of_conversation(repos, &conv, thread.is_direct_message).await;
    let recorded_only = replays_recorded_only(
        repos,
        &conv,
        &room,
        thread.caller,
        thread.tenant,
        thread.is_direct_message,
    )
    .await?;
    let blocks = repos
        .memory
        .list_compaction_blocks(&conv.id, thread.tenant)
        .await?;
    let count = WindowCount {
        limit: history_load_limit(ctx),
        readable: ai_scope::readable_policy(),
        recorded_only,
        current: Some(thread.question_id),
    };
    let window =
        ReplayWindow::resolve(repos, &conv.id, &reader, thread.tenant, count, &blocks).await?;
    let mut rows = transcript_reading::read_own_rows(
        repos,
        &conv,
        thread.caller,
        thread.tenant,
        OwnRows {
            target: Some(target),
            floor: window.floor_id(),
            through: Some(thread.question_id),
        },
    )
    .await?;
    let reads = repos
        .chat
        .list_member_reads(&conv.id, &reader, thread.tenant, window.floor_id())
        .await?;
    let dropped = note_candidate_reads(&rows, &reads, &window, (thread.caller, target));
    rows.retain(|row| !dropped.contains(&row.id) || row.id == question.id);
    garmin_attribution_lines(&ctx.messaging_strings_registry).strip_from_history(
        rows.iter_mut()
            .filter(|row| row.role == "assistant")
            .map(|row| &mut row.content),
    );
    retain_replayable(&mut rows, Some(thread.question_id));
    scope_to_thread(ctx, &conv, thread, &mut rows).await?;
    if !rows.iter().any(|row| row.id == question.id) {
        rows.push(question);
    }
    let blocks = spliced_blocks(
        repos,
        &conv,
        thread,
        (&window, recorded_only),
        &rows,
        blocks,
    )
    .await?;
    Ok(Ok(RoomHistory { rows, blocks }))
}

/// Note in the running scope the reads `rows` carry, each with where it
/// began, answering the ids of the rows dropped whole: a read or mark that
/// began outside `window`, at a row no longer on file, that no one can tell,
/// or of anyone but `caller` and `target`.
fn note_candidate_reads(
    rows: &[MessageRecord],
    reads: &[RowRead],
    window: &ReplayWindow,
    (caller, target): (Uuid, Uuid),
) -> HashSet<String> {
    let candidates: HashSet<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    let mut dropped: HashSet<String> = HashSet::new();
    let mut noted: Vec<(CarriedRead, RowPlace)> = Vec::new();
    for read in reads
        .iter()
        .filter(|read| candidates.contains(read.message_id.as_str()))
    {
        let origin = read.origin.as_ref().filter(|origin| window.holds(origin));
        match (carried(&read.key, caller, target), origin) {
            (Carried::Another, _) | (_, None) => {
                dropped.insert(read.message_id.clone());
            }
            (Carried::Own, Some(_)) => {}
            (Carried::Target(carried), Some(origin)) => noted.push((carried, origin.clone())),
        }
    }
    for (read, origin) in noted {
        ai_scope::note_replayed_member_read(read, origin);
    }
    dropped
}

/// Keep of `rows` what the turn's thread lets it read: an external turn in a
/// first-party-only thread, or a coach's thread about one athlete the gates
/// refuse, reads only its stored question, as the turn's own history does.
async fn scope_to_thread(
    ctx: &ChatPipelineContext,
    conv: &ConversationRecord,
    thread: RoomThread<'_>,
    rows: &mut Vec<MessageRecord>,
) -> AppResult<()> {
    let policy = derived_content::thread_policy(
        ctx.tool_runtime.as_ref(),
        &thread.tenant,
        thread.conversation_id,
    )
    .await?;
    if !ai_scope::admit_derived(policy) {
        rows.retain(|row| row.id == thread.question_id);
    }
    if thread.seat == TurnSeat::AthleteThread {
        let sender = thread.caller.to_string();
        subject_athlete::resolve_withholding_history(
            &ctx.repos,
            conv,
            &sender,
            rows,
            thread.question_id,
        )
        .await;
    }
    Ok(())
}

/// Of `blocks`, the summaries a clean room splices over `rows`: admitted and
/// consented ones about no member, recorded ones where only those replay, an
/// A2A agent's own, and only over rows of the window it replays every one
/// of (carnet#2041): a summary restates every row it covers.
async fn spliced_blocks(
    repos: &RepositoryRegistry,
    conv: &ConversationRecord,
    thread: RoomThread<'_>,
    (window, recorded_only): (&ReplayWindow, bool),
    rows: &[MessageRecord],
    mut blocks: Vec<CompactionBlock>,
) -> AppResult<Vec<CompactionBlock>> {
    ai_scope::retain_admitted(&mut blocks, |block| block.transport_policy);
    ai_scope::retain_consented(&mut blocks, |block| &block.ai_consent_sources, true);
    blocks.retain(|block| {
        block.about_user_id.is_none() && (block.audience_recorded || !recorded_only)
    });
    if blocks.is_empty() {
        return Ok(blocks);
    }
    let reader = thread.caller.to_string();
    let replayed: HashSet<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    let mut excluded: BTreeSet<RowPlace> = BTreeSet::new();
    for row in repos
        .chat
        .get_messages(&conv.id, &reader, thread.tenant)
        .await?
        .iter()
        .filter(|row| !replayed.contains(row.id.as_str()))
    {
        let place = place_of(row)?;
        if window.holds(&place) {
            excluded.insert(place);
        }
    }
    blocks.retain(|block| window.splices(block, &excluded));
    retain_a2a_blocks(
        repos.chat.as_ref(),
        &conv.id,
        &reader,
        thread.tenant,
        &mut blocks,
    )
    .await?;
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_reads_only_the_caller_and_the_target() {
        let (caller, target, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let read = |member: Uuid| CarriedRead::coach(member, Uuid::nil(), caller).key();
        assert!(
            matches!(carried(&read(caller), caller, target), Carried::Own),
            "bug: the caller's own data reads as someone else's"
        );
        assert!(
            matches!(carried(&read(target), caller, target), Carried::Target(_)),
            "bug: a read of the write's target is not one the clean room may hold"
        );
        for key in [
            read(other),
            UNKNOWN_MARK_KEY.to_owned(),
            UNATTRIBUTED_READ_KEY.to_owned(),
            format!("{AUTHOR_READ_PREFIX}{other}"),
            "not a key".to_owned(),
        ] {
            assert!(
                matches!(carried(&key, caller, target), Carried::Another),
                "bug: {key} reaches a clean room"
            );
        }
    }
}
