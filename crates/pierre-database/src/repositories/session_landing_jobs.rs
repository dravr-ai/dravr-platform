// ABOUTME: Repository trait for landed workouts still to react to — recorded before the write returns, deleted once run
// ABOUTME: The SQL is written once here and both backends emit their impl from it; a lapsed lease is what the sweep re-enqueues

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The landing ledger (carnet#1352).
//!
//! A live write that lands a workout records the landing here before the
//! write returns ([`SessionLandingJobRepository::record_landing`]); the
//! landing itself runs later, inside a Cloud Tasks delivery or on the
//! in-process tracker, under a lease ([`SessionLandingJobRepository::claim_landing`]),
//! and the row is deleted once it ran. A row nobody ran is found by the
//! sweep ([`SessionLandingJobRepository::list_overdue_landings`]) and handed
//! out again; `enqueue_seq` counts those hand-outs, so a row is given up on
//! after a bounded number. Every statement but the sweep's listing filters
//! on the tenant; the listing takes an [`AdminScope`], the explicit
//! platform-wide path a worker sweeping every tenant uses.

use std::fmt;

use async_trait::async_trait;
use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use uuid::Uuid;

use crate::repositories::memory_extraction_jobs::JobLease;

/// One landing still to run.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionLandingJobRow {
    /// Row id (UUID string), minted by the recorder.
    pub id: String,
    /// Tenant the athlete landed the workout under.
    pub tenant_id: TenantId,
    /// The athlete.
    pub user_id: Uuid,
    /// The live source key the write was made under.
    pub provider: String,
    /// The landed workout's id under that source.
    pub activity_id: String,
    /// The landed session, serialised by `pierre-services`.
    pub payload: String,
    /// Unix milliseconds when the write recorded it.
    pub created_at_ms: i64,
    /// Unix milliseconds until which one runner holds it; the recording
    /// time on a row nobody claimed yet, so it is due at once.
    pub leased_until_ms: i64,
    /// The token of the claim that holds it; `None` until claimed.
    pub lease_token: Option<String>,
    /// Runs started so far, including the one this claim represents.
    pub attempts: i64,
    /// Times the row was handed out again after its first delivery.
    pub enqueue_seq: i64,
}

/// Prints every field but the lease token, which grants the right to finish
/// the row and so stays out of logs and panics.
impl fmt::Debug for SessionLandingJobRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionLandingJobRow")
            .field("id", &self.id)
            .field("tenant_id", &self.tenant_id)
            .field("user_id", &self.user_id)
            .field("provider", &self.provider)
            .field("activity_id", &self.activity_id)
            .field("created_at_ms", &self.created_at_ms)
            .field("leased_until_ms", &self.leased_until_ms)
            .field("lease_token", &"[redacted]")
            .field("attempts", &self.attempts)
            .field("enqueue_seq", &self.enqueue_seq)
            .finish_non_exhaustive()
    }
}

/// What a claim of one landing found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingClaim {
    /// The row is this caller's to run, under the token it now carries.
    Claimed(Box<SessionLandingJobRow>),
    /// A live run holds the row's lease.
    Held,
    /// The row's attempts are spent and its last run's lease lapsed: no
    /// claim will take it again.
    Exhausted,
    /// No such row under this tenant: it ran, or was dropped.
    Missing,
}

/// A row the sweep found overdue: nobody holds it and its delivery is late.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverdueLandingRow {
    /// Tenant the row lives under.
    pub tenant_id: TenantId,
    /// Row id.
    pub id: String,
    /// Runs started so far.
    pub attempts: i64,
    /// Times the row was handed out again.
    pub enqueue_seq: i64,
}

/// The ledger of landed workouts still to react to.
#[async_trait]
pub trait SessionLandingJobRepository: Send + Sync {
    /// Record a landing, due now and unclaimed. `false` when the same
    /// landing (tenant, athlete, source, workout) is already on file, which
    /// leaves that row as it is.
    async fn record_landing(&self, row: &SessionLandingJobRow) -> AppResult<bool>;

    /// Lease the row `id` of `tenant_id` until `now_ms + lease_ms` when no
    /// live run holds it and its attempts are below `max_attempts`,
    /// incrementing `attempts` and minting a token.
    async fn claim_landing(
        &self,
        tenant_id: TenantId,
        id: &str,
        now_ms: i64,
        lease_ms: i64,
        max_attempts: i64,
    ) -> AppResult<LandingClaim>;

    /// Up to `limit` rows of `scope` whose lease lapsed at or before
    /// `due_by_ms` — never claimed and recorded by then, or held by a run
    /// that died — oldest first. Claims nothing.
    async fn list_overdue_landings(
        &self,
        scope: AdminScope,
        due_by_ms: i64,
        limit: i64,
    ) -> AppResult<Vec<OverdueLandingRow>>;

