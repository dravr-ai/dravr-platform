// ABOUTME: PostgreSQL-backed SelfServeSignupRepository, emitted from the shared implementation in repositories/self_serve_signups.rs
// ABOUTME: One dated row per place the hourly sign-up ceiling counts

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use sqlx::Row;
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::self_serve_signups::{
    impl_self_serve_signup_repository, SelfServeSignupRepository, COUNT_PLACES_SINCE_SQL,
    DROP_EXPIRED_PLACES_SQL, GIVE_BACK_PLACE_SQL, TAKE_PLACE_SQL,
};

impl_self_serve_signup_repository!(PostgresDatabase);
