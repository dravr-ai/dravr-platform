// ABOUTME: Handler for /agent create — drafts an agent from the conversation, parks it, and creates it on confirm
// ABOUTME: The draft lives in the pending-action store so /deny and the expiry come from the one claim path
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `/agent create` — an agent drafted from the conversation, confirmed to exist.
//!
//! The last messages of the conversation are handed to the model, which
//! proposes a persona, and nothing exists until the athlete confirms it.
//!
//! The proposal is parked in the pending-action store under a
//! single-use claim token, the same store `/confirm` and `/deny` resolve.
//! That buys the whole confirmation grammar for free — `/deny <token>`
//! discards a draft, a token can be confirmed once, and an old draft expires
//! on its own — and it means `/confirm <token>` typed out of habit creates
//! the agent too, because the claim path routes on the parked action's kind.

use async_trait::async_trait;
use dravr_canot::commands::{CommandAction, CommandResponse};
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    KEY_AGENT_CREATE_CARD_TITLE, KEY_AGENT_CREATE_CONFIRM_LABEL, KEY_AGENT_CREATE_DISCARD_LABEL,
    KEY_AGENT_CREATE_DONE, KEY_AGENT_CREATE_DONE_UNBOUND, KEY_AGENT_CREATE_EMPTY,
    KEY_AGENT_CREATE_NO_CONVERSATION, KEY_AGENT_CREATE_PROPOSAL_BODY, KEY_AGENT_CREATE_QUOTA,
    KEY_AGENT_CREATE_USAGE,
};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::agents::{Agent, AgentCategory, CreateAgentRequest};
use pierre_core::usage_log::{self, LimitHit};
use pierre_database::repositories::{PendingAgentDraft, AGENT_PROPOSAL_ACTION};
use pierre_services::agent_generation::{
    agent_quota, conversation_excerpt, proposal_recorder, propose_agent, resolve_chat_provider,
    AgentProposal, ExcerptRequest, DEFAULT_MAX_MESSAGES,
};
use serde::{Deserialize, Serialize};
use tracing::info;
use uuid::Uuid;

use crate::agent::{bind_agent, AgentBinding};
use crate::pending_confirm::resolve_pending;
use crate::{CommandHandler, PlatformCommandContext};

/// How long a draft waits for its confirmation.
///
/// Reading a proposed persona takes a moment, and a stale draft creates nothing
/// on its own.
const PROPOSAL_TTL_MINUTES: i64 = 10;

/// The parked row's `deny_reason` — the store's column names why a row is
/// waiting, and a draft waits for the athlete's yes.
const PROPOSAL_PARK_REASON: &str = "awaiting_confirmation";

/// The draft as stored between `/agent create` and its confirmation.
#[derive(Debug, Serialize, Deserialize)]
struct ParkedProposal {
    title: String,
    description: String,
    system_prompt: String,
    category: String,
    tags: Vec<String>,
    /// The conversation the draft was proposed in, the only one it is
    /// confirmed from. A draft parked before the binding carries none and
    /// is confirmed from nowhere.
    #[serde(default)]
    conversation_id: Option<String>,
}

impl ParkedProposal {
    fn new(proposal: AgentProposal, conversation_id: &str) -> Self {
        Self {
            title: proposal.title,
            description: proposal.description,
            system_prompt: proposal.system_prompt,
            category: proposal.category,
            tags: proposal.tags,
            conversation_id: Some(conversation_id.to_owned()),
        }
    }
}

/// Whether the parked draft `action` is confirmed from the conversation the
/// command runs in: the one it was proposed in.
///
/// The claim token alone names the drafter, not the room: confirmed from a
/// group's room, the agent would become that group's agent, and its prompt
/// would answer every member there. A dispatch that names no conversation
/// (a Slack card's button) cannot show it is the drafting one, so it does
/// not confirm. A row that is no draft is not this check's to refuse.
pub(crate) fn confirmed_where_drafted(
    ctx: &PlatformCommandContext,
    action: &PendingAgentDraft,
) -> bool {
    if action.tool_name != AGENT_PROPOSAL_ACTION {
        return true;
    }
    let drafted_in = serde_json::from_value::<ParkedProposal>(action.arguments.clone())
        .ok()
        .and_then(|parked| parked.conversation_id);
    drafted_in.is_some() && drafted_in.as_deref() == ctx.conversation_id.as_deref()
}

