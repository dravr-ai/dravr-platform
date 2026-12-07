// ABOUTME: The coaching-group and channel-thread statements: bind a group, find a group's thread, a channel's newest thread
// ABOUTME: Run by impl_chat_repository!; re-exported from the chat repository module

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Bind a conversation to a coaching group, or unbind it. A thread bound to
/// one athlete is never made a room: its replies would reach every member.
/// `PostgreSQL`'s CHECK refuses that row as well; on `SQLite` this predicate is
/// the only guard.
pub(crate) const SET_GROUP_ID_SQL: &str = r"
    UPDATE chat_conversations
    SET group_id = $1
    WHERE id = $2 AND tenant_id = $3
      AND ($1 IS NULL OR subject_user_id IS NULL)";

/// A user's own active conversation bound to one coaching group in a tenant,
/// most recently active first.
pub(crate) const FIND_GROUP_CONVERSATION_SQL: &str = concat!(
    "SELECT ",
    conversation_columns!(),
    " FROM chat_conversations c \
     WHERE c.user_id = $1 AND c.tenant_id = $2 AND c.group_id = $3 \
       AND c.archived_at IS NULL \
     ORDER BY c.updated_at DESC \
     LIMIT 1"
);

/// The thread a channel continues when a message names none, newest first.
pub(crate) const LATEST_CHANNEL_THREAD_SQL: &str = concat!(
    "SELECT ",
    conversation_columns!(),
    " FROM chat_conversations c \
     WHERE c.user_id = $1 AND c.tenant_id = $2 AND c.channel_type = $3 \
       AND c.archived_at IS NULL AND c.group_id IS NULL AND c.subject_user_id IS NULL \
     ORDER BY c.updated_at DESC, c.id DESC \
     LIMIT 1"
);
