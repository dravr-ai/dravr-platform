// ABOUTME: Where sold extra replies are reported from: a Cloud Tasks task per reply, a five-minute sweep, and the daily reconcile
// ABOUTME: Each task is named for its turn and attempt and posts to /internal/reply-overage/{turn}/send; the sweep is the backstop (carnet#1062)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Reporting extra replies.
//!
//! A reply sold as an extra reply is written with the time it is due to be
//! reported. Once the reply's write commits, a Cloud Tasks task scheduled
//! for that time posts to `/internal/reply-overage/{turn_id}/send`, and the
//! report runs inside that request ([`send_extra_reply`]); a report that
//! fails queues its own next attempt.
//!
//! Nothing depends on the task: [`start_extra_reply_sweeper`] runs
//! [`pierre_services::reply_overage::sweep`] every five minutes, which reports
//! every row that is due (a refused enqueue, a crash after the commit, a
//! lapsed lease), gives up the rows whose duplicate window closed, and moves
//! every opening or closing row one step. Where turns run in-process no task
//! is queued at all, and the sweep alone reports them. The daily
//! [`reconcile_extra_replies`] runs as a system job of the routine engine.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use pierre_core::billing::BillingProvider;
use pierre_core::errors::AppResult;
use pierre_database::RepositoryRegistry;
use pierre_runtime_context::AdminConfigLookup;
use pierre_services::periodic::spawn_periodic;
use pierre_services::reply_overage::{
    self, ExtrasSweep, OverageInputs, ReconcileReport, SendOutcome,
};
use serde_json::json;
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::admin::AdminConfigService;
use crate::mcp::resources::ServerContext;
use crate::services::cloud_tasks::TaskCreated;
use crate::services::turn_runner::{sequenced_task_id, CloudTasksRunner};

/// How often the sweep runs. A sold reply is held ten minutes
/// (`OVERAGE_HOLD`) before it is first due; one no task reports is found by
/// the next pass after that.
const SWEEP_INTERVAL: Duration = Duration::from_mins(5);

/// What reporting extra replies reads and acts through, taken from the
/// server context once, so a worker never holds the whole context.
#[derive(Clone)]
pub struct ExtrasRuntime {
    /// The server's registry, shared with every request and worker.
    repos: Arc<RepositoryRegistry>,
    /// The server's one billing provider, shared the same way.
    provider: Arc<dyn BillingProvider>,
    /// The server's admin configuration, where `billing_launch.open` is read.
    admin_config: Option<Arc<dyn AdminConfigLookup>>,
}

impl fmt::Debug for ExtrasRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtrasRuntime")
            .field("provider", &self.provider.name())
            .finish_non_exhaustive()
    }
}

impl ExtrasRuntime {
    /// The repositories, billing provider and admin configuration of
    /// `resources`.
    #[must_use]
    pub fn of(resources: &ServerContext) -> Self {
        Self {
            repos: Arc::clone(&resources.common.repos),
            provider: Arc::clone(&resources.billing.billing_provider),
            admin_config: resources.agent.admin_config.as_ref().map(
                |config| -> Arc<dyn AdminConfigLookup> { Arc::<AdminConfigService>::clone(config) },
            ),
        }
    }

    /// The inputs every extra replies pass takes.
    #[must_use]
    fn inputs(&self) -> OverageInputs<'_> {
        OverageInputs {
            repos: self.repos.as_ref(),
            provider: self.provider.as_ref(),
            admin_config: self.admin_config.as_deref(),
        }
    }
}

/// The delivery route's path for `turn_id`'s report.
fn extra_reply_path(turn_id: Uuid) -> String {
    format!("/internal/reply-overage/{turn_id}/send")
}

/// The task id of the report of `turn_id`'s extra reply after `attempts`
/// earlier attempts: each attempt its own name, since the queue keeps a
/// spent name for a while and would take a second create as done.
fn extra_reply_task_id(turn_id: Uuid, attempts: i64) -> String {
    sequenced_task_id(&format!("extra-reply-{turn_id}"), attempts)
}

