// ABOUTME: Repository trait, statements and shared body for which of the athlete's workouts the agent reacts to
// ABOUTME: One row per user, absent until a choice is made (key sessions); emitted per backend by macro with that backend's uuid codec
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Reaction preferences (carnet#2022).
//!
//! Which of the athlete's workouts the agent reacts to when one syncs —
//! every activity, key sessions only, or none — stored server-side so every
//! surface and the routine engine agree. A user with no row has made no
//! choice and reads [`ReactionChoice::default`]: key sessions only.

use std::fmt::Display;

use async_trait::async_trait;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::ReactionChoice;
use uuid::Uuid;

/// Read and write which of the athlete's workouts the agent reacts to.
///
/// The table carries no `tenant_id`; every statement is scoped by `user_id`:
/// the choice belongs to the person, whichever tenant they are signed in to.
#[async_trait]
pub trait ReactionPreferencesRepository: Send + Sync {
    /// The athlete's choice, or key sessions only when they made none.
    async fn get_reactions(&self, user_id: Uuid) -> AppResult<ReactionChoice>;

    /// Store the athlete's choice.
    async fn set_reactions(&self, user_id: Uuid, reactions: ReactionChoice) -> AppResult<()>;
}

/// The athlete's choice.
///
/// `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
/// Postgres, so one statement serves both backends. The id binds through the
/// backend's uuid codec (see [`super::uuid_columns`]).
pub(crate) const GET_REACTIONS_SQL: &str = r"
            SELECT reactions
            FROM user_reaction_preferences
            WHERE user_id = $1
            ";

/// Insert the athlete's row with their choice, or replace the choice.
pub(crate) const UPSERT_REACTIONS_SQL: &str = r"
            INSERT INTO user_reaction_preferences (user_id, reactions, updated_at)
            VALUES ($1, $2, $3)
            ON CONFLICT (user_id) DO UPDATE SET
                reactions = EXCLUDED.reactions,
                updated_at = EXCLUDED.updated_at
            ";

/// The error for a read or write of this table that failed.
pub(crate) fn reaction_preferences_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to {action} reaction preferences: {e}"))
}

/// Decode a stored choice. A value this build does not know — one a newer
/// build wrote — reads as the default, key sessions only.
pub(crate) fn decode_reactions(stored: &str) -> ReactionChoice {
    ReactionChoice::parse(stored).unwrap_or_default()
}

/// Emit the whole [`ReactionPreferencesRepository`] implementation for one
/// backend type. `$ids` is the codec in [`super::uuid_columns`] for how that
/// backend's `user_id` column binds.
macro_rules! impl_reaction_preferences_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl ReactionPreferencesRepository for $ty {
            async fn get_reactions(&self, user_id: Uuid) -> AppResult<ReactionChoice> {
                let row = sqlx::query(GET_REACTIONS_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| reaction_preferences_error("read", e))?;
                let Some(row) = row else {
                    return Ok(ReactionChoice::default());
                };
                let stored: String = row
                    .try_get("reactions")
                    .map_err(|e| reaction_preferences_error("decode", e))?;
                Ok(decode_reactions(&stored))
            }

            async fn set_reactions(
                &self,
                user_id: Uuid,
                reactions: ReactionChoice,
            ) -> AppResult<()> {
                sqlx::query(UPSERT_REACTIONS_SQL)
                    .bind($ids::bind(user_id))
                    .bind(reactions.as_str())
                    .bind(Timestamp::now())
                    .execute(self.pool())
                    .await
                    .map_err(|e| reaction_preferences_error("store", e))?;
                Ok(())
            }
        }
    };
}
pub(crate) use impl_reaction_preferences_repository;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_choice_decodes() {
        for choice in ReactionChoice::ALL {
            assert_eq!(
                decode_reactions(choice.as_str()),
                choice,
                "bug: a stored {} did not decode as itself",
                choice.as_str()
            );
        }
    }

    #[test]
    fn an_unknown_value_reads_key_sessions() {
        for stored in ["races_only", ""] {
            assert_eq!(
                decode_reactions(stored),
                ReactionChoice::Key,
                "bug: an unknown stored value {stored:?} did not read as key sessions"
            );
        }
    }
}
