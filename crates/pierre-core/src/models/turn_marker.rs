// ABOUTME: Turn markers a stored row carries in content_blocks: where a stopped notice stands, and a question answered privately
// ABOUTME: Bookkeeping about the row, filtered by is_turn_marker_block, never drawn by a client
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use serde::{Deserialize, Serialize};

/// The `type` discriminator of the entry a privately asked question carries —
/// see [`AskedPrivately`].
pub const ASKED_PRIVATELY_BLOCK_TYPE: &str = "asked_privately";

/// The `type` discriminator of the entry a privately asked question's reply
/// carries — see [`AnswerTo`].
pub const ANSWER_TO_BLOCK_TYPE: &str = "answer_to";

/// Where a stopped notice stands with the turn it stopped (carnet#1519).
///
/// The stop request writes the notice pending. The stopped turn settles it
/// once it has written what it owes the notice — the envelope notice for the
/// writes it made before the stop, when they earned one — and the stop
/// request answers only then, so a re-read right after the stop reads the
/// notice whole.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopState {
    /// Written by the stop request; the stopped turn has not settled it yet.
    #[default]
    Pending,
    /// The stopped turn wrote what it owes the notice.
    Settled,
}

impl StopState {
    /// Whether the stopped turn has yet to settle the notice.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        matches!(self, Self::Pending)
    }
}

/// A question asked again on its asker's behalf, in their private place.
///
/// Carried by the `user` row the private turn answers (carnet#2048).
/// It names the message the asker sent where it could not be answered, so a
/// repeat is recognised, and how the answer reaches them. A turn whose
/// question carries it is never offered to ask privately again, so a
/// question is passed on once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskedPrivately {
    /// Id of the `user` row the asker sent where it could not be answered.
    pub origin_message_id: String,
    /// How the private answer reaches the asker.
    pub reach: PrivateReach,
}

/// How a private answer reaches its asker (carnet#2048).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrivateReach {
    /// In Dravr's own app: the reply lands unread, with a push.
    App,
    /// Asked from a messaging group chat: the reply is sent privately to the
    /// asker on that chat's own channel, never to the room.
    Chat {
        /// The channel the group chat is on (`telegram`, `slack`, …).
        channel: String,
        /// The tenant the channel's bot belongs to.
        channel_tenant_id: String,
        /// The group chat the question was asked in, which the reply is
        /// never addressed to; its room note goes there.
        room_chat_id: String,
        /// The asker's own id on the channel, which the reply is addressed to.
        sender_channel_id: String,
        /// The chat thread the question was asked in, when the channel has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
}

/// The reply a privately asked question received (carnet#2048).
///
/// Carried by the assistant row the private turn stores, naming its
/// question, so the question counts as answered by this reply and by no
/// other row that lands in the same conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerTo {
    /// Id of the `user` row the reply answers.
    pub question_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_reach_round_trips_with_its_kind() {
        let reach = PrivateReach::Chat {
            channel: "telegram".to_owned(),
            channel_tenant_id: "bot-tenant".to_owned(),
            room_chat_id: "-100".to_owned(),
            sender_channel_id: "42".to_owned(),
            thread_id: None,
        };
        let json = serde_json::to_value(&reach).expect("test setup bug: a reach serialises");
        assert_eq!(
            json["kind"], "chat",
            "bug: the reach names its kind: {json}"
        );
        assert!(
            json.get("thread_id").is_none(),
            "bug: an absent thread is omitted: {json}"
        );
        let back: PrivateReach =
            serde_json::from_value(json).expect("test setup bug: a reach deserialises");
        assert_eq!(back, reach, "bug: the reach did not round-trip");
    }
}
