// ABOUTME: PostgreSQL-backed UserCohortRepository, emitted from the shared body in repositories/user_cohorts.rs
// ABOUTME: Postgres stores user_id and granted_by as native uuid columns, so the shell passes the native uuid codec
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{UserCohort, UserCohortGrant};
use uuid::Uuid;

use super::PostgresDatabase;
use crate::repositories::user_cohorts::{
    cohort_error, cohort_grant_from_row, impl_user_cohort_repository, UserCohortRepository,
    BACKFILL_COHORT_SQL, DELETE_COHORT_SQL, GET_ACTIVE_COHORT_SQL, LIST_COHORTS_FOR_USER_SQL,
    LIST_COHORT_ENDING_BETWEEN_SQL, LIST_COHORT_MEMBERS_SQL, UPSERT_COHORT_SQL,
};
use crate::repositories::uuid_columns::NativeUuid;

impl_user_cohort_repository!(PostgresDatabase, NativeUuid);
