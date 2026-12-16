// ABOUTME: Shared statements, row decoder and body for provider connections — one row per user, tenant and provider,
// ABOUTME: with the reauth lifecycle (needs_reauth, re-armed on reconnect, notified once) written once per backend by macro
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Provider connections, written once.
//!
//! `provider_connections` is the single source of truth for which providers
//! an athlete has connected. `user_id` is `TEXT` on both backends (the
//! orphan-reconcile migrations cast around that on Postgres), so a uuid binds
//! as its hyphenated text and is parsed on the way back on both drivers, and
//! no uuid codec is needed. Timestamps bind as [`Timestamp`] on both:
//! `TIMESTAMPTZ` on Postgres, RFC 3339 text on `SQLite`, which orders
//! correctly for the recency election because every value shares one offset
//! and width.
//!
//! `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
//! Postgres, so one statement serves both drivers and cannot drift between
//! them.

use std::fmt::Display;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ConnectionStatus, ConnectionType, ProviderAccountRole, ProviderConnection, ReauthMark,
};

use crate::column_decode::uuid_column;
use crate::repositories::oauth::ReauthNoticeState;
use crate::repositories::user_oauth_tokens::{live_grant_filter_sql, seat_holder_filter_sql};

/// Register or refresh a connection. A reconnect re-arms the row: `status`
/// back to `active`, the transition stamped, the last error and the
/// one-time notification marker cleared. The account role and the provider's
/// last reported grants are cleared too: a new login may be a different
/// account, granting different permissions, so both are read again.
pub(crate) const REGISTER_CONNECTION_SQL: &str = r"
            INSERT INTO provider_connections (id, user_id, tenant_id, provider, connection_type, connected_at, metadata)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT(user_id, tenant_id, provider) DO UPDATE SET
                connection_type = EXCLUDED.connection_type,
                connected_at = EXCLUDED.connected_at,
                metadata = EXCLUDED.metadata,
                status = 'active',
                status_changed_at = EXCLUDED.connected_at,
                last_error = NULL,
                notified_at = NULL,
                account_role = NULL,
                provider_grants = NULL
            ";

/// Drop a connection.
pub(crate) const REMOVE_CONNECTION_SQL: &str =
    "DELETE FROM provider_connections WHERE user_id = $1 AND tenant_id = $2 AND provider = $3";

/// Drop a connection only when it is a delegated one, so ending a delegated
/// link can never delete a member's own connection to the same provider.
pub(crate) const REMOVE_DELEGATED_CONNECTION_SQL: &str = r"
            DELETE FROM provider_connections
             WHERE user_id = $1 AND tenant_id = $2 AND provider = $3
               AND connection_type = 'delegated'
            ";

/// Record the kind of account a connection signed in with.
pub(crate) const SET_ACCOUNT_ROLE_SQL: &str = r"
            UPDATE provider_connections SET account_role = $1
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
            ";

/// Record the data-sharing permissions the provider last reported.
pub(crate) const SET_PROVIDER_GRANTS_SQL: &str = r"
            UPDATE provider_connections SET provider_grants = $1
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
            ";

/// The data-sharing permissions the provider last reported, `NULL` when it
/// reported none.
pub(crate) const GET_PROVIDER_GRANTS_SQL: &str = r"
            SELECT provider_grants FROM provider_connections
             WHERE user_id = $1 AND tenant_id = $2 AND provider = $3
            ";

/// One read of the connection columns. `$filter` is the `WHERE` clause after
/// the `user_id = $1` every read carries; `$order` closes the statement.
macro_rules! connection_select_sql {
    ($filter:literal, $order:literal) => {
        concat!(
            "SELECT id, user_id, tenant_id, provider, connection_type, connected_at, last_used_at, status, metadata,
                    account_role, status_changed_at
             FROM provider_connections
             WHERE user_id = $1",
            $filter,
            $order
        )
    };
}

/// A user's connections within one tenant, newest first.
pub(crate) const GET_FOR_USER_IN_TENANT_SQL: &str =
    connection_select_sql!(" AND tenant_id = $2", " ORDER BY connected_at DESC");

