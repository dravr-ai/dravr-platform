// ABOUTME: Repository trait, statements and shared body for the per-user choices about the workouts Dravr writes to a provider
// ABOUTME: One row per user, absent until a choice is made; emitted per backend by macro with that backend's uuid codec
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Workout preferences (carnet#2019).
//!
//! What an athlete chose about the workouts Dravr writes to their provider
//! calendar, stored server-side so every surface and every writer agrees:
//! today, whether Dravr credits itself in the name of a workout it writes. A
//! user with no row has made no choice, and reads as
//! [`WorkoutPreferences::default`] — the credit on.
//!
//! A write is a merge: a field the caller leaves `None` keeps what is stored,
//! so a client that predates a field cannot reset it by writing the others.

use std::fmt::Display;

use async_trait::async_trait;
use pierre_core::errors::{AppError, AppResult};
use uuid::Uuid;

/// The choices one athlete made about the workouts Dravr writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkoutPreferences {
    /// Dravr credits itself in the name of a workout it writes to the
    /// athlete's provider calendar. On until the athlete turns it off.
    pub credit_dravr: bool,
}

impl Default for WorkoutPreferences {
    /// An athlete who chose nothing: the credit is on.
    fn default() -> Self {
        Self { credit_dravr: true }
    }
}

/// A write of an athlete's workout preferences: `Some` stores that choice,
/// `None` keeps what is stored (or the default when nothing is).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkoutPreferencesUpdate {
    /// See [`WorkoutPreferences::credit_dravr`].
    pub credit_dravr: Option<bool>,
}

/// Read and write an athlete's workout preferences.
///
/// The table carries no `tenant_id`; every statement is scoped by `user_id`:
/// the choice belongs to the person, whichever tenant they are signed in to.
#[async_trait]
pub trait WorkoutPreferencesRepository: Send + Sync {
    /// The athlete's choices, or the defaults when they have made none.
    async fn get_workout_preferences(&self, user_id: Uuid) -> AppResult<WorkoutPreferences>;

    /// Merge the athlete's choices into what is stored: each `Some` field
    /// replaces its column, each `None` field keeps it.
    async fn set_workout_preferences(
        &self,
        user_id: Uuid,
        update: WorkoutPreferencesUpdate,
    ) -> AppResult<()>;
}

/// The athlete's row.
///
/// `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
/// Postgres, so one statement serves both backends. The id binds through the
/// backend's uuid codec (see [`super::uuid_columns`]); the flag binds as
/// `bool`, which each driver encodes for its own column type.
pub(crate) const GET_WORKOUT_PREFERENCES_SQL: &str = r"
            SELECT credit_dravr
            FROM user_workout_preferences
            WHERE user_id = $1
            ";

/// Insert the athlete's row, or merge into its choices.
///
/// `$2` is nullable: NULL inserts the column's default (the credit on) and, on
/// conflict, keeps the stored value, so a write naming no choice changes
/// nothing.
pub(crate) const UPSERT_WORKOUT_PREFERENCES_SQL: &str = r"
            INSERT INTO user_workout_preferences
                (user_id, credit_dravr, updated_at)
            VALUES ($1, COALESCE($2, TRUE), $3)
            ON CONFLICT (user_id) DO UPDATE SET
                credit_dravr =
                    COALESCE($2, user_workout_preferences.credit_dravr),
                updated_at = EXCLUDED.updated_at
            ";

/// The error for a read or write of this table that failed.
pub(crate) fn workout_preferences_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to {action} workout preferences: {e}"))
}

/// Emit the whole [`WorkoutPreferencesRepository`] implementation for one
/// backend type. `$ids` is the codec in [`super::uuid_columns`] for how that
/// backend's `user_id` column binds.
macro_rules! impl_workout_preferences_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl WorkoutPreferencesRepository for $ty {
            async fn get_workout_preferences(
                &self,
                user_id: Uuid,
            ) -> AppResult<WorkoutPreferences> {
                let row = sqlx::query(GET_WORKOUT_PREFERENCES_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| workout_preferences_error("read", e))?;
                let Some(row) = row else {
                    return Ok(WorkoutPreferences::default());
                };
                Ok(WorkoutPreferences {
                    credit_dravr: row
                        .try_get("credit_dravr")
                        .map_err(|e| workout_preferences_error("decode", e))?,
                })
            }

            async fn set_workout_preferences(
                &self,
                user_id: Uuid,
                update: WorkoutPreferencesUpdate,
            ) -> AppResult<()> {
                sqlx::query(UPSERT_WORKOUT_PREFERENCES_SQL)
                    .bind($ids::bind(user_id))
                    .bind(update.credit_dravr)
                    .bind(Timestamp::now())
                    .execute(self.pool())
                    .await
                    .map_err(|e| workout_preferences_error("store", e))?;
                Ok(())
            }
        }
    };
}
pub(crate) use impl_workout_preferences_repository;
