// ABOUTME: Repository trait, statements and shared body for the personal calendars an athlete lets Dravr read
// ABOUTME: One row per connected account or link, credentials sealed per row and never events; emitted per backend by macro
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Calendar sources (carnet#2035).
//!
//! An athlete connects the calendars Dravr reads when it plans: a Google or
//! Outlook account, or (later) a subscription link. A source is the
//! connection, never its events: those are read live and kept nowhere. The
//! access token, refresh token and link are sealed under the data key with an
//! AAD bound to the row ([`calendar_source_aad`]), so none opens in another
//! athlete's row, another source's or another column. Every statement filters
//! on the tenant together with the athlete.
//!
//! These are not fitness connections: they never enter `provider_connections`
//! or `user_oauth_tokens`, whose readers take every row for a training-data
//! source.

use std::fmt::{self, Display};

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use crate::backends::shared::encryption::HasEncryption;
use crate::backends::shared::key_material::{
    calendar_source_aad, decrypt_stored_secret, StoredSecretKind,
};
use crate::backends::shared::keyring::SealDomain;

/// Where a calendar source reads from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CalendarSourceKind {
    /// A Google account, through Google Calendar.
    Google,
    /// A Microsoft account, through Microsoft Graph.
    Microsoft,
    /// A subscription link (ICS).
    Link,
}

impl CalendarSourceKind {
    /// The `kind` column value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Microsoft => "microsoft",
            Self::Link => "link",
        }
    }

    /// The kind a stored or requested name stands for.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "google" => Some(Self::Google),
            "microsoft" => Some(Self::Microsoft),
            "link" => Some(Self::Link),
            _ => None,
        }
    }
}

/// Whether Dravr can read a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalendarSourceStatus {
    /// It reads.
    Active,
    /// The account refused the stored grant: the athlete reconnects it.
    NeedsReauth,
    /// The link no longer answers with a calendar: the athlete replaces it.
    Unreachable,
}

impl CalendarSourceStatus {
    /// The `status` column value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::NeedsReauth => "needs_reauth",
            Self::Unreachable => "unreachable",
        }
    }

    /// The status a stored value stands for.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "active" => Some(Self::Active),
            "needs_reauth" => Some(Self::NeedsReauth),
            "unreachable" => Some(Self::Unreachable),
            _ => None,
        }
    }
}

/// A source's credentials, opened. `Debug` never prints them.
#[derive(Default)]
pub struct CalendarCredentials {
    /// The provider access token.
    pub access_token: Option<SecretString>,
    /// When the access token stops working.
    pub access_expires_at: Option<Timestamp>,
    /// The provider refresh token.
    pub refresh_token: Option<SecretString>,
    /// The subscription link, which opens the calendar to whoever holds it.
    pub link_url: Option<SecretString>,
}

impl fmt::Debug for CalendarCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let held = |value: &Option<SecretString>| value.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("CalendarCredentials")
            .field("access_token", &held(&self.access_token))
            .field("access_expires_at", &self.access_expires_at)
            .field("refresh_token", &held(&self.refresh_token))
            .field("link_url", &held(&self.link_url))
            .finish()
    }
}

/// One connected calendar source.
#[derive(Debug)]
pub struct CalendarSource {
    /// The source's id.
    pub id: String,
    /// Where it reads from.
    pub kind: CalendarSourceKind,
    /// The account's stable id at its provider, or a link's URL digest.
    pub account_id: String,
    /// What the athlete recognises: the account's email, or a link's label.
    pub account_hint: String,
    /// Its credentials, opened.
    pub credentials: CalendarCredentials,
    /// The provider calendar ids the athlete counts.
    pub selected_calendars: Vec<String>,
    /// Grows on every credential write; a token swap names the one it read.
    pub revision: i64,
    /// Whether Dravr can read it.
    pub status: CalendarSourceStatus,
    /// When the status last changed.
    pub status_changed_at: Timestamp,
    /// The last failure, in words fit for a log line; never a credential.
    pub last_error: Option<String>,
    /// When it was first connected.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// A source being connected, or reconnected.
#[derive(Debug)]
pub struct NewCalendarSource<'a> {
    /// Where it reads from.
    pub kind: CalendarSourceKind,
    /// The account's stable id at its provider, or a link's URL digest.
    pub account_id: &'a str,
    /// What the athlete recognises.
    pub account_hint: &'a str,
    /// Its credentials.
    pub credentials: &'a CalendarCredentials,
    /// The calendars counted when the source is new; a reconnect keeps the
    /// athlete's earlier choice.
    pub selected_calendars: &'a [String],
}

