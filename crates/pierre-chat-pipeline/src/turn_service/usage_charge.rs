// ABOUTME: Who a turn's LLM calls are charged to: the athlete, the coach's seat or the platform's post, and the seat that pays
// ABOUTME: Settled before the pipeline runs (carnet#2025); an athlete's own turn is charged to their quota after it (carnet#2083)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::models::{ConversationTurnId, TenantId, TurnOrigin, UsageAttribution};
use pierre_database::database::ConversationRecord;
use pierre_services::llm_usage_recorder::usage_payer;
use uuid::Uuid;

use super::TurnRequest;
use crate::envelope::TurnEnvelope;
use crate::stages::group_subject::writes_as_coach;
use crate::surface_profile::SurfaceProfile;
use crate::usage_counters::{
    increment_usage_counters_scoped, quota_tokens_from_envelope, rewritten_prefix_for_turn,
    UsageIncrementScope,
};
use crate::{call_type_for_profile, ChatPipelineContext};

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

/// Charge one served athlete turn against the athlete's quota counters.
///
/// Only a turn the athlete sent reaches here. A turn the platform started — a
/// routine wake, a check-in, a reaction, a re-ask — charges neither their
/// messages nor their tokens, posted or withheld (carnet#2021, carnet#2083);
/// what it cost is still recorded in `llm_usage` under its post purpose, and
/// the tool calls it made were not charged either, since its executors are
/// bound to the same origin. The turn's cache writes are charged only beyond
/// the prefix the conversation already had cached (carnet#1195), read off the
/// rows its calls wrote under the tenant and user they were written as.
pub(super) async fn charge_athlete_turn(
    ctx: &ChatPipelineContext,
    turn: &AthleteTurnCharge<'_>,
    envelope: &TurnEnvelope,
    profile: &SurfaceProfile,
) {
    let rewritten_prefix = rewritten_prefix_for_turn(
        ctx,
        turn.tenant_id,
        turn.user_id,
        turn.conversation_id,
        turn.turn_id,
        call_type_for_profile(profile),
    )
    .await;
    let quota_tokens = quota_tokens_from_envelope(envelope, turn.content, rewritten_prefix);
    increment_usage_counters_scoped(
        ctx,
        turn.tenant_id,
        turn.user_id,
        quota_tokens,
        &UsageIncrementScope {
            conversation_id: Some(turn.conversation_id),
            agent_id: turn.agent_id,
        },
    )
    .await;
}

/// The parts of a served athlete turn its quota charge reads, borrowed
/// field by field because the request itself is partly moved by then.
pub(super) struct AthleteTurnCharge<'turn> {
    pub(super) tenant_id: TenantId,
    pub(super) user_id: Uuid,
    pub(super) conversation_id: &'turn str,
    pub(super) turn_id: ConversationTurnId,
    pub(super) content: &'turn str,
    pub(super) agent_id: Option<&'turn str>,
}
