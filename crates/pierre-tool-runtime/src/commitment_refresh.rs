// ABOUTME: Commitment-scoped background activity refresh — warms the cache for athletes with a due promise
// ABOUTME: Fetches every connected provider through the shared auth+fetch path so the sweep can label a verdict
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Commitment-driven activity refresh.
//!
//! The commitment sweep counts an athlete's promise against the durable
//! activity cache, which is warmed write-through by chat and tool fetches. An
//! athlete who promised something and then never opened a conversation has a
//! cold window the sweep refuses to read as a miss — so instead of waiting for
//! a chat that may never come, the sweep awaits one of these refreshes inside
//! its pass, under a timeout of its own. Each refresh fetches the commitment window from every provider
//! the athlete has connected, through the same authenticate-and-fetch path a
//! chat turn uses (so every provider — OAuth API or session read — is covered by the
//! one seam), and the write-through plus its fetch-freshness mark is what lets
//! the athlete's next pass trust the count. An OAuth grant beside a usr/pwd
//! session of its provider is passed over: its name resolves to the session,
//! which its own connection reads once (carnet#1494). De-duplicated per
//! `(tenant, user)` so the sweep and the break nudge, or two instances' ticks,
//! cannot stack fetches for the same athlete.
//!
//! A refresh is always awaited by its caller, never spawned: the break nudge
//! runs inside the routine wake Cloud Tasks delivers, the sweep inside its
//! periodic tick, and the instance is billed for CPU only while it serves a
//! request (ADR-037), so a task left running after either ended would stall
//! until some later request and die with a reaped instance (carnet#1352,
//! carnet#1920).

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use pierre_core::models::{ProviderConnection, TenantId};
use pierre_providers::core::ActivityQueryParams;
use pierre_providers::request_budget::in_background;
use tracing::{info, warn};
use uuid::Uuid;

use crate::activity_fetch::{connection_grant_beside_session, fetch_provider_activities};
use crate::runtime::ToolRuntime;

/// Cap on activities pulled per provider for one refresh. A commitment window
/// is at most 30 days, so this never truncates a real working set (it mirrors
/// the sweep's own activity scan limit).
const REFRESH_FETCH_LIMIT: usize = 200;

/// In-flight refresh keys (`tenant:user`) so two refreshes of one athlete —
/// the sweep's and the break nudge's, or two instances' ticks racing a slow
/// session read — cannot stack duplicate provider fetches.
static IN_FLIGHT_REFRESHES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn in_flight_key(tenant_id: TenantId, user_id: Uuid) -> String {
    format!("{tenant_id}:{user_id}")
}

/// An athlete's in-flight refresh slot, released when dropped, so a refresh
/// that ends early, panics, is cancelled with its request or is cut by the
/// sweep's timeout never pins it.
struct InFlight(String);

