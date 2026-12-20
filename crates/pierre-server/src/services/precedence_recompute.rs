// ABOUTME: Recomputes every athlete's training-history rollup once after the rule their workouts merge or score by changed
// ABOUTME: A worker-ledger pass compares the stored precedence generation with this build's and recomputes when it is older

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The derived-data recompute a precedence change owes (Athlete Data
//! Consolidation S3).
//!
//! Which copy of a workout stands for its session follows the one precedence
//! rule (`pierre_providers::deduplication::merge_duplicates`), and the
//! session's figures follow that copy: a Garmin watch's ride is Garmin's
//! distance and heart rate, not Strava's re-derivation. The daily
//! training-history rollup is scored when computed and persisted, so a day
//! computed before the rule changed keeps the old copy's load until it is
//! recomputed; a capture only re-warms its default window.
//!
//! How a session is scored is dravr-cageux's rule, and which number stands
//! for its training stress is a precedence of the same kind: a day computed
//! before it changed keeps the old score.
//!
//! So both rules carry one generation, [`PRECEDENCE_GENERATION`], bumped by
//! every change to which copies make one workout, how they rank, what the
//! session takes from them or which TSS stands for it — the change itself and
//! its rollback alike. A pass on [`spawn_periodic`] (once across instances,
//! through the worker ledger) reads the generation the stored rollups were
//! computed under from `system_settings`; when it is older than this build's
//! (or none is stored) it recomputes every stored day of every athlete
//! holding one (`recompute_stored_history`) and then records this build's
//! generation, so later passes read one setting and stop. An athlete whose
//! recompute fails leaves the generation unrecorded, and the next pass tries
//! every athlete again: a recompute is idempotent. An athlete with nothing to
//! recompute from (every connection gone and nothing uploaded or imported, or
//! every connection to reconnect with no workout cached) is skipped and never
//! holds the generation back.
//!
//! A recompute reaches back `MAX_BACKFILL_DAYS`, a year: an older stored day
//! keeps its score. Like every compute, it clears a day the stored workouts no
//! longer stand behind, every day of it for an athlete whose live connection
//! has no workout cached.
//!
//! A newer generation stored stands: a rollout runs the old revision beside
//! the new one, and the old one must not recompute every history back.
//! Rolling the rule back is a forward change that bumps the generation again,
//! never a `git revert` of the change or a deploy of an older build: either
//! leaves the days computed under the newer rule standing.
//!
//! The gear ledger needs no pass: each read moves an attributed workout's
//! distance to its merged session's (`gear_ledger`).

use std::sync::Arc;
use std::time::Duration;

use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_database::backends::factory::Database;
use pierre_services::periodic::spawn_periodic;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::training_history_compute::try_recompute_stored_history;
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;
use crate::tools::runtime_adapter::into_runtime;

/// The name every log line and the worker ledger row carry.
pub const WORKER_NAME: &str = "precedence recompute";

/// Pass cadence: a pass with nothing owed reads one setting.
pub const TICK_INTERVAL: Duration = Duration::from_mins(30);

/// The `system_settings` key holding the generation the stored rollups were
/// computed under.
pub const GENERATION_SETTING_KEY: &str = "derived.precedence_generation";

/// The generation of the precedence rules this build merges workouts and
/// scores their training stress by.
///
/// 1: Athlete Data Consolidation S3 — the recording service's own copy of a
/// workout stands over Strava's unless the athlete edited it on Strava
/// (carnet#1274); before it, the copy carrying a route stood.
///
/// 2: the session takes the title and sport the athlete gave Strava's copy
/// when they renamed or retyped it there, the recorder's figures staying
/// (carnet#1315): a retyped session is scored as the sport it was.
///
/// 3: the 15-minute start window no longer joins what one provider's rows or
/// one device's clock say are two workouts (carnet#1381), a source, its export
/// and a timed capture counting as one provider, and a copy it ties adds no
/// volume (carnet#1384): two short rides summed into one session, stops between
/// them included, score as two, and one ride summed with its copy scores as one.
///
/// 4: a Strava ride cached with the watts Strava estimated without a power
/// meter reads without them (carnet#2105), so its session no longer takes
/// the estimate as measured power: a day scored on it is scored again.
///
/// 5: which TSS stands for a session (carnet#2117), as its analysis reads it.
/// A ride's normalized power against the FTP the athlete saved stands over the
/// TSS its provider recorded. A ride, and a run on the road, a track or a
/// treadmill, is scored over the time spent moving, whatever rule scores it
/// but the athlete's own rating; any other session over its total time. A
/// run's power is never read against the bike's FTP. A session recorded in
/// pieces is the sum of its pieces. A day holding any of these is scored
/// again.
///
/// 6: a session takes the normalized power and moving time its kept detail
/// read gives (carnet#2153). A session-read Strava ride is listed with its
/// average power alone; its detail read brings the power samples, whose
/// normalized power, over the time the analysis counts, the stored detail now
/// keeps. A day holding a ride whose detail carries them is scored again.
pub const PRECEDENCE_GENERATION: u32 = 6;

/// What one pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrecedenceRecomputeReport {
    /// Athletes whose stored history was recomputed.
    pub recomputed: usize,
    /// Athletes holding nothing a read can reach any more.
    pub nothing_stored: usize,
    /// Athletes holding stored days but nothing to recompute them from:
    /// every connection gone and nothing of their own brought in, or every
    /// connection to reconnect with no workout cached. Their days stand until
    /// a connection's capture recomputes them; they never hold the
    /// generation back.
    pub no_source: usize,
    /// Athletes whose recompute failed; the next pass tries again.
    pub failed: usize,
    /// Whether this build's generation was recorded.
    pub recorded: bool,
}

