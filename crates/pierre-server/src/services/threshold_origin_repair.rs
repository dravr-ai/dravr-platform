// ABOUTME: The one-time pass giving every profile row saved before carnet#2155 its mirrored thresholds' origins
// ABOUTME: A worker-ledger tick over profile holders, armed one tick ahead; a recorded setting then stands it down

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The threshold origin repair (carnet#2155, Phil 2026-12-20: repair once).
//!
//! A coach's or an app's per-sport anchor mirrored onto the profile row
//! before carnet#2155 left the row's threshold reading as the athlete's own.
//! A pass on [`spawn_periodic`] (once across instances, through the worker
//! ledger) repairs every profile holder's row
//! ([`repair_threshold_origins`]) and then records [`DONE_SETTING_KEY`], so
//! later passes read one setting and stop. An athlete whose repair fails
//! leaves it unrecorded, and the next pass tries every athlete again: a
//! repair is idempotent, since a repaired threshold carries its entry.
//!
//! The first pass only arms the repair; the next, a tick later, runs it. A
//! rollout serves the new revision beside the old one for its first minutes,
//! and a revision from before carnet#2155 mirrors a coach's anchor with no
//! entry and reads an entry as a provider's that its import may refresh: a
//! repair run then could miss a save the old revision took, or be undone by
//! its import.

use std::sync::Arc;
use std::time::Duration;

use pierre_core::errors::AppResult;
use pierre_database::backends::factory::Database;
use pierre_services::periodic::spawn_periodic;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::threshold_origin_repair::repair_threshold_origins;
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;
use crate::tools::runtime_adapter::into_runtime;

/// The name every log line and the worker ledger row carry.
const WORKER_NAME: &str = "threshold origin repair";

/// Pass cadence: a pass with nothing owed reads one setting.
const TICK_INTERVAL: Duration = Duration::from_hours(1);

/// The `system_settings` key recording the repair: [`ARMED`] once a pass of
/// this build has run, [`DONE`] once every profile row was repaired.
pub const DONE_SETTING_KEY: &str = "derived.threshold_origin_repair";

/// [`DONE_SETTING_KEY`]'s value once the repair waits for the next pass.
pub const ARMED: &str = "armed";

/// [`DONE_SETTING_KEY`]'s value once every profile row was repaired.
pub const DONE: &str = "done";

/// What one pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThresholdOriginRepairReport {
    /// Profile rows written with the origins they lacked.
    pub repaired: usize,
    /// Profile rows that owed nothing.
    pub unchanged: usize,
    /// Athletes whose repair failed; the next pass tries again.
    pub failed: usize,
    /// Whether this pass armed the repair for the next one, repairing
    /// nothing.
    pub armed: bool,
    /// Whether the repair was recorded as done.
    pub recorded: bool,
}

/// Start the repair on the worker ledger.
///
/// Skipped for an in-memory database, like the other workers, so a
/// throwaway server never writes behind a test's back.
pub fn start_threshold_origin_repair(resources: &Arc<ServerContext>) {
    if resources.common.config.database.url.is_memory() {
        return;
    }
    let ledger = Arc::clone(&resources.common.repos.worker_runs);
    let resources = Arc::clone(resources);
    spawn_periodic(WORKER_NAME, TICK_INTERVAL, ledger, move || {
        let database = Arc::clone(&resources.agent.database);
        let runtime = into_runtime(&resources);
        async move {
            let report = run_threshold_origin_repair_pass(&database, &runtime).await?;
            if report != ThresholdOriginRepairReport::default() {
                info!(
                    worker = WORKER_NAME,
                    repaired = report.repaired,
                    unchanged = report.unchanged,
                    failed = report.failed,
                    armed = report.armed,
                    recorded = report.recorded,
                    "threshold origin repair pass finished"
                );
            }
            Ok(())
        }
    });
}

/// Arm the repair when nothing is recorded; repair every profile holder's
/// row when it is armed, then record it done when no athlete's repair
/// failed; do nothing once it is done.
///
/// # Errors
/// Returns a database error when the setting or the profile holders cannot
/// be read, or the repair cannot be recorded; one athlete's failed repair is
/// counted and the pass goes on.
pub async fn run_threshold_origin_repair_pass(
    database: &Database,
    runtime: &Arc<dyn ToolRuntime>,
) -> AppResult<ThresholdOriginRepairReport> {
    match database.get_system_setting(DONE_SETTING_KEY).await? {
        None => {
            database.set_system_setting(DONE_SETTING_KEY, ARMED).await?;
            return Ok(ThresholdOriginRepairReport {
                armed: true,
                ..ThresholdOriginRepairReport::default()
            });
        }
        Some(setting) if setting.value == ARMED => {}
        Some(_) => return Ok(ThresholdOriginRepairReport::default()),
    }
    let mut report = ThresholdOriginRepairReport::default();
    let holders = runtime
        .repos()
        .user_physiological_profile
        .profile_holders()
        .await?;
    for (tenant_id, user_id) in holders {
        match repair_threshold_origins(runtime, tenant_id, user_id).await {
            Ok(true) => report.repaired += 1,
            Ok(false) => report.unchanged += 1,
            Err(e) => {
                report.failed += 1;
                warn!(
                    worker = WORKER_NAME,
                    user_id = %user_id,
                    tenant_id = %tenant_id,
                    reason = %e.sanitized_message(),
                    "profile row not given its mirrored thresholds' origins"
                );
            }
        }
    }
    if report.failed == 0 {
        database.set_system_setting(DONE_SETTING_KEY, DONE).await?;
        report.recorded = true;
    }
    Ok(report)
}
