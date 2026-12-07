// ABOUTME: SQLite-backed CalendarSourceRepository, emitted from the shared body in repositories/calendar_sources.rs
// ABOUTME: SQLite stores user ids as hyphenated TEXT, so the shell passes the text uuid codec
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use secrecy::SecretString;
use sqlx::sqlite::SqliteRow;
use sqlx::Row;
use uuid::Uuid;

use crate::backends::shared::key_material::StoredSecretKind;
use crate::database::Database;
use crate::repositories::calendar_sources::{
    impl_calendar_source_repository, open_source_secret, parse_selection, seal_source_secret,
    selection_json, source_error, unknown_value, CalendarCredentials, CalendarSource,
    CalendarSourceKind, CalendarSourceRepository, CalendarSourceStatus, NewCalendarSource,
    DELETE_CALENDAR_SOURCE_SQL, FIND_CALENDAR_SOURCE_ID_SQL, GET_CALENDAR_SOURCE_SQL,
    INSERT_CALENDAR_SOURCE_SQL, LIST_CALENDAR_SOURCES_SQL, RECONNECT_CALENDAR_SOURCE_SQL,
    SET_CALENDAR_SELECTION_SQL, SET_CALENDAR_SOURCE_STATUS_SQL, SWAP_CALENDAR_TOKENS_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_calendar_source_repository!(Database, TextUuid, SqliteRow);
