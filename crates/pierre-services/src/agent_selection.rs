// ABOUTME: The one place an agent is bound to a conversation and agent.selected is emitted
// ABOUTME: Shared by the REST usage endpoint, web chat, /agent add, and messaging ingress

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Agent-selection recording.
//!
//! Five surfaces bind an agent to a conversation — `POST
//! /api/agents/{id}/usage` (what the web Coaches UI and onboarding
//! proposal call when the athlete picks one), web chat conversation
//! creation, the `/agent add` slash command, the `activate_agent` tool in a
//! chat turn, and messaging session creation. All five bump the same
//! `agent_assignments.use_count`, so all five are the same product event.
//!
//! Only the REST route used to emit `agent.selected`, which made the metric
//! read as "nobody picks coaches" while every chat user picked one — the
//! event belongs to the domain operation, not to whichever transport
//! happened to trigger it.
//!
//! The surfaces are not equally meaningful, though, which is why every
//! emission carries a [`AgentSelectionSource`]: a REST bump, a
//! `/agent add` and a switch asked for in words are an athlete actively
//! choosing, while a conversation create re-reports the choice they already
//! made. Counting them together answers "how much is coaching used", counting
//! [`AgentSelectionSource::Rest`], [`AgentSelectionSource::SlashCommand`]
//! and [`AgentSelectionSource::ChatRequest`] alone answers "how many people
//! choose a coach" — the question that motivated moving this off the REST
//! route in the first place.

use std::fmt;

use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use pierre_database::repositories::{AgentsRepository, ChatRepository};
use tracing::{info, warn};
use uuid::Uuid;

/// Which surface bound the agent, carried on `agent.selected` as `source`.
///
/// An additive field — the catalogue's `required_fields` for the event are
/// `user_id`, `tenant_id` and `agent_slug`, so this narrows the metric
/// without changing its contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSelectionSource {
    /// `POST /api/agents/{id}/usage` — the web Coaches UI and the
    /// onboarding proposal. An explicit pick.
    Rest,
    /// The `/agent add` (or `/agent assign`) slash command on any chat
    /// surface. An explicit pick.
    SlashCommand,
    /// The athlete asked in words and the `activate_agent` tool switched the
    /// conversation. An explicit pick.
    ChatRequest,
    /// Web chat conversation creation, binding the already-selected agent.
    ChatConversation,
    /// Messaging session creation, binding the already-selected agent. Fires
    /// again whenever a session rolls over, so it counts conversations rather
    /// than choices.
    MessagingSession,
}

impl AgentSelectionSource {
    /// Stable wire value for the event field.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rest => "rest",
            Self::SlashCommand => "slash_command",
            Self::ChatRequest => "chat_request",
            Self::ChatConversation => "chat_conversation",
            Self::MessagingSession => "messaging_session",
        }
    }
}

impl fmt::Display for AgentSelectionSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Point the caller's own conversation at `agent_id`, or at none.
///
/// The selection pointer alone reaches only conversations opened *after* it:
/// a web thread bound at creation kept its old agent for as long as it lived,
/// and a messaging thread waited for the next inbound turn to notice. Writing
/// the row is what makes picking an agent mean it answers the next message in
/// this very thread, on every surface.
///
/// A conversation that is not the caller's is left alone, and a row already
/// there is not written again.
///
/// # Errors
///
/// Returns the repository error if the read or the write fails.
pub async fn bind_own_conversation(
    chat: &dyn ChatRepository,
    conversation_id: &str,
    conversation_tenant: TenantId,
    user_id: Uuid,
    agent_id: Option<&str>,
) -> AppResult<()> {
    let Some(conversation) = chat
        .get_conversation(conversation_id, &user_id.to_string(), conversation_tenant)
        .await?
    else {
        return Ok(());
    };
    if conversation.agent_id.as_deref() != agent_id {
        chat.set_conversation_agent_id(conversation_id, agent_id, conversation_tenant)
            .await?;
    }
    Ok(())
}

/// Record that `agent_id` was selected for a conversation and emit the
/// catalogued `agent.selected` event.
///
/// Returns whether the usage bump landed. `Ok(false)` means the user cannot
/// reach the agent (an unknown id, or one of a tenant-mate's private agents);
/// no event is emitted in that case, because nothing was selected.
///
/// `user_id` and `tenant_id` ride on the event inline rather than being left
/// to the enclosing span: the messaging ingress span carries neither, so a
/// span-only event would be dropped by the `PostHog` sink, which keys
/// `distinct_id` off `user_id`.
///
/// `source` records which surface bound the agent, so an explicit pick can be
/// told apart from a conversation re-reporting one.
///
/// # Errors
///
/// Returns the database error if the usage bump fails.
pub async fn record_agent_selection(
    agents: &dyn AgentsRepository,
    agent_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
    source: AgentSelectionSource,
) -> AppResult<bool> {
    record_agent_switch(agents, agent_id, user_id, tenant_id, source, None).await
}

/// [`record_agent_selection`] for an athlete changing who answers them.
///
/// `from` is the agent they had selected until now, carried on the event as
/// `from_agent` so a switch can be told apart from a first or repeated pick
/// (carnet#2207). Without one, or when it is `agent_id` again, the event
/// carries no `from_agent`.
///
/// # Errors
///
/// Returns the database error if the usage bump fails.
pub async fn record_agent_switch(
    agents: &dyn AgentsRepository,
    agent_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
    source: AgentSelectionSource,
    from: Option<&str>,
) -> AppResult<bool> {
    let recorded = agents.record_usage(agent_id, user_id, tenant_id).await?;
    if !recorded {
        warn!(
            agent_id,
            %tenant_id,
            source = source.as_str(),
            "skipping coach usage bump — coach not visible to caller's tenant"
        );
        return Ok(false);
    }

    // `agent_slug` is the catalogue's field name for the agent identifier the
    // routing rule keys on — the same value every surface passes as
    // `agent_id`.
    info!(
        target: "notify",
        event = "agent.selected",
        user_id = %user_id,
        tenant_id = %tenant_id,
        agent_slug = %agent_id,
        source = source.as_str(),
        from_agent = from.filter(|from| *from != agent_id),
        "user selected coach"
    );
    Ok(true)
}
