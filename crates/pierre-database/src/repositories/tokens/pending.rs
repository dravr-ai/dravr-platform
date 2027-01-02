// ABOUTME: Registrations no user has authorized: the daily count per address, the ceiling, and who gives way at it
// ABOUTME: One SQL text per operation for both backends; an address is only ever stored as a keyed digest
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Pending OAuth client registrations.
//!
//! `oauth2_registration_days` counts, per address digest and UTC day, the
//! clients registered that no user has authorized. A client deleted unused
//! stays counted, so the count is the day's and not that of the rows left; the
//! first refresh token issued through a client takes it off. Like
//! `oauth2_clients` it is an authorization server protocol table, written
//! before any user is known, so it has no user or tenant column.
//!
//! The digest is made under the Index key's primary version. That family
//! rotates only once (see [`crate::keyed`]), and an address is then counted
//! anew for the rest of that day.

use dravr_tronc::dates::Timestamp;
pub(crate) use pierre_core::constants::oauth2_client_retention::EVICTABLE_AFTER_MINS;

/// Count one client registered by `$1` on day `$2`, unless `$3` are counted.
/// No row is written for a limit of zero.
pub(crate) const COUNT_REGISTRATION_SQL: &str = r"
            INSERT INTO oauth2_registration_days (origin, day, unused)
            SELECT $1, $2, 1 WHERE $3 > 0
            ON CONFLICT (origin, day) DO UPDATE
            SET unused = oauth2_registration_days.unused + 1
            WHERE oauth2_registration_days.unused < $3
            ";

/// Take client `$1` off the count it holds, when no user had authorized it.
pub(crate) const GIVE_BACK_REGISTRATION_SQL: &str = r"
            UPDATE oauth2_registration_days SET unused = unused - 1
            WHERE unused > 0 AND (origin, day) IN (
                SELECT registered_from, registered_on FROM oauth2_clients
                WHERE client_id = $1 AND last_authorized_at IS NULL
            )
            ";

/// Every count of a day before `$1`: only the current day's is read.
pub(crate) const DELETE_PAST_DAYS_SQL: &str = "DELETE FROM oauth2_registration_days WHERE day < $1";

/// Register a client unless `$14` registrations are already pending: carrying
/// an expiry and never issued a refresh token. The count and the insert are
/// one statement. The list columns hold JSON arrays as text.
pub(crate) const STORE_PENDING_CLIENT_SQL: &str = r"
            INSERT INTO oauth2_clients (id, client_id, client_secret_hash, redirect_uris, grant_types, response_types, client_name, client_uri, scope, created_at, expires_at, registered_from, registered_on)
            SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13
            WHERE (
                SELECT COUNT(*) FROM oauth2_clients
                WHERE expires_at IS NOT NULL AND last_authorized_at IS NULL
            ) < $14
            ";

/// Delete pending registrations until one fits under the ceiling `$1`.
///
/// Those of the address holding the most go first, its oldest first. A
/// registration made since `$2`, or holding a code redeemable after `$3`, is
/// kept: its sign-in may be under way.
pub(crate) const EVICT_PENDING_CLIENTS_SQL: &str = r"
            DELETE FROM oauth2_clients WHERE id IN (
                SELECT id FROM (
                    SELECT id, total,
                           ROW_NUMBER() OVER (ORDER BY held DESC, created_at, id) AS place
                    FROM (
                        SELECT id, client_id, created_at,
                               COUNT(*) OVER (PARTITION BY registered_from) AS held,
                               COUNT(*) OVER () AS total
                        FROM oauth2_clients
                        WHERE expires_at IS NOT NULL AND last_authorized_at IS NULL
                    ) pending
                    WHERE created_at < $2 AND NOT EXISTS (
                        SELECT 1 FROM oauth2_auth_codes codes
                        WHERE codes.client_id = pending.client_id
                          AND codes.used = FALSE AND codes.expires_at > $3
                    )
                ) ranked
                WHERE place <= total - $1 + 1
            )
            ";

/// Whether a public client's `client_id` matches the pattern `$1`.
pub(crate) const HAS_CLIENT_LIKE_SQL: &str = r"
            SELECT 1 FROM oauth2_clients
            WHERE client_secret_hash = '' AND client_id LIKE $1 ESCAPE '!'
            LIMIT 1
            ";

/// The UTC day `at` falls on, in days since 1970-01-01.
pub(crate) fn utc_day(at: Timestamp) -> i64 {
    at.epoch_seconds().div_euclid(24 * 60 * 60)
}

/// `limit` as the engines count: COUNT(*) is a signed 64-bit value on both, so
/// a limit past its range is no limit at all.
pub(crate) fn signed(limit: u64) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

/// The `LIKE` pattern, escaped with `!`, of every document URL on `host`.
pub(crate) fn documents_on(host: &str) -> String {
    let mut pattern = String::from("https://");
    for c in host.chars() {
        if matches!(c, '!' | '%' | '_') {
            pattern.push('!');
        }
        pattern.push(c);
    }
    pattern.push_str("/%");
    pattern
}

