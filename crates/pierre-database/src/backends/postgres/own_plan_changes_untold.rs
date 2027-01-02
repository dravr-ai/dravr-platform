// ABOUTME: PostgreSQL-backed OwnPlanChangeRepository, emitted from the shared body in repositories/
// ABOUTME: Ids bind through TenantId and UserId, which encode as a native uuid here
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::AppResult;
use pierre_core::models::{TenantId, UserId};
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::own_plan_changes_untold::{
    impl_own_plan_change_repository, own_plan_change_error, ChangedPlanDate,
    OwnPlanChangeRepository, LIST_SETTLED_SQL, RECORD_CHANGED_SQL, TAKE_SETTLED_SQL,
};

impl_own_plan_change_repository!(PostgresDatabase);
