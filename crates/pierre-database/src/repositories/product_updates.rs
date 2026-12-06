// ABOUTME: Repository trait, statements and shared body for each person's What's New email choice and its consent receipts
// ABOUTME: A change stores the choice and appends its receipt in one transaction, on both backends (carnet#2015)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What's New by email (carnet#2015).
//!
//! **The preference row is the switch, the receipt table is the proof, and they
//! move in one transaction.**
//!
//! - `product_update_preferences` holds one row per person: how often they
//!   want What's New by email, and when they answered the ask. A person with
//!   no row reads as [`ProductUpdatePreferences::default`]: off, never asked.
//! - Every change appends one row to `product_update_consent_events`, with the
//!   state it set, how and where it was given, the language and the version
//!   of the words shown. That is the proof of consent the anti-spam law asks
//!   for, kept while the account exists; an account reset keeps it
//!   ([`super::account_reset`]) and appends an `off` first.
//!
//! The preference table carries no `tenant_id`: every statement on it is
//! scoped by `user_id`, since the choice is the person's whichever tenant they
//! are signed in to. Each receipt names the tenant the change was made in.

use std::fmt::Display;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ProductUpdateConsentSource, ProductUpdateEmailFrequency, ProductUpdatePreferences,
    ProductUpdateSurface, TenantId,
};
use sqlx::{ColumnIndex, Decode, Row, Type};
use uuid::Uuid;

/// Read and write a person's What's New email choice.
#[async_trait]
pub trait ProductUpdatesRepository: Send + Sync {
    /// The person's choice, or the default (off, never asked) when they have
    /// made none.
    async fn get(&self, user_id: Uuid) -> AppResult<ProductUpdatePreferences>;

    /// Store `frequency` and append its receipt, in one transaction.
    ///
    /// Answers with the choice as it now stands. A `source` that answers the
    /// ask ([`ProductUpdateConsentSource::answers_the_ask`]) also records when
    /// it was answered, unless it already was.
    async fn set(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        frequency: ProductUpdateEmailFrequency,
        source: ProductUpdateConsentSource,
        surface: ProductUpdateSurface,
        locale: &str,
    ) -> AppResult<ProductUpdatePreferences>;

    /// The person said "not now" to the ask on Home.
    ///
    /// Records when, and appends an `off` receipt from `in_app_ask`, in one
    /// transaction. A person who already chose an email in Settings keeps it:
    /// their ask is marked answered and no receipt is appended, since nothing
    /// changed.
    async fn dismiss_ask(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        surface: ProductUpdateSurface,
        locale: &str,
    ) -> AppResult<ProductUpdatePreferences>;

    /// Record that the person was asked and left the email off, with no
    /// receipt: a sign-up form that showed the box unticked.
    async fn mark_ask_seen(&self, user_id: Uuid) -> AppResult<()>;

    /// Up to `limit` people who chose an email, by user id, after `after`.
    ///
    /// An admin sweep over every person (the contact repair), so scoped by
    /// nothing but the cursor.
    async fn list_opted_in(&self, after: Option<Uuid>, limit: i64) -> AppResult<Vec<Uuid>>;

    /// Up to `limit` people whose email is off but who chose one before (a
    /// receipt that is not `off`), whose contact Resend may still hold, by
    /// user id, after `after`. An admin sweep, as [`Self::list_opted_in`].
    async fn list_opted_out_once_in(&self, after: Option<Uuid>, limit: i64)
        -> AppResult<Vec<Uuid>>;
}

/// The person's row. `$n` placeholders throughout: sqlx accepts them on
/// `SQLite` as well as Postgres, so one statement serves both backends.
pub(crate) const GET_PRODUCT_UPDATES_SQL: &str = r"
            SELECT email_frequency, ask_seen_at
            FROM product_update_preferences
            WHERE user_id = $1
            ";

/// Store a frequency. `$3` is when the ask was answered, NULL for a change
/// that does not answer it; an ask already answered keeps its first answer.
/// `$4` is now.
pub(crate) const SET_PRODUCT_UPDATES_SQL: &str = r"
            INSERT INTO product_update_preferences
                (user_id, email_frequency, ask_seen_at, updated_at)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (user_id) DO UPDATE SET
                email_frequency = EXCLUDED.email_frequency,
                ask_seen_at = COALESCE(product_update_preferences.ask_seen_at,
                                       EXCLUDED.ask_seen_at),
                updated_at = EXCLUDED.updated_at
            ";

