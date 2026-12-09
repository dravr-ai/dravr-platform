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
use dravr_tronc::dates::{Elapsed, Timestamp};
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
    /// The receipt is dated now, or at the person's latest receipt when that
    /// is later, so ordered by time the receipts end on the stored choice.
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

    /// Store `frequency`, given through an unsubscribe link at `made_at`.
    ///
    /// The choice and its receipt are written in one transaction, only while
    /// the stored choice is still `from` and no receipt is later than
    /// `made_at` by more than `NARROWING_CLOCK_MARGIN_SECONDS`. `None`, with
    /// nothing stored and no receipt, otherwise.
    ///
    /// For a narrowing reported by a webhook that may arrive late or twice:
    /// a choice the person made after it, or a change stored since (an
    /// unsubscribe from everything), is never overwritten. Its receipt
    /// carries the time the person acted, not the time it was processed, so
    /// a narrowing processed late never outranks one they made after it. Two
    /// bounds hold that time: no later than now (an event cannot follow its
    /// delivery), and no earlier than the receipt of the choice it replaced.
    async fn narrow_from_unsubscribe_link(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        from: ProductUpdateEmailFrequency,
        frequency: ProductUpdateEmailFrequency,
        locale: &str,
        made_at: Timestamp,
    ) -> AppResult<Option<ProductUpdatePreferences>>;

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

/// Store a frequency only while the stored one is still `$5` and no receipt is later than `$6`.
///
/// `$1` is the person, `$2` the new frequency, `$3` when the
/// ask was answered (NULL for a change that does not answer it; an ask
/// already answered keeps its first answer), `$4` now. No row is touched
/// once the choice has moved on. The receipts are read by `user_id`, as the
/// choice is the person's whichever tenant recorded it.
///
/// Only a receipt of a choice the person made outranks the narrowing: an
/// earlier narrowing (`unsubscribe_link`) or an account reset never does,
/// so narrowings delivered out of order all apply, to the narrowest.
///
/// Run after [`LOCK_PRODUCT_UPDATES_SQL`] in the same transaction: that
/// waits for a change of the choice in flight, and this statement then reads
/// the receipts it committed (each statement reads what is committed when it
/// starts).
pub(crate) const NARROW_PRODUCT_UPDATES_SQL: &str = r"
            UPDATE product_update_preferences SET
                email_frequency = $2,
                ask_seen_at = COALESCE(ask_seen_at, $3),
                updated_at = $4
            WHERE user_id = $1 AND email_frequency = $5
              AND NOT EXISTS (SELECT 1 FROM product_update_consent_events e
                              WHERE e.user_id = $1 AND e.occurred_at > $6
                                AND e.source NOT IN ('unsubscribe_link', 'account_reset'))
            ";

/// How far a reporting service's clock and this server's may disagree, in seconds.
///
/// The service is Resend. A narrowing this close to a later choice of the
/// person still narrows it: where the order cannot be told, the email is
/// narrowed, never widened.
pub(crate) const NARROWING_CLOCK_MARGIN_SECONDS: i64 = 30;

/// The latest receipt time a narrowing made at `made_at` still overrides:
/// `made_at` plus [`NARROWING_CLOCK_MARGIN_SECONDS`].
pub(crate) fn narrowing_bound(made_at: Timestamp) -> Timestamp {
    made_at
        .checked_add(Elapsed::seconds(NARROWING_CLOCK_MARGIN_SECONDS))
        .unwrap_or(made_at)
}

/// Take the person's row for this transaction without changing it, waiting
/// for a change of the choice still in flight: Postgres locks the row, and
/// `SQLite` holds the one write lock.
pub(crate) const LOCK_PRODUCT_UPDATES_SQL: &str = r"
            UPDATE product_update_preferences SET updated_at = updated_at
            WHERE user_id = $1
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