/// A user's connections across every tenant, newest first.
pub(crate) const GET_FOR_USER_SQL: &str = connection_select_sql!("", " ORDER BY connected_at DESC");

/// Touch-on-read; absence of the row is not an error.
pub(crate) const TOUCH_LAST_USED_SQL: &str = r"
            UPDATE provider_connections
               SET last_used_at = $1
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
            ";

/// A user's connections within one tenant in election order: health first,
/// so a dead connection never shadows a healthy sibling; then a coach account
/// last, since it has no calendar of its own to serve; then the freshest
/// `last_used_at` with untouched rows last; then the freshest `connected_at`.
/// What each provider can serve is not a column, so capability is applied
/// over this order by the caller (`pierre_providers::activity_source`).
pub(crate) const RANK_FOR_ELECTION_IN_TENANT_SQL: &str = connection_select_sql!(
    " AND tenant_id = $2",
    " ORDER BY CASE WHEN status = 'active' THEN 0 ELSE 1 END,
               CASE WHEN account_role = 'coach' THEN 1 ELSE 0 END,
               last_used_at DESC NULLS LAST, connected_at DESC"
);

/// A user's connections across every tenant, in the order
/// [`RANK_FOR_ELECTION_IN_TENANT_SQL`] ranks them.
pub(crate) const RANK_FOR_ELECTION_SQL: &str = connection_select_sql!(
    "",
    " ORDER BY CASE WHEN status = 'active' THEN 0 ELSE 1 END,
               CASE WHEN account_role = 'coach' THEN 1 ELSE 0 END,
               last_used_at DESC NULLS LAST, connected_at DESC"
);

/// Flag a connection after a failure an attempt that began at `$6` observed.
/// Guarded so the transition timestamp reflects the first failure, not every
/// retry, and so a connection (re)connected or re-armed since `$6` stands: a
/// reconnect stamps `connected_at` and a re-arm `status_changed_at`, and the
/// failure is a verdict on the credential the attempt read, not on theirs. A
/// row that never changed status has no `status_changed_at`.
///
/// The flip clears `notified_at`: a notice claimed while the connection was
/// active told the athlete a sync failed, not that they must reconnect, so the
/// disconnect notice is still owed. [`MARK_NEEDS_REAUTH_IF_TOKEN_CURRENT_SQL`]
/// clears it for the same reason.
pub(crate) const MARK_NEEDS_REAUTH_SQL: &str = r"
            UPDATE provider_connections
               SET status = 'needs_reauth',
                   status_changed_at = $1,
                   last_error = $2,
                   notified_at = NULL
             WHERE user_id = $3 AND tenant_id = $4 AND provider = $5
               AND status != 'needs_reauth'
               AND connected_at <= $6
               AND (status_changed_at IS NULL OR status_changed_at <= $6)
            ";

/// The status of one connection, read after [`MARK_NEEDS_REAUTH_SQL`] changed
/// nothing to say why: no row, already flagged, or reconnected since.
pub(crate) const CONNECTION_STATUS_SQL: &str =
    "SELECT status FROM provider_connections WHERE user_id = $1 AND tenant_id = $2 AND provider = $3";

/// What [`MARK_NEEDS_REAUTH_SQL`] left the connection as: `flipped` when it
/// changed a row, else read from the status it has now. Unflipped, a status
/// that does not require re-authorizing can only be a connection the time
/// guard protected, since every other one would have flipped.
pub(crate) fn reauth_mark(flipped: bool, status_now: Option<&str>) -> ReauthMark {
    if flipped {
        return ReauthMark::Flagged;
    }
    match status_now.map(ConnectionStatus::from_str_value) {
        None => ReauthMark::NoConnection,
        Some(status) if status.requires_reauth() => ReauthMark::AlreadyFlagged,
        Some(_) => ReauthMark::ReconnectedSince,
    }
}

