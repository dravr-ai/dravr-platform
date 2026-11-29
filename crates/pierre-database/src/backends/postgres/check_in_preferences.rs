// ABOUTME: PostgreSQL-backed CheckInPreferenceRepository, emitted from the shared body in repositories/
// ABOUTME: tenant_id and user_id are native uuid columns here, so the shared statements bind them without a textual round-trip
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{CheckInCadence, TenantId};
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::check_in_preferences::{
    cadence_from_column, hour_from_column, impl_check_in_preference_repository,
    CheckInPreferenceRepository, CHECK_IN_CADENCE_SQL, CHECK_IN_HOUR_SQL, SET_CHECK_IN_CADENCE_SQL,
    SET_CHECK_IN_HOUR_SQL,
};
use crate::repositories::uuid_columns::NativeUuid;

impl_check_in_preference_repository!(PostgresDatabase, NativeUuid);
