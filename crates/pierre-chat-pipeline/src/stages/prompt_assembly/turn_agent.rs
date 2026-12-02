// ABOUTME: Which agent a chat turn answers as: a mentioned agent, the conversation's bound one, or the room's group agent
// ABOUTME: Binds the turn's conversation to the agent that answers it, in memory, and resolves that agent's runtime
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The agent a turn answers as.
//!
//! Split out of [`super`] when a room's turns learned to run their group's
//! own agent (carnet#1909). Whether a bound agent may answer is
//! [`pierre_services::answering_agent`]'s rule.

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::agents::Agent;
use pierre_core::models::{AgentRuntimeContext, TenantId};
use pierre_database::database::ConversationRecord;
use pierre_services::answering_agent::answering_agent;
use tracing::{info, warn};

use super::localize_startup_query;
use crate::stages::agent_session::{ensure_agent_session_attached, open_agent_session};
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

/// `conv` as this turn is answered in it: bound to the agent that answers the
/// sender there ([`answering_agent`]), or to none, in memory only, with that
/// agent's session.
///
/// Run before anything keys on the bound agent, so the session, the
/// introduction, the memory scopes, the tools and the attribution all follow
/// the agent that answers: a room's unbound row reads as bound to its group's
/// agent, and a binding that may not answer is dropped. The stored row keeps
/// its binding and its session: access given back answers again.
///
/// # Errors
///
/// Returns the repository error when the agent or its group cannot be read.
pub(crate) async fn keep_answering_agent(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    mut conv: ConversationRecord,
) -> AppResult<ConversationRecord> {
    let tenant = input.conversation_tenant_id;
    let answering = answering_agent(&ctx.repos, &conv, &input.user_id, tenant)
        .await?
        .map(|agent| agent.id.to_string());
    if answering == conv.agent_id {
        return Ok(ensure_agent_session_attached(&ctx.data, conv, tenant).await);
    }
    info!(
        stored = conv.agent_id.as_deref().unwrap_or("none"),
        answering = answering.as_deref().unwrap_or("none"),
        conversation_id = %conv.id,
        "the turn is answered by another agent than the stored binding"
    );
    conv.agent_id = answering;
    conv.session_id = open_agent_session(&ctx.data, &conv, tenant).await;
    Ok(conv)
}

/// The id of the agent that answers `sender` in `conversation`, for what a
/// turn keys on before its pipeline runs.
///
/// `None` with no conversation, when none answers, and when it cannot be read:
/// the turn then runs the read again, and fails on it there.
pub(crate) async fn answering_agent_id(
    ctx: &ChatPipelineContext,
    conversation: Option<&ConversationRecord>,
    sender: &str,
    tenant: TenantId,
) -> Option<String> {
    let conversation = conversation?;
    match answering_agent(&ctx.repos, conversation, sender, tenant).await {
        Ok(agent) => agent.map(|agent| agent.id.to_string()),
        Err(e) => {
            warn!(error = %e, conversation_id = %conversation.id, "answering agent unreadable; the turn is scoped to none");
            None
        }
    }
}

/// The tenant `agent`'s runtime resolves in: its own, or for a system agent,
/// which resolves in every tenant, the turn's.
fn runtime_tenant(agent: &Agent, turn_tenant: TenantId) -> AppResult<TenantId> {
    if agent.is_system {
        return Ok(turn_tenant);
    }
    TenantId::parse_str(&agent.tenant_id)
        .map_err(|e| AppError::internal(format!("Agent {} has an invalid tenant: {e}", agent.id)))
}

/// Resolve the agent runtime context this turn answers as.
///
/// A mentioned agent arrives with its context already resolved — in the
/// athlete's own tenant, where the install lives, so a `@handle` turn on a
/// shared messaging room reads the athlete's copy rather than looking for it
/// under the bot's tenant. Otherwise the agent that answers in the
/// conversation ([`answering_agent`]): the one [`keep_answering_agent`] bound
/// it to for the turn, in whichever tenant holds it (carnet#1909).
///
/// `locale` is the turn's resolved locale: the startup query a catalogue
/// agent opens with is read in it, English when the locale has none.
pub(crate) async fn resolve_turn_agent_ctx(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    conv: &ConversationRecord,
    locale: &str,
) -> AppResult<Option<AgentRuntimeContext>> {
    let tenant = input.conversation_tenant_id;
    let mut agent = if let Some(mention) = &input.mentioned_agent {
        Some(mention.runtime.clone())
    } else {
        match answering_agent(&ctx.repos, conv, &input.user_id, tenant).await? {
            Some(answering) => {
                let held_in = runtime_tenant(&answering, tenant)?;
                ctx.repos
                    .agents
                    .get_agent_runtime_context(&answering.id.to_string(), held_in)
                    .await?
            }
            None => None,
        }
    };
    if let Some(agent) = agent.as_mut() {
        localize_startup_query(&ctx.prompt_registry, agent, locale);
    }
    Ok(agent)
}
