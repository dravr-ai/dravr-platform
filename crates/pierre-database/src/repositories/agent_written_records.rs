// ABOUTME: AgentWrittenRecordRepository trait plus the one shared body both backends emit: outside clients' proposed records
// ABOUTME: The pending store and its decided rows, their record-log outbox, and the clinical review queue's outbox

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Agent-written records.
//!
//! Owl phase 5, slice 4c; carnet#1544, plan revision 21 §21.8, §21.11.
//!
//! An outside client holding an agent-write grant **proposes** typed rows;
//! each waits in `agent_written_records` until the athlete confirms or
//! rejects it. Its authorship never changes: only `review_state` moves, from
//! `pending`, once (owl Data Model §2.5). A resend of the same row carries
//! the same keyed id and stores nothing new.
//!
//! The record-log outbox rides on the rows: `ingest_logged_at` once the
//! `ingest` entry is appended, `review_logged_at` once the decision's
//! `review` entry is, with `attempts` and `poisoned_at` as
//! `oauth_grant_events` has them. The clinical review queue's decisions
//! (`clinical_records.review_decision`) drain through the same worker by
//! `clinical_records.review_logged_at`.
//!
//! `tenant_id` is TEXT on both engines; `user_id` goes through the backend's
//! uuid codec. `$n` placeholders throughout.

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth_providers;
use pierre_core::errors::AppResult;
use uuid::Uuid;

/// The provider key a purge names to delete the athlete's agent-written records.
///
/// barrage's `SourceKey::AgentWrite` writes it, and a read serving one records
/// it ([`oauth_providers::AGENT_WRITE`]).
pub const AGENT_WRITE_PROVIDER: &str = oauth_providers::AGENT_WRITE;

/// The most rows one list returns.
pub const MAX_AGENT_RECORDS_PAGE: u32 = 200;

/// Where an agent-written record stands with the athlete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentReviewState {
    /// Waiting for the athlete: never served.
    Pending,
    /// The athlete confirmed it: served beside its stream, labelled.
    Confirmed,
    /// The athlete refused it: never served.
    Rejected,
}

impl AgentReviewState {
    /// The stored value, as the migration's CHECK names it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Confirmed => "confirmed",
            Self::Rejected => "rejected",
        }
    }

    /// The state `value` names.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Pending, Self::Confirmed, Self::Rejected]
            .into_iter()
            .find(|state| state.as_str() == value)
    }
}

/// One proposal to store, checked and built.
#[derive(Debug, Clone)]
pub struct AgentRecordWrite {
    /// Barrage's keyed `agent_record_id`.
    pub id: String,
    /// The agent-write grant it was proposed under.
    pub client_grant_id: String,
    /// The registered client that proposed it.
    pub client_id: String,
    /// owl's stream name, without the `health.vault.` prefix.
    pub stream: String,
    /// The stream's tier: `T0` to `T2`.
    pub tier: String,
    /// The row's time; `None` for `profile.summary`.
    pub effective_at: Option<Timestamp>,
    /// The canonical JSON row.
    pub fields: String,
    /// The built FHIR resource, for a clinical-shaped row.
    pub fhir: Option<String>,
    /// owl's provenance envelope, as JSON.
    pub provenance: String,
}

/// One stored agent-written record.
#[derive(Debug, Clone)]
pub struct StoredAgentRecord {
    /// Barrage's keyed id.
    pub id: String,
    /// The grant it was proposed under.
    pub client_grant_id: String,
    /// The client that proposed it.
    pub client_id: String,
    /// owl's stream name.
    pub stream: String,
    /// The stream's tier.
    pub tier: String,
    /// The row's time.
    pub effective_at: Option<Timestamp>,
    /// The canonical JSON row.
    pub fields: String,
    /// The FHIR resource, for a clinical-shaped row.
    pub fhir: Option<String>,
    /// The provenance envelope.
    pub provenance: String,
    /// `pending`, `confirmed` or `rejected`.
    pub review_state: String,
    /// When the athlete decided it.
    pub decided_at: Option<Timestamp>,
    /// When it was proposed.
    pub created_at: Timestamp,
}

