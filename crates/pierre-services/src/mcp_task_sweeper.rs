// ABOUTME: Background sweepers over the mcp_tasks table: expired rows deleted, stale working rows failed
// ABOUTME: The TTL a client is told to honour is made real, and a task whose instance died tells the client to retry
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! MCP task table hygiene.
//!
//! The tasks extension mints one `mcp_tasks` row per long-running tool call and
//! stamps it with `expires_at_ms`. Reads already filter on that column, so an
//! expired task correctly answers as absent — but nothing deleted the row, so
//! the table grew without bound and the `ttlMs` advertised in every task frame
//! was a promise no code kept. This periodic sweep is what makes the TTL real.
//!
//! Deliberately mirrors [`start_short_link_sweeper`](crate::short_link_sweeper)
//! rather than inventing a second cadence shape: both reclaim rows whose expiry
//! the read path already honours. Both run on [`spawn_periodic`], which owns
//! the tick loop, when the next tick is due, and what a failing pass does.
//!
//! ## Work that died with its instance
//!
//! A tool call that outlives the inline budget becomes a task whose work runs
//! detached, after the response, on the instance that minted it. With the API
//! on CPU only while a request is in flight (carnet#1352), that work stalls
//! between requests and dies with a reaped instance, leaving its row
//! `working` until the TTL hides it: thirty minutes of a client polling a
//! result that will never come. The stale pass fails every `working` row older
//! than [`STALE_AFTER`], so the client's next poll reads a retryable error.
//!
//! The arguments, the caller's credential and its support session are not on
//! the row — carrying them would take a migration, and re-running the call on
//! another instance would have to re-establish the caller — so the task is
//! failed rather than resumed. Work still alive past the bound that finishes
//! later finds the row settled and is refused by the store's compare-and-set.

use std::sync::Arc;
use std::time::Duration;

use crate::periodic::spawn_periodic;
use dravr_tronc::dates::Timestamp;
use pierre_core::constants::errors::ERROR_INTERNAL_ERROR;
use pierre_core::errors::AppResult;
use pierre_database::repositories::{McpTaskRepository, StaleTaskFailure, WorkerRunRepository};
use serde_json::json;
use tracing::{debug, warn};

/// Sweep cadence. Task TTL is 30 minutes, so an hourly reclaim keeps the table
/// bounded well inside an order of magnitude of the lifetime it enforces
/// without polling a table that is empty most of the time.
const SWEEP_INTERVAL: Duration = Duration::from_hours(1);

/// How long a task may stay `working` before the stale pass fails it.
///
/// Twice the slowest call the tasks extension converts (a full-season
/// session read, ~4.5 minutes, bounded at 330 s by the session-read client),
/// so live work is never cut, and well inside the 30-minute TTL, so the client
/// hears of a dead task while it still polls.
pub const STALE_AFTER: Duration = Duration::from_mins(10);

/// Cadence of the stale pass: a dead task is failed within a minute of
/// [`STALE_AFTER`].
const STALE_SWEEP_INTERVAL: Duration = Duration::from_mins(1);

/// The status message a stale task is failed with.
const STALE_STATUS_MESSAGE: &str =
    "The server running this task stopped before it finished; please retry";

/// Start the background MCP task sweeper.
///
/// Deletes expired `mcp_tasks` rows every [`SWEEP_INTERVAL`], and fails
/// stale `working` rows every [`STALE_SWEEP_INTERVAL`]. Fire-and-forget and
/// best-effort: a failed sweep is logged and retried on the next tick, never
/// propagated, because losing a pass is survivable and taking the server down
/// for it is not.
pub fn start_mcp_task_sweeper(
    tasks: Arc<dyn McpTaskRepository>,
    ledger: Arc<dyn WorkerRunRepository>,
) {
    let stale_tasks = Arc::clone(&tasks);
    spawn_periodic(
        "mcp stale task sweeper",
        STALE_SWEEP_INTERVAL,
        Arc::clone(&ledger),
        move || {
            let tasks = Arc::clone(&stale_tasks);
            async move {
                fail_stale_tasks(tasks.as_ref(), Timestamp::now())
                    .await
                    .map(drop)
            }
        },
    );
    spawn_periodic("mcp task sweeper", SWEEP_INTERVAL, ledger, move || {
        let tasks = Arc::clone(&tasks);
        async move {
            let removed = tasks.delete_expired_tasks(now_ms()).await?;
            if !removed.is_empty() {
                debug!(
                    removed = removed.len(),
                    "MCP task sweep reclaimed expired rows"
                );
            }
            Ok(())
        }
    });
}

/// Fail every task still `working` [`STALE_AFTER`] after it was created, as of
/// `now`, returning the ids failed.
///
/// # Errors
///
/// Returns the repository's error when the update fails.
pub async fn fail_stale_tasks(
    tasks: &dyn McpTaskRepository,
    now: Timestamp,
) -> AppResult<Vec<String>> {
    let stale_ms = i64::try_from(STALE_AFTER.as_millis()).unwrap_or(i64::MAX);
    let error = json!({ "code": ERROR_INTERNAL_ERROR, "message": STALE_STATUS_MESSAGE });
    let failure = StaleTaskFailure {
        status_message: STALE_STATUS_MESSAGE.to_owned(),
        last_updated_at: now.to_rfc3339(),
        error: error.to_string(),
    };
    let failed = tasks
        .fail_stale_working_tasks(now.epoch_millis().saturating_sub(stale_ms), &failure)
        .await?;
    if !failed.is_empty() {
        warn!(
            failed = failed.len(),
            "MCP tasks still working past the stale bound failed; their clients retry"
        );
    }
    Ok(failed)
}

/// Current unix time in milliseconds, the unit `mcp_tasks.expires_at_ms` uses.
fn now_ms() -> i64 {
    Timestamp::now().epoch_millis()
}
