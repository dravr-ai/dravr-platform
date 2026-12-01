// ABOUTME: The agent-assignment statements: ensure a user's row, is-system, is-reachable, is-readable and is-on-the-team checks
// ABOUTME: A child of agents.rs, which re-exports them; the agents repository body runs them
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Give a user their own row for an agent; the user assigns themselves.
///
/// `$5` says whether the row is a team membership. Usage counters and the
/// favourite flag live on the same row, so usage makes sure a row exists
/// (`$5 = FALSE`) without ever making the agent a member, while creating,
/// activating or favouriting an agent is an explicit choice (`$5 = TRUE`)
/// that turns an existing usage row into a membership, counters kept. A row
/// that is already a member, or a usage row asked for again as usage, is
/// left alone, so `rows_affected` is 1 exactly when the row was created or
/// just became a membership.
pub(crate) const ENSURE_ASSIGNMENT_SQL: &str = r"
    INSERT INTO agent_assignments (id, agent_id, user_id, assigned_by, created_at, is_favorite, use_count, last_used_at, is_member)
    VALUES ($1, $2, $3, $3, $4, FALSE, 0, NULL, $5)
    ON CONFLICT (agent_id, user_id) DO UPDATE SET is_member = TRUE
    WHERE agent_assignments.is_member = FALSE AND excluded.is_member = TRUE
";

/// Whether an agent is a system agent.
pub(crate) const AGENT_IS_SYSTEM_SQL: &str =
    "SELECT 1 FROM agents WHERE id = $1 AND is_system = TRUE";

/// Whether the user `$3` can reach an agent from the tenant `$2`: a system
/// agent, or one of the tenant they own or have on their team. System agents
/// are pinned to the seed tenant but exposed to every tenant through the
/// catalogue, so usage, favourites and selection accept them unconditionally.
/// A tenant-mate's private agent is out of reach, so no write on it can give
/// the caller a row that reads it (carnet#1926).
pub(crate) const AGENT_REACHABLE_SQL: &str = r"
    SELECT 1 FROM agents WHERE id = $1 AND (
        is_system = TRUE
        OR (tenant_id = $2 AND (
            user_id = $3
            OR id IN (SELECT agent_id FROM agent_assignments WHERE user_id = $3 AND is_member = TRUE)
        ))
    )
";

/// Whether the user `$2` can read an agent, whatever tenant they act from: a
/// system agent, one they own, or one on their team. With `$2` NULL, nobody's
/// choice, only a system agent is. For a group's agent, whose chooser has read
/// it from their own tenant before the write: the group may be another
/// tenant's, and only a membership can have ended since.
pub(crate) const AGENT_READABLE_SQL: &str = r"
    SELECT 1 FROM agents WHERE id = $1 AND (
        is_system = TRUE
        OR user_id = $2
        OR id IN (SELECT agent_id FROM agent_assignments WHERE user_id = $2 AND is_member = TRUE)
    )
";

/// Whether an agent of the caller's tenant is on the caller's team. The
/// tenant join keeps an agent id from another tenant answering the same as a
/// nonexistent one; a usage-only row is not a membership.
pub(crate) const AGENT_ASSIGNED_IN_TENANT_SQL: &str = r"
    SELECT 1 FROM agent_assignments ca
    INNER JOIN agents c ON c.id = ca.agent_id
    WHERE ca.agent_id = $1 AND ca.user_id = $2 AND c.tenant_id = $3 AND ca.is_member = TRUE
";