/// [`MARK_NEEDS_REAUTH_SQL`]'s flip, only while the connection's stored token
/// is still the row the refused refresh read: the same `id` (`$6`) and the same
/// `updated_at` (`$7`). A reconnect stores its token under a fresh `id`, and a
/// refresh that landed meanwhile rewrote the pair and `updated_at` under the
/// same `id`, so a refusal of a grant a reconnect replaced, or of a refresh
/// token another refresh already spent, changes nothing. `$7` is the value the
/// read decoded, bound back unchanged: `TIMESTAMPTZ` equality on Postgres, and
/// on `SQLite` the RFC 3339 text every writer binds, which a decode and an
/// encode return verbatim. The token's `user_id` is `uuid` on Postgres and
/// `TEXT` on `SQLite`, so it is cast down to the connection's `TEXT`; its `id`,
/// `tenant_id` and `provider` are text on both (`VARCHAR` on Postgres).
pub(crate) const MARK_NEEDS_REAUTH_IF_TOKEN_CURRENT_SQL: &str = r"
            UPDATE provider_connections
               SET status = 'needs_reauth',
                   status_changed_at = $1,
                   last_error = $2,
                   notified_at = NULL
             WHERE user_id = $3 AND tenant_id = $4 AND provider = $5
               AND status != 'needs_reauth'
               AND EXISTS (
                   SELECT 1 FROM user_oauth_tokens t
                   WHERE t.id = $6
                     AND t.updated_at = $7
                     AND CAST(t.user_id AS TEXT) = provider_connections.user_id
                     AND t.tenant_id = provider_connections.tenant_id
                     AND t.provider = provider_connections.provider)
            ";

/// Re-arm a connection after a successful (re)connect or refresh. Guarded so
/// a refresh of an already-healthy connection is a no-op.
pub(crate) const MARK_ACTIVE_SQL: &str = r"
            UPDATE provider_connections
               SET status = 'active',
                   status_changed_at = $1,
                   last_error = NULL,
                   notified_at = NULL
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status != 'active'
            ";

/// Re-arm a connection whose stored credential just served a read, and only
/// one flagged `needs_reauth`. A `revoked` connection stands: access that was
/// withdrawn is restored by a reconnect, never by a credential that still
/// answers. An `active` one is left untouched, its transition stamp included.
pub(crate) const MARK_ACTIVE_IF_NEEDS_REAUTH_SQL: &str = r"
            UPDATE provider_connections
               SET status = 'active',
                   status_changed_at = $1,
                   last_error = NULL,
                   notified_at = NULL
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status = 'needs_reauth'
            ";

/// Re-arm a connection flagged `needs_reauth` for one recorded reason only, so
/// a remedy that answers that reason never clears a flag raised for another.
pub(crate) const MARK_ACTIVE_IF_FLAGGED_FOR_SQL: &str = r"
            UPDATE provider_connections
               SET status = 'active',
                   status_changed_at = $1,
                   last_error = NULL,
                   notified_at = NULL
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status = 'needs_reauth' AND last_error = $5
            ";

/// Re-arm a connection as [`MARK_ACTIVE_SQL`] does, except one whose flag
/// recorded the reason `$5`. `COALESCE` because `SQLite` has no
/// `IS DISTINCT FROM`, and a NULL `last_error` is no reason at all.
pub(crate) const MARK_ACTIVE_UNLESS_FLAGGED_FOR_SQL: &str = r"
            UPDATE provider_connections
               SET status = 'active',
                   status_changed_at = $1,
                   last_error = NULL,
                   notified_at = NULL
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status != 'active' AND COALESCE(last_error, '') != $5
            ";

/// The users of tenant `$1` whose own `$2` connection is `active`: the
/// grants still in use there. `$3` is the delegated connection type, which
/// is someone else's account.
pub(crate) const LIST_ACTIVE_CONNECTION_USERS_SQL: &str = r"
            SELECT user_id
              FROM provider_connections
             WHERE tenant_id = $1 AND provider = $2 AND status = 'active'
               AND connection_type != $3
            ";