/// Handler for `/agent create` and `/agent create confirm <token>`.
///
/// Listed for every caller: drafting needs nothing but a conversation with
/// messages in it, and creating needs nothing a group standing can see.
#[derive(Debug)]
pub struct AgentCreateHandler;

#[async_trait]
impl CommandHandler for AgentCreateHandler {
    /// Only `confirm <token>` carries the thread on: it creates the drafted
    /// agent and binds it here. Drafting reads the thread and writes nothing
    /// to it.
    fn resumes_thread(&self, args: &[String]) -> bool {
        matches!(args, [verb, _] if verb.eq_ignore_ascii_case("confirm"))
    }

    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        match ctx.args.as_slice() {
            [] => propose(ctx).await,
            [verb, token] if verb.eq_ignore_ascii_case("confirm") => {
                resolve_pending(ctx, token, "confirmed").await
            }
            _ => Ok(CommandResponse::text(
                ctx.ctx.messaging_strings_registry().render(
                    KEY_AGENT_CREATE_USAGE,
                    ctx.locale.as_str(),
                    &[],
                ),
            )),
        }
    }
}

/// Draft an agent from the conversation the command was typed in, park it,
/// and show the athlete what they would be creating.
async fn propose(ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = ctx.locale.as_str();

    let Some(conversation_id) = ctx.conversation_id.as_deref() else {
        return Ok(CommandResponse::text(reg.render(
            KEY_AGENT_CREATE_NO_CONVERSATION,
            locale,
            &[],
        )));
    };

    // The excerpt first, the model second: an empty conversation is refused
    // before any provider is resolved, so the refusal costs nothing.
    let request = ExcerptRequest {
        conversation_id,
        user_id: ctx.user_id,
        tenant_id: ctx.conversation_tenant_id,
        max_messages: DEFAULT_MAX_MESSAGES,
    };
    let Some(excerpt) = conversation_excerpt(ctx.ctx.repos(), &request).await? else {
        return Ok(CommandResponse::text(reg.render(
            KEY_AGENT_CREATE_EMPTY,
            locale,
            &[],
        )));
    };
    let provider = resolve_chat_provider(ctx.ctx.chat_provider(), ctx.ctx.llm_provider())?;
    // The athlete's own tenant, where every row of their usage is written.
    let recorder = proposal_recorder(ctx.ctx.repos(), ctx.tenant_id, &request).await;
    let proposal = propose_agent(
        &provider,
        &ctx.ctx.agent_generation_prompt(),
        &excerpt,
        &recorder,
    )
    .await?;

    let tags = proposal.tags.join(", ");
    let body_args = [
        proposal.title.clone(),
        proposal.description.clone(),
        proposal.category.clone(),
        tags,
    ];
    let token = park(ctx, ParkedProposal::new(proposal, conversation_id)).await?;

    let body = reg.render(
        KEY_AGENT_CREATE_PROPOSAL_BODY,
        locale,
        &[
            &body_args[0],
            &body_args[1],
            &body_args[2],
            &body_args[3],
            &token,
        ],
    );
    // Both postbacks stay under Telegram's 64-byte callback-data ceiling:
    // the longest is 22 bytes of verb plus a 32-character token.
    let actions = vec![
        CommandAction {
            label: reg.render(KEY_AGENT_CREATE_CONFIRM_LABEL, locale, &[]),
            action_type: "postback".to_owned(),
            value: format!("/agent create confirm {token}"),
        },
        CommandAction {
            label: reg.render(KEY_AGENT_CREATE_DISCARD_LABEL, locale, &[]),
            action_type: "postback".to_owned(),
            value: format!("/deny {token}"),
        },
    ];
    Ok(CommandResponse::card(
        reg.render(KEY_AGENT_CREATE_CARD_TITLE, locale, &[]),
        body,
        actions,
    ))
}

