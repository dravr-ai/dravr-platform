// ABOUTME: Statements over a participant's read marker in a conversation: where it may move, whether it covers a row, advance it, clear it
// ABOUTME: Run by impl_chat_read_marker! and impl_chat_repository!; re-exported from the chat repository module

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// The instant a read marker should advance to, gated on membership.
///
/// Answers for a participant only — a stranger gets no row at all, which the
/// caller reports as `false`. `$4` is the message the athlete has seen; when
/// it is absent the newest `user`/`assistant` row is the target, and an empty
/// conversation yields a `NULL` target with the membership row still present.
pub(crate) const READ_TARGET_SQL: &str = concat!(
    "SELECT ( \
        SELECT MAX(m.created_at) FROM chat_messages m \
        WHERE m.conversation_id = p.conversation_id \
          AND (($4 IS NULL AND m.role IN ('user', 'assistant')) OR m.id = $4) \
     ) AS target \
     FROM conversation_participants p \
     JOIN chat_conversations c ON c.id = p.conversation_id \
     WHERE p.conversation_id = $1 AND ",
    participant_scope!()
);

/// The instant a read marker should advance to when the participant has seen
/// room entry `$4` (carnet#1988), gated on membership as
/// [`READ_TARGET_SQL`] is.
///
/// The entry must belong to the conversation's own group: an entry of
/// another group, and a conversation tied to no group, both yield a `NULL`
/// target, which the caller refuses. Only the entry's instant is read, never
/// its words, so the room's consent rule has nothing to decide here.
pub(crate) const READ_ENTRY_TARGET_SQL: &str = concat!(
    "SELECT ( \
        SELECT e.created_at FROM group_transcript_entries e \
        WHERE e.id = $4 AND e.group_id = c.group_id \
     ) AS target \
     FROM conversation_participants p \
     JOIN chat_conversations c ON c.id = p.conversation_id \
     WHERE p.conversation_id = $1 AND ",
    participant_scope!()
);

/// Whether participant `$2` has read message `$4` of conversation `$1`.
///
/// No row when the caller is not a participant or the message is not in this
/// conversation; the caller reads either as unread.
pub(crate) const MESSAGE_READ_SQL: &str = concat!(
    "SELECT NOT ",
    row_unread!("m"),
    " AS is_read \
     FROM conversation_participants p \
     JOIN chat_conversations c ON c.id = p.conversation_id \
     JOIN chat_messages m ON m.conversation_id = p.conversation_id AND m.id = $4 \
     WHERE p.conversation_id = $1 AND ",
    participant_scope!()
);

/// Advance the marker, never backwards: a stale client re-marking an older
/// row leaves a newer marker where it is.
pub(crate) const ADVANCE_READ_MARKER_SQL: &str = r"
    UPDATE conversation_participants
    SET last_read_at = $4
    WHERE conversation_id = $1 AND user_id = $2
      AND EXISTS (
        SELECT 1 FROM chat_conversations c
        WHERE c.id = conversation_participants.conversation_id
          AND conversation_participants.tenant_id = c.tenant_id
          AND (c.tenant_id = $3 OR c.group_id IS NOT NULL)
      )
      AND (last_read_at IS NULL OR last_read_at < $4)";

/// Clear the marker (mark unread).
pub(crate) const CLEAR_READ_MARKER_SQL: &str = r"
    UPDATE conversation_participants
    SET last_read_at = NULL
    WHERE conversation_id = $1 AND user_id = $2
      AND EXISTS (
        SELECT 1 FROM chat_conversations c
        WHERE c.id = conversation_participants.conversation_id
          AND conversation_participants.tenant_id = c.tenant_id
          AND (c.tenant_id = $3 OR c.group_id IS NOT NULL)
      )";
