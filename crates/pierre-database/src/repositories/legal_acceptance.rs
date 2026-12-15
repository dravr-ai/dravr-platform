// ABOUTME: Repository trait, statements and shared body for each person's terms and privacy acceptance and its receipts
// ABOUTME: An acceptance stores the standing row and appends its receipt in one transaction, on both backends (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Terms and privacy acceptance (carnet#1081).
//!
//! **The standing row is the answer, the receipt table is the proof, and they
//! move in one transaction.**
//!
//! - `legal_acceptances` holds one row per person: the versions of the Terms
//!   of Service and the Privacy Policy they last accepted, with the 16+
//!   confirmation, and when. No row means they never accepted.
//! - Every acceptance appends one row to `legal_acceptance_events`, with the
//!   versions, where it was given, which client and the language. The
//!   receipts outlive the account: they keep the proof of acceptance a legal
//!   claim may need (`DELETION_RETAINED` in [`super::user_references`]).
//!
//! Neither table carries a `tenant_id`: every statement is scoped by
//! `user_id`, since the acceptance is the person's whichever tenant they are
//! signed in to.
//!
//! [`LegalAcceptanceRepository::legal_status`] is the read every surface
//! shares: the session payload, the accept screens and the gate that refuses
//! a credential whose account has no acceptance in force. It reads the
//! account's creation date in the same statement, so an account that existed
//! before the gate is asked but never refused wherever the status is read
//! ([`AccountOrigin`]).

use std::fmt::Display;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    AccountOrigin, LegalAcceptance, LegalAcceptanceSource, LegalAcceptanceSurface,
    LegalRequirement, LegalStatus,
};
use sqlx::{ColumnIndex, Decode, Row, Type};
use uuid::Uuid;

/// Read and record a person's acceptance of the legal documents.
#[async_trait]
pub trait LegalAcceptanceRepository: Send + Sync {
    /// What the legal status is decided from: the person's standing
    /// acceptance and whether their account existed before the gate.
    ///
    /// # Errors
    /// Returns an error when the acceptance or the account cannot be read.
    async fn get_legal_standing(&self, user_id: Uuid) -> AppResult<LegalStanding>;

    /// The person's legal status now under the current requirement, as the
    /// session and sign-in responses carry it and the gate reads it.
    ///
    /// # Errors
    /// Returns an error when the acceptance cannot be read.
    async fn legal_status(&self, user_id: Uuid) -> AppResult<LegalStatus> {
        self.legal_status_under(user_id, LegalRequirement::CURRENT, Timestamp::now())
            .await
    }

    /// The person's legal status at `now` under `required`.
    ///
    /// # Errors
    /// Returns an error when the acceptance cannot be read.
    async fn legal_status_under(
        &self,
        user_id: Uuid,
        required: LegalRequirement,
        now: Timestamp,
    ) -> AppResult<LegalStatus> {
        let standing = self.get_legal_standing(user_id).await?;
        Ok(LegalStatus::under(
            required,
            standing.accepted.as_ref(),
            standing.origin,
            now,
        ))
    }

    /// What the person must still accept: the current requirement when they
    /// never accepted or accepted other versions, `None` when they accepted
    /// the current ones.
    ///
    /// # Errors
    /// Returns an error when the acceptance cannot be read.
    async fn outstanding_legal(&self, user_id: Uuid) -> AppResult<Option<LegalRequirement>> {
        let status = self.legal_status(user_id).await?;
        Ok(status.outstanding.then_some(status.required))
    }

    /// Store the acceptance of `terms_version` and `privacy_version` with the
    /// 16+ confirmation, replacing any earlier one, and append its receipt,
    /// in one transaction. Answers with the acceptance as it now stands.
    ///
    /// The caller has checked the versions and the age confirmation; this
    /// records what it is handed.
    async fn record_legal_acceptance(
        &self,
        user_id: Uuid,
        terms_version: &str,
        privacy_version: &str,
        source: LegalAcceptanceSource,
        surface: LegalAcceptanceSurface,
        locale: Option<&str>,
    ) -> AppResult<LegalAcceptance>;
}

/// What [`LegalAcceptanceRepository::legal_status_under`] decides from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegalStanding {
    /// The standing acceptance, `None` when the person never accepted.
    pub accepted: Option<LegalAcceptance>,
    /// Whether the account existed before the gate. An account with no users
    /// row is [`AccountOrigin::New`]: nothing vouches that it predates it.
    pub origin: AccountOrigin,
}

/// The account's creation date with its standing row, if any: `$1` user.
/// The date is compared in Rust after decoding, since `SQLite` stores it as
/// text and Postgres as a timestamp.
pub(crate) const GET_LEGAL_STANDING_SQL: &str = r"
            SELECT u.created_at AS account_created_at,
                   la.terms_version, la.privacy_version, la.accepted_at
            FROM users u
            LEFT JOIN legal_acceptances la ON la.user_id = u.id
            WHERE u.id = $1
            ";

/// The person's standing row. `$n` placeholders throughout: sqlx accepts them
/// on `SQLite` as well as Postgres, so one statement serves both backends.
pub(crate) const GET_LEGAL_ACCEPTANCE_SQL: &str = r"
            SELECT terms_version, privacy_version, accepted_at
            FROM legal_acceptances
            WHERE user_id = $1
            ";

