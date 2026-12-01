// ABOUTME: What the end of a membership takes with it: the selection, the own conversations and the groups of whoever can no longer read the agent
// ABOUTME: Run by every write that ends one (unassign, Store leave, unpublish), in its transaction; agents.rs re-exports them

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Clear the selection of everyone who selected the agent `$1` and can no
/// longer read it: not its owner, and no member. A system agent, which anyone
/// reads, keeps every selection. Keyed by the agent id, whatever tenant the
/// selection was made in: a membership belongs to none.
pub(crate) const CLEAR_UNREADABLE_SELECTIONS_SQL: &str = "UPDATE tenant_users \
     SET selected_agent_id = NULL WHERE selected_agent_id = $1 \
     AND EXISTS (SELECT 1 FROM agents a WHERE a.id = $1 AND a.is_system = FALSE) \
     AND NOT EXISTS (SELECT 1 FROM agents own \
         WHERE own.id = $1 AND own.user_id = tenant_users.user_id) \
     AND NOT EXISTS (SELECT 1 FROM agent_assignments held WHERE held.agent_id = $1 \
         AND held.user_id = tenant_users.user_id AND held.is_member = TRUE)";

/// [`CLEAR_UNREADABLE_SELECTIONS_SQL`] for the conversations bound to the
/// agent: each is detached. A room's row and a subject thread stay: the agent
/// they run is their group's matter.
pub(crate) const DETACH_UNREADABLE_CONVERSATIONS_SQL: &str = "UPDATE chat_conversations \
     SET agent_id = NULL WHERE agent_id = $1 AND group_id IS NULL AND subject_group_id IS NULL \
     AND EXISTS (SELECT 1 FROM agents a WHERE a.id = $1 AND a.is_system = FALSE) \
     AND NOT EXISTS (SELECT 1 FROM agents own \
         WHERE own.id = $1 AND own.user_id = chat_conversations.user_id) \
     AND NOT EXISTS (SELECT 1 FROM agent_assignments held WHERE held.agent_id = $1 \
         AND held.user_id = chat_conversations.user_id AND held.is_member = TRUE)";

/// End the memberships people gave themselves on someone else's agent `$1`
/// (favouriting or activating it), once nothing offers it to them. An access
/// someone else assigned, or that records nobody, stays, as does every
/// membership of a system agent. Never a Store install: installing an agent
/// another user published has only ever made a copy.
pub(crate) const END_SELF_JOINS_SQL: &str = "UPDATE agent_assignments SET is_member = FALSE \
     WHERE agent_id = $1 AND is_member = TRUE AND assigned_by = user_id \
     AND EXISTS (SELECT 1 FROM agents a WHERE a.id = $1 AND a.is_system = FALSE \
         AND a.user_id <> agent_assignments.user_id)";

/// The groups running the agent `$1` that none of their admins can read once
/// [`END_SELF_JOINS_SQL`] has run, and one of them reached by themselves: no
/// owner or admin of the group (its `owner_id`, or a member who has not left
/// with the role owner or admin) owns the agent or holds a membership of it
/// that stays, and at least one holds a row of it they gave themselves: a
/// membership, one they left since, or their usage. Archived groups count like
/// live ones. Never a system agent's: anyone reads that.
///
/// The rule of step 1 of migration 20261201150000, for one agent whose listing
/// has just been withdrawn, so a group ends the same way on either side of
/// that migration.
pub(crate) const SELF_JOINED_GROUPS_SQL: &str = "SELECT g.id AS id FROM coaching_groups g \
     JOIN agents a ON a.id = g.agent_id \
     WHERE g.agent_id = $1 AND a.is_system = FALSE AND a.user_id <> g.owner_id \
     AND NOT EXISTS (SELECT 1 FROM coaching_group_members gm \
         WHERE gm.group_id = g.id AND gm.user_id = a.user_id \
         AND gm.left_at IS NULL AND gm.role IN ('owner', 'admin')) \
     AND NOT EXISTS (SELECT 1 FROM agent_assignments held \
         WHERE held.agent_id = a.id AND held.is_member = TRUE \
         AND (held.assigned_by IS NULL OR held.assigned_by <> held.user_id) \
         AND (held.user_id = g.owner_id OR EXISTS ( \
             SELECT 1 FROM coaching_group_members gm \
             WHERE gm.group_id = g.id AND gm.user_id = held.user_id \
             AND gm.left_at IS NULL AND gm.role IN ('owner', 'admin')))) \
     AND EXISTS (SELECT 1 FROM agent_assignments held \
         WHERE held.agent_id = a.id AND held.assigned_by = held.user_id \
         AND (held.user_id = g.owner_id OR EXISTS ( \
             SELECT 1 FROM coaching_group_members gm \
             WHERE gm.group_id = g.id AND gm.user_id = held.user_id \
             AND gm.left_at IS NULL AND gm.role IN ('owner', 'admin'))))";

/// Move the group `$3` off the agent `$2` onto `$1`, unless an admin has moved
/// it already.
pub(crate) const REPOINT_GROUP_SQL: &str =
    "UPDATE coaching_groups SET agent_id = $1 WHERE id = $3 AND agent_id = $2";
