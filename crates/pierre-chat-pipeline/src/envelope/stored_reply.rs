// ABOUTME: A stored reply laid out again from its row alone, for a run that delivers what a cut run stored
// ABOUTME: The row's words, plan, notice, charts, AI consent switches and buttons; what only the live turn held is gone

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The reply a cut turn stored, as its row holds it (carnet#2141).

use pierre_core::models::PersistedReplyBlock;
use pierre_database::database::MessageRecord;

use super::stored_blocks::split_stored_blocks;
use super::{lay_out, ActionKind, AssistantTurn, ReplyParts, TurnAction};
use crate::surface_profile::RenderCapabilities;
use crate::turn_stop::markers;

impl AssistantTurn {
    /// The reply `message` stores, laid out for `render` as
    /// [`build_envelope`](super::build_envelope) laid out the live turn's.
    ///
    /// The row holds the reply's words, its plan, notice and charts, its AI
    /// consent switches and its buttons, and those are what is laid out. The
    /// turn that wrote it drew an activity list, chart images, verdict chips,
    /// a reconnect offer and the usage-cap notice beside them for its own
    /// response alone.
    #[must_use]
    pub fn from_stored(render: &RenderCapabilities, message: MessageRecord) -> Self {
        let mut parts = ReplyParts {
            content: message.content.clone(),
            stored: split_stored_blocks(message.content_blocks.as_deref()),
            ..ReplyParts::default()
        };
        for marker in markers(&message) {
            match marker {
                PersistedReplyBlock::Actions { title, actions } => {
                    parts.actions_title = title;
                    parts.actions = actions
                        .into_iter()
                        .map(|action| TurnAction {
                            label: action.label,
                            kind: ActionKind::from_wire(&action.action_type),
                            value: action.value,
                        })
                        .collect();
                }
                PersistedReplyBlock::AiConsent { consents } => parts.ai_consent = consents,
                _ => {}
            }
        }
        Self {
            blocks: lay_out(render, parts),
            finish_reason: message.finish_reason.clone(),
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::{ACTIONS_BLOCK_TYPE, AI_CONSENT_BLOCK_TYPE};
    use pierre_core::transport::TransportPolicy;
    use serde_json::{json, Value};

    use super::*;
    use crate::envelope::ReplyBlock;
    use crate::surface_profile::{SurfaceId, SurfaceProfile, SurfaceRequest};

    fn stored(blocks: &Value) -> MessageRecord {
        MessageRecord {
            id: "reply".to_owned(),
            conversation_id: "home".to_owned(),
            role: "assistant".to_owned(),
            content: "Ride easy on Sunday.".to_owned(),
            token_count: None,
            prompt_tokens: None,
            model: None,
            finish_reason: Some("stop".to_owned()),
            content_blocks: Some(blocks.to_string()),
            created_at: "2026-12-16T12:00:00Z".to_owned(),
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: Some("web".to_owned()),
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: Vec::new(),
        }
    }

    /// The words, the switches and the buttons come back from the row, and
    /// the answer key, which is bookkeeping, is laid out as nothing.
    #[test]
    fn a_stored_reply_keeps_its_words_switches_and_buttons() {
        let web = SurfaceProfile::resolve(&SurfaceRequest {
            surface: SurfaceId::Web,
            locale: "en".to_owned(),
            transport: None,
            prose_contract: None,
        });
        let reply = AssistantTurn::from_stored(
            &web.render,
            stored(&json!([
                { "type": "answer_to", "question_id": "q" },
                { "type": AI_CONSENT_BLOCK_TYPE, "consents": [
                    { "provider": "garmin", "relayed_through": [] },
                ] },
                { "type": ACTIONS_BLOCK_TYPE, "title": null, "actions": [
                    { "label": "Plan it", "action_type": "postback", "value": "/plan" },
                    { "label": "Open", "action_type": "url", "value": "https://dravr.ai" },
                ] },
            ])),
        );
        assert_eq!(
            reply.prose(),
            "Ride easy on Sunday.",
            "bug: the stored reply lost its words"
        );
        let [ReplyBlock::Prose { .. }, ReplyBlock::AiConsent { consents }, ReplyBlock::Actions {
            title: None,
            actions,
        }] = reply.blocks.as_slice()
        else {
            panic!(
                "bug: the stored reply lost or gained a block: {:?}",
                reply.blocks
            );
        };
        assert_eq!(
            consents[0].provider, "garmin",
            "bug: the stored switch names another consent"
        );
        assert_eq!(
            actions
                .iter()
                .map(|action| (action.value.as_str(), action.kind))
                .collect::<Vec<_>>(),
            [
                ("/plan", ActionKind::Postback),
                ("https://dravr.ai", ActionKind::OpenUrl),
            ],
            "bug: a stored button changed what it sends or opens"
        );
    }
}