/// Claim the one-time disconnect notification: only the first caller after
/// the transition affects a row.
pub(crate) const CLAIM_REAUTH_NOTIFICATION_SQL: &str = r"
            UPDATE provider_connections
               SET notified_at = $1
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status = 'needs_reauth'
               AND notified_at IS NULL
            ";

/// The flag and the notice stamp of a connection while it is `needs_reauth`.
pub(crate) const REAUTH_NOTICE_STATE_SQL: &str = r"
            SELECT status_changed_at, notified_at
              FROM provider_connections
             WHERE user_id = $1 AND tenant_id = $2 AND provider = $3
               AND status = 'needs_reauth'
            ";

/// Claim a reconnect notice by writing its stamp `$1` over the one the caller
/// read (`$5`, NULL for none), so of the callers that read the same stamp
/// exactly one affects a row, and a connection re-armed or told since affects
/// none. `$5` is bound back as it was decoded, which compares equal on both
/// backends ([`MARK_NEEDS_REAUTH_IF_TOKEN_CURRENT_SQL`]).
pub(crate) const CLAIM_REAUTH_NOTICE_SQL: &str = r"
            UPDATE provider_connections
               SET notified_at = $1
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status = 'needs_reauth'
               AND (notified_at = $5 OR (notified_at IS NULL AND $5 IS NULL))
            ";

/// Give a claim back, restoring the stamp it replaced (`$1`), only while the
/// connection still carries the claim's own (`$5`): a reconnect, a later flag
/// and a stamp a queued copy wrote ([`RESTAMP_REAUTH_NOTICE_SQL`]) all stand.
pub(crate) const RELEASE_REAUTH_NOTICE_SQL: &str = r"
            UPDATE provider_connections
               SET notified_at = $1
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status = 'needs_reauth'
               AND notified_at = $5
            ";

/// Stamp a claimed notice again, for a copy of it queued for a later send:
/// the claim that queued it then matches no [`RELEASE_REAUTH_NOTICE_SQL`].
pub(crate) const RESTAMP_REAUTH_NOTICE_SQL: &str = r"
            UPDATE provider_connections
               SET notified_at = $1
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status = 'needs_reauth'
               AND notified_at IS NOT NULL
            ";

/// How long after its flag a connection is retried at the caller's own
/// interval. Past it, at most one retry per this long: a flag that a service
/// blip set clears within its first day, and a session still refused after it
/// is dead far more often than not.
const REAUTH_RETRY_FIRST_DAY: Elapsed = Elapsed::hours(24);

/// How long after its flag the sweep retries a connection unasked. Two weeks
/// of refused reads is the provider's answer. The athlete's own Home page still
/// claims its one retry a day past it: a session flagged by mistake clears when
/// its athlete comes back.
const REAUTH_RETRY_GIVE_UP: Elapsed = Elapsed::days(14);

/// The two instants a retry due at `now` is bounded by: the end of the first
/// day's cadence, which [`CLAIM_REAUTH_RETRY_SQL`] binds, and the oldest flag
/// [`LIST_REAUTH_RETRY_DUE_SQL`] still lists.
pub(crate) fn reauth_retry_bounds(now: Timestamp) -> (Timestamp, Timestamp) {
    (now - REAUTH_RETRY_FIRST_DAY, now - REAUTH_RETRY_GIVE_UP)
}

/// Claim one retry of a connection flagged `needs_reauth`: only a caller whose
/// retry is due affects a row. Due means the flag (`status_changed_at`, itself
/// an attempt) and the last retry (`reauth_retry_at`) are both at or before
/// `$5`, the caller's `now - interval`, so every replica and every caller
/// share one throttle and exactly one of them wins each window. A flag older
/// than a day (`$6`, [`reauth_retry_bounds`]) is retried once a day, whatever
/// the caller's interval.
pub(crate) const CLAIM_REAUTH_RETRY_SQL: &str = r"
            UPDATE provider_connections
               SET reauth_retry_at = $1
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status = 'needs_reauth'
               AND (status_changed_at IS NULL OR status_changed_at <= $5)
               AND (reauth_retry_at IS NULL
                    OR (reauth_retry_at <= $5
                        AND (reauth_retry_at <= $6 OR status_changed_at > $6)))
            ";

