// ABOUTME: Wire shape of one chat turn — a faithful serialization of the pipeline's TurnEnvelope
// ABOUTME: Blocks arrive pre-decided; the client lays out what it is given and reconstructs nothing
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The in-app surface's turn response.
//!
//! One handler shape for every in-app turn — the LLM path, its SSE `done`
//! frame and the slash-command path all answer with this.
//! A flat body grows one optional string per feature and leaves the client
//! deciding what to draw by sniffing which of them are present; an ordered
//! block list does not.
//!
//! The server has already decided. The pipeline read the surface's
//! [`pierre_chat_pipeline::RenderCapabilities`] and produced an ordered block
//! list; this module resolves the parts that need server-side work (chart
//! specs become scenes) and serializes the rest verbatim.

use pierre_chat_pipeline::{
    NoticeKind, QuotaState, ReplyBlock, TurnAction, TurnEnvelope, TurnTelemetry,
};
use pierre_core::models::AiConsentOffer;
use pierre_database::database::MessageRecord;
use pierre_services::plan_card::PlanCardDraft;
use pierre_tool_runtime::turn_step;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::dto::{resolve_scene_blocks, stored_actions, ChatMessageAction, MessageResponse};
use crate::services::visual_attribution::reply_attribution;
use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;

/// One completed chat turn.
#[derive(Debug, Serialize, Deserialize)]
pub struct TurnResponse {
    /// Correlation identifier for the turn, matching the `turn_id` on the
    /// server's log lines and the per-turn LLM usage row.
    pub turn_id: String,
    /// The persisted user message.
    pub user_message: MessageResponse,
    /// What the assistant produced.
    pub assistant: AssistantResponse,
    /// Conversation `updated_at` after the turn landed.
    pub conversation_updated_at: String,
    /// The conversation the athlete is now on, when the turn moved them.
    ///
    /// Absent on every ordinary turn. `/reset` sets it: the thread the client
    /// posted to is archived and the next turn belongs to this one, so a
    /// client that reads it back different from the id it posted to opens
    /// this one. `/group create` sets it when it files the new group's chat
    /// beside the thread, and the command's own rows are filed there rather
    /// than in the thread posted to (carnet#1186). A messaging channel needs
    /// no such field — its session was already repointed server-side.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotated_to_conversation_id: Option<String>,
    /// The divider of the topic this turn opened, when `/reset` was typed in
    /// the athlete's personal thread (carnet#840).
    ///
    /// The athlete stays on the thread — nothing rotates — but the divider
    /// was written before the turn's own rows, so a client that reads this
    /// re-reads the thread to draw it in place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opened_topic_divider_id: Option<String>,
    /// The opening an agent posted because this turn bound it into the thread
    /// (carnet#735): `/agent add`, or `/group create` adopting the thread.
    ///
    /// Absent on every other turn. The row is already in the transcript,
    /// after the command's answer, and carries its starter questions in
    /// `actions`; a client appends it after [`Self::assistant`] instead of
    /// re-reading the thread.
    ///
    /// Absent too on a rotated turn, though `/reset` does welcome the fresh
    /// thread (carnet#750): that row is the first of
    /// [`Self::rotated_to_conversation_id`], which the client opens and reads
    /// whole, and appended here it would land under the archived thread the
    /// turn was posted to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub welcome_message: Option<MessageResponse>,
    /// Cost and provenance facts about the turn. Not for rendering.
    pub telemetry: TurnTelemetryResponse,
}

/// The assistant side of a turn.
#[derive(Debug, Serialize, Deserialize)]
pub struct AssistantResponse {
    /// The persisted assistant message — the durable transcript row.
    ///
    /// Its `scene_blocks` is always absent here: a live turn's charts arrive as
    /// a [`ReplyBlockResponse::Scene`] block, positioned among the prose. The
    /// field carries scenes only on the history read path, where there are no
    /// blocks to position them against.
    pub message: MessageResponse,
    /// What to render, in order.
    pub blocks: Vec<ReplyBlockResponse>,
    /// Finish reason reported by the LLM provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
}

