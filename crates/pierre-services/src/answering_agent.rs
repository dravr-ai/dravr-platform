// ABOUTME: Which agent may answer in a conversation: its bound agent while the owner can read it, else its room's current agent
// ABOUTME: The one rule the turn, its introduction, a resumed reply and a carried-over binding ask
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The agent a conversation is answered by.
//!
//! A conversation stores the id of the agent it is bound to, and the binding
//! outlives what allowed it: an assignment ends, a listing is unpublished, a
//! group changes its agent, a member leaves. So the binding is checked when it
//! is used, never trusted because it is stored.
//!
//! A bound agent answers while one of these holds:
//!
//! - the conversation's owner can read it (`AgentsRepository::get_by_id`) in
//!   the tenant the turn runs in, where an agent's runtime resolves;
//! - it is the current agent of the conversation's group, or of the group a
//!   coach's thread about an athlete is bound through, and that group admits
//!   the sender: a live member of an active group, or its coach. The group's
//!   agent resolves in whichever tenant holds it (carnet#1909).
//!
//! Otherwise the conversation reads as bound to none: its group's current
//! agent answers in a room, and nobody elsewhere.
//!
//! A room is where athletes talk, so an agent written for coaches never
//! answers in one (carnet#910): a room row bound to one takes its group's
//! agent, and a group whose own agent is one answers as nobody. A coach's
//! thread about an athlete is read by that coach, and keeps it.
//!
//! The conversation list answers the same question in SQL, where it names the
//! answering agent of a page of rows
//! (`pierre_database::repositories::chat_list`).

use pierre_core::errors::AppResult;
use pierre_core::models::agents::Agent;
use pierre_core::models::{ConversationRecord, TenantId};
use pierre_core::uuid_utils;
use pierre_database::RepositoryRegistry;

/// The agent `conversation` is bound to, when it may answer `sender` there.
///
/// `tenant` is the one the turn reads the conversation under.
///
/// # Errors
///
/// Returns the repository error when the agent or the group cannot be read,
/// and an error when the owner's or the sender's id is not a uuid.
pub async fn bound_agent(
    repos: &RepositoryRegistry,
    conversation: &ConversationRecord,
    sender: &str,
    tenant: TenantId,
) -> AppResult<Option<Agent>> {
    let Some(agent_id) = conversation.agent_id.as_deref() else {
        return Ok(None);
    };
    let owner = uuid_utils::parse_uuid(&conversation.user_id)?;
    // An assignment reads across tenants, a runtime does not resolve across
    // them: an agent of another tenant is not one the owner's turn can run.
    let in_room = conversation.group_id.is_some();
    let readable = repos
        .agents
        .get_by_id(agent_id, owner, tenant)
        .await?
        .filter(|agent| agent.is_system || agent.tenant_id == tenant.to_string())
        .filter(|agent| !(in_room && agent.is_coach_facing()));
    if readable.is_some() {
        return Ok(readable);
    }
    let of_group = match (
        conversation.group_id.as_deref(),
        conversation.subject_group_id,
    ) {
        (Some(room), _) => room_agent(repos, room, sender, tenant).await?,
        (None, Some(subject)) => group_agent(repos, &subject.to_string(), sender, tenant).await?,
        (None, None) => None,
    };
    Ok(of_group.filter(|agent| agent.id.to_string() == agent_id))
}

/// The agent that answers `sender` in `conversation`: [`bound_agent`], else
/// the current agent of the room's group.
///
/// # Errors
///
/// As [`bound_agent`].
pub async fn answering_agent(
    repos: &RepositoryRegistry,
    conversation: &ConversationRecord,
    sender: &str,
    tenant: TenantId,
) -> AppResult<Option<Agent>> {
    let bound = bound_agent(repos, conversation, sender, tenant).await?;
    match (bound, conversation.group_id.as_deref()) {
        (None, Some(group_id)) => room_agent(repos, group_id, sender, tenant).await,
        (bound, _) => Ok(bound),
    }
}

/// The agent the room of group `group_id` answers `sender` as: the group's
/// current agent, unless it is written for coaches.
///
/// # Errors
///
/// Returns the repository error when the group or its agent cannot be read,
/// and an error when the sender's id is not a uuid.
pub(crate) async fn room_agent(
    repos: &RepositoryRegistry,
    group_id: &str,
    sender: &str,
    tenant: TenantId,
) -> AppResult<Option<Agent>> {
    Ok(group_agent(repos, group_id, sender, tenant)
        .await?
        .filter(|agent| !agent.is_coach_facing()))
}

/// The current agent of group `group_id`, for a `sender` the group admits.
///
/// # Errors
///
/// Returns the repository error when the group or its agent cannot be read,
/// and an error when the sender's id is not a uuid.
async fn group_agent(
    repos: &RepositoryRegistry,
    group_id: &str,
    sender: &str,
    tenant: TenantId,
) -> AppResult<Option<Agent>> {
    let sender = uuid_utils::parse_uuid(sender)?;
    let groups = repos.groups.as_ref();
    if !groups
        .admits_member_or_coach(group_id, sender, tenant)
        .await?
    {
        return Ok(None);
    }
    // A group is found by its id; the tenant argument filters nothing.
    match groups.get_group(group_id, tenant).await? {
        Some(group) if !group.agent_id.is_empty() => {
            repos
                .agents
                .get_group_agent(&group.agent_id, group_id)
                .await
        }
        _ => Ok(None),
    }
}
