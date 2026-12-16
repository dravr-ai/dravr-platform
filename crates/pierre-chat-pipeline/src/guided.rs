// ABOUTME: Stage 4.5 of a turn: the guided walk in progress, or the platform's wrap-up of one that just finished
// ABOUTME: Split out of lib.rs, which sits over its file-size ceiling

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The guided stage: the topic a live walk probes this turn, or the reply the
//! platform gives a walk that has just finished.

use pierre_core::errors::AppResult;
use pierre_database::database::{ConversationRecord, MessageRecord};

use crate::envelope::TurnEnvelope;
use crate::hooks::PipelineHooks;
use crate::reconnect;
use crate::stages;
use crate::stages::auth_recovery::dead_connection_offer;
use crate::stages::dead_connection::{offer_deps, TurnConnections};
use crate::stages::deterministic_reply::PLATFORM_REPLY_TRANSCRIPT_MARKER;
use crate::surface_profile::SurfaceProfile;
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

/// Everything the guided stage needs from the turn so far.
pub(crate) struct GuidedStageInputs<'a> {
    pub(crate) ctx: &'a ChatPipelineContext,
    pub(crate) input: &'a TurnInput,
    pub(crate) hooks: &'a PipelineHooks<'a>,
    pub(crate) profile: &'a SurfaceProfile,
    pub(crate) active_model: &'a str,
    pub(crate) user_message: &'a MessageRecord,
    pub(crate) conv: &'a ConversationRecord,
    pub(crate) standing: stages::group_subject::TurnStanding,
    /// The athlete's dead connections: a wrap-up carries the reconnect offer
    /// as the walk's every other turn does.
    pub(crate) connections: &'a TurnConnections,
}

/// What Stage 4.5 concluded: either the turn is already answered, or it carries
/// on with an optional guided probe attached.
pub(crate) enum GuidedOutcome {
    /// The platform answered the turn itself; the caller returns this verbatim.
    Answered(Box<TurnEnvelope>),
    /// Run the turn normally.
    Continue {
        /// The topic to probe, when one is set.
        probe: Option<stages::onboarding::OnboardingTurn>,
    },
}

/// Stage 4.5: resolve the guided flow, answering the turn outright when a
/// walk — calibration, season or pillars — has just finished.
///
/// The wrap-up reports how many answers actually landed and names a safety
/// topic that produced none — claims only the platform can make truthfully,
/// since an agent asked to summarize its own interview has no view of what the
/// extractor wrote and every incentive to declare success.
pub(crate) async fn resolve_guided_or_answer(
    inputs: GuidedStageInputs<'_>,
) -> AppResult<GuidedOutcome> {
    let GuidedStageInputs {
        ctx,
        input,
        hooks,
        profile,
        active_model,
        user_message,
        conv,
        standing,
        connections,
    } = inputs;

    let guided = stages::onboarding::resolve(
        ctx,
        conv,
        &input.user_id,
        input.conversation_tenant_id,
        input.tool_tenant_id,
        &profile.locale,
    )
    .await;

    match guided {
        stages::onboarding::GuidedResolution::Probe(turn) => {
            Ok(GuidedOutcome::Continue { probe: Some(*turn) })
        }
        stages::onboarding::GuidedResolution::Inactive => {
            Ok(GuidedOutcome::Continue { probe: None })
        }
        stages::onboarding::GuidedResolution::WalkComplete { reply, answered } => {
            let mut result = stages::deterministic_reply::deliver(
                stages::deterministic_reply::DeterministicReplyInputs {
                    ctx,
                    input,
                    hooks,
                    profile,
                    active_model: active_model.to_owned(),
                    user_message: user_message.clone(),
                    conv,
                },
                reply,
            )
            .await?;
            if let Some(offer) =
                dead_connection_offer(offer_deps(ctx), input, profile, connections).await
            {
                reconnect::attach(&profile.render, offer, &mut result.assistant);
            }
            // This turn carries the athlete's answer to the interview's LAST
            // question, and the reply skipping the LLM does not make that
            // answer any less theirs. Returning here without extracting dropped
            // it on every walk — calibration's last core topic is recovery
            // speed, which is safety-critical and the sole writer of its kind,
            // so its absence is exactly what the wrap-up would have named.
            stages::turn_extraction::spawn_turn_extraction(
                stages::turn_extraction::ExtractedTurn {
                    ctx,
                    input,
                    conv,
                    standing,
                    assistant_reply: PLATFORM_REPLY_TRANSCRIPT_MARKER,
                    assistant_message_id: &result.assistant.message.id,
                    answered,
                    // A walk's closing turn skips the LLM entirely, so no tool
                    // ran and no plan was stored.
                    plan_was_saved: false,
                    // The platform answered, not the agent: there is no
                    // advice to capture.
                    capture_advice: false,
                },
            )
            .await;
            Ok(GuidedOutcome::Answered(Box::new(result)))
        }
    }
}