/// One agent-written record whose record-log entries are not all appended.
#[derive(Debug, Clone)]
pub struct AgentRecordOutboxRow {
    /// The athlete's tenant, as text.
    pub tenant_id: String,
    /// The athlete, as text.
    pub user_id: String,
    /// The record's keyed id.
    pub id: String,
    /// The canonical JSON row.
    pub fields: String,
    /// The provenance envelope.
    pub provenance: String,
    /// The record's review state.
    pub review_state: String,
    /// Whether its `ingest` entry is appended.
    pub ingest_logged: bool,
}

/// One decided clinical record whose `review` entry is not appended.
#[derive(Debug, Clone)]
pub struct ClinicalReviewOutboxRow {
    /// The athlete's tenant, as text.
    pub tenant_id: String,
    /// The athlete, as text.
    pub user_id: String,
    /// The row's id.
    pub id: String,
    /// The provider key the record is filed under.
    pub provider: String,
    /// Barrage's id for the record: what its put names.
    pub record_id: String,
    /// `confirmed` or `rejected`.
    pub review_decision: String,
}

/// The athlete's agent-written records, and their record-log outbox.
#[async_trait]
pub trait AgentWrittenRecordRepository: Send + Sync {
    /// Store `records` for `user_id` in `tenant_id`, proposed at `now`, in
    /// one transaction: a record whose id is already stored, whatever its
    /// state, is left as it is. Returns how many were stored new.
    async fn insert_agent_records(
        &self,
        tenant_id: &str,
        user_id: Uuid,
        records: &[AgentRecordWrite],
        now: Timestamp,
    ) -> AppResult<u64>;

    /// The athlete's records in `state`, newest first, at most `limit`
    /// (clamped to 1–[`MAX_AGENT_RECORDS_PAGE`]).
    async fn list_agent_records(
        &self,
        tenant_id: &str,
        user_id: Uuid,
        state: AgentReviewState,
        limit: u32,
    ) -> AppResult<Vec<StoredAgentRecord>>;

    /// The athlete's confirmed records of `stream` (owl's name, without the
    /// `health.vault.` prefix), newest first, at most `limit` (clamped to
    /// 1–[`MAX_AGENT_RECORDS_PAGE`]): when `since` is given, those dated at or
    /// after it and those no date applies to (a profile); every one otherwise.
    async fn list_confirmed_agent_records(
        &self,
        tenant_id: &str,
        user_id: Uuid,
        stream: &str,
        since: Option<Timestamp>,
        limit: u32,
    ) -> AppResult<Vec<StoredAgentRecord>>;

    /// Decide each of `ids` that is the athlete's and still pending as
    /// `decision`, at `now`; one statement per id, so two racing decisions
    /// decide a row once. Returns the ids decided.
    async fn decide_agent_records(
        &self,
        tenant_id: &str,
        user_id: Uuid,
        ids: &[String],
        decision: AgentReviewState,
        now: Timestamp,
    ) -> AppResult<Vec<String>>;

    /// Up to `limit` records, in every tenant, whose `ingest` entry, or
    /// once decided whose `review` entry, is not appended, not poisoned;
    /// the least-tried first, then the oldest.
    async fn list_unlogged_agent_records(&self, limit: u32)
        -> AppResult<Vec<AgentRecordOutboxRow>>;

    /// Mark record `id`'s `ingest` entry appended at `at`.
    async fn mark_agent_ingest_logged(
        &self,
        tenant_id: &str,
        user_id: &str,
        id: &str,
        at: Timestamp,
    ) -> AppResult<()>;

    /// Mark record `id`'s `review` entry appended at `at`.
    async fn mark_agent_review_logged(
        &self,
        tenant_id: &str,
        user_id: &str,
        id: &str,
        at: Timestamp,
    ) -> AppResult<()>;

