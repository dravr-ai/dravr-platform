// ABOUTME: Leaves the athletes whose connection is flagged for a reconnect off the scheduled sync's roster
// ABOUTME: A flagged session is never visited; a flagged OAuth grant or API key once a day, across every instance
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::constants::oauth::providers::TOKEN_TYPE_SESSION;
use pierre_core::models::ConnectionStatus;
use pierre_database::repositories::ConnectedUserRow;
use pierre_providers::backend_resolver::sync_backend;
use tracing::{debug, warn};

use super::PierreSyncStorage;

/// Fewest hours between a flag, or the last visit, and the next visit of a
/// connection flagged for a reconnect that is no signed-in session.
const FLAGGED_VISIT_INTERVAL: Elapsed = Elapsed::hours(24);

impl PierreSyncStorage {
    /// `rows`, less the connections flagged for a reconnect that are not due
    /// a visit (carnet#2130).
    ///
    /// The roster is read on every poll, and each visit of a dead connection
    /// fails the same way, so what a flagged one gets depends on what a visit
    /// can still do for it:
    ///
    /// - A signed-in session: none. A sync hands it out to no read
    ///   ([`super::PierreSyncStorage::get_credentials`] answers none); the
    ///   throttled retry of the capture sweep and Home
    ///   (`pierre_tool_runtime::reauth_retry`) is what reads it again.
    /// - An OAuth grant: one a day. Its refresh, refused again, is what sends
    ///   the reconnect reminders that fall due while the athlete is away, and
    ///   one that lands re-arms a connection flagged over our own client
    ///   credentials.
    /// - An API key, or a grant stored with no refresh token: one a day too.
    ///   Nothing renews it, so the visit is one read with the stored
    ///   credential, which keeps the wellness of an athlete flagged by mistake
    ///   at most a day late. It sends no reminder and clears no flag: a live
    ///   activity read or a reconnect does that.
    /// - A `revoked` connection: none, whatever its credential.
    ///
    /// A connection that is re-armed or reconnected is back at the next poll,
    /// and one whose status cannot be read stays on the roster: the sync then
    /// reports what it finds. The listing that keeps a flagged connection has
    /// claimed its visit of the day, so `rows` holds only athletes the caller
    /// goes on to sync.
    pub(super) async fn without_flagged_connections(
        &self,
        provider: &str,
        rows: Vec<ConnectedUserRow>,
    ) -> Vec<ConnectedUserRow> {
        let backend = sync_backend(provider);
        let mut kept = Vec::with_capacity(rows.len());
        let mut flagged = 0_usize;
        for row in rows {
            if self.is_visited(&row, provider, &backend).await {
                kept.push(row);
            } else {
                flagged += 1;
            }
        }
        if flagged > 0 {
            debug!(
                provider,
                flagged, "Health sync roster leaves out the connections flagged for a reconnect"
            );
        }
        kept
    }

    /// Whether this poll visits the athlete's `backend` connection; `true`
    /// (logged) when its status cannot be read, and for a token with no
    /// connection row.
    async fn is_visited(&self, row: &ConnectedUserRow, provider: &str, backend: &str) -> bool {
        let connections = match self
            .registry
            .provider_connections
            .get_for_user(row.user_id.as_uuid(), Some(row.tenant_id))
            .await
        {
            Ok(connections) => connections,
            Err(e) => {
                warn!(
                    user_id = %row.user_id,
                    provider = backend,
                    error = %e,
                    "could not read whether the connection is flagged; kept on the roster"
                );
                return true;
            }
        };
        let status = connections
            .iter()
            .find(|connection| connection.provider == backend)
            .map(|connection| &connection.status);
        match status {
            None | Some(ConnectionStatus::Active) => true,
            Some(ConnectionStatus::Revoked) => false,
            // A session's claim is its own retry's, never this sync's to spend.
            Some(ConnectionStatus::NeedsReauth) => {
                row.token_type != TOKEN_TYPE_SESSION
                    && self.claims_daily_visit(row, provider, backend).await
            }
        }
    }

    /// Claim the one visit a day of a `needs_reauth` connection, on whichever
    /// instance asks first.
    ///
    /// Not claimed while the athlete's request budget is held: the cycle
    /// skips a held athlete, and the visit would be spent on nothing. A claim
    /// that cannot be written claims nothing (logged), since an unthrottled
    /// visit is what it prevents.
    async fn claims_daily_visit(
        &self,
        row: &ConnectedUserRow,
        provider: &str,
        backend: &str,
    ) -> bool {
        let budget = self
            .request_budget_of(&row.user_id.to_string(), provider)
            .await;
        if let Some(budget) = budget {
            if matches!(budget.background_hold(backend).await, Ok(Some(_))) {
                return false;
            }
        }
        self.registry
            .provider_connections
            .claim_reauth_retry(
                row.user_id.as_uuid(),
                row.tenant_id,
                backend,
                Timestamp::now() - FLAGGED_VISIT_INTERVAL,
            )
            .await
            .inspect_err(|e| {
                warn!(
                    user_id = %row.user_id,
                    provider = backend,
                    error = %e,
                    "could not claim the flagged connection's daily visit; left off the roster"
                );
            })
            .unwrap_or(false)
    }
}
