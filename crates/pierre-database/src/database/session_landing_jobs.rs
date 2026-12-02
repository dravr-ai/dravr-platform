// ABOUTME: SQLite-backed SessionLandingJobRepository, emitted from the shared body in repositories/session_landing_jobs.rs
// ABOUTME: tenant_id and user_id are TEXT columns here, so the shared statements bind them as text
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use sqlx::Row;

use crate::database::Database;
use crate::repositories::memory_extraction_jobs::JobLease;
use crate::repositories::session_landing_jobs::{
    impl_session_landing_job_repository, landing_from_row, unclaimed, LandingClaim,
    OverdueLandingRow, SessionLandingJobRepository, SessionLandingJobRow, BUMP_LANDING_ENQUEUE_SQL,
    CLAIM_LANDING_SQL, DROP_LANDING_SQL, FINISH_LANDING_SQL, LANDING_STATE_SQL,
    LIST_OVERDUE_LANDINGS_SQL, RECORD_LANDING_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_session_landing_job_repository!(Database, TextUuid);
