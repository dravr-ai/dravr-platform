// ABOUTME: The durable half of a turn's write mark: the recorded in-app turn's row learns a write was sent
// ABOUTME: Set by the dispatch gate before the tool runs, so a re-run on any instance closes the turn instead of repeating it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A turn's write, kept where a re-run can read it (carnet#1352).
//!
//! [`super::GuardianTurns::record_write_attempt`] remembers in this process
//! that a turn sent a call that may change the athlete's data. A recorded
//! in-app turn can be run again elsewhere — handed to a Cloud Tasks delivery
//! after its athlete hung up, picked up by its watch or the sweep once its
//! instance stalled or died — and that run cannot see this process's memory.
//! So the dispatch gate also marks the turn's durable row, before the tool
//! runs, and every later run reads the mark off the row and closes the turn
//! with the interrupted notice instead of making the same call twice.

use dravr_tronc::dates::Timestamp;
use pierre_core::models::TenantId;
use pierre_database::RepositoryRegistry;
use tracing::warn;
use uuid::Uuid;

/// Mark the recorded in-app row of the turn `turn_token`, if it has one, as
/// having sent a write.
///
/// A turn that is not recorded has no row and the statement matches nothing.
/// A mark that cannot be written is logged and the call goes on: this process
/// still remembers the write for the cuts it sees itself, and refusing the
/// athlete's write over a bookkeeping failure would cost more than the rare
/// re-run it guards against.
pub(crate) async fn mark_recorded_turn_wrote(
    repos: &RepositoryRegistry,
    tenant: Uuid,
    turn_token: &str,
) {
    if let Err(e) = repos
        .resumable_turns
        .mark_resumable_turn_wrote(
            TenantId::from_uuid(tenant),
            turn_token,
            Timestamp::now().epoch_millis(),
        )
        .await
    {
        warn!(error = %e, turn_id = turn_token, "the recorded turn's write could not be marked on its row; a re-run elsewhere may repeat it");
    }
}
