// ABOUTME: Repository trait, statements and shared body for per-user cohort membership (carnet#2026)
// ABOUTME: One row per (account, cohort) with an optional end instant; written once, emitted per backend by macro
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `user_cohorts` records which named group an admin put an account in, and
//! until when.
//!
//! The table carries no `tenant_id`: a cohort is a property of the person,
//! whichever tenant they are signed in to, so every per-person statement is
//! scoped by `user_id`, and the admin routes check the caller's standing
//! before reaching here. The by-cohort reads ([`UserCohortRepository::list_by_cohort`],
//! [`UserCohortRepository::list_ending_between`]) are platform-wide admin and
//! system-job reads.
//!
//! `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
//! Postgres, so one statement serves both backends. Instants bind as a
//! [`Timestamp`]: a `TIMESTAMPTZ` on Postgres and on `SQLite` the UTC RFC 3339
//! text that sorts in time order, so `<` and `>` compare instants on both.
//! Every write binds `granted_at` itself rather than leaning on a column
//! default, so no row holds a differently shaped text.

use std::fmt::Display;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{UserCohort, UserCohortGrant};
use sqlx::{ColumnIndex, Decode, Row, Type};
use uuid::Uuid;

/// CRUD and scans for `user_cohorts`.
///
/// A permission surface: membership lifts reply caps and decides the
/// founding offer at checkout. Per-person statements are scoped by `user_id`;
/// the by-cohort reads serve admins and system jobs.
#[async_trait]
pub trait UserCohortRepository: Send + Sync {
    /// The membership of `user_id` in `cohort` when it holds at `now` (no end,
    /// or an end still ahead), otherwise `None`.
    async fn get_active(
        &self,
        user_id: Uuid,
        cohort: UserCohort,
        now: Timestamp,
    ) -> AppResult<Option<UserCohortGrant>>;

    /// Every membership row of one account, ended ones included, by cohort.
    async fn list_for_user(&self, user_id: Uuid) -> AppResult<Vec<UserCohortGrant>>;

    /// Every member row of one cohort, ended ones included, earliest grant
    /// first.
    async fn list_by_cohort(&self, cohort: UserCohort) -> AppResult<Vec<UserCohortGrant>>;

    /// Insert the membership, or replace the end, granter and note of an
    /// existing one. `granted_at` is the first grant and survives the
    /// conflict path; the row's `granted_at` field is used only on insert.
    async fn upsert(&self, grant: &UserCohortGrant) -> AppResult<()>;

    /// Remove `user_id` from `cohort`. Returns `true` when a row was removed,
    /// `false` when the account was not in the cohort.
    async fn delete(&self, user_id: Uuid, cohort: UserCohort) -> AppResult<bool>;

    /// The rows of `cohort` whose end falls in `[from, to)`, soonest first.
    /// Rows with no end are never returned.
    async fn list_ending_between(
        &self,
        cohort: UserCohort,
        from: Timestamp,
        to: Timestamp,
    ) -> AppResult<Vec<UserCohortGrant>>;

    /// Put every account of `user_ids` in `cohort` with the same end, granter
    /// and note, leaving any existing membership untouched, in one
    /// transaction. Returns how many rows were inserted, so a re-run reports
    /// zero.
    async fn backfill(
        &self,
        cohort: UserCohort,
        until_at: Option<Timestamp>,
        granted_by: Option<Uuid>,
        note: Option<&str>,
        user_ids: &[Uuid],
    ) -> AppResult<u64>;
}

/// The membership of `$1` in `$2` while it holds at `$3`.
pub(crate) const GET_ACTIVE_COHORT_SQL: &str = r"
            SELECT user_id, cohort, granted_at, until_at, granted_by, note
            FROM user_cohorts
            WHERE user_id = $1 AND cohort = $2 AND (until_at IS NULL OR until_at > $3)
            ";

