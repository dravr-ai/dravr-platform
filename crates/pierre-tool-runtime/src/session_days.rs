// ABOUTME: An athlete's recorded training days, read once for the checks that score them, with no coach in the read
// ABOUTME: A read that was cut or that a gate held back says so, so a missing session never reads as a break or a miss

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Training days
//!
//! The activity read both break checks rest on: the coach's roster check
//! ([`crate::missed_session_check`]) and the athlete's own unusual-break
//! routine ([`crate::own_break_check`]), and the sessions a planned read
//! finds done on another source ([`crate::done_elsewhere`]). It takes the
//! athlete, their tenant, their zone and a window, and nothing of who asks:
//! whether the read may happen at all is each caller's own gate.
//!
//! The scoring is dravr-cageux's
//! [`training_gap`]: this module reads the days and hands them over, and
//! never re-derives the rule.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use dravr_cageux::training_gap::{training_gap, TrainingGap};
use dravr_tronc::dates::civil_clock;
use dravr_tronc::dates::{CivilDate, Timestamp, Zone};
use pierre_config::coach_home::CoachHomeConfig;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Activity, SportProfile, TenantId};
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
    who: (Uuid, TenantId),
    zone: &Zone,
    window: (CivilDate, CivilDate),
    limit: i64,
) -> AppResult<ActivityRead> {
    let read = read_held_activities(resources, who, zone, window, limit).await?;
    Ok(ActivityRead {
        activities: read
            .activities
            .into_iter()
            .map(|held| held.activity)
            .collect(),
        complete: read.complete,
    })
}

/// One workout the athlete recorded, every source's recordings of it
/// merged, with the services that hold a recording of it.
pub(crate) struct HeldActivity {
    /// The workout, on the athlete's own calendar day.
    pub(crate) activity: DoneActivity,
    /// The backend of each recording merged into it (`strava`,
    /// `intervals_icu`), each once.
    pub(crate) held_by: BTreeSet<String>,
}

/// [`ActivityRead`], each workout with the services holding it.
pub(crate) struct HeldRead {
    /// One per workout, every source's recordings of it merged.
    pub(crate) activities: Vec<HeldActivity>,
    /// No gate held any back and the read did not stop at its limit.
    pub(crate) complete: bool,
}

/// The athlete's recorded activities over `[first, last]`, a day either side,
/// whatever the gates in force let through, each with the services that hold
/// a recording of it.
///
/// # Errors
///
/// Returns the repository error from the activity read.
pub(crate) async fn read_held_activities(
    resources: &Arc<dyn ToolRuntime>,
    (athlete, tenant): (Uuid, TenantId),
    zone: &Zone,
    (first, last): (CivilDate, CivilDate),
    limit: i64,
) -> AppResult<HeldRead> {
    let (kept, complete) =
        read_recordings(resources, (athlete, tenant), (first, last), limit).await?;
    let mut backend_of: HashMap<String, BTreeSet<String>> = HashMap::new();
    for row in &kept {
        backend_of
            .entry(row.id().to_owned())
            .or_default()
            .insert(row.provider().to_owned());
    }
    let (sessions, report) = deduplication::merge_duplicates(kept, &DedupConfig::from_env());
    let members: HashMap<&str, &[String]> = report
        .groups
        .iter()
        .map(|group| (group.canonical_id.as_str(), group.fragment_ids.as_slice()))
        .collect();
    let activities: Vec<HeldActivity> = sessions
        .iter()
        .map(|session| {
            // A merged workout keeps its canonical recording's id; one that
            // merged nothing is its own row.
            let held_by: BTreeSet<String> = members.get(session.id()).map_or_else(
                || backend_of.get(session.id()).cloned().unwrap_or_default(),
                |ids| {
                    ids.iter()
                        .filter_map(|id| backend_of.get(id))
                        .flatten()
                        .cloned()
                        .collect()
                },
            );
            HeldActivity {
                activity: DoneActivity {
                    date: civil_clock::local_date(session.start_date(), zone),
                    sport: session.sport_type().clone(),
                },
                held_by,
            }
        })
        .collect();
    Ok(HeldRead {
        activities,
        complete,
    })
}

/// Every source's recordings of the athlete's activities over `[first,
/// last]`, a day either side, unmerged, whatever the gates in force let
/// through; and whether that is all of them: no gate held one back and the
/// read did not stop at its `limit`.
///
/// # Errors
///
/// Returns the repository error from the activity read.
pub(crate) async fn read_recordings(
    resources: &Arc<dyn ToolRuntime>,
    (athlete, tenant): (Uuid, TenantId),
    (first, last): (CivilDate, CivilDate),
    limit: i64,
) -> AppResult<(Vec<Activity>, bool)> {
    let (start, end) = utc_window((first, last))?;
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
    Ok((kept, complete))
}

/// The athlete's sport mix over the `window_days` before `today`, from the
/// activities the store holds: every source's recordings of a workout count
/// once, and no provider is read.
///
/// What the gates in force hold back is left out of the mix.
///
/// # Errors
///
/// Returns the repository error from the activity read.
pub async fn stored_sport_profile(
    resources: &Arc<dyn ToolRuntime>,
    who: (Uuid, TenantId),
    today: CivilDate,
    window_days: u32,
) -> AppResult<SportProfile> {
    let first = today
        .checked_sub_days(i64::from(window_days))
        .unwrap_or(today);
    let (kept, _) =
        read_recordings(resources, who, (first, today), BASELINE_ACTIVITY_LIMIT).await?;
    let (sessions, _) = deduplication::merge_duplicates(kept, &DedupConfig::from_env());
    Ok(SportProfile::from_activities(&sessions, window_days))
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

/// The instants that hold every activity of the athlete's days `[first, last]`
/// wherever they live: midnight UTC the day before `first` to midnight UTC
/// two days after `last`. The zone moves a day's edges by less than a day,
/// and the activities are read back on the athlete's own days.
///
/// # Errors
///
/// Returns an internal error for a day with no midnight in UTC.
pub(crate) fn utc_window(
    (first, last): (CivilDate, CivilDate),
) -> AppResult<(Timestamp, Timestamp)> {
    let start = midnight_utc(first.checked_sub_days(1).unwrap_or(first))?;
    let end = midnight_utc(last.checked_add_days(2).unwrap_or(last))?;
    Ok((start, end))
}

/// The instant `date` begins in UTC.
pub(crate) fn midnight_utc(date: CivilDate) -> AppResult<Timestamp> {
    date.at_midnight()
        .and_utc()
        .map_err(|e| AppError::internal(format!("midnight of {date} in UTC: {e}")))
}
