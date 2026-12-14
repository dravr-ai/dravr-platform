// ABOUTME: Shared statements, row decode and body for the llm_usage table both backends serve
// ABOUTME: One SQL text per operation; each backend shell supplies the turn_id codec and its spelling of a row's UTC day
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! LLM usage, written once.
//!
//! An `llm_usage` row is one LLM call: its tokens, cost and the tools it
//! invoked, attributed to a tenant, a user and a conversation turn. Every
//! id but `turn_id` is `TEXT` on both backends and binds as the text the
//! caller holds; `turn_id` is a `uuid` column on Postgres and `TEXT` on
//! `SQLite`, so the shell hands the body its [`uuid_columns`](super::uuid_columns)
//! codec. `created_at` is `TIMESTAMPTZ` on Postgres and RFC 3339 text on
//! `SQLite`; it binds as [`Timestamp`] on both (sqlx-sqlite writes the
//! bytes `to_rfc3339()` produces), reads back as one, and the record renders
//! it `to_rfc3339()` — the form [`insert_llm_usage`] itself returns, so a row
//! reads back as it was returned at insert. `call_sequence` is `INTEGER` on
//! Postgres, so it binds and reads as `i32` on both.
//!
//! Two things differ per engine. Sums and averages: Postgres sums a `BIGINT`
//! column as `NUMERIC` and averages an integer one likewise, which sqlx will
//! not decode as `i64` or `f64`, so every aggregate is cast in the statement
//! — `CAST(.. AS BIGINT)` and `CAST(.. AS DOUBLE PRECISION)` are spelled the
//! same on both. And the UTC calendar day of a row, which the daily series
//! groups by: `DATE(created_at)` on `SQLite`, whose stored text is already
//! UTC, and `TO_CHAR(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD')` on
//! Postgres; the shell passes that spelling as the `day` literal.
//!
//! The `since` a caller hands the aggregate reads is parsed here, once, and
//! bound as a [`Timestamp`] on both — see [`since_bound`].
//!
//! [`insert_llm_usage`]: super::LlmUsageRepository::insert_llm_usage

use std::fmt::Display;

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::usage::{LlmUsageAggregateRow, LlmUsageDailyRow, OutsideReadKind};
use pierre_core::models::TURN_SUMMARY_CALL_TYPE;

use super::LlmUsagePromptBand;

/// Allowed grouping dimensions for LLM consumption aggregation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmUsageGroupBy {
    /// Group by provider name
    Provider,
    /// Group by model identifier
    Model,
    /// Group by call type
    CallType,
}

impl LlmUsageGroupBy {
    /// Parse from query string parameter
    #[must_use]
    pub fn from_str_param(s: &str) -> Option<Self> {
        match s {
            "provider" => Some(Self::Provider),
            "model" => Some(Self::Model),
            "call_type" => Some(Self::CallType),
            _ => None,
        }
    }
}

/// The lower bound of an aggregate read, as the instant it names.
///
/// Callers spell it two ways: RFC 3339 (`to_rfc3339()` from the admin and
/// web-admin handlers) and a bare `YYYY-MM-DD` (the dashboard's window
/// start), which is midnight UTC of that day. Bound as a [`Timestamp`]
/// the compare is an instant on both engines; handed to the statement as
/// text it was a `::timestamptz` cast on Postgres and a lexical compare on
/// `SQLite`, where a `since` in any other shape matched everything or
/// nothing without a word.
///
/// # Errors
/// Returns an invalid-input error when the text is neither form.
pub fn since_bound(since: &str) -> AppResult<Timestamp> {
    if let Ok(instant) = Timestamp::parse_from_rfc3339(since) {
        return Ok(instant);
    }
    let day = CivilDate::parse_from_str(since, "%Y-%m-%d").map_err(|e| {
        AppError::invalid_input(format!(
            "since must be RFC 3339 or YYYY-MM-DD, got {since:?}: {e}"
        ))
    })?;
    day.at_midnight().and_utc().map_err(|e| {
        AppError::invalid_input(format!(
            "since must be RFC 3339 or YYYY-MM-DD, got {since:?}: {e}"
        ))
    })
}

/// The columns [`impl_llm_usage_repository!`]'s record parser reads, in
/// the order the insert writes them.
macro_rules! llm_usage_columns {
    () => {
        "id, tenant_id, user_id, conversation_id, turn_id, provider, model, \
         prompt_tokens, completion_tokens, total_tokens, cached_tokens, cached_write_tokens, \
         reasoning_tokens, call_type, tool_calls_count, tools_called, execution_time_ms, \
         cost_usd, call_sequence, created_at, cached_write_1h_tokens"
    };
}

