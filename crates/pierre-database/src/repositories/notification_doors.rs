// ABOUTME: Repository trait for each person's notification door per room, and what was observed of them on the chat
// ABOUTME: The SQL is written once here and both backends emit their impl from it with their own uuid codec

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Notification doors (carnet#1860).
//!
//! One row per person and room: the door they chose
//! ([`NotificationDoor`]), their last message or button tap on the room's
//! chat app, and the last time they answered the day's check-in there. The
//! decision those feed is [`pierre_core::models::DoorFacts::reach`]; this
//! stores them.
//!
//! A person's personal room is keyed by their own tenant, a group's room by
//! the group's tenant. Every statement is keyed by `tenant_id`, and by
//! `user_id` wherever it reads or writes one person's row.

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{DoorRecord, NotificationDoor, NotificationRoom, TenantId};
use uuid::Uuid;

/// Each person's notification door per room.
#[async_trait]
pub trait NotificationDoorRepository: Send + Sync {
    /// `user_id`'s row for `room` in `tenant_id`, or `None` when they never
    /// chose and were never seen on its chat.
    async fn door(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        room: NotificationRoom,
    ) -> AppResult<Option<DoorRecord>>;

    /// Every person's row for `room` in `tenant_id`.
    async fn room_doors(
        &self,
        tenant_id: TenantId,
        room: NotificationRoom,
    ) -> AppResult<Vec<DoorRecord>>;

    /// Store `door` as `user_id`'s choice for `room`, made at `at`.
    async fn set_door(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        room: NotificationRoom,
        door: NotificationDoor,
        at: Timestamp,
    ) -> AppResult<()>;

    /// Record a message or a button tap from `user_id` on `room`'s chat app
    /// at `at`.
    async fn record_chat_activity(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        room: NotificationRoom,
        at: Timestamp,
    ) -> AppResult<()>;

    /// Record that `user_id` answered the day's check-in on `room`'s chat app
    /// at `at`; an answer is activity on the chat too.
    async fn record_check_in_answered_on_chat(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        room: NotificationRoom,
        at: Timestamp,
    ) -> AppResult<()>;
}

pub(crate) const DOOR_SQL: &str = r"
            SELECT user_id, room_key, door, chat_active_at_ms, chat_check_in_answered_at_ms
            FROM notification_doors
            WHERE tenant_id = $1 AND user_id = $2 AND room_key = $3
            ";

pub(crate) const ROOM_DOORS_SQL: &str = r"
            SELECT user_id, room_key, door, chat_active_at_ms, chat_check_in_answered_at_ms
            FROM notification_doors
            WHERE tenant_id = $1 AND room_key = $2
            ";

/// `excluded` names the row the insert proposed on both engines; the
/// observations already recorded are kept.
pub(crate) const SET_DOOR_SQL: &str = r"
            INSERT INTO notification_doors (tenant_id, user_id, room_key, door, updated_at_ms)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (tenant_id, user_id, room_key) DO UPDATE SET
                door = excluded.door,
                updated_at_ms = excluded.updated_at_ms
            ";

/// A later activity never moves the stamp backwards: two inbound messages
/// handled out of order keep the later one.
pub(crate) const RECORD_CHAT_ACTIVITY_SQL: &str = r"
            INSERT INTO notification_doors
                (tenant_id, user_id, room_key, chat_active_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, $4, $4)
            ON CONFLICT (tenant_id, user_id, room_key) DO UPDATE SET
                chat_active_at_ms = CASE
                    WHEN notification_doors.chat_active_at_ms IS NULL
                      OR notification_doors.chat_active_at_ms < excluded.chat_active_at_ms
                    THEN excluded.chat_active_at_ms
                    ELSE notification_doors.chat_active_at_ms END,
                updated_at_ms = excluded.updated_at_ms
            ";

/// The answer stamp and the activity stamp both move forward only.
pub(crate) const RECORD_CHECK_IN_ANSWERED_SQL: &str = r"
            INSERT INTO notification_doors
                (tenant_id, user_id, room_key, chat_active_at_ms,
                 chat_check_in_answered_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, $4, $4, $4)
            ON CONFLICT (tenant_id, user_id, room_key) DO UPDATE SET
                chat_active_at_ms = CASE
                    WHEN notification_doors.chat_active_at_ms IS NULL
                      OR notification_doors.chat_active_at_ms < excluded.chat_active_at_ms
                    THEN excluded.chat_active_at_ms
                    ELSE notification_doors.chat_active_at_ms END,
                chat_check_in_answered_at_ms = CASE
                    WHEN notification_doors.chat_check_in_answered_at_ms IS NULL
                      OR notification_doors.chat_check_in_answered_at_ms
                         < excluded.chat_check_in_answered_at_ms
                    THEN excluded.chat_check_in_answered_at_ms
                    ELSE notification_doors.chat_check_in_answered_at_ms END,
                updated_at_ms = excluded.updated_at_ms
            ";

/// A stored door spelling as the door it records.
///
/// # Errors
/// Returns a database error for a spelling the schema's check refuses, which
/// only a hand-edited row can hold.
pub(crate) fn door_from_column(stored: Option<&str>) -> AppResult<Option<NotificationDoor>> {
    stored
        .map(|spelling| {
            NotificationDoor::parse(spelling).ok_or_else(|| {
                AppError::database(format!(
                    "notification_doors.door {spelling:?} is not a door"
                ))
            })
        })
        .transpose()
}

/// A stored room key as the room it names.
///
/// # Errors
/// Returns a database error for a key no room owns.
pub(crate) fn room_from_column(stored: &str) -> AppResult<NotificationRoom> {
    NotificationRoom::from_key(stored).ok_or_else(|| {
        AppError::database(format!(
            "notification_doors.room_key {stored:?} names no room"
        ))
    })
}

/// A stored epoch-millisecond stamp as the instant it records.
///
/// # Errors
/// Returns a database error for a stamp out of the representable range.
pub(crate) fn stamp_from_column(stored: Option<i64>) -> AppResult<Option<Timestamp>> {
    stored
        .map(|ms| {
            Timestamp::from_epoch_millis(ms).map_err(|e| {
                AppError::database(format!(
                    "notification_doors stamp {ms} is out of range: {e}"
                ))
            })
        })
        .transpose()
}

/// Decode one `notification_doors` row read by [`DOOR_SQL`] or
/// [`ROOM_DOORS_SQL`], whichever backend's row type it is.
macro_rules! notification_door_row {
    ($row:expr, $ids:ident) => {{
        use sqlx::Row as _;
        let row = $row;
        let failed =
            |e: sqlx::Error| AppError::database(format!("Failed to read a notification door: {e}"));
        let room: String = row.try_get("room_key").map_err(failed)?;
        let door: Option<String> = row.try_get("door").map_err(failed)?;
        let active: Option<i64> = row.try_get("chat_active_at_ms").map_err(failed)?;
        let answered: Option<i64> = row
            .try_get("chat_check_in_answered_at_ms")
            .map_err(failed)?;
        AppResult::Ok(DoorRecord {
            user_id: $ids::read(row, "user_id")?,
            room: room_from_column(&room)?,
            door: door_from_column(door.as_deref())?,
            chat_active_at: stamp_from_column(active)?,
            chat_check_in_answered_at: stamp_from_column(answered)?,
        })
    }};
}
pub(crate) use notification_door_row;

/// Emit the whole [`NotificationDoorRepository`] implementation for one
/// backend type. `$ids` is that backend's uuid codec
/// ([`crate::repositories::uuid_columns`]): `TEXT` ids on `SQLite`, native
/// `uuid` on Postgres.
macro_rules! impl_notification_door_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl NotificationDoorRepository for $ty {
            async fn door(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                room: NotificationRoom,
            ) -> AppResult<Option<DoorRecord>> {
                let row = sqlx::query(DOOR_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(room.key())
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a notification door: {e}"))
                    })?;
                match row.as_ref() {
                    Some(row) => Ok(Some(
                        $crate::repositories::notification_doors::notification_door_row!(
                            row, $ids
                        )?,
                    )),
                    None => Ok(None),
                }
            }

            async fn room_doors(
                &self,
                tenant_id: TenantId,
                room: NotificationRoom,
            ) -> AppResult<Vec<DoorRecord>> {
                let rows = sqlx::query(ROOM_DOORS_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind(room.key())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to read a room's notification doors: {e}"
                        ))
                    })?;
                rows.iter()
                    .map(|row| {
                        $crate::repositories::notification_doors::notification_door_row!(row, $ids)
                    })
                    .collect()
            }

            async fn set_door(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                room: NotificationRoom,
                door: NotificationDoor,
                at: Timestamp,
            ) -> AppResult<()> {
                sqlx::query(SET_DOOR_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(room.key())
                    .bind(door.as_str())
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to store a notification door: {e}"))
                    })?;
                Ok(())
            }

            async fn record_chat_activity(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                room: NotificationRoom,
                at: Timestamp,
            ) -> AppResult<()> {
                sqlx::query(RECORD_CHAT_ACTIVITY_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(room.key())
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to record chat activity: {e}"))
                    })?;
                Ok(())
            }

            async fn record_check_in_answered_on_chat(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                room: NotificationRoom,
                at: Timestamp,
            ) -> AppResult<()> {
                sqlx::query(RECORD_CHECK_IN_ANSWERED_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(room.key())
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to record a check-in answered on the chat: {e}"
                        ))
                    })?;
                Ok(())
            }
        }
    };
}
pub(crate) use impl_notification_door_repository;
