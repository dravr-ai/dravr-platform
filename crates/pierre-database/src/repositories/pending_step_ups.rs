// ABOUTME: Repository trait, statements and shared body for the in-app step-up asks: an app's refused call the athlete can approve in the Dravr app
// ABOUTME: Every statement filters tenant_id and user_id; a re-record unions the streams and moves the expiry, a list sweeps the expired (carnet#1833)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! In-app step-up asks (carnet#1833).
//!
//! An outside app acting for an athlete under an OAuth grant is refused a
//! call the athlete could fix: a one-off read of T2 streams beyond the grant
//! ([`PendingStepUpKind::OneOffRead`]) or an agent write to a stream the app
//! has no live write permission for ([`PendingStepUpKind::AgentWrite`]). The
//! refusal records an ask in `pending_step_ups`, under the token's own
//! parent grant; the athlete approves it in the Dravr app with a passkey,
//! which stores the child grant a re-authorization would have stored.
//!
//! - One ask per (tenant, user, parent, kind). Recording again unions the
//!   streams, replaces the tool and moves `refused_at` and `expires_at`
//!   ([`PENDING_STEP_UP_TTL_SECS`] after the refusal).
//! - An ask is recorded only under a live read parent of the same user,
//!   tenant and client; it is listed and read only while unexpired and while
//!   that parent is not revoked or expired. Its foreign key cascades from
//!   the parent row, so a hard-deleted grant takes its asks with it.
//! - No sweep runs in the background: [`PendingStepUpRepository::record_pending_step_up`]
//!   and [`PendingStepUpRepository::list_live_pending_step_ups`] delete the
//!   athlete's expired asks first.
//!
//! `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
//! Postgres. Ids are `TEXT` on both engines, as `oauth_client_grants` keeps
//! them, and `streams` a JSON array of strings. Instants bind as a
//! `Timestamp`, a `TIMESTAMPTZ` on Postgres and on `SQLite` the UTC RFC 3339
//! text that sorts in time order, so `<` and `>` compare instants on both.

use std::fmt::Display;

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{PendingStepUpKind, PENDING_STEP_UP_TTL_SECS};
use sqlx::{ColumnIndex, Decode, Row, Type};

/// An ask to record, as a refusal sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewPendingStepUp<'ask> {
    /// The tenant the parent grant belongs to
    pub tenant_id: &'ask str,
    /// The athlete the refused app acts for
    pub user_id: &'ask str,
    /// The refused app's OAuth client id
    pub client_id: &'ask str,
    /// The token's own grant (its `client_grant_id` claim), the parent an
    /// approval stores its child under
    pub parent_grant_id: &'ask str,
    /// What the approval stores
    pub kind: PendingStepUpKind,
    /// The streams the refused call named
    pub streams: &'ask [String],
    /// The refused tool, shown to the athlete
    pub tool_name: &'ask str,
}

/// A recorded ask, as the athlete is shown it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingStepUp {
    /// A uuid v4
    pub id: String,
    /// The tenant the parent grant belongs to
    pub tenant_id: String,
    /// The athlete the refused app acts for
    pub user_id: String,
    /// The refused app's OAuth client id
    pub client_id: String,
    /// The parent grant an approval stores its child under
    pub parent_grant_id: String,
    /// What the approval stores
    pub kind: PendingStepUpKind,
    /// Every stream the refused calls named since the ask was recorded,
    /// first named first
    pub streams: Vec<String>,
    /// The last refused tool
    pub tool_name: String,
    /// When the ask was first recorded
    pub created_at: Timestamp,
    /// The last refusal that recorded it
    pub refused_at: Timestamp,
    /// After this instant the ask is no longer offered
    pub expires_at: Timestamp,
}

/// Record, read and answer the in-app step-up asks.
#[async_trait]
pub trait PendingStepUpRepository: Send + Sync {
    /// Record `ask`, refused at `now`, first deleting the athlete's asks
    /// expired at `now` in the tenant, in one transaction.
    ///
    /// The ask for the same tenant, user, parent and kind is the same row: a
    /// later record adds the streams it does not hold yet, replaces the tool
    /// and moves `refused_at` to `now` and `expires_at` to
    /// [`PENDING_STEP_UP_TTL_SECS`] after it.
    ///
    /// Returns the ask's id, or `None`, recording nothing, when the parent is
    /// not a live read grant of the same user, tenant and client (revoked, a
    /// child, an agent-write grant, or another person's).
    async fn record_pending_step_up(
        &self,
        ask: &NewPendingStepUp<'_>,
        now: Timestamp,
    ) -> AppResult<Option<String>>;

