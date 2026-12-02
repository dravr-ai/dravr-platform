// ABOUTME: Queues an Intervals.icu key link's roster probe: a Cloud Tasks task on the turns queue, or a task in this process
// ABOUTME: The composition root picks one for the auth routes; a refused enqueue runs the probe in this process instead
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The production half of [`pierre_routes_auth::coach_access_probe`]
//! (carnet#1920).
//!
//! The API has CPU only while a request is in flight (ADR-037), so the roster
//! probe a key link owes is a Cloud Tasks HTTP task on the queue turns use,
//! delivered to [`COACH_ACCESS_PROBE_PATH`] with the same OIDC identity, and
//! run inside that request. Wherever turns run in-process (locally), the
//! process runs it on a task of its own, on the in-flight tracker the
//! shutdown drain awaits ([`InProcessCoachAccessProbes`]).

use std::sync::Arc;

use async_trait::async_trait;
use pierre_routes_auth::coach_access_probe::{
    CoachAccessProbe, CoachAccessProbeRunner, CoachAccessProbes, InProcessCoachAccessProbes,
    COACH_ACCESS_PROBE_PATH,
};
use tokio_util::task::TaskTracker;
use tracing::{info, warn};

use crate::services::cloud_tasks::TaskCreated;
use crate::services::turn_runner::{CloudTasksRunner, TurnRunner};

/// The coach-access probes the auth routes queue on this server.
///
/// Cloud Tasks tasks where turns run on Cloud Tasks and the delivery route
/// is mounted (the messaging router mounts it), `runner` on a task of
/// `tracker` elsewhere.
#[must_use]
pub(crate) fn coach_access_probes(
    turn_runner: &TurnRunner,
    runner: CoachAccessProbeRunner,
    tracker: TaskTracker,
) -> Arc<dyn CoachAccessProbes> {
    let in_process = InProcessCoachAccessProbes::new(runner, tracker);
    match turn_runner.cloud_tasks() {
        Some(cloud_tasks) if cfg!(feature = "client-messaging") => {
            Arc::new(CloudTasksCoachAccessProbes {
                runner: Arc::clone(cloud_tasks),
                in_process,
            })
        }
        _ => Arc::new(in_process),
    }
}

/// Production [`CoachAccessProbes`]: one Cloud Tasks HTTP task per key link,
/// on the queue turns use, delivered to [`COACH_ACCESS_PROBE_PATH`] with the
/// same OIDC identity.
#[derive(Debug)]
struct CloudTasksCoachAccessProbes {
    /// The turn runner, whose [`CloudTasksRunner::enqueue_internal`] queues
    /// each probe.
    runner: Arc<CloudTasksRunner>,
    /// Where a probe the queue refused runs instead: in this process, where
    /// it may stall once the link has answered, rather than never.
    in_process: InProcessCoachAccessProbes,
}

#[async_trait]
impl CoachAccessProbes for CloudTasksCoachAccessProbes {
    async fn queue(&self, probe: CoachAccessProbe) {
        let task = probe.task_id();
        let body = match serde_json::to_value(&probe) {
            Ok(body) => body,
            Err(e) => {
                warn!(task = %task, error = %e, "coach-access probe did not serialize; running it in this process");
                self.in_process.queue(probe).await;
                return;
            }
        };
        match self
            .runner
            .enqueue_internal(&task, COACH_ACCESS_PROBE_PATH, body, None)
            .await
        {
            Ok(TaskCreated::Created) => info!(task = %task, "coach-access probe queued"),
            Ok(TaskCreated::AlreadyQueued) => {
                info!(task = %task, "coach-access probe already queued for this link");
            }
            Err(e) => {
                warn!(task = %task, error = %e, "Cloud Tasks refused a coach-access probe; running it in this process");
                self.in_process.queue(probe).await;
            }
        }
    }
}