    /// Count one failed outbox attempt on record `id`, poisoning it at
    /// `max_attempts`: the attempts it has made; `None` when no unpoisoned
    /// record matched.
    async fn record_agent_log_failure(
        &self,
        tenant_id: &str,
        user_id: &str,
        id: &str,
        max_attempts: u32,
        at: Timestamp,
    ) -> AppResult<Option<u32>>;

    /// Up to `limit` decided clinical records, in every tenant, whose
    /// `review` entry is not appended, the earliest decided first.
    async fn list_unlogged_clinical_reviews(
        &self,
        limit: u32,
    ) -> AppResult<Vec<ClinicalReviewOutboxRow>>;

    /// Mark clinical record `id`'s `review` entry appended at `at`.
    async fn mark_clinical_review_logged(
        &self,
        tenant_id: &str,
        user_id: &str,
        id: &str,
        at: Timestamp,
    ) -> AppResult<()>;
}

/// Store one proposal once: a resend of a stored id changes nothing.
pub(crate) const INSERT_AGENT_RECORD_SQL: &str = r"
    INSERT INTO agent_written_records (
        id, tenant_id, user_id, client_grant_id, client_id, stream, tier, effective_at,
        fields, fhir, provenance, review_state, created_at
    )
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'pending', $12)
    ON CONFLICT (tenant_id, user_id, id) DO NOTHING";

/// The athlete's records in one state, newest first.
pub(crate) const LIST_AGENT_RECORDS_SQL: &str = r"
    SELECT id, client_grant_id, client_id, stream, tier, effective_at, fields, fhir,
           provenance, review_state, decided_at, created_at
    FROM agent_written_records
    WHERE tenant_id = $1 AND user_id = $2 AND review_state = $3
    ORDER BY created_at DESC, id
    LIMIT $4";

/// The athlete's confirmed records of one stream, newest first: those dated
/// from `$4` and those carrying no date when it is bound, every one when it
/// is NULL. Undated records come after the dated ones on both engines
/// (`PostgreSQL` sorts a NULL first under `DESC`, `SQLite` last).
pub(crate) const LIST_CONFIRMED_AGENT_RECORDS_SQL: &str = r"
    SELECT id, client_grant_id, client_id, stream, tier, effective_at, fields, fhir,
           provenance, review_state, decided_at, created_at
    FROM agent_written_records
    WHERE tenant_id = $1 AND user_id = $2 AND stream = $3 AND review_state = 'confirmed'
      AND ($4 IS NULL OR effective_at IS NULL OR effective_at >= $4)
    ORDER BY (effective_at IS NULL), effective_at DESC, created_at DESC, id
    LIMIT $5";

/// The athlete's decision on one pending record of theirs.
pub(crate) const DECIDE_AGENT_RECORD_SQL: &str = r"
    UPDATE agent_written_records
    SET review_state = $4, decided_at = $5
    WHERE tenant_id = $1 AND user_id = $2 AND id = $3 AND review_state = 'pending'";

/// Records with an entry still to append, not poisoned, the least-tried
/// first and then the oldest; every tenant.
///
/// ISOLATION EXEMPTION: no `tenant_id` or `user_id` filter, on purpose. It
/// serves only the `record_log` worker, which appends each row to its own
/// athlete's log; no tenant- or user-facing path may run it.
pub(crate) const LIST_UNLOGGED_AGENT_RECORDS_SQL: &str = r"
    SELECT CAST(tenant_id AS TEXT) AS tenant_id, CAST(user_id AS TEXT) AS user_id, id, fields,
           provenance, review_state, ingest_logged_at
    FROM agent_written_records
    WHERE poisoned_at IS NULL
      AND (ingest_logged_at IS NULL
           OR (review_state <> 'pending' AND review_logged_at IS NULL))
    ORDER BY attempts, created_at, id
    LIMIT $1";

/// Mark one record's `ingest` entry appended.
pub(crate) const MARK_AGENT_INGEST_LOGGED_SQL: &str = r"
    UPDATE agent_written_records SET ingest_logged_at = $4
    WHERE tenant_id = $1 AND user_id = $2 AND id = $3 AND ingest_logged_at IS NULL";