/// The columns a read of whole rows selects: [`llm_usage_columns!`] and the
/// `outcome` of a row written for an outside caller's read (carnet#1543),
/// which the insert of an LLM call leaves NULL.
macro_rules! llm_usage_read_columns {
    () => {
        concat!(llm_usage_columns!(), ", outcome")
    };
}

/// The columns every insert writes after [`llm_usage_columns!`]: who the row
/// is charged to and why (carnet#2025), from the row's
/// [`UsageAttribution`](pierre_core::models::UsageAttribution).
macro_rules! llm_usage_attribution_columns {
    () => {
        ", origin, purpose, payer_user_id, byo_key"
    };
}

/// One LLM call, with its attribution as `$22`..`$25`.
pub(crate) const INSERT_LLM_USAGE_SQL: &str = concat!(
    "INSERT INTO llm_usage (",
    llm_usage_columns!(),
    llm_usage_attribution_columns!(),
    ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25)"
);

/// An outside caller's read (a direct tool call, an agent turn's summary),
/// with what it read and through what (carnet#1543): [`INSERT_LLM_USAGE_SQL`]'s
/// columns and attribution, then the five the owner feed reads and the read's
/// outcome.
pub(crate) const INSERT_DELEGATED_USAGE_SQL: &str = concat!(
    "INSERT INTO llm_usage (",
    llm_usage_columns!(),
    llm_usage_attribution_columns!(),
    ", subject_user_id, client_id, credential_kind, transport, impersonator_user_id, outcome",
    ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31)"
);

/// The athlete's own data read by outside callers under one tenant since `$4`,
/// newest first: their direct tool calls (`$3`) and the agent turns they drove
/// (`$7`) whose subject is the caller and whose outcome is `$6` (a result: a
/// call that failed served nothing). Only rows written with a subject carry
/// one, so a first-party turn's summary row is never among them.
pub(crate) const LIST_OUTSIDE_READS_SQL: &str =
    "SELECT created_at, call_type, model, tools_called, client_id, credential_kind, \
     transport, impersonator_user_id FROM llm_usage \
     WHERE tenant_id = $1 AND user_id = $2 AND subject_user_id = $2 \
       AND (call_type = $3 OR call_type = $7) \
       AND created_at >= $4 AND outcome = $6 \
     ORDER BY created_at DESC LIMIT $5";

/// The kind of read an outside-read row is, from its `call_type`, with the
/// tool it names: an agent turn's row names none, its `model` being no tool.
pub(crate) fn outside_read_kind(
    call_type: &str,
    model: String,
) -> (OutsideReadKind, Option<String>) {
    if call_type == TURN_SUMMARY_CALL_TYPE {
        (OutsideReadKind::AgentTurn, None)
    } else {
        (OutsideReadKind::ToolCall, Some(model))
    }
}

/// The token sums every aggregate projects. Postgres sums a `BIGINT` as
/// `NUMERIC`; the cast reads as `i64` on both.
macro_rules! llm_usage_token_sums {
    () => {
        "CAST(COALESCE(SUM(prompt_tokens), 0) AS BIGINT) AS prompt_tokens, \
         CAST(COALESCE(SUM(completion_tokens), 0) AS BIGINT) AS completion_tokens, \
         CAST(COALESCE(SUM(cached_tokens), 0) AS BIGINT) AS cached_tokens, \
         CAST(COALESCE(SUM(cached_write_tokens), 0) AS BIGINT) AS cached_write_tokens, \
         CAST(COALESCE(SUM(cached_write_1h_tokens), 0) AS BIGINT) AS cached_write_1h_tokens, \
         CAST(COALESCE(SUM(reasoning_tokens), 0) AS BIGINT) AS reasoning_tokens, \
         CAST(COUNT(*) AS BIGINT) AS calls"
    };
}
pub(crate) use llm_usage_token_sums;

/// Totals per `(provider, model, call_type)` for one scope since `$2`,
/// heaviest first; turn-summary rows and direct tool rows ($3 and $4) are no LLM
/// call and carry no tokens, so they are left out and do not inflate `calls`.
/// `$scope` is the predicate on `$1` that picks the rows: a tenant or every
/// tenant, or a user.
macro_rules! llm_usage_aggregates_sql {
    ($scope:literal) => {
        concat!(
            "SELECT provider, model, call_type, \
                    CAST(COALESCE(SUM(total_tokens), 0) AS BIGINT) AS total_tokens, ",
            llm_usage_token_sums!(),
            " FROM llm_usage \
              WHERE ",
            $scope,
            " AND created_at >= $2 AND call_type != $3 AND call_type != $4 \
              GROUP BY provider, model, call_type \
              ORDER BY total_tokens DESC"
        )
    };
}

