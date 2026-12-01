// ABOUTME: The hidden-agent statements: hide, show again, and the caller's hidden list
// ABOUTME: A child of agents so agent_columns! is in scope; agents.rs re-exports them

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Hide an agent from a user's list.
pub(crate) const HIDE_AGENT_SQL: &str = r"
    INSERT INTO user_agent_preferences (id, user_id, agent_id, is_hidden, created_at)
    VALUES ($1, $2, $3, TRUE, $4)
    ON CONFLICT (user_id, agent_id) DO UPDATE SET is_hidden = TRUE
";

/// Show a hidden agent again. `user_agent_preferences` has no tenant column:
/// the hidden set is a per-user preference and the handler gates the tenant.
pub(crate) const SHOW_AGENT_SQL: &str =
    "DELETE FROM user_agent_preferences WHERE agent_id = $1 AND user_id = $2 AND is_hidden = TRUE";

/// The agents a user hid and can still read, by title: the read of
/// `GET_AGENT_SQL`, so a hide row left from an ended membership never shows
/// an agent that has become private to someone else.
pub(crate) const LIST_HIDDEN_AGENTS_SQL: &str = concat!(
    "SELECT ",
    agent_columns!("c."),
    " FROM agents c
    INNER JOIN user_agent_preferences ucp ON c.id = ucp.agent_id
    WHERE ucp.user_id = $1 AND ucp.is_hidden = TRUE AND (
        (c.user_id = $1 AND c.tenant_id = $2)
        OR c.is_system = TRUE
        OR c.id IN (SELECT agent_id FROM agent_assignments WHERE user_id = $1 AND is_member = TRUE)
    )
    ORDER BY c.title"
);
