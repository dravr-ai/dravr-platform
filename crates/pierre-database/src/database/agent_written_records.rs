// ABOUTME: SQLite-backed AgentWrittenRecordRepository, emitted from the shared body in repositories/
// ABOUTME: user_id through the TextUuid codec; the statements are the ones the other backend runs

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use sqlx::sqlite::SqliteRow;
use sqlx::Row;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::agent_written_records::{
    bound_page, impl_agent_written_record_repository, AgentRecordOutboxRow, AgentRecordWrite,
    AgentReviewState, AgentWrittenRecordRepository, ClinicalReviewOutboxRow, StoredAgentRecord,
    DECIDE_AGENT_RECORD_SQL, INSERT_AGENT_RECORD_SQL, LIST_AGENT_RECORDS_SQL,
    LIST_CONFIRMED_AGENT_RECORDS_SQL, LIST_UNLOGGED_AGENT_RECORDS_SQL,
    LIST_UNLOGGED_CLINICAL_REVIEWS_SQL, MARK_AGENT_INGEST_LOGGED_SQL, MARK_AGENT_REVIEW_LOGGED_SQL,
    MARK_CLINICAL_REVIEW_LOGGED_SQL, RECORD_AGENT_LOG_FAILURE_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_agent_written_record_repository!(Database, TextUuid, SqliteRow);
