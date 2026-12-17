// ABOUTME: Answers a turn with platform-authored text and its next steps, skipping the LLM entirely
// ABOUTME: Used where only the platform can state the reply truthfully — a walk's wrap-up, a scope rail

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Turns the platform answers itself.
//!
//! Almost every reply is the agent's. A few are not: the calibration wrap-up
//! reports how many of the athlete's answers actually landed and names a
//! safety topic that produced none — claims only the platform can make
//! truthfully, since an agent asked to summarize its own interview has no view
//! of what the extractor wrote and every incentive to declare success.
//!
//! Everything downstream of the dispatch still runs as usual, so the turn is
//! indistinguishable from any other to callers: the reply is persisted, the
//! conversation reloaded, and the result decomposed through the same
//! [`build_envelope`] every surface reads. The reply's next steps ride the
//! same way — persisted on the row, laid out as the envelope's actions — so a
//! reload shows the buttons the live turn did.

use std::fmt;

use pierre_core::errors::AppResult;
use pierre_core::models::{AddMessageParams, TurnOrigin};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::database::{ConversationRecord, MessageRecord};
use pierre_providers::ai_scope;
use tracing::warn;

use crate::envelope::{build_envelope, ReplyBlockKind, TurnEnvelope, TurnState, TurnTelemetry};
use crate::hooks::PipelineHooks;
use crate::next_steps::NextSteps;
use crate::quota_policy::settle_turn_notice;
use crate::room_copy;
use crate::surface_profile::SurfaceProfile;
use crate::team_offer;
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

use super::agent_session::finalize_session_state;
use super::persistence::{persist_assistant_response_about, with_answer_key, ReplyWrite};

/// Stand-in for the agent reply when extraction runs over a turn the platform
/// answered itself.
///
/// The platform-authored text is a report about the interview, not an agent turn
/// about the athlete; handing it to the extractor would mint facts out of the
/// platform's own summary of what it just captured. The athlete's message is
/// theirs either way, so the reply side is replaced and the user side is
/// extracted — the same split `WITHHELD_REPLY_TRANSCRIPT_MARKER` makes for a
/// withheld reply, worded for a reply that was never generated rather than one
/// that was suppressed.
pub const PLATFORM_REPLY_TRANSCRIPT_MARKER: &str =
    "(the platform answered this turn itself; extract only from the user turn above)";

/// Provider label recorded for a turn the platform answered itself. Named
/// rather than blank so a usage row with no token counts is explicable.
const DETERMINISTIC_PROVIDER: &str = "platform";

/// Finish reason recorded for a platform-authored reply.
pub const DETERMINISTIC_FINISH_REASON: &str = "deterministic";

/// A reply the platform wrote: the words the athlete reads, and the next
/// steps offered beside them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformReply {
    /// The reply's text, persisted as the assistant row's content.
    pub text: String,
    /// What the athlete can do next, in one tap.
    pub next_steps: NextSteps,
}

impl PlatformReply {
    /// A reply that offers nothing to tap.
    #[must_use]
    pub fn text_only(text: String) -> Self {
        Self {
            text,
            next_steps: NextSteps::default(),
        }
    }
}

/// Everything [`deliver`] needs from the turn so far.
pub struct DeterministicReplyInputs<'a> {
    /// Shared pipeline context.
    pub ctx: &'a ChatPipelineContext,
    /// The turn being answered.
    pub input: &'a TurnInput,
    /// The turn's hooks: the recorded row its reply is stored behind.
    pub hooks: &'a PipelineHooks<'a>,
    /// What the surface can render — the platform-authored reply is
    /// decomposed into blocks through the same constructor as any other.
    pub profile: &'a SurfaceProfile,
    /// Model the turn resolved to, recorded on the persisted row.
    pub active_model: String,
    /// The already-persisted user message.
    pub user_message: MessageRecord,
    /// Conversation the turn belongs to.
    pub conv: &'a ConversationRecord,
}

// The turn and the persisted user message carry the athlete's own words: only
// their ids and the message's length print.
impl fmt::Debug for DeterministicReplyInputs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeterministicReplyInputs")
            .field("turn_id", &self.input.turn_id)
            .field("profile", &self.profile)
            .field("active_model", &self.active_model)
            .field("user_message_id", &self.user_message.id)
            .field("user_message_len", &self.user_message.content.len())
            .field("conversation_id", &self.conv.id)
            .finish_non_exhaustive()
    }
}

