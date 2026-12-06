// ABOUTME: GET and PUT /api/me/workout-preferences — the per-user choices about the workouts Dravr writes to a provider calendar
// ABOUTME: Today whether Dravr credits itself in their names (carnet#2019), on until turned off; a PUT merges

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's workout preferences.
//!
//! - `GET /api/me/workout-preferences` — what the athlete chose, every field
//!   present; an athlete who chose nothing reads the defaults (the credit on).
//! - `PUT /api/me/workout-preferences` — merge the athlete's choices into what
//!   is stored, answering with every field as it now stands. A field the body
//!   leaves out keeps its stored value.
//!
//! Stored server-side, keyed by the user alone. The routes answer whatever
//! the `dravr_workout_credit` flag says: the flag gates the Settings switch
//! and the credit itself (`pierre_services::workout_credit`), never the
//! athlete's access to their own choice.

use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use pierre_core::errors::AppResult;
use pierre_database::repositories::{WorkoutPreferences, WorkoutPreferencesUpdate};
use pierre_middleware::extractors::AuthenticatedUser;
use serde::{Deserialize, Serialize};

use crate::mcp::resources::ServerContext;

/// Body of `GET /api/me/workout-preferences`, and the answer to a `PUT`:
/// every choice, present.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkoutPreferencesBody {
    /// Dravr credits itself (" · Dravr") in the name of a workout it writes
    /// to the athlete's provider calendar. On until the athlete turns it off.
    pub credit_dravr: bool,
}

impl From<WorkoutPreferences> for WorkoutPreferencesBody {
    fn from(prefs: WorkoutPreferences) -> Self {
        Self {
            credit_dravr: prefs.credit_dravr,
        }
    }
}

/// Body of `PUT /api/me/workout-preferences`: each field is optional, and one
/// left out keeps what is stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkoutPreferencesPatch {
    /// See [`WorkoutPreferencesBody::credit_dravr`].
    #[serde(default)]
    pub credit_dravr: Option<bool>,
}

impl From<WorkoutPreferencesPatch> for WorkoutPreferencesUpdate {
    fn from(patch: WorkoutPreferencesPatch) -> Self {
        Self {
            credit_dravr: patch.credit_dravr,
        }
    }
}

/// `GET /api/me/workout-preferences`.
pub(super) async fn get_workout_preferences(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<WorkoutPreferencesBody>> {
    let prefs = resources
        .common
        .repos
        .workout_preferences
        .get_workout_preferences(auth.user_id)
        .await?;
    Ok(Json(prefs.into()))
}

/// `PUT /api/me/workout-preferences`.
pub(super) async fn put_workout_preferences(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(body): Json<WorkoutPreferencesPatch>,
) -> AppResult<Json<WorkoutPreferencesBody>> {
    let repos = &resources.common.repos;
    repos
        .workout_preferences
        .set_workout_preferences(auth.user_id, body.into())
        .await?;
    let stored = repos
        .workout_preferences
        .get_workout_preferences(auth.user_id)
        .await?;
    Ok(Json(stored.into()))
}
