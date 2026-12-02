// ABOUTME: SQLite-backed RoutineRepository, emitted from the shared body in repositories/
// ABOUTME: tenant_id, id and owner_user_id are TEXT columns here, so the shared statements bind them as hyphenated text
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Review, Routine, RoutineKind, RoutineState, TenantId};
use sqlx::sqlite::SqliteRow;
use sqlx::Row;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::routines::{
    impl_routine_repository, Activation, CustomChange, NewBuiltinRoutine, NewCustomRoutine,
    NewGroupRoutine, NextFiring, RoutineChange, RoutineRepository, ACTIVE_ROUTINES_SQL,
    BUILTIN_ROUTINE_SQL, COUNT_ACTIVE_CUSTOM_SQL, CUSTOM_ROUTINE_SETTINGS_SQL,
    CUSTOM_ROUTINE_STATE_SQL, DELETE_CUSTOM_ROUTINE_SQL, ENSURE_BUILTIN_ROUTINE_SQL,
    ENSURE_COMMITMENT_VERDICT_SQL, ENSURE_GROUP_ROUTINE_SQL, EVENT_ROUTINES_SQL,
    GROUP_ROUTINES_SQL, INSERT_CUSTOM_ROUTINE_SQL, LOCK_CUSTOM_ROUTINES_SQL,
    LOCK_CUSTOM_ROUTINE_SQL, RECORD_ROUTINE_FIRED_SQL, REST_COMMITMENT_VERDICT_SQL,
    ROUTINES_OF_SQL, ROUTINE_SQL, SCHEDULE_ROUTINE_SQL, SET_CUSTOM_ROUTINE_SETTINGS_SQL,
    SET_GROUP_ROUTINE_STATE_SQL, UPDATE_CUSTOM_ROUTINE_SQL, UPDATE_ROUTINE_SQL,
    WAKE_COMMITMENT_VERDICT_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_routine_repository!(Database, TextUuid, SqliteRow);