/// Mark one decided record's `review` entry appended.
pub(crate) const MARK_AGENT_REVIEW_LOGGED_SQL: &str = r"
    UPDATE agent_written_records SET review_logged_at = $4
    WHERE tenant_id = $1 AND user_id = $2 AND id = $3
      AND review_state <> 'pending' AND review_logged_at IS NULL";

/// Count one failed attempt on a record not yet poisoned, poisoning it at
/// `$4` attempts (at `$5`): the attempts it has made.
pub(crate) const RECORD_AGENT_LOG_FAILURE_SQL: &str = r"
    UPDATE agent_written_records
    SET attempts = attempts + 1,
        poisoned_at = CASE WHEN attempts + 1 >= $4 THEN $5 ELSE NULL END
    WHERE tenant_id = $1 AND user_id = $2 AND id = $3 AND poisoned_at IS NULL
    RETURNING attempts";

/// Decided clinical records whose `review` entry is not appended, the
/// earliest decided first; every tenant.
///
/// ISOLATION EXEMPTION: no `tenant_id` or `user_id` filter, on purpose, for
/// the `record_log` worker alone, as [`LIST_UNLOGGED_AGENT_RECORDS_SQL`].
pub(crate) const LIST_UNLOGGED_CLINICAL_REVIEWS_SQL: &str = r"
    SELECT CAST(tenant_id AS TEXT) AS tenant_id, CAST(user_id AS TEXT) AS user_id, id, provider,
           record_id, review_decision
    FROM clinical_records
    WHERE review_decision IS NOT NULL AND review_logged_at IS NULL
    ORDER BY decided_at, id
    LIMIT $1";

/// Mark one clinical record's `review` entry appended.
pub(crate) const MARK_CLINICAL_REVIEW_LOGGED_SQL: &str = r"
    UPDATE clinical_records SET review_logged_at = $4
    WHERE CAST(tenant_id AS TEXT) = $1 AND CAST(user_id AS TEXT) = $2 AND id = $3
      AND review_logged_at IS NULL";

/// A page size as the statement binds it, kept within one and the cap.
pub(crate) fn bound_page(limit: u32) -> i64 {
    i64::from(limit.clamp(1, MAX_AGENT_RECORDS_PAGE))
}

