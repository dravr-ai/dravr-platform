// ABOUTME: The daily training load a history walk leaves behind it: every stored day older than a step rewarms, scored again
// ABOUTME: Once, as the walk ends and before its row does, so a walk its instance dies under still leaves no day unscored

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Rescoring the days a walk rewrote (carnet#2118, carnet#2105).
//!
//! Each step warms the default window of the athlete's daily rollup, ninety
//! days. A walk rewrites every year, and the days older than that window keep
//! the load they were scored at when they were stored: a metered ride that
//! gained its normalized power still counts at its average power, which reads
//! lower. So the walk's end scores every stored day again, with the recompute
//! a change of precedence runs for every athlete
//! ([`recompute_stored_history`](crate::training_history_compute::recompute_stored_history)),
//! for this athlete alone.
//!
//! It runs under the last step's lease, before the row ends. It reads no
//! provider, and at most a year of stored days with their warm-up: on
//! 2026-12-15 the same recompute took 35 athletes 17 seconds, the slowest 2.3
//! seconds, over 34 to 367 activities each. The lease is ten minutes, renewed
//! while the step runs. Run after the row ended, an instance dying in between
//! would leave the days as they were with nothing owed to score them.

use pierre_core::errors::ErrorCode;
use tracing::{info, warn};

use super::log_write;
use crate::activity_backfill::{ActivityBackfillJob, MAX_BACKFILL_ATTEMPTS};
use crate::training_history_compute::recompute_history_after_walk;

/// Score the athlete's older stored days again at the end of the walk `job`
/// is, and say whether the walk must wait instead of ending: `None` ends it
/// (the days are scored, none is stored, nothing is left to score them from,
/// or it failed on the walk's last attempt); `Some(true)` leaves the row to
/// the sweep, which runs the last step again a lease from now.
pub(super) async fn rescore_or_wait(job: &ActivityBackfillJob, attempts: i64) -> Option<bool> {
    (!rescore(job).await && attempts < MAX_BACKFILL_ATTEMPTS).then(|| {
        log_write(
            "the older stored days could not be scored again; the sweep re-runs the last step",
            Ok(true),
            job,
        )
    })
}

/// Score the athlete's older stored days again; whether nothing of it is
/// left to do. An athlete with no source left to score from is done: their
/// next connection brings a walk of its own.
pub(super) async fn rescore(job: &ActivityBackfillJob) -> bool {
    let (user_id, provider) = (job.user_id, job.provider_name.as_str());
    match recompute_history_after_walk(&job.resources, job.tenant_id, user_id).await {
        Ok(Some(computed)) => {
            info!(
                user_id = %user_id,
                provider,
                from = %computed.from,
                rows_upserted = computed.rows_upserted,
                "History walk: the older stored days are scored again"
            );
            true
        }
        Ok(None) => true,
        Err(e)
            if matches!(
                e.code,
                ErrorCode::NoProviderConnected | ErrorCode::ProviderAuthRequired
            ) =>
        {
            true
        }
        Err(e) => {
            warn!(user_id = %user_id, provider, error = %e, "History walk: the older stored days could not be scored again");
            false
        }
    }
}
