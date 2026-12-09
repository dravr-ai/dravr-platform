// ABOUTME: PostgreSQL-backed SessionRefreshTokenRepository, emitted from the shared implementation in repositories/session_refresh_tokens.rs
// ABOUTME: user_id is a native uuid column here, so the text-bound id is cast ::uuid in and ::text out

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::SessionRefreshToken;
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::backends::shared::encryption::HasEncryption;
use crate::repositories::session_refresh_tokens::{
    consume_token_sql, family_live_sql, impl_session_refresh_token_repository, live_token_sql,
    revoke_user_tokens_sql, store_token_sql, token_from_row, REVOKE_TOKEN_FAMILY_SQL,
};
use crate::repositories::SessionRefreshTokenRepository;

impl_session_refresh_token_repository!(PostgresDatabase, "::uuid", "::text");
