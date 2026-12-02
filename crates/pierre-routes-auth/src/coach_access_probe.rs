// ABOUTME: The Intervals.icu roster probe a key link owes: read the key's roster, file the coach-access request it evidences
// ABOUTME: Queued as one delivery per link, so it runs inside a request where the API has CPU only during requests

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach-access probe of an Intervals.icu key link (carnet#1920).
//!
//! A key link answers as soon as the key is stored, but owes one more read:
//! the key's roster, which files its owner's coach-access request when the
//! account coaches active athletes, and emails every admin about a request it
//! opens ([`probe_intervals_icu_roster`], [`email_admins`]).
//!
//! The API has CPU only while a request is in flight (ADR-037), so the probe
//! cannot run on a task spawned past the link's response: it would stall,
//! and die with a reaped instance. Each link therefore queues one
//! [`CoachAccessProbe`] through [`CoachAccessProbes`]. The composition root
//! installs a Cloud Tasks queue where turns run on Cloud Tasks, delivered back
//! to [`COACH_ACCESS_PROBE_PATH`] whose request runs
//! [`CoachAccessProbeRunner::run`]; elsewhere the process runs it on a task of
//! its own, on the server's in-flight tracker so shutdown drains it
//! ([`InProcessCoachAccessProbes`]). A redelivery is harmless: a request is
//! filed only for an account that never had one, so a second probe files
//! nothing and emails no one.

use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::FutureExt;
use pierre_config::environment::ServerConfig;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use pierre_email::ResendEmailService;
use pierre_runtime_context::DataContext;
use pierre_services::coach_access::email_admins;
use pierre_services::coach_access_evidence::{probe_intervals_icu_roster, FiledRequest};
use serde::{Deserialize, Serialize};
use tokio_util::task::TaskTracker;
use tracing::{error, info, warn};
use uuid::Uuid;

/// The path a queued coach-access probe is delivered to.
pub const COACH_ACCESS_PROBE_PATH: &str = "/internal/intervals-icu/coach-access-probe";

/// The longest piece of the linked athlete id a task id carries; Intervals.icu
/// ids (`i123456`) are far shorter, and Cloud Tasks caps an id at 500.
const TASK_ATHLETE_ID_MAX: usize = 64;

/// One key link's probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoachAccessProbe {
    /// The athlete who linked the key.
    user: Uuid,
    /// The tenant the key is stored in.
    tenant: Uuid,
    /// The Intervals.icu athlete id the key was linked to.
    account: String,
}

impl CoachAccessProbe {
    /// The probe of `user_id` linking the key of `athlete_id` in `tenant`.
    #[must_use]
    pub fn new(user_id: Uuid, tenant: TenantId, athlete_id: &str) -> Self {
        Self {
            user: user_id,
            tenant: tenant.as_uuid(),
            account: athlete_id.to_owned(),
        }
    }

    /// The task id of this probe: the athlete, the tenant and the account
    /// linked.
    ///
    /// A double submit of one link is one task: both read the same roster,
    /// and a request is filed once. Cloud Tasks ids take letters, digits, `-`
    /// and `_`, so any other character of the athlete id is dropped.
    #[must_use]
    pub fn task_id(&self) -> String {
        let account: String = self
            .account
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(TASK_ATHLETE_ID_MAX)
            .collect();
        format!("coach-access-probe-{}-{}-{account}", self.user, self.tenant)
    }
}

/// Queues coach-access probes.
#[async_trait]
pub trait CoachAccessProbes: Send + Sync + fmt::Debug {
    /// Queue `probe` to run now.
    ///
    /// Never fails the link: a queue that refuses the probe runs it in this
    /// process instead, and says so.
    async fn queue(&self, probe: CoachAccessProbe);
}

/// Runs a coach-access probe, inside whatever request or task calls it.
#[derive(Clone)]
pub struct CoachAccessProbeRunner {
    /// The registry, provider registry and provider purge the roster read
    /// goes through.
    data: DataContext,
    /// The mailer the admins are told through; `None` tells no one.
    email: Option<Arc<ResendEmailService>>,
    /// The server config, for the frontend URL the admin email links to.
    config: Arc<ServerConfig>,
}

impl fmt::Debug for CoachAccessProbeRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoachAccessProbeRunner")
            .field("email_configured", &self.email.is_some())
            .finish_non_exhaustive()
    }
}

impl CoachAccessProbeRunner {
    /// A runner reading through `data`, emailing admins through `email`.
    #[must_use]
    pub const fn new(
        data: DataContext,
        email: Option<Arc<ResendEmailService>>,
        config: Arc<ServerConfig>,
    ) -> Self {
        Self {
            data,
            email,
            config,
        }
    }

