// ABOUTME: PostgreSQL-backed LegalAcceptanceRepository, emitted from the shared body in repositories/legal_acceptance.rs
// ABOUTME: user_id is a native uuid column here, bound as a uuid
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{LegalAcceptance, LegalAcceptanceSource, LegalAcceptanceSurface};
use uuid::Uuid;

use super::PostgresDatabase;
use crate::repositories::legal_acceptance::{
    acceptance_from_row, impl_legal_acceptance_repository, legal_acceptance_error,
    standing_from_row, LegalAcceptanceRepository, LegalStanding, GET_LEGAL_ACCEPTANCE_SQL,
    GET_LEGAL_STANDING_SQL, INSERT_LEGAL_ACCEPTANCE_EVENT_SQL, UPSERT_LEGAL_ACCEPTANCE_SQL,
};
use crate::repositories::uuid_columns::NativeUuid;

impl_legal_acceptance_repository!(PostgresDatabase, NativeUuid);
