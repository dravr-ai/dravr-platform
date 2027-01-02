// ABOUTME: Accounts strangers' sign-up opened lately — one dated row each, which the hourly ceiling counts
// ABOUTME: One SQL body for both backends; a row names no account and is dropped once no window can count it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use uuid::Uuid;

/// The places self-serve sign-up took in the hourly ceiling.
///
/// A row is a place, not an account: it carries its own id and the instant it
/// was taken, and nothing that names a person. The ceiling is the platform's,
/// so no statement here carries a `tenant_id`.
#[async_trait]
pub trait SelfServeSignupRepository: Send + Sync {
    /// Take a place at `at` and return its id. Places taken before
    /// `expired_before` are dropped in passing.
    async fn take_place(&self, at: Timestamp, expired_before: Timestamp) -> AppResult<Uuid>;

    /// Give a place back: the sign-up that took it opened no account.
    async fn give_back_place(&self, place: Uuid) -> AppResult<()>;

    /// How many places were taken at or after `since`.
    async fn count_places_since(&self, since: Timestamp) -> AppResult<i64>;
}

pub(crate) const DROP_EXPIRED_PLACES_SQL: &str =
    "DELETE FROM self_serve_signups WHERE taken_at_ms < $1";

pub(crate) const TAKE_PLACE_SQL: &str =
    "INSERT INTO self_serve_signups (id, taken_at_ms) VALUES ($1, $2)";

pub(crate) const GIVE_BACK_PLACE_SQL: &str = "DELETE FROM self_serve_signups WHERE id = $1";

pub(crate) const COUNT_PLACES_SINCE_SQL: &str =
    "SELECT COUNT(*) AS count FROM self_serve_signups WHERE taken_at_ms >= $1";

/// Emit the whole [`SelfServeSignupRepository`] implementation for one
/// backend type. The body names its statements and types unqualified, so the
/// invoking shell must `use` every one of them.
macro_rules! impl_self_serve_signup_repository {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl SelfServeSignupRepository for $ty {
            async fn take_place(
                &self,
                at: Timestamp,
                expired_before: Timestamp,
            ) -> AppResult<Uuid> {
                sqlx::query(DROP_EXPIRED_PLACES_SQL)
                    .bind(expired_before.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to drop expired sign-up places: {e}"))
                    })?;
                let place = Uuid::new_v4();
                sqlx::query(TAKE_PLACE_SQL)
                    .bind(place.to_string())
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to take a sign-up place: {e}"))
                    })?;
                Ok(place)
            }

            async fn give_back_place(&self, place: Uuid) -> AppResult<()> {
                sqlx::query(GIVE_BACK_PLACE_SQL)
                    .bind(place.to_string())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to give back a sign-up place: {e}"))
                    })?;
                Ok(())
            }

            async fn count_places_since(&self, since: Timestamp) -> AppResult<i64> {
                let row = sqlx::query(COUNT_PLACES_SINCE_SQL)
                    .bind(since.epoch_millis())
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to count sign-up places: {e}"))
                    })?;
                row.try_get("count")
                    .map_err(|e| AppError::database(format!("self_serve_signups count: {e}")))
            }
        }
    };
}
pub(crate) use impl_self_serve_signup_repository;
