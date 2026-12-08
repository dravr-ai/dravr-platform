// ABOUTME: Ending a guided walk: retire its marker by compare-and-set and close its profile window
// ABOUTME: The one path for every end, a walk out of questions and a walk the athlete stopped to save a plan

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Ending a guided walk.
//!
//! A walk ends in two places: the chat pipeline, when it has nothing left to
//! ask and the platform writes its wrap-up, and `save_training_plan`, when the
//! athlete agreed to stop it for the plan the call saves (carnet#2041). Both
//! end it here, the same way.
//!
//! The marker is retired, never cleared: [`OnboardingState::completed`] keeps
//! what the walk parked for its end (carnet#1938), and the next turn's release
//! directive reads that marker to revoke the interview's no-writing rule
//! before the model acts on the transcript the rule shaped. The marker also
//! records how the walk ended ([`WalkEnd`]), because the release differs: a
//! walk out of questions had its wrap-up written in place of the agent's
//! reply, and a walk the athlete stopped had none and its plan is saved.

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{GuidedFlow, GuidedWindow, OnboardingState, TenantId, WalkEnd};
use pierre_database::RepositoryRegistry;
use tracing::{info, warn};
use uuid::Uuid;

/// A walk to end, and the row it lives on.
#[derive(Debug)]
pub struct WalkEnding<'row> {
    /// The conversation holding the walk.
    pub conversation_id: &'row str,
    /// The tenant that owns the conversation row: a room's row lives under the
    /// channel tenant, not the athlete's own.
    pub conversation_tenant: TenantId,
    /// The column as the caller read it. The retire is a compare-and-set
    /// against it, so a flow started since (a `/calibrate` typed while a turn
    /// ran) is never overwritten.
    pub read: Option<&'row str>,
    /// The walk's state, as the caller holds it.
    pub state: OnboardingState,
    /// The member the walk interviewed, whose profile window it closes.
    pub subject: Uuid,
    /// How the walk ends, recorded on the retired marker for the next turn's
    /// release.
    pub end: WalkEnd,
}

/// End a guided walk: retire its marker as completed, recording how it ended,
/// then close its window in the subject's profile.
///
/// Returns `true` when the walk ended, and `false` when the column no longer
/// holds what the caller read: a newer state owns the conversation, and
/// nothing is written, the window included.
///
/// # Errors
///
/// A state that does not serialize, in which case nothing is written: a bare
/// `NULL` would drop what the walk parked and the next turn's release. A
/// repository failure on the compare-and-set.
pub async fn end_walk(repos: &RepositoryRegistry, ending: WalkEnding<'_>) -> AppResult<bool> {
    let WalkEnding {
        conversation_id,
        conversation_tenant,
        read,
        state,
        subject,
        end,
    } = ending;
    let flow = state.flow;
    let at = Timestamp::now().to_rfc3339();
    let retired = state
        .completed(at.clone())
        .with_end(end)
        .to_column()
        .map_err(|e| {
            AppError::internal(format!("the completed walk state does not serialize: {e}"))
        })?;
    let ended = repos
        .chat
        .compare_and_set_conversation_onboarding_state(
            conversation_id,
            read,
            Some(&retired),
            conversation_tenant,
        )
        .await?;
    if !ended {
        info!(
            conversation_id,
            "a newer guided flow owns this conversation; the walk it replaced is not retired"
        );
        return Ok(false);
    }
    // Closing the window lets the next re-run of THIS flow supersede exactly
    // this run's answers, and a re-run of the other fixed-list flow leave them
    // alone.
    if flow.profile_key().is_some() {
        close_walk_window(repos, flow, subject, &at).await;
    }
    Ok(true)
}

/// Stamp the walk's completion into the subject's profile window.
///
/// Read-merge-write, because `upsert_profile` replaces the whole document; a
/// failed read is logged and leaves the profile untouched rather than writing
/// a bare window over the athlete's nutrition and equipment blocks. A failed
/// write leaves the window open, so the next re-run of this flow supersedes
/// up to itself.
async fn close_walk_window(
    repos: &RepositoryRegistry,
    flow: GuidedFlow,
    subject: Uuid,
    completed_at: &str,
) {
    let profile = match repos.profiles.get_profile(subject).await {
        Ok(profile) => profile,
        Err(e) => {
            warn!(error = %e, "could not read the profile to close the walk window");
            return;
        }
    };
    let merged = GuidedWindow::record_completion(profile, flow, completed_at);
    if let Err(e) = repos.profiles.upsert_profile(subject, merged).await {
        warn!(error = %e, "failed to close the walk window");
    }
}
