// ABOUTME: Refusals the conversation's state caused: the slot a tool body says so through, and the loopback's per-turn store
// ABOUTME: The platform stamps such a refusal, and a round keeps its result in a row of its own that never replays (carnet#2041)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Refusals the conversation's state caused (carnet#2041).
//!
//! Some refusals are true only of the moment they were made: a guided walk
//! holding a plan save until the athlete agrees to stop it, the turn's one
//! clean room already spent, a name the turn did not offer. Replayed into a
//! later turn, each reads as a fact about what the agent can do, and the
//! agent refuses what it could do by then.
//!
//! The platform stamps such a refusal
//! ([`crate::protocol::types::state_block`]); a tool body never sets that
//! metadata (S12). A body that refuses on the conversation's state says so
//! through the slot the dispatch chokepoint scopes around it
//! ([`mark_refused`]), and the chokepoint stamps its refusal. A call the
//! turn did not offer is stamped where that is decided (`not_offered`).
//!
//! The in-process tool loops read the stamp off each answer and keep the
//! refused calls' results in a `tool_result` row of their own, stamped so no
//! later prompt replays it. A loopback call's answer reaches the turn only as
//! the text the agent's runtime reports, so the loopback surface records each
//! refused call under its turn (`StateRefusals`, with the chat tool loops),
//! and the turn's round splits the calls it names out of its row.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::task::futures::TaskLocalFuture;

#[cfg(feature = "client-chat")]
use crate::guardian::TurnKey;
#[cfg(feature = "client-chat")]
use crate::turn_store::{Stamp, TurnStore};

tokio::task_local! {
    /// Where the in-flight tool call's body says the conversation's state
    /// refused it.
    ///
    /// Scoped by the dispatch chokepoint around every tool body: a slot on a
    /// chat turn, read back once the body returns, and `None` otherwise, so
    /// a nested call never marks the call around it.
    static REFUSED_ON_STATE: Option<RefusalSlot>;
}

/// The slot one tool body marks when the conversation's state refused it,
/// shared with the chokepoint that scoped it.
#[derive(Debug, Clone, Default)]
pub(crate) struct RefusalSlot(Arc<AtomicBool>);

