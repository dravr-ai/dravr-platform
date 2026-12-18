// ABOUTME: Stage 2 of a turn: store the prompt it answers, then refuse it while the LLM is down
// ABOUTME: Also names the message the turn answers (TURN_ASK), and an untitled thread after the athlete's first words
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
use crate::stages::persistence::{asked_privately, load_stored_question, resolve_turn_prompt};
use crate::surface_profile::SurfaceProfile;
use crate::thread_title::name_after_first_words;
use crate::turn::{TurnInput, UserMessageResult};
use crate::turn_stop;

/// Stage 2: resolve the prompt the turn answers, record it on the turn's stop
/// handle, then refuse the turn while the LLM probe reads the provider down.
///
/// Refused only once the question is on file: a turn the provider outage stops
/// still leaves the sender's words on the thread, for the surface to close with
/// its notice rather than to lose (carnet#1362).
///
/// A turn another run already started ([`crate::hooks::RecordedTurn`]) and
/// recorded the question of has it stored, and its post into the group's
/// connected chat taken: this run loads that row and does neither again, so a
/// resumed turn never shows the athlete's question twice (carnet#1352). A run
/// cut before it recorded the question leaves the next one to store it again,
/// which writes nothing twice, and to post it (carnet#2136).
///
/// An athlete's words stored here name the thread they were written in when
/// nobody has named it yet ([`name_after_first_words`]): the stage every
/// surface's turn passes through, so a thread opened in the app, on the web or
/// from a messaging chat is named the same way. A prompt the platform composed
/// is not the athlete's words and names nothing.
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
    if input.origin.persists_user_row() {
        name_after_first_words(
            ctx.repos.chat.as_ref(),
            &ctx.messaging_strings_registry,
            &msg_result.conversation,
            &input.user_id,
            input.conversation_tenant_id,
            &msg_result.message.content,
        )
        .await;
        // A member's post in the app reaches the group's connected chat as
        // soon as it is stored, ahead of the agent's reply (carnet#1683).
        let relay = room_relay::question_relay(
            ctx,
            profile.surface,
            &msg_result.conversation,
            &input.user_id,
            &msg_result.message.content,
        );
        if let Some(turn) = hooks.recorded {
            turn.question_stored(&msg_result.message.id, relay).await;
        } else if let Some(relay) = relay {
            relay.await;
        }
    }
    refuse_when_llm_unhealthy(ctx).await?;
    Ok(msg_result)
}

/// The turn `input` is and the message it answers, for the tools it dispatches.
///
/// Only an athlete's own prompt is a stored message: a prompt the platform
/// composed is never written as the athlete's row (`resolve_turn_prompt`), so
/// it names none, and a read the turn starts answers no message of theirs. A
/// message asked again in its asker's private place says so, so the turn
/// never passes it on again (carnet#2048).
pub(crate) fn turn_ask(input: &TurnInput, message: &MessageRecord) -> TurnAsk {
    ask_of(input.turn_id, input.origin, message)
}

fn ask_of(turn_id: ConversationTurnId, origin: TurnOrigin, message: &MessageRecord) -> TurnAsk {
    let stored = origin.persists_user_row();
    TurnAsk {
        turn_id: turn_id.0.to_string(),
        user_message_id: stored.then(|| message.id.clone()),
        asked_privately: stored && asked_privately(message).is_some(),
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
    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::{AskedPrivately, PersistedReplyBlock, PostPurpose, PrivateReach};
    use pierre_core::transport::TransportPolicy;
    use uuid::Uuid;

    fn question(id: &str, content_blocks: Option<String>) -> MessageRecord {
        MessageRecord {
            id: id.to_owned(),
            conversation_id: "thread".to_owned(),
            role: "user".to_owned(),
            content: "what should I ride tomorrow?".to_owned(),
            token_count: None,
            prompt_tokens: None,
            model: None,
            finish_reason: None,
            content_blocks,
            created_at: Timestamp::now().to_rfc3339(),
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: Some("web".to_owned()),
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: Vec::new(),
        }
    }

    #[test]
    fn an_athletes_turn_names_the_message_it_answers() {
        let turn = ConversationTurnId(Uuid::new_v4());
        let ask = ask_of(turn, TurnOrigin::Athlete, &question("msg-1", None));
        assert_eq!(
            ask,
            TurnAsk {
                turn_id: turn.0.to_string(),
                user_message_id: Some("msg-1".to_owned()),
                asked_privately: false,
            },
            "an athlete's turn carries the turn and its stored message to its tools"
        );
    }

    #[test]
    fn a_platform_composed_turn_names_no_message() {
        let ask = ask_of(
            ConversationTurnId(Uuid::new_v4()),
            TurnOrigin::Platform(PostPurpose::CheckIn),
            &question("draft", None),
        );
        assert_eq!(
            ask.user_message_id, None,
            "a prompt the platform composed is not a message the athlete asked"
        );
    }

    // carnet#2048: a question asked again privately is never passed on again.
    #[test]
    fn a_message_asked_privately_says_so_to_its_tools() {
        let marker = PersistedReplyBlock::AskedPrivately(AskedPrivately {
            origin_message_id: "origin-1".to_owned(),
            reach: PrivateReach::App,
        });
        let blocks = serde_json::to_string(&[marker]).expect("test setup bug: a marker encodes");
        let ask = ask_of(
            ConversationTurnId(Uuid::new_v4()),
            TurnOrigin::Athlete,
            &question("asked-again", Some(blocks)),
        );
        assert!(
            ask.asked_privately,
            "bug: a question carrying AskedPrivately must reach its tools as asked privately"
        );
    }
}
