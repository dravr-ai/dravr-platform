// ABOUTME: SQLite-backed RoutineRunRepository, emitted from the shared body in repositories/
// ABOUTME: tenant_id, routine_id and the user ids are TEXT columns here, so the shared statements bind them as hyphenated text
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{RoutineRun, TenantId};
use sqlx::Row;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::routine_runs::{
    impl_routine_run_repository, NewRoutineRun, RoutineRunRepository, DELETE_QUIET_RUNS_SQL,
    INSERT_ROUTINE_RUN_ITEM_SQL, INSERT_ROUTINE_RUN_SQL, LAST_ROUTINE_RUN_SQL,
    MARK_LISTED_ACTED_SQL, RECENT_POSTS_SQL, RECENT_TURNS_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_routine_run_repository!(Database, TextUuid);
