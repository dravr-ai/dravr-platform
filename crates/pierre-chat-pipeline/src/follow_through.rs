// ABOUTME: End-of-turn follow-through — memory extraction, advice capture, guided-flow probe record, introduction
// ABOUTME: Everything a turn still owes once its reply is persisted, keyed on whether the reply reached the athlete; advice rides the recorded learning job
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What a turn still owes once its assistant reply is durable.
//!
//! [`finish_turn_follow_through`] runs Tier 2 memory extraction, playbook
//! advice capture, the guided-flow probe record and the agent's introduction.
//! All four answer one question — did this reply actually reach the athlete?
//! — so the withheld-reply branch lives here, once, instead of at each call
//! site in the turn orchestrator.
//!
//! Extraction and advice capture are one recorded learning job: the turn's
//! row in `memory_extraction_jobs` says whether the reply's advice is owed, so
//! an instance throttled or taken down once the turn's request ends leaves
//! both on file for the resume sweep (carnet#1352). Everything else here is
//! awaited before the turn returns.

use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth_providers::names_kept_out_source;
use pierre_core::models::{OnboardingState, TenantId};
use pierre_database::database::ConversationRecord;
use pierre_providers::ai_scope;
use pierre_services::memory_extraction::WITHHELD_REPLY_TRANSCRIPT_MARKER;
use tracing::{debug, info};

use crate::stages::group_subject::TurnStanding;
use crate::stages::turn_extraction::{spawn_turn_extraction, ExtractedTurn};
#[cfg(feature = "tools-verification")]
use crate::stages::verification::persist_pending_verdicts;
use crate::{stages, ChatPipelineContext, TurnInput};

/// Whether the turn's reply is advice to capture for its sender (P3 of
/// playbook memory). The capture itself is a step of the turn's learning job
/// ([`crate::stages::turn_extraction::ExtractedTurn::capture_advice`]), with
/// the v1 strategy, `HeuristicGatedLlmExtraction`.
///
/// Nothing is captured when the sender is not the turn's subject
/// ([`pierre_tool_runtime::coach_seat::TurnSeat::sender_is_subject`]): from a
/// group's coach seat or in a coach's thread about one athlete, the advice is
/// for the room or the athlete, and captured under the sender it would be
/// judged against the coach's own training and reinforce the coach's own
/// playbooks. That holds during a walk the coach runs on themselves too: the
/// walk's answers are theirs, but the agent's replies in the room are not
/// advice for them.
///
/// Nor from a turn drawn from data kept out of the agent's memory
/// (`consent_sources`, what the turn served): a playbook is the agent's
/// memory of what worked (Garmin v9 §15.11(c), carnet#1158).
fn advice_is_owed(
    standing: TurnStanding,
    sender: &str,
    may_learn: bool,
    consent_sources: &[String],
) -> bool {
    if !standing.seat.sender_is_subject() || !standing.files_on_sender_after_reads(sender) {
        debug!(seat = ?standing.seat, "the turn is not about its sender: no advice it gives is captured");
        return false;
    }
    if !may_learn {
        debug!("the turn's grant does not write fitness data: no advice is captured");
        return false;
    }
    if names_kept_out_source(consent_sources) {
        debug!("the turn served data kept out of AI memory: no advice is captured");
        return false;
    }
    true
}

