// ABOUTME: PostgreSQL-backed AthleteNoticeClaimRepository, emitted from the shared body in repositories/
// ABOUTME: Ids bind through TenantId and UserId, which encode as a native uuid here
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{TenantId, UserId};
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::athlete_notice_claims::{
    claim_from_row, impl_athlete_notice_claim_repository, AthleteNoticeClaimRepository,
    NoticeClaim, ANSWER_SQL, CLAIM_SQL, GET_SQL, RELEASE_SQL,
};

impl_athlete_notice_claim_repository!(PostgresDatabase);
