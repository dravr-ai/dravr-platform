// ABOUTME: SQLite-backed WorkoutPreferencesRepository, emitted from the shared body in repositories/user_workout_preferences.rs
// ABOUTME: SQLite stores user_id as hyphenated TEXT, so the shell passes the text uuid codec
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use sqlx::Row;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::user_workout_preferences::{
    impl_workout_preferences_repository, workout_preferences_error, WorkoutPreferences,
    WorkoutPreferencesRepository, WorkoutPreferencesUpdate, GET_WORKOUT_PREFERENCES_SQL,
    UPSERT_WORKOUT_PREFERENCES_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_workout_preferences_repository!(Database, TextUuid);
