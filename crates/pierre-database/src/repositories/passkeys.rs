// ABOUTME: Repository traits, statements and shared bodies for passkeys, their WebAuthn ceremonies and the emailed enrolment links
// ABOUTME: Every statement is scoped by user_id; a ceremony is taken once and a link redeemed once, each in one statement (carnet#1849)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Passkeys (carnet#1849).
//!
//! - `user_passkeys` holds each passkey a person registered: the serialized
//!   `webauthn_rs::Passkey` (a public key, its counter and flags, nothing
//!   secret), the name they typed, and `approves_after`, the end of the 24 h
//!   hold before which the passkey signs in but approves neither T2 sharing
//!   nor agent-write.
//! - `passkey_ceremonies` holds the server side of a ceremony in flight. It
//!   is single-use: [`PasskeyCeremonyRepository::take_passkey_ceremony`]
//!   deletes the row it returns, in the same statement, and only while it is
//!   unexpired.
//! - `passkey_enrolment_links` holds the emailed enrolment and recovery
//!   links. They are `<selector>.<verifier>` link tokens like every other
//!   emailed link: the selector in clear, only the SHA-256 of the verifier,
//!   and redemption through the one body they all share
//!   ([`link_token_consume`](super::link_token_consume)): a wrong verifier
//!   costs an attempt, the cap spends the link, and only one redemption
//!   claims it.
//!
//! None of the tables carries a `tenant_id`: a sign-in method belongs to the
//! person, whichever tenant they are signed in to, as
//! `user_federated_identities` does. `$n` placeholders throughout: sqlx
//! accepts them on `SQLite` as well as Postgres. Instants bind as a
//! `Timestamp`, a `TIMESTAMPTZ` on Postgres and on `SQLite` the UTC RFC 3339
//! text that sorts in time order, so `<` and `>` compare instants on both.

use std::fmt::Display;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use secrecy::SecretString;
use sqlx::{ColumnIndex, Decode, Row, Type};
use uuid::Uuid;

use super::link_token_consume::{
    link_token_check_sql, link_token_guess_sql, LinkTokenTable, LINK_TOKEN_MAX_ATTEMPTS,
};

/// A passkey a person registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPasskey {
    /// The `WebAuthn` credential id, base64url
    pub id: String,
    /// The person it signs in
    pub user_id: Uuid,
    /// The serialized `webauthn_rs::Passkey`: public key, counter and flags
    pub passkey: String,
    /// The label the athlete typed for it
    pub name: String,
    /// Before this instant the passkey may sign in but may not approve T2
    /// sharing or agent-write
    pub approves_after: Timestamp,
    /// When it was registered
    pub created_at: Timestamp,
    /// Its last assertion; `None` until the first
    pub last_used_at: Option<Timestamp>,
}

/// What a `WebAuthn` ceremony does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasskeyCeremonyKind {
    /// Registering a new passkey
    Register,
    /// An assertion by a registered passkey
    Authenticate,
}

impl PasskeyCeremonyKind {
    /// The stored form, as the table's CHECK lists it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Register => "register",
            Self::Authenticate => "authenticate",
        }
    }

    /// The kind a stored value names.
    ///
    /// # Errors
    /// A database error for a value the table's CHECK does not allow.
    pub fn from_stored(value: &str) -> AppResult<Self> {
        match value {
            "register" => Ok(Self::Register),
            "authenticate" => Ok(Self::Authenticate),
            other => Err(passkey_error(
                "decode",
                format!("unknown ceremony kind {other:?}"),
            )),
        }
    }
}

/// The server side of a `WebAuthn` ceremony in flight.
#[derive(Debug, Clone)]
pub struct PasskeyCeremony {
    /// A random id, the only part the browser holds
    pub id: String,
    /// The person running the ceremony
    pub user_id: Uuid,
    /// Registration or assertion
    pub kind: PasskeyCeremonyKind,
    /// The serialized webauthn-rs ceremony state, which holds the challenge
    pub state: SecretString,
    /// What the ceremony is bound to, such as the review digest of the grant
    /// an approval assertion is for
    pub binding: Option<String>,
    /// After this instant the ceremony can no longer be finished
    pub expires_at: Timestamp,
}

/// What an emailed passkey link opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasskeyLinkPurpose {
    /// Add a passkey
    Enrol,
    /// Add a passkey and revoke the account's others
    Recover,
}