/// Emit the whole [`AgentWrittenRecordRepository`] implementation for one
/// backend type. `$ids` is that backend's uuid codec
/// ([`crate::repositories::uuid_columns`]) and `$row` its row type. The body
/// names its consts and types unqualified, so the invoking shell `use`s them.
macro_rules! impl_agent_written_record_repository {
    ($ty:ty, $ids:ident, $row:ty) => {
        /// A column error naming the table.
        fn agent_column(e: sqlx::Error) -> AppError {
            AppError::database(format!("Invalid agent_written_records column: {e}"))
        }

        /// One `agent_written_records` row.
        fn agent_record_from_row(row: &$row) -> AppResult<StoredAgentRecord> {
            Ok(StoredAgentRecord {
                id: row.try_get("id").map_err(agent_column)?,
                client_grant_id: row.try_get("client_grant_id").map_err(agent_column)?,
                client_id: row.try_get("client_id").map_err(agent_column)?,
                stream: row.try_get("stream").map_err(agent_column)?,
                tier: row.try_get("tier").map_err(agent_column)?,
                effective_at: row.try_get("effective_at").map_err(agent_column)?,
                fields: row.try_get("fields").map_err(agent_column)?,
                fhir: row.try_get("fhir").map_err(agent_column)?,
                provenance: row.try_get("provenance").map_err(agent_column)?,
                review_state: row.try_get("review_state").map_err(agent_column)?,
                decided_at: row.try_get("decided_at").map_err(agent_column)?,
                created_at: row.try_get("created_at").map_err(agent_column)?,
            })
        }

        #[async_trait::async_trait]
        impl AgentWrittenRecordRepository for $ty {
            async fn insert_agent_records(
                &self,
                tenant_id: &str,
                user_id: Uuid,
                records: &[AgentRecordWrite],
                now: Timestamp,
            ) -> AppResult<u64> {
                let failed =
                    |e: sqlx::Error| AppError::database(format!("insert_agent_records: {e}"));
                let mut tx = self.pool().begin().await.map_err(failed)?;
                let mut stored = 0;
                for record in records {
                    stored += sqlx::query(INSERT_AGENT_RECORD_SQL)
                        .bind(&record.id)
                        .bind(tenant_id)
                        .bind($ids::bind(user_id))
                        .bind(&record.client_grant_id)
                        .bind(&record.client_id)
                        .bind(&record.stream)
                        .bind(&record.tier)
                        .bind(record.effective_at)
                        .bind(&record.fields)
                        .bind(&record.fhir)
                        .bind(&record.provenance)
                        .bind(now)
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?
                        .rows_affected();
                }
                tx.commit().await.map_err(failed)?;
                Ok(stored)
            }

            async fn list_agent_records(
                &self,
                tenant_id: &str,
                user_id: Uuid,
                state: AgentReviewState,
                limit: u32,
            ) -> AppResult<Vec<StoredAgentRecord>> {
                let rows = sqlx::query(LIST_AGENT_RECORDS_SQL)
                    .bind(tenant_id)
                    .bind($ids::bind(user_id))
                    .bind(state.as_str())
                    .bind(bound_page(limit))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("list_agent_records: {e}")))?;
                rows.iter().map(agent_record_from_row).collect()
            }

            async fn list_confirmed_agent_records(
                &self,
                tenant_id: &str,
                user_id: Uuid,
                stream: &str,
                since: Option<Timestamp>,
                limit: u32,
            ) -> AppResult<Vec<StoredAgentRecord>> {
                let rows = sqlx::query(LIST_CONFIRMED_AGENT_RECORDS_SQL)
                    .bind(tenant_id)
                    .bind($ids::bind(user_id))
                    .bind(stream)
                    .bind(since)
                    .bind(bound_page(limit))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("list_confirmed_agent_records: {e}"))
                    })?;
                rows.iter().map(agent_record_from_row).collect()
            }

            async fn decide_agent_records(
                &self,
                tenant_id: &str,
                user_id: Uuid,
                ids: &[String],
                decision: AgentReviewState,
                now: Timestamp,
            ) -> AppResult<Vec<String>> {
                let mut decided = Vec::new();
                for id in ids {
                    let done = sqlx::query(DECIDE_AGENT_RECORD_SQL)
                        .bind(tenant_id)
                        .bind($ids::bind(user_id))
                        .bind(id)
                        .bind(decision.as_str())
                        .bind(now)
                        .execute(self.pool())
                        .await
                        .map_err(|e| AppError::database(format!("decide_agent_records: {e}")))?;
                    if done.rows_affected() > 0 {
                        decided.push(id.clone());
                    }
                }
                Ok(decided)
            }

            async fn list_unlogged_agent_records(
                &self,
                limit: u32,
            ) -> AppResult<Vec<AgentRecordOutboxRow>> {
                let rows = sqlx::query(LIST_UNLOGGED_AGENT_RECORDS_SQL)
                    .bind(bound_page(limit))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("list_unlogged_agent_records: {e}")))?;
                rows.iter()
                    .map(|row| {
                        let logged: Option<Timestamp> =
                            row.try_get("ingest_logged_at").map_err(agent_column)?;
                        Ok(AgentRecordOutboxRow {
                            tenant_id: row.try_get("tenant_id").map_err(agent_column)?,
                            user_id: row.try_get("user_id").map_err(agent_column)?,
                            id: row.try_get("id").map_err(agent_column)?,
                            fields: row.try_get("fields").map_err(agent_column)?,
                            provenance: row.try_get("provenance").map_err(agent_column)?,
                            review_state: row.try_get("review_state").map_err(agent_column)?,
                            ingest_logged: logged.is_some(),
                        })
                    })
                    .collect()
            }

            async fn mark_agent_ingest_logged(
                &self,
                tenant_id: &str,
                user_id: &str,
                id: &str,
                at: Timestamp,
            ) -> AppResult<()> {
                sqlx::query(MARK_AGENT_INGEST_LOGGED_SQL)
                    .bind(tenant_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(id)
                    .bind(at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("mark_agent_ingest_logged: {e}")))?;
                Ok(())
            }

            async fn mark_agent_review_logged(
                &self,
                tenant_id: &str,
                user_id: &str,
                id: &str,
                at: Timestamp,
            ) -> AppResult<()> {
                sqlx::query(MARK_AGENT_REVIEW_LOGGED_SQL)
                    .bind(tenant_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(id)
                    .bind(at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("mark_agent_review_logged: {e}")))?;
                Ok(())
            }

            async fn record_agent_log_failure(
                &self,
                tenant_id: &str,
                user_id: &str,
                id: &str,
                max_attempts: u32,
                at: Timestamp,
            ) -> AppResult<Option<u32>> {
                let attempts = sqlx::query_scalar::<_, i32>(RECORD_AGENT_LOG_FAILURE_SQL)
                    .bind(tenant_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(id)
                    .bind(i32::try_from(max_attempts).unwrap_or(i32::MAX))
                    .bind(at)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("record_agent_log_failure: {e}")))?;
                Ok(attempts.map(|n| u32::try_from(n.max(0)).unwrap_or(0)))
            }

            async fn list_unlogged_clinical_reviews(
                &self,
                limit: u32,
            ) -> AppResult<Vec<ClinicalReviewOutboxRow>> {
                let column = |e: sqlx::Error| {
                    AppError::database(format!("Invalid clinical_records column: {e}"))
                };
                let rows = sqlx::query(LIST_UNLOGGED_CLINICAL_REVIEWS_SQL)
                    .bind(bound_page(limit))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("list_unlogged_clinical_reviews: {e}"))
                    })?;
                rows.iter()
                    .map(|row| {
                        Ok(ClinicalReviewOutboxRow {
                            tenant_id: row.try_get("tenant_id").map_err(column)?,
                            user_id: row.try_get("user_id").map_err(column)?,
                            id: row.try_get("id").map_err(column)?,
                            provider: row.try_get("provider").map_err(column)?,
                            record_id: row.try_get("record_id").map_err(column)?,
                            review_decision: row.try_get("review_decision").map_err(column)?,
                        })
                    })
                    .collect()
            }

            async fn mark_clinical_review_logged(
                &self,
                tenant_id: &str,
                user_id: &str,
                id: &str,
                at: Timestamp,
            ) -> AppResult<()> {
                sqlx::query(MARK_CLINICAL_REVIEW_LOGGED_SQL)
                    .bind(tenant_id)
                    .bind(user_id)
                    .bind(id)
                    .bind(at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("mark_clinical_review_logged: {e}")))?;
                Ok(())
            }
        }
    };
}
pub(crate) use impl_agent_written_record_repository;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_reads_back_as_the_migration_checks_it() {
        for state in [
            AgentReviewState::Pending,
            AgentReviewState::Confirmed,
            AgentReviewState::Rejected,
        ] {
            assert_eq!(
                AgentReviewState::parse(state.as_str()),
                Some(state),
                "bug: {state:?} does not read back as itself"
            );
        }
        assert_eq!(
            AgentReviewState::parse("none"),
            None,
            "bug: an unknown state was read"
        );
    }

    #[test]
    fn a_page_is_kept_within_one_and_the_cap() {
        assert_eq!(bound_page(0), 1, "bug: a zero page was not raised to one");
        assert_eq!(bound_page(50), 50, "bug: a page within the cap was changed");
        assert_eq!(
            bound_page(u32::MAX),
            i64::from(MAX_AGENT_RECORDS_PAGE),
            "bug: a page over the cap was not cut to it"
        );
    }
}
