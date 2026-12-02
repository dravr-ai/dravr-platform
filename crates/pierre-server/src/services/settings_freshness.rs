// ABOUTME: Request-driven re-read of the runtime policy rows, so an admin save reaches every instance
// ABOUTME: A request finding the Guardian and harness snapshots older than the bound reloads both, one reload at a time

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! How an admin save reaches every instance.
//!
//! A save writes the row and installs the new snapshot on the one instance the
//! request landed on. The deployment runs several with no session affinity, so
//! the others hear about it here, and an instance that booted on defaults after
//! a read failure recovers here.
//!
//! The re-read rides on requests rather than on a timer. The API runs with
//! Cloud Run's `cpu_idle` (ADR-037): an instance has CPU only while it serves a
//! request, so a per-instance timer does not tick between requests, and an
//! instance serving nothing enforces nothing that could go stale. A request is
//! exactly when the policy is read, so the request that finds the snapshots
//! older than the bound (`PIERRE_SETTINGS_POLL_INTERVAL_SECS`, default 30 s)
//! reloads both before it proceeds.
//!
//! One reload runs at a time per instance. A request arriving while another
//! reloads proceeds on the snapshot in force instead of waiting: that snapshot
//! is at most one bound plus one reload old, which is the staleness the bound
//! already accepts, and waiting would add two database reads of latency to
//! every request that overlaps a reload for no gain in correctness.
//!
//! A reload that fails to read keeps the policy in force (each registry logs
//! it) and still counts as a reload, so a database outage costs one attempt per
//! bound per instance, not one per request.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use pierre_contremaitre::harness_config_registry::HarnessConfigRegistry;
use pierre_database::backends::factory::Database;
use pierre_tool_runtime::guardian::GuardianConfigRegistry;
use tokio::sync::Mutex as AsyncMutex;
use tracing::debug;

use crate::mcp::resources::ServerContext;

/// How old the snapshots may get before a request reloads them, unless
/// `PIERRE_SETTINGS_POLL_INTERVAL_SECS` says otherwise.
const DEFAULT_MAX_AGE_SECS: u64 = 30;

/// The staleness bound for the deployment's setting, or the default.
fn settings_max_age(configured_secs: Option<u64>) -> Duration {
    Duration::from_secs(configured_secs.unwrap_or(DEFAULT_MAX_AGE_SECS))
}

/// One instance's Guardian and harness snapshots, and when they were last
/// read from the database.
#[derive(Debug)]
pub(crate) struct SettingsFreshness {
    /// Where the rows live; shared with every request handler.
    database: Arc<Database>,
    /// The Guardian policy this instance enforces; shared with the tool runtime.
    guardian: Arc<GuardianConfigRegistry>,
    /// The chat harness tunables this instance runs under; shared with the pipeline.
    harness: Arc<HarnessConfigRegistry>,
    /// How old the snapshots may get before a request reloads them.
    max_age: Duration,
    /// When the snapshots were last read. Never held across an await.
    last_reload: Mutex<Instant>,
    /// Held by the one request reloading: the single flight.
    reloading: AsyncMutex<()>,
}

impl SettingsFreshness {
    /// The freshness of `resources`' registries, under the deployment's bound.
    ///
    /// The registries read the rows while the context was built, so the
    /// snapshots count as fresh from now.
    #[must_use]
    pub(crate) fn of(resources: &ServerContext) -> Self {
        Self::new(
            Arc::clone(&resources.agent.database),
            Arc::clone(&resources.fitness.guardian_config_registry),
            Arc::clone(&resources.fitness.harness_config_registry),
            settings_max_age(resources.common.config.timeouts.settings_poll_interval_secs),
        )
    }

    fn new(
        database: Arc<Database>,
        guardian: Arc<GuardianConfigRegistry>,
        harness: Arc<HarnessConfigRegistry>,
        max_age: Duration,
    ) -> Self {
        Self {
            database,
            guardian,
            harness,
            max_age,
            last_reload: Mutex::new(Instant::now()),
            reloading: AsyncMutex::new(()),
        }
    }

    fn is_stale(&self) -> bool {
        self.last_reload
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
            >= self.max_age
    }