impl PasskeyLinkPurpose {
    /// The stored form, as the table's CHECK lists it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enrol => "enrol",
            Self::Recover => "recover",
        }
    }

    /// The purpose a stored value names.
    ///
    /// # Errors
    /// A database error for a value the table's CHECK does not allow.
    pub fn from_stored(value: &str) -> AppResult<Self> {
        match value {
            "enrol" => Ok(Self::Enrol),
            "recover" => Ok(Self::Recover),
            other => Err(passkey_error(
                "decode",
                format!("unknown enrolment link purpose {other:?}"),
            )),
        }
    }
}

/// A single-use link to store as it is emailed to the account address
/// before a passkey is enrolled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewPasskeyEnrolmentLink<'link> {
    /// The account the link is sent for
    pub user_id: Uuid,
    /// Enrolment or recovery
    pub purpose: PasskeyLinkPurpose,
    /// The token's selector half, stored in clear
    pub selector: &'link str,
    /// The SHA-256 of the token's verifier half, never the verifier
    pub verifier_hash: &'link str,
    /// After this instant the link opens nothing
    pub expires_at: Timestamp,
}

/// What a redeemed link was sent for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasskeyEnrolmentLink {
    /// The account the link was sent for
    pub user_id: Uuid,
    /// Enrolment or recovery
    pub purpose: PasskeyLinkPurpose,
    /// When the link would have expired
    pub expires_at: Timestamp,
}

/// Read and change the passkeys a person registered.
#[async_trait]
pub trait UserPasskeyRepository: Send + Sync {
    /// Store a newly registered passkey.
    async fn insert_passkey(&self, passkey: &UserPasskey) -> AppResult<()>;

    /// Store a passkey registered to recover the account, and remove every
    /// other passkey the person holds, in one transaction: either the new
    /// passkey replaces them all or nothing changes. Answers how many went.
    async fn insert_passkey_replacing_others(&self, passkey: &UserPasskey) -> AppResult<u64>;

    /// The person's passkeys, oldest first.
    async fn list_passkeys(&self, user_id: Uuid) -> AppResult<Vec<UserPasskey>>;

    /// The person's passkey with credential id `id`; `None` when they hold
    /// none by that id.
    async fn get_passkey(&self, id: &str, user_id: Uuid) -> AppResult<Option<UserPasskey>>;

    /// After an assertion: store the passkey as webauthn-rs updated it (its
    /// counter) and when it was used. Answers whether the person held it.
    async fn update_passkey_after_use(
        &self,
        id: &str,
        user_id: Uuid,
        passkey: &str,
        last_used_at: Timestamp,
    ) -> AppResult<bool>;

    /// Remove one of the person's passkeys. Answers whether they held it.
    async fn delete_passkey(&self, id: &str, user_id: Uuid) -> AppResult<bool>;
}

/// Store and finish `WebAuthn` ceremonies, each once.
#[async_trait]
pub trait PasskeyCeremonyRepository: Send + Sync {
    /// Store a ceremony just begun.
    async fn insert_passkey_ceremony(&self, ceremony: &PasskeyCeremony) -> AppResult<()>;

    /// Take the person's ceremony `id` to finish it: the row is deleted and
    /// returned in one statement, and only while it is unexpired at `now`,
    /// so a ceremony is finished at most once. `None` for an unknown,
    /// another person's, an already taken or an expired ceremony; an expired
    /// one stays for [`Self::delete_expired_passkey_ceremonies`].
    async fn take_passkey_ceremony(
        &self,
        id: &str,
        user_id: Uuid,
        now: Timestamp,
    ) -> AppResult<Option<PasskeyCeremony>>;

    /// Sweep every ceremony expired at `now`. Answers how many went.
    async fn delete_expired_passkey_ceremonies(&self, now: Timestamp) -> AppResult<u64>;
}

/// Store and redeem the emailed passkey enrolment links, each once.
#[async_trait]
pub trait PasskeyEnrolmentLinkRepository: Send + Sync {
    /// Store a link just emailed.
    async fn insert_passkey_enrolment_link(
        &self,
        link: &NewPasskeyEnrolmentLink<'_>,
    ) -> AppResult<()>;