/// Park the draft under a fresh single-use claim token and return the token.
///
/// Filed under the caller's own tenant — the tenant `/agent create confirm`
/// and `/deny` claim with — even when the conversation lives under a shared
/// room's channel tenant, and bound to the conversation it was proposed in
/// ([`confirmed_where_drafted`]).
async fn park(ctx: &PlatformCommandContext, parked: ParkedProposal) -> Result<String, AppError> {
    let token = Uuid::new_v4().simple().to_string();
    let arguments = serde_json::to_value(&parked)
        .map_err(|e| AppError::internal(format!("serialize coach draft: {e}")))?;
    let action = PendingAgentDraft {
        id: token.clone(),
        tenant_id: ctx.tenant_id.to_string(),
        user_id: ctx.user_id.to_string(),
        tool_name: AGENT_PROPOSAL_ACTION.to_owned(),
        arguments,
        deny_reason: PROPOSAL_PARK_REASON.to_owned(),
    };
    ctx.ctx
        .repos()
        .agent_drafts
        .create_pending_action(
            &action,
            Timestamp::now() + Elapsed::minutes(PROPOSAL_TTL_MINUTES),
        )
        .await?;
    info!(
        user_id = %ctx.user_id,
        token = %token,
        title = %parked.title,
        "coach draft parked pending confirmation"
    );
    Ok(token)
}

/// Create the agent a claimed draft describes and bind it to the
/// conversation.
///
/// Reached from the claim path once the athlete's `confirm` won the
/// single-use claim. The per-user agent quota is the one `POST /api/agents`
/// enforces, read at this moment rather than at drafting time so an agent
/// deleted in between counts. The new agent is given its catalogue handle
/// right away — `@handle` and `/agent add @handle` reach it from its first
/// second — and attached exactly the way `/agent add` attaches one.
pub(crate) async fn create_from_claimed_proposal(
    ctx: &PlatformCommandContext,
    action: &PendingAgentDraft,
) -> Result<CommandResponse, AppError> {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = ctx.locale.as_str();
    let repos = ctx.ctx.repos();

    let parked: ParkedProposal = serde_json::from_value(action.arguments.clone())
        .map_err(|e| AppError::internal(format!("parse parked coach draft: {e}")))?;

    let quota = agent_quota(
        ctx.ctx.admin_config().as_deref(),
        repos.agents.as_ref(),
        ctx.user_id,
        ctx.tenant_id,
    )
    .await?;
    if quota.is_full() {
        let user_id = ctx.user_id.to_string();
        let tenant_id = ctx.tenant_id.to_string();
        usage_log::limit_reached(&LimitHit {
            user_id: &user_id,
            tenant_id: Some(&tenant_id),
            limit_type: "max_coaches_per_user",
            current: quota.current,
            limit: quota.max,
            surface: &ctx.channel_type,
        });
        return Ok(CommandResponse::text(reg.render(
            KEY_AGENT_CREATE_QUOTA,
            locale,
            &[&quota.current.to_string(), &quota.max.to_string()],
        )));
    }

    let request = CreateAgentRequest {
        title: parked.title,
        description: Some(parked.description),
        system_prompt: parked.system_prompt,
        category: AgentCategory::parse(&parked.category),
        tags: parked.tags,
        sample_prompts: vec![],
        startup_query: None,
        data_requirements: None,
        purpose: None,
        when_to_use: None,
        instructions: None,
        example_inputs: None,
        example_outputs: None,
        success_criteria: None,
        max_tool_iterations: None,
    };
    let created = repos
        .agents
        .create(ctx.user_id, ctx.tenant_id, &request)
        .await?;
    let agent_id = created.id.to_string();
    let handle = repos
        .store_listings
        .assign_catalogue_handle(&agent_id, ctx.tenant_id)
        .await?;
    let agent = Agent {
        handle: Some(handle.clone()),
        ..created
    };
    info!(
        user_id = %ctx.user_id,
        agent_id = %agent_id,
        handle = %handle,
        "coach created from a conversation via /coach create"
    );

    // The draft is spent and the agent exists, so the reply says where it
    // answers: here when it bound, nowhere yet when it did not. A thread whose
    // room names no group the caller is in binds nothing; that is the agent
    // left unbound, never "not found" for an agent that was just created.
    let key = match bind_agent(ctx, &agent).await {
        Ok(AgentBinding::Personal | AgentBinding::Group(_)) => KEY_AGENT_CREATE_DONE,
        Ok(AgentBinding::Refused) => KEY_AGENT_CREATE_DONE_UNBOUND,
        Err(e) if e.code == ErrorCode::ResourceNotFound => {
            info!(
                user_id = %ctx.user_id,
                agent_id = %agent_id,
                "created agent left unbound: no group of the caller's names this thread"
            );
            KEY_AGENT_CREATE_DONE_UNBOUND
        }
        Err(e) => return Err(e),
    };
    Ok(CommandResponse::text(reg.render(
        key,
        locale,
        &[&agent.title, &handle],
    )))
}