/// Read and write the calendars an athlete lets Dravr read.
#[async_trait]
pub trait CalendarSourceRepository: Send + Sync {
    /// Every source `user_id` connected under `tenant`, oldest first.
    async fn list_calendar_sources(
        &self,
        tenant: TenantId,
        user_id: Uuid,
    ) -> AppResult<Vec<CalendarSource>>;

    /// One of `user_id`'s sources under `tenant`.
    async fn get_calendar_source(
        &self,
        tenant: TenantId,
        user_id: Uuid,
        id: &str,
    ) -> AppResult<Option<CalendarSource>>;

    /// Store a newly connected account or link, or reconnect the one already
    /// stored under the same kind and account: its credentials are replaced,
    /// its status set active, its calendar choice kept. Returns the source's
    /// id.
    async fn connect_calendar_source(
        &self,
        tenant: TenantId,
        user_id: Uuid,
        source: &NewCalendarSource<'_>,
        at: Timestamp,
    ) -> AppResult<String>;

    /// Replace a source's tokens only while its revision is still
    /// `expected_revision`, the one the refresh read. A refresh token of
    /// `None` keeps the stored one. Returns whether the swap landed.
    async fn swap_calendar_tokens(
        &self,
        tenant: TenantId,
        user_id: Uuid,
        id: &str,
        expected_revision: i64,
        tokens: &CalendarCredentials,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Record which of a source's calendars count. Returns whether the
    /// source exists.
    async fn set_calendar_selection(
        &self,
        tenant: TenantId,
        user_id: Uuid,
        id: &str,
        selected: &[String],
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Move a source to `status`, recording `last_error`. Returns whether
    /// the status changed, so a transition is announced once.
    async fn set_calendar_source_status(
        &self,
        tenant: TenantId,
        user_id: Uuid,
        id: &str,
        status: CalendarSourceStatus,
        last_error: Option<&str>,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Forget a source and its credentials. Returns whether there was one.
    async fn delete_calendar_source(
        &self,
        tenant: TenantId,
        user_id: Uuid,
        id: &str,
    ) -> AppResult<bool>;
}

/// The columns a source is read from, in one place for the list and the get.
///
/// `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
/// Postgres, so one statement serves both backends. The user ids bind
/// through the backend's uuid codec (see [`super::uuid_columns`]); the
/// tenant and the source id are `TEXT` on both.
macro_rules! source_columns {
    () => {
        "SELECT id, kind, account_id, account_hint, access_token, access_expires_at, \
         refresh_token, link_url, selected_calendars, revision, status, status_changed_at, \
         last_error, created_at, updated_at FROM calendar_sources"
    };
}

/// Every source of one athlete under one tenant, oldest first.
pub(crate) const LIST_CALENDAR_SOURCES_SQL: &str = concat!(
    source_columns!(),
    " WHERE tenant_id = $1 AND user_id = $2 ORDER BY created_at, id"
);

/// One source of one athlete under one tenant.
pub(crate) const GET_CALENDAR_SOURCE_SQL: &str = concat!(
    source_columns!(),
    " WHERE tenant_id = $1 AND user_id = $2 AND id = $3"
);

/// The id already stored for an athlete's account or link.
pub(crate) const FIND_CALENDAR_SOURCE_ID_SQL: &str = r"
            SELECT id FROM calendar_sources
            WHERE tenant_id = $1 AND user_id = $2 AND kind = $3 AND account_id = $4
            ";

/// A new source. A concurrent connect of the same account loses quietly and
/// takes the reconnect path under the winner's id, whose AAD its credentials
/// must be sealed under.
pub(crate) const INSERT_CALENDAR_SOURCE_SQL: &str = r"
            INSERT INTO calendar_sources (id, tenant_id, user_id, kind, account_id, account_hint,
                access_token, access_expires_at, refresh_token, link_url, selected_calendars,
                revision, status, status_changed_at, last_error, created_at, updated_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 0, 'active', $12, NULL, $12, $12)
            ON CONFLICT (tenant_id, user_id, kind, account_id) DO NOTHING
            ";

/// A reconnect: new credentials, active again, the athlete's choice kept.
pub(crate) const RECONNECT_CALENDAR_SOURCE_SQL: &str = r"
            UPDATE calendar_sources SET
                account_hint = $4,
                access_token = $5,
                access_expires_at = $6,
                refresh_token = COALESCE($7, refresh_token),
                link_url = COALESCE($8, link_url),
                revision = revision + 1,
                status_changed_at = CASE WHEN status <> 'active' THEN $9 ELSE status_changed_at END,
                status = 'active',
                last_error = NULL,
                updated_at = $9
            WHERE id = $1 AND tenant_id = $2 AND user_id = $3
            ";

/// A refresh's tokens, landing only over the revision it read.
pub(crate) const SWAP_CALENDAR_TOKENS_SQL: &str = r"
            UPDATE calendar_sources SET
                access_token = $5,
                access_expires_at = $6,
                refresh_token = COALESCE($7, refresh_token),
                revision = revision + 1,
                updated_at = $8
            WHERE id = $1 AND tenant_id = $2 AND user_id = $3 AND revision = $4
            ";

/// The calendars an athlete counts.
pub(crate) const SET_CALENDAR_SELECTION_SQL: &str = r"
            UPDATE calendar_sources SET selected_calendars = $4, updated_at = $5
            WHERE id = $1 AND tenant_id = $2 AND user_id = $3
            ";

/// A status transition; a write of the status already held changes nothing.
pub(crate) const SET_CALENDAR_SOURCE_STATUS_SQL: &str = r"
            UPDATE calendar_sources SET
                status = $4, status_changed_at = $5, last_error = $6, updated_at = $5
            WHERE id = $1 AND tenant_id = $2 AND user_id = $3 AND status <> $4
            ";

/// Forget one source.
pub(crate) const DELETE_CALENDAR_SOURCE_SQL: &str = r"
            DELETE FROM calendar_sources WHERE id = $1 AND tenant_id = $2 AND user_id = $3
            ";

/// The error for a read or write of this table that failed.
pub(crate) fn source_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to {action} calendar source: {e}"))
}

/// Seal one credential of a source under its row's AAD.
pub(crate) fn seal_source_secret(
    keys: &dyn HasEncryption,
    kind: StoredSecretKind,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
    value: Option<&SecretString>,
) -> AppResult<Option<String>> {
    value
        .map(|value| {
            keys.encrypt_data_with_aad(
                SealDomain::Stored(kind),
                value.expose_secret(),
                &calendar_source_aad(kind, &tenant.to_string(), &user_id.to_string(), id),
            )
        })
        .transpose()
}

/// Open one stored credential of a source.
///
/// # Errors
/// When a sealed value does not open, reported as a key-material failure.
pub(crate) fn open_source_secret(
    keys: &dyn HasEncryption,
    kind: StoredSecretKind,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
    stored: Option<String>,
) -> AppResult<Option<SecretString>> {
    stored
        .map(|stored| {
            decrypt_stored_secret(
                keys,
                kind,
                &stored,
                &calendar_source_aad(kind, &tenant.to_string(), &user_id.to_string(), id),
            )
            .map(SecretString::from)
        })
        .transpose()
}

/// The stored JSON of a calendar choice.
pub(crate) fn selection_json(selected: &[String]) -> AppResult<String> {
    serde_json::to_string(selected).map_err(|e| source_error("encode the selection of", e))
}

/// A calendar choice read back.
pub(crate) fn parse_selection(stored: &str) -> AppResult<Vec<String>> {
    serde_json::from_str(stored).map_err(|e| source_error("decode the selection of", e))
}

/// A stored kind or status that this build does not know.
pub(crate) fn unknown_value(column: &str, value: &str) -> AppError {
    AppError::database(format!(
        "calendar_sources.{column} holds unknown value {value:?}"
    ))
}

/// Emit the whole [`CalendarSourceRepository`] implementation for one backend
/// type. `$ids` is the codec in [`super::uuid_columns`] for how that backend's
/// user id columns bind, and `$row` the backend's row type.
macro_rules! impl_calendar_source_repository {
    ($ty:ty, $ids:ident, $row:ty) => {
        impl $ty {
            /// One row of `calendar_sources`, its credentials opened.
            fn calendar_source_from_row(
                &self,
                tenant: TenantId,
                user_id: Uuid,
                row: &$row,
            ) -> AppResult<CalendarSource> {
                let text = |column: &str| -> AppResult<String> {
                    row.try_get(column).map_err(|e| source_error("decode", e))
                };
                let id = text("id")?;
                let kind_name = text("kind")?;
                let status_name = text("status")?;
                let open =
                    |kind: StoredSecretKind, column: &str| -> AppResult<Option<SecretString>> {
                        let stored: Option<String> =
                            row.try_get(column).map_err(|e| source_error("decode", e))?;
                        open_source_secret(self, kind, tenant, user_id, &id, stored)
                    };
                Ok(CalendarSource {
                    kind: CalendarSourceKind::parse(&kind_name)
                        .ok_or_else(|| unknown_value("kind", &kind_name))?,
                    account_id: text("account_id")?,
                    account_hint: text("account_hint")?,
                    credentials: CalendarCredentials {
                        access_token: open(StoredSecretKind::CalendarAccessToken, "access_token")?,
                        access_expires_at: row
                            .try_get("access_expires_at")
                            .map_err(|e| source_error("decode", e))?,
                        refresh_token: open(
                            StoredSecretKind::CalendarRefreshToken,
                            "refresh_token",
                        )?,
                        link_url: open(StoredSecretKind::CalendarLinkUrl, "link_url")?,
                    },
                    selected_calendars: parse_selection(&text("selected_calendars")?)?,
                    revision: row
                        .try_get("revision")
                        .map_err(|e| source_error("decode", e))?,
                    status: CalendarSourceStatus::parse(&status_name)
                        .ok_or_else(|| unknown_value("status", &status_name))?,
                    status_changed_at: row
                        .try_get("status_changed_at")
                        .map_err(|e| source_error("decode", e))?,
                    last_error: row
                        .try_get("last_error")
                        .map_err(|e| source_error("decode", e))?,
                    created_at: row
                        .try_get("created_at")
                        .map_err(|e| source_error("decode", e))?,
                    updated_at: row
                        .try_get("updated_at")
                        .map_err(|e| source_error("decode", e))?,
                    id,
                })
            }

            /// Seal `credentials` for the row `id` and write them over it.
            async fn reconnect_calendar_source_row(
                &self,
                tenant: TenantId,
                user_id: Uuid,
                id: &str,
                source: &NewCalendarSource<'_>,
                at: Timestamp,
            ) -> AppResult<()> {
                let seal = |kind: StoredSecretKind, value: Option<&SecretString>| {
                    seal_source_secret(self, kind, tenant, user_id, id, value)
                };
                let credentials = source.credentials;
                sqlx::query(RECONNECT_CALENDAR_SOURCE_SQL)
                    .bind(id)
                    .bind(tenant.to_string())
                    .bind($ids::bind(user_id))
                    .bind(source.account_hint)
                    .bind(seal(
                        StoredSecretKind::CalendarAccessToken,
                        credentials.access_token.as_ref(),
                    )?)
                    .bind(credentials.access_expires_at)
                    .bind(seal(
                        StoredSecretKind::CalendarRefreshToken,
                        credentials.refresh_token.as_ref(),
                    )?)
                    .bind(seal(
                        StoredSecretKind::CalendarLinkUrl,
                        credentials.link_url.as_ref(),
                    )?)
                    .bind(at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| source_error("reconnect", e))?;
                Ok(())
            }
        }

        #[async_trait::async_trait]
        impl CalendarSourceRepository for $ty {
            async fn list_calendar_sources(
                &self,
                tenant: TenantId,
                user_id: Uuid,
            ) -> AppResult<Vec<CalendarSource>> {
                let rows = sqlx::query(LIST_CALENDAR_SOURCES_SQL)
                    .bind(tenant.to_string())
                    .bind($ids::bind(user_id))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| source_error("list", e))?;
                rows.iter()
                    .map(|row| self.calendar_source_from_row(tenant, user_id, row))
                    .collect()
            }

            async fn get_calendar_source(
                &self,
                tenant: TenantId,
                user_id: Uuid,
                id: &str,
            ) -> AppResult<Option<CalendarSource>> {
                let row = sqlx::query(GET_CALENDAR_SOURCE_SQL)
                    .bind(tenant.to_string())
                    .bind($ids::bind(user_id))
                    .bind(id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| source_error("read", e))?;
                row.map(|row| self.calendar_source_from_row(tenant, user_id, &row))
                    .transpose()
            }

            async fn connect_calendar_source(
                &self,
                tenant: TenantId,
                user_id: Uuid,
                source: &NewCalendarSource<'_>,
                at: Timestamp,
            ) -> AppResult<String> {
                let find = || async {
                    let row = sqlx::query(FIND_CALENDAR_SOURCE_ID_SQL)
                        .bind(tenant.to_string())
                        .bind($ids::bind(user_id))
                        .bind(source.kind.as_str())
                        .bind(source.account_id)
                        .fetch_optional(self.pool())
                        .await
                        .map_err(|e| source_error("look up", e))?;
                    row.map(|row| row.try_get::<String, _>("id"))
                        .transpose()
                        .map_err(|e| source_error("decode", e))
                };
                if let Some(id) = find().await? {
                    self.reconnect_calendar_source_row(tenant, user_id, &id, source, at)
                        .await?;
                    return Ok(id);
                }
                let id = Uuid::new_v4().to_string();
                let seal = |kind: StoredSecretKind, value: Option<&SecretString>| {
                    seal_source_secret(self, kind, tenant, user_id, &id, value)
                };
                let credentials = source.credentials;
                let inserted = sqlx::query(INSERT_CALENDAR_SOURCE_SQL)
                    .bind(&id)
                    .bind(tenant.to_string())
                    .bind($ids::bind(user_id))
                    .bind(source.kind.as_str())
                    .bind(source.account_id)
                    .bind(source.account_hint)
                    .bind(seal(
                        StoredSecretKind::CalendarAccessToken,
                        credentials.access_token.as_ref(),
                    )?)
                    .bind(credentials.access_expires_at)
                    .bind(seal(
                        StoredSecretKind::CalendarRefreshToken,
                        credentials.refresh_token.as_ref(),
                    )?)
                    .bind(seal(
                        StoredSecretKind::CalendarLinkUrl,
                        credentials.link_url.as_ref(),
                    )?)
                    .bind(selection_json(source.selected_calendars)?)
                    .bind(at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| source_error("store", e))?;
                if inserted.rows_affected() == 1 {
                    return Ok(id);
                }
                // A concurrent connect of the same account won the insert:
                // seal again under its id, the one the row is keyed by.
                let winner = find()
                    .await?
                    .ok_or_else(|| source_error("store", "the conflicting row vanished"))?;
                self.reconnect_calendar_source_row(tenant, user_id, &winner, source, at)
                    .await?;
                Ok(winner)
            }

            async fn swap_calendar_tokens(
                &self,
                tenant: TenantId,
                user_id: Uuid,
                id: &str,
                expected_revision: i64,
                tokens: &CalendarCredentials,
                at: Timestamp,
            ) -> AppResult<bool> {
                let seal = |kind: StoredSecretKind, value: Option<&SecretString>| {
                    seal_source_secret(self, kind, tenant, user_id, id, value)
                };
                let done = sqlx::query(SWAP_CALENDAR_TOKENS_SQL)
                    .bind(id)
                    .bind(tenant.to_string())
                    .bind($ids::bind(user_id))
                    .bind(expected_revision)
                    .bind(seal(
                        StoredSecretKind::CalendarAccessToken,
                        tokens.access_token.as_ref(),
                    )?)
                    .bind(tokens.access_expires_at)
                    .bind(seal(
                        StoredSecretKind::CalendarRefreshToken,
                        tokens.refresh_token.as_ref(),
                    )?)
                    .bind(at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| source_error("swap the tokens of", e))?;
                Ok(done.rows_affected() == 1)
            }

            async fn set_calendar_selection(
                &self,
                tenant: TenantId,
                user_id: Uuid,
                id: &str,
                selected: &[String],
                at: Timestamp,
            ) -> AppResult<bool> {
                let done = sqlx::query(SET_CALENDAR_SELECTION_SQL)
                    .bind(id)
                    .bind(tenant.to_string())
                    .bind($ids::bind(user_id))
                    .bind(selection_json(selected)?)
                    .bind(at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| source_error("store the selection of", e))?;
                Ok(done.rows_affected() == 1)
            }

            async fn set_calendar_source_status(
                &self,
                tenant: TenantId,
                user_id: Uuid,
                id: &str,
                status: CalendarSourceStatus,
                last_error: Option<&str>,
                at: Timestamp,
            ) -> AppResult<bool> {
                let done = sqlx::query(SET_CALENDAR_SOURCE_STATUS_SQL)
                    .bind(id)
                    .bind(tenant.to_string())
                    .bind($ids::bind(user_id))
                    .bind(status.as_str())
                    .bind(at)
                    .bind(last_error)
                    .execute(self.pool())
                    .await
                    .map_err(|e| source_error("store the status of", e))?;
                Ok(done.rows_affected() == 1)
            }

            async fn delete_calendar_source(
                &self,
                tenant: TenantId,
                user_id: Uuid,
                id: &str,
            ) -> AppResult<bool> {
                let done = sqlx::query(DELETE_CALENDAR_SOURCE_SQL)
                    .bind(id)
                    .bind(tenant.to_string())
                    .bind($ids::bind(user_id))
                    .execute(self.pool())
                    .await
                    .map_err(|e| source_error("delete", e))?;
                Ok(done.rows_affected() > 0)
            }
        }
    };
}
pub(crate) use impl_calendar_source_repository;
