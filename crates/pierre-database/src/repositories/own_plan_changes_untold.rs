// ABOUTME: Repository trait for the plan dates an athlete changed that their coach is not told of yet, and the body both backends emit
// ABOUTME: A date keeps the fingerprint it had before its first change; settling takes an athlete's dates away in one statement

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's own plan changes their coach is not told of yet (carnet#2216).
//!
//! An athlete often changes several days in a row, or undoes one at once, so
//! their coach is told when they have stopped. Until then each date changed
//! holds one row: what it was before the first change, and when it last
//! changed. [`OwnPlanChangeRepository::take_settled`] deletes and returns an
//! athlete's rows in one statement, so of two deliveries reaching the same
//! changes only one gets them, and tells.

use std::fmt::Display;

use async_trait::async_trait;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use uuid::Uuid;

/// One date of their own plan an athlete changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedPlanDate {
    /// The date.
    pub date: CivilDate,
    /// The fingerprint of its sessions before the first change.
    pub was: String,
}

/// The plan dates an athlete changed that their coach is not told of yet.
#[async_trait]
pub trait OwnPlanChangeRepository: Send + Sync {
    /// Record that `user_id` changed `dates` at `at`, each with the
    /// fingerprint it had before this change. A date already held keeps the
    /// fingerprint of its first change and takes the later stamp.
    async fn record_changed(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        dates: &[ChangedPlanDate],
        at: Timestamp,
    ) -> AppResult<()>;

    /// Take every date held for `user_id`, in date order, when none of them
    /// changed after `quiet_since`; nothing otherwise. Dates taken are gone.
    async fn take_settled(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        quiet_since: Timestamp,
    ) -> AppResult<Vec<ChangedPlanDate>>;

    /// The athletes, each under their tenant, holding dates of which none
    /// changed after `quiet_since`: a system sweep over every tenant.
    async fn list_settled(&self, quiet_since: Timestamp) -> AppResult<Vec<(TenantId, Uuid)>>;
}

/// `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
/// Postgres, so one statement serves both backends. The fingerprint is left
/// as the first change recorded it, and the stamp never goes back.
pub(crate) const RECORD_CHANGED_SQL: &str = r"
            INSERT INTO own_plan_changes_untold
                (tenant_id, user_id, plan_date, was, changed_at_ms)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (tenant_id, user_id, plan_date) DO UPDATE
            SET changed_at_ms = CASE
                WHEN excluded.changed_at_ms > own_plan_changes_untold.changed_at_ms
                THEN excluded.changed_at_ms
                ELSE own_plan_changes_untold.changed_at_ms END
            ";

/// The stamp is checked on the row taken as well as over the athlete's rows:
/// on Postgres a delete that waited for a concurrent
/// [`RECORD_CHANGED_SQL`] checks the updated row again but not the subquery,
/// and would otherwise take a date that had just changed.
pub(crate) const TAKE_SETTLED_SQL: &str = r"
            DELETE FROM own_plan_changes_untold
            WHERE tenant_id = $1 AND user_id = $2
              AND changed_at_ms <= $3
              AND NOT EXISTS (
                SELECT 1 FROM own_plan_changes_untold later
                WHERE later.tenant_id = $1 AND later.user_id = $2
                  AND later.changed_at_ms > $3)
            RETURNING plan_date, was
            ";

pub(crate) const LIST_SETTLED_SQL: &str = r"
            SELECT tenant_id, user_id
            FROM own_plan_changes_untold
            GROUP BY tenant_id, user_id
            HAVING MAX(changed_at_ms) <= $1
            ";

/// The error for a read or write of this table that failed.
pub(crate) fn own_plan_change_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!(
        "Failed to {action} an athlete's own plan changes: {e}"
    ))
}

/// Emit the whole [`OwnPlanChangeRepository`] implementation for one backend
/// type: the ids bind as [`TenantId`] and `UserId`, which encode as
/// hyphenated text on `SQLite` and as a native `uuid` on Postgres.
macro_rules! impl_own_plan_change_repository {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl OwnPlanChangeRepository for $ty {
            async fn record_changed(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                dates: &[ChangedPlanDate],
                at: Timestamp,
            ) -> AppResult<()> {
                let failed = |e| own_plan_change_error("record", e);
                let mut tx = self.pool().begin().await.map_err(failed)?;
                for changed in dates {
                    sqlx::query(RECORD_CHANGED_SQL)
                        .bind(tenant_id)
                        .bind(UserId::from_uuid(user_id))
                        .bind(changed.date.to_string())
                        .bind(changed.was.as_str())
                        .bind(at.epoch_millis())
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?;
                }
                tx.commit().await.map_err(failed)
            }

            async fn take_settled(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                quiet_since: Timestamp,
            ) -> AppResult<Vec<ChangedPlanDate>> {
                let rows: Vec<(String, String)> = sqlx::query_as(TAKE_SETTLED_SQL)
                    .bind(tenant_id)
                    .bind(UserId::from_uuid(user_id))
                    .bind(quiet_since.epoch_millis())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| own_plan_change_error("take", e))?;
                let mut taken = rows
                    .into_iter()
                    .map(|(date, was)| {
                        let date = CivilDate::parse_from_str(&date, "%Y-%m-%d")
                            .map_err(|e| own_plan_change_error("decode", e))?;
                        Ok(ChangedPlanDate { date, was })
                    })
                    .collect::<AppResult<Vec<_>>>()?;
                taken.sort_unstable_by_key(|changed| changed.date);
                Ok(taken)
            }

            async fn list_settled(
                &self,
                quiet_since: Timestamp,
            ) -> AppResult<Vec<(TenantId, Uuid)>> {
                let rows: Vec<(TenantId, UserId)> = sqlx::query_as(LIST_SETTLED_SQL)
                    .bind(quiet_since.epoch_millis())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| own_plan_change_error("list", e))?;
                Ok(rows
                    .into_iter()
                    .map(|(tenant, user)| (tenant, user.as_uuid()))
                    .collect())
            }
        }
    };
}
pub(crate) use impl_own_plan_change_repository;
