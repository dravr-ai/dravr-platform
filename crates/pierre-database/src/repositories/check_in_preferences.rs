// ABOUTME: Repository trait for how often the coach checks in with each athlete, as the athlete chose it
// ABOUTME: The SQL is written once here and both backends emit their impl from it with their own uuid codec

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's check-in cadence (carnet#831).
//!
//! Written when the athlete answers the onboarding question — on the web, on
//! the phone or in the messaging intake — and when they change it in
//! Settings. No row is an athlete who never chose, which reads as never
//! checked in on, exactly like `off`.
//!
//! The cadence is the athlete's answer; the check-in *routine* it schedules
//! (ADR-036) is written in the same transaction, so the engine that decides
//! when the check-in fires never reads a schedule the athlete did not choose.
//!
//! The athlete may also choose the hour their check-in goes out (carnet#1855).
//! It is stored beside the cadence; no hour is one never chosen, and the
//! routine fires at
//! [`CHECK_IN_HOUR`](pierre_core::models::check_in::CHECK_IN_HOUR). Changing
//! either writes the routine with both.
//!
//! Every statement is keyed by `tenant_id`, and by `user_id` wherever it
//! reads or writes one athlete's choice.

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{CheckInCadence, TenantId};
use uuid::Uuid;

/// The check-in cadence each athlete chose.
#[async_trait]
pub trait CheckInPreferenceRepository: Send + Sync {
    /// The cadence `user_id` chose in `tenant_id`, or `None` when they never
    /// chose one.
    async fn check_in_cadence(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
    ) -> AppResult<Option<CheckInCadence>>;

    /// Store `cadence` as `user_id`'s choice in `tenant_id`, made at `at`.
    /// The hour they chose, if any, stays.
    async fn set_check_in_cadence(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        cadence: CheckInCadence,
        at: Timestamp,
    ) -> AppResult<()>;

    /// The local hour `user_id` chose for their check-in in `tenant_id`, or
    /// `None` when they never chose one.
    async fn check_in_hour(&self, tenant_id: TenantId, user_id: Uuid) -> AppResult<Option<u32>>;

    /// Store `hour` as the local hour `user_id`'s check-in goes out in
    /// `tenant_id`, chosen at `at`, and move their check-in routine to it.
    /// `false` when they have chosen no cadence yet: the hour belongs to one.
    async fn set_check_in_hour(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        hour: u32,
        at: Timestamp,
    ) -> AppResult<bool>;
}

pub(crate) const CHECK_IN_CADENCE_SQL: &str = r"
            SELECT cadence FROM user_check_in_preferences
            WHERE tenant_id = $1 AND user_id = $2
            ";

pub(crate) const CHECK_IN_HOUR_SQL: &str = r"
            SELECT local_hour FROM user_check_in_preferences
            WHERE tenant_id = $1 AND user_id = $2
            ";

/// `$3` the hour, `$4` now; answers the cadence the hour belongs to.
pub(crate) const SET_CHECK_IN_HOUR_SQL: &str = r"
            UPDATE user_check_in_preferences SET local_hour = $3, updated_at_ms = $4
            WHERE tenant_id = $1 AND user_id = $2
            RETURNING cadence
            ";

/// `excluded` names the row the insert proposed on both engines.
pub(crate) const SET_CHECK_IN_CADENCE_SQL: &str = r"
            INSERT INTO user_check_in_preferences (tenant_id, user_id, cadence, updated_at_ms)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (tenant_id, user_id) DO UPDATE SET
                cadence = excluded.cadence,
                updated_at_ms = excluded.updated_at_ms
            ";

/// A stored hour as the hour it records.
///
/// # Errors
/// Returns a database error for an hour the schema's check refuses, which
/// only a hand-edited row can hold.
pub(crate) fn hour_from_column(stored: Option<i64>) -> AppResult<Option<u32>> {
    stored
        .map(|hour| {
            u32::try_from(hour).map_err(|_| {
                AppError::database(format!(
                    "user_check_in_preferences.local_hour {hour} is not an hour"
                ))
            })
        })
        .transpose()
}

