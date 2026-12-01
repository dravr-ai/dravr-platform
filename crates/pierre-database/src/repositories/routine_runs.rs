// ABOUTME: Repository trait for a routine's runs — what each firing did, and the athletes a brief listed
// ABOUTME: The SQL is written once here and both backends emit their impl from it with their own uuid codec

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Routine runs (ADR-036, carnet#1791).
//!
//! Each firing that reached an outcome is recorded as a run
//! ([`RoutineRunRepository::record_run`]), so the Routines list can say when
//! a routine last ran and how it ended. A morning brief's run also records
//! the athletes it listed, so a later Handled or open counts as acted on
//! ([`RoutineRunRepository::mark_listed_acted`]).
//!
//! Runs belong to their routine: deleting a routine deletes them. Every
//! statement is keyed by `tenant_id`.

use std::fmt;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{LeftOut, Routine, RoutineRun, RunOutcome, TenantId};
use uuid::Uuid;

/// The runs routines record.
#[async_trait]
pub trait RoutineRunRepository: Send + Sync {
    /// Record one firing's run, with the items it listed, in one transaction.
    async fn record_run(&self, run: &NewRoutineRun<'_>) -> AppResult<()>;

    /// Record a run that said nothing (`empty` or `skipped`) as the routine's
    /// one quiet run: its earlier quiet runs are deleted in the same
    /// transaction, so a routine that checks every morning and rarely speaks
    /// keeps one such row, not one a day. Runs that posted or were held stay.
    async fn record_quiet_run(&self, run: &NewRoutineRun<'_>) -> AppResult<()>;

    /// The routine's latest run, if it ever reached an outcome.
    async fn last_run(
        &self,
        tenant_id: TenantId,
        routine_id: Uuid,
    ) -> AppResult<Option<RoutineRun>>;

    /// When the routine's latest posts ran, newest first: its runs that
    /// ended `posted` after `since` (every one, with no `since`), at most
    /// `limit`. A run that posted nothing is never among them.
    async fn recent_posts(
        &self,
        tenant_id: TenantId,
        routine_id: Uuid,
        since: Option<Timestamp>,
        limit: u32,
    ) -> AppResult<Vec<Timestamp>>;

    /// Mark acted on, by `action`, every item a run of `owner_user_id`'s
    /// listed for `athlete_user_id` since `since` and not yet acted on. The
    /// attention reasons of the items it marked: each is acted on once.
    async fn mark_listed_acted(
        &self,
        tenant_id: TenantId,
        owner_user_id: Uuid,
        athlete_user_id: Uuid,
        since: Timestamp,
        action: &str,
        at: Timestamp,
    ) -> AppResult<Vec<String>>;
}

/// One firing's run, as it is recorded.
#[derive(Debug, Clone, Copy)]
pub struct NewRoutineRun<'run> {
    /// The routine that fired.
    pub routine: &'run Routine,
    /// The slot it fired for.
    pub slot: Timestamp,
    /// When it ran.
    pub ran_at: Timestamp,
    /// What it did.
    pub outcome: RunOutcome,
    /// The athletes it listed, with the reason it listed each for.
    pub items: &'run [ListedItem],
    /// The athletes it could not judge.
    pub left_out: LeftOut,
}

/// One athlete a morning brief listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedItem {
    /// The athlete.
    pub athlete_user_id: Uuid,
    /// The attention reason it listed them for (its stored spelling).
    pub reason: String,
}

pub(crate) const INSERT_ROUTINE_RUN_SQL: &str = r"
            INSERT INTO routine_runs (id, tenant_id, routine_id, owner_user_id, kind, slot_ms,
                                      ran_at_ms, outcome, items, not_sharing, unreadable,
                                      missed_unreadable, missed_off)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
            ";

pub(crate) const INSERT_ROUTINE_RUN_ITEM_SQL: &str = r"
            INSERT INTO routine_run_items (run_id, tenant_id, owner_user_id, athlete_user_id,
                                           reason, listed_at_ms)
            VALUES ($1, $2, $3, $4, $5, $6)
            ";

/// The routine's earlier runs that said nothing.
pub(crate) const DELETE_QUIET_RUNS_SQL: &str = r"
            DELETE FROM routine_runs
            WHERE tenant_id = $1 AND routine_id = $2 AND outcome IN ('empty', 'skipped')
            ";

pub(crate) const LAST_ROUTINE_RUN_SQL: &str = r"
            SELECT slot_ms, ran_at_ms, outcome, items, not_sharing, unreadable, missed_unreadable,
                   missed_off FROM routine_runs
            WHERE tenant_id = $1 AND routine_id = $2
            ORDER BY ran_at_ms DESC LIMIT 1
            ";

/// `$3` the instant posts are counted after, `$4` how many at most.
pub(crate) const RECENT_POSTS_SQL: &str = r"
            SELECT ran_at_ms FROM routine_runs
            WHERE tenant_id = $1 AND routine_id = $2 AND outcome = 'posted' AND ran_at_ms > $3
            ORDER BY ran_at_ms DESC LIMIT $4
            ";

/// `$4` the earliest listing that still counts, `$5` the action.
pub(crate) const MARK_LISTED_ACTED_SQL: &str = r"
            UPDATE routine_run_items SET acted_at_ms = $6, action = $5
            WHERE tenant_id = $1 AND owner_user_id = $2 AND athlete_user_id = $3
              AND listed_at_ms >= $4 AND acted_at_ms IS NULL
            RETURNING reason
            ";

/// Whether `outcome` is one a rolling quiet run records: the routine ran and
/// said nothing.
pub(crate) const fn is_quiet(outcome: RunOutcome) -> bool {
    matches!(outcome, RunOutcome::Empty | RunOutcome::Skipped)
}

/// A recorded run, from its columns.
pub(crate) fn routine_run(columns: &RunColumns) -> AppResult<RoutineRun> {
    let bad = |column: &str, value: &dyn fmt::Debug| {
        AppError::database(format!("routine_runs.{column} {value:?} is not readable"))
    };
    let at = |column: &str, ms: i64| Timestamp::from_epoch_millis(ms).map_err(|_| bad(column, &ms));
    let count = |column: &str, n: i64| u32::try_from(n).map_err(|_| bad(column, &n));
    Ok(RoutineRun {
        slot: at("slot_ms", columns.slot_ms)?,
        ran_at: at("ran_at_ms", columns.ran_at_ms)?,
        outcome: RunOutcome::parse(&columns.outcome)
            .ok_or_else(|| bad("outcome", &columns.outcome))?,
        items: count("items", columns.items)?,
        left_out: LeftOut {
            not_sharing: count("not_sharing", columns.not_sharing)?,
            unreadable: count("unreadable", columns.unreadable)?,
            missed_unreadable: count("missed_unreadable", columns.missed_unreadable)?,
            missed_off: count("missed_off", columns.missed_off)?,
        },
    })
}

/// One `routine_runs` row, decoded column by column by the backend that read
/// it.
#[derive(Debug)]
pub(crate) struct RunColumns {
    pub slot_ms: i64,
    pub ran_at_ms: i64,
    pub outcome: String,
    pub items: i64,
    pub not_sharing: i64,
    pub unreadable: i64,
    pub missed_unreadable: i64,
    pub missed_off: i64,
}

macro_rules! impl_routine_run_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl RoutineRunRepository for $ty {
            async fn record_run(&self, run: &NewRoutineRun<'_>) -> AppResult<()> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to record a routine run: {e}"))
                };
                let routine = run.routine;
                let run_id = Uuid::new_v4();
                let mut tx = self.pool().begin().await.map_err(failed)?;
                sqlx::query(INSERT_ROUTINE_RUN_SQL)
                    .bind($ids::bind(run_id))
                    .bind($ids::bind(routine.tenant_id.as_uuid()))
                    .bind($ids::bind(routine.id))
                    .bind($ids::bind(routine.owner_user_id))
                    .bind(routine.kind.as_str())
                    .bind(run.slot.epoch_millis())
                    .bind(run.ran_at.epoch_millis())
                    .bind(run.outcome.as_str())
                    .bind(i64::try_from(run.items.len()).unwrap_or(i64::MAX))
                    .bind(i64::from(run.left_out.not_sharing))
                    .bind(i64::from(run.left_out.unreadable))
                    .bind(i64::from(run.left_out.missed_unreadable))
                    .bind(i64::from(run.left_out.missed_off))
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                for item in run.items {
                    sqlx::query(INSERT_ROUTINE_RUN_ITEM_SQL)
                        .bind($ids::bind(run_id))
                        .bind($ids::bind(routine.tenant_id.as_uuid()))
                        .bind($ids::bind(routine.owner_user_id))
                        .bind($ids::bind(item.athlete_user_id))
                        .bind(item.reason.as_str())
                        .bind(run.ran_at.epoch_millis())
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?;
                }
                tx.commit().await.map_err(failed)
            }

            async fn record_quiet_run(&self, run: &NewRoutineRun<'_>) -> AppResult<()> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to record a routine's quiet run: {e}"))
                };
                if !$crate::repositories::routine_runs::is_quiet(run.outcome) {
                    return Err(AppError::internal(format!(
                        "a run that ended {} is not a quiet run",
                        run.outcome.as_str()
                    )));
                }
                let routine = run.routine;
                let mut tx = self.pool().begin().await.map_err(failed)?;
                sqlx::query(DELETE_QUIET_RUNS_SQL)
                    .bind($ids::bind(routine.tenant_id.as_uuid()))
                    .bind($ids::bind(routine.id))
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                sqlx::query(INSERT_ROUTINE_RUN_SQL)
                    .bind($ids::bind(Uuid::new_v4()))
                    .bind($ids::bind(routine.tenant_id.as_uuid()))
                    .bind($ids::bind(routine.id))
                    .bind($ids::bind(routine.owner_user_id))
                    .bind(routine.kind.as_str())
                    .bind(run.slot.epoch_millis())
                    .bind(run.ran_at.epoch_millis())
                    .bind(run.outcome.as_str())
                    .bind(0_i64)
                    .bind(0_i64)
                    .bind(0_i64)
                    .bind(0_i64)
                    .bind(0_i64)
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                tx.commit().await.map_err(failed)
            }

            async fn last_run(
                &self,
                tenant_id: TenantId,
                routine_id: Uuid,
            ) -> AppResult<Option<RoutineRun>> {
                let row = sqlx::query(LAST_ROUTINE_RUN_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(routine_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a routine's last run: {e}"))
                    })?;
                row.map(|row| {
                    let column = |name: &str| -> AppResult<i64> {
                        row.try_get(name).map_err(|e| {
                            AppError::database(format!("Invalid routine_runs.{name} column: {e}"))
                        })
                    };
                    let outcome: String = row.try_get("outcome").map_err(|e| {
                        AppError::database(format!("Invalid routine_runs.outcome column: {e}"))
                    })?;
                    $crate::repositories::routine_runs::routine_run(
                        &$crate::repositories::routine_runs::RunColumns {
                            slot_ms: column("slot_ms")?,
                            ran_at_ms: column("ran_at_ms")?,
                            outcome,
                            items: column("items")?,
                            not_sharing: column("not_sharing")?,
                            unreadable: column("unreadable")?,
                            missed_unreadable: column("missed_unreadable")?,
                            missed_off: column("missed_off")?,
                        },
                    )
                })
                .transpose()
            }

            async fn recent_posts(
                &self,
                tenant_id: TenantId,
                routine_id: Uuid,
                since: Option<Timestamp>,
                limit: u32,
            ) -> AppResult<Vec<Timestamp>> {
                let rows = sqlx::query(RECENT_POSTS_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(routine_id))
                    .bind(since.map_or(i64::MIN, Timestamp::epoch_millis))
                    .bind(i64::from(limit))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a routine's posts: {e}"))
                    })?;
                rows.iter()
                    .map(|row| {
                        let ms: i64 = row.try_get("ran_at_ms").map_err(|e| {
                            AppError::database(format!(
                                "Invalid routine_runs.ran_at_ms column: {e}"
                            ))
                        })?;
                        Timestamp::from_epoch_millis(ms).map_err(|_| {
                            AppError::database(format!(
                                "routine_runs.ran_at_ms {ms} is not readable"
                            ))
                        })
                    })
                    .collect()
            }

            async fn mark_listed_acted(
                &self,
                tenant_id: TenantId,
                owner_user_id: Uuid,
                athlete_user_id: Uuid,
                since: Timestamp,
                action: &str,
                at: Timestamp,
            ) -> AppResult<Vec<String>> {
                let rows = sqlx::query(MARK_LISTED_ACTED_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner_user_id))
                    .bind($ids::bind(athlete_user_id))
                    .bind(since.epoch_millis())
                    .bind(action)
                    .bind(at.epoch_millis())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to mark a listed item acted on: {e}"))
                    })?;
                rows.iter()
                    .map(|row| {
                        row.try_get("reason").map_err(|e| {
                            AppError::database(format!(
                                "Invalid routine_run_items.reason column: {e}"
                            ))
                        })
                    })
                    .collect()
            }
        }
    };
}
pub(crate) use impl_routine_run_repository;