    /// Count one more hand-out of the row and return the new count; `None`
    /// when the row is gone.
    async fn bump_landing_enqueue(&self, tenant_id: TenantId, id: &str) -> AppResult<Option<i64>>;

    /// The landing ran: delete the row, if this lease still holds it.
    /// `false` when another claim took it.
    async fn finish_landing(&self, tenant_id: TenantId, lease: &JobLease) -> AppResult<bool>;

    /// Give up on the row: delete it whoever holds it. `false` when it was
    /// already gone.
    async fn drop_landing(&self, tenant_id: TenantId, id: &str) -> AppResult<bool>;
}

/// The row's columns, in the order every read names them.
macro_rules! landing_columns {
    () => {
        "id, tenant_id, user_id, provider, activity_id, payload, created_at_ms, \
         leased_until_ms, lease_token, attempts, enqueue_seq"
    };
}

pub(crate) const RECORD_LANDING_SQL: &str = "INSERT INTO session_landing_jobs \
     (id, tenant_id, user_id, provider, activity_id, payload, created_at_ms, leased_until_ms, \
      lease_token, attempts, enqueue_seq) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL, 0, 0) \
     ON CONFLICT (tenant_id, user_id, provider, activity_id) DO NOTHING";

pub(crate) const CLAIM_LANDING_SQL: &str = concat!(
    "UPDATE session_landing_jobs \
     SET leased_until_ms = $1, attempts = attempts + 1, lease_token = $2 \
     WHERE tenant_id = $3 AND id = $4 AND leased_until_ms <= $5 AND attempts < $6 \
     RETURNING ",
    landing_columns!()
);

pub(crate) const LANDING_STATE_SQL: &str = "SELECT attempts, leased_until_ms \
     FROM session_landing_jobs WHERE tenant_id = $1 AND id = $2";

pub(crate) const LIST_OVERDUE_LANDINGS_SQL: &str = "SELECT tenant_id, id, attempts, enqueue_seq \
     FROM session_landing_jobs \
     WHERE ($1 IS NULL OR tenant_id = $1) AND leased_until_ms <= $2 \
     ORDER BY created_at_ms ASC LIMIT $3";

pub(crate) const BUMP_LANDING_ENQUEUE_SQL: &str = "UPDATE session_landing_jobs \
     SET enqueue_seq = enqueue_seq + 1 WHERE tenant_id = $1 AND id = $2 RETURNING enqueue_seq";

pub(crate) const FINISH_LANDING_SQL: &str =
    "DELETE FROM session_landing_jobs WHERE tenant_id = $1 AND id = $2 AND lease_token = $3";

pub(crate) const DROP_LANDING_SQL: &str =
    "DELETE FROM session_landing_jobs WHERE tenant_id = $1 AND id = $2";

/// A claimed row's columns, with the two uuid columns already read through
/// the backend's codec.
pub(crate) fn landing_from_row<R>(
    row: &R,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<SessionLandingJobRow>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Option<String>: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    i64: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let column = |name: &str, e: sqlx::Error| {
        AppError::database(format!("session_landing_jobs {name}: {e}"))
    };
    Ok(SessionLandingJobRow {
        id: row.try_get("id").map_err(|e| column("id", e))?,
        tenant_id,
        user_id,
        provider: row.try_get("provider").map_err(|e| column("provider", e))?,
        activity_id: row
            .try_get("activity_id")
            .map_err(|e| column("activity_id", e))?,
        payload: row.try_get("payload").map_err(|e| column("payload", e))?,
        created_at_ms: row
            .try_get("created_at_ms")
            .map_err(|e| column("created_at_ms", e))?,
        leased_until_ms: row
            .try_get("leased_until_ms")
            .map_err(|e| column("leased_until_ms", e))?,
        lease_token: row
            .try_get("lease_token")
            .map_err(|e| column("lease_token", e))?,
        attempts: row.try_get("attempts").map_err(|e| column("attempts", e))?,
        enqueue_seq: row
            .try_get("enqueue_seq")
            .map_err(|e| column("enqueue_seq", e))?,
    })
}

/// What a claim that took nothing found, from the row's attempts and lease
/// (`None` when there is no row).
pub(crate) const fn unclaimed(state: Option<(i64, i64)>, now_ms: i64) -> LandingClaim {
    match state {
        None => LandingClaim::Missing,
        Some((_, leased_until_ms)) if leased_until_ms > now_ms => LandingClaim::Held,
        Some(_) => LandingClaim::Exhausted,
    }
}

