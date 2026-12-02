// ABOUTME: What an agent delete, or an edit making it coach-facing, does with the conversations and groups running the agent
// ABOUTME: The statements, the row lock and the refusals; run by impl_agent_lifecycle's delete and edit helpers
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `chat_conversations.agent_id` and `coaching_groups.agent_id` carry no
//! `ON DELETE` rule, and a group's is `NOT NULL`: a row left on the agent
//! blocks its delete, so each one is moved or let go of first, in the
//! delete's own transaction.
//!
//! An edit that makes an agent coach-facing (carnet#910) meets the same rows:
//! a group's athletes are never answered by one.

use pierre_core::errors::AppError;
use pierre_core::models::agents::Agent;
use pierre_core::models::TenantId;

use super::reference::{agent_in_use, agent_write_error, is_reference_violation};

/// What a group does when it cannot follow the deleted agent to its origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StrandedGroups {
    /// It runs the deployment's default, the first athlete-facing system
    /// agent: the owner of a private agent may always delete it (carnet#1924).
    MoveToDefault,
    /// The delete is refused: no group is moved off a system agent without an
    /// admin choosing where it goes (carnet#1923).
    Refuse,
}

/// How a deleted agent lets go of what runs on it.
#[derive(Debug)]
pub(crate) struct AgentRelease<'release> {
    /// The tenant the delete runs in.
    pub tenant_id: TenantId,
    /// The agent it was forked from, when the deleting owner can read it: it
    /// takes the conversations whose own owner can read it too.
    pub origin: Option<&'release str>,
    /// That origin when athletes may be answered by it, which takes its
    /// groups and the room conversations.
    pub group_origin: Option<&'release str>,
    /// What happens to a group the origin cannot take.
    pub stranded: StrandedGroups,
}

/// The agent a user's own agent was forked from (NULL when it is no fork) and
/// whether it is a system agent; no row when the user does not own the agent
/// in the tenant.
pub(crate) const OWNED_AGENT_LINEAGE_SQL: &str = "SELECT forked_from, is_system FROM agents \
     WHERE id = $1 AND user_id = $2 AND tenant_id = $3";

/// Hold the agent `$1` for a transaction that decides by what runs on it, and
/// read its tags. `$lock` is the backend's clause. On `PostgreSQL`,
/// `FOR UPDATE` waits out every insert and update in flight that names the
/// agent (their foreign-key checks share the row's key) and holds off the next
/// until the transaction ends, while `FOR KEY SHARE` is the lock of such a
/// write, taken early: it waits out a transaction holding the agent the first
/// way. Neither on `SQLite`, whose `BEGIN IMMEDIATE` already holds the one
/// write lock. Empty reads the tags of an agent the transaction's own write
/// holds already.
///
/// An agent's row is the first thing a transaction that changes several rows
/// about it locks, so two such transactions meet there and nowhere else. One
/// that takes two agents takes a fork's origin before the fork, the order the
/// origin's own delete meets them in.
macro_rules! agent_row_lock_sql {
    ($lock:literal) => {
        concat!("SELECT tags FROM agents WHERE id = $1 ", $lock)
    };
}
pub(crate) use agent_row_lock_sql;

/// Hand the conversations that ran on a deleted agent (`$1`) to its origin
/// when the delete's tenant (`$4`) can run it and the conversation's own owner
/// can read it, else detach them: an origin private to someone else is never
/// handed on with the copy. A room conversation, which a group's athletes
/// read, takes the athlete-facing origin (`$3`); any other takes the origin
/// itself (`$2`); either is NULL when there is none. The conversations of a
/// group running the agent stay: [`FOLLOW_GROUP_AGENT_SQL`] moves them with
/// their group, so this runs before [`REPOINT_AGENT_GROUPS_SQL`]. Keyed by the
/// agent id, whatever tenant a conversation was opened under.
pub(crate) const HAND_ON_AGENT_CONVERSATIONS_SQL: &str = "UPDATE chat_conversations \
     SET agent_id = (SELECT o.id FROM agents o \
         WHERE o.id = CASE WHEN chat_conversations.group_id IS NULL THEN $2 ELSE $3 END \
         AND (o.is_system = TRUE OR (o.tenant_id = $4 \
             AND (o.user_id = chat_conversations.user_id OR EXISTS ( \
                 SELECT 1 FROM agent_assignments m WHERE m.agent_id = o.id \
                 AND m.user_id = chat_conversations.user_id AND m.is_member = TRUE))))) \
     WHERE agent_id = $1 AND NOT EXISTS (SELECT 1 FROM coaching_groups g \
         WHERE g.id = COALESCE(chat_conversations.group_id, chat_conversations.subject_group_id) \
         AND g.agent_id = $1)";

/// Hand the coaching groups that run on a deleted agent (`$1`) to another
/// (`$2`): those of the delete's tenant when that tenant can run it and the
/// group's owner can read it, those of any other tenant (carnet#1919) only
/// when it is a system agent, so none is moved onto an agent private to
/// someone its admins never chose. An archived group moves like a live one.
/// `$3` is the tenant as `coaching_groups` stores it (TEXT on both engines),
/// `$4` the same tenant as `agents` stores it.
pub(crate) const REPOINT_AGENT_GROUPS_SQL: &str = "UPDATE coaching_groups SET agent_id = $2 \
     WHERE agent_id = $1 AND EXISTS (SELECT 1 FROM agents o WHERE o.id = $2 \
     AND (o.is_system = TRUE OR (o.tenant_id = $4 AND coaching_groups.tenant_id = $3 \
         AND (o.user_id = coaching_groups.owner_id OR EXISTS ( \
             SELECT 1 FROM agent_assignments m WHERE m.agent_id = o.id \
             AND m.user_id = coaching_groups.owner_id AND m.is_member = TRUE)))))";