/// One renderable piece of an assistant reply.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReplyBlockResponse {
    /// Markdown coaching text.
    Prose {
        /// The text to show.
        text: String,
    },
    /// A chart or table, already resolved into positioned primitives the
    /// client maps to SVG. Clients never see chart maths.
    Scene {
        /// JSON array of photograveur `RenderBlock`.
        scene_blocks: String,
    },
    /// A chart the client fetches as an image.
    SceneImage {
        /// Signed, short-TTL URL.
        url: String,
        /// MIME type of the image.
        mime_type: String,
        /// The chart's own title, when it had one.
        #[serde(skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
    },
    /// A schema-validated workout plan, rendered as a card.
    WorkoutPlan {
        /// The validated plan object.
        plan: Value,
        /// `subject` and `draft` beside `plan`, on a card in a human coach's
        /// thread about one athlete (carnet#1070); absent on every other card.
        #[serde(flatten)]
        coach_draft: Option<PlanCardDraft>,
    },
    /// The athlete's activities, rendered as their own panel.
    ActivityList {
        /// Pre-formatted list text.
        text: String,
    },
    /// Claim-verification results attached to the reply.
    Verdicts {
        /// One chip per flagged claim.
        chips: Vec<VerdictChipResponse>,
    },
    /// Controls the athlete can press.
    Actions {
        /// Label for the group, e.g. a picker's card title.
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// The controls.
        actions: Vec<ChatMessageAction>,
    },
    /// A provider connection needs re-authorizing.
    Reconnect {
        /// Provider slug, e.g. `"whoop"`.
        provider: String,
        /// Brand name to show.
        display_name: String,
        /// One-time authorization URL.
        url: String,
        /// Localized sentence explaining why; empty when the prose says it.
        text: String,
    },
    /// What the envelope check found on this turn's sessions, in the
    /// platform's own translated sentences (carnet#1495).
    EnvelopeNotice {
        /// The notice's heading.
        heading: String,
        /// One line per session.
        lines: Vec<String>,
    },
    /// The AI consents the turn's reads held data back for, each a switch
    /// the athlete turns on under the reply (carnet#1968).
    AiConsent {
        /// One switch per consent: its key and the relays its held
        /// recordings came through.
        consents: Vec<AiConsentOffer>,
    },
    /// A platform notice about the turn.
    Notice {
        /// What the notice is about.
        notice: NoticeResponse,
    },
}

/// One flagged claim.
#[derive(Debug, Serialize, Deserialize)]
pub struct VerdictChipResponse {
    /// The claim's own sentence, verbatim.
    pub claim: String,
    /// `true` when the claim violated a deterministic bound; `false` when it
    /// merely had no supporting evidence.
    pub contradicted: bool,
}

/// A platform notice attached to a turn.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NoticeResponse {
    /// A usage cap is close, or the athlete is inside its burst allowance.
    QuotaWarning {
        /// `"approaching"` or `"burst"`.
        level: String,
        /// Counter value at the pre-turn check.
        current: i64,
        /// The cap the counter is measured against.
        limit: i64,
        /// RFC3339 instant the counter resets at.
        resets_at: String,
    },
}

/// Cost and provenance facts about a turn.
#[derive(Debug, Serialize, Deserialize)]
pub struct TurnTelemetryResponse {
    /// Model the turn actually ran on.
    pub model: String,
    /// LLM provider the turn ran through.
    pub provider_name: String,
    /// Number of tool calls in the turn's tool loop.
    pub tool_calls_count: u32,
    /// Names of every tool invoked, in call order.
    pub tools_called: Vec<String>,
    /// What each of [`Self::tools_called`] did for the athlete, as its step's
    /// catalogue key (`chat.turn.step.*`), in the same order: the words a
    /// client folds a call no `progress` frame announced into (carnet#1887).
    pub tool_steps: Vec<String>,
    /// Wall time from handler entry to reply, in milliseconds.
    pub execution_time_ms: u64,
    /// Request parameters the serving provider reported ignoring; omitted
    /// when it honored all of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_warnings: Vec<String>,
}

