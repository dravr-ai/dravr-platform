// ABOUTME: PostgreSQL-backed PendingStepUpRepository, emitted from the shared body in repositories/pending_step_ups.rs
// ABOUTME: The in-app step-up asks an athlete approves or declines in the Dravr app (carnet#1833)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::PendingStepUpKind;
use sqlx::Row;
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::pending_step_ups::{
    decode_streams, encode_streams, impl_pending_step_up_repository, pending_step_up_error,
    pending_step_up_expiry, pending_step_up_from_row, union_streams, NewPendingStepUp,
    PendingStepUp, PendingStepUpRepository, DELETE_EXPIRED_PENDING_STEP_UPS_SQL,
    DELETE_PENDING_STEP_UPS_FOR_CLIENT_SQL, DELETE_PENDING_STEP_UP_SQL, GET_PENDING_STEP_UP_SQL,
    LIST_LIVE_PENDING_STEP_UPS_SQL, RECORD_PENDING_STEP_UP_SQL, UPDATE_PENDING_STEP_UP_STREAMS_SQL,
};

impl_pending_step_up_repository!(PostgresDatabase);
