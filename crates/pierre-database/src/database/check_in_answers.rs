// ABOUTME: SQLite-backed CheckInAnswerRepository, emitted from the shared body in repositories/
// ABOUTME: id, tenant_id and user_id are TEXT columns here, so the shared statements bind them as hyphenated text
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{CheckInAnswer, TenantId};
use sqlx::sqlite::SqliteRow;
use sqlx::Row;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::check_in_answers::{
    impl_check_in_answer_repository, CheckInAnswerRepository, NewCheckInAnswer,
    StoredCheckInAnswer, ANSWERS_SINCE_SQL, ANSWER_ON_SQL, ANSWER_SQL, ATTACH_CARD_SQL,
    EDIT_ANSWER_SQL, INSERT_ANSWER_SQL, LATEST_ANSWER_SQL, MARK_COACH_ALERTED_SQL,
    REWRITE_CARD_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_check_in_answer_repository!(Database, TextUuid, SqliteRow);
