// ABOUTME: The welcome a slash command leaves in a thread: posted when another agent answers there than before it ran
// ABOUTME: Reads who answers through the one answering rule, so a room is welcomed by the agent its group was given

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The agent welcome after a command (carnet#735).
//!
//! Decided from who answers the athlete in the thread
//! ([`answering_agent`]), before the command and after it, never from the
//! command's name or from the stored binding: `/agent add` in a room changes
//! the group's agent and leaves the room's row bound to none.

use pierre_core::errors::AppResult;
use pierre_core::models::ConversationRecord;
use pierre_services::answering_agent::answering_agent;
use tracing::warn;

use super::SlashRequest;
use crate::agent_welcome::{post_agent_welcome, PostedWelcome, WelcomeTarget};
use crate::ChatPipelineContext;

/// The thread `conversation_id` and the id of the agent that answers
/// `user_id` there; `None` when there is no such thread or nobody answers.
async fn answered_thread(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
    user_id: &str,
    conversation_id: &str,
) -> AppResult<Option<(ConversationRecord, String)>> {
    let tenant = request.conversation_tenant_id;
    let Some(conversation) = ctx
        .repos
        .chat
        .get_conversation(conversation_id, user_id, tenant)
        .await?
    else {
        return Ok(None);
    };
    let agent = answering_agent(&ctx.repos, &conversation, user_id, tenant).await?;
    Ok(agent.map(|agent| (conversation, agent.id.to_string())))
}

/// The agent that answers in the thread, read before a command runs; `None`
/// when it cannot be read, which leaves the command unable to welcome.
pub(super) async fn answering_before(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
    user_id: &str,
) -> Option<Option<String>> {
    match answered_thread(ctx, request, user_id, request.conversation_id).await {
        Ok(answered) => Some(answered.map(|(_, agent_id)| agent_id)),
        Err(e) => {
            warn!(error = %e, conversation_id = %request.conversation_id, "thread unreadable before the command; it posts no agent welcome");
            None
        }
    }
}

/// Post the agent's welcome when the thread the athlete ends up on is
/// answered by a different agent than `before`.
///
/// Any command that changes who answers welcomes that agent, whether it bound
/// the thread or changed the agent of the room's group, and one that leaves
/// nobody answering (`/agent remove`) posts nothing. `/reset` lands the
/// athlete on a fresh thread the same agent answers (`conversation_id` is
/// then the rotated thread, `before` is `None`), so the agent opens it the
/// way it opens any new thread (carnet#750); the introduction ledger keeps a
/// room's fresh row from hearing it twice. Best-effort: a welcome that cannot
/// be written is logged, and the command's answer still goes out.
pub(super) async fn welcome_if_bound(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
    user_id: &str,
    conversation_id: &str,
    before: Option<&str>,
) -> Option<PostedWelcome> {
    let (conversation, agent_id) = match answered_thread(ctx, request, user_id, conversation_id)
        .await
    {
        Ok(answered) => answered?,
        Err(e) => {
            warn!(error = %e, conversation_id, "thread unreadable after the command; it posts no agent welcome");
            return None;
        }
    };
    if before == Some(agent_id.as_str()) {
        return None;
    }
    let target = WelcomeTarget {
        conversation: &conversation,
        user_id,
        conversation_tenant_id: request.conversation_tenant_id,
        agent_id: &agent_id,
        agent_tenant_id: request.tenant_id,
        locale: request.locale,
        surface: request.surface,
        renders_buttons: request.renders_buttons,
    };
    match post_agent_welcome(&ctx.repos, &ctx.messaging_strings_registry, target).await {
        Ok(welcome) => welcome,
        Err(e) => {
            warn!(error = %e, agent_id = %agent_id, conversation_id, "agent welcome not posted after the bind");
            None
        }
    }
}
