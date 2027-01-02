// ABOUTME: PostgreSQL-backed AccountAccessRepository, emitted from the shared implementation in repositories/account_access.rs
// ABOUTME: users.id is a native uuid here, bound through the backend's own codec

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::errors::{AppError, AppResult};
use sqlx::Row;
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::account_access::{
    impl_account_access_repository, AccountAccessRepository, DISCARD_PASSWORD_SQL,
    END_SESSIONS_BEFORE_SQL, PASSWORD_BROWSER_SQL, SESSIONS_END_BEFORE_SQL,
    SET_PASSWORD_BROWSER_SQL, SPEND_AUTH_CODES_SQL, SPEND_PAIRING_CODES_SQL,
};
use crate::repositories::uuid_columns::NativeUuid;

impl_account_access_repository!(PostgresDatabase, NativeUuid);