    /// Read the probe's roster and file the request it is evidence for,
    /// emailing every admin about a request it opens, each step awaited.
    ///
    /// A failed read is logged: the next live roster read probes again and
    /// files the same request.
    pub async fn run(&self, probe: &CoachAccessProbe) {
        match self.file(probe).await {
            Ok(Some(filed)) => {
                email_admins(
                    self.data.repos(),
                    self.email.as_deref(),
                    self.config.frontend_url.as_deref(),
                    &filed.request,
                    filed.origin(),
                )
                .await;
                info!(user_id = %probe.user, request_id = %filed.request.id, "Intervals.icu roster probe filed a coach access request");
            }
            Ok(None) => {}
            Err(e) => warn!(
                user_id = %probe.user,
                error = %e,
                "Intervals.icu roster probe failed; the next live roster read files any coach access request"
            ),
        }
    }

    /// The request the probe's roster read filed, if any.
    async fn file(&self, probe: &CoachAccessProbe) -> AppResult<Option<FiledRequest>> {
        probe_intervals_icu_roster(
            self.data.repos(),
            self.data.provider_purge()?.as_ref(),
            self.data.provider_registry(),
            probe.user,
            TenantId::from_uuid(probe.tenant),
        )
        .await
    }
}

/// The probes run in this process, each on a task of its own: wherever turns
/// run in-process (locally), the process is its own queue, and a queue that
/// refused a probe runs it here.
///
/// Each task is spawned on `tracker`, the server's in-flight tracker, so the
/// shutdown drain awaits a probe like a turn; a panic in one is logged, never
/// lost with a dropped handle.
#[derive(Debug, Clone)]
pub struct InProcessCoachAccessProbes {
    /// What each probe runs on.
    runner: CoachAccessProbeRunner,
    /// Where each probe is spawned.
    tracker: TaskTracker,
}

impl InProcessCoachAccessProbes {
    /// Probes run in this process by `runner`, on `tracker`.
    #[must_use]
    pub const fn new(runner: CoachAccessProbeRunner, tracker: TaskTracker) -> Self {
        Self { runner, tracker }
    }
}

#[async_trait]
impl CoachAccessProbes for InProcessCoachAccessProbes {
    async fn queue(&self, probe: CoachAccessProbe) {
        let runner = self.runner.clone();
        self.tracker.spawn(async move {
            if AssertUnwindSafe(runner.run(&probe))
                .catch_unwind()
                .await
                .is_err()
            {
                error!(task = %probe.task_id(), "Intervals.icu roster probe panicked");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(athlete_id: &str) -> CoachAccessProbe {
        CoachAccessProbe {
            user: Uuid::from_u128(1),
            tenant: Uuid::from_u128(2),
            account: athlete_id.to_owned(),
        }
    }

    /// A double submit of one link is one task; another account, user or
    /// tenant is a task of its own.
    #[test]
    fn one_link_names_one_task() {
        let first = probe("i123456");
        assert_eq!(
            first.task_id(),
            probe("i123456").task_id(),
            "bug: a double submit of one link names two tasks"
        );
        assert_eq!(
            first.task_id(),
            format!(
                "coach-access-probe-{}-{}-i123456",
                Uuid::from_u128(1),
                Uuid::from_u128(2)
            ),
            "bug: the task id does not name its user, tenant and account"
        );
        assert_ne!(
            first.task_id(),
            probe("i654321").task_id(),
            "bug: linking another account reuses the first link's task"
        );
        let other_tenant = CoachAccessProbe {
            tenant: Uuid::from_u128(3),
            ..probe("i123456")
        };
        assert_ne!(
            first.task_id(),
            other_tenant.task_id(),
            "bug: a link in another tenant reuses this tenant's task"
        );
    }

    /// Whatever the athlete typed, the id holds only what Cloud Tasks takes,
    /// and stays bounded.
    #[test]
    fn a_task_id_holds_only_what_cloud_tasks_accepts() {
        let id = probe(&format!("i12/3 4?é{}", "x".repeat(600))).task_id();
        assert!(
            id.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "bug: a task id holds a character Cloud Tasks refuses: {id}"
        );
        assert!(
            id.len() <= 500,
            "bug: a task id is longer than Cloud Tasks accepts ({} chars)",
            id.len()
        );
        assert!(
            id.ends_with(&format!("-i1234{}", "x".repeat(TASK_ATHLETE_ID_MAX - 5))),
            "bug: the account's accepted characters are not kept, up to the cap: {id}"
        );
    }

    /// What the route receives is what was queued.
    #[test]
    fn a_probe_round_trips_through_its_body() {
        let queued = CoachAccessProbe::new(
            Uuid::from_u128(7),
            TenantId::from_uuid(Uuid::from_u128(8)),
            "i42",
        );
        let body = serde_json::to_value(&queued).unwrap();
        let received: CoachAccessProbe = serde_json::from_value(body).unwrap();
        assert_eq!(received, queued, "bug: the probe body does not round-trip");
    }
}
