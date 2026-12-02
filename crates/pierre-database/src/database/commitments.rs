// ABOUTME: SQLite-backed CommitmentRepository for athlete commitments and their swept verdicts
// ABOUTME: Conditional status transitions keep racing sweeps idempotent; mirrors backends/postgres/commitments.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth_providers::consent_sources_column;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::transport::TransportPolicy;
use pierre_memory::commitments::Commitment;
use sqlx::sqlite::SqliteRow;
use sqlx::Row;
use tracing::warn;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::commitments::{
    commitment_from_row, verdict_owner, CommitmentRepository, CommitmentRow, SweptVerdict,
    Unfinished, CANCEL_COMMITMENT_SQL, DUE_COMMITMENTS_OF_SQL, EXPIRE_COMMITMENT_SQL,
    INSERT_COMMITMENT_SQL, LIST_OPEN_COMMITMENTS_SQL, MARK_REPORTED_SQL, RECORD_VERDICT_SQL,
    UNFINISHED_ATHLETES_SQL, UNFINISHED_COMMITMENTS_SQL, UNREPORTED_COMMITMENTS_OF_SQL,
};
use crate::repositories::routines::{
    commitment_verdict_hour, sleeping_past, ENSURE_COMMITMENT_VERDICT_SQL,
    WAKE_COMMITMENT_VERDICT_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

/// Extract a [`CommitmentRow`] from a `SQLite` row via `try_get` only — keeps
/// corrupt-row handling symmetric with the Postgres impl. `SQLite` type affinity
/// can let a non-integer value land in an `INTEGER` column, so a column surprise
/// has to be a recoverable error the caller skips, never a panic.
fn sqlite_commitment_row(r: &SqliteRow) -> AppResult<CommitmentRow> {
    let col =
        |name: &str, e: sqlx::Error| AppError::database(format!("commitment col {name}: {e}"));
    Ok(CommitmentRow {
        id: r.try_get("id").map_err(|e| col("id", e))?,
        tenant_id: r.try_get("tenant_id").map_err(|e| col("tenant_id", e))?,
        user_id: r.try_get("user_id").map_err(|e| col("user_id", e))?,
        agent_id: r.try_get("agent_id").map_err(|e| col("agent_id", e))?,
        conversation_id: r
            .try_get("conversation_id")
            .map_err(|e| col("conversation_id", e))?,
        statement: r.try_get("statement").map_err(|e| col("statement", e))?,
        sport: r.try_get("sport").map_err(|e| col("sport", e))?,
        target_sessions: r
            .try_get("target_sessions")
            .map_err(|e| col("target_sessions", e))?,
        window_start: r
            .try_get("window_start")
            .map_err(|e| col("window_start", e))?,
        window_end: r.try_get("window_end").map_err(|e| col("window_end", e))?,
        status: r.try_get("status").map_err(|e| col("status", e))?,
        outcome: r.try_get("outcome").map_err(|e| col("outcome", e))?,
        completed_sessions: r
            .try_get("completed_sessions")
            .map_err(|e| col("completed_sessions", e))?,
        swept_at: r.try_get("swept_at").map_err(|e| col("swept_at", e))?,
        reported_at: r
            .try_get("reported_at")
            .map_err(|e| col("reported_at", e))?,
        created_at: r.try_get("created_at").map_err(|e| col("created_at", e))?,
        updated_at: r.try_get("updated_at").map_err(|e| col("updated_at", e))?,
        first_party_only: r
            .try_get("first_party_only")
            .map_err(|e| col("first_party_only", e))?,
        ai_consent_sources: r
            .try_get("ai_consent_sources")
            .map_err(|e| col("ai_consent_sources", e))?,
    })
}

/// Map a fetched row set into commitments, skipping (with a warning) any row
/// whose columns cannot be read. One corrupt row must not blind the sweeper to
/// every other athlete's commitments.
fn collect_commitments(rows: &[SqliteRow]) -> Vec<Commitment> {
    rows.iter()
        .filter_map(|r| {
            sqlite_commitment_row(r)
                .and_then(commitment_from_row)
                .map_err(|e| warn!(error = %e, "skipping corrupt commitment row"))
                .ok()
        })
        .collect()
}

#[async_trait]
impl CommitmentRepository for Database {
    async fn insert_commitment(&self, commitment: &Commitment) -> AppResult<bool> {
        let failed = |e: sqlx::Error| AppError::database(format!("insert commitment: {e}"));
        let mut tx = self.pool().begin().await.map_err(failed)?;
        let result = sqlx::query(INSERT_COMMITMENT_SQL)
            .bind(&commitment.id)
            .bind(&commitment.tenant_id)
            .bind(&commitment.user_id)
            .bind(commitment.agent_id.as_deref().unwrap_or(""))
            .bind(commitment.conversation_id.as_deref().unwrap_or(""))
            .bind(&commitment.statement)
            .bind(commitment.sport.as_deref().unwrap_or(""))
            .bind(i64::from(commitment.target_sessions))
            .bind(commitment.window_start.epoch_seconds())
            .bind(commitment.window_end.epoch_seconds())
            .bind(commitment.status.as_str())
            .bind(commitment.created_at.epoch_seconds())
            .bind(commitment.updated_at.epoch_seconds())
            .bind(commitment.transport_policy.is_first_party_only())
            .bind(consent_sources_column(&commitment.ai_consent_sources))
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
        let inserted = result.rows_affected() > 0;
        // The athlete's verdict routine, in the commitment's own transaction.
        if let (true, Some((tenant, owner))) = (inserted, verdict_owner(commitment)) {
            let at = commitment.updated_at.epoch_millis();
            sqlx::query(ENSURE_COMMITMENT_VERDICT_SQL)
                .bind(TextUuid::bind(Uuid::new_v4()))
                .bind(TextUuid::bind(tenant))
                .bind(TextUuid::bind(owner))
                .bind(commitment_verdict_hour())
                .bind(at)
                .execute(&mut *tx)
                .await
                .map_err(failed)?;
            sqlx::query(WAKE_COMMITMENT_VERDICT_SQL)
                .bind(TextUuid::bind(tenant))
                .bind(TextUuid::bind(owner))
                .bind(at)
                .bind(sleeping_past(commitment.window_end))
                .execute(&mut *tx)
                .await
                .map_err(failed)?;
        }
        tx.commit().await.map_err(failed)?;
        Ok(inserted)
    }

    async fn list_open_commitments(
        &self,
        tenant_id: &str,
        user_id: &str,
        limit: i64,
        readable: TransportPolicy,
    ) -> AppResult<Vec<Commitment>> {
        let rows = sqlx::query(LIST_OPEN_COMMITMENTS_SQL)
            .bind(tenant_id)
            .bind(user_id)
            .bind(limit)
            .bind(readable.is_first_party_only())
            .fetch_all(self.pool())
            .await
            .map_err(|e| AppError::database(format!("list open commitments: {e}")))?;
        Ok(collect_commitments(&rows))
    }

    async fn due_commitments_of(
        &self,
        tenant_id: &str,
        user_id: &str,
        now_epoch: i64,
        limit: i64,
    ) -> AppResult<Vec<Commitment>> {
        let rows = sqlx::query(DUE_COMMITMENTS_OF_SQL)
            .bind(tenant_id)
            .bind(user_id)
            .bind(now_epoch)
            .bind(limit)
            .fetch_all(self.pool())
            .await
            .map_err(|e| AppError::database(format!("due commitments: {e}")))?;
        Ok(collect_commitments(&rows))
    }

    async fn unreported_commitments_of(
        &self,
        tenant_id: &str,
        user_id: &str,
        limit: i64,
    ) -> AppResult<Vec<Commitment>> {
        let rows = sqlx::query(UNREPORTED_COMMITMENTS_OF_SQL)
            .bind(tenant_id)
            .bind(user_id)
            .bind(limit)
            .fetch_all(self.pool())
            .await
            .map_err(|e| AppError::database(format!("unreported commitments: {e}")))?;
        Ok(collect_commitments(&rows))
    }

    async fn unfinished_commitments(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> AppResult<Unfinished> {
        let failed = |e: sqlx::Error| AppError::database(format!("unfinished commitments: {e}"));
        let row = sqlx::query(UNFINISHED_COMMITMENTS_SQL)
            .bind(tenant_id)
            .bind(user_id)
            .fetch_one(self.pool())
            .await
            .map_err(failed)?;
        Ok(Unfinished::from_columns(
            row.try_get("next_window_end").map_err(failed)?,
            row.try_get("labeled").map_err(failed)?,
        ))
    }

    async fn athletes_with_unfinished_commitments(&self) -> AppResult<Vec<(String, String)>> {
        let failed = |e: sqlx::Error| AppError::database(format!("unfinished athletes: {e}"));
        let rows = sqlx::query(UNFINISHED_ATHLETES_SQL)
            .fetch_all(self.pool())
            .await
            .map_err(failed)?;
        rows.iter()
            .map(|row| {
                Ok((
                    row.try_get("tenant_id").map_err(failed)?,
                    row.try_get("user_id").map_err(failed)?,
                ))
            })
            .collect()
    }

    async fn record_commitment_verdict(&self, verdict: &SweptVerdict<'_>) -> AppResult<bool> {
        let result = sqlx::query(RECORD_VERDICT_SQL)
            .bind(verdict.outcome.as_str())
            .bind(i64::from(verdict.completed_sessions))
            .bind(verdict.at.epoch_seconds())
            .bind(verdict.commitment_id)
            .bind(verdict.tenant_id)
            .bind(verdict.transport_policy.is_first_party_only())
            .bind(consent_sources_column(verdict.ai_consent_sources))
            .execute(self.pool())
            .await
            .map_err(|e| AppError::database(format!("record commitment verdict: {e}")))?;
        Ok(result.rows_affected() > 0)
    }

    async fn mark_commitment_reported(
        &self,
        tenant_id: &str,
        commitment_id: &str,
        at: Timestamp,
    ) -> AppResult<bool> {
        let result = sqlx::query(MARK_REPORTED_SQL)
            .bind(at.epoch_seconds())
            .bind(commitment_id)
            .bind(tenant_id)
            .execute(self.pool())
            .await
            .map_err(|e| AppError::database(format!("mark commitment reported: {e}")))?;
        Ok(result.rows_affected() > 0)
    }

    async fn expire_commitment(&self, tenant_id: &str, commitment_id: &str) -> AppResult<bool> {
        let result = sqlx::query(EXPIRE_COMMITMENT_SQL)
            .bind(Timestamp::now().epoch_seconds())
            .bind(commitment_id)
            .bind(tenant_id)
            .execute(self.pool())
            .await
            .map_err(|e| AppError::database(format!("expire commitment: {e}")))?;
        Ok(result.rows_affected() > 0)
    }

    async fn cancel_commitment(&self, tenant_id: &str, commitment_id: &str) -> AppResult<bool> {
        let result = sqlx::query(CANCEL_COMMITMENT_SQL)
            .bind(Timestamp::now().epoch_seconds())
            .bind(commitment_id)
            .bind(tenant_id)
            .execute(self.pool())
            .await
            .map_err(|e| AppError::database(format!("cancel commitment: {e}")))?;
        Ok(result.rows_affected() > 0)
    }
}