/// Store an acceptance, replacing any earlier one: `$1` user, `$2` terms
/// version, `$3` privacy version, `$4` the age confirmation (always true; the
/// table's CHECK refuses anything else), `$5` when.
pub(crate) const UPSERT_LEGAL_ACCEPTANCE_SQL: &str = r"
            INSERT INTO legal_acceptances
                (user_id, terms_version, privacy_version, age_16_plus, accepted_at)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (user_id) DO UPDATE SET
                terms_version = EXCLUDED.terms_version,
                privacy_version = EXCLUDED.privacy_version,
                age_16_plus = EXCLUDED.age_16_plus,
                accepted_at = EXCLUDED.accepted_at
            ";

/// Append one receipt: `$1` user, `$2` terms version, `$3` privacy version,
/// `$4` the age confirmation, `$5` source, `$6` surface, `$7` locale, `$8`
/// when.
pub(crate) const INSERT_LEGAL_ACCEPTANCE_EVENT_SQL: &str = r"
            INSERT INTO legal_acceptance_events
                (user_id, terms_version, privacy_version, age_16_plus, source,
                 surface, locale, occurred_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ";

/// The error for a read or write of these tables that failed.
pub(crate) fn legal_acceptance_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to {action} the legal acceptance: {e}"))
}

/// The acceptance a [`GET_LEGAL_ACCEPTANCE_SQL`] row holds, `None` when the
/// person has no row.
///
/// # Errors
/// A database error for a column that cannot be decoded.
pub(crate) fn acceptance_from_row<R>(row: Option<&R>) -> AppResult<Option<LegalAcceptance>>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> String: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Timestamp: Decode<'r, R::Database> + Type<R::Database>,
{
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(LegalAcceptance {
        terms_version: row
            .try_get("terms_version")
            .map_err(|e| legal_acceptance_error("decode", e))?,
        privacy_version: row
            .try_get("privacy_version")
            .map_err(|e| legal_acceptance_error("decode", e))?,
        accepted_at: row
            .try_get("accepted_at")
            .map_err(|e| legal_acceptance_error("decode", e))?,
    }))
}

/// The standing a [`GET_LEGAL_STANDING_SQL`] row holds. No row means no
/// account: [`AccountOrigin::New`], with nothing accepted.
///
/// # Errors
/// A database error for a column that cannot be decoded, or an acceptance
/// row missing one of its columns.
pub(crate) fn standing_from_row<R>(row: Option<&R>) -> AppResult<LegalStanding>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> Option<String>: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Option<Timestamp>: Decode<'r, R::Database> + Type<R::Database>,
{
    let Some(row) = row else {
        return Ok(LegalStanding {
            accepted: None,
            origin: AccountOrigin::New,
        });
    };
    let column = |name: &str| -> AppResult<Option<String>> {
        row.try_get(name)
            .map_err(|e| legal_acceptance_error("decode", e))
    };
    let created_at: Option<Timestamp> = row
        .try_get("account_created_at")
        .map_err(|e| legal_acceptance_error("decode", e))?;
    let accepted_at: Option<Timestamp> = row
        .try_get("accepted_at")
        .map_err(|e| legal_acceptance_error("decode", e))?;
    let accepted = match (
        column("terms_version")?,
        column("privacy_version")?,
        accepted_at,
    ) {
        (Some(terms_version), Some(privacy_version), Some(accepted_at)) => Some(LegalAcceptance {
            terms_version,
            privacy_version,
            accepted_at,
        }),
        (None, None, None) => None,
        _ => {
            return Err(legal_acceptance_error(
                "decode",
                "an acceptance row is missing a column",
            ))
        }
    };
    Ok(LegalStanding {
        accepted,
        origin: AccountOrigin::of(created_at),
    })
}

/// Emit the whole [`LegalAcceptanceRepository`] implementation for one
/// backend type.
///
/// `$ids` is the codec in [`super::uuid_columns`] for how that backend's id
/// columns bind. The invoking shell must `use` every statement and helper
/// named here.
macro_rules! impl_legal_acceptance_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl LegalAcceptanceRepository for $ty {
            async fn get_legal_standing(&self, user_id: Uuid) -> AppResult<LegalStanding> {
                let row = sqlx::query(GET_LEGAL_STANDING_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| legal_acceptance_error("read", e))?;
                standing_from_row(row.as_ref())
            }

            async fn record_legal_acceptance(
                &self,
                user_id: Uuid,
                terms_version: &str,
                privacy_version: &str,
                source: LegalAcceptanceSource,
                surface: LegalAcceptanceSurface,
                locale: Option<&str>,
            ) -> AppResult<LegalAcceptance> {
                // One instant for the standing row and its receipt.
                let now = Timestamp::now();
                let mut tx = self
                    .pool()
                    .begin()
                    .await
                    .map_err(|e| legal_acceptance_error("begin recording", e))?;
                sqlx::query(UPSERT_LEGAL_ACCEPTANCE_SQL)
                    .bind($ids::bind(user_id))
                    .bind(terms_version)
                    .bind(privacy_version)
                    .bind(true)
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| legal_acceptance_error("store", e))?;
                sqlx::query(INSERT_LEGAL_ACCEPTANCE_EVENT_SQL)
                    .bind($ids::bind(user_id))
                    .bind(terms_version)
                    .bind(privacy_version)
                    .bind(true)
                    .bind(source.as_str())
                    .bind(surface.as_str())
                    .bind(locale)
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| legal_acceptance_error("record the receipt of", e))?;
                let row = sqlx::query(GET_LEGAL_ACCEPTANCE_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| legal_acceptance_error("read", e))?;
                let stored = acceptance_from_row(row.as_ref())?.ok_or_else(|| {
                    legal_acceptance_error("read back", "the row just stored is missing")
                })?;
                tx.commit()
                    .await
                    .map_err(|e| legal_acceptance_error("commit", e))?;
                Ok(stored)
            }
        }
    };
}
pub(crate) use impl_legal_acceptance_repository;
