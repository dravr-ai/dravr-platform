// ABOUTME: A routine card about anyone but the athlete of the coach's thread it was drafted in: their Home, and the card posted there
// ABOUTME: Posted with its buttons and no model turn, as a notice carrying the drafting turn's reads (carnet#2048)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Where a card drafted in a coach's thread about one athlete, about anyone
//! else, is confirmed: its sender's Home (carnet#2048).

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{AddMessageParams, NOTICE_FINISH_REASON};
use pierre_database::RepositoryRegistry;
use pierre_providers::ai_scope;
use pierre_services::personal_thread::home_for_filing;

use super::{CardStage, Drafter, RoutineCard};
use crate::next_steps::NextSteps;
use crate::stages::persistence::turn_reads;

/// The sender's Home, under the tenant `drafter` acts in, forged when they
/// have none: where a card drafted in their thread about one athlete, about
/// anyone else, is posted.
///
/// # Errors
///
/// A database error when Home cannot be read or forged.
pub(super) async fn home_of(stage: &CardStage<'_>, drafter: &Drafter<'_>) -> AppResult<String> {
    let ctx = stage.ctx;
    let home = home_for_filing(
        &ctx.repos,
        &ctx.messaging_strings_registry,
        &drafter.user_id.to_string(),
        drafter.tenant_id,
        &ctx.config.llm_chain,
    )
    .await?;
    Ok(home.id)
}

/// Post `summary`, a card's text, with its buttons in its sender's Home,
/// `home`'s conversation, with no model turn (carnet#2048).
///
/// Stored as a notice ([`NOTICE_FINISH_REASON`]), carrying the reads of the
/// turn that drafted it: shown with its buttons, protected by those reads,
/// and never replayed into a later turn there, so no turn of Home is made
/// about the athlete whose thread the card came from (carnet#1937).
///
/// # Errors
///
/// A database error when the row cannot be written, or an internal error
/// when the buttons cannot be encoded.
pub(super) async fn post_in_home(
    repos: &RepositoryRegistry,
    home: &Drafter<'_>,
    summary: &str,
    card: RoutineCard,
) -> AppResult<()> {
    let blocks = NextSteps::routine_card(card)
        .stored_blocks(None)
        .map_err(|e| AppError::internal(format!("routine card buttons not encodable: {e}")))?;
    let user_id = home.user_id.to_string();
    let consent_sources = ai_scope::derived_consent_sources();
    let params = AddMessageParams {
        tenant_id: home.tenant_id,
        conversation_id: home.conversation,
        user_id: &user_id,
        role: "assistant",
        content: summary,
        token_count: None,
        finish_reason: Some(NOTICE_FINISH_REASON),
        prompt_tokens: None,
        model: None,
        content_blocks: blocks.as_deref(),
        transport_policy: ai_scope::derived_policy(),
        channel_type: None,
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &consent_sources,
    };
    repos.chat.add_message_about(&params, &turn_reads()).await?;
    Ok(())
}
