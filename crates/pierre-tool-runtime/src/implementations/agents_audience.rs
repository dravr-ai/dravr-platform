// ABOUTME: The coach-tool audience rule as the agent tools apply it to their caller
// ABOUTME: An athlete never lists, finds or activates an agent written for a coach

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::errors::AppResult;
use pierre_core::models::agents::Agent;
use pierre_core::models::TenantId;
use pierre_services::agent_selection::{
    bind_own_conversation, record_agent_switch, AgentSelectionSource,
};
use pierre_services::agents::{is_hidden_coach_tool, retain_visible_agents};
use pierre_services::lead_offer::settle_after_hand_pick;
use tracing::warn;

use crate::context::ToolExecutionContext;

/// `items` without the coach-facing agents the caller may not see — the same
/// rule as `GET /api/agents`; `agent_of` reads each item's agent.
pub(super) async fn visible_to_caller<T, F>(
    ctx: &ToolExecutionContext,
    mut items: Vec<T>,
    agent_of: F,
) -> Vec<T>
where
    T: Send,
    F: Fn(&T) -> &Agent + Send,
{
    let users = ctx.resources.data().repos().users.clone();
    retain_visible_agents(users.as_ref(), ctx.user_id, &mut items, agent_of).await;
    items
}

/// Why the call may not change who answers, or `None` when it may: outside
/// any chat turn, and in a private conversation.
///
/// A shared conversation's agent is the group's, which `/agent add` changes
/// for an owner or admin who typed it, never a model reading one member's
/// sentence. A chat turn with no conversation bound is a write composed apart
/// from a coach's thread about one athlete: a switch there would move the
/// coach's own selection and leave the thread as it was.
pub(super) fn switch_refusal(ctx: &ToolExecutionContext) -> Option<&'static str> {
    match (ctx.conversation_id.is_some(), ctx.turn_direct_message) {
        (true, Some(true)) | (false, None) => None,
        (true, _) => Some(
            "This conversation is shared, and its agent is the group's: nothing changed. An \
             owner or admin of the group changes it by typing /agent add and the agent's \
             @handle in the group.",
        ),
        (false, Some(_)) => Some(
            "The agent of a coach's thread about an athlete is not changed from here: nothing \
             changed. The coach changes it by typing /agent.",
        ),
    }
}

/// Activate `agent_id` for the caller, and on a chat turn hand it the open
/// conversation, as `/agent add` does (carnet#2194).
///
/// A coach-facing agent the caller may not see reads as one that does not
/// exist, as on every list.
///
/// The caller has ruled out a [`switch_refusal`].
///
/// # Errors
///
/// Returns the repository error if the lookup, the activation or the binding
/// of the conversation fails.
pub(super) async fn activate_visible_agent(
    ctx: &ToolExecutionContext,
    agent_id: &str,
    tenant_id: TenantId,
) -> AppResult<Option<Agent>> {
    let agents = ctx.resources.agents_manager();
    let users = ctx.resources.data().repos().users.clone();
    if is_hidden_coach_tool(agents, users.as_ref(), agent_id, ctx.user_id, tenant_id).await? {
        return Ok(None);
    }
    let from = ctx
        .resources
        .data()
        .repos()
        .tenants
        .get_selected_agent(tenant_id, ctx.user_id)
        .await?;
    let activated = agents
        .activate_agent(agent_id, ctx.user_id, tenant_id)
        .await?;
    // The activation moved the lead whether or not a conversation is open.
    if activated.is_some() {
        settle_after_hand_pick(ctx.resources.data().repos(), tenant_id, ctx.user_id).await;
    }
    if let (Some(_), Some(conversation_id)) = (&activated, ctx.conversation_id.as_deref()) {
        bind_own_conversation(
            ctx.resources.data().repos().chat.as_ref(),
            conversation_id,
            ctx.conversation_tenant_id
                .map_or(tenant_id, TenantId::from_uuid),
            ctx.user_id,
            Some(agent_id),
        )
        .await?;
        // The switch is saved: a failed usage count must not report it undone.
        if let Err(e) = record_agent_switch(
            agents,
            agent_id,
            ctx.user_id,
            tenant_id,
            AgentSelectionSource::ChatRequest,
            from.as_deref(),
        )
        .await
        {
            warn!(agent_id, error = %e, "failed to record coach usage from a chat switch");
        }
    }
    Ok(activated)
}
