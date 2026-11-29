// ABOUTME: Repository trait for the notices an athlete is owed exactly once, and the shared body both backends emit
// ABOUTME: A claim is an insert that only one caller wins; a question notice's answer is written at most once

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Athlete notice claims (carnet#1858).
//!
//! The notices that must not nag — a proposal's approval, the silence of a
//! coach at 15 h, a watch push that failed, the question asked when nothing
//! synced — each claim a row here before they are sent, keyed by kind and
//! subject. Only the claim's winner sends, so a restart, a second instance or
//! two paths reaching the same event send it once. A question notice's row
//! also holds the athlete's answer, written at most once.
//!
//! Every statement is keyed by the athlete's tenant and by the athlete.

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use sqlx::Row;
use uuid::Uuid;

/// One claimed notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeClaim {
    /// When it was claimed.
    pub claimed_at: Timestamp,
    /// The athlete's answer, when it is a question and they answered.
    pub answer: Option<String>,
    /// When they answered.
    pub answered_at: Option<Timestamp>,
}

/// The notices an athlete is owed exactly once.
#[async_trait]
pub trait AthleteNoticeClaimRepository: Send + Sync {
    /// Claim the notice (`kind`, `subject`) for `user_id` at `at`. `true`
    /// for the one caller whose claim stands, `false` when it was already
    /// claimed.
    async fn claim(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        kind: &str,
        subject: &str,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Release the claim so the next occurrence is told again.
    async fn release(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        kind: &str,
        subject: &str,
    ) -> AppResult<()>;

    /// Record the athlete's `answer` to the notice, once. `true` when this
    /// call recorded it, `false` when the notice was never claimed or was
    /// already answered.
    async fn answer(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        kind: &str,
        subject: &str,
        answer: &str,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// The claim of (`kind`, `subject`), or `None` when it was never made.
    async fn get(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        kind: &str,
        subject: &str,
    ) -> AppResult<Option<NoticeClaim>>;
}

/// A losing claim inserts nothing: the conflict is the answer.
pub(crate) const CLAIM_SQL: &str = r"
            INSERT INTO athlete_notice_claims
                (tenant_id, user_id, kind, subject, claimed_at_ms)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (tenant_id, user_id, kind, subject) DO NOTHING
            ";

pub(crate) const RELEASE_SQL: &str = r"
            DELETE FROM athlete_notice_claims
            WHERE tenant_id = $1 AND user_id = $2 AND kind = $3 AND subject = $4
            ";

/// Only a claimed, unanswered notice takes an answer.
pub(crate) const ANSWER_SQL: &str = r"
            UPDATE athlete_notice_claims
            SET answer = $5, answered_at_ms = $6
            WHERE tenant_id = $1 AND user_id = $2 AND kind = $3 AND subject = $4
              AND answer IS NULL
            ";

pub(crate) const GET_SQL: &str = r"
            SELECT claimed_at_ms, answer, answered_at_ms
            FROM athlete_notice_claims
            WHERE tenant_id = $1 AND user_id = $2 AND kind = $3 AND subject = $4
            ";

/// A stored epoch-millisecond stamp as the instant it records.
///
/// # Errors
/// Returns a database error for a stamp out of the representable range.
pub(crate) fn stamp(ms: i64) -> AppResult<Timestamp> {
    Timestamp::from_epoch_millis(ms).map_err(|e| {
        AppError::database(format!(
            "athlete_notice_claims stamp {ms} is out of range: {e}"
        ))
    })
}

/// Decode the row [`GET_SQL`] reads.
///
/// # Errors
/// Returns a database error when a column cannot be decoded.
pub(crate) fn claim_from_row<R>(row: &R) -> AppResult<NoticeClaim>
where
    R: Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    i64: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Option<i64>: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Option<String>: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let failed = |e: sqlx::Error| AppError::database(format!("Failed to read a notice claim: {e}"));
    let claimed: i64 = row.try_get("claimed_at_ms").map_err(failed)?;
    let answer: Option<String> = row.try_get("answer").map_err(failed)?;
    let answered: Option<i64> = row.try_get("answered_at_ms").map_err(failed)?;
    Ok(NoticeClaim {
        claimed_at: stamp(claimed)?,
        answer,
        answered_at: answered.map(stamp).transpose()?,
    })
}

/// Emit the whole [`AthleteNoticeClaimRepository`] implementation for one
/// backend type: the ids bind as [`TenantId`] and [`UserId`], which encode as
/// hyphenated text on `SQLite` and as a native `uuid` on Postgres.
macro_rules! impl_athlete_notice_claim_repository {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl AthleteNoticeClaimRepository for $ty {
            async fn claim(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                kind: &str,
                subject: &str,
                at: Timestamp,
            ) -> AppResult<bool> {
                let done = sqlx::query(CLAIM_SQL)
                    .bind(tenant_id)
                    .bind(UserId::from_uuid(user_id))
                    .bind(kind)
                    .bind(subject)
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("Failed to claim a notice: {e}")))?;
                Ok(done.rows_affected() == 1)
            }

            async fn release(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                kind: &str,
                subject: &str,
            ) -> AppResult<()> {
                sqlx::query(RELEASE_SQL)
                    .bind(tenant_id)
                    .bind(UserId::from_uuid(user_id))
                    .bind(kind)
                    .bind(subject)
                    .execute(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("Failed to release a notice: {e}")))?;
                Ok(())
            }

            async fn answer(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                kind: &str,
                subject: &str,
                answer: &str,
                at: Timestamp,
            ) -> AppResult<bool> {
                let done = sqlx::query(ANSWER_SQL)
                    .bind(tenant_id)
                    .bind(UserId::from_uuid(user_id))
                    .bind(kind)
                    .bind(subject)
                    .bind(answer)
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to record a notice's answer: {e}"))
                    })?;
                Ok(done.rows_affected() == 1)
            }

            async fn get(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                kind: &str,
                subject: &str,
            ) -> AppResult<Option<NoticeClaim>> {
                let row = sqlx::query(GET_SQL)
                    .bind(tenant_id)
                    .bind(UserId::from_uuid(user_id))
                    .bind(kind)
                    .bind(subject)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a notice claim: {e}"))
                    })?;
                row.as_ref().map(claim_from_row).transpose()
            }
        }
    };
}
pub(crate) use impl_athlete_notice_claim_repository;