/// Start the recompute on the worker ledger.
///
/// Skipped for an in-memory database, like the other workers, so a
/// throwaway server never writes behind a test's back.
pub fn start_precedence_recompute(resources: &Arc<ServerContext>) {
    if resources.common.config.database.url.is_memory() {
        return;
    }
    let ledger = Arc::clone(&resources.common.repos.worker_runs);
    let resources = Arc::clone(resources);
    spawn_periodic(WORKER_NAME, TICK_INTERVAL, ledger, move || {
        let database = Arc::clone(&resources.agent.database);
        let runtime = into_runtime(&resources);
        async move {
            let report = run_precedence_recompute_pass(&database, &runtime).await?;
            if report != PrecedenceRecomputeReport::default() {
                info!(
                    worker = WORKER_NAME,
                    recomputed = report.recomputed,
                    nothing_stored = report.nothing_stored,
                    no_source = report.no_source,
                    failed = report.failed,
                    recorded = report.recorded,
                    generation = PRECEDENCE_GENERATION,
                    "precedence recompute pass finished"
                );
            }
            Ok(())
        }
    });
}

/// Whether a recompute refused for the athlete's own state rather than
/// failed: no source is left to compute from, or every connection needs
/// reconnecting with no workout cached. Nothing the rule could re-rank is
/// there, the next pass would refuse the same way, and the athlete's
/// reconnect brings a capture that recomputes their window.
fn owes_no_recompute(error: &AppError) -> bool {
    matches!(
        error.code,
        ErrorCode::NoProviderConnected | ErrorCode::ProviderAuthRequired
    )
}

/// Recompute every athlete's stored training history when the stored
/// generation is below [`PRECEDENCE_GENERATION`] (or none is stored), then
/// record it.
///
/// A generation above this build's was recorded by a newer revision: a
/// rollout runs both at once, and an older pod recomputing every history back
/// under its own rule would flap the two until it drains. It stands down, and
/// a rollback keeps the newer rollups until the next generation bump.
///
/// # Errors
/// Returns a database error when the setting or the athletes holding a
/// rollup cannot be read, or the generation cannot be recorded; one
/// athlete's failed recompute is counted and the pass goes on.
pub async fn run_precedence_recompute_pass(
    database: &Database,
    runtime: &Arc<dyn ToolRuntime>,
) -> AppResult<PrecedenceRecomputeReport> {
    let stored = database
        .get_system_setting(GENERATION_SETTING_KEY)
        .await?
        .and_then(|setting| setting.value.parse::<u32>().ok());
    if stored.is_some_and(|generation| generation >= PRECEDENCE_GENERATION) {
        return Ok(PrecedenceRecomputeReport::default());
    }
    let mut report = PrecedenceRecomputeReport::default();
    let holders = runtime
        .repos()
        .training_history
        .training_history_holders()
        .await?;
    for (tenant_id, user_id) in holders {
        match try_recompute_stored_history(runtime, tenant_id, user_id).await {
            Ok(Some(_)) => report.recomputed += 1,
            Ok(None) => report.nothing_stored += 1,
            Err(e) if owes_no_recompute(&e) => report.no_source += 1,
            Err(e) => {
                report.failed += 1;
                warn!(
                    worker = WORKER_NAME,
                    user_id = %user_id,
                    tenant_id = %tenant_id,
                    reason = %e.sanitized_message(),
                    "training history not recomputed under the current precedence"
                );
            }
        }
    }
    if report.failed == 0 {
        database
            .set_system_setting(GENERATION_SETTING_KEY, &PRECEDENCE_GENERATION.to_string())
            .await?;
        report.recorded = true;
    }
    Ok(report)
}