    /// Redeem the link behind `selector` with the hash of its verifier half,
    /// through the consume every link token shares: one attempt is spent per
    /// call, the hash is compared in constant time, and the link is marked
    /// used once, while unexpired and under the attempt cap.
    ///
    /// # Errors
    /// One not-found error for an unknown, expired, used or locked link and
    /// for a wrong verifier, so the caller cannot tell which it hit.
    async fn redeem_passkey_enrolment_link(
        &self,
        selector: &str,
        verifier_hash: &str,
    ) -> AppResult<PasskeyEnrolmentLink>;

    /// What the live link behind `selector` opens, when `verifier_hash` is
    /// its verifier's, without redeeming it: a page reload or a mail scanner
    /// spends nothing. A wrong verifier costs an attempt as a redemption's
    /// does, and the cap spends the link.
    ///
    /// # Errors
    /// The same single not-found error as [`Self::redeem_passkey_enrolment_link`].
    async fn check_passkey_enrolment_link(
        &self,
        selector: &str,
        verifier_hash: &str,
    ) -> AppResult<PasskeyEnrolmentLink>;

    /// How many links were sent for the person since `since`, used or not:
    /// the hourly budget of enrolment emails.
    async fn count_recent_passkey_enrolment_links(
        &self,
        user_id: Uuid,
        since: Timestamp,
    ) -> AppResult<i64>;

    /// Sweep every link expired at `now`, used or not. Answers how many went.
    async fn delete_expired_passkey_enrolment_links(&self, now: Timestamp) -> AppResult<u64>;
}

