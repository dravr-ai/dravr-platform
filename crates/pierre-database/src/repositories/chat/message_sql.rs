// ABOUTME: The chat message statements: the write, stamped with its record and its unknown mark, the touch, the plain reads
// ABOUTME: Run by impl_chat_message_write!, the agent welcome and impl_chat_repository!; re-exported from the chat module

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Insert a message only when the caller is a participant of the
/// conversation in this tenant, authored by that participant (`$10`), and
/// marked as written with its record of the reads it carries, recorded
/// beside it in the same transaction (carnet#1511 calls 17 and 19), and with
/// its unknown mark: `$20` the origin of the oldest one its turn replayed,
/// `NULL` for none, recorded either way (`unknown_recorded`, carnet#2041).
///
/// No row written means the caller is no participant, or a row already stands
/// under that id (carnet#2136).
pub(crate) const ADD_MESSAGE_SQL: &str = r"
    INSERT INTO chat_messages (id, conversation_id, role, content, token_count, finish_reason, created_at, prompt_tokens, model, content_blocks, first_party_only, channel_type, about_user_id, turn_attempted_write, author_user_id, audience_recorded, ai_consent_sources, answered_by, answered_by_tenant_id, unknown_origin_message_id, unknown_recorded)
    SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $12, $13, $14, $15, $16, $10, TRUE, $17, $18, $19, $20, TRUE
    WHERE EXISTS (
        SELECT 1 FROM chat_conversations c
        JOIN conversation_participants p ON p.conversation_id = c.id
        WHERE c.id = $2 AND c.tenant_id = $11 AND p.user_id = $10 AND p.tenant_id = $11
    )
    ON CONFLICT (id) DO NOTHING";

/// Touch the conversation and add the message's tokens to its total.
pub(crate) const BUMP_CONVERSATION_TOKENS_SQL: &str = r"
    UPDATE chat_conversations
    SET updated_at = $1, total_tokens = total_tokens + $2
    WHERE id = $3 AND tenant_id = $4";

/// Touch the conversation.
pub(crate) const TOUCH_CONVERSATION_SQL: &str = r"
    UPDATE chat_conversations
    SET updated_at = $1
    WHERE id = $2 AND tenant_id = $3";

/// Every message of a conversation, oldest first, for a participant.
pub(crate) const GET_MESSAGES_SQL: &str = concat!(
    "SELECT ",
    message_columns!(),
    " FROM chat_messages m \
     JOIN chat_conversations c ON m.conversation_id = c.id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.conversation_id = $1 AND ",
    participant_scope!(),
    " ORDER BY m.created_at ASC, m.id ASC"
);

/// The newest `$4` messages of a conversation, newest first, for a
/// participant; the caller reverses them.
pub(crate) const GET_RECENT_MESSAGES_SQL: &str = concat!(
    "SELECT ",
    message_columns!(),
    " FROM chat_messages m \
     JOIN chat_conversations c ON m.conversation_id = c.id \
     JOIN conversation_participants p ON p.conversation_id = c.id \
     WHERE m.conversation_id = $1 AND (m.first_party_only = FALSE OR $5) AND ",
    participant_scope!(),
    " ORDER BY m.created_at DESC, m.id DESC \
     LIMIT $4"
);
