// ABOUTME: What a provider connect owes after it answers — backfill or first read, the coach's first post, the history walk
// ABOUTME: Queued as one delivery per connect, so it runs inside a request where the API has CPU only during requests

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The follow-up of a provider connect (carnet#831, carnet#1482, carnet#1352).
//!
//! A connect answers the athlete at once, but owes work that takes seconds to
//! minutes: the health backfill of a provider the sync manages, or the first
//! read of one read on demand; the coach's first post either leads to
//! ([`crate::FirstSyncHook`]); and the report of the connection, which starts
//! the provider's history walk once the reads before it let go of the
//! connection.
//!
//! The API has CPU only while a request is in flight, so this work cannot
//! run on a task spawned past the response: it would stall, and die with a
//! reaped instance, and nothing re-runs a lost first post. Each connect
//! therefore queues one [`ConnectFollowUp`] through [`ConnectFollowUps`]. The
//! composition root installs a Cloud Tasks queue where turns run on Cloud
//! Tasks, delivered back to [`CONNECT_FOLLOW_UP_PATH`] whose request runs
//! [`ConnectFollowUpRunner::run`]; elsewhere the process runs it on a task
//! of its own, on the server's in-flight tracker so shutdown drains it
//! ([`InProcessConnectFollowUps`]). Either way the steps run in order, each
//! awaited. A redelivery is harmless: the first post is claimed once per
//! athlete, and the walk is idempotent with one already owed, running or
//! done.
//!
//! A session sign-in's activity pre-fetch is not part of the follow-up: it is
//! the single read every other reader of the fresh session waits on
//! (carnet#736), the landing screen's list read included, which arrives
//! within a second of the answer. The sign-in's own request registers it and
//! answers without waiting on it; the pre-fetch's completion then queues the
//! follow-up, carrying whether it landed activities ([`ConnectedBy::SignIn`],
//! [`queue_sign_in_follow_up`]). Wherever the follow-up is delivered, the
//! pre-fetch is over: the backfill never reads the session beside it, and the
//! Strava mirror's landing is decided by the pre-fetch's own read, never a
//! second one.

use std::fmt;
use std::sync::Arc;

use std::panic::AssertUnwindSafe;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use futures_util::FutureExt;
use pierre_core::errors::AppResult;
use pierre_database::RepositoryRegistry;
use pierre_providers::backend_resolver;
#[cfg(feature = "health-sync")]
use pierre_providers::connect_prefetch::PrefetchWait;
#[cfg(feature = "health-sync")]
use pierre_services::provider_refresh::token_tenant;
#[cfg(feature = "health-sync")]
use pierre_services::sync_failure_notice::SyncFailureNotices;
use serde::{Deserialize, Serialize};
use tokio_util::task::TaskTracker;
use tracing::{error, info};
use uuid::Uuid;

use crate::first_sync::FirstSyncSlot;
#[cfg(feature = "health-sync")]
use crate::health_backfill::run_health_backfill;

/// The path a queued connect follow-up is delivered to.
pub const CONNECT_FOLLOW_UP_PATH: &str = "/internal/connect/follow-up";

/// How the athlete connected, which decides what the follow-up reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "via", rename_all = "snake_case")]
pub enum ConnectedBy {
    /// An OAuth grant landed: backfilled when the sync manages the provider,
    /// read on demand otherwise, nothing for a provider that pushes.
    OAuth,
    /// A pasted API key was linked (Intervals.icu): backfilled.
    ApiKey,
    /// A session sign-in stored a session, and the activity pre-fetch it
    /// started on it has finished: backfilled, or landed from what the
    /// pre-fetch read.
    SignIn {
        /// Whether the pre-fetch read at least one activity: the Strava
        /// mirror's data landing, which the health sync does not backfill.
        prefetch_landed: bool,
    },
}

/// One connect's follow-up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectFollowUp {
    /// The athlete.
    pub user_id: Uuid,
    /// The backend the connection is stored under (`strava`,
    /// `sciotte_garmin`, `intervals_icu`).
    pub backend: String,
    /// How it connected.
    pub by: ConnectedBy,
    /// When the connect happened, epoch milliseconds.
    pub connected_at_ms: i64,
}

impl ConnectFollowUp {
    /// The follow-up of `user_id` connecting `backend` now.
    #[must_use]
    pub fn now(user_id: Uuid, backend: &str, by: ConnectedBy) -> Self {
        Self {
            user_id,
            backend: backend.to_owned(),
            by,
            connected_at_ms: Timestamp::now().epoch_millis(),
        }
    }