/// Every connection flagged `needs_reauth` whose retry is due at `$1` (the
/// condition [`CLAIM_REAUTH_RETRY_SQL`] claims under, `$3` its `$6`) and which
/// was flagged after `$4`, longest-flagged first, at most `$2` of them — across
/// users and tenants, for the admin sweep.
pub(crate) const LIST_REAUTH_RETRY_DUE_SQL: &str = r"
            SELECT id, user_id, tenant_id, provider, connection_type, connected_at, last_used_at, status, metadata,
                   account_role, status_changed_at
              FROM provider_connections
             WHERE status = 'needs_reauth'
               AND (status_changed_at IS NULL OR (status_changed_at <= $1 AND status_changed_at > $4))
               AND (reauth_retry_at IS NULL
                    OR (reauth_retry_at <= $1
                        AND (reauth_retry_at <= $3 OR status_changed_at > $3)))
             ORDER BY status_changed_at ASC
             LIMIT $2
            ";

/// Claim the one-time sync-failure notice for an `active` connection: only
/// the first failing sync after the connection last synced affects a row.
///
/// The same `notified_at` marker the disconnect notice claims. An active
/// connection's marker is otherwise always clear — every return to `active`
/// clears it — so a set marker on an active row means exactly "told about a
/// failed sync since the last one that landed". A connection that is not
/// active is the disconnect notice's to tell about, never this one's.
pub(crate) const CLAIM_SYNC_FAILURE_NOTIFICATION_SQL: &str = r"
            UPDATE provider_connections
               SET notified_at = $1
             WHERE user_id = $2 AND tenant_id = $3 AND provider = $4
               AND status = 'active'
               AND notified_at IS NULL
            ";

/// Re-arm the sync-failure notice after a sync that landed, so the next
/// failure notifies again. Touches only an active row that holds a claim.
pub(crate) const REARM_SYNC_FAILURE_NOTIFICATION_SQL: &str = r"
            UPDATE provider_connections
               SET notified_at = NULL
             WHERE user_id = $1 AND tenant_id = $2 AND provider = $3
               AND status = 'active'
               AND notified_at IS NOT NULL
            ";

/// The provider athletes (`provider_user_id`, each once) whose live grant to
/// provider `$1` the server-level app signs, read from the stored tokens `t`
/// and their connections: no pasted API key (token type `$2`; a NULL type
/// is no pasted key, since every writer stores the type and the Postgres
/// column defaults to `bearer`), no tenant with an active app of its own
/// for the provider, which signs its athletes' grants in place of the
/// server-level app, and the Strava seat filter's BYO and live-grant
/// conditions. The tenant's credentials key `tenant_id` as `uuid` on
/// Postgres and `TEXT` on `SQLite`, so it is cast to the token's text.
///
/// No tenant filter, by design: the server-level app is one client at the
/// provider across every tenant that signs with it, so its grants are counted
/// across them all, and only the count leaves the statement, never a row
/// (see `ProviderConnectionRepository::count_server_level_grants`).
pub(crate) const COUNT_SERVER_LEVEL_GRANTS_SQL: &str = concat!(
    "
            SELECT COUNT(DISTINCT t.provider_user_id) AS n
            FROM user_oauth_tokens t
            WHERE t.provider = $1
              AND COALESCE(t.token_type, '') <> $2
              AND NOT EXISTS (
                  SELECT 1 FROM tenant_oauth_credentials o
                  WHERE CAST(o.tenant_id AS TEXT) = t.tenant_id
                    AND o.provider = t.provider
                    AND o.is_active = TRUE
              )",
    seat_holder_filter_sql!(),
);

fn column_error(col: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to get provider_connections.{col}: {e}"))
}

