// ABOUTME: Leaves the athletes whose signed-in session is flagged for a reconnect off the scheduled sync's roster
// ABOUTME: The roster is read every poll, so a dead session costs no attempt, failure line or metric until it is re-armed
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_database::repositories::ConnectedUserRow;
use pierre_providers::backend_resolver::sync_backend;
use tracing::{debug, warn};

use super::PierreSyncStorage;
use crate::sciotte_health_reader::session_flagged;

impl PierreSyncStorage {
    /// `rows`, less the signed-in sessions flagged for a reconnect.
    ///
    /// A sync hands such a session out to no read
    /// ([`super::PierreSyncStorage::get_credentials`] answers none), so a
    /// scheduled visit of it could only fail, and the scheduler would log that
    /// failure on every poll for as long as the session stays dead. What reads
    /// it again is a reconnect, or the throttled retry of the capture sweep and
    /// Home (`pierre_tool_runtime::reauth_retry`); either returns it to the
    /// roster by clearing the flag. The flagging itself is logged once, where it
    /// happens. A connection that cannot be read stays on the roster: the sync
    /// then reports what it finds.
    pub(super) async fn without_flagged_sessions(
        &self,
        provider: &str,
        rows: Vec<ConnectedUserRow>,
    ) -> Vec<ConnectedUserRow> {
        let backend = sync_backend(provider);
        let mut kept = Vec::with_capacity(rows.len());
        let mut flagged = 0_usize;
        for row in rows {
            if self.session_is_flagged(&row, &backend).await {
                flagged += 1;
            } else {
                kept.push(row);
            }
        }
        if flagged > 0 {
            debug!(
                provider,
                flagged, "Health sync roster leaves out the sessions flagged for a reconnect"
            );
        }
        kept
    }

    /// Whether the athlete's `backend` credential is a flagged session
    /// ([`session_flagged`]); `false` (logged) when that cannot be read.
    async fn session_is_flagged(&self, row: &ConnectedUserRow, backend: &str) -> bool {
        session_flagged(
            &*self.registry.provider_connections,
            row.user_id.as_uuid(),
            row.tenant_id,
            backend,
            &row.token_type,
        )
        .await
        .inspect_err(|e| {
            warn!(
                user_id = %row.user_id,
                provider = backend,
                error = %e,
                "could not read whether the signed-in session is flagged; kept on the roster"
            );
        })
        .unwrap_or(false)
    }
}