    /// The task id of this follow-up: the athlete, the backend and the
    /// connect.
    ///
    /// A retried enqueue of one connect is one task; a reconnect is
    /// a task of its own, since Cloud Tasks refuses a name it executed within
    /// the last hour. Cloud Tasks ids take letters, digits, `-` and `_`.
    #[must_use]
    pub fn task_id(&self) -> String {
        format!(
            "first-sync-{}-{}-{}",
            self.user_id, self.backend, self.connected_at_ms
        )
    }
}

/// Queues connect follow-ups.
#[async_trait]
pub trait ConnectFollowUps: Send + Sync + fmt::Debug {
    /// Queue `follow_up` to run now.
    ///
    /// # Errors
    ///
    /// Returns an error when the follow-up could not be queued. The caller
    /// logs it and answers the connect as it would have.
    async fn queue(&self, follow_up: ConnectFollowUp) -> AppResult<()>;
}

/// Queue `follow_up` on `follow_ups`, logging a refusal: a lost follow-up
/// costs the backfill and the first post, never the connect.
pub(crate) async fn queue_connect_follow_up(
    follow_ups: &dyn ConnectFollowUps,
    follow_up: ConnectFollowUp,
) {
    let task = follow_up.task_id();
    if let Err(e) = follow_ups.queue(follow_up).await {
        error!(task = %task, error = %e, "Connect follow-up not queued; no backfill or first post follows");
    }
}

/// Queue a session sign-in's follow-up once `prefetch` — the activity
/// pre-fetch or `TrainingPeaks` role probe the sign-in started — has finished
/// with the session, carrying whether it read any activity
/// ([`ConnectedBy::SignIn`]).
///
/// The pre-fetch's own completion queues the follow-up: the wait and the
/// enqueue run on a task of their own that the sign-in does not await. The
/// sign-in answers at once, never waiting on a session read — the
/// `TrainingPeaks` profile read included — so the landing screen's list
/// read, which arrives within a second, finds the pre-fetch still in flight,
/// waits on it, and is answered from what it read rather than reading the
/// fresh session beside the backfill (carnet#736). That read's request holds
/// CPU while it waits, and the wait, like the pre-fetch it waits on, is a
/// short one that ends with the enqueue (carnet#1352). A panic in it is
/// logged, never lost with a dropped handle.
///
/// Only with the health sync: without it a session is never backfilled and
/// no connection is reported, so the follow-up would do nothing.
#[cfg(feature = "health-sync")]
pub(crate) fn queue_sign_in_follow_up(
    follow_ups: &Arc<dyn ConnectFollowUps>,
    user_id: Uuid,
    backend: &str,
    prefetch: Option<PrefetchWait>,
) {
    let follow_ups = Arc::clone(follow_ups);
    let connected = backend.to_owned();
    tokio::spawn(async move {
        let settled = AssertUnwindSafe(async {
            let window = match prefetch {
                Some(prefetch) => prefetch.finished().await,
                None => None,
            };
            let prefetch_landed = window.is_some_and(|window| !window.is_empty());
            queue_connect_follow_up(
                follow_ups.as_ref(),
                ConnectFollowUp::now(user_id, &connected, ConnectedBy::SignIn { prefetch_landed }),
            )
            .await;
        })
        .catch_unwind()
        .await;
        if settled.is_err() {
            error!(user_id = %user_id, provider = %connected, "Sign-in pre-fetch wait panicked; no follow-up was queued");
        }
    });
}

/// Runs a connect follow-up, inside whatever request or task calls it.
#[derive(Clone)]
pub struct ConnectFollowUpRunner {
    /// The registry the stand-down checks and the token tenants are read
    /// from.
    #[cfg(feature = "health-sync")]
    repos: Arc<RepositoryRegistry>,
    /// Told when the athlete's data lands and when the connection is in.
    first_sync: FirstSyncSlot,
    /// The orchestrator a backfill syncs on; `None` syncs nothing.
    #[cfg(feature = "health-sync")]
    sync_orchestrator: Option<Arc<dravr_enforme::SyncOrchestrator>>,
    /// The sync-failure notice a failed backfill tells, and a landed one
    /// re-arms.
    #[cfg(feature = "health-sync")]
    notices: SyncFailureNotices,
}

impl fmt::Debug for ConnectFollowUpRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectFollowUpRunner")
            .field("first_sync_installed", &self.first_sync.get().is_some())
            .finish_non_exhaustive()
    }
}