impl TurnResponse {
    /// Serialize one envelope for the in-app surface.
    ///
    /// Chart axis labels resolve in [`TurnEnvelope::locale`] — the language
    /// the reply was actually written in — so a chart matches the prose beside
    /// it rather than the athlete's stored preference. Each chart is drawn
    /// with the attribution line the reply closes with, read against
    /// `registry` ([`reply_attribution`]).
    #[must_use]
    pub fn from_envelope(
        envelope: TurnEnvelope,
        execution_time_ms: u64,
        registry: &MessagingStringsRegistry,
    ) -> Self {
        let TurnEnvelope {
            turn_id,
            user_message,
            assistant,
            conversation,
            telemetry,
            quota: _,
            locale,
            answered_by,
            // An in-app turn is the athlete's own, and the athlete's turn is
            // always stored.
            posted: _,
        } = envelope;
        let attribution = reply_attribution(registry, &assistant.message.content);
        let reply = message_response(assistant.message);

        Self {
            turn_id: turn_id.to_string(),
            user_message: message_response(user_message),
            assistant: AssistantResponse {
                // The title the athlete reads the agent by, in their locale:
                // the envelope resolved it for this turn (carnet#1836). Only
                // beside the row's id, as a thread read back serves it.
                message: MessageResponse {
                    answered_by_title: reply.answered_by.as_ref().and(answered_by),
                    ..reply
                },
                blocks: assistant
                    .blocks
                    .into_iter()
                    .filter_map(|block| reply_block(block, &locale, attribution.as_deref()))
                    .collect(),
                finish_reason: assistant.finish_reason,
            },
            conversation_updated_at: conversation.updated_at,
            // Only a command rotates or divides a thread, and this is the
            // pipeline path.
            rotated_to_conversation_id: None,
            opened_topic_divider_id: None,
            welcome_message: None,
            telemetry: telemetry_response(telemetry, execution_time_ms),
        }
    }
}

/// Serialize a persisted message row without its stored scenes, controls or
/// room quote.
///
/// The turn's charts and buttons ride the block list; repeating them here
/// would draw every one twice on a client that renders both. A quote shows
/// only where the thread's coaching gates were asked for the request
/// ([`QuoteReading`](super::room_quote::QuoteReading)), which this cannot
/// know (carnet#1249).
pub(super) fn message_response(record: MessageRecord) -> MessageResponse {
    MessageResponse {
        id: record.id,
        role: record.role,
        content: record.content,
        token_count: record.token_count,
        scene_blocks: None,
        finish_reason: record.finish_reason,
        actions: None,
        envelope_notice: None,
        ai_consent: None,
        channel_type: record.channel_type,
        quote: None,
        check_in: None,
        created_at: record.created_at,
        turn_attempted_write: record.turn_attempted_write,
        answered_by: record.answered_by.map(|answered| answered.agent_id),
        answered_by_title: None,
    }
}

/// An agent's just-written welcome row, its starter questions decoded from
/// the stored actions block so the client draws them without a re-read.
pub(super) fn welcome_response(record: MessageRecord) -> MessageResponse {
    let actions = stored_actions(record.content_blocks.as_deref());
    MessageResponse {
        actions,
        ..message_response(record)
    }
}

/// Convert one envelope block, dropping the ones that resolve to nothing.
///
/// A chart whose spec will not resolve is dropped and logged inside
/// [`resolve_scene_blocks`] rather than failing the turn: one malformed chart
/// must never cost the athlete the reply carrying it.
fn reply_block(
    block: ReplyBlock,
    reply_locale: &str,
    attribution: Option<&str>,
) -> Option<ReplyBlockResponse> {
    Some(match block {
        ReplyBlock::Prose { text } => ReplyBlockResponse::Prose { text },
        ReplyBlock::Scene { specs } => ReplyBlockResponse::Scene {
            scene_blocks: resolve_scene_blocks(Some(&specs), reply_locale, attribution)?,
        },
        ReplyBlock::SceneImage {
            url,
            mime_type,
            caption,
        } => ReplyBlockResponse::SceneImage {
            url,
            mime_type,
            caption,
        },
        ReplyBlock::WorkoutPlan { plan, coach_draft } => ReplyBlockResponse::WorkoutPlan {
            plan: serde_json::from_str(&plan).ok()?,
            coach_draft,
        },
        ReplyBlock::ActivityList { text } => ReplyBlockResponse::ActivityList { text },
        ReplyBlock::Verdicts { chips } => ReplyBlockResponse::Verdicts {
            chips: chips
                .into_iter()
                .map(|chip| VerdictChipResponse {
                    claim: chip.claim,
                    contradicted: chip.contradicted,
                })
                .collect(),
        },
        ReplyBlock::Actions { title, actions } => ReplyBlockResponse::Actions {
            title,
            actions: actions.into_iter().map(chat_message_action).collect(),
        },
        ReplyBlock::Reconnect {
            provider,
            display_name,
            url,
            text,
        } => ReplyBlockResponse::Reconnect {
            provider,
            display_name,
            url,
            text,
        },
        ReplyBlock::EnvelopeNotice { heading, lines } => {
            ReplyBlockResponse::EnvelopeNotice { heading, lines }
        }
        ReplyBlock::AiConsent { consents } => ReplyBlockResponse::AiConsent { consents },
        ReplyBlock::Notice { kind } => ReplyBlockResponse::Notice {
            notice: notice_response(kind),
        },
    })
}

