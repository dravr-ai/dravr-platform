// ABOUTME: SQLite-backed NotificationDoorRepository, emitted from the shared body in repositories/
// ABOUTME: tenant_id and user_id are TEXT columns here, so the shared statements bind them as hyphenated text
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{DoorRecord, NotificationDoor, NotificationRoom, TenantId};
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::notification_doors::{
    door_from_column, impl_notification_door_repository, room_from_column, stamp_from_column,
    NotificationDoorRepository, DOOR_SQL, RECORD_CHAT_ACTIVITY_SQL, RECORD_CHECK_IN_ANSWERED_SQL,
    ROOM_DOORS_SQL, SET_DOOR_SQL,
};
use crate::repositories::uuid_columns::TextUuid;

impl_notification_door_repository!(Database, TextUuid);
