// ABOUTME: Records what a job's read covered of the athlete's history: a window read on its own, or a history walk's step
// ABOUTME: Neither raises an older capture's record by reading a part of it; a window that finds one asks the walk it owes

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coverage writers (carnet#2118).
//!
//! A key's record says how deep its stored rows reach and which capture
//! stored them, one answer for the whole key. Both writers leave what
//! [`BackfillCoverage::over`] says, so a read of a part of the history never
//! passes an older capture's rows off as the current one's.
//!
//! The historical gate serves no window from an older capture's record, so a
//! window read over one would be read again by every ask. It asks the walk
//! the history is owed instead: while that walk is owed the gate serves the
//! window from the store, and once it ends the record covers every window.
//!
//! Best-effort: a record that could not be read or written is logged.

use pierre_core::constants::provider_capture::current_capture_version;
use pierre_database::repositories::{BackfillCoverage, CoverageRead, ReadFrom};
use tracing::warn;

use super::history_walk::start_history_walk;
use super::ActivityBackfillJob;
use crate::runtime::WalkTrigger;

/// Record the window `job` read on its own, down to `floor`; over an older
/// capture's record, ask the walk its history is owed.
pub(super) async fn record_window(job: &ActivityBackfillJob, floor: i64) {
    let read = CoverageRead {
        from: ReadFrom::Window,
        reached: floor,
        ended: false,
    };
    if record(job, read).await == Recorded::HeldStands {
        start_history_walk(
            &job.resources,
            job.user_id,
            job.tenant_id,
            &job.provider_name,
            WalkTrigger::DepthMissing,
        )
        .await;
    }
}

/// Record how deep the walk `job` is has reached under the key it reads, so
/// the historical gate serves the walked windows from the store; `ended`
/// once the walk reached the end of the history.
pub(super) async fn record_walk(job: &ActivityBackfillJob, reached: i64, ended: bool) {
    let from = if job.query_params.before.is_none() {
        ReadFrom::Head
    } else {
        ReadFrom::Cursor
    };
    let read = CoverageRead {
        from,
        reached,
        ended,
    };
    record(job, read).await;
}

/// What recording a read came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recorded {
    /// The record says what the read covered, or could not be written
    /// (logged).
    Done,
    /// An older capture's record stands over it.
    HeldStands,
}

/// Leave what `read` adds to the record of the key `job` reads
/// ([`BackfillCoverage::over`]).
async fn record(job: &ActivityBackfillJob, read: CoverageRead) -> Recorded {
    let (user_id, key) = (job.user_id, job.provider_name.as_str());
    let cache = &job.resources.repos().activity_cache;
    let held = match cache
        .get_backfill_coverage(user_id, &job.tenant_id, key)
        .await
    {
        Ok(held) => held,
        Err(e) => {
            warn!(user_id = %user_id, key, error = %e, "Activity backfill: the coverage record could not be read; what the read covered is not recorded");
            return Recorded::Done;
        }
    };
    let Some(coverage) = BackfillCoverage::over(held, read, current_capture_version(key)) else {
        return Recorded::HeldStands;
    };
    if let Err(e) = cache
        .upsert_backfill_coverage(user_id, &job.tenant_id, key, coverage)
        .await
    {
        warn!(user_id = %user_id, key, error = %e, "Activity backfill: coverage could not be recorded");
    }
    Recorded::Done
}