/// Emit the pending registration statements for one backend type, which the
/// `OAuth2ServerRepository` implementation delegates to. `$row` is the
/// backend's row type and `$begin` opens a transaction that writes.
///
/// Making room at the ceiling runs one registration at a time: `BEGIN
/// IMMEDIATE` already serializes `SQLite`'s writers, where `PostgreSQL` takes
/// `ceiling_lock` first. Without it, registrations arriving together all pick
/// the same client to delete, and all but one find it gone.
macro_rules! impl_pending_clients {
    ($ty:ty, $row:ty, $begin:literal $(, ceiling_lock = $ceiling_lock:literal)?) => {
        impl $ty {
            /// `store_pending_client`.
            async fn store_pending_row(
                &self,
                client: &OAuth2Client,
                limits: &PendingClientLimits,
            ) -> AppResult<PendingClientStore> {
                use $crate::keyed::{index_mac, KeyedDomain};
                use $crate::repositories::tokens::pending::{signed, utc_day};

                let store_error = |e: sqlx::Error| {
                    AppError::database(format!("Failed to store OAuth2 client: {e}"))
                };
                let counted = limits
                    .origin
                    .as_ref()
                    .map(|origin| {
                        let address = origin.address.to_string();
                        index_mac(self, KeyedDomain::RegistrationOrigin, address.as_bytes())
                            .map(|digest| (digest, signed(origin.daily_limit)))
                    })
                    .transpose()?;
                let now = Timestamp::now();
                let day = utc_day(now);
                let ceiling = signed(limits.ceiling);

                let mut tx = self.pool().begin_with($begin).await.map_err(store_error)?;
                if let Some((digest, daily_limit)) = &counted {
                    let admitted =
                        sqlx::query($crate::repositories::tokens::pending::COUNT_REGISTRATION_SQL)
                            .bind(digest)
                            .bind(day)
                            .bind(daily_limit)
                            .execute(&mut *tx)
                            .await
                            .map_err(store_error)?
                            .rows_affected();
                    if admitted == 0 {
                        tx.rollback().await.map_err(store_error)?;
                        return Ok(PendingClientStore::DailyLimitReached);
                    }
                }
                let origin = counted.as_ref().map(|(digest, _)| (digest.as_str(), day));
                let mut evicted = 0;
                let mut stored = Self::insert_pending_in(&mut tx, client, origin, ceiling).await?;
                if !stored && ceiling > 0 {
                    $(
                        sqlx::query($ceiling_lock)
                            .execute(&mut *tx)
                            .await
                            .map_err(store_error)?;
                    )?
                    evicted = Self::evict_pending_in(&mut tx, ceiling, now).await?;
                    stored = Self::insert_pending_in(&mut tx, client, origin, ceiling).await?;
                }
                if !stored {
                    tx.rollback().await.map_err(store_error)?;
                    return Ok(PendingClientStore::CeilingReached);
                }
                tx.commit().await.map_err(store_error)?;
                Ok(PendingClientStore::Stored { evicted })
            }

            /// Insert `client` when fewer than `ceiling` are pending: whether
            /// it was. `origin` is the digest and day it is counted under.
            async fn insert_pending_in(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                client: &OAuth2Client,
                origin: Option<(&str, i64)>,
                ceiling: i64,
            ) -> AppResult<bool> {
                let stored =
                    sqlx::query($crate::repositories::tokens::pending::STORE_PENDING_CLIENT_SQL)
                        .bind(&client.id)
                        .bind(&client.client_id)
                        .bind(&client.client_secret_hash)
                        .bind(serde_json::to_string(&client.redirect_uris)?)
                        .bind(serde_json::to_string(&client.grant_types)?)
                        .bind(serde_json::to_string(&client.response_types)?)
                        .bind(&client.client_name)
                        .bind(&client.client_uri)
                        .bind(&client.scope)
                        .bind(client.created_at)
                        .bind(client.expires_at)
                        .bind(origin.map(|(digest, _)| digest))
                        .bind(origin.map(|(_, day)| day))
                        .bind(ceiling)
                        .execute(&mut *conn)
                        .await
                        .map_err(|e| {
                            AppError::database(format!("Failed to store OAuth2 client: {e}"))
                        })?
                        .rows_affected();
                Ok(stored > 0)
            }

            /// Delete what has to go for one registration to fit under
            /// `ceiling`: how many went.
            async fn evict_pending_in(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                ceiling: i64,
                now: Timestamp,
            ) -> AppResult<u64> {
                let evictable =
                    Elapsed::minutes($crate::repositories::tokens::pending::EVICTABLE_AFTER_MINS);
                let evicted =
                    sqlx::query($crate::repositories::tokens::pending::EVICT_PENDING_CLIENTS_SQL)
                        .bind(ceiling)
                        .bind(now - evictable)
                        .bind(now)
                        .execute(&mut *conn)
                        .await
                        .map_err(|e| {
                            AppError::database(format!(
                                "Failed to evict pending OAuth2 clients: {e}"
                            ))
                        })?
                        .rows_affected();
                Ok(evicted)
            }

            /// `has_metadata_document_client`.
            async fn has_client_on_host(&self, host: &str) -> AppResult<bool> {
                let found = sqlx::query($crate::repositories::tokens::pending::HAS_CLIENT_LIKE_SQL)
                    .bind($crate::repositories::tokens::pending::documents_on(host))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to look up a client's host: {e}"))
                    })?;
                Ok(found.is_some())
            }
        }
    };
}

pub(crate) use impl_pending_clients;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_is_matched_literally_and_whole() {
        assert_eq!(
            documents_on("a_b.example"),
            "https://a!_b.example/%",
            "bug: a wildcard in a host name is not escaped"
        );
    }

    #[test]
    fn a_day_starts_at_midnight_utc() {
        let midnight = Timestamp::from_epoch_seconds(86_400).unwrap();
        assert_eq!(utc_day(midnight), 1, "bug: midnight is not the new day");
        let before = Timestamp::from_epoch_seconds(86_399).unwrap();
        assert_eq!(
            utc_day(before),
            0,
            "bug: the second before is not the old day"
        );
    }
}