/// A group of any tenant, archived or not, running on the agent `$1`.
pub(crate) const AGENT_GROUPS_LEFT_SQL: &str =
    "SELECT id FROM coaching_groups WHERE agent_id = $1 LIMIT 1";

/// Take the conversations still on the deleted agent (`$1`) to their group:
/// the room rows and subject threads [`HAND_ON_AGENT_CONVERSATIONS_SQL`] left.
/// A room row is left unbound, which is how a room answers with whatever agent
/// its group runs now and later; a subject thread, whose agent is its own
/// column, takes the agent the group runs.
pub(crate) const FOLLOW_GROUP_AGENT_SQL: &str = "UPDATE chat_conversations \
     SET agent_id = (SELECT g.agent_id FROM coaching_groups g \
         WHERE g.id = chat_conversations.subject_group_id) \
     WHERE agent_id = $1 \
     AND COALESCE(chat_conversations.group_id, chat_conversations.subject_group_id) IS NOT NULL";

/// Unbind the room conversations on the agent `$1`, of any tenant: their
/// rooms answer with their group's agent. For an agent that is becoming
/// coach-facing, which no room's athletes may be answered by.
pub(crate) const DETACH_ROOM_CONVERSATIONS_SQL: &str = "UPDATE chat_conversations \
     SET agent_id = NULL WHERE agent_id = $1 AND group_id IS NOT NULL";

/// Whether the tags stored in column `$tags` make an agent coach-facing, as
/// [`coach_facing`] reads them: they are a JSON list stored as text on both
/// engines, so the quoted tag matches only a whole tag. `REPLACE`, because
/// `SQLite`'s `LIKE` ignores case and `PostgreSQL`'s does not.
macro_rules! coach_tool_tagged {
    ($tags:literal) => {
        concat!(
            "REPLACE(COALESCE(",
            $tags,
            ", ''), '\"coach-tool\"', '') <> COALESCE(",
            $tags,
            ", '')"
        )
    };
}
pub(crate) use coach_tool_tagged;

/// Whether an agent carrying `tags` is coach-facing, as
/// [`Agent::is_coach_facing`] reads a stored one.
pub(crate) fn coach_facing(tags: &[String]) -> bool {
    tags.iter().any(|tag| tag == Agent::COACH_TOOL_TAG)
}

/// The refusal of a delete that would leave a group without an agent.
pub(crate) fn agent_runs_a_group() -> AppError {
    AppError::invalid_input(
        "A coaching group still runs on this agent: move the group to another agent first",
    )
}

/// The refusal of an edit that would put a coach-facing agent in front of a
/// group's athletes (carnet#910).
pub(crate) fn agent_answers_a_group() -> AppError {
    AppError::invalid_input(
        "A coaching group runs on this agent, so it cannot become coach-facing: \
         move the group to another agent first",
    )
}

/// The refusal of a group agent that is coach-facing, asked before the group's
/// write and again once it is made (carnet#910): a group's athletes talk to
/// its agent.
#[must_use]
pub fn agent_cannot_answer_a_group() -> AppError {
    AppError::invalid_input("A coach-facing agent cannot answer a group's athletes")
}

/// The error a statement of an agent delete reports.
///
/// A foreign-key violation means a row named an agent that this delete, or a
/// concurrent one of its origin or of the default agent, removes. Nothing says
/// the row is a group's, so the refusal does not either, and it is never a
/// 500: the same delete run again reads the rows as they now are. A deadlock
/// with a concurrent write reads the same.
pub(crate) fn agent_delete_error(what: &str, error: &sqlx::Error) -> AppError {
    if is_reference_violation(error) {
        agent_in_use()
    } else {
        agent_write_error(what, error)
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::errors::ErrorCode;

    use super::*;
    use crate::repositories::agents::reference::tests::{deadlock, reference_violation};

    /// A row of a conversation or of nobody's group blocked the delete, or
    /// another write did: the refusal must not send an admin looking for a
    /// group.
    #[tokio::test]
    async fn a_foreign_key_or_deadlock_refusal_claims_no_group() {
        for error in [reference_violation().await, deadlock()] {
            let refused = agent_delete_error("delete coach", &error);
            assert_eq!(refused.code, ErrorCode::InvalidInput, "{refused}");
            assert!(!refused.message.contains("group"), "{refused}");
            assert!(refused.message.contains("try again"), "{refused}");
        }
        let fault = agent_delete_error("delete coach", &sqlx::Error::PoolClosed);
        assert_eq!(fault.code, ErrorCode::DatabaseError, "{fault}");
    }

    #[test]
    fn only_the_coach_tool_tag_is_coach_facing() {
        let tags = |tags: &[&str]| tags.iter().map(|&tag| tag.to_owned()).collect::<Vec<_>>();
        assert!(coach_facing(&tags(&["roster", Agent::COACH_TOOL_TAG])));
        assert!(!coach_facing(&tags(&["roster", "coach"])));
        assert!(!coach_facing(&[]));
    }
}