/// A tenant's totals per `(provider, model, call_type)` since `$2`; every
/// tenant's when `$1` binds `NULL`, the platform-wide path.
pub(crate) const LLM_USAGE_AGGREGATES_SQL: &str =
    llm_usage_aggregates_sql!("($1 IS NULL OR tenant_id = $1)");

/// A user's totals per `(provider, model, call_type)` since `$2`.
pub(crate) const LLM_USAGE_AGGREGATES_BY_USER_SQL: &str = llm_usage_aggregates_sql!("user_id = $1");

/// Totals per UTC calendar day for one scope since `$2`, oldest first, with
/// the same exclusions as the aggregates. `$day` is the
/// engine's spelling of a row's UTC day as `YYYY-MM-DD` text; `$scope` is the
/// predicate on `$1`, as in [`llm_usage_aggregates_sql`]. Postgres averages an
/// integer column as `NUMERIC`, so the average is cast to a double on both.
macro_rules! llm_usage_daily_series_sql {
    ($day:literal, $scope:literal) => {
        concat!(
            "SELECT ",
            $day,
            " AS date, \
                    CAST(COALESCE(SUM(total_tokens), 0) AS BIGINT) AS tokens, ",
            llm_usage_token_sums!(),
            ", CAST(AVG(execution_time_ms) AS DOUBLE PRECISION) AS avg_exec_ms \
              FROM llm_usage \
              WHERE ",
            $scope,
            " AND created_at >= $2 AND call_type != $3 AND call_type != $4 \
              GROUP BY ",
            $day,
            " ORDER BY date ASC"
        )
    };
}
pub(crate) use llm_usage_daily_series_sql;

/// The most recent `$4` LLM calls of tenant `$1`, or of every tenant when it
/// binds `NULL`, newest first, leaving out the turn-summary and direct tool rows
/// ($2 and $3), which are no LLM call.
pub(crate) const RECENT_LLM_CALLS_SQL: &str = concat!(
    "SELECT ",
    llm_usage_read_columns!(),
    " FROM llm_usage WHERE ($1 IS NULL OR tenant_id = $1) \
      AND call_type != $2 AND call_type != $3 \
      ORDER BY created_at DESC LIMIT $4"
);

/// [`RECENT_LLM_CALLS_SQL`] for the calls made in `[$2, $3)`, newest first, of
/// tenant `$1` or of every tenant when it binds `NULL`: one month of the
/// billing export. The bounds bind as instants, as [`since_bound`] explains.
pub(crate) const LLM_CALLS_BETWEEN_SQL: &str = concat!(
    "SELECT ",
    llm_usage_read_columns!(),
    " FROM llm_usage WHERE ($1 IS NULL OR tenant_id = $1) \
      AND created_at >= $2 AND created_at < $3 \
      AND call_type != $4 AND call_type != $5 \
      ORDER BY created_at DESC LIMIT $6"
);

/// Calls since `$2` that invoked at least one tool, of tenant `$1` or of every
/// tenant when it binds `NULL`, newest first. Per-tool aggregation happens in
/// the handler, so no JSON SQL. A turn-summary row (`$3`) repeats the tools its
/// turn's LLM calls already name, so it is left out rather than counted twice.
pub(crate) const TOOL_CALLS_SINCE_SQL: &str = concat!(
    "SELECT ",
    llm_usage_read_columns!(),
    " FROM llm_usage \
      WHERE ($1 IS NULL OR tenant_id = $1) AND created_at >= $2 AND tools_called <> '[]' \
        AND call_type != $3 \
      ORDER BY created_at DESC"
);

/// Every call of one conversation turn, in the order the turn made them; a
/// row backfilled without a sequence sorts last.
pub(crate) const LLM_USAGE_BY_TURN_SQL: &str = concat!(
    "SELECT ",
    llm_usage_read_columns!(),
    " FROM llm_usage WHERE turn_id = $1 \
      ORDER BY call_sequence ASC NULLS LAST, created_at ASC"
);

/// The newest `$4` calls of conversation `$3` that user `$2` made under tenant
/// `$1` and whose provider reported a prompt-cache split — a read or a write —
/// newest first. A call reported without one says nothing about what the
/// provider holds cached, so it is left out.
pub(crate) const CACHED_CONVERSATION_CALLS_SQL: &str = concat!(
    "SELECT ",
    llm_usage_read_columns!(),
    " FROM llm_usage \
      WHERE tenant_id = $1 AND user_id = $2 AND conversation_id = $3 \
        AND (cached_tokens > 0 OR cached_write_tokens > 0) \
      ORDER BY created_at DESC, call_sequence DESC NULLS LAST LIMIT $4"
);