/// Mark the ask answered without touching a stored frequency: a new row is
/// `off`. `$2` is now.
pub(crate) const MARK_ASK_SEEN_SQL: &str = r"
            INSERT INTO product_update_preferences
                (user_id, email_frequency, ask_seen_at, updated_at)
            VALUES ($1, 'off', $2, $2)
            ON CONFLICT (user_id) DO UPDATE SET
                ask_seen_at = COALESCE(product_update_preferences.ask_seen_at,
                                       EXCLUDED.ask_seen_at),
                updated_at = EXCLUDED.updated_at
            ";

/// The people who chose an email: `$1` the last id of the previous page
/// (NULL for the first), `$2` the page size.
pub(crate) const LIST_OPTED_IN_SQL: &str = r"
            SELECT CAST(user_id AS TEXT) AS user_id
            FROM product_update_preferences
            WHERE email_frequency <> 'off' AND ($1 IS NULL OR user_id > $1)
            ORDER BY user_id
            LIMIT $2
            ";

/// The people whose email is off after they chose one: as
/// [`LIST_OPTED_IN_SQL`].
///
/// It reads `product_update_consent_events` by `user_id` alone, across
/// tenants, by decision (Phil, 2026-12-06): the email choice belongs to the
/// person, not to a tenant, so every receipt of that person counts, and the
/// receipt's `tenant_id` only records where the choice was made. `user_id` is
/// the narrower key.
pub(crate) const LIST_OPTED_OUT_ONCE_IN_SQL: &str = r"
            SELECT CAST(p.user_id AS TEXT) AS user_id
            FROM product_update_preferences p
            WHERE p.email_frequency = 'off' AND ($1 IS NULL OR p.user_id > $1)
              AND EXISTS (SELECT 1 FROM product_update_consent_events e
                          WHERE e.user_id = p.user_id AND e.email_frequency <> 'off')
            ORDER BY p.user_id
            LIMIT $2
            ";

/// The user ids a page of [`LIST_OPTED_IN_SQL`] or
/// [`LIST_OPTED_OUT_ONCE_IN_SQL`] holds.
///
/// # Errors
/// A database error for an id that cannot be decoded or is not a uuid.
pub(crate) fn user_ids<R>(rows: &[R]) -> AppResult<Vec<Uuid>>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> String: Decode<'r, R::Database> + Type<R::Database>,
{
    rows.iter()
        .map(|row| {
            let id: String = row
                .try_get("user_id")
                .map_err(|e| product_updates_error("decode", e))?;
            Uuid::parse_str(&id).map_err(|e| product_updates_error("decode", e))
        })
        .collect()
}

/// Append one receipt: `$1` tenant, `$2` user, `$3` the state set, `$4`
/// source, `$5` surface, `$6` locale, `$7` wording version, `$8` when.
pub(crate) const INSERT_PRODUCT_UPDATE_CONSENT_SQL: &str = r"
            INSERT INTO product_update_consent_events
                (tenant_id, user_id, email_frequency, source, surface, locale,
                 wording_version, occurred_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ";

/// The error for a read or write of these tables that failed.
pub(crate) fn product_updates_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!(
        "Failed to {action} the What's New email choice: {e}"
    ))
}

/// The choice a [`GET_PRODUCT_UPDATES_SQL`] row holds, or the default when the
/// person has no row.
///
/// # Errors
/// A database error for a column that cannot be decoded, or a frequency the
/// table's CHECK should have refused.
pub(crate) fn preferences_from_row<R>(row: Option<&R>) -> AppResult<ProductUpdatePreferences>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> String: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Timestamp: Decode<'r, R::Database> + Type<R::Database>,
{
    let Some(row) = row else {
        return Ok(ProductUpdatePreferences::default());
    };
    let frequency: String = row
        .try_get("email_frequency")
        .map_err(|e| product_updates_error("decode", e))?;
    let email_frequency = ProductUpdateEmailFrequency::parse(&frequency).ok_or_else(|| {
        AppError::database(format!(
            "product_update_preferences.email_frequency {frequency:?} is not readable"
        ))
    })?;
    Ok(ProductUpdatePreferences {
        email_frequency,
        ask_seen_at: row
            .try_get::<Option<Timestamp>, _>("ask_seen_at")
            .map_err(|e| product_updates_error("decode", e))?,
    })
}