impl ConnectFollowUpRunner {
    /// A runner over `repos`, reporting to `first_sync`, with no health sync.
    ///
    /// Without the health sync nothing reads the registry: an OAuth connect's
    /// first read goes through the hook alone.
    #[must_use]
    pub fn new(repos: Arc<RepositoryRegistry>, first_sync: FirstSyncSlot) -> Self {
        #[cfg(not(feature = "health-sync"))]
        drop(repos);
        Self {
            #[cfg(feature = "health-sync")]
            notices: SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None),
            #[cfg(feature = "health-sync")]
            repos,
            first_sync,
            #[cfg(feature = "health-sync")]
            sync_orchestrator: None,
        }
    }

    /// The same runner backfilling through `sync_orchestrator` and telling
    /// failures through `notices`.
    #[cfg(feature = "health-sync")]
    #[must_use]
    pub fn with_health_sync(
        mut self,
        sync_orchestrator: Option<Arc<dravr_enforme::SyncOrchestrator>>,
        notices: SyncFailureNotices,
    ) -> Self {
        self.sync_orchestrator = sync_orchestrator;
        self.notices = notices;
        self
    }

    /// The registry, for the backfill.
    #[cfg(feature = "health-sync")]
    pub(crate) const fn repos(&self) -> &Arc<RepositoryRegistry> {
        &self.repos
    }

    /// The first-sync slot, for the backfill's landing report.
    #[cfg(feature = "health-sync")]
    pub(crate) const fn first_sync(&self) -> &FirstSyncSlot {
        &self.first_sync
    }

    /// The orchestrator, for the backfill.
    #[cfg(feature = "health-sync")]
    pub(crate) const fn sync_orchestrator(&self) -> Option<&Arc<dravr_enforme::SyncOrchestrator>> {
        self.sync_orchestrator.as_ref()
    }

    /// The sync-failure notices, for the backfill.
    #[cfg(feature = "health-sync")]
    pub(crate) const fn notices(&self) -> &SyncFailureNotices {
        &self.notices
    }

    /// Whether the health sync backfills `provider` after a connect.
    #[cfg(feature = "health-sync")]
    pub(crate) fn health_sync_backfills(&self, provider: &str) -> bool {
        self.sync_orchestrator
            .as_ref()
            .is_some_and(|orchestrator| orchestrator.provider_names().contains(&provider))
    }

    /// Run everything `follow_up` owes, in order, each step awaited.
    pub async fn run(&self, follow_up: &ConnectFollowUp) {
        let ConnectFollowUp {
            user_id, backend, ..
        } = follow_up;
        match follow_up.by {
            ConnectedBy::OAuth => self.after_oauth(*user_id, backend).await,
            #[cfg(feature = "health-sync")]
            ConnectedBy::ApiKey => {
                run_health_backfill(self, *user_id, backend).await;
            }
            #[cfg(feature = "health-sync")]
            ConnectedBy::SignIn { prefetch_landed } => {
                self.after_sign_in(*user_id, backend, prefetch_landed).await;
            }
            // Without the health sync an API key or a session is never
            // backfilled, and no connection is reported.
            #[cfg(not(feature = "health-sync"))]
            ConnectedBy::ApiKey | ConnectedBy::SignIn { .. } => {}
        }
    }

    /// An OAuth grant of `provider`: the backfill or the first read, then
    /// the connection's report.
    ///
    /// A grant whose provider pushes its data (Garmin's Developer Program
    /// API) has nothing to pull: its data arrives as Garmin pushes it, and a
    /// backfill would read the athlete's usr/pwd session instead
    /// (carnet#1155).
    async fn after_oauth(&self, user_id: Uuid, provider: &str) {
        let pushed = backend_resolver::pushed_backend_for(provider) == Some(provider);
        if pushed {
            info!(
                user_id = %user_id,
                provider, "Pushed provider connected: no connect backfill, its data arrives by push"
            );
        }
        #[cfg(feature = "health-sync")]
        if !pushed {
            run_health_backfill(self, user_id, provider).await;
        }
        #[cfg(feature = "health-sync")]
        let read_on_demand = !self.health_sync_backfills(provider);
        // Without the health sync no provider is backfilled after a connect,
        // so every one is read on demand.
        #[cfg(not(feature = "health-sync"))]
        let read_on_demand = true;
        if read_on_demand && !pushed {
            if let Some(hook) = self.first_sync.get() {
                hook.connected_on_demand(user_id, provider).await;
            }
        }
        #[cfg(feature = "health-sync")]
        self.report_connection(user_id, provider).await;
    }

    /// A session sign-in of `backend`, whose pre-fetch has finished: the
    /// backfill, or the landing of what the pre-fetch read, then the
    /// connection's report.
    #[cfg(feature = "health-sync")]
    async fn after_sign_in(&self, user_id: Uuid, backend: &str, prefetch_landed: bool) {
        let provider = backend_resolver::user_facing_name(backend);
        if self.health_sync_backfills(provider) {
            run_health_backfill(self, user_id, provider).await;
        } else if prefetch_landed {
            self.report_prefetch_landing(user_id, provider).await;
        }
        self.report_connection(user_id, backend).await;
    }

    /// Report the athlete's `provider` data landing from a sign-in the health
    /// sync does not backfill — the Strava mirror, whose pre-fetch is the
    /// only read a connect makes, and whose window the sign-in found
    /// non-empty.
    #[cfg(feature = "health-sync")]
    async fn report_prefetch_landing(&self, user_id: Uuid, provider: &str) {
        let Some(hook) = self.first_sync.get() else {
            return;
        };
        // The session the pre-fetch read through is the mirror's, which a
        // signed-in athlete holds without any OAuth token: the first backend
        // serving the provider that holds a token names the tenant.
        let auth_repos = self.repos.auth_repos();
        for serving in backend_resolver::serving_backends(provider) {
            if let Some(tenant) = token_tenant(&auth_repos, user_id, &serving).await {
                hook.data_landed(user_id, tenant, provider).await;
                return;
            }
        }
    }

    /// Report the connection of `backend` to the [`crate::FirstSyncHook`],
    /// which starts the provider's history walk: after the reads above, which
    /// the walk must not read the session beside (carnet#736). The tenant is
    /// the one the connection's token row lives in.
    #[cfg(feature = "health-sync")]
    async fn report_connection(&self, user_id: Uuid, backend: &str) {
        let Some(hook) = self.first_sync.get() else {
            return;
        };
        let Some(tenant) = token_tenant(&self.repos.auth_repos(), user_id, backend).await else {
            return;
        };
        hook.connected(user_id, tenant, backend).await;
    }
}

