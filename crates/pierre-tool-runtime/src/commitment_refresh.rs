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
//! a chat that may never come, the sweep requests one of these bounded
//! refreshes. Each refresh fetches the commitment window from every provider
//! the athlete has connected, through the same authenticate-and-fetch path a
//! chat turn uses (so every provider — OAuth API or session read — is covered by the
//! one seam), and the write-through plus its fetch-freshness mark is what lets
//! the next sweep tick trust the count. An OAuth grant beside a usr/pwd
//! session of its provider is passed over: its name resolves to the session,
//! which its own connection reads once (carnet#1494). De-duplicated per
//! `(tenant, user)` so hourly ticks cannot stack fetches for the same athlete.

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

/// In-flight refresh keys (`tenant:user`) so a sweep tick that defers several
/// of one athlete's commitments — or two ticks racing a slow session read — cannot
/// stack duplicate provider fetches.
static IN_FLIGHT_REFRESHES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn in_flight_key(tenant_id: TenantId, user_id: Uuid) -> String {
    format!("{tenant_id}:{user_id}")
}

/// An athlete's in-flight refresh slot, released when dropped, so a refresh
/// that ends early, panics or is cancelled with its request never pins it.
struct InFlight(String);

impl InFlight {
    /// Take the athlete's slot, or `None` when a refresh already holds it.
    fn take(tenant_id: TenantId, user_id: Uuid) -> Option<Self> {
        let key = in_flight_key(tenant_id, user_id);
        IN_FLIGHT_REFRESHES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone())
            .then_some(Self(key))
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

/// Spawn a bounded background job that fetches the window starting at
/// `window_start_ts` (unix seconds) from every provider the athlete has
/// connected, writing through to the durable activity cache.
///
/// Returns `true` if a new job was started, `false` when one was already in
/// flight for this athlete.
pub fn spawn_commitment_activity_refresh(
    runtime: Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    window_start_ts: i64,
) -> bool {
    let Some(slot) = InFlight::take(tenant_id, user_id) else {
        return false;
    };

    // The commitment sweep's refresh: nobody waits on it, so its session
    // reads count as background (carnet#1661).
    tokio::spawn(in_background(async move {
        run_commitment_refresh(&runtime, user_id, tenant_id, window_start_ts).await;
        drop(slot);
    }));
    true
}

/// Fetch the window starting at `window_start_ts` (unix seconds) from every
/// provider the athlete has connected, awaited by the caller.
///
/// For a caller running inside a request: the fetch finishes before the
/// request answers, so it is never left to run on an instance that has no
/// CPU once the response is sent (carnet#1352). Nobody waits on its result,
/// so its session reads still count as background (carnet#1661).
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
