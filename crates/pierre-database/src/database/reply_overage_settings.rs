// ABOUTME: SQLite-backed ReplyOverageSettingsRepository, emitted from the shared body in repositories/reply_overage_settings.rs
// ABOUTME: SQLite takes no payer lock: each write begins IMMEDIATE, so it already holds the only write lock
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::billing::ExtrasRefusal;
use pierre_core::errors::AppResult;
use pierre_core::models::UserId;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::reply_overage_settings::{
    barring_slots, extras_settings_from_row, impl_reply_overage_settings_repository,
    selling_tier_slots, settings_error, sold_slots, user_id_from_row, ExtrasCarrier,
    ExtrasSettings, ReplyOverageSettingsRepository, SoldAs, ACTIVE_STATUS, BEGIN_CLOSING_SQL,
    FIND_EXTRAS_BY_SUBSCRIPTION_SQL, FLUSH_EXTRA_REPLIES_SQL, GET_EXTRAS_SETTINGS_SQL,
    LIST_EXTRAS_TO_RECONCILE_SQL, LIST_UNSETTLED_EXTRAS_SQL, MAX_UNSETTLED_BATCH, PAST_DUE_STATUS,
    SAVE_EXTRAS_SETTINGS_SQL, SEAT_TIER,
};

impl_reply_overage_settings_repository!(Database, "BEGIN IMMEDIATE");