/// The follow-ups run in this process, each on a task of its own: wherever
/// turns run in-process (locally), the process is its own queue.
///
/// Each task is spawned on `tracker`, the server's in-flight tracker, so the
/// shutdown drain awaits a follow-up like a turn; a panic in one is logged,
/// never lost with a dropped handle.
#[derive(Debug)]
pub struct InProcessConnectFollowUps {
    /// What each follow-up runs on.
    runner: ConnectFollowUpRunner,
    /// Where each follow-up is spawned.
    tracker: TaskTracker,
}

impl InProcessConnectFollowUps {
    /// Follow-ups run in this process by `runner`, on `tracker`.
    #[must_use]
    pub const fn new(runner: ConnectFollowUpRunner, tracker: TaskTracker) -> Self {
        Self { runner, tracker }
    }
}

#[async_trait]
impl ConnectFollowUps for InProcessConnectFollowUps {
    async fn queue(&self, follow_up: ConnectFollowUp) -> AppResult<()> {
        let runner = self.runner.clone();
        self.tracker.spawn(async move {
            let task = follow_up.task_id();
            if AssertUnwindSafe(runner.run(&follow_up))
                .catch_unwind()
                .await
                .is_err()
            {
                error!(task = %task, "Connect follow-up panicked; its remaining steps did not run");
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follow_up(connected_at_ms: i64) -> ConnectFollowUp {
        ConnectFollowUp {
            user_id: Uuid::from_u128(1),
            backend: "sciotte_garmin".to_owned(),
            by: ConnectedBy::SignIn {
                prefetch_landed: true,
            },
            connected_at_ms,
        }
    }

    /// One connect is one task, a reconnect another: Cloud Tasks refuses a
    /// name it ran within the hour, which would drop a reconnect's backfill.
    #[test]
    fn each_connect_names_its_own_task() {
        let first = follow_up(1_764_000_000_000);
        assert_eq!(
            first.task_id(),
            follow_up(1_764_000_000_000).task_id(),
            "bug: one connect names two different tasks"
        );
        assert_ne!(
            first.task_id(),
            follow_up(1_764_000_900_000).task_id(),
            "bug: a reconnect reuses the first connect's task name"
        );
        assert!(
            first.task_id().starts_with(&format!(
                "first-sync-{}-sciotte_garmin-",
                Uuid::from_u128(1)
            )),
            "bug: the task id does not name its user and backend"
        );
        assert!(
            first
                .task_id()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "Cloud Tasks ids take letters, digits, - and _"
        );
    }

    /// What the route receives is what was queued, for every way in.
    #[test]
    fn a_follow_up_round_trips_through_its_body() {
        for by in [
            ConnectedBy::OAuth,
            ConnectedBy::ApiKey,
            ConnectedBy::SignIn {
                prefetch_landed: false,
            },
        ] {
            let queued = ConnectFollowUp { by, ..follow_up(5) };
            let body = serde_json::to_value(&queued).unwrap();
            let received: ConnectFollowUp = serde_json::from_value(body).unwrap();
            assert_eq!(
                received, queued,
                "bug: the follow-up body does not round-trip"
            );
        }
    }
}
