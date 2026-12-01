// ABOUTME: Queues the website's docs sign-in link as a Cloud Tasks delivery, so its lookup, mint and mail run in a request
// ABOUTME: The enqueue costs the same for every address, so the send route's timing still says nothing about accounts
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The production queue behind the website's sign-in link send route
//! (carnet#1352).
//!
//! The send route answers before the address is looked up, so its timing
//! does not tell a visitor whether the address has an account. The lookup,
//! mint and mail that follow used to run on a task after the answer, which
//! the API, with CPU only while a request is in flight, stalls or loses with
//! the instance. Where turns run on Cloud Tasks, the route instead awaits one
//! enqueue — the same call, under a fresh random name, for every address — and
//! the work runs inside the request delivered to [`SIGN_IN_LINK_PATH`]. The
//! address rides in the task body, never in its name.

use std::sync::Arc;

use async_trait::async_trait;
use pierre_core::errors::{AppError, AppResult};
use pierre_routes_admin::handlers::website::{WebsiteSignInLink, WebsiteSignInLinks};
use tracing::{info, warn};
use uuid::Uuid;

use crate::services::cloud_tasks::TaskCreated;
use crate::services::turn_runner::CloudTasksRunner;

/// The path a queued link request is delivered to.
pub const SIGN_IN_LINK_PATH: &str = "/internal/website/sign-in-link";

/// Production [`WebsiteSignInLinks`]: one Cloud Tasks HTTP task per request,
/// on the turn runner's queue and identity.
#[derive(Debug)]
pub struct CloudTasksSignInLinks {
    /// The turn runner, whose [`CloudTasksRunner::enqueue_internal`] queues
    /// the request.
    runner: Arc<CloudTasksRunner>,
}

impl CloudTasksSignInLinks {
    /// Link requests on the turn runner's queue, target and identity.
    #[must_use]
    pub const fn over(runner: Arc<CloudTasksRunner>) -> Self {
        Self { runner }
    }
}

#[async_trait]
impl WebsiteSignInLinks for CloudTasksSignInLinks {
    async fn queue(&self, link: WebsiteSignInLink) -> AppResult<()> {
        let body = serde_json::to_value(&link).map_err(|e| {
            AppError::internal(format!("a website sign-in link did not serialize: {e}"))
        })?;
        // A random name: every request is its own task, and the name says
        // nothing of the address.
        let task_id = format!("website-sign-in-{}", Uuid::new_v4());
        match self
            .runner
            .enqueue_internal(&task_id, SIGN_IN_LINK_PATH, body, None)
            .await
        {
            Ok(TaskCreated::Created | TaskCreated::AlreadyQueued) => {
                info!(task = %task_id, "website sign-in link queued");
                Ok(())
            }
            Err(e) => {
                warn!(task = %task_id, error = %e, "Cloud Tasks refused a website sign-in link");
                Err(e)
            }
        }
    }
}