impl InFlight {
    /// Take the athlete's slot, or `None` when a refresh already holds it.
    ///
    /// The guard is built only once the lock is released, and only when the
    /// key was inserted: a guard built for a held athlete would be dropped at
    /// once, and its `Drop` would lock the set again under the same lock (a
    /// deadlock) and free the slot the running refresh holds.
    fn take(tenant_id: TenantId, user_id: Uuid) -> Option<Self> {
        let key = in_flight_key(tenant_id, user_id);
        let inserted = IN_FLIGHT_REFRESHES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone());
        if inserted {
            Some(Self(key))
        } else {
            None
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT_REFRESHES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Fetch the window starting at `window_start_ts` (unix seconds) from every
/// provider the athlete has connected, awaited by the caller.
///
/// The fetch finishes before the caller returns, so it is never left to run
/// on an instance that has no CPU once the caller's request has answered
/// (carnet#1352). No athlete waits on its result, so its session reads count
/// as background (carnet#1661). A caller may drop the future to bound it: the
/// slot is released with it.
///
/// Returns `true` if this call ran the fetch, `false` when a refresh was
/// already in flight for this athlete.
pub async fn refresh_commitment_activities(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    window_start_ts: i64,
) -> bool {
    let Some(_slot) = InFlight::take(tenant_id, user_id) else {
        return false;
    };
    in_background(run_commitment_refresh(
        runtime,
        user_id,
        tenant_id,
        window_start_ts,
    ))
    .await;
    true
}

/// Fetch the window from each of the athlete's connected providers. Per-provider
/// failures are logged by the shared fetch path and skipped — a dead provider
/// must not stop a live one from producing the count.
async fn run_commitment_refresh(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    window_start_ts: i64,
) {
    let connections = match runtime
        .repos()
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await
    {
        Ok(connections) => connections,
        Err(e) => {
            warn!(
                user_id = %user_id,
                error = %e,
                "Commitment refresh: failed to list connected providers"
            );
            return;
        }
    };
    if connections.is_empty() {
        info!(
            user_id = %user_id,
            "Commitment refresh: athlete has no connected providers; nothing to fetch"
        );
        return;
    }

    let (providers, fetched) =
        fetch_window_across_providers(runtime, user_id, tenant_id, window_start_ts, &connections)
            .await;

    info!(
        user_id = %user_id,
        providers,
        fetched,
        "Commitment refresh: fetched the commitment window across connected providers"
    );
}

/// Fetch `[window_start_ts, now]` from the provider of each of
/// `connections` through the shared authenticate-and-fetch path, returning
/// how many providers were read and the total activities fetched.
///
/// A grant beside a session is passed over: it is the session's fallback,
/// and its name resolves to the session, which its own connection reads, so
/// the session is read once and the API is never read beside it
/// (carnet#1494).
async fn fetch_window_across_providers(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    window_start_ts: i64,
    connections: &[ProviderConnection],
) -> (usize, usize) {
    let params = ActivityQueryParams {
        limit: Some(REFRESH_FETCH_LIMIT),
        offset: None,
        before: None,
        after: Some(window_start_ts),
    };
    let tenant_str = tenant_id.to_string();
    let (mut read, mut fetched) = (0_usize, 0_usize);
    for connection in connections {
        if connection_grant_beside_session(runtime, user_id, connection).await {
            continue;
        }
        read += 1;
        if let Some(activities) =
            fetch_provider_activities(runtime, &connection.provider, user_id, &tenant_str, &params)
                .await
        {
            fetched += activities.len();
        }
    }
    (read, fetched)
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::time::Duration;

    use tokio::time;

    use super::*;

    #[test]
    fn one_athlete_holds_one_slot_until_it_is_dropped() {
        let (tenant, user) = (TenantId::from_uuid(Uuid::new_v4()), Uuid::new_v4());
        let held = InFlight::take(tenant, user).expect("fixture: the slot starts free");
        assert!(
            InFlight::take(tenant, user).is_none(),
            "bug: a second refresh took a held athlete's slot"
        );
        assert!(
            InFlight::take(tenant, Uuid::new_v4()).is_some(),
            "bug: another athlete's refresh was blocked by this one"
        );
        drop(held);
        assert!(
            InFlight::take(tenant, user).is_some(),
            "bug: a finished refresh pinned its slot"
        );
    }

    /// The sweep bounds a refresh by dropping it at its timeout: the slot must
    /// go with the future, or the athlete is never refreshed again.
    #[tokio::test]
    async fn a_refresh_cut_by_a_timeout_releases_its_slot() {
        let (tenant, user) = (TenantId::from_uuid(Uuid::new_v4()), Uuid::new_v4());
        let stuck = async {
            let _slot = InFlight::take(tenant, user).expect("fixture: the slot starts free");
            future::pending::<()>().await;
        };
        let cut = time::timeout(Duration::from_millis(10), stuck).await;
        assert!(cut.is_err(), "fixture: the stuck refresh never finishes");
        assert!(
            InFlight::take(tenant, user).is_some(),
            "bug: a refresh cut by its timeout pinned the athlete's slot"
        );
    }
}