    /// Reload both registries when the snapshots are older than the bound and
    /// no other request is already reloading them. `true` when this call
    /// reloaded.
    async fn ensure_fresh(&self) -> bool {
        if !self.is_stale() {
            return false;
        }
        let Ok(flight) = self.reloading.try_lock() else {
            return false;
        };
        // A reload that finished between the check above and the lock has
        // already made the snapshots fresh.
        if !self.is_stale() {
            return false;
        }
        tokio::join!(
            self.guardian.reload_from_database(&self.database),
            self.harness.reload_from_database(&self.database),
        );
        *self
            .last_reload
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
        // Released only once the new read time is recorded, so a request
        // taking the flight next sees the snapshots fresh.
        drop(flight);
        true
    }
}

/// Bring the policy snapshots within their bound before the request runs.
pub(crate) async fn settings_freshness_middleware(
    State(freshness): State<Arc<SettingsFreshness>>,
    request: Request,
    next: Next,
) -> Response {
    if freshness.ensure_fresh().await {
        debug!(
            max_age_secs = freshness.max_age.as_secs(),
            "Guardian and harness settings reloaded"
        );
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use futures_util::future;
    use pierre_test_support::db::create_test_db;
    use pierre_tool_runtime::guardian::{GuardianConfigDocument, GUARDIAN_CONFIG_SETTING_KEY};

    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    async fn freshness(max_age: Duration) -> Arc<SettingsFreshness> {
        let database = Arc::new(create_test_db().await.expect("test database"));
        let guardian = Arc::new(GuardianConfigRegistry::from_database(&database).await);
        let harness = Arc::new(HarnessConfigRegistry::from_database(&database).await);
        Arc::new(SettingsFreshness::new(database, guardian, harness, max_age))
    }

    /// Age the snapshots past the bound, as if `age` had passed since the last read.
    fn age(freshness: &SettingsFreshness, age: Duration) {
        let past = Instant::now()
            .checked_sub(age)
            .expect("the monotonic clock reaches back this far");
        *freshness.last_reload.lock().expect("lock not poisoned") = past;
    }

    /// Write a Guardian row whose destructive cap differs from the default.
    async fn save_destructive_cap(freshness: &SettingsFreshness, cap: u16) {
        let document = GuardianConfigDocument {
            max_destructive_per_turn: Some(cap),
            max_writes_per_turn: None,
        };
        freshness
            .database
            .set_system_setting(
                GUARDIAN_CONFIG_SETTING_KEY,
                &serde_json::to_string(&document).expect("document serializes"),
            )
            .await
            .expect("row written");
    }

    fn destructive_cap(freshness: &SettingsFreshness) -> u16 {
        freshness
            .guardian
            .current_guardian()
            .policy()
            .max_destructive_per_turn
    }

    #[tokio::test]
    async fn a_stale_snapshot_is_reloaded_once() {
        let freshness = freshness(HOUR).await;
        save_destructive_cap(&freshness, 1).await;
        age(&freshness, HOUR * 2);

        assert!(
            freshness.ensure_fresh().await,
            "a snapshot past its bound is reloaded"
        );
        assert_eq!(
            destructive_cap(&freshness),
            1,
            "the reload installed the saved row"
        );
        assert!(
            !freshness.ensure_fresh().await,
            "the reload made the snapshot fresh again"
        );
    }

    #[tokio::test]
    async fn a_fresh_snapshot_is_not_reloaded() {
        let freshness = freshness(HOUR).await;
        let before = destructive_cap(&freshness);
        save_destructive_cap(&freshness, before + 1).await;

        assert!(
            !freshness.ensure_fresh().await,
            "a snapshot within its bound costs no read"
        );
        assert_eq!(
            destructive_cap(&freshness),
            before,
            "the row saved elsewhere waits for the bound"
        );
    }

    #[tokio::test]
    async fn concurrent_requests_on_a_stale_snapshot_reload_once() {
        let freshness = freshness(HOUR).await;
        save_destructive_cap(&freshness, 1).await;
        age(&freshness, HOUR * 2);

        let requests = (0..16).map(|_| {
            let freshness = Arc::clone(&freshness);
            tokio::spawn(async move { freshness.ensure_fresh().await })
        });
        let reloads: Vec<bool> = future::join_all(requests)
            .await
            .into_iter()
            .map(|joined| joined.expect("a request task does not panic"))
            .collect();

        assert_eq!(
            reloads.iter().filter(|reloaded| **reloaded).count(),
            1,
            "one request reloads; the others proceed on the snapshot in force"
        );
        assert_eq!(
            destructive_cap(&freshness),
            1,
            "the one reload installed the row"
        );
    }
}