/// Store a passkey: `$1` id, `$2` user, `$3` passkey, `$4` name, `$5`
/// `approves_after`, `$6` `created_at`, `$7` `last_used_at`.
pub(crate) const INSERT_PASSKEY_SQL: &str = r"
            INSERT INTO user_passkeys
                (id, user_id, passkey, name, approves_after, created_at, last_used_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ";

/// The person `$1`'s passkeys, oldest first.
pub(crate) const LIST_PASSKEYS_SQL: &str = r"
            SELECT id, user_id, passkey, name, approves_after, created_at, last_used_at
            FROM user_passkeys
            WHERE user_id = $1
            ORDER BY created_at, id
            ";

/// The passkey `$1` of person `$2`.
pub(crate) const GET_PASSKEY_SQL: &str = r"
            SELECT id, user_id, passkey, name, approves_after, created_at, last_used_at
            FROM user_passkeys
            WHERE id = $1 AND user_id = $2
            ";

/// After an assertion: `$1` the updated passkey, `$2` when, `$3` id, `$4`
/// user.
pub(crate) const UPDATE_PASSKEY_AFTER_USE_SQL: &str = r"
            UPDATE user_passkeys
            SET passkey = $1, last_used_at = $2
            WHERE id = $3 AND user_id = $4
            ";

/// Remove the passkey `$1` of person `$2`.
pub(crate) const DELETE_PASSKEY_SQL: &str = r"
            DELETE FROM user_passkeys
            WHERE id = $1 AND user_id = $2
            ";

/// Remove every passkey of person `$1` but `$2`, the one that replaces them.
pub(crate) const DELETE_OTHER_PASSKEYS_SQL: &str = r"
            DELETE FROM user_passkeys
            WHERE user_id = $1 AND id <> $2
            ";

/// Store a ceremony: `$1` id, `$2` user, `$3` kind, `$4` state, `$5`
/// binding, `$6` `expires_at`.
pub(crate) const INSERT_CEREMONY_SQL: &str = r"
            INSERT INTO passkey_ceremonies
                (id, user_id, kind, state, binding, expires_at)
            VALUES ($1, $2, $3, $4, $5, $6)
            ";

/// Take the ceremony `$1` of person `$2` while it is unexpired at `$3`.
pub(crate) const TAKE_CEREMONY_SQL: &str = r"
            DELETE FROM passkey_ceremonies
            WHERE id = $1 AND user_id = $2 AND expires_at > $3
            RETURNING id, user_id, kind, state, binding, expires_at
            ";

/// Sweep every ceremony expired at `$1`.
pub(crate) const DELETE_EXPIRED_CEREMONIES_SQL: &str = r"
            DELETE FROM passkey_ceremonies
            WHERE expires_at <= $1
            ";

/// Store a link: `$1` id, `$2` user, `$3` purpose, `$4` selector, `$5`
/// verifier hash, `$6` `expires_at`, `$7` `created_at`.
pub(crate) const INSERT_ENROLMENT_LINK_SQL: &str = r"
            INSERT INTO passkey_enrolment_links
                (id, user_id, purpose, selector, token_hash, expires_at, created_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ";

/// How an enrolment link is redeemed ([`consume_link_token`](super::link_token_consume)).
pub(crate) const ENROLMENT_LINK_TOKEN: LinkTokenTable = LinkTokenTable {
    guess_sql: link_token_guess_sql!(
        "passkey_enrolment_links",
        "used_at IS NULL",
        "user_id, purpose, expires_at"
    ),
    lock_sql: "UPDATE passkey_enrolment_links SET used_at = $1 \
               WHERE selector = $2 AND used_at IS NULL AND attempt_count >= $3",
    claim_sql: "UPDATE passkey_enrolment_links SET used_at = $1 \
                WHERE selector = $2 AND used_at IS NULL",
    invalid: invalid_enrolment_link,
    what: "passkey enrolment link",
    max_attempts: LINK_TOKEN_MAX_ATTEMPTS,
};

/// Read the live link behind selector `$1` at `$2` under the cap `$3`
/// without spending anything ([`check_link_token`](super::link_token_consume)).
pub(crate) const CHECK_ENROLMENT_LINK_SQL: &str = link_token_check_sql!(
    "passkey_enrolment_links",
    "used_at IS NULL",
    "user_id, purpose, expires_at"
);

/// How many links were sent for person `$1` since `$2`.
pub(crate) const COUNT_RECENT_ENROLMENT_LINKS_SQL: &str = r"
            SELECT COUNT(*) AS sent FROM passkey_enrolment_links
            WHERE user_id = $1 AND created_at > $2
            ";

/// One error for every way a redemption fails (unknown, expired, used,
/// locked out, wrong verifier), so the page never reveals which it hit.
pub(crate) fn invalid_enrolment_link() -> AppError {
    AppError::not_found("Passkey link is invalid, expired, or already used")
}

/// Sweep every link expired at `$1`.
pub(crate) const DELETE_EXPIRED_ENROLMENT_LINKS_SQL: &str = r"
            DELETE FROM passkey_enrolment_links
            WHERE expires_at <= $1
            ";

/// The error for a read or write of these tables that failed.
pub(crate) fn passkey_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to {action} passkey data: {e}"))
}

/// The passkey a [`LIST_PASSKEYS_SQL`] row holds, with its `user_id`
/// already read through the backend's codec.
///
/// # Errors
/// A database error for a column that cannot be decoded.
pub(crate) fn passkey_from_row<R>(row: &R, user_id: Uuid) -> AppResult<UserPasskey>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> String: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Timestamp: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Option<Timestamp>: Decode<'r, R::Database> + Type<R::Database>,
{
    let decode = |e| passkey_error("decode", e);
    Ok(UserPasskey {
        id: row.try_get("id").map_err(decode)?,
        user_id,
        passkey: row.try_get("passkey").map_err(decode)?,
        name: row.try_get("name").map_err(decode)?,
        approves_after: row.try_get("approves_after").map_err(decode)?,
        created_at: row.try_get("created_at").map_err(decode)?,
        last_used_at: row.try_get("last_used_at").map_err(decode)?,
    })
}

/// The ceremony a [`TAKE_CEREMONY_SQL`] row holds, with its `user_id`
/// already read through the backend's codec.
///
/// # Errors
/// A database error for a column that cannot be decoded.
pub(crate) fn ceremony_from_row<R>(row: &R, user_id: Uuid) -> AppResult<PasskeyCeremony>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> String: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Option<String>: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Timestamp: Decode<'r, R::Database> + Type<R::Database>,
{
    let decode = |e| passkey_error("decode", e);
    let kind: String = row.try_get("kind").map_err(decode)?;
    Ok(PasskeyCeremony {
        id: row.try_get("id").map_err(decode)?,
        user_id,
        kind: PasskeyCeremonyKind::from_stored(&kind)?,
        state: SecretString::from(row.try_get::<String, _>("state").map_err(decode)?),
        binding: row.try_get("binding").map_err(decode)?,
        expires_at: row.try_get("expires_at").map_err(decode)?,
    })
}

/// The link an [`ENROLMENT_LINK_TOKEN`] guess row holds, with its `user_id`
/// already read through the backend's codec.
///
/// # Errors
/// A database error for a column that cannot be decoded.
pub(crate) fn enrolment_link_from_row<R>(row: &R, user_id: Uuid) -> AppResult<PasskeyEnrolmentLink>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> String: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Timestamp: Decode<'r, R::Database> + Type<R::Database>,
{
    let decode = |e| passkey_error("decode", e);
    let purpose: String = row.try_get("purpose").map_err(decode)?;
    Ok(PasskeyEnrolmentLink {
        user_id,
        purpose: PasskeyLinkPurpose::from_stored(&purpose)?,
        expires_at: row.try_get("expires_at").map_err(decode)?,
    })
}

/// Emit the [`UserPasskeyRepository`], [`PasskeyCeremonyRepository`] and
/// [`PasskeyEnrolmentLinkRepository`] implementations for one backend type.
///
/// `$ids` is the codec in [`super::uuid_columns`] for how that backend's id
/// columns bind and read. The invoking shell must `use` every statement and
/// helper named here, `consume_link_token`, `check_link_token` and
/// `sqlx::Row` included.
macro_rules! impl_passkey_repositories {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl UserPasskeyRepository for $ty {
            async fn insert_passkey(&self, passkey: &UserPasskey) -> AppResult<()> {
                sqlx::query(INSERT_PASSKEY_SQL)
                    .bind(&passkey.id)
                    .bind($ids::bind(passkey.user_id))
                    .bind(&passkey.passkey)
                    .bind(&passkey.name)
                    .bind(passkey.approves_after)
                    .bind(passkey.created_at)
                    .bind(passkey.last_used_at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| passkey_error("store", e))?;
                Ok(())
            }

            async fn insert_passkey_replacing_others(
                &self,
                passkey: &UserPasskey,
            ) -> AppResult<u64> {
                let mut tx = self
                    .pool()
                    .begin()
                    .await
                    .map_err(|e| passkey_error("begin replacing the passkeys of", e))?;
                sqlx::query(INSERT_PASSKEY_SQL)
                    .bind(&passkey.id)
                    .bind($ids::bind(passkey.user_id))
                    .bind(&passkey.passkey)
                    .bind(&passkey.name)
                    .bind(passkey.approves_after)
                    .bind(passkey.created_at)
                    .bind(passkey.last_used_at)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| passkey_error("store", e))?;
                let removed = sqlx::query(DELETE_OTHER_PASSKEYS_SQL)
                    .bind($ids::bind(passkey.user_id))
                    .bind(&passkey.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| passkey_error("revoke", e))?;
                tx.commit()
                    .await
                    .map_err(|e| passkey_error("commit replacing the passkeys of", e))?;
                Ok(removed.rows_affected())
            }

            async fn list_passkeys(&self, user_id: Uuid) -> AppResult<Vec<UserPasskey>> {
                let rows = sqlx::query(LIST_PASSKEYS_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| passkey_error("list", e))?;
                rows.iter()
                    .map(|row| passkey_from_row(row, $ids::read(row, "user_id")?))
                    .collect()
            }

            async fn get_passkey(&self, id: &str, user_id: Uuid) -> AppResult<Option<UserPasskey>> {
                let row = sqlx::query(GET_PASSKEY_SQL)
                    .bind(id)
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| passkey_error("read", e))?;
                row.map(|row| passkey_from_row(&row, $ids::read(&row, "user_id")?))
                    .transpose()
            }

            async fn update_passkey_after_use(
                &self,
                id: &str,
                user_id: Uuid,
                passkey: &str,
                last_used_at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(UPDATE_PASSKEY_AFTER_USE_SQL)
                    .bind(passkey)
                    .bind(last_used_at)
                    .bind(id)
                    .bind($ids::bind(user_id))
                    .execute(self.pool())
                    .await
                    .map_err(|e| passkey_error("update", e))?;
                Ok(result.rows_affected() > 0)
            }

            async fn delete_passkey(&self, id: &str, user_id: Uuid) -> AppResult<bool> {
                let result = sqlx::query(DELETE_PASSKEY_SQL)
                    .bind(id)
                    .bind($ids::bind(user_id))
                    .execute(self.pool())
                    .await
                    .map_err(|e| passkey_error("delete", e))?;
                Ok(result.rows_affected() > 0)
            }
        }

        #[async_trait::async_trait]
        impl PasskeyCeremonyRepository for $ty {
            async fn insert_passkey_ceremony(&self, ceremony: &PasskeyCeremony) -> AppResult<()> {
                sqlx::query(INSERT_CEREMONY_SQL)
                    .bind(&ceremony.id)
                    .bind($ids::bind(ceremony.user_id))
                    .bind(ceremony.kind.as_str())
                    .bind(ceremony.state.expose_secret())
                    .bind(ceremony.binding.as_deref())
                    .bind(ceremony.expires_at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| passkey_error("store the ceremony of", e))?;
                Ok(())
            }

            async fn take_passkey_ceremony(
                &self,
                id: &str,
                user_id: Uuid,
                now: Timestamp,
            ) -> AppResult<Option<PasskeyCeremony>> {
                let row = sqlx::query(TAKE_CEREMONY_SQL)
                    .bind(id)
                    .bind($ids::bind(user_id))
                    .bind(now)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| passkey_error("take the ceremony of", e))?;
                row.map(|row| ceremony_from_row(&row, $ids::read(&row, "user_id")?))
                    .transpose()
            }

            async fn delete_expired_passkey_ceremonies(&self, now: Timestamp) -> AppResult<u64> {
                let result = sqlx::query(DELETE_EXPIRED_CEREMONIES_SQL)
                    .bind(now)
                    .execute(self.pool())
                    .await
                    .map_err(|e| passkey_error("sweep the ceremonies of", e))?;
                Ok(result.rows_affected())
            }
        }

        #[async_trait::async_trait]
        impl PasskeyEnrolmentLinkRepository for $ty {
            async fn insert_passkey_enrolment_link(
                &self,
                link: &NewPasskeyEnrolmentLink<'_>,
            ) -> AppResult<()> {
                sqlx::query(INSERT_ENROLMENT_LINK_SQL)
                    .bind(Uuid::new_v4().to_string())
                    .bind($ids::bind(link.user_id))
                    .bind(link.purpose.as_str())
                    .bind(link.selector)
                    .bind(link.verifier_hash)
                    .bind(link.expires_at)
                    .bind(Timestamp::now())
                    .execute(self.pool())
                    .await
                    .map_err(|e| passkey_error("store the enrolment link of", e))?;
                Ok(())
            }

            async fn redeem_passkey_enrolment_link(
                &self,
                selector: &str,
                verifier_hash: &str,
            ) -> AppResult<PasskeyEnrolmentLink> {
                let row = consume_link_token!(
                    self.pool(),
                    &ENROLMENT_LINK_TOKEN,
                    selector,
                    verifier_hash
                )?;
                enrolment_link_from_row(&row, $ids::read(&row, "user_id")?)
            }

            async fn check_passkey_enrolment_link(
                &self,
                selector: &str,
                verifier_hash: &str,
            ) -> AppResult<PasskeyEnrolmentLink> {
                let row = check_link_token!(
                    self.pool(),
                    &ENROLMENT_LINK_TOKEN,
                    CHECK_ENROLMENT_LINK_SQL,
                    selector,
                    verifier_hash
                )?;
                enrolment_link_from_row(&row, $ids::read(&row, "user_id")?)
            }

            async fn count_recent_passkey_enrolment_links(
                &self,
                user_id: Uuid,
                since: Timestamp,
            ) -> AppResult<i64> {
                let row = sqlx::query(COUNT_RECENT_ENROLMENT_LINKS_SQL)
                    .bind($ids::bind(user_id))
                    .bind(since)
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| passkey_error("count the enrolment links of", e))?;
                row.try_get::<i64, _>("sent")
                    .map_err(|e| passkey_error("decode", e))
            }

            async fn delete_expired_passkey_enrolment_links(
                &self,
                now: Timestamp,
            ) -> AppResult<u64> {
                let result = sqlx::query(DELETE_EXPIRED_ENROLMENT_LINKS_SQL)
                    .bind(now)
                    .execute(self.pool())
                    .await
                    .map_err(|e| passkey_error("sweep the enrolment links of", e))?;
                Ok(result.rows_affected())
            }
        }
    };
}
pub(crate) use impl_passkey_repositories;
