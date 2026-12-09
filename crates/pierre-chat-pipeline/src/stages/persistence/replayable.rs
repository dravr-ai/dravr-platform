// ABOUTME: Which loaded history rows a turn's prompt replays: since the newest divider, no command, nothing unadmitted or unconsented
// ABOUTME: And on an A2A agent's turn, no row or summary another surface's turn wrote (carnet#1966)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::mem;

use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use pierre_core::transport::Transport;
use pierre_database::database::repositories::ChatRepository;
use pierre_database::database::MessageRecord;
use pierre_memory::CompactionBlock;
use pierre_providers::ai_scope;

use crate::surface_profile::SurfaceId;

/// Keep of `history` (oldest first) the rows a turn's prompt replays, the
/// turn's own row `current` always kept: those after the newest divider, no
/// slash command's, none derived from first-party-only data on an external
/// turn (carnet#769) nor from data whose AI consent the athlete withdrew or
/// never gave (carnet#1157), and on an A2A agent's turn none another
/// surface's turn wrote (carnet#1966).
///
/// The filters a turn's history load and a clean room's (carnet#2041) both
/// apply once their rows are read.
pub(crate) fn retain_replayable(history: &mut Vec<MessageRecord>, current: Option<&str>) {
    since_last_divider(history);
    if ai_scope::declared_transport() == Some(Transport::A2a) {
        // Read before a command turn's rows go, so a tool row still finds the
        // user line of the turn that wrote it.
        let off = rows_written_off_a2a(history);
        let rows = mem::take(history);
        *history = rows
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
    ai_scope::retain_admitted(history, |row| row.transport_policy);
    // Nor does a row drawn from data whose AI consent the athlete withdrew
    // or never gave (carnet#1157); a replayed row's keys taint the turn.
    ai_scope::retain_consented(history, |row| &row.ai_consent_sources, false);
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
///
/// [`get_conversation_history`]: super::get_conversation_history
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

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::DIVIDER_FINISH_REASON;
    use pierre_core::transport::TransportPolicy;

    use super::*;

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
}
