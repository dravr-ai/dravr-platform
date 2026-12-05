// ABOUTME: PostgreSQL-backed PlatformPostClaimRepository, emitted from the shared body in repositories/
// ABOUTME: tenant_id and user_id are native uuid columns here, bound without a textual round-trip
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{PostPurpose, TenantId};
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::platform_post_claims::{
    impl_platform_post_claim_repository, PlatformPostClaimRepository, UnpostedClaim,
    CLAIM_PLATFORM_POST_ONCE_SQL, CLAIM_PLATFORM_POST_SINCE_SQL, MARK_PLATFORM_POST_POSTED_SQL,
    PLATFORM_POSTS_LANDED_SINCE_SQL, PLATFORM_POST_POSTED_AT_SQL,
    PLATFORM_POST_PURPOSES_CLAIMED_BETWEEN_SQL, RELEASE_PLATFORM_POST_SQL,
    UNPOSTED_PLATFORM_POSTS_SQL,
};
use crate::repositories::uuid_columns::NativeUuid;

impl_platform_post_claim_repository!(PostgresDatabase, NativeUuid);
