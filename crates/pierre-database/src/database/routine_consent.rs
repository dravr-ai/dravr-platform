// ABOUTME: SQLite-backed RoutineConsentRepository, emitted from the shared body in repositories/
// ABOUTME: tenant_id, user_id and the routine's ids are TEXT columns here, bound as hyphenated text
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{TenantId, BREAK_BASELINE_PURPOSE};
use sqlx::Row;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::routine_consent::{
    impl_routine_consent_repository, BaselineWithdrawal, ConsentEvent, ConsentEventKind, Granted,
    NewBaselineGrant, RoutineConsentRepository, Withdrawal, Withdrawn, BASELINE_NUDGE_OF_SQL,
    BASELINE_NUDGE_STATE_SQL, CLOSE_ORPHAN_GRANTS_SQL, CONSENT_EVENTS_SQL,
    DELETE_BASELINE_NUDGE_SQL, DELETE_BREAK_CLAIMS_SQL, INSERT_BASELINE_NUDGE_SQL,
    INSERT_CONSENT_EVENT_SQL, PAUSE_BASELINE_NUDGE_SQL, RESUME_BASELINE_NUDGE_SQL,
    SET_BASELINE_HOUR_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_routine_consent_repository!(Database, TextUuid);
