// ABOUTME: Queues a provider connect's follow-up: a Cloud Tasks task on the turns queue, or a task in this process
// ABOUTME: The composition root picks one for the auth routes, the way it picks the sign-in follow-up queue
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The production half of [`pierre_routes_auth::connect_follow_up`]
//! (carnet#1352).
//!
//! The API has CPU only while a request is in flight, so what a connect owes
//! after it answers — the backfill or first read, the coach's first post,
//! the history walk — is a Cloud Tasks HTTP task on the queue turns use,
//! delivered to [`CONNECT_FOLLOW_UP_PATH`] with the same OIDC identity, and
//! run inside that request. Wherever turns run in-process (locally), the
//! process runs it on a task of its own, on the in-flight tracker the
//! shutdown drain awaits ([`InProcessConnectFollowUps`]).

use std::sync::Arc;

use async_trait::async_trait;
use pierre_core::errors::{AppError, AppResult};
use pierre_routes_auth::connect_follow_up::{
    ConnectFollowUp, ConnectFollowUpRunner, ConnectFollowUps, InProcessConnectFollowUps,
    CONNECT_FOLLOW_UP_PATH,
};
use tokio_util::task::TaskTracker;
use tracing::{info, warn};

use crate::services::cloud_tasks::TaskCreated;
use crate::services::turn_runner::{CloudTasksRunner, TurnRunner};

/// The connect follow-ups the auth routes queue on this server.
///
/// Cloud Tasks tasks where turns run on Cloud Tasks and the delivery route
/// is mounted (the messaging router mounts it), `runner` on a task of
/// `tracker` elsewhere.
#[must_use]
pub fn connect_follow_ups(
    turn_runner: &TurnRunner,
    runner: ConnectFollowUpRunner,
    tracker: TaskTracker,
) -> Arc<dyn ConnectFollowUps> {
    match turn_runner.cloud_tasks() {
        Some(cloud_tasks) if cfg!(feature = "client-messaging") => {
            Arc::new(CloudTasksConnectFollowUps::over(Arc::clone(cloud_tasks)))
        }
        _ => Arc::new(InProcessConnectFollowUps::new(runner, tracker)),
    }
}

/// Production [`ConnectFollowUps`]: one Cloud Tasks HTTP task per connect, on
/// the queue turns use, delivered to [`CONNECT_FOLLOW_UP_PATH`] with the same
/// OIDC identity.
#[derive(Debug)]
pub struct CloudTasksConnectFollowUps {
    /// The turn runner, whose [`CloudTasksRunner::enqueue_internal`] queues
    /// each follow-up.
    runner: Arc<CloudTasksRunner>,
}

impl CloudTasksConnectFollowUps {
    /// Follow-ups on the turn runner's queue, target and identity.
    #[must_use]
    pub const fn over(runner: Arc<CloudTasksRunner>) -> Self {
        Self { runner }
    }
}

#[async_trait]
impl ConnectFollowUps for CloudTasksConnectFollowUps {
    async fn queue(&self, follow_up: ConnectFollowUp) -> AppResult<()> {
        let body = serde_json::to_value(&follow_up).map_err(|e| {
            AppError::internal(format!("a connect follow-up did not serialize: {e}"))
        })?;
        let task = follow_up.task_id();
        match self
            .runner
            .enqueue_internal(&task, CONNECT_FOLLOW_UP_PATH, body, None)
            .await
        {
            Ok(TaskCreated::Created) => {
                info!(task = %task, "connect follow-up queued");
                Ok(())
            }
            Ok(TaskCreated::AlreadyQueued) => Ok(()),
            Err(e) => {
                warn!(task = %task, error = %e, "Cloud Tasks refused a connect follow-up");
                Err(e)
            }
        }
    }
}