/// Emit the whole [`ProductUpdatesRepository`] implementation for one backend
/// type.
///
/// `$ids` is the codec in [`super::uuid_columns`] for how that backend's id
/// columns bind. The invoking shell must `use` every statement and helper
/// named here.
macro_rules! impl_product_updates_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl ProductUpdatesRepository for $ty {
            async fn get(&self, user_id: Uuid) -> AppResult<ProductUpdatePreferences> {
                let row = sqlx::query(GET_PRODUCT_UPDATES_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| product_updates_error("read", e))?;
                preferences_from_row(row.as_ref())
            }

            async fn set(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                frequency: ProductUpdateEmailFrequency,
                source: ProductUpdateConsentSource,
                surface: ProductUpdateSurface,
                locale: &str,
            ) -> AppResult<ProductUpdatePreferences> {
                let now = Timestamp::now();
                let answered = source.answers_the_ask().then_some(now);
                let mut tx = self
                    .pool()
                    .begin()
                    .await
                    .map_err(|e| product_updates_error("begin storing", e))?;
                sqlx::query(SET_PRODUCT_UPDATES_SQL)
                    .bind($ids::bind(user_id))
                    .bind(frequency.as_str())
                    .bind(answered)
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| product_updates_error("store", e))?;
                sqlx::query(INSERT_PRODUCT_UPDATE_CONSENT_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(frequency.as_str())
                    .bind(source.as_str())
                    .bind(surface.as_str())
                    .bind(Some(locale))
                    .bind(Some(PRODUCT_UPDATES_WORDING_VERSION))
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| product_updates_error("record the receipt of", e))?;
                let row = sqlx::query(GET_PRODUCT_UPDATES_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| product_updates_error("read", e))?;
                let stored = preferences_from_row(row.as_ref())?;
                tx.commit()
                    .await
                    .map_err(|e| product_updates_error("commit", e))?;
                Ok(stored)
            }

            async fn dismiss_ask(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                surface: ProductUpdateSurface,
                locale: &str,
            ) -> AppResult<ProductUpdatePreferences> {
                let now = Timestamp::now();
                let mut tx = self
                    .pool()
                    .begin()
                    .await
                    .map_err(|e| product_updates_error("begin storing", e))?;
                sqlx::query(MARK_ASK_SEEN_SQL)
                    .bind($ids::bind(user_id))
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| product_updates_error("store", e))?;
                let row = sqlx::query(GET_PRODUCT_UPDATES_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| product_updates_error("read", e))?;
                let stored = preferences_from_row(row.as_ref())?;
                // Only a choice that is still off is the "not now" receipt; an
                // email chosen in Settings stands, and nothing changed.
                if stored.email_frequency == ProductUpdateEmailFrequency::Off {
                    sqlx::query(INSERT_PRODUCT_UPDATE_CONSENT_SQL)
                        .bind($ids::bind(tenant_id.as_uuid()))
                        .bind($ids::bind(user_id))
                        .bind(ProductUpdateEmailFrequency::Off.as_str())
                        .bind(ProductUpdateConsentSource::InAppAsk.as_str())
                        .bind(surface.as_str())
                        .bind(Some(locale))
                        .bind(Some(PRODUCT_UPDATES_WORDING_VERSION))
                        .bind(now)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| product_updates_error("record the receipt of", e))?;
                }
                tx.commit()
                    .await
                    .map_err(|e| product_updates_error("commit", e))?;
                Ok(stored)
            }

            async fn mark_ask_seen(&self, user_id: Uuid) -> AppResult<()> {
                sqlx::query(MARK_ASK_SEEN_SQL)
                    .bind($ids::bind(user_id))
                    .bind(Timestamp::now())
                    .execute(self.pool())
                    .await
                    .map_err(|e| product_updates_error("store", e))?;
                Ok(())
            }

            async fn list_opted_in(&self, after: Option<Uuid>, limit: i64) -> AppResult<Vec<Uuid>> {
                let rows = sqlx::query(LIST_OPTED_IN_SQL)
                    .bind($ids::bind_opt(after))
                    .bind(limit)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| product_updates_error("list", e))?;
                user_ids(&rows)
            }

            async fn list_opted_out_once_in(
                &self,
                after: Option<Uuid>,
                limit: i64,
            ) -> AppResult<Vec<Uuid>> {
                let rows = sqlx::query(LIST_OPTED_OUT_ONCE_IN_SQL)
                    .bind($ids::bind_opt(after))
                    .bind(limit)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| product_updates_error("list", e))?;
                user_ids(&rows)
            }
        }
    };
}
pub(crate) use impl_product_updates_repository;