/// Decode one `provider_connections` row. `try_get` throughout, never
/// `Row::get`, and no defaulted timestamp: a stored value that will not
/// decode is a database error on both drivers, never `Timestamp::now()`.
/// `connection_type` outside the model's vocabulary reads as `Manual`, as
/// both backends always did. `account_role` outside its vocabulary is an
/// error: the column's CHECK admits only the two roles.
///
/// # Errors
/// Returns a database error naming the first column that cannot be decoded,
/// when `user_id` is not a uuid, or when `account_role` names no role.
pub(crate) fn connection_from_row<R>(row: &R) -> AppResult<ProviderConnection>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Option<String>: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Timestamp: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Option<Timestamp>: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let user_id: String = row
        .try_get("user_id")
        .map_err(|e| column_error("user_id", e))?;
    let connection_type: String = row
        .try_get("connection_type")
        .map_err(|e| column_error("connection_type", e))?;
    let status: String = row
        .try_get("status")
        .map_err(|e| column_error("status", e))?;
    let account_role: Option<String> = row
        .try_get("account_role")
        .map_err(|e| column_error("account_role", e))?;
    let account_role = account_role
        .map(|role| {
            ProviderAccountRole::from_str_opt(&role).ok_or_else(|| {
                AppError::database(format!(
                    "provider_connections.account_role holds unknown value `{role}`"
                ))
            })
        })
        .transpose()?;
    Ok(ProviderConnection {
        id: row.try_get("id").map_err(|e| column_error("id", e))?,
        user_id: uuid_column("provider_connections.user_id", &user_id)?,
        tenant_id: row
            .try_get("tenant_id")
            .map_err(|e| column_error("tenant_id", e))?,
        provider: row
            .try_get("provider")
            .map_err(|e| column_error("provider", e))?,
        connection_type: ConnectionType::from_str_value(&connection_type)
            .unwrap_or(ConnectionType::Manual),
        connected_at: row
            .try_get("connected_at")
            .map_err(|e| column_error("connected_at", e))?,
        last_used_at: row
            .try_get("last_used_at")
            .map_err(|e| column_error("last_used_at", e))?,
        status: ConnectionStatus::from_str_value(&status),
        metadata: row
            .try_get("metadata")
            .map_err(|e| column_error("metadata", e))?,
        account_role,
        status_changed_at: row
            .try_get("status_changed_at")
            .map_err(|e| column_error("status_changed_at", e))?,
    })
}

/// Decode one [`REAUTH_NOTICE_STATE_SQL`] row.
///
/// # Errors
/// Returns a database error naming the column that cannot be decoded.
pub(crate) fn notice_state_from_row<R>(row: &R) -> AppResult<ReauthNoticeState>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    Option<Timestamp>: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    Ok(ReauthNoticeState {
        flagged_at: row
            .try_get("status_changed_at")
            .map_err(|e| column_error("status_changed_at", e))?,
        notified_at: row
            .try_get("notified_at")
            .map_err(|e| column_error("notified_at", e))?,
    })
}