impl RefusalSlot {
    /// Whether the body refused on the conversation's state.
    pub(crate) fn refused(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Run a tool body with `slot` as its refusal slot: `None` for a call that
/// has none, which also hides the slot of any call around it.
///
/// The scope itself, not an `async fn` around it, for the reason
/// [`crate::turn_end::with_handoff`] gives.
pub(crate) fn with_refusal_slot<F: Future>(
    slot: Option<RefusalSlot>,
    body: F,
) -> TaskLocalFuture<Option<RefusalSlot>, F> {
    REFUSED_ON_STATE.scope(slot, body)
}

/// For a body about to refuse because of the conversation's state: mark its
/// call's slot, so the chokepoint stamps the refusal. Nothing to mark outside
/// a chat turn's call.
pub(crate) fn mark_refused() {
    if let Ok(Some(slot)) = REFUSED_ON_STATE.try_with(Clone::clone) {
        slot.0.store(true, Ordering::Release);
    }
}

/// A loopback call refused on the conversation's state.
///
/// Its turn's round finds it among the calls the agent's runtime reported:
/// the tool, and the reason it was refused with, which the text handed back
/// to the agent carries.
#[cfg(feature = "client-chat")]
#[derive(Debug, Clone)]
pub struct RefusedCall {
    tool_name: String,
    reason: String,
}

#[cfg(feature = "client-chat")]
impl RefusedCall {
    /// The call to `tool_name` refused with `reason`.
    #[must_use]
    pub fn new(tool_name: &str, reason: &str) -> Self {
        Self {
            tool_name: tool_name.to_owned(),
            reason: reason.to_owned(),
        }
    }

    /// Whether a call to `tool_name` the runtime reported as answered with
    /// `result` is this one: the same tool, handed back its reason. A
    /// refusal with no reason names no call.
    pub(crate) fn answered(&self, tool_name: &str, result: &str) -> bool {
        !self.reason.is_empty() && self.tool_name == tool_name && result.contains(&self.reason)
    }
}

/// Process-wide store of the loopback calls each turn's state refused,
/// shared via the runtime so the tool host's surface writes where the turn's
/// round reads.
#[cfg(feature = "client-chat")]
#[derive(Debug, Default)]
pub struct StateRefusals {
    /// Each turn's refused calls, in the order they were refused. The round
    /// takes them when it is recorded, and the loop that writes the turn's
    /// rounds drops what is left when it returns, so an entry outlives its
    /// turn only when that loop failed; the store's cap bounds those. A
    /// refusal the store loses replays as one did before.
    calls: TurnStore<Vec<RefusedCall>>,
}

#[cfg(feature = "client-chat")]
impl StateRefusals {
    /// Record that the turn under `key` refused `call` on the
    /// conversation's state.
    pub fn record(&self, key: &TurnKey, call: RefusedCall) {
        self.calls.record(key, Stamp::Latest, |held| {
            let mut calls = held.unwrap_or_default();
            calls.push(call);
            calls
        });
    }

    /// The calls the turn under `key` refused since its round last took
    /// them, in order, consumed.
    #[must_use]
    pub(crate) fn take(&self, key: &TurnKey) -> Vec<RefusedCall> {
        self.calls.take(key).unwrap_or_default()
    }

    /// Drop what the turn under `key` still holds: a refusal no round
    /// claimed has no row to keep apart.
    pub(crate) fn discard(&self, key: &TurnKey) {
        self.calls.take(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_body_marks_the_slot_of_its_own_call_only() {
        mark_refused();

        let slot = RefusalSlot::default();
        with_refusal_slot(Some(slot.clone()), async { mark_refused() }).await;
        assert!(slot.refused(), "bug: the chokepoint reads no refusal");

        let untouched = RefusalSlot::default();
        with_refusal_slot(Some(untouched.clone()), async {}).await;
        assert!(
            !untouched.refused(),
            "bug: a body that refused nothing reads as refused"
        );

        let outer = RefusalSlot::default();
        with_refusal_slot(
            Some(outer.clone()),
            with_refusal_slot(None, async { mark_refused() }),
        )
        .await;
        assert!(
            !outer.refused(),
            "bug: a nested call's refusal marked the call around it"
        );
    }

    #[cfg(feature = "client-chat")]
    #[test]
    fn a_refused_call_is_found_by_its_tool_and_the_reason_it_was_handed() {
        let call = RefusedCall::new("save_training_plan", "the athlete is mid walk");
        assert!(
            call.answered(
                "save_training_plan",
                "Tool execution failed: the athlete is mid walk"
            ),
            "bug: the reported refusal is not found"
        );
        assert!(
            !call.answered("get_activities", "the athlete is mid walk"),
            "bug: another tool's answer was taken for the refusal"
        );
        assert!(
            !call.answered("save_training_plan", "{\"saved\":true}"),
            "bug: an answer without the reason was taken for the refusal"
        );
        assert!(
            !RefusedCall::new("save_training_plan", "").answered("save_training_plan", "anything"),
            "bug: a refusal with no reason names every call to its tool"
        );
    }

    #[cfg(feature = "client-chat")]
    #[test]
    fn a_turns_refusals_are_kept_in_order_and_taken_once() {
        let store = StateRefusals::default();
        let turn = TurnKey::new(None, "turn-1");
        let other = TurnKey::new(None, "turn-2");
        store.record(&turn, RefusedCall::new("save_training_plan", "walk"));
        store.record(&other, RefusedCall::new("list_agents", "not found"));
        store.record(&turn, RefusedCall::new("get_activities", "not found"));

        let taken = store.take(&turn);
        assert_eq!(
            taken
                .iter()
                .map(|call| call.tool_name.as_str())
                .collect::<Vec<_>>(),
            vec!["save_training_plan", "get_activities"],
            "bug: a turn's refusals are its own, in order"
        );
        assert_eq!(
            store.take(&turn).len(),
            0,
            "bug: a turn's refusals are taken once"
        );
        store.discard(&other);
        assert_eq!(
            store.take(&other).len(),
            0,
            "bug: a discarded turn still holds its refusals"
        );
    }
}
