// ABOUTME: PostgreSQL-backed LlmUsageRepository, emitted from the shared implementation in repositories/llm_usage.rs
// ABOUTME: turn_id is a native uuid column here and a row's UTC day is its TIMESTAMPTZ rendered at UTC
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::usage::{
    CallOutcome, DelegatedRead, InsertLlmUsage, LlmUsageAggregateRow, LlmUsageDailyRow, OutsideRead,
};
use pierre_core::models::{
    ConversationTurnId, LlmUsageRecord, TenantId, UsageOrigin, DIRECT_TOOL_CALL_TYPE,
    TURN_SUMMARY_CALL_TYPE,
};
use sqlx::postgres::PgRow;
use sqlx::Row;
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::llm_usage::{
    aggregate_from_row, call_sequence_column, daily_from_row, impl_llm_usage_repository,
    llm_usage_column_error, llm_usage_daily_series_sql, llm_usage_token_sums, outside_read_kind,
    prompt_band_from_row, recorded_at, since_bound, CACHED_CONVERSATION_CALLS_SQL,
    INSERT_DELEGATED_USAGE_SQL, INSERT_LLM_USAGE_SQL, LIST_OUTSIDE_READS_SQL,
    LLM_CALLS_BETWEEN_SQL, LLM_USAGE_AGGREGATES_BY_USER_SQL, LLM_USAGE_AGGREGATES_SQL,
    LLM_USAGE_BY_TURN_SQL, LLM_USAGE_PROMPT_BANDS_SQL, RECENT_LLM_CALLS_SQL,
    REQUESTED_COST_SINCE_SQL, TOOL_CALLS_SINCE_SQL,
};
use crate::repositories::uuid_columns::NativeUuid;
use crate::repositories::{LlmUsagePromptBand, LlmUsageRepository, LlmUsageScope};

impl_llm_usage_repository!(
    PostgresDatabase,
    PgRow,
    NativeUuid,
    day = "TO_CHAR(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD')"
);