/// Every membership row of person `$1`.
pub(crate) const LIST_COHORTS_FOR_USER_SQL: &str = r"
            SELECT user_id, cohort, granted_at, until_at, granted_by, note
            FROM user_cohorts
            WHERE user_id = $1
            ORDER BY cohort
            ";

/// Every member row of cohort `$1`.
pub(crate) const LIST_COHORT_MEMBERS_SQL: &str = r"
            SELECT user_id, cohort, granted_at, until_at, granted_by, note
            FROM user_cohorts
            WHERE cohort = $1
            ORDER BY granted_at, user_id
            ";

/// Insert, or on conflict replace everything but `granted_at`: `$1` user,
/// `$2` cohort, `$3` `granted_at`, `$4` `until_at`, `$5` `granted_by`, `$6`
/// note.
pub(crate) const UPSERT_COHORT_SQL: &str = r"
            INSERT INTO user_cohorts
                (user_id, cohort, granted_at, until_at, granted_by, note)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (user_id, cohort) DO UPDATE SET
                until_at = EXCLUDED.until_at,
                granted_by = EXCLUDED.granted_by,
                note = EXCLUDED.note
            ";

/// Remove person `$1` from cohort `$2`.
pub(crate) const DELETE_COHORT_SQL: &str =
    "DELETE FROM user_cohorts WHERE user_id = $1 AND cohort = $2";

/// The rows of cohort `$1` ending at or after `$2` and before `$3`.
pub(crate) const LIST_COHORT_ENDING_BETWEEN_SQL: &str = r"
            SELECT user_id, cohort, granted_at, until_at, granted_by, note
            FROM user_cohorts
            WHERE cohort = $1 AND until_at IS NOT NULL AND until_at >= $2 AND until_at < $3
            ORDER BY until_at, user_id
            ";

/// Insert one membership unless the account is already in the cohort; binds
/// as [`UPSERT_COHORT_SQL`].
pub(crate) const BACKFILL_COHORT_SQL: &str = r"
            INSERT INTO user_cohorts
                (user_id, cohort, granted_at, until_at, granted_by, note)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (user_id, cohort) DO NOTHING
            ";

/// The error for a read or write of this table that failed.
pub(crate) fn cohort_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to {action} user cohort: {e}"))
}

/// The membership a row of this table holds, with its `user_id` and
/// `granted_by` already read through the backend's uuid codec.
///
/// # Errors
/// A database error for a column that cannot be decoded, or a stored cohort
/// no [`UserCohort`] names.
pub(crate) fn cohort_grant_from_row<R>(
    row: &R,
    user_id: Uuid,
    granted_by: Option<Uuid>,
) -> AppResult<UserCohortGrant>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> String: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Option<String>: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Timestamp: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Option<Timestamp>: Decode<'r, R::Database> + Type<R::Database>,
{
    let decode = |e| cohort_error("decode", e);
    let cohort: String = row.try_get("cohort").map_err(decode)?;
    Ok(UserCohortGrant {
        user_id,
        cohort: UserCohort::from_stored(&cohort)?,
        granted_at: row.try_get("granted_at").map_err(decode)?,
        until_at: row.try_get("until_at").map_err(decode)?,
        granted_by,
        note: row.try_get("note").map_err(decode)?,
    })
}

