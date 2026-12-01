// ABOUTME: Handlers for /confirm and /deny — resolve the agent draft /agent create parked
// ABOUTME: Single-use owner-checked claim; a confirmed draft becomes an agent, a denied one is discarded

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Resolution of a parked agent draft.
//!
//! `/agent create` parks its draft under an opaque claim token, and these handlers
//! resolve it:
//!
//! - `/confirm <id>` atomically claims the row (single-use, owner + tenant +
//!   expiry checked in one guarded UPDATE) and creates the agent, from the
//!   conversation the draft was proposed in only.
//! - `/deny <id>` claims the row as denied and discards the draft.

use async_trait::async_trait;
use dravr_canot::commands::CommandResponse;
use pierre_core::errors::AppError;
use tracing::{info, warn};

use pierre_contremaitre::messaging_strings::{
    KEY_AGENT_CREATE_DISCARDED, KEY_GUARDIAN_CONFIRM_ELSEWHERE, KEY_GUARDIAN_CONFIRM_EXPIRED,
    KEY_GUARDIAN_CONFIRM_NOT_FOUND, KEY_GUARDIAN_CONFIRM_TYPE_IN_THREAD,
};
use pierre_database::repositories::{
    is_routine_card_action, ClaimOutcome, PendingAgentDraft, AGENT_PROPOSAL_ACTION,
};

use crate::agent_create::{confirmed_where_drafted, create_from_claimed_proposal};
use crate::{CommandHandler, PlatformCommandContext};

/// Handler for `/confirm <id>` — approve a parked draft.
#[derive(Debug)]
pub struct ConfirmHandler;

/// Handler for `/deny <id>` — discard a parked draft.
#[derive(Debug)]
pub struct DenyHandler;

#[async_trait]
impl CommandHandler for ConfirmHandler {
    /// Can bind the agent a confirmed draft creates to this thread.
    fn resumes_thread(&self, _args: &[String]) -> bool {
        true
    }

    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        resolve_pending(
            ctx,
            ctx.args.first().map_or("", String::as_str),
            "confirmed",
        )
        .await
    }
}

#[async_trait]
impl CommandHandler for DenyHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        resolve_pending(ctx, ctx.args.first().map_or("", String::as_str), "denied").await
    }
}

/// Whether the waiting row is a routine draft, which only its card answers.
fn left_to_its_card(ctx: &PlatformCommandContext, waiting: Option<&PendingAgentDraft>) -> bool {
    let routine_draft = waiting.is_some_and(|action| is_routine_card_action(&action.tool_name));
    if routine_draft {
        info!(
            user_id = %ctx.user_id,
            "an agent-draft command named a routine draft; it was left waiting"
        );
    }
    routine_draft
}

/// What a confirm typed outside the draft's own conversation is answered.
fn elsewhere_refusal(ctx: &PlatformCommandContext, id: &str) -> String {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = ctx.locale.as_str();
    if ctx.conversation_id.is_some() {
        reg.render(KEY_GUARDIAN_CONFIRM_ELSEWHERE, locale, &[])
    } else {
        reg.render(
            KEY_GUARDIAN_CONFIRM_TYPE_IN_THREAD,
            locale,
            &[&format!("/agent create confirm {id}")],
        )
    }
}

/// Claim the pending draft `id` for the calling user and act on the outcome.
///
/// The one claim behind `/confirm`, `/deny` and `/agent create confirm`.
/// A missing/garbled id deliberately gets the same reply as an unknown one:
/// distinguishing them would let claim tokens be probed for existence.
pub(crate) async fn resolve_pending(
    ctx: &PlatformCommandContext,
    id: &str,
    resolution: &str,
) -> Result<CommandResponse, AppError> {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = ctx.locale.as_str();
    let not_found =
        || CommandResponse::rich_text(reg.render(KEY_GUARDIAN_CONFIRM_NOT_FOUND, locale, &[]));

    let id = id.trim();
    if id.is_empty() {
        return Ok(not_found());
    }

    let waiting = ctx
        .ctx
        .repos()
        .agent_drafts
        .pending_action(id, &ctx.user_id.to_string(), &ctx.tenant_id.to_string())
        .await?;

    // A routine draft shares this store and is answered by its card's two
    // buttons, never by these commands: typed on its token they spend
    // nothing, so the card still waits, and the code is answered as an
    // unknown one.
    if left_to_its_card(ctx, waiting.as_ref()) {
        return Ok(not_found());
    }

    // Only the draft's owner reaches this answer (the read is owner-scoped),
    // so it says plainly where the draft can be confirmed; anyone else is
    // answered as for an unknown code. A surface that names no conversation
    // (a card button in a chat that holds no session) is told what to type
    // in the draft's own conversation. Read before the claim, so a confirm
    // typed elsewhere spends nothing: the draft still waits in its own
    // thread. A row that no longer waits is the claim's to answer.
    if resolution == "confirmed" && confirmed_elsewhere(ctx, waiting.as_ref()) {
        return Ok(CommandResponse::rich_text(elsewhere_refusal(ctx, id)));
    }

    let outcome = ctx
        .ctx
        .repos()
        .agent_drafts
        .claim_pending_action(
            id,
            &ctx.user_id.to_string(),
            &ctx.tenant_id.to_string(),
            resolution,
        )
        .await?;

    let action = match outcome {
        ClaimOutcome::NotFound => return Ok(not_found()),
        ClaimOutcome::Expired(action) => {
            info!(
                user_id = %ctx.user_id,
                pending_id = %action.id,
                "parked draft expired at resolution"
            );
            return Ok(CommandResponse::rich_text(reg.render(
                KEY_GUARDIAN_CONFIRM_EXPIRED,
                locale,
                &[],
            )));
        }
        ClaimOutcome::Claimed(action) => action,
    };

    // Only a draft resolves into anything. Any other row an older binary left in
    // the table is never run.
    if action.tool_name != AGENT_PROPOSAL_ACTION {
        warn!(
            user_id = %ctx.user_id,
            pending_id = %action.id,
            tool_name = %action.tool_name,
            "claimed a parked row that is not an agent draft; not running it"
        );
        return Ok(not_found());
    }

    if resolution == "denied" {
        info!(
            user_id = %ctx.user_id,
            pending_id = %action.id,
            "parked draft denied by user"
        );
        return Ok(CommandResponse::rich_text(reg.render(
            KEY_AGENT_CREATE_DISCARDED,
            locale,
            &[],
        )));
    }

    create_from_claimed_proposal(ctx, &action).await
}

/// Whether `/confirm` runs outside the conversation the draft `waiting` was
/// proposed in ([`confirmed_where_drafted`]). A code no draft waits under is
/// not elsewhere: the claim answers it.
fn confirmed_elsewhere(ctx: &PlatformCommandContext, waiting: Option<&PendingAgentDraft>) -> bool {
    let elsewhere = waiting.is_some_and(|action| !confirmed_where_drafted(ctx, action));
    if elsewhere {
        info!(
            user_id = %ctx.user_id,
            "agent draft confirm refused outside the conversation it was drafted in"
        );
    }
    elsewhere
}