/// Answer the turn with platform-authored text, skipping the LLM entirely.
///
/// Deliberately skipped: post-processing (guardrails, claim verification,
/// identity-leak detection) and assistant-side learning. All of them exist to
/// police or learn from model-generated text, and this text has no model behind
/// it — running the leak detector over a locale string the platform wrote would
/// only ever produce false positives.
///
/// Memory extraction is NOT skipped, but it belongs to the caller: extraction
/// reads the athlete's inbound message, which is theirs whoever wrote the
/// reply, and only the caller knows which guided topic that message answers.
///
/// # Errors
///
/// Returns the persistence error when the assistant row or its room entry
/// cannot be written, and when another run holds the turn's row.
/// The turn is lost rather than reported as delivered: a wrap-up the athlete
/// reads but the transcript never records would be replayed as a missing turn
/// on the next prompt assembly.
pub async fn deliver(
    inputs: DeterministicReplyInputs<'_>,
    reply: PlatformReply,
) -> AppResult<TurnEnvelope> {
    let DeterministicReplyInputs {
        ctx,
        input,
        hooks,
        profile,
        active_model,
        user_message,
        conv,
    } = inputs;
    let PlatformReply {
        text: content,
        next_steps,
    } = reply;
    // The steps were picked from one athlete's state, and a shared room would
    // read them back to everyone: a reply the room reads offers none.
    let next_steps = if input.is_direct_message {
        next_steps
    } else {
        NextSteps::default()
    };
    // An offer's links are tapped, never typed: a surface that writes its
    // controls as text is made no offer.
    let next_steps = if profile.render.renders(ReplyBlockKind::Actions) {
        next_steps
    } else {
        next_steps.without_team_offer()
    };

    // A platform reply carries no chart or plan, so its steps are the row's
    // only stored block.
    let content_blocks = next_steps.stored_blocks(None).unwrap_or_else(|e| {
        warn!(error = %e, "next steps could not be encoded; persisting the reply without them");
        None
    });
    // A question asked privately counts as answered by this reply alone
    // (carnet#2048).
    let content_blocks = with_answer_key(content_blocks, &user_message);
    let assistant_params = AddMessageParams {
        tenant_id: input.conversation_tenant_id,
        conversation_id: &input.conversation_id,
        user_id: &input.user_id,
        role: "assistant",
        content: &content,
        token_count: None,
        finish_reason: Some(DETERMINISTIC_FINISH_REASON),
        prompt_tokens: None,
        model: Some(&active_model),
        content_blocks: content_blocks.as_deref(),
        transport_policy: ai_scope::derived_policy(),
        channel_type: Some(profile.surface.wire_channel()),
        about_user_id: None,
        // No model ran, but this turn does record the athlete's last interview
        // answer: it is not a reply to offer again.
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &ai_scope::derived_consent_sources(),
    };
    // Stored under the id the turn fixes, behind its recorded row, so a run
    // that settles the turn after a cut finds this reply and makes the room
    // entry this one did not get to (carnet#2141).
    let write = ReplyWrite::of_platform(hooks);
    let (assistant_message, updated_conversation, _) = persist_assistant_response_about(
        ctx.repos.chat.as_ref(),
        &assistant_params,
        &write,
        input.conversation_tenant_id,
        input.origin,
    )
    .await?;
    if input.origin == TurnOrigin::Athlete {
        room_copy::copy_reply(
            ctx,
            hooks,
            profile.surface,
            &updated_conversation,
            (input.conversation_tenant_id, &input.user_id),
            (&assistant_message, write.reads()),
        )
        .await?;
    }

    finalize_session_state(&ctx.data, conv.session_id.as_deref(), input).await;

    // Same rule as the model path: the slot is taken only once a reply exists
    // (registre#260).
    let quota = settle_turn_notice(ctx, input).await;
    next_steps.report_shown(
        &input.user_id,
        input.conversation_tenant_id,
        profile.surface,
    );
    if let (Some(pillar), Ok(user_id)) =
        (next_steps.team_offer_pillar(), parse_uuid(&input.user_id))
    {
        team_offer::record_shown(&ctx.repos, input.tool_tenant_id, user_id, pillar).await;
    }

    Ok(build_envelope(
        profile,
        TurnState {
            turn_id: input.turn_id,
            user_message,
            assistant_message,
            conversation: updated_conversation,
            content,
            finish_reason: Some(DETERMINISTIC_FINISH_REASON.to_owned()),
            activity_list: None,
            introduction_end: None,
            telemetry: TurnTelemetry {
                model: active_model,
                provider_name: DETERMINISTIC_PROVIDER.to_owned(),
                tools_called: Vec::new(),
                tool_calls_count: 0,
                activity_list_captured: false,
                activities_prefetched: false,
                usage: None,
                quota_exempt_usage: None,
                identity_leak: None,
                provider_warnings: Vec::new(),
            },
            quota,
            reconnect: None,
            ai_consent: Vec::new(),
            verdict_chips: Vec::new(),
            scene_images: Vec::new(),
            actions: next_steps.into_actions(),
            actions_title: None,
            // The platform wrote this reply, not the agent.
            answered_by: None,
        },
    ))
}