/// The calls behind one aggregate row, summed per side of a prompt-size
/// threshold, for a model whose price depends on each call's own prompt.
///
/// `$1` and `$2` are the scope: a tenant and a user, each `NULL` for "any", so
/// one statement serves every [`LlmUsageScope`](super::LlmUsageScope). `$3` is
/// the largest prompt that still bills on the base card; `long_prompt` is 1 for
/// the calls above it. The band is computed in a subquery so both engines group
/// by the same column rather than by a repeated expression.
pub(crate) const LLM_USAGE_PROMPT_BANDS_SQL: &str = concat!(
    "SELECT provider, model, call_type, long_prompt, \
            CAST(COALESCE(SUM(total_tokens), 0) AS BIGINT) AS total_tokens, ",
    llm_usage_token_sums!(),
    " FROM (SELECT provider, model, call_type, total_tokens, prompt_tokens, \
                   completion_tokens, cached_tokens, cached_write_tokens, \
                   cached_write_1h_tokens, reasoning_tokens, \
                   CAST(CASE WHEN prompt_tokens > $3 THEN 1 ELSE 0 END AS BIGINT) AS long_prompt \
            FROM llm_usage \
            WHERE ($1 IS NULL OR tenant_id = $1) AND ($2 IS NULL OR user_id = $2) \
              AND created_at >= $4 AND provider = $5 AND model = $6 AND call_type = $7) banded \
      GROUP BY provider, model, call_type, long_prompt"
);

/// What the calls user `$1` asked for since `$2` cost the platform, in US
/// dollars: the rows the user made whose origin is their own request (`$3`
/// athlete, `$4` coach), whoever's seat pays for them, leaving out the calls
/// that ran on the user's or tenant's own provider key (`byo_key` = `$5`,
/// bound true), which the platform did not pay for. The platform's own posts
/// and background work are not the user's asking, so they count for no one.
/// Turn-summary and direct tool rows carry a zero cost, so they add nothing.
///
/// Scoped by the user, not by `tenant_id`: the alpha cohort is a property of
/// the person in every tenant they belong to, so the fair-use ceiling it
/// reads counts their requests across all of them. The sum only gates that
/// user's own requests; the admin log line at the ceiling is its only
/// other reader.
pub(crate) const REQUESTED_COST_SINCE_SQL: &str =
    "SELECT CAST(COALESCE(SUM(cost_usd), 0) AS DOUBLE PRECISION) AS cost_usd \
     FROM llm_usage \
     WHERE user_id = $1 AND created_at >= $2 AND origin IN ($3, $4) \
       AND (byo_key IS NULL OR byo_key <> $5)";

/// The error a column that will not decode surfaces as, named after the
/// column so a corrupt row is locatable from the message.
pub(crate) fn llm_usage_column_error(col: &str, e: impl Display) -> AppError {
    AppError::database(format!("llm_usage column {col}: {e}"))
}

/// One row of [`LLM_USAGE_AGGREGATES_SQL`] or its per-user twin.
///
/// # Errors
/// Returns a database error naming the first column that cannot be decoded.
pub(crate) fn aggregate_from_row<R>(row: &R) -> AppResult<LlmUsageAggregateRow>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    i64: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let text = |col: &str| -> AppResult<String> {
        row.try_get(col).map_err(|e| llm_usage_column_error(col, e))
    };
    let count = |col: &str| -> AppResult<i64> {
        row.try_get(col).map_err(|e| llm_usage_column_error(col, e))
    };
    Ok(LlmUsageAggregateRow {
        provider: text("provider")?,
        model: text("model")?,
        call_type: text("call_type")?,
        total_tokens: count("total_tokens")?,
        prompt_tokens: count("prompt_tokens")?,
        completion_tokens: count("completion_tokens")?,
        cached_tokens: count("cached_tokens")?,
        cached_write_tokens: count("cached_write_tokens")?,
        cached_write_1h_tokens: count("cached_write_1h_tokens")?,
        reasoning_tokens: count("reasoning_tokens")?,
        calls: count("calls")?,
    })
}

/// One row of [`LLM_USAGE_PROMPT_BANDS_SQL`].
///
/// # Errors
/// Returns a database error naming the first column that cannot be decoded.
pub(crate) fn prompt_band_from_row<R>(row: &R) -> AppResult<LlmUsagePromptBand>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    i64: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let long_prompt: i64 = row
        .try_get("long_prompt")
        .map_err(|e| llm_usage_column_error("long_prompt", e))?;
    Ok(LlmUsagePromptBand {
        long_prompt: long_prompt != 0,
        totals: aggregate_from_row(row)?,
    })
}