    /// The athlete's asks in `tenant_id` that are unexpired at `now` and
    /// whose parent is neither revoked nor expired, most recently refused
    /// first. The athlete's asks expired at `now` are deleted first.
    async fn list_live_pending_step_ups(
        &self,
        user_id: &str,
        tenant_id: &str,
        now: Timestamp,
    ) -> AppResult<Vec<PendingStepUp>>;

    /// The athlete's ask `id` in `tenant_id`, when it is unexpired at `now`
    /// and its parent neither revoked nor expired; `None` otherwise.
    async fn get_pending_step_up(
        &self,
        id: &str,
        user_id: &str,
        tenant_id: &str,
        now: Timestamp,
    ) -> AppResult<Option<PendingStepUp>>;

    /// Delete the athlete's ask `id` in `tenant_id`, approved or declined.
    /// Answers whether they held it.
    async fn delete_pending_step_up(
        &self,
        id: &str,
        user_id: &str,
        tenant_id: &str,
    ) -> AppResult<bool>;

    /// Delete the athlete's asks of `kind` from app `client_id` in
    /// `tenant_id`, whichever parent they name: a re-authorization on the
    /// hosted consent screen stored the child they asked for. Answers how
    /// many went.
    async fn delete_pending_step_ups_for_client(
        &self,
        user_id: &str,
        tenant_id: &str,
        client_id: &str,
        kind: PendingStepUpKind,
    ) -> AppResult<u64>;
}

/// Delete the asks of person `$2` in tenant `$1` expired at `$3`.
pub(crate) const DELETE_EXPIRED_PENDING_STEP_UPS_SQL: &str = r"
            DELETE FROM pending_step_ups
            WHERE tenant_id = $1 AND user_id = $2 AND expires_at <= $3
            ";

/// Record an ask under a live read parent of the person in the tenant.
///
/// The tenant, user and client are read from the grant row: `$1` id, `$2` tenant,
/// `$3` user, `$4` client, `$5` parent, `$6` kind, `$7` streams, `$8` tool,
/// `$9` the refusal instant, `$10` `expires_at`. An existing ask keeps its
/// id, `created_at` and streams; the caller unions the streams it returns.
pub(crate) const RECORD_PENDING_STEP_UP_SQL: &str = r"
            INSERT INTO pending_step_ups
                (id, tenant_id, user_id, client_id, parent_grant_id, kind, streams,
                 tool_name, created_at, refused_at, expires_at)
            SELECT $1, tenant_id, user_id, client_id, id, $6, $7, $8, $9, $9, $10
            FROM oauth_client_grants
            WHERE id = $5 AND tenant_id = $2 AND user_id = $3 AND client_id = $4
              AND revoked_at IS NULL AND parent_grant_id IS NULL
              AND scope <> 'pdpp:agent_write'
            ON CONFLICT (tenant_id, user_id, parent_grant_id, kind) DO UPDATE
                SET tool_name = excluded.tool_name,
                    refused_at = excluded.refused_at,
                    expires_at = excluded.expires_at
            RETURNING id, streams
            ";

/// Store the streams `$1` of ask `$2` of person `$4` in tenant `$3`.
pub(crate) const UPDATE_PENDING_STEP_UP_STREAMS_SQL: &str = r"
            UPDATE pending_step_ups
            SET streams = $1
            WHERE id = $2 AND tenant_id = $3 AND user_id = $4
            ";

/// The asks of person `$2` in tenant `$1` unexpired at `$3` under a parent
/// that is neither revoked nor expired, most recently refused first.
pub(crate) const LIST_LIVE_PENDING_STEP_UPS_SQL: &str = r"
            SELECT a.id, a.tenant_id, a.user_id, a.client_id, a.parent_grant_id, a.kind,
                   a.streams, a.tool_name, a.created_at, a.refused_at, a.expires_at
            FROM pending_step_ups a
            JOIN oauth_client_grants g ON g.id = a.parent_grant_id
            WHERE a.tenant_id = $1 AND a.user_id = $2 AND a.expires_at > $3
              AND g.tenant_id = $1 AND g.user_id = $2 AND g.revoked_at IS NULL
              AND (g.expires_at IS NULL OR g.expires_at > $3)
            ORDER BY a.refused_at DESC, a.id
            ";

/// The ask `$1` of person `$3` in tenant `$2` while it is unexpired at `$4`
/// under a parent that is neither revoked nor expired.
pub(crate) const GET_PENDING_STEP_UP_SQL: &str = r"
            SELECT a.id, a.tenant_id, a.user_id, a.client_id, a.parent_grant_id, a.kind,
                   a.streams, a.tool_name, a.created_at, a.refused_at, a.expires_at
            FROM pending_step_ups a
            JOIN oauth_client_grants g ON g.id = a.parent_grant_id
            WHERE a.id = $1 AND a.tenant_id = $2 AND a.user_id = $3 AND a.expires_at > $4
              AND g.tenant_id = $2 AND g.user_id = $3 AND g.revoked_at IS NULL
              AND (g.expires_at IS NULL OR g.expires_at > $4)
            ";

