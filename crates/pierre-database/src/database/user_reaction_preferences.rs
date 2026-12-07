// ABOUTME: SQLite-backed ReactionPreferencesRepository, emitted from the shared body in repositories/user_reaction_preferences.rs
// ABOUTME: SQLite stores user_id as hyphenated TEXT, so the shell passes the text uuid codec
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::ReactionChoice;
use sqlx::Row;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::user_reaction_preferences::{
    decode_reactions, impl_reaction_preferences_repository, reaction_preferences_error,
    ReactionPreferencesRepository, GET_REACTIONS_SQL, UPSERT_REACTIONS_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_reaction_preferences_repository!(Database, TextUuid);
