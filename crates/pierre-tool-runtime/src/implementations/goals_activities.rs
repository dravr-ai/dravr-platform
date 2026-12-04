// ABOUTME: Reads the activities the goal tools measure, merged into workouts, from the provider or its stored copy
// ABOUTME: A read the athlete's session-read cap refused is answered by the stored copy with its read_limit caveat
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The activity reads behind `suggest_goals`, `track_progress` and
//! `analyze_goal_feasibility`.
//!
//! Each read goes through [`activities_or_stored`], so a read the athlete's
//! session-read cap refused is answered by their Strava grant or the stored
//! copy (carnet#1661), and the caveat a stored copy carries reaches the tool's
//! answer with the activities.

use dravr_cageux::physiological_constants::goal_feasibility::{
    GOAL_SUGGESTION_ACTIVITY_LIMIT, PROGRESS_TRACKING_ACTIVITY_LIMIT,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::Activity;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use tracing::debug;
use uuid::Uuid;

use crate::context::ToolExecutionContext;
use crate::implementations::stored_copy::{activities_or_stored, Reader, Served};
use crate::protocol::auth::AuthService;
use crate::protocol::{auth_required_provider, UniversalResponse};

/// The workouts among a provider's `activities`: each workout's recordings
/// (an auto-split, a watch and a bike computer) merged into one session
/// ([`merge_duplicates`]), so a goal's progress counts and sums workouts.
fn sessions(activities: Vec<Activity>) -> Vec<Activity> {
    merge_duplicates(activities, &DedupConfig::from_env()).0
}

/// Fetch activities for goal suggestions, with the caveat of a stored copy
/// standing in for them; empty when the read fails.
///
/// # Errors
///
/// The typed reconnect error of a dead connection nothing stored answers for:
/// suggestions made from no activities would answer around it.
pub(super) async fn fetch_suggestion_activities(
    context: &ToolExecutionContext,
    provider_name: &str,
    user_uuid: Uuid,
) -> AppResult<Served<Vec<Activity>>> {
    empty_unless_dead(
        read_sessions(
            context,
            provider_name,
            user_uuid,
            GOAL_SUGGESTION_ACTIVITY_LIMIT,
        )
        .await,
    )
}

/// Fetch activities for goal feasibility analysis, with the caveat of a
/// stored copy standing in for them; empty when the read fails.
///
/// # Errors
///
/// As [`fetch_suggestion_activities`].
pub(super) async fn fetch_feasibility_activities(
    context: &ToolExecutionContext,
    provider_name: &str,
    user_uuid: Uuid,
) -> AppResult<Served<Vec<Activity>>> {
    empty_unless_dead(
        read_sessions(
            context,
            provider_name,
            user_uuid,
            PROGRESS_TRACKING_ACTIVITY_LIMIT,
        )
        .await,
    )
}

/// Fetch activities for progress tracking, with the caveat of a stored copy
/// standing in for them; empty when the read fails.
///
/// # Errors
///
/// The typed reconnect error of a dead connection nothing stored answers for,
/// and an external-service error when the provider could not be
/// authenticated for another reason.
pub(super) async fn fetch_progress_activities(
    context: &ToolExecutionContext,
    provider_name: &str,
    user_uuid: Uuid,
) -> AppResult<Served<Vec<Activity>>> {
    match read_sessions(
        context,
        provider_name,
        user_uuid,
        PROGRESS_TRACKING_ACTIVITY_LIMIT,
    )
    .await
    {
        Err(Unread::Unauthenticated(response)) => {
            debug!("Authentication failed for progress tracking");
            Err(AppError::external_service(
                "fitness_provider",
                response
                    .error
                    .unwrap_or_else(|| "Authentication failed".to_owned()),
            ))
        }
        read => empty_unless_dead(read),
    }
}

/// Why a goal's activities were not read.
enum Unread {
    /// The connection is dead: the athlete has to reconnect it.
    Dead(AppError),
    /// The provider could not be authenticated, its connection standing.
    Unauthenticated(Box<UniversalResponse>),
    /// The provider was asked and the read failed.
    Failed,
}

/// The athlete's `limit` most recent workouts on `provider_name`, or the
/// stored copy of them.
async fn read_sessions(
    context: &ToolExecutionContext,
    provider_name: &str,
    user_uuid: Uuid,
    limit: usize,
) -> Result<Served<Vec<Activity>>, Unread> {
    let tenant_id = context.tenant_id.map(|id| id.to_string());
    let provider = AuthService::new(context.resources.clone())
        .create_authenticated_provider(provider_name, user_uuid, tenant_id.as_deref())
        .await
        .map_err(|response| {
            auth_required_provider(&response).map_or(Unread::Unauthenticated(response), |dead| {
                Unread::Dead(AppError::provider_auth_required(dead))
            })
        })?;
    let store = Reader::new(&context.resources, user_uuid, tenant_id.as_deref());
    match activities_or_stored(store, provider.as_ref(), limit).await {
        Ok(served) => Ok(served.map(sessions)),
        Err(e) if e.provider_auth_required_provider().is_some() => Err(Unread::Dead(e)),
        Err(e) => {
            debug!(error = %e, "activity read for a goal failed");
            Err(Unread::Failed)
        }
    }
}

/// What was read, nothing when the read failed, and the typed error when the
/// connection is dead.
fn empty_unless_dead(
    read: Result<Served<Vec<Activity>>, Unread>,
) -> AppResult<Served<Vec<Activity>>> {
    match read {
        Ok(served) => Ok(served),
        Err(Unread::Dead(e)) => Err(e),
        Err(Unread::Unauthenticated(_) | Unread::Failed) => Ok(Served::live(Vec::new())),
    }
}
