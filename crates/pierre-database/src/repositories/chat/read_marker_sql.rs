// ABOUTME: Statements over a participant's read marker in a conversation: advance it, and clear it
// ABOUTME: Run by impl_chat_repository!; re-exported from the chat repository module

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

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
