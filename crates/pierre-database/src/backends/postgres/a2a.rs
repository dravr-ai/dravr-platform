// ABOUTME: PostgreSQL-backed A2ARepository, emitted from the shared implementation in repositories/a2a.rs
// ABOUTME: Ids are native uuid, lists are TEXT[], IPs are INET, and a usage row takes its SERIAL default here
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::a2a::{
    A2AClient, A2APushNotificationConfig, A2ASession, A2ATask, A2AUsage, A2AUsageStats, TaskIssuer,
    TaskStatus, MAX_PUSH_CONFIGS_PER_TASK,
};
use pierre_core::models::normalize_email;
use pierre_core::models::WindowUsage;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::Row;
use tracing::{debug, warn};
use uuid::Uuid;

use super::PostgresDatabase;
use crate::backends::shared::encryption::HasEncryption;
use crate::backends::shared::enums::{str_to_task_status, task_status_to_str};
use crate::backends::shared::key_material::StoredSecretKind;
use crate::repositories::a2a::{
    record_usage_sql, task_columns, usage_history_sql, A2ARepository, TaskListing,
    ACTIVE_SESSIONS_SQL, CLIENT_WINDOW_USAGE_SQL, CREATE_SESSION_SQL, CREATE_TASK_SQL,
    DEACTIVATE_CLIENT_SQL, DELETE_PUSH_CONFIG_SQL, GET_CLIENT_SQL, GET_PUSH_CONFIG_SQL,
    GET_SESSION_SQL, GET_TASK_MEMBERS_SQL, GET_TASK_SQL, INSERT_CLIENT_SQL,
    INVALIDATE_CLIENT_SESSIONS_SQL, LIST_ALL_CLIENTS_SQL, LIST_PUSH_CONFIGS_SQL,
    LIST_USER_CLIENTS_SQL, LOCK_TASK_SQL, RECORD_TASK_MEMBERS_SQL, TOUCH_SESSION_SQL,
    UPDATE_TASK_STATUS_SQL, UPDATE_TASK_WIRE_STATE_SQL, UPSERT_PUSH_CONFIG_SQL, USAGE_STATS_SQL,
};
use crate::repositories::a2a_backend::{
    a2a_column_error, average_millis, i32_from_u32, impl_a2a_repository, list_tasks_sql,
    open_push_secret, seal_push_secret, u32_from_count, u64_from_sum,
};
use crate::repositories::list_columns::NativeList;
use crate::repositories::uuid_columns::NativeUuid;

impl_a2a_repository!(
    PostgresDatabase,
    PgRow,
    NativeUuid,
    NativeList,
    day = "CAST(timestamp AT TIME ZONE 'UTC' AS DATE)",
    usage_id = "DEFAULT",
    inet = "::inet"
);