/// Fire the turn's learning job: Tier 2 extraction (stage 21) and, when the
/// reply owes it, playbook advice capture (stage 21b), as one recorded job.
///
/// When the reply was withheld and replaced with a canned string, the withheld
/// original must never reach the fact store or playbooks: a leaked narration
/// minted as a fact re-enters every future prompt bundle (reinforcement loop
/// observed 2026-07-10). The athlete's *own* message is not tainted by that,
/// though — so extraction still runs over the user turn with
/// [`WITHHELD_REPLY_TRANSCRIPT_MARKER`] standing in for the reply, and only
/// assistant-side learning (playbook advice capture, which exists to learn from
/// what the agent said) is skipped.
///
/// Dropping the user turn as well is what stalled the guided pillar walk: the
/// answer was never extracted, the topic never flipped to covered, and the next
/// turn re-asked the same question. Every recorded withhold to date is on the
/// agent this flow runs against.
///
/// Owning the `leak_replaced` branch here keeps `run_turn` itself branch-free
/// over this concern.
async fn spawn_turn_background_learning(
    inputs: &FinishTurnInputs<'_>,
    answered: Option<stages::onboarding::GuidedTarget>,
) {
    let FinishTurnInputs {
        ctx,
        input,
        conv,
        standing,
        assistant_reply,
        assistant_message_id,
        leak_replaced,
        plan_was_saved,
        ..
    } = *inputs;
    let extracted = |assistant_reply, capture_advice| ExtractedTurn {
        ctx,
        input,
        conv,
        standing,
        assistant_reply,
        assistant_message_id,
        answered,
        plan_was_saved,
        capture_advice,
    };
    if leak_replaced {
        spawn_turn_extraction(extracted(WITHHELD_REPLY_TRANSCRIPT_MARKER, false)).await;
        return;
    }
    let capture_advice = advice_is_owed(
        standing,
        &input.user_id,
        input.may_learn(),
        &ai_scope::derived_consent_sources(),
    );
    spawn_turn_extraction(extracted(assistant_reply, capture_advice)).await;
}

/// Record that this turn's guided-flow probe reached the athlete, so the next
/// turn advances to the following topic instead of re-asking while fact
/// extraction is still in flight, together with any request the reply
/// deferred to the walk's end (carnet#1938).
///
/// A withheld reply is not recorded: the athlete saw the withhold marker, not
/// the question, nor the promise to come back to their request. Nothing to do
/// when no guided flow owns the turn.
async fn record_guided_flow_probe(inputs: &FinishTurnInputs<'_>) {
    let FinishTurnInputs {
        ctx,
        input,
        conv,
        onboarding,
        parked_requests,
        user_message_id,
        leak_replaced,
        ..
    } = *inputs;
    let Some(turn) = onboarding else {
        return;
    };
    if leak_replaced {
        info!("onboarding probe withheld; not recording it as delivered");
        return;
    }
    stages::onboarding::record_delivered_probe(
        ctx,
        input,
        conv,
        turn,
        parked_requests,
        user_message_id,
    )
    .await;
}

/// Persist this turn's claim verdicts, now that the assistant message they
/// reference is durable. No-op when the turn produced none.
#[cfg(feature = "tools-verification")]
pub(crate) async fn persist_verdicts_for_turn(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    conv: &ConversationRecord,
    assistant_message_id: &str,
    pending_verdicts: &[(dravr_colleur::ExtractedClaim, dravr_colleur::VerdictOutcome)],
) {
    if pending_verdicts.is_empty() {
        return;
    }
    persist_pending_verdicts(
        &ctx.data,
        input.conversation_tenant_id,
        &input.user_id,
        &input.conversation_id,
        input.turn_agent_id(conv),
        assistant_message_id,
        pending_verdicts,
    )
    .await;
}

/// Inputs for [`finish_turn_follow_through`].
#[derive(Clone, Copy)]
pub(crate) struct FinishTurnInputs<'a> {
    pub ctx: &'a ChatPipelineContext,
    pub input: &'a TurnInput,
    pub conv: &'a ConversationRecord,
    /// The athlete's message the turn answers: a plan save a guided walk
    /// refuses on this turn records its ask against it (carnet#2041).
    pub user_message_id: &'a str,
    pub assistant_reply: &'a str,
    pub assistant_message_id: &'a str,
    pub onboarding: Option<&'a stages::onboarding::OnboardingTurn>,
    /// What the reply's `dravr-parked` fences named: requests a guided walk
    /// keeps for its end (carnet#1938). Read only when `onboarding` is a
    /// walk's probe turn.
    pub parked_requests: &'a [String],
    /// The introduction the reply was asked to open with, if any.
    pub introduction: Option<&'a stages::introduction::PendingIntroduction>,
    pub leak_replaced: bool,
    /// Whether `save_training_plan` ran on this turn. Decides whether the
    /// memory extractor may drop an agent-prescription schedule fact on the
    /// grounds that the plan is stored elsewhere (registre#203).
    pub plan_was_saved: bool,
    /// Who the turn is about: off the subject's seat, nothing the turn says
    /// is learned on anyone's account, save a guided walk's answers on the
    /// coach who runs it on themselves.
    pub standing: TurnStanding,
}

