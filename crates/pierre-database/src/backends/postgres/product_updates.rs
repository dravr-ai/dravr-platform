// ABOUTME: PostgreSQL-backed ProductUpdatesRepository, emitted from the shared body in repositories/product_updates.rs
// ABOUTME: user_id and tenant_id are native uuid columns here, bound as uuids
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{
    ProductUpdateConsentSource, ProductUpdateEmailFrequency, ProductUpdatePreferences,
    ProductUpdateSurface, TenantId, PRODUCT_UPDATES_WORDING_VERSION,
};
use uuid::Uuid;

use super::PostgresDatabase;
use crate::repositories::product_updates::{
    impl_product_updates_repository, latest_receipt_from_row, narrowing_bound,
    preferences_from_row, product_updates_error, receipt_time, user_ids, ProductUpdatesRepository,
    GET_PRODUCT_UPDATES_SQL, INSERT_PRODUCT_UPDATE_CONSENT_SQL, LATEST_RECEIPT_SQL,
    LIST_OPTED_IN_SQL, LIST_OPTED_OUT_ONCE_IN_SQL, LOCK_PRODUCT_UPDATES_SQL, MARK_ASK_SEEN_SQL,
    NARROW_PRODUCT_UPDATES_SQL, SET_PRODUCT_UPDATES_SQL,
};
use crate::repositories::uuid_columns::NativeUuid;

impl_product_updates_repository!(PostgresDatabase, NativeUuid);
