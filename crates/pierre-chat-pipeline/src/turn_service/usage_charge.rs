// ABOUTME: Who a turn's LLM calls are charged to: the athlete, the coach's seat or the platform's post, and the seat that pays
// ABOUTME: Settled once per turn before the pipeline runs, so every usage row the turn writes says the same (carnet#2025)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::models::{TurnOrigin, UsageAttribution};
use pierre_database::database::ConversationRecord;
use pierre_services::llm_usage_recorder::usage_payer;

use super::TurnRequest;
use crate::stages::group_subject::writes_as_coach;
use crate::ChatPipelineContext;

/// What `request`'s LLM calls are charged to, on the athlete's own provider
/// key when `byo_key`.
///
/// A platform post is the platform's, under its purpose, wherever it lands. A
/// message the athlete sent is theirs, or coach work when they write from a
/// coach's seat in `conversation` (one not created yet holds no seat). Either
/// is paid by the seat that pays for the sender's usage.
pub(super) async fn turn_usage(
    ctx: &ChatPipelineContext,
    request: &TurnRequest<'_>,
    conversation: Option<&ConversationRecord>,
    byo_key: bool,
) -> UsageAttribution {
    let payer = usage_payer(&ctx.repos, request.user_id).await;
    let usage = UsageAttribution::for_turn(request.origin, payer, byo_key);
    let from_coach_seat = match (request.origin, conversation) {
        (TurnOrigin::Athlete, Some(conv)) => {
            writes_as_coach(
                &ctx.repos,
                conv,
                request.conversation_tenant_id,
                &request.user_id.to_string(),
            )
            .await
        }
        (TurnOrigin::Athlete, None) | (TurnOrigin::Platform(_), _) => false,
    };
    if from_coach_seat {
        usage.sent_from_coach_seat()
    } else {
        usage
    }
}