/// Everything the turn still owes once its reply is persisted: Tier 2 memory
/// extraction, playbook advice capture, the guided-flow probe record and the
/// agent's introduction. Extraction and advice ride the turn's one recorded
/// learning job; the rest is awaited here.
///
/// Grouped because all four answer the same question — did this reply actually
/// reach the athlete? — and a caller that got that branch half-right is exactly
/// how a withheld turn used to orphan both the athlete's answer and the walk's
/// progress.
pub(crate) async fn finish_turn_follow_through(inputs: FinishTurnInputs<'_>) {
    let FinishTurnInputs {
        ctx,
        input,
        conv,
        onboarding,
        introduction,
        ..
    } = inputs;
    if let Some(pending) = introduction {
        let reply = inputs.assistant_reply;
        stages::introduction::record_if_named(ctx, pending, reply, input.conversation_tenant_id)
            .await;
    }
    // The message being extracted answers the probe the PREVIOUS turn delivered
    // — `onboarding.target` is the question this turn asks, one topic further
    // on. Stamping with it filed every guided answer under the next topic's
    // pillar and forced kind.
    let answered = onboarding.and_then(|turn| stages::onboarding::answered_target(&turn.state));
    spawn_turn_background_learning(&inputs, answered).await;
    record_guided_flow_probe(&inputs).await;
    retire_completed_interview_marker(ctx, conv, onboarding, input.conversation_tenant_id).await;
}

/// Clear the just-completed-interview marker once its release directive has
/// been delivered, so the next turn is an ordinary one.
///
/// Nothing to do while a flow still owns the turn — that state is the live
/// interview, not a finished one — and nothing to do when the conversation
/// carries no marker at all, which is every normal turn.
async fn retire_completed_interview_marker(
    ctx: &ChatPipelineContext,
    conv: &ConversationRecord,
    onboarding: Option<&stages::onboarding::OnboardingTurn>,
    tenant_id: TenantId,
) {
    if onboarding.is_some() {
        return;
    }
    if !OnboardingState::just_completed(conv.onboarding_state.as_deref(), Timestamp::now()) {
        return;
    }
    stages::onboarding::clear_completed_marker(ctx, conv, tenant_id).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::slice;

    use pierre_core::constants::oauth_providers::GARMIN;
    use pierre_tool_runtime::coach_seat::TurnSeat;
    use uuid::Uuid;

    fn sender() -> String {
        Uuid::new_v4().to_string()
    }

    #[test]
    fn advice_is_owed_on_the_subject_seat_with_a_learning_grant() {
        let standing = TurnStanding::on_seat(TurnSeat::Subject);
        assert!(
            advice_is_owed(standing, &sender(), true, &[]),
            "a subject-seat turn with a learning grant owes advice"
        );
    }

    #[test]
    fn no_advice_is_owed_off_the_subject_seat() {
        for seat in [TurnSeat::Coach, TurnSeat::AthleteThread] {
            let standing = TurnStanding::on_seat(seat);
            assert!(!advice_is_owed(standing, &sender(), true, &[]), "{seat:?}");
        }
    }

    #[test]
    fn no_advice_is_owed_without_a_learning_grant() {
        let standing = TurnStanding::on_seat(TurnSeat::Subject);
        assert!(
            !advice_is_owed(standing, &sender(), false, &[]),
            "no advice is owed when the athlete gave no learning grant"
        );
    }

    #[test]
    fn no_advice_is_owed_from_a_kept_out_source() {
        let standing = TurnStanding::on_seat(TurnSeat::Subject);
        let kept_out = GARMIN.to_owned();
        assert!(
            names_kept_out_source(slice::from_ref(&kept_out)),
            "garmin is a source kept out of advice"
        );
        assert!(
            !advice_is_owed(standing, &sender(), true, &[kept_out]),
            "a turn reading a kept-out source owes no advice"
        );
    }
}
