// ABOUTME: What a tool body hands its dispatch chokepoint: its effect, a write held for the clean room, a refusal on the conversation's state
// ABOUTME: One slot of each is scoped around every body and read back once it returns; a nested dispatch gets slots of its own

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::future::Future;

use tokio::task::futures::TaskLocalFuture;

use super::UniversalExecutor;
use crate::clean_room::{self, HeldSlot, HeldWrite};
use crate::protocol::types::{failed_dispatch, stamped_state_block, UniversalResponse};
use crate::protocols::ProtocolError;
use crate::state_refusal::{self, RefusalSlot};
use crate::turn_end::{self, HandoffSlot};

/// The slots one call's body runs with, shared with the chokepoint that
/// scoped them.
#[derive(Debug)]
pub(super) struct BodySlots {
    /// Where a chat turn's call hands its effect over, giving its destructive
    /// charge back when it wrote nothing destructive (carnet#1702).
    handoff: Option<HandoffSlot>,
    /// Where a body on a turn with a clean-room writer holds its write
    /// (carnet#2041).
    held: Option<HeldSlot>,
    /// Where a chat turn's body says the conversation's state refused it
    /// (carnet#2041).
    refused: Option<RefusalSlot>,
}

/// A tool body scoped with its slots.
type Scoped<F> = TaskLocalFuture<
    Option<HandoffSlot>,
    TaskLocalFuture<Option<HeldSlot>, TaskLocalFuture<Option<RefusalSlot>, F>>,
>;

impl UniversalExecutor {
    /// The slots a call to `tool_name` runs its body with.
    ///
    /// A call that answers a chat turn under its real turn token may hand
    /// its effect over, and may say the conversation's state refused it; a
    /// one-shot MCP or A2A call is its own turn, and a read of a coached
    /// athlete (`in_conversation` false) answers into no conversation, so it
    /// hands over nothing. A body on a turn with a clean-room writer may hold
    /// its write there.
    pub(super) fn body_slots(&self, tool_name: &str, in_conversation: bool) -> BodySlots {
        let chat_turn = self.turn_token.is_some() && self.turn_ask.is_some();
        BodySlots {
            handoff: (chat_turn && in_conversation).then(HandoffSlot::default),
            held: self.held_slot(tool_name),
            refused: chat_turn.then(RefusalSlot::default),
        }
    }
}

impl BodySlots {
    /// `body` under these slots, each `None` hiding the slot of any call
    /// around it. The scopes themselves, for the reason
    /// [`turn_end::with_handoff`] gives.
    pub(super) fn scoped<F: Future>(&self, body: F) -> Scoped<F> {
        turn_end::with_handoff(
            self.handoff.clone(),
            clean_room::with_held_slot(
                self.held.clone(),
                state_refusal::with_refusal_slot(self.refused.clone(), body),
            ),
        )
    }

    /// Whether the body handed its effect over.
    pub(super) fn handed(&self) -> bool {
        self.handoff.as_ref().is_some_and(HandoffSlot::handed)
    }

    /// The write the body held onto a named athlete for the turn's clean
    /// room, if it did.
    pub(super) fn held_write(&self, tool_name: &str) -> Option<HeldWrite> {
        UniversalExecutor::held_by_body(self.held.as_ref(), tool_name)
    }

    /// The answer to a body whose failure was raised as `raised`: when the
    /// body said the conversation's state refused it, the refusal the model
    /// reads, stamped so its row never replays as a fact (carnet#2041);
    /// otherwise the raised error.
    pub(super) fn answer_raised(
        &self,
        raised: ProtocolError,
    ) -> Result<UniversalResponse, ProtocolError> {
        if self.refused.as_ref().is_some_and(RefusalSlot::refused) {
            return Ok(stamped_state_block(failed_dispatch(&raised)));
        }
        Err(raised)
    }
}
