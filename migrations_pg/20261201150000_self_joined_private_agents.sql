-- ABOUTME: Ends the memberships people gave themselves on someone else's private agent, with the bindings they left (carnet#1926); the PostgreSQL half
-- ABOUTME: The row stays with its counters, favourite and install history; migrations/ (same version) mirrors it
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- Favouriting or activating an agent makes the caller a member of it, and a
-- member reads the agent. Until carnet#1926 both accepted any agent of the
-- caller's tenant, so a tenant-mate could join, then read and copy, a private
-- agent nobody gave them. The code now refuses those writes; this ends the
-- memberships they left.
--
-- 1. A group moves off its agent when its admins could read it only by what
--    they gave themselves: the agent is not a system agent and has no
--    published listing, no owner or admin of the group (its owner_id, or a
--    member who has not left with the role owner or admin) owns it or holds a
--    membership of it that stays, and at least one of them holds a row of it
--    they assigned to themselves, whatever its is_member: a membership that
--    ends below, one they left since, or the usage row that read the agent
--    before carnet#1926. It runs the deployment's default from then on, the
--    first athlete-facing system agent by newest created_at then id; with none
--    it is left as it is. Archived groups move like live ones. The group's
--    conversations follow as they do on any change of its agent: a room row
--    still on the former agent is left bound to none, and a coach's thread
--    about a member takes the new one. An agent one of the group's admins can
--    still read stays, and so does one none of them holds such a row of. A
--    usage row does not say whether it came before the choice or from talking
--    to the agent once the group ran it: a group whose agent was chosen by an
--    admin who has since left it, and whose remaining admins only used that
--    agent, moves too. Nobody left to manage it can read what answers it.
--
-- 2. A membership ends when its agent is not a system agent, its holder does
--    not own the agent, they assigned it to themselves (assigned_by is their
--    own id), and the agent has no published listing, the only way its author
--    offers it to others. An agent that was published and no longer is counts
--    as private: no Store install is ended with it, since installing an agent
--    another user published has only ever made a copy the installer owns.
--    While an agent is published its self-made memberships stay, and
--    unpublishing it ends them, moving groups by the rule of step 1 and
--    counting installs by the rule below.
--
--    An access an admin gave is never touched: one whose assigned_by names
--    someone else, nor one whose assigned_by is NULL, which is what deleting
--    the admin who gave it leaves. Every membership of a system agent and of
--    one's own agent stays. Only is_member is written on an assignment.
--
--    The install count of a listing whose agent lost a membership this way is
--    read again from what is left: the members, its author on their own agent
--    aside, plus the copies forked from it. Subtracting would not do: a
--    membership made while the agent was no listing was never counted.
--
-- 3. A selection (tenant_users.selected_agent_id) of an agent its holder can
--    no longer read is cleared: not a system agent, not their own, no
--    membership.
--
-- 4. A conversation bound to such an agent of someone else's is detached, when
--    it is its owner's alone. A room's conversation and a coach's thread about
--    an athlete are left: the agent a group runs is the group's matter.
--
-- Each statement leaves no row it would match again, so a second run writes
-- nothing. One-way: an ended row cannot be told apart from one that only ever
-- counted usage, nor a cleared or moved pointer from one never set.
CREATE TEMP TABLE IF NOT EXISTS group_agent_moves (
    group_id UUID PRIMARY KEY,
    agent_id TEXT NOT NULL,
    successor_id TEXT NOT NULL
);
DELETE FROM group_agent_moves;

INSERT INTO group_agent_moves (group_id, agent_id, successor_id)
SELECT g.id, g.agent_id, successor.id
FROM coaching_groups g
JOIN agents a ON a.id = g.agent_id
JOIN agents successor ON successor.id = (
    SELECT s.id FROM agents s
    WHERE s.is_system = TRUE
      AND REPLACE(COALESCE(s.tags, ''), '"coach-tool"', '') = COALESCE(s.tags, '')
    ORDER BY s.created_at DESC, s.id
    LIMIT 1
)
WHERE a.is_system = FALSE
  AND NOT EXISTS (
      SELECT 1 FROM store_listings sl
      WHERE sl.agent_id = a.id
        AND sl.publish_status = 'published'
  )
  AND a.user_id <> g.owner_id
  AND NOT EXISTS (
      SELECT 1 FROM coaching_group_members gm
      WHERE gm.group_id = g.id
        AND gm.user_id = a.user_id
        AND gm.left_at IS NULL
        AND gm.role IN ('owner', 'admin')
  )
  AND NOT EXISTS (
      SELECT 1 FROM agent_assignments held
      WHERE held.agent_id = a.id
        AND held.is_member = TRUE
        AND (held.assigned_by IS NULL OR held.assigned_by <> held.user_id)
        AND (held.user_id = g.owner_id OR EXISTS (
            SELECT 1 FROM coaching_group_members gm
            WHERE gm.group_id = g.id
              AND gm.user_id = held.user_id
              AND gm.left_at IS NULL
              AND gm.role IN ('owner', 'admin')
        ))
  )
  AND EXISTS (
      SELECT 1 FROM agent_assignments held
      WHERE held.agent_id = a.id
        AND held.assigned_by = held.user_id
        AND (held.user_id = g.owner_id OR EXISTS (
            SELECT 1 FROM coaching_group_members gm
            WHERE gm.group_id = g.id
              AND gm.user_id = held.user_id
              AND gm.left_at IS NULL
              AND gm.role IN ('owner', 'admin')
        ))
  );