/// Serialize one control for the wire.
fn chat_message_action(action: TurnAction) -> ChatMessageAction {
    ChatMessageAction {
        label: action.label,
        action_type: action.kind.as_str().to_owned(),
        value: action.value,
    }
}

/// Serialize a notice for the wire.
fn notice_response(kind: NoticeKind) -> NoticeResponse {
    match kind {
        NoticeKind::QuotaWarning(warning) => NoticeResponse::QuotaWarning {
            level: warning.level.as_str().to_owned(),
            current: warning.current,
            limit: warning.limit,
            resets_at: warning.resets_at,
        },
    }
}

/// Serialize the turn's cost and provenance facts.
fn telemetry_response(telemetry: TurnTelemetry, execution_time_ms: u64) -> TurnTelemetryResponse {
    let tool_steps: Vec<String> = telemetry
        .tools_called
        .iter()
        .map(|tool| turn_step::for_tool(tool).key().to_owned())
        .collect();
    TurnTelemetryResponse {
        model: telemetry.model,
        provider_name: telemetry.provider_name,
        tool_calls_count: telemetry.tool_calls_count,
        tools_called: telemetry.tools_called,
        tool_steps,
        execution_time_ms,
        provider_warnings: telemetry.provider_warnings,
    }
}

/// Build the block list for a turn the platform answered without the pipeline.
///
/// The slash-command path produces a reply the same way any turn does —
/// text, optional controls, and whatever the pre-turn quota check measured —
/// so it reaches the client through the same block list rather than through
/// fields of its own.
#[must_use]
pub(super) fn platform_blocks(
    text: String,
    title: Option<String>,
    actions: Vec<TurnAction>,
    quota: &QuotaState,
) -> Vec<ReplyBlockResponse> {
    let mut blocks = Vec::new();
    if !text.trim().is_empty() {
        blocks.push(ReplyBlockResponse::Prose { text });
    }
    if !actions.is_empty() {
        blocks.push(ReplyBlockResponse::Actions {
            title,
            actions: actions.into_iter().map(chat_message_action).collect(),
        });
    }
    if let QuotaState::Warning(warning) = quota {
        blocks.push(ReplyBlockResponse::Notice {
            notice: notice_response(NoticeKind::QuotaWarning(warning.clone())),
        });
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_names_the_step_of_every_tool_the_turn_ran_in_call_order() {
        let telemetry = TurnTelemetry {
            model: "m".to_owned(),
            provider_name: "p".to_owned(),
            tools_called: vec![
                "get_training_plan".to_owned(),
                "save_training_plan".to_owned(),
                "frobnicate_widgets".to_owned(),
            ],
            tool_calls_count: 3,
            activity_list_captured: false,
            activities_prefetched: false,
            usage: None,
            quota_exempt_usage: None,
            identity_leak: None,
            provider_warnings: Vec::new(),
        };
        let response = telemetry_response(telemetry, 10);
        assert_eq!(
            response.tool_steps,
            [
                "chat.turn.step.readPlan",
                "chat.turn.step.savePlan",
                "chat.turn.step.lookingUp",
            ],
            "one step key per tool, in the order the tools ran"
        );
        assert_eq!(
            response.tools_called.len(),
            response.tool_steps.len(),
            "a bug: every tool the turn ran has exactly one step"
        );
    }
}
