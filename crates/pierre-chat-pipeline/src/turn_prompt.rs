// ABOUTME: Stage 2 of a turn: store the prompt it answers, then refuse it while the LLM is down
// ABOUTME: Also names the message the turn answers, which every tool it dispatches reads as TURN_ASK
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{ConversationTurnId, TurnOrigin};
use pierre_database::database::MessageRecord;
use pierre_llm::health::LlmHealthStatus;
use pierre_services::chat_provider_factory::recover_if_due;
use pierre_tool_runtime::context::TurnAsk;
use tracing::warn;

use crate::context::ChatPipelineContext;
use crate::hooks::PipelineHooks;
use crate::recorders::usage_sink;
use crate::room_relay;
use crate::stages::persistence::{load_stored_question, resolve_turn_prompt};
use crate::surface_profile::SurfaceProfile;
use crate::turn::{TurnInput, UserMessageResult};
use crate::turn_stop;

/// Stage 2: resolve the prompt the turn answers, record it on the turn's stop
/// handle, then refuse the turn while the LLM probe reads the provider down.
///
/// Refused only once the question is on file: a turn the provider outage stops
/// still leaves the sender's words on the thread, for the surface to close with
/// its notice rather than to lose (carnet#1362).
///
/// A turn another run already started ([`crate::hooks::RecordedTurn`]) stored
/// its question then, and relayed it to the group's connected chat: this run
/// loads that row and does neither again, so a resumed turn never shows the
/// athlete's question twice (carnet#1352). A first run tells the record which
/// row it stored.
///
/// # Errors
///
/// Returns the prompt resolution's error, or
/// [`ErrorCode::ResourceUnavailable`] from [`refuse_when_llm_unhealthy`].
pub(crate) async fn store_turn_prompt(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    profile: &SurfaceProfile,
    hooks: &PipelineHooks<'_>,
) -> AppResult<UserMessageResult> {
    let stored = hooks.recorded.and_then(|turn| turn.stored_question());
    if let Some(message_id) = stored.filter(|_| input.origin.persists_user_row()) {
        let msg_result = load_stored_question(ctx.repos.chat.as_ref(), input, message_id).await?;
        turn_stop::question_stored(hooks, &msg_result.message);
        refuse_when_llm_unhealthy(ctx).await?;
        return Ok(msg_result);
    }
    let (groups, channel) = (ctx.repos.groups.as_ref(), profile.surface.wire_channel());
    let msg_result = resolve_turn_prompt(ctx.repos.chat.as_ref(), groups, input, channel).await?;
    turn_stop::question_stored(hooks, &msg_result.message);
    if let Some(turn) = hooks.recorded.filter(|_| input.origin.persists_user_row()) {
        turn.question_stored(&msg_result.message.id).await;
    }
    // A member's post in the app reaches the group's connected chat as soon
    // as it is stored, ahead of the agent's reply (carnet#1683).
    if input.origin.persists_user_row() {
        room_relay::relay_to_connected_chat(
            ctx,
            profile.surface,
            &msg_result.conversation,
            &input.user_id,
            room_relay::RelayedRow::MemberPost,
            &msg_result.message.content,
            None,
        )
        .await;
    }
    refuse_when_llm_unhealthy(ctx).await?;
    Ok(msg_result)
}

/// The turn `input` is and the message it answers, for the tools it dispatches.
///
/// Only an athlete's own prompt is a stored message: a prompt the platform
/// composed is never written as the athlete's row (`resolve_turn_prompt`), so
/// it names none, and a read the turn starts answers no message of theirs.
pub(crate) fn turn_ask(input: &TurnInput, message: &MessageRecord) -> TurnAsk {
    ask_of(input.turn_id, input.origin, &message.id)
}

fn ask_of(turn_id: ConversationTurnId, origin: TurnOrigin, message_id: &str) -> TurnAsk {
    TurnAsk {
        turn_id: turn_id.0.to_string(),
        user_message_id: origin.persists_user_row().then(|| message_id.to_owned()),
    }
}

/// Fail the turn fast with a 503 while the LLM health probe reads
/// `Unhealthy`, rather than sending it to a chain known to be down.
///
/// `Unhealthy` means no tier answers. A dead head with a live tier behind it
/// is benched and reads `Healthy`, so the turn is admitted and that tier
/// serves it. While the chain reads `Unhealthy`, the one turn that claims the
/// recovery pass (at most one per five minutes) asks it again here, on its
/// own request's CPU, before the gate reads the status: a tier that answers
/// flips it to `Healthy` and that turn is admitted. No timer does this, as a
/// timer gets no CPU between requests under Cloud Run's `cpu_idle`
/// (carnet#1352; `pierre_llm::tier_bench`).
///
/// # Errors
///
/// Returns [`ErrorCode::ResourceUnavailable`] naming the provider the probe
/// found down.
async fn refuse_when_llm_unhealthy(ctx: &ChatPipelineContext) -> AppResult<()> {
    recover_if_due(
        &ctx.llm_health,
        ctx.chat_provider.as_ref(),
        &usage_sink(ctx),
    )
    .await;
    let snapshot = ctx.llm_health.snapshot().await;
    if !matches!(snapshot.status, LlmHealthStatus::Unhealthy) {
        return Ok(());
    }
    let provider = snapshot.provider.unwrap_or_else(|| "llm".to_owned());
    let last_error = snapshot.error.unwrap_or_else(|| "unknown".to_owned());
    warn!(
        provider = %provider,
        last_error = %last_error,
        "LLM probe is Unhealthy — failing chat turn fast with 503"
    );
    Err(AppError::new(
        ErrorCode::ResourceUnavailable,
        format!(
            "Our AI provider ({provider}) is temporarily unavailable. We've been notified — please try again in a minute or two."
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::PostPurpose;
    use uuid::Uuid;

    #[test]
    fn an_athletes_turn_names_the_message_it_answers() {
        let turn = ConversationTurnId(Uuid::new_v4());
        let ask = ask_of(turn, TurnOrigin::Athlete, "msg-1");
        assert_eq!(
            ask,
            TurnAsk {
                turn_id: turn.0.to_string(),
                user_message_id: Some("msg-1".to_owned()),
            },
            "an athlete's turn carries the turn and its stored message to its tools"
        );
    }

    #[test]
    fn a_platform_composed_turn_names_no_message() {
        let ask = ask_of(
            ConversationTurnId(Uuid::new_v4()),
            TurnOrigin::Platform(PostPurpose::CheckIn),
            "draft",
        );
        assert_eq!(
            ask.user_message_id, None,
            "a prompt the platform composed is not a message the athlete asked"
        );
    }
}