/// A stored cadence as the choice it records.
///
/// # Errors
/// Returns a database error for a spelling the schema's check refuses, which
/// only a hand-edited row can hold.
pub(crate) fn cadence_from_column(stored: &str) -> AppResult<CheckInCadence> {
    CheckInCadence::parse(stored).ok_or_else(|| {
        AppError::database(format!(
            "user_check_in_preferences.cadence {stored:?} is not a cadence"
        ))
    })
}

/// Emit the whole [`CheckInPreferenceRepository`] implementation for one
/// backend type. `$ids` is that backend's uuid codec
/// ([`crate::repositories::uuid_columns`]): `TEXT` ids on `SQLite`, native
/// `uuid` on Postgres.
macro_rules! impl_check_in_preference_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl CheckInPreferenceRepository for $ty {
            async fn check_in_cadence(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
            ) -> AppResult<Option<CheckInCadence>> {
                let stored: Option<String> = sqlx::query_scalar(CHECK_IN_CADENCE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read the check-in cadence: {e}"))
                    })?;
                stored.as_deref().map(cadence_from_column).transpose()
            }

            async fn set_check_in_cadence(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                cadence: CheckInCadence,
                at: Timestamp,
            ) -> AppResult<()> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to store the check-in cadence: {e}"))
                };
                // The cadence and the check-in routine it schedules move together.
                let mut tx = self.pool().begin().await.map_err(failed)?;
                let chosen_hour: Option<Option<i64>> = sqlx::query_scalar(CHECK_IN_HOUR_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(failed)?;
                let chosen_hour = hour_from_column(chosen_hour.flatten())?;
                sqlx::query(SET_CHECK_IN_CADENCE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(cadence.as_str())
                    .bind(at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                let (days_mask, local_hour, state) =
                    $crate::repositories::routines::check_in_routine_columns(cadence, chosen_hour);
                // Insert, then set: the insert names no unique index, and a
                // second cadence write racing this one ends on its own values.
                sqlx::query($crate::repositories::routines::INSERT_CHECK_IN_ROUTINE_SQL)
                    .bind($ids::bind(Uuid::new_v4()))
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(days_mask)
                    .bind(local_hour)
                    .bind(state)
                    .bind(at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                sqlx::query($crate::repositories::routines::SET_CHECK_IN_ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(days_mask)
                    .bind(local_hour)
                    .bind(state)
                    .bind(at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                tx.commit().await.map_err(failed)
            }

            async fn check_in_hour(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
            ) -> AppResult<Option<u32>> {
                let stored: Option<Option<i64>> = sqlx::query_scalar(CHECK_IN_HOUR_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read the check-in hour: {e}"))
                    })?;
                hour_from_column(stored.flatten())
            }

            async fn set_check_in_hour(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                hour: u32,
                at: Timestamp,
            ) -> AppResult<bool> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to store the check-in hour: {e}"))
                };
                // The hour and the check-in routine it moves change together.
                let mut tx = self.pool().begin().await.map_err(failed)?;
                let cadence: Option<String> = sqlx::query_scalar(SET_CHECK_IN_HOUR_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(i64::from(hour))
                    .bind(at.epoch_millis())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(failed)?;
                let Some(cadence) = cadence else {
                    return Ok(false);
                };
                let cadence = cadence_from_column(&cadence)?;
                let (days_mask, local_hour, state) =
                    $crate::repositories::routines::check_in_routine_columns(cadence, Some(hour));
                // Insert, then set, as the cadence write does.
                sqlx::query($crate::repositories::routines::INSERT_CHECK_IN_ROUTINE_SQL)
                    .bind($ids::bind(Uuid::new_v4()))
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(days_mask)
                    .bind(local_hour)
                    .bind(state)
                    .bind(at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                sqlx::query($crate::repositories::routines::SET_CHECK_IN_ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(days_mask)
                    .bind(local_hour)
                    .bind(state)
                    .bind(at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                tx.commit().await.map_err(failed)?;
                Ok(true)
            }
        }
    };
}
pub(crate) use impl_check_in_preference_repository;