UPDATE chat_conversations
SET agent_id = CASE WHEN group_id IS NULL THEN (
        SELECT mv.successor_id FROM group_agent_moves mv
        WHERE mv.group_id = chat_conversations.subject_group_id
    ) ELSE NULL END
WHERE EXISTS (
    SELECT 1 FROM group_agent_moves mv
    WHERE mv.agent_id = chat_conversations.agent_id
      AND (mv.group_id = chat_conversations.group_id
          OR mv.group_id = chat_conversations.subject_group_id)
);

UPDATE coaching_groups
SET agent_id = (
    SELECT mv.successor_id FROM group_agent_moves mv
    WHERE mv.group_id = coaching_groups.id
)
WHERE id IN (SELECT mv.group_id FROM group_agent_moves mv);

DROP TABLE IF EXISTS group_agent_moves;

CREATE TEMP TABLE IF NOT EXISTS self_join_agents (
    agent_id TEXT PRIMARY KEY
);
DELETE FROM self_join_agents;

INSERT INTO self_join_agents (agent_id)
SELECT DISTINCT aa.agent_id
FROM agent_assignments aa
JOIN agents a ON a.id = aa.agent_id
WHERE aa.is_member = TRUE
  AND aa.assigned_by = aa.user_id
  AND a.is_system = FALSE
  AND a.user_id <> aa.user_id
  AND NOT EXISTS (
      SELECT 1 FROM store_listings sl
      WHERE sl.agent_id = aa.agent_id
        AND sl.publish_status = 'published'
  );

UPDATE agent_assignments
SET is_member = FALSE
WHERE is_member = TRUE
  AND assigned_by = user_id
  AND EXISTS (
      SELECT 1 FROM agents a
      WHERE a.id = agent_assignments.agent_id
        AND a.is_system = FALSE
        AND a.user_id <> agent_assignments.user_id
  )
  AND NOT EXISTS (
      SELECT 1 FROM store_listings sl
      WHERE sl.agent_id = agent_assignments.agent_id
        AND sl.publish_status = 'published'
  );

UPDATE store_listings
SET install_count = (
    SELECT COUNT(*) FROM agent_assignments aa
    WHERE aa.agent_id = store_listings.agent_id AND aa.is_member = TRUE
      AND NOT EXISTS (
          SELECT 1 FROM agents own
          WHERE own.id = aa.agent_id AND own.user_id = aa.user_id
            AND own.is_system = FALSE
      )
) + (
    SELECT COUNT(*) FROM agents copy
    WHERE copy.forked_from = store_listings.agent_id
)
WHERE agent_id IN (SELECT ended.agent_id FROM self_join_agents ended);

DROP TABLE IF EXISTS self_join_agents;

UPDATE tenant_users
SET selected_agent_id = NULL
WHERE EXISTS (
      SELECT 1 FROM agents a
      WHERE a.id = tenant_users.selected_agent_id
        AND a.is_system = FALSE
        AND a.user_id <> tenant_users.user_id
  )
  AND NOT EXISTS (
      SELECT 1 FROM agent_assignments held
      WHERE held.agent_id = tenant_users.selected_agent_id
        AND held.user_id = tenant_users.user_id
        AND held.is_member = TRUE
  );

UPDATE chat_conversations
SET agent_id = NULL
WHERE group_id IS NULL
  AND subject_group_id IS NULL
  AND EXISTS (
      SELECT 1 FROM agents a
      WHERE a.id = chat_conversations.agent_id
        AND a.is_system = FALSE
        AND a.user_id <> chat_conversations.user_id
  )
  AND NOT EXISTS (
      SELECT 1 FROM agent_assignments held
      WHERE held.agent_id = chat_conversations.agent_id
        AND held.user_id = chat_conversations.user_id
        AND held.is_member = TRUE
  );
