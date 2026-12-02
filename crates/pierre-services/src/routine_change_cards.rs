// ABOUTME: The parked cards that offer to change a routine, as the store holds them: which wait for one routine, and retiring them
// ABOUTME: One place for it, shared by the agent's redraft, a late press and a change its owner makes in Settings

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Waiting change cards (carnet#1793).
//!
//! The platform offers to change a routine with a card it parks in the
//! pending-action store ([`ROUTINE_CHANGE_OFFER_ACTION`]) under the routine's
//! owner, in the routine's tenant, for seven days. Whatever answers the
//! offer another way retires the card, so its buttons answer that it was
//! already answered and change nothing:
//!
//! - its owner asks the agent to redraft the routine (the chat pipeline);
//! - its owner edits, pauses, resumes or deletes the routine themselves
//!   ([`crate::user_routines`]): the routine the card was drawn about is no
//!   longer the one they would be pausing or deleting.
//!
//! Retiring a card gives nothing back: it was shown, so the week's one offer
//! stays spent. It reports nothing either. The change that retired it is
//! reported by whoever made it.

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_database::repositories::{ClaimOutcome, PendingAgentDraft, ROUTINE_CHANGE_OFFER_ACTION};
use pierre_database::RepositoryRegistry;
use uuid::Uuid;

/// The field of a parked change card that names its routine. Persisted: rows
/// carry it.
const ROUTINE_ID: &str = "routine_id";

/// The routine the parked change card `action` is about; `None` for a row of
/// another kind, or one that names no routine.
#[must_use]
pub fn routine_of(action: &PendingAgentDraft) -> Option<Uuid> {
    if action.tool_name != ROUTINE_CHANGE_OFFER_ACTION {
        return None;
    }
    let id = action.arguments.get(ROUTINE_ID)?.as_str()?;
    Uuid::parse_str(id).ok()
}

/// The ids of the change cards about `routine_id` that still wait for their
/// answer: parked for `user_id` in `tenant_id`, and not elapsed.
///
/// # Errors
///
/// A database error when their cards cannot be read.
pub async fn waiting(
    repos: &RepositoryRegistry,
    user_id: &str,
    tenant_id: &str,
    routine_id: Uuid,
) -> AppResult<Vec<String>> {
    let pending = repos
        .agent_drafts
        .pending_actions_of(user_id, tenant_id, ROUTINE_CHANGE_OFFER_ACTION)
        .await?;
    let now = Timestamp::now();
    Ok(pending
        .into_iter()
        .filter(|(action, expires_at)| {
            let about_it = routine_of(action).is_some_and(|about| about == routine_id);
            about_it && *expires_at > now
        })
        .map(|(action, _)| action.id)
        .collect())
}

/// Retire every change card that waits about `routine_id`.
///
/// Each is claimed, so a press on it answers that it was already answered.
/// Answers whether one waited. A card about another routine of the same
/// person is left waiting.
///
/// # Errors
///
/// A database error when their cards cannot be read or claimed.
pub async fn retire(
    repos: &RepositoryRegistry,
    user_id: &str,
    tenant_id: &str,
    routine_id: Uuid,
) -> AppResult<bool> {
    let mut waited = false;
    for card in waiting(repos, user_id, tenant_id, routine_id).await? {
        let claimed = repos
            .agent_drafts
            .claim_pending_action(&card, user_id, tenant_id, "denied")
            .await?;
        waited |= matches!(claimed, ClaimOutcome::Claimed(_));
    }
    Ok(waited)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn row(tool_name: &str, arguments: serde_json::Value) -> PendingAgentDraft {
        PendingAgentDraft {
            id: "0123456789abcdef0123456789abcdef".to_owned(),
            tenant_id: String::new(),
            user_id: String::new(),
            tool_name: tool_name.to_owned(),
            arguments,
            deny_reason: String::new(),
        }
    }

    #[test]
    fn a_change_card_names_its_routine_and_no_other_row_does() {
        let routine = Uuid::from_u128(7);
        let card = json!({ "routine_id": routine, "title": "Legs check" });
        assert_eq!(
            routine_of(&row(ROUTINE_CHANGE_OFFER_ACTION, card.clone())),
            Some(routine),
            "bug: a parked change card does not name the routine it was parked about"
        );
        assert_eq!(
            routine_of(&row("routine.draft", card)),
            None,
            "bug: a routine draft that changes a routine was read as a change card"
        );
        for unreadable in [
            json!({}),
            json!({ "routine_id": "legs" }),
            json!({ "routine_id": 7 }),
        ] {
            assert_eq!(
                routine_of(&row(ROUTINE_CHANGE_OFFER_ACTION, unreadable.clone())),
                None,
                "bug: a change card naming no routine was matched to one: {unreadable}"
            );
        }
    }
}