/// One row of [`llm_usage_daily_series_sql!`]. A day whose calls all lack an
/// execution time averages as zero.
///
/// # Errors
/// Returns a database error naming the first column that cannot be decoded.
pub(crate) fn daily_from_row<R>(row: &R) -> AppResult<LlmUsageDailyRow>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    i64: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Option<f64>: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let count = |col: &str| -> AppResult<i64> {
        row.try_get(col).map_err(|e| llm_usage_column_error(col, e))
    };
    let avg_exec_ms: Option<f64> = row
        .try_get("avg_exec_ms")
        .map_err(|e| llm_usage_column_error("avg_exec_ms", e))?;
    Ok(LlmUsageDailyRow {
        date: row
            .try_get("date")
            .map_err(|e| llm_usage_column_error("date", e))?,
        tokens: count("tokens")?,
        prompt_tokens: count("prompt_tokens")?,
        completion_tokens: count("completion_tokens")?,
        cached_tokens: count("cached_tokens")?,
        cached_write_tokens: count("cached_write_tokens")?,
        cached_write_1h_tokens: count("cached_write_1h_tokens")?,
        reasoning_tokens: count("reasoning_tokens")?,
        calls: count("calls")?,
        avg_execution_time_ms: avg_exec_ms.unwrap_or(0.0),
    })
}

/// The instant a usage row is stamped with: now, at the microsecond
/// precision `TIMESTAMPTZ` holds.
///
/// A `Timestamp` carries nanoseconds on Linux and Postgres keeps six
/// digits, so a record returned with the untruncated instant would not
/// match the row it reads back as; `SQLite` stores the text whole and is
/// truncated the same so both engines agree.
#[must_use]
pub fn recorded_at() -> Timestamp {
    Timestamp::now().trunc_subsecs(6)
}