/// Delete the ask `$1` of person `$3` in tenant `$2`.
pub(crate) const DELETE_PENDING_STEP_UP_SQL: &str = r"
            DELETE FROM pending_step_ups
            WHERE id = $1 AND tenant_id = $2 AND user_id = $3
            ";

/// Delete the asks of kind `$4` from client `$3` of person `$2` in tenant
/// `$1`.
pub(crate) const DELETE_PENDING_STEP_UPS_FOR_CLIENT_SQL: &str = r"
            DELETE FROM pending_step_ups
            WHERE tenant_id = $1 AND user_id = $2 AND client_id = $3 AND kind = $4
            ";

/// The error for a read or write of `pending_step_ups` that failed.
pub(crate) fn pending_step_up_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to {action} a pending step-up: {e}"))
}

/// When an ask recorded at `now` stops being offered.
pub(crate) fn pending_step_up_expiry(now: Timestamp) -> Timestamp {
    now + Elapsed::seconds(PENDING_STEP_UP_TTL_SECS)
}

/// The stored form of a stream list: a JSON array of strings.
///
/// # Errors
/// A database error when the list cannot be serialized.
pub(crate) fn encode_streams(streams: &[String]) -> AppResult<String> {
    serde_json::to_string(streams).map_err(|e| pending_step_up_error("encode", e))
}

/// The stream list a stored JSON array holds.
///
/// # Errors
/// A database error for a value that is not a JSON array of strings.
pub(crate) fn decode_streams(stored: &str) -> AppResult<Vec<String>> {
    serde_json::from_str(stored).map_err(|e| pending_step_up_error("decode", e))
}

/// `held` followed by each of `named` it does not hold yet, in order.
pub(crate) fn union_streams(held: &[String], named: &[String]) -> Vec<String> {
    let mut union = held.to_vec();
    for stream in named {
        if !union.contains(stream) {
            union.push(stream.clone());
        }
    }
    union
}

/// The ask a [`LIST_LIVE_PENDING_STEP_UPS_SQL`] row holds.
///
/// # Errors
/// A database error for a column that cannot be decoded, or a kind or
/// stream list this server never writes.
pub(crate) fn pending_step_up_from_row<R>(row: &R) -> AppResult<PendingStepUp>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> String: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Timestamp: Decode<'r, R::Database> + Type<R::Database>,
{
    let decode = |e| pending_step_up_error("decode", e);
    let kind: String = row.try_get("kind").map_err(decode)?;
    let streams: String = row.try_get("streams").map_err(decode)?;
    Ok(PendingStepUp {
        id: row.try_get("id").map_err(decode)?,
        tenant_id: row.try_get("tenant_id").map_err(decode)?,
        user_id: row.try_get("user_id").map_err(decode)?,
        client_id: row.try_get("client_id").map_err(decode)?,
        parent_grant_id: row.try_get("parent_grant_id").map_err(decode)?,
        kind: PendingStepUpKind::parse(&kind).ok_or_else(|| {
            pending_step_up_error("decode", format!("unknown step-up kind {kind:?}"))
        })?,
        streams: decode_streams(&streams)?,
        tool_name: row.try_get("tool_name").map_err(decode)?,
        created_at: row.try_get("created_at").map_err(decode)?,
        refused_at: row.try_get("refused_at").map_err(decode)?,
        expires_at: row.try_get("expires_at").map_err(decode)?,
    })
}