/// Queue the report of `turn_id`'s extra reply for `due_at`, after
/// `attempts` earlier attempts. A refusal is logged and left for the sweep.
pub(crate) async fn queue_extra_reply(
    runner: &CloudTasksRunner,
    turn_id: Uuid,
    attempts: i64,
    due_at: Timestamp,
) {
    let created = runner
        .enqueue_internal(
            &extra_reply_task_id(turn_id, attempts),
            &extra_reply_path(turn_id),
            json!({}),
            Some(due_at),
        )
        .await;
    match created {
        Ok(TaskCreated::Created | TaskCreated::AlreadyQueued) => {
            info!(turn_id = %turn_id, attempts, due_at = %due_at, "extra reply report queued on Cloud Tasks");
        }
        Err(e) => {
            warn!(
                turn_id = %turn_id,
                attempts,
                error = %e,
                "Cloud Tasks refused the extra reply report; the sweep reports it once due"
            );
        }
    }
}

/// The pipeline's queue of sold extra replies, on the Cloud Tasks runner.
#[cfg(feature = "client-chat")]
pub(crate) struct ExtraReplyTasks {
    /// The server's one Cloud Tasks runner, shared with the turn runner and
    /// every chat pipeline context built from it.
    runner: Arc<CloudTasksRunner>,
}

#[cfg(feature = "client-chat")]
impl ExtraReplyTasks {
    /// Queue on `runner`.
    pub(crate) const fn new(runner: Arc<CloudTasksRunner>) -> Self {
        Self { runner }
    }
}

#[cfg(feature = "client-chat")]
#[async_trait::async_trait]
impl pierre_chat_pipeline::ExtraReplyQueue for ExtraReplyTasks {
    async fn queue(&self, turn_id: Uuid, due_at: Timestamp) {
        queue_extra_reply(&self.runner, turn_id, 0, due_at).await;
    }
}

/// Report `turn_id`'s extra reply, as a delivery asks: a failure that is
/// tried again queues its own next attempt on `runner`.
///
/// # Errors
///
/// Returns the ledger's error when the claim or a settle cannot be written;
/// the delivery answers 500 and Cloud Tasks retries it.
pub async fn send_extra_reply(
    runtime: &ExtrasRuntime,
    runner: &CloudTasksRunner,
    turn_id: Uuid,
) -> AppResult<SendOutcome> {
    let outcome = reply_overage::send(&runtime.inputs(), turn_id, Timestamp::now()).await?;
    if let SendOutcome::Retry { at, attempts } = outcome {
        queue_extra_reply(runner, turn_id, i64::from(attempts), at).await;
    }
    Ok(outcome)
}

/// One sweep of every payer's extra replies, now.
///
/// # Errors
///
/// Returns the repository error when the rows or the payers cannot be
/// listed.
pub async fn sweep_extra_replies(runtime: &ExtrasRuntime) -> AppResult<ExtrasSweep> {
    reply_overage::sweep(&runtime.inputs(), Timestamp::now()).await
}

/// The daily reconcile of every payer's extra replies, now.
///
/// # Errors
///
/// Returns the repository error when the payers or the reported counts
/// cannot be read.
pub async fn reconcile_extra_replies(runtime: &ExtrasRuntime) -> AppResult<ReconcileReport> {
    reply_overage::reconcile(&runtime.inputs(), Timestamp::now()).await
}

/// Start the extra replies sweep on the shared periodic-worker ledger.
pub fn start_extra_reply_sweeper(resources: &Arc<ServerContext>) {
    let ledger = Arc::clone(&resources.common.repos.worker_runs);
    let runtime = ExtrasRuntime::of(resources);
    spawn_periodic("extra replies", SWEEP_INTERVAL, ledger, move || {
        let runtime = runtime.clone();
        async move {
            let swept = sweep_extra_replies(&runtime).await?;
            if swept != ExtrasSweep::default() {
                info!(
                    given_up = swept.given_up,
                    sent = swept.sent,
                    retried = swept.retried,
                    converged = swept.converged,
                    failed = swept.failed,
                    "extra replies sweep"
                );
            }
            Ok(())
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_attempt_is_its_own_task_on_the_reply_route() {
        let turn = Uuid::nil();
        let first = extra_reply_task_id(turn, 0);
        assert!(
            first.ends_with(&format!("-extra-reply-{turn}-e0")),
            "bug: the task is not named for its turn and attempt: {first}"
        );
        assert_ne!(
            first,
            extra_reply_task_id(turn, 1),
            "bug: a retry reuses a name the queue may have spent, and is taken as done"
        );
        // A persisted value: a task queued before a deploy carries this path
        // and is delivered after it, so the route cannot move under it.
        assert_eq!(
            extra_reply_path(turn),
            format!("/internal/reply-overage/{turn}/send"),
            "bug: the task is not delivered to the extra reply route"
        );
    }
}