/// Emit the whole [`ProviderConnectionRepository`](super::ProviderConnectionRepository)
/// implementation for one backend type.
///
/// No per-engine argument: every column involved has the same shape on both
/// backends (see the module doc). The body is written once here; each
/// backend's shell invokes it with its own type, and sqlx resolves the driver
/// from `self.pool()` per expansion. The body names its consts, helpers and
/// types unqualified, so the invoking shell must `use` every one of them.
macro_rules! impl_provider_connection_repository {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl ProviderConnectionRepository for $ty {
            async fn register_connection(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
                connection_type: &ConnectionType,
                metadata: Option<&str>,
            ) -> AppResult<()> {
                sqlx::query(REGISTER_CONNECTION_SQL)
                    .bind(Uuid::new_v4().to_string())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .bind(connection_type.as_str())
                    .bind(Timestamp::now())
                    .bind(metadata)
                    .execute(self.pool())
                    .await?;

                Ok(())
            }

            async fn remove_connection(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<()> {
                sqlx::query(REMOVE_CONNECTION_SQL)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(())
            }

            async fn lock_clear(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<KeyedLock> {
                self.hold_key(&keyed_lock::provider_clear_key(
                    user_id, tenant_id, provider,
                ))
                .await
            }

            async fn remove_delegated_connection(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(REMOVE_DELEGATED_CONNECTION_SQL)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn set_account_role(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
                role: ProviderAccountRole,
            ) -> AppResult<bool> {
                let result = sqlx::query(SET_ACCOUNT_ROLE_SQL)
                    .bind(role.as_str())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn set_provider_grants(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
                grants: &[String],
            ) -> AppResult<bool> {
                let encoded = serde_json::to_string(grants)
                    .map_err(|e| AppError::internal(format!("serialize provider grants: {e}")))?;
                let result = sqlx::query(SET_PROVIDER_GRANTS_SQL)
                    .bind(encoded)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn provider_grants(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<Option<Vec<String>>> {
                let stored: Option<Option<String>> = sqlx::query_scalar(GET_PROVIDER_GRANTS_SQL)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .fetch_optional(self.pool())
                    .await?;
                stored
                    .flatten()
                    .map(|json| {
                        serde_json::from_str(&json).map_err(|e| {
                            AppError::database(format!("stored provider grants do not parse: {e}"))
                        })
                    })
                    .transpose()
            }

            async fn get_for_user(
                &self,
                user_id: Uuid,
                tenant_id: Option<TenantId>,
            ) -> AppResult<Vec<ProviderConnection>> {
                let rows = match tenant_id {
                    Some(tid) => {
                        sqlx::query(GET_FOR_USER_IN_TENANT_SQL)
                            .bind(user_id.to_string())
                            .bind(tid.to_string())
                            .fetch_all(self.pool())
                            .await?
                    }
                    None => {
                        sqlx::query(GET_FOR_USER_SQL)
                            .bind(user_id.to_string())
                            .fetch_all(self.pool())
                            .await?
                    }
                };

                rows.iter().map(connection_from_row).collect()
            }

            async fn touch_last_used(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<()> {
                sqlx::query(TOUCH_LAST_USED_SQL)
                    .bind(Timestamp::now())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(())
            }

            async fn rank_for_election(
                &self,
                user_id: Uuid,
                tenant_id: Option<TenantId>,
            ) -> AppResult<Vec<ProviderConnection>> {
                let rows = match tenant_id {
                    Some(tid) => {
                        sqlx::query(RANK_FOR_ELECTION_IN_TENANT_SQL)
                            .bind(user_id.to_string())
                            .bind(tid.to_string())
                            .fetch_all(self.pool())
                            .await?
                    }
                    None => {
                        sqlx::query(RANK_FOR_ELECTION_SQL)
                            .bind(user_id.to_string())
                            .fetch_all(self.pool())
                            .await?
                    }
                };

                rows.iter().map(connection_from_row).collect()
            }

            async fn mark_needs_reauth(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
                error_code: Option<&str>,
                attempt_started_at: Timestamp,
            ) -> AppResult<ReauthMark> {
                let flipped = sqlx::query(MARK_NEEDS_REAUTH_SQL)
                    .bind(Timestamp::now())
                    .bind(error_code)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .bind(attempt_started_at)
                    .execute(self.pool())
                    .await?
                    .rows_affected()
                    > 0;
                if flipped {
                    return Ok(reauth_mark(true, None));
                }
                let status_now: Option<String> = sqlx::query_scalar(CONNECTION_STATUS_SQL)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .fetch_optional(self.pool())
                    .await?;

                Ok(reauth_mark(false, status_now.as_deref()))
            }

            async fn mark_needs_reauth_if_token_current(
                &self,
                token: &UserOAuthToken,
                error_code: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(MARK_NEEDS_REAUTH_IF_TOKEN_CURRENT_SQL)
                    .bind(Timestamp::now())
                    .bind(error_code)
                    .bind(token.user_id.to_string())
                    .bind(&token.tenant_id)
                    .bind(&token.provider)
                    .bind(&token.id)
                    .bind(token.updated_at)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn mark_active(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<()> {
                sqlx::query(MARK_ACTIVE_SQL)
                    .bind(Timestamp::now())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(())
            }

            async fn mark_active_if_needs_reauth(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(MARK_ACTIVE_IF_NEEDS_REAUTH_SQL)
                    .bind(Timestamp::now())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn mark_active_if_flagged_for(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
                reason: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(MARK_ACTIVE_IF_FLAGGED_FOR_SQL)
                    .bind(Timestamp::now())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .bind(reason)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn mark_active_unless_flagged_for(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
                reason: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(MARK_ACTIVE_UNLESS_FLAGGED_FOR_SQL)
                    .bind(Timestamp::now())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .bind(reason)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn claim_reauth_notification(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(CLAIM_REAUTH_NOTIFICATION_SQL)
                    .bind(Timestamp::now())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn reauth_notice_state(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<Option<ReauthNoticeState>> {
                let row = sqlx::query(REAUTH_NOTICE_STATE_SQL)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .fetch_optional(self.pool())
                    .await?;
                row.as_ref().map(notice_state_from_row).transpose()
            }

            async fn claim_reauth_notice(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
                replaces: Option<Timestamp>,
                at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(CLAIM_REAUTH_NOTICE_SQL)
                    .bind(at)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .bind(replaces)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn release_reauth_notice(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
                restores: Option<Timestamp>,
                at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(RELEASE_REAUTH_NOTICE_SQL)
                    .bind(restores)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .bind(at)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn restamp_reauth_notice(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<()> {
                sqlx::query(RESTAMP_REAUTH_NOTICE_SQL)
                    .bind(Timestamp::now())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(())
            }

            async fn claim_reauth_retry(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
                due_before: Timestamp,
            ) -> AppResult<bool> {
                let now = Timestamp::now();
                let (first_day, _) = reauth_retry_bounds(now);
                let result = sqlx::query(CLAIM_REAUTH_RETRY_SQL)
                    .bind(now)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .bind(due_before)
                    .bind(first_day)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn list_reauth_retry_due(
                &self,
                due_before: Timestamp,
                limit: i64,
            ) -> AppResult<Vec<ProviderConnection>> {
                let (first_day, give_up) = reauth_retry_bounds(Timestamp::now());
                let rows = sqlx::query(LIST_REAUTH_RETRY_DUE_SQL)
                    .bind(due_before)
                    .bind(limit)
                    .bind(first_day)
                    .bind(give_up)
                    .fetch_all(self.pool())
                    .await?;

                rows.iter().map(connection_from_row).collect()
            }

            async fn claim_sync_failure_notification(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(CLAIM_SYNC_FAILURE_NOTIFICATION_SQL)
                    .bind(Timestamp::now())
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(result.rows_affected() > 0)
            }

            async fn rearm_sync_failure_notification(
                &self,
                user_id: Uuid,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<()> {
                sqlx::query(REARM_SYNC_FAILURE_NOTIFICATION_SQL)
                    .bind(user_id.to_string())
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .execute(self.pool())
                    .await?;

                Ok(())
            }

            async fn count_server_level_grants(&self, provider: &str) -> AppResult<u32> {
                let grants: i64 = sqlx::query_scalar(COUNT_SERVER_LEVEL_GRANTS_SQL)
                    .bind(provider)
                    .bind(API_KEY_TOKEN_TYPE)
                    .fetch_one(self.pool())
                    .await?;
                Ok(u32::try_from(grants).unwrap_or(u32::MAX))
            }

            async fn list_active_connection_users(
                &self,
                tenant_id: TenantId,
                provider: &str,
            ) -> AppResult<Vec<Uuid>> {
                let users: Vec<String> = sqlx::query_scalar(LIST_ACTIVE_CONNECTION_USERS_SQL)
                    .bind(tenant_id.to_string())
                    .bind(provider)
                    .bind(ConnectionType::Delegated.as_str())
                    .fetch_all(self.pool())
                    .await?;
                users
                    .iter()
                    .map(|user| {
                        Uuid::parse_str(user).map_err(|e| {
                            AppError::database(format!("connection user_id is not a UUID: {e}"))
                        })
                    })
                    .collect()
            }
        }
    };
}
pub(crate) use impl_provider_connection_repository;
