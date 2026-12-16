// ABOUTME: The walk a history is owed once its provider's capture moved, asked by the resume sweep with nobody waiting on it
// ABOUTME: One history of a provider at a time, two starts a day across every instance, only through a live connection

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Asking the walks a capture bump owes (carnet#2118, carnet#2105).
//!
//! A capture bump owes every history an older capture read one walk more
//! ([`holds_older_capture`](pierre_services::training_history_read::holds_older_capture)),
//! and no ordinary use asks it. A connect does; so does a count over a
//! window, when no key of the provider's history covers it; a list, the
//! daily sync and the training history do not, since the stored rows reach
//! as deep as they need. An athlete who never counts and never reconnects
//! would keep the older capture's rows for good, so the resume sweep asks.
//!
//! The walks draw on the request budget every athlete of the app shares, so
//! they run one at a time for a provider: the ledger lists none while any
//! walk of the provider is owed, an athlete's first one included. A walk
//! that ended incomplete is asked the same way, and resumes from its cursor:
//! a grant's has no head refresh to ask it. No athlete's is asked within
//! [`INCOMPLETE_WALK_BACK_OFF`] of the last ask or failure of either key's,
//! so a walk that keeps stopping short costs one walk a day, never one a
//! sweep.
//!
//! They are also paced: the sweep starts one for a provider every
//! [`RECAPTURE_INTERVAL`], whichever instance runs it, a resumed walk counted
//! as a start. The turn is claimed in the worker ledger
//! ([`WorkerRunRepository`](pierre_database::repositories::WorkerRunRepository))
//! for the whole interval before anything is asked, so an instance that dies
//! having started a walk has still spent it, and one that started none gives
//! it back. Only the sweep takes a turn. A walk a connect or an athlete's
//! question asks goes through [`start_history_walk`] at once, and the next
//! steps of a walk under way are the claim's to run.
//!
//! Each ask logs how many histories its sweep found owed (`owed`, at most
//! [`RECAPTURES_TRIED`]), the one it started included, so the starts of a
//! bump count down to the last.
//!
//! LIMITATION(registre#2149): `ask_recaptures` does not list a grant whose rows have no coverage record.
//!
//! Nothing says which capture stored them. The daily refresh and the live reads write rows
//! and no record, so an athlete whose grant was dead when their session was
//! walked, and who connects it again later, holds such rows. The reopened
//! walk pages that grant below the session's oldest activity and records it
//! at the current capture, so its rows above that activity stay as the older
//! capture stored them: a metered ride keeps its average power without its
//! normalized power, and its training day is scored on the average. A watt
//! figure Strava estimated is still withheld when the row is read
//! (carnet#2105). Such a ride is corrected when Strava next returns it to a
//! list read, or at the grant's next capture change: the record the walk left
//! then owes its history a walk from the head.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use pierre_core::constants::provider_capture::MOVED_CAPTURES;
use pierre_database::repositories::{OwedRecapture, RecaptureQuery};
use pierre_providers::backend_resolver;
use pierre_services::training_history_read::history_store_keys;
use tracing::{debug, info, warn};

use super::resume::INCOMPLETE_WALK_BACK_OFF;
use super::start_history_walk;
use crate::runtime::{ToolRuntime, WalkTrigger};

/// The histories one sweep tries for a provider before it gives up until the
/// next: the first whose walk starts is the only one asked.
const RECAPTURES_TRIED: i64 = 10;

/// Least time between two walks the sweep starts for one provider, across
/// every instance: two a day.
///
/// Strava sizes it. Background work gets a quarter of the app's 1,000
/// requests a day, half of that kept for the detail walk, so 125 a UTC day
/// are left for everything else nobody waits on, less what live reads spend.
/// With 14 athletes read through the grant, at the most:
///
/// - the capture refreshes, one request an athlete a run: 42. Their two
///   lanes are scheduled nine times a day, and GitHub ran them three times a
///   day over the four weeks to 2026-12-16;
/// - the promise checks, one request an athlete with a promise due: 14;
/// - the hourly health syncs: none, since they read no Strava.
///
/// A walk costs about 17 requests: the profile and a list request a year, or
/// per 200 activities in a busier year. Every six hours that is 68 a day,
/// which leaves 1 of the 125 for live reads, and an athlete who connects then
/// waits for midnight UTC to have their first walk's 17. Every twelve hours it
/// is 34, which leaves 35, and 18 on a day someone connects. Fourteen
/// histories then take seven days, with nobody waiting on them: a read
/// withholds the older capture's estimated watts meanwhile.
const RECAPTURE_INTERVAL: StdDuration = StdDuration::from_hours(12);

/// Ask one walk for each provider whose capture moved, when a history an
/// older capture read is owed it at `now_ms` and the provider's turn is free
/// ([`RECAPTURE_INTERVAL`]). Best-effort: a ledger that cannot be read or
/// claimed starts nothing and is logged, and the next sweep asks.
pub(crate) async fn ask_recaptures(runtime: &Arc<dyn ToolRuntime>, now_ms: i64) {
    for (key, capture_version) in MOVED_CAPTURES {
        ask_recapture(runtime, key, capture_version, now_ms).await;
    }
}

/// Ask `key`'s provider its one walk, when a history is owed it at `now_ms`
/// and the turn is free ([`ask_recaptures`]).
async fn ask_recapture(
    runtime: &Arc<dyn ToolRuntime>,
    key: &str,
    capture_version: u32,
    now_ms: i64,
) {
    let histories = owed_recaptures(runtime, key, capture_version, now_ms).await;
    let owed = histories.len();
    if owed == 0 {
        return;
    }
    let Some(turn) = take_turn(runtime, key, now_ms).await else {
        debug!(
            key,
            owed, "History walk: the histories an older capture read wait for the provider's turn"
        );
        return;
    };
    let started = start_first(runtime, key, histories).await;
    let outcome = if started {
        "a history an older capture read is walked again"
    } else {
        "no history an older capture read could be walked; the next sweep asks"
    };
    info!(key, capture_version, owed, "History walk: {outcome}");
    settle_turn(runtime, key, &turn, started, now_ms).await;
}

/// The histories `key`'s current capture owes a walk at `now_ms`; none
/// (logged) when the ledger cannot be read.
async fn owed_recaptures(
    runtime: &Arc<dyn ToolRuntime>,
    key: &str,
    capture_version: u32,
    now_ms: i64,
) -> Vec<OwedRecapture> {
    let paired = history_store_keys(key)
        .into_iter()
        .find(|other| *other != key)
        .unwrap_or(key);
    runtime
        .repos()
        .activity_backfill_jobs
        .recaptures_owed(RecaptureQuery {
            key,
            paired,
            capture_version,
            stopped_by_ms: now_ms.saturating_sub(millis(INCOMPLETE_WALK_BACK_OFF)),
            limit: RECAPTURES_TRIED,
        })
        .await
        .unwrap_or_else(|e| {
            warn!(key, error = %e, "History walk: the histories an older capture read could not be listed; the next sweep asks");
            Vec::new()
        })
}

/// Start the walk of the first of `owed` that can start; whether one did.
async fn start_first(runtime: &Arc<dyn ToolRuntime>, key: &str, owed: Vec<OwedRecapture>) -> bool {
    for history in owed {
        let (user_id, tenant_id) = (history.user_id, history.tenant_id);
        let trigger = WalkTrigger::CaptureMoved;
        if start_history_walk(runtime, user_id, tenant_id, key, trigger).await {
            return true;
        }
    }
    false
}

/// The worker-ledger row a provider's turn is claimed under: one for both
/// keys of its history, since they spend one app's budget.
fn turn_name(key: &str) -> String {
    format!(
        "history recapture {}",
        backend_resolver::user_facing_name(key)
    )
}

/// Claim the turn of `key`'s provider at `now_ms`, for the whole
/// [`RECAPTURE_INTERVAL`]; `None` while one was taken within it, on any
/// instance, or (logged) when the ledger cannot be written.
async fn take_turn(runtime: &Arc<dyn ToolRuntime>, key: &str, now_ms: i64) -> Option<String> {
    let interval_ms = millis(RECAPTURE_INTERVAL);
    runtime
        .repos()
        .worker_runs
        .claim_worker_run(&turn_name(key), interval_ms, now_ms, interval_ms)
        .await
        .unwrap_or_else(|e| {
            warn!(key, error = %e, "History walk: the provider's turn could not be claimed; the next sweep asks");
            None
        })
}

/// Record the claimed `turn` as spent at `now_ms` when a walk `started`, or
/// give it back for the next sweep. A write that fails is logged: the claim
/// then holds the turn for its interval.
async fn settle_turn(
    runtime: &Arc<dyn ToolRuntime>,
    key: &str,
    turn: &str,
    started: bool,
    now_ms: i64,
) {
    let ledger = &runtime.repos().worker_runs;
    let name = turn_name(key);
    let settled = if started {
        ledger.finish_worker_run(&name, now_ms, Some(turn)).await
    } else {
        ledger.defer_worker_run(&name, now_ms, Some(turn)).await
    };
    if let Err(e) = settled {
        warn!(key, started, error = %e, "History walk: the provider's turn could not be settled; it is held for its interval");
    }
}

/// A duration in milliseconds, as the ledgers count time.
fn millis(duration: StdDuration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}