/// Emit the whole [`UserCohortRepository`] implementation for one backend
/// type. The body is written once here; each backend's shell invokes it with
/// its own type and its uuid codec, and sqlx resolves the driver from
/// `self.pool()` per expansion.
///
/// `$ids` is the codec in [`super::uuid_columns`] for how that backend's
/// `user_id` and `granted_by` columns bind and read.
macro_rules! impl_user_cohort_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl UserCohortRepository for $ty {
            async fn get_active(
                &self,
                user_id: Uuid,
                cohort: UserCohort,
                now: Timestamp,
            ) -> AppResult<Option<UserCohortGrant>> {
                let row = sqlx::query(GET_ACTIVE_COHORT_SQL)
                    .bind($ids::bind(user_id))
                    .bind(cohort.stored())
                    .bind(now)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| cohort_error("read", e))?;
                row.map(|row| {
                    cohort_grant_from_row(
                        &row,
                        $ids::read(&row, "user_id")?,
                        $ids::read_opt(&row, "granted_by")?,
                    )
                })
                .transpose()
            }

            async fn list_for_user(&self, user_id: Uuid) -> AppResult<Vec<UserCohortGrant>> {
                let rows = sqlx::query(LIST_COHORTS_FOR_USER_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| cohort_error("list", e))?;
                rows.iter()
                    .map(|row| {
                        cohort_grant_from_row(
                            row,
                            $ids::read(row, "user_id")?,
                            $ids::read_opt(row, "granted_by")?,
                        )
                    })
                    .collect()
            }

            async fn list_by_cohort(&self, cohort: UserCohort) -> AppResult<Vec<UserCohortGrant>> {
                let rows = sqlx::query(LIST_COHORT_MEMBERS_SQL)
                    .bind(cohort.stored())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| cohort_error("list members of", e))?;
                rows.iter()
                    .map(|row| {
                        cohort_grant_from_row(
                            row,
                            $ids::read(row, "user_id")?,
                            $ids::read_opt(row, "granted_by")?,
                        )
                    })
                    .collect()
            }

            async fn upsert(&self, grant: &UserCohortGrant) -> AppResult<()> {
                sqlx::query(UPSERT_COHORT_SQL)
                    .bind($ids::bind(grant.user_id))
                    .bind(grant.cohort.stored())
                    .bind(grant.granted_at)
                    .bind(grant.until_at)
                    .bind($ids::bind_opt(grant.granted_by))
                    .bind(grant.note.as_deref())
                    .execute(self.pool())
                    .await
                    .map_err(|e| cohort_error("upsert", e))?;
                Ok(())
            }

            async fn delete(&self, user_id: Uuid, cohort: UserCohort) -> AppResult<bool> {
                let result = sqlx::query(DELETE_COHORT_SQL)
                    .bind($ids::bind(user_id))
                    .bind(cohort.stored())
                    .execute(self.pool())
                    .await
                    .map_err(|e| cohort_error("delete", e))?;
                Ok(result.rows_affected() > 0)
            }

            async fn list_ending_between(
                &self,
                cohort: UserCohort,
                from: Timestamp,
                to: Timestamp,
            ) -> AppResult<Vec<UserCohortGrant>> {
                let rows = sqlx::query(LIST_COHORT_ENDING_BETWEEN_SQL)
                    .bind(cohort.stored())
                    .bind(from)
                    .bind(to)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| cohort_error("list the ending rows of", e))?;
                rows.iter()
                    .map(|row| {
                        cohort_grant_from_row(
                            row,
                            $ids::read(row, "user_id")?,
                            $ids::read_opt(row, "granted_by")?,
                        )
                    })
                    .collect()
            }

            async fn backfill(
                &self,
                cohort: UserCohort,
                until_at: Option<Timestamp>,
                granted_by: Option<Uuid>,
                note: Option<&str>,
                user_ids: &[Uuid],
            ) -> AppResult<u64> {
                let granted_at = Timestamp::now();
                let mut tx = self
                    .pool()
                    .begin()
                    .await
                    .map_err(|e| cohort_error("begin the backfill of", e))?;
                let mut inserted = 0_u64;
                for user_id in user_ids {
                    let result = sqlx::query(BACKFILL_COHORT_SQL)
                        .bind($ids::bind(*user_id))
                        .bind(cohort.stored())
                        .bind(granted_at)
                        .bind(until_at)
                        .bind($ids::bind_opt(granted_by))
                        .bind(note)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| cohort_error("backfill", e))?;
                    inserted += result.rows_affected();
                }
                tx.commit()
                    .await
                    .map_err(|e| cohort_error("commit the backfill of", e))?;
                Ok(inserted)
            }
        }
    };
}
pub(crate) use impl_user_cohort_repository;