/// A call's position in its turn as the `INTEGER` column holds it; a value
/// past `i32::MAX` saturates rather than refusing the usage row.
#[must_use]
pub fn call_sequence_column(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// Emit the whole [`LlmUsageRepository`](super::LlmUsageRepository)
/// implementation for one backend type.
///
/// The body is written once here; each backend's shell invokes it with its
/// own type, its driver's row type, its uuid codec from
/// [`super::uuid_columns`] for `turn_id`, and the one spelling only it
/// knows: a row's UTC calendar day as text (`day`). The record parser is
/// emitted inside the macro because the `turn_id` read is what differs per
/// driver; sqlx resolves the driver from `self.pool()` per expansion.
///
/// The body names its consts, helpers and types unqualified, so the
/// invoking shell must `use` every one of them.
macro_rules! impl_llm_usage_repository {
    ($ty:ty, $row:ty, $ids:ident, day = $day:literal) => {
        /// One [`llm_usage_read_columns!`] row as the record the API carries.
        fn llm_usage_record_from_row(row: &$row) -> AppResult<LlmUsageRecord> {
            let text = |col: &str| -> AppResult<String> {
                row.try_get(col).map_err(|e| llm_usage_column_error(col, e))
            };
            let count = |col: &str| -> AppResult<i64> {
                row.try_get(col).map_err(|e| llm_usage_column_error(col, e))
            };
            let created_at: Timestamp = row
                .try_get("created_at")
                .map_err(|e| llm_usage_column_error("created_at", e))?;
            let call_sequence: Option<i32> = row
                .try_get("call_sequence")
                .map_err(|e| llm_usage_column_error("call_sequence", e))?;
            Ok(LlmUsageRecord {
                id: text("id")?,
                tenant_id: text("tenant_id")?,
                user_id: text("user_id")?,
                conversation_id: row
                    .try_get("conversation_id")
                    .map_err(|e| llm_usage_column_error("conversation_id", e))?,
                turn_id: ConversationTurnId::from_uuid($ids::read(row, "turn_id")?),
                provider: text("provider")?,
                model: text("model")?,
                prompt_tokens: count("prompt_tokens")?,
                completion_tokens: count("completion_tokens")?,
                total_tokens: count("total_tokens")?,
                cached_tokens: count("cached_tokens")?,
                cached_write_tokens: count("cached_write_tokens")?,
                cached_write_1h_tokens: count("cached_write_1h_tokens")?,
                reasoning_tokens: count("reasoning_tokens")?,
                call_type: text("call_type")?,
                tool_calls_count: count("tool_calls_count")?,
                tools_called: text("tools_called")?,
                execution_time_ms: row
                    .try_get("execution_time_ms")
                    .map_err(|e| llm_usage_column_error("execution_time_ms", e))?,
                cost_usd: row
                    .try_get("cost_usd")
                    .map_err(|e| llm_usage_column_error("cost_usd", e))?,
                call_sequence: call_sequence.map(i64::from),
                created_at: created_at.to_rfc3339(),
                outcome: row
                    .try_get("outcome")
                    .map_err(|e| llm_usage_column_error("outcome", e))?,
            })
        }

        #[async_trait::async_trait]
        impl LlmUsageRepository for $ty {
            async fn insert_llm_usage(
                &self,
                params: &InsertLlmUsage<'_>,
            ) -> AppResult<LlmUsageRecord> {
                let id = Uuid::new_v4().to_string();
                let now = recorded_at();

                sqlx::query(INSERT_LLM_USAGE_SQL)
                    .bind(&id)
                    .bind(params.tenant_id)
                    .bind(params.user_id)
                    .bind(params.conversation_id)
                    .bind($ids::bind(params.turn_id.as_uuid()))
                    .bind(params.provider)
                    .bind(params.model)
                    .bind(params.prompt_tokens)
                    .bind(params.completion_tokens)
                    .bind(params.total_tokens)
                    .bind(params.cached_tokens)
                    .bind(params.cached_write_tokens)
                    .bind(params.reasoning_tokens)
                    .bind(params.call_type)
                    .bind(params.tool_calls_count)
                    .bind(params.tools_called)
                    .bind(params.execution_time_ms)
                    .bind(params.cost_usd)
                    .bind(params.call_sequence.map(call_sequence_column))
                    .bind(now)
                    .bind(params.cached_write_1h_tokens)
                    .bind(params.attribution.origin.as_str())
                    .bind(params.attribution.purpose)
                    .bind(
                        params
                            .attribution
                            .payer_user_id
                            .map(|payer| payer.to_string()),
                    )
                    .bind(params.attribution.byo_key)
                    .execute(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("Failed to insert LLM usage: {e}")))?;

                Ok(LlmUsageRecord {
                    id,
                    tenant_id: params.tenant_id.to_owned(),
                    user_id: params.user_id.to_owned(),
                    conversation_id: params.conversation_id.map(ToOwned::to_owned),
                    turn_id: params.turn_id,
                    provider: params.provider.to_owned(),
                    model: params.model.to_owned(),
                    prompt_tokens: params.prompt_tokens,
                    completion_tokens: params.completion_tokens,
                    total_tokens: params.total_tokens,
                    cached_tokens: params.cached_tokens,
                    cached_write_tokens: params.cached_write_tokens,
                    cached_write_1h_tokens: params.cached_write_1h_tokens,
                    reasoning_tokens: params.reasoning_tokens,
                    call_type: params.call_type.to_owned(),
                    tool_calls_count: params.tool_calls_count,
                    tools_called: params.tools_called.to_owned(),
                    execution_time_ms: params.execution_time_ms,
                    cost_usd: params.cost_usd,
                    call_sequence: params
                        .call_sequence
                        .map(|v| i64::from(call_sequence_column(v))),
                    created_at: now.to_rfc3339(),
                    outcome: None,
                })
            }

            async fn insert_delegated_usage(
                &self,
                params: &InsertLlmUsage<'_>,
                read: &DelegatedRead<'_>,
            ) -> AppResult<()> {
                sqlx::query(INSERT_DELEGATED_USAGE_SQL)
                    .bind(Uuid::new_v4().to_string())
                    .bind(params.tenant_id)
                    .bind(params.user_id)
                    .bind(params.conversation_id)
                    .bind($ids::bind(params.turn_id.as_uuid()))
                    .bind(params.provider)
                    .bind(params.model)
                    .bind(params.prompt_tokens)
                    .bind(params.completion_tokens)
                    .bind(params.total_tokens)
                    .bind(params.cached_tokens)
                    .bind(params.cached_write_tokens)
                    .bind(params.reasoning_tokens)
                    .bind(params.call_type)
                    .bind(params.tool_calls_count)
                    .bind(params.tools_called)
                    .bind(params.execution_time_ms)
                    .bind(params.cost_usd)
                    .bind(params.call_sequence.map(call_sequence_column))
                    .bind(recorded_at())
                    .bind(params.cached_write_1h_tokens)
                    .bind(params.attribution.origin.as_str())
                    .bind(params.attribution.purpose)
                    .bind(
                        params
                            .attribution
                            .payer_user_id
                            .map(|payer| payer.to_string()),
                    )
                    .bind(params.attribution.byo_key)
                    .bind(read.subject_user_id)
                    .bind(read.client_id)
                    .bind(read.credential)
                    .bind(read.transport)
                    .bind(read.impersonator_user_id)
                    .bind(read.outcome.as_str())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to insert an outside caller's read: {e}"
                        ))
                    })?;
                Ok(())
            }

            async fn list_outside_reads(
                &self,
                tenant_id: &str,
                user_id: &str,
                since: Timestamp,
                limit: u32,
            ) -> AppResult<Vec<OutsideRead>> {
                let error = |e: sqlx::Error| {
                    AppError::database(format!("Failed to list outside clients' reads: {e}"))
                };
                let rows = sqlx::query(LIST_OUTSIDE_READS_SQL)
                    .bind(tenant_id)
                    .bind(user_id)
                    .bind(DIRECT_TOOL_CALL_TYPE)
                    .bind(since)
                    .bind(i64::from(limit))
                    .bind(CallOutcome::Ok.as_str())
                    .bind(TURN_SUMMARY_CALL_TYPE)
                    .fetch_all(self.pool())
                    .await
                    .map_err(error)?;
                rows.iter()
                    .map(|row| {
                        let call_type: String = row.try_get("call_type").map_err(error)?;
                        let (kind, tool) =
                            outside_read_kind(&call_type, row.try_get("model").map_err(error)?);
                        let tools_called: String = row.try_get("tools_called").map_err(error)?;
                        Ok(OutsideRead {
                            read_at: row.try_get("created_at").map_err(error)?,
                            kind,
                            tool,
                            tools: serde_json::from_str(&tools_called).map_err(|e| {
                                AppError::database(format!(
                                    "An outside read's tools_called is not a JSON list of tool \
                                     names ({tools_called:?}): {e}"
                                ))
                            })?,
                            client_id: row.try_get("client_id").map_err(error)?,
                            credential: row.try_get("credential_kind").map_err(error)?,
                            transport: row.try_get("transport").map_err(error)?,
                            impersonator_user_id: row
                                .try_get("impersonator_user_id")
                                .map_err(error)?,
                        })
                    })
                    .collect()
            }

            async fn get_llm_usage_aggregates(
                &self,
                tenant_id: Option<&str>,
                since: &str,
            ) -> AppResult<Vec<LlmUsageAggregateRow>> {
                sqlx::query(LLM_USAGE_AGGREGATES_SQL)
                    .bind(tenant_id)
                    .bind(since_bound(since)?)
                    .bind(TURN_SUMMARY_CALL_TYPE)
                    .bind(DIRECT_TOOL_CALL_TYPE)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to query LLM usage aggregates: {e}"))
                    })?
                    .iter()
                    .map(aggregate_from_row)
                    .collect()
            }

            async fn get_llm_usage_daily_series(
                &self,
                tenant_id: Option<&str>,
                since: &str,
            ) -> AppResult<Vec<LlmUsageDailyRow>> {
                sqlx::query(llm_usage_daily_series_sql!(
                    $day,
                    "($1 IS NULL OR tenant_id = $1)"
                ))
                .bind(tenant_id)
                .bind(since_bound(since)?)
                .bind(TURN_SUMMARY_CALL_TYPE)
                .bind(DIRECT_TOOL_CALL_TYPE)
                .fetch_all(self.pool())
                .await
                .map_err(|e| {
                    AppError::database(format!("Failed to query LLM usage daily series: {e}"))
                })?
                .iter()
                .map(daily_from_row)
                .collect()
            }

            async fn get_llm_usage_aggregates_by_user(
                &self,
                user_id: &str,
                since: &str,
            ) -> AppResult<Vec<LlmUsageAggregateRow>> {
                sqlx::query(LLM_USAGE_AGGREGATES_BY_USER_SQL)
                    .bind(user_id)
                    .bind(since_bound(since)?)
                    .bind(TURN_SUMMARY_CALL_TYPE)
                    .bind(DIRECT_TOOL_CALL_TYPE)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to query LLM usage aggregates by user: {e}"
                        ))
                    })?
                    .iter()
                    .map(aggregate_from_row)
                    .collect()
            }

            async fn get_llm_usage_daily_series_by_user(
                &self,
                user_id: &str,
                since: &str,
            ) -> AppResult<Vec<LlmUsageDailyRow>> {
                sqlx::query(llm_usage_daily_series_sql!($day, "user_id = $1"))
                    .bind(user_id)
                    .bind(since_bound(since)?)
                    .bind(TURN_SUMMARY_CALL_TYPE)
                    .bind(DIRECT_TOOL_CALL_TYPE)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to query LLM usage daily series by user: {e}"
                        ))
                    })?
                    .iter()
                    .map(daily_from_row)
                    .collect()
            }

            async fn get_recent_llm_calls_admin(
                &self,
                tenant_id: Option<&str>,
                limit: i64,
            ) -> AppResult<Vec<LlmUsageRecord>> {
                sqlx::query(RECENT_LLM_CALLS_SQL)
                    .bind(tenant_id)
                    .bind(TURN_SUMMARY_CALL_TYPE)
                    .bind(DIRECT_TOOL_CALL_TYPE)
                    .bind(limit)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to query LLM usage rows: {e}"))
                    })?
                    .iter()
                    .map(llm_usage_record_from_row)
                    .collect()
            }

            async fn get_llm_calls_between(
                &self,
                tenant_id: Option<&str>,
                start: Timestamp,
                end: Timestamp,
                limit: i64,
            ) -> AppResult<Vec<LlmUsageRecord>> {
                sqlx::query(LLM_CALLS_BETWEEN_SQL)
                    .bind(tenant_id)
                    .bind(start)
                    .bind(end)
                    .bind(TURN_SUMMARY_CALL_TYPE)
                    .bind(DIRECT_TOOL_CALL_TYPE)
                    .bind(limit)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to query LLM usage rows: {e}"))
                    })?
                    .iter()
                    .map(llm_usage_record_from_row)
                    .collect()
            }

            async fn get_tool_calls_since(
                &self,
                tenant_id: Option<TenantId>,
                since: &str,
            ) -> AppResult<Vec<LlmUsageRecord>> {
                sqlx::query(TOOL_CALLS_SINCE_SQL)
                    .bind(tenant_id.map(|t| t.to_string()))
                    .bind(since_bound(since)?)
                    .bind(TURN_SUMMARY_CALL_TYPE)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to query LLM usage rows: {e}"))
                    })?
                    .iter()
                    .map(llm_usage_record_from_row)
                    .collect()
            }

            async fn get_llm_usage_prompt_bands_since(
                &self,
                scope: LlmUsageScope<'_>,
                group: &LlmUsageAggregateRow,
                since: &str,
                above_prompt_tokens: i64,
            ) -> AppResult<Vec<LlmUsagePromptBand>> {
                let (tenant_id, user_id) = scope.filters();
                sqlx::query(LLM_USAGE_PROMPT_BANDS_SQL)
                    .bind(tenant_id)
                    .bind(user_id)
                    .bind(above_prompt_tokens)
                    .bind(since_bound(since)?)
                    .bind(&group.provider)
                    .bind(&group.model)
                    .bind(&group.call_type)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to query LLM usage bands: {e}"))
                    })?
                    .iter()
                    .map(prompt_band_from_row)
                    .collect()
            }

            async fn sum_requested_cost_since(
                &self,
                user_id: Uuid,
                since: Timestamp,
            ) -> AppResult<f64> {
                let row = sqlx::query(REQUESTED_COST_SINCE_SQL)
                    .bind(user_id.to_string())
                    .bind(since)
                    .bind(UsageOrigin::Athlete.as_str())
                    .bind(UsageOrigin::Coach.as_str())
                    .bind(true)
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to sum a user's requested LLM cost: {e}"
                        ))
                    })?;
                row.try_get("cost_usd")
                    .map_err(|e| llm_usage_column_error("cost_usd", e))
            }

            async fn find_llm_usage_by_turn_id(
                &self,
                turn_id: ConversationTurnId,
            ) -> AppResult<Vec<LlmUsageRecord>> {
                sqlx::query(LLM_USAGE_BY_TURN_SQL)
                    .bind($ids::bind(turn_id.as_uuid()))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to query LLM usage rows: {e}"))
                    })?
                    .iter()
                    .map(llm_usage_record_from_row)
                    .collect()
            }

            async fn find_cached_calls_in_conversation(
                &self,
                tenant_id: &str,
                user_id: &str,
                conversation_id: &str,
                limit: i64,
            ) -> AppResult<Vec<LlmUsageRecord>> {
                sqlx::query(CACHED_CONVERSATION_CALLS_SQL)
                    .bind(tenant_id)
                    .bind(user_id)
                    .bind(conversation_id)
                    .bind(limit)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to query a conversation's cached LLM calls: {e}"
                        ))
                    })?
                    .iter()
                    .map(llm_usage_record_from_row)
                    .collect()
            }
        }
    };
}
pub(crate) use impl_llm_usage_repository;
