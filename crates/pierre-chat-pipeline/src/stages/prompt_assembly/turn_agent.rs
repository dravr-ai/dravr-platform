// ABOUTME: Which agent a chat turn answers as: a mentioned agent, the conversation's bound one, or the room's group agent
// ABOUTME: A group's own agent resolves in whichever tenant holds it, so a room runs the agent its owner chose (carnet#1909)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The agent a turn answers as.
//!
//! Split out of [`super`] when a room's turns learned to run their group's
//! own agent (carnet#1909).

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::agents::Agent;
use pierre_core::models::{AgentRuntimeContext, TenantId};
use pierre_database::database::ConversationRecord;

use super::localize_startup_query;
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

/// The runtime context of group `group_id`'s own agent, in whichever tenant
/// holds it: the one its owner created in the room lives under the owner's
/// tenant, the room's conversation under the bot's or a member's
/// (carnet#1909). `bound`, when given, must be that agent: a conversation
/// bound to any other agent of another tenant still resolves to none.
async fn room_agent_ctx(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    group_id: &str,
    bound: Option<&str>,
) -> AppResult<Option<AgentRuntimeContext>> {
    let agent_id = match bound {
        Some(agent_id) => agent_id.to_owned(),
        // A group is found by its id; the tenant argument filters nothing.
        None => match ctx
            .repos
            .groups
            .get_group(group_id, input.conversation_tenant_id)
            .await?
        {
            Some(group) if !group.agent_id.is_empty() => group.agent_id,
            _ => return Ok(None),
        },
    };
    let agents = &ctx.repos.agents;
    let Some(agent) = agents.get_group_agent(&agent_id, group_id).await? else {
        return Ok(None);
    };
    agents
        .get_agent_runtime_context(&agent_id, agent_tenant(&agent)?)
        .await
}

/// The tenant that holds `agent`, which a group's own agent resolves in.
fn agent_tenant(agent: &Agent) -> AppResult<TenantId> {
    TenantId::parse_str(&agent.tenant_id)
        .map_err(|e| AppError::internal(format!("Agent {} has an invalid tenant: {e}", agent.id)))
}

/// Resolve the agent runtime context this turn answers as.
///
/// A mentioned agent arrives with its context already resolved — in the
/// athlete's own tenant, where the install lives, so a `@handle` turn on a
/// shared messaging room reads the athlete's copy rather than looking for it
/// under the bot's tenant. Otherwise the conversation's bound agent resolves
/// under the conversation's tenant, as every turn did before mentions existed,
/// or, in a group's room, as the group's own agent in whichever tenant holds
/// it (carnet#1909).
///
/// `locale` is the turn's resolved locale: the startup query a catalogue
/// agent opens with is read in it, English when the locale has none.
pub(crate) async fn resolve_turn_agent_ctx(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    conv: &ConversationRecord,
    locale: &str,
) -> AppResult<Option<AgentRuntimeContext>> {
    let mut agent = if let Some(mention) = &input.mentioned_agent {
        Some(mention.runtime.clone())
    } else {
        match (conv.agent_id.as_deref(), conv.group_id.as_deref()) {
            (Some(agent_id), group_id) => {
                match ctx
                    .repos
                    .agents
                    .get_agent_runtime_context(agent_id, input.conversation_tenant_id)
                    .await?
                {
                    None => match group_id {
                        Some(group_id) => {
                            room_agent_ctx(ctx, input, group_id, Some(agent_id)).await?
                        }
                        None => None,
                    },
                    found => found,
                }
            }
            // A room member with no selection of their own talks to the
            // room's agent, which lives on the group (carnet#1909).
            (None, Some(group_id)) => room_agent_ctx(ctx, input, group_id, None).await?,
            (None, None) => None,
        }
    };
    if let Some(agent) = agent.as_mut() {
        localize_startup_query(&ctx.prompt_registry, agent, locale);
    }
    Ok(agent)
}