/// When the person's latest receipt says the choice was made: `$1` the
/// person. Read by `user_id` alone, as the choice is the person's whichever
/// tenant recorded it.
pub(crate) const LATEST_RECEIPT_SQL: &str = r"
            SELECT occurred_at FROM product_update_consent_events
            WHERE user_id = $1
            ORDER BY occurred_at DESC
            LIMIT 1
            ";

/// The time a new receipt carries: `at`, or the person's `latest` receipt
/// when that is later.
///
/// The latest is read once the person's row is held, so a change that
/// committed first is always the one dated first: ordered by time, the
/// receipts end on the choice that is stored.
pub(crate) fn receipt_time(at: Timestamp, latest: Option<Timestamp>) -> Timestamp {
    latest.map_or(at, |latest| latest.max(at))
}

/// The time a [`LATEST_RECEIPT_SQL`] row holds, `None` for a person with no
/// receipt.
///
/// # Errors
/// A database error for a time that cannot be decoded.
pub(crate) fn latest_receipt_from_row<R>(row: Option<&R>) -> AppResult<Option<Timestamp>>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> Timestamp: Decode<'r, R::Database> + Type<R::Database>,
{
    row.map(|row| row.try_get::<Timestamp, _>("occurred_at"))
        .transpose()
        .map_err(|e| product_updates_error("decode", e))
}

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
                // The row is held from here (a first insert included), so
                // every change that committed before this one is read.
                let latest = sqlx::query(LATEST_RECEIPT_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| product_updates_error("read the receipts of", e))?;
                let dated = receipt_time(now, latest_receipt_from_row(latest.as_ref())?);
                sqlx::query(INSERT_PRODUCT_UPDATE_CONSENT_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(frequency.as_str())
                    .bind(source.as_str())
                    .bind(surface.as_str())
                    .bind(Some(locale))
                    .bind(Some(PRODUCT_UPDATES_WORDING_VERSION))
                    .bind(dated)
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

            async fn narrow_from_unsubscribe_link(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                from: ProductUpdateEmailFrequency,
                frequency: ProductUpdateEmailFrequency,
                locale: &str,
                made_at: Timestamp,
            ) -> AppResult<Option<ProductUpdatePreferences>> {
                let source = ProductUpdateConsentSource::UnsubscribeLink;
                let now = Timestamp::now();
                // An event cannot have happened after it was delivered: a
                // time ahead of this server's clock is the reporter's skew.
                let made_at = made_at.min(now);
                let given_by = narrowing_bound(made_at);
                let answered = source.answers_the_ask().then_some(now);
                let mut tx = self
                    .pool()
                    .begin()
                    .await
                    .map_err(|e| product_updates_error("begin storing", e))?;
                sqlx::query(LOCK_PRODUCT_UPDATES_SQL)
                    .bind($ids::bind(user_id))
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| product_updates_error("lock", e))?;
                let moved = sqlx::query(NARROW_PRODUCT_UPDATES_SQL)
                    .bind($ids::bind(user_id))
                    .bind(frequency.as_str())
                    .bind(answered)
                    .bind(now)
                    .bind(from.as_str())
                    .bind(given_by)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| product_updates_error("store", e))?
                    .rows_affected();
                if moved == 0 {
                    // Dropping the transaction rolls it back: nothing changed.
                    return Ok(None);
                }
                // Dated when the person acted, unless that is before the
                // receipt of the choice this narrowing just replaced.
                let latest = sqlx::query(LATEST_RECEIPT_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| product_updates_error("read the receipts of", e))?;
                let dated = receipt_time(made_at, latest_receipt_from_row(latest.as_ref())?);
                sqlx::query(INSERT_PRODUCT_UPDATE_CONSENT_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(frequency.as_str())
                    .bind(source.as_str())
                    .bind(ProductUpdateSurface::Email.as_str())
                    .bind(Some(locale))
                    .bind(Some(PRODUCT_UPDATES_WORDING_VERSION))
                    .bind(dated)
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
                Ok(Some(stored))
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