/// Emit the whole [`PendingStepUpRepository`] implementation for one backend
/// type; sqlx resolves the driver from `self.pool()`.
///
/// The invoking shell must `use` every statement and helper named here,
/// `sqlx::Row` included.
macro_rules! impl_pending_step_up_repository {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl PendingStepUpRepository for $ty {
            async fn record_pending_step_up(
                &self,
                ask: &NewPendingStepUp<'_>,
                now: Timestamp,
            ) -> AppResult<Option<String>> {
                let mut tx = self
                    .pool()
                    .begin()
                    .await
                    .map_err(|e| pending_step_up_error("begin recording", e))?;
                sqlx::query(DELETE_EXPIRED_PENDING_STEP_UPS_SQL)
                    .bind(ask.tenant_id)
                    .bind(ask.user_id)
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| pending_step_up_error("sweep", e))?;
                let row = sqlx::query(RECORD_PENDING_STEP_UP_SQL)
                    .bind(Uuid::new_v4().to_string())
                    .bind(ask.tenant_id)
                    .bind(ask.user_id)
                    .bind(ask.client_id)
                    .bind(ask.parent_grant_id)
                    .bind(ask.kind.as_str())
                    .bind(encode_streams(ask.streams)?)
                    .bind(ask.tool_name)
                    .bind(now)
                    .bind(pending_step_up_expiry(now))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| pending_step_up_error("record", e))?;
                let Some(row) = row else {
                    tx.commit()
                        .await
                        .map_err(|e| pending_step_up_error("commit recording", e))?;
                    return Ok(None);
                };
                let id: String = row
                    .try_get("id")
                    .map_err(|e| pending_step_up_error("decode", e))?;
                let stored: String = row
                    .try_get("streams")
                    .map_err(|e| pending_step_up_error("decode", e))?;
                let held = decode_streams(&stored)?;
                let union = union_streams(&held, ask.streams);
                if union != held {
                    sqlx::query(UPDATE_PENDING_STEP_UP_STREAMS_SQL)
                        .bind(encode_streams(&union)?)
                        .bind(&id)
                        .bind(ask.tenant_id)
                        .bind(ask.user_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| pending_step_up_error("widen", e))?;
                }
                tx.commit()
                    .await
                    .map_err(|e| pending_step_up_error("commit recording", e))?;
                Ok(Some(id))
            }

            async fn list_live_pending_step_ups(
                &self,
                user_id: &str,
                tenant_id: &str,
                now: Timestamp,
            ) -> AppResult<Vec<PendingStepUp>> {
                sqlx::query(DELETE_EXPIRED_PENDING_STEP_UPS_SQL)
                    .bind(tenant_id)
                    .bind(user_id)
                    .bind(now)
                    .execute(self.pool())
                    .await
                    .map_err(|e| pending_step_up_error("sweep", e))?;
                let rows = sqlx::query(LIST_LIVE_PENDING_STEP_UPS_SQL)
                    .bind(tenant_id)
                    .bind(user_id)
                    .bind(now)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| pending_step_up_error("list", e))?;
                rows.iter().map(pending_step_up_from_row).collect()
            }

            async fn get_pending_step_up(
                &self,
                id: &str,
                user_id: &str,
                tenant_id: &str,
                now: Timestamp,
            ) -> AppResult<Option<PendingStepUp>> {
                let row = sqlx::query(GET_PENDING_STEP_UP_SQL)
                    .bind(id)
                    .bind(tenant_id)
                    .bind(user_id)
                    .bind(now)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| pending_step_up_error("read", e))?;
                row.as_ref().map(pending_step_up_from_row).transpose()
            }

            async fn delete_pending_step_up(
                &self,
                id: &str,
                user_id: &str,
                tenant_id: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(DELETE_PENDING_STEP_UP_SQL)
                    .bind(id)
                    .bind(tenant_id)
                    .bind(user_id)
                    .execute(self.pool())
                    .await
                    .map_err(|e| pending_step_up_error("delete", e))?;
                Ok(result.rows_affected() > 0)
            }

            async fn delete_pending_step_ups_for_client(
                &self,
                user_id: &str,
                tenant_id: &str,
                client_id: &str,
                kind: PendingStepUpKind,
            ) -> AppResult<u64> {
                let result = sqlx::query(DELETE_PENDING_STEP_UPS_FOR_CLIENT_SQL)
                    .bind(tenant_id)
                    .bind(user_id)
                    .bind(client_id)
                    .bind(kind.as_str())
                    .execute(self.pool())
                    .await
                    .map_err(|e| pending_step_up_error("delete the client's", e))?;
                Ok(result.rows_affected())
            }
        }
    };
}
pub(crate) use impl_pending_step_up_repository;

#[cfg(test)]
mod tests {
    use super::*;

    fn streams(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_union_keeps_the_held_order_and_adds_each_new_stream_once() {
        assert_eq!(
            union_streams(
                &streams(&["labs", "vitals"]),
                &streams(&["vitals", "sleep", "sleep"]),
            ),
            streams(&["labs", "vitals", "sleep"]),
            "bug: a stream was dropped, reordered or repeated"
        );
        assert_eq!(
            union_streams(&streams(&["labs"]), &streams(&["labs"])),
            streams(&["labs"]),
            "bug: a stream already held was added again"
        );
    }

    #[test]
    fn a_stream_list_reads_back_and_anything_else_is_refused() {
        let list = streams(&["labs", "vital_signs"]);
        assert_eq!(
            decode_streams(&encode_streams(&list).unwrap()).unwrap(),
            list,
            "bug: round trip"
        );
        assert!(
            decode_streams("labs").is_err(),
            "bug: a value that is not a JSON array decoded"
        );
    }

    #[test]
    fn an_ask_expires_the_ttl_after_its_refusal() {
        let now = Timestamp::now();
        let expiry = pending_step_up_expiry(now);
        assert_eq!(
            expiry.epoch_seconds() - now.epoch_seconds(),
            PENDING_STEP_UP_TTL_SECS,
            "bug: the expiry is not the ttl after the refusal"
        );
    }
}