/// Emit the whole [`SessionLandingJobRepository`] implementation for one
/// backend type. `$ids` is that backend's uuid codec
/// ([`crate::repositories::uuid_columns`]) for the tenant and user columns.
///
/// The body names its consts, helpers and types unqualified, so the invoking
/// shell must `use` every one of them.
macro_rules! impl_session_landing_job_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl SessionLandingJobRepository for $ty {
            async fn record_landing(&self, row: &SessionLandingJobRow) -> AppResult<bool> {
                let outcome = sqlx::query(RECORD_LANDING_SQL)
                    .bind(&row.id)
                    .bind($ids::bind(row.tenant_id.as_uuid()))
                    .bind($ids::bind(row.user_id))
                    .bind(&row.provider)
                    .bind(&row.activity_id)
                    .bind(&row.payload)
                    .bind(row.created_at_ms)
                    .bind(row.leased_until_ms)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to record a landed session: {e}"))
                    })?;
                Ok(outcome.rows_affected() == 1)
            }

            async fn claim_landing(
                &self,
                tenant_id: TenantId,
                id: &str,
                now_ms: i64,
                lease_ms: i64,
                max_attempts: i64,
            ) -> AppResult<LandingClaim> {
                let failed =
                    |e| AppError::database(format!("Failed to claim a landed session: {e}"));
                let claimed = sqlx::query(CLAIM_LANDING_SQL)
                    .bind(now_ms.saturating_add(lease_ms))
                    .bind(uuid::Uuid::new_v4().to_string())
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind(id)
                    .bind(now_ms)
                    .bind(max_attempts)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(failed)?;
                if let Some(row) = claimed {
                    let user_id = $ids::read(&row, "user_id")?;
                    return landing_from_row(&row, tenant_id, user_id)
                        .map(|row| LandingClaim::Claimed(Box::new(row)));
                }
                let state: Option<(i64, i64)> = sqlx::query_as(LANDING_STATE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind(id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(failed)?;
                Ok(unclaimed(state, now_ms))
            }

            async fn list_overdue_landings(
                &self,
                scope: AdminScope,
                due_by_ms: i64,
                limit: i64,
            ) -> AppResult<Vec<OverdueLandingRow>> {
                let rows = sqlx::query(LIST_OVERDUE_LANDINGS_SQL)
                    .bind($ids::bind_opt(scope.tenant_filter().map(|t| t.as_uuid())))
                    .bind(due_by_ms)
                    .bind(limit)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to list overdue landed sessions: {e}"))
                    })?;
                rows.iter()
                    .map(|row| -> AppResult<OverdueLandingRow> {
                        let column = |name: &str, e: sqlx::Error| {
                            AppError::database(format!("session_landing_jobs {name}: {e}"))
                        };
                        Ok(OverdueLandingRow {
                            tenant_id: TenantId::from_uuid($ids::read(row, "tenant_id")?),
                            id: row.try_get("id").map_err(|e| column("id", e))?,
                            attempts: row.try_get("attempts").map_err(|e| column("attempts", e))?,
                            enqueue_seq: row
                                .try_get("enqueue_seq")
                                .map_err(|e| column("enqueue_seq", e))?,
                        })
                    })
                    .collect()
            }

            async fn bump_landing_enqueue(
                &self,
                tenant_id: TenantId,
                id: &str,
            ) -> AppResult<Option<i64>> {
                sqlx::query_scalar::<_, i64>(BUMP_LANDING_ENQUEUE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind(id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to count a landed session's enqueue: {e}"
                        ))
                    })
            }

            async fn finish_landing(
                &self,
                tenant_id: TenantId,
                lease: &JobLease,
            ) -> AppResult<bool> {
                let outcome = sqlx::query(FINISH_LANDING_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind(&lease.id)
                    .bind(&lease.token)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to finish a landed session: {e}"))
                    })?;
                Ok(outcome.rows_affected() == 1)
            }

            async fn drop_landing(&self, tenant_id: TenantId, id: &str) -> AppResult<bool> {
                let outcome = sqlx::query(DROP_LANDING_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind(id)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to drop a landed session: {e}"))
                    })?;
                Ok(outcome.rows_affected() == 1)
            }
        }
    };
}
pub(crate) use impl_session_landing_job_repository;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claim_that_took_nothing_says_why() {
        assert_eq!(
            unclaimed(None, 1_000),
            LandingClaim::Missing,
            "bug: a row that is gone reads as held or exhausted"
        );
        assert_eq!(
            unclaimed(Some((1, 2_000)), 1_000),
            LandingClaim::Held,
            "bug: a row a live run holds reads as exhausted"
        );
        assert_eq!(
            unclaimed(Some((5, 1_000)), 1_000),
            LandingClaim::Exhausted,
            "bug: a lapsed row the claim refused is not read as spent"
        );
    }
}
