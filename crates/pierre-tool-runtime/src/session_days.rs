// ABOUTME: An athlete's recorded training days, read once for the checks that score them, with no coach in the read
// ABOUTME: A read that was cut or that a gate held back says so, so a missing session never reads as a break or a miss

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Training days
//!
//! The activity read both break checks rest on: the coach's roster check
//! ([`crate::missed_session_check`]) and the athlete's own unusual-break
//! routine ([`crate::own_break_check`]). It takes the athlete, their tenant,
//! their zone and a window, and nothing of who asks: whether the read may
//! happen at all is each caller's own gate.
//!
//! The scoring is dravr-cageux's
//! [`training_gap`]: this module reads the days and hands them over, and
//! never re-derives the rule.

use std::sync::Arc;

use dravr_cageux::training_gap::{training_gap, TrainingGap};
use dravr_tronc::dates::civil_clock;
use dravr_tronc::dates::{CivilDate, Timestamp, Zone};
use pierre_config::coach_home::CoachHomeConfig;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_providers::ai_scope;
use pierre_providers::deduplication::{self, DedupConfig};
use pierre_services::break_baseline;
use pierre_services::missed_sessions::DoneActivity;
use uuid::Uuid;

use crate::runtime::ToolRuntime;

/// The most activities the break baseline reads: eight weeks of several a
/// day.
pub(crate) const BASELINE_ACTIVITY_LIMIT: i64 = 800;

/// The athlete's recorded activities over a window, and whether the read
/// holds all of them.
pub(crate) struct ActivityRead {
    /// One per workout, every source's recordings of it merged, on the
    /// athlete's own calendar days.
    pub(crate) activities: Vec<DoneActivity>,
    /// No gate held any back and the read did not stop at its limit.
    pub(crate) complete: bool,
}

/// The athlete's recorded activities over `[first, last]`, a day either side.
///
/// On their own calendar days; `None` when the gates in force hold any of
/// them back, or the read stopped at `limit` (newest first, so the window's
/// oldest days may be cut), since a session left out and read as absent
/// would be a miss, or a break, that did not happen.
async fn recorded_activities(
    resources: &Arc<dyn ToolRuntime>,
    who: (Uuid, TenantId),
    zone: &Zone,
    window: (CivilDate, CivilDate),
    limit: i64,
) -> AppResult<Option<Vec<DoneActivity>>> {
    let read = read_activities(resources, who, zone, window, limit).await?;
    Ok(read.complete.then_some(read.activities))
}

/// The athlete's recorded activities over `[first, last]`, a day either side,
/// whatever the gates in force let through, and whether that is all of them.
///
/// A caller that may read a left-out session as absent takes the read only
/// when it is complete ([`recorded_activities`]); one an absent activity can
/// only leave unmatched takes it as it is.
pub(crate) async fn read_activities(
    resources: &Arc<dyn ToolRuntime>,
    (athlete, tenant): (Uuid, TenantId),
    zone: &Zone,
    (first, last): (CivilDate, CivilDate),
    limit: i64,
) -> AppResult<ActivityRead> {
    // A day either side of the window, in UTC: the zone moves the edges by
    // less than a day, and the days are read back in the athlete's zone.
    let start = midnight_utc(first.checked_sub_days(1).unwrap_or(first))?;
    let end = midnight_utc(last.checked_add_days(2).unwrap_or(last))?;
    let rows = resources
        .repos()
        .activity_cache
        .get_cached_activities(athlete, &tenant, None, start, end, limit)
        .await?;
    let read = rows.len();
    let cut = i64::try_from(read).unwrap_or(i64::MAX) >= limit;
    let terms = resources.provider_registry();
    let kept = ai_scope::filter_activities(terms.as_ref(), rows);
    let complete = !cut && kept.len() == read;
    let (sessions, _) = deduplication::merge_duplicates(kept, &DedupConfig::from_env());
    Ok(ActivityRead {
        activities: sessions
            .iter()
            .map(|activity| DoneActivity {
                date: civil_clock::local_date(activity.start_date(), zone),
                sport: activity.sport_type().clone(),
            })
            .collect(),
        complete,
    })
}

/// The athlete's current break scored against their own training days over
/// the baseline's window. `None` when the read was cut or held back.
///
/// # Errors
///
/// Returns the repository error from the activity read.
pub(crate) async fn score_breaks(
    resources: &Arc<dyn ToolRuntime>,
    who: (Uuid, TenantId),
    zone: &Zone,
    today: CivilDate,
    thresholds: &CoachHomeConfig,
) -> AppResult<Option<TrainingGap>> {
    let rule = break_baseline::gap_rule(thresholds);
    let first = today
        .checked_sub_days(i64::from(rule.window_days))
        .unwrap_or(today);
    let Some(activities) = recorded_activities(
        resources,
        who,
        zone,
        (first, today),
        BASELINE_ACTIVITY_LIMIT,
    )
    .await?
    else {
        return Ok(None);
    };
    let days: Vec<CivilDate> = activities.iter().map(|activity| activity.date).collect();
    Ok(Some(training_gap(&days, today, &rule)))
}

/// The instant `date` begins in UTC.
pub(crate) fn midnight_utc(date: CivilDate) -> AppResult<Timestamp> {
    date.at_midnight()
        .and_utc()
        .map_err(|e| AppError::internal(format!("midnight of {date} in UTC: {e}")))
}
