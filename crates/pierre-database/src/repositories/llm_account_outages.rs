// ABOUTME: Repository trait for LLM account outages — which accounts are out now, and when each came back
// ABOUTME: One SQL body for both backends; a partial unique index keeps one open outage per account

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::llm_account::LlmAccountOutage;

/// The outages of the platform's LLM accounts.
///
/// The rows are global: the accounts are the platform's own, so no statement
/// here carries a `tenant_id`.
#[async_trait]
pub trait LlmAccountOutageRepository: Send + Sync {
    /// Every account that is out now.
    async fn open_llm_account_outages(&self) -> AppResult<Vec<LlmAccountOutage>>;

    /// Record that an account refused. Returns whether this opened an outage;
    /// an account already out keeps its `emptied_at_ms` and takes the rest.
    async fn note_llm_account_empty(&self, outage: &LlmAccountOutage) -> AppResult<bool>;

    /// Close `account`'s open outage at `recovered_at_ms`, for an answer to a
    /// call that began at `asked_at_ms`, and return it. `None` when it had
    /// none, another instance having closed it first, or when the account
    /// refused after that call began.
    async fn note_llm_account_recovered(
        &self,
        account: &str,
        recovered_at_ms: i64,
        asked_at_ms: i64,
    ) -> AppResult<Option<LlmAccountOutage>>;
}

pub(crate) const OPEN_OUTAGES_SQL: &str =
    "SELECT account, provider, reason, emptied_at_ms, last_refused_at_ms, \
     resets_at_ms, next_check_at_ms \
     FROM llm_account_outages WHERE recovered_at_ms IS NULL";

/// The returned id is the one inserted only when the insert won: an account
/// already out returns its open row's own id. The last refusal only moves
/// forward: instances save beside their turns, so an older one can land last.
pub(crate) const NOTE_EMPTY_SQL: &str = "INSERT INTO llm_account_outages \
     (id, account, provider, reason, emptied_at_ms, last_refused_at_ms, resets_at_ms, \
     next_check_at_ms) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
     ON CONFLICT(account) WHERE recovered_at_ms IS NULL DO UPDATE SET \
     provider = excluded.provider, reason = excluded.reason, \
     last_refused_at_ms = CASE \
     WHEN excluded.last_refused_at_ms > llm_account_outages.last_refused_at_ms \
     THEN excluded.last_refused_at_ms ELSE llm_account_outages.last_refused_at_ms END, \
     resets_at_ms = excluded.resets_at_ms, next_check_at_ms = excluded.next_check_at_ms \
     RETURNING id";

pub(crate) const NOTE_RECOVERED_SQL: &str = "UPDATE llm_account_outages SET recovered_at_ms = $2 \
     WHERE account = $1 AND recovered_at_ms IS NULL AND last_refused_at_ms <= $3 \
     RETURNING account, provider, reason, emptied_at_ms, last_refused_at_ms, resets_at_ms, \
     next_check_at_ms";

pub(crate) fn outage_from_row<R>(row: &R) -> AppResult<LlmAccountOutage>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    i64: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Option<i64>: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let failed = |e: sqlx::Error| AppError::database(format!("llm_account_outages row: {e}"));
    Ok(LlmAccountOutage {
        account: row.try_get("account").map_err(failed)?,
        provider: row.try_get("provider").map_err(failed)?,
        reason: row.try_get("reason").map_err(failed)?,
        emptied_at_ms: row.try_get("emptied_at_ms").map_err(failed)?,
        last_refused_at_ms: row.try_get("last_refused_at_ms").map_err(failed)?,
        resets_at_ms: row.try_get("resets_at_ms").map_err(failed)?,
        next_check_at_ms: row.try_get("next_check_at_ms").map_err(failed)?,
    })
}

/// Emit the whole [`LlmAccountOutageRepository`] implementation for one
/// backend type. The body names its consts, helpers and types unqualified, so
/// the invoking shell must `use` every one of them.
macro_rules! impl_llm_account_outage_repository {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl LlmAccountOutageRepository for $ty {
            async fn open_llm_account_outages(&self) -> AppResult<Vec<LlmAccountOutage>> {
                let rows = sqlx::query(OPEN_OUTAGES_SQL)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read LLM account outages: {e}"))
                    })?;
                rows.iter().map(outage_from_row).collect()
            }

            async fn note_llm_account_empty(&self, outage: &LlmAccountOutage) -> AppResult<bool> {
                let id = uuid::Uuid::new_v4().to_string();
                let stored: String = sqlx::query_scalar(NOTE_EMPTY_SQL)
                    .bind(&id)
                    .bind(&outage.account)
                    .bind(&outage.provider)
                    .bind(&outage.reason)
                    .bind(outage.emptied_at_ms)
                    .bind(outage.last_refused_at_ms)
                    .bind(outage.resets_at_ms)
                    .bind(outage.next_check_at_ms)
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to record an empty LLM account: {e}"))
                    })?;
                Ok(stored == id)
            }

            async fn note_llm_account_recovered(
                &self,
                account: &str,
                recovered_at_ms: i64,
                asked_at_ms: i64,
            ) -> AppResult<Option<LlmAccountOutage>> {
                let row = sqlx::query(NOTE_RECOVERED_SQL)
                    .bind(account)
                    .bind(recovered_at_ms)
                    .bind(asked_at_ms)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to close an LLM account outage: {e}"))
                    })?;
                row.as_ref().map(outage_from_row).transpose()
            }
        }
    };
}
pub(crate) use impl_llm_account_outage_repository;
