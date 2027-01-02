// ABOUTME: Tells an athlete's human coaches that they changed their own plan — one notice, once they have stopped changing it
// ABOUTME: Each changed date is held with what it was before; settling names the dates that still differ, and an undone change tells no one

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # A coach told of the athlete's own change (carnet#2216)
//!
//! What an athlete changes on their own plan applies at once, and each human
//! coach they share their training with is told (Phil, 2026-12-28). Athletes
//! change several days in a row, and undo one right away, so the coach is told
//! once, when nothing has changed for [`QUIET_MINUTES`] (Phil, 2026-12-29):
//!
//! 1. A live write that changed a date records it ([`plan_changed`]), with a
//!    fingerprint of the date before the first change, and queues a wake for
//!    the end of the quiet time.
//! 2. The wake settles the athlete ([`settle_own_plan_change`]). While a later
//!    change stands it does nothing: that change queued a wake of its own.
//! 3. Settling takes the recorded dates away and compares each with the live
//!    plan. The dates that differ are named in one notice to each coach; when
//!    none does, everything was undone and no one is told.
//!
//! Only one caller gets the rows it takes away, so a wake delivered twice
//! tells once. A wake that was lost is caught by the hourly sweep
//! ([`settle_own_plan_changes`]).
//!
//! Who is told is read when the notice goes out: a coach the athlete stopped
//! sharing with meanwhile is not. An athlete no coach receives records
//! nothing. All of it is best-effort: the change already applies, and a
//! failure here is logged and never answered as a failed write.

use std::sync::Arc;

use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{TenantId, User};
use pierre_database::repositories::ChangedPlanDate;
use pierre_database::RepositoryRegistry;
use pierre_memory::training_plans::{training_content, PlanWeek};
use pierre_notifications::triggers::trigger_own_plan_changed_coach;
use pierre_notifications::{NotificationService, TenantId as NoticeTenantId};
use sha2::{Digest, Sha256};
use tracing::warn;
use uuid::Uuid;

use crate::coach_sharing::{self_coached, sharing_coaches};
use crate::delegated_connections::person_name;
use crate::user_routines::RoutineScheduler;

/// How long an athlete leaves their plan alone before their coach is told.
pub const QUIET_MINUTES: i64 = 15;

const QUIET: Elapsed = Elapsed::minutes(QUIET_MINUTES);

/// The fingerprint of the sessions `weeks` hold on `date`: equal for two
/// states of the date with the same training, whoever marked either and in
/// whatever order the date lists them, since a session moved away and back
/// comes back last.
///
/// # Errors
///
/// An internal error when a session does not serialize.
fn fingerprint(weeks: &[PlanWeek], date: CivilDate) -> AppResult<String> {
    let dated = date.to_string();
    let mut sessions = weeks
        .iter()
        .flat_map(|week| &week.days)
        .filter(|day| day.date == dated)
        .map(|day| serde_json::to_string(&training_content(day)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AppError::internal(format!("a planned day did not serialize: {e}")))?;
    sessions.sort_unstable();
    // One JSON text holds no raw line break, so the join is unambiguous.
    Ok(hex::encode(Sha256::digest(sessions.join("\n"))))
}

/// Record that the athlete's live plan changed on `dates`, which `before`
/// held as they were, and queue the wake that tells their coaches.
///
/// Records nothing for an athlete no human coach receives. Best-effort: a
/// failure is logged, and the change stands.
pub async fn plan_changed(
    repos: &RepositoryRegistry,
    wakes: Option<&dyn RoutineScheduler>,
    (tenant, athlete): (TenantId, Uuid),
    before: &[PlanWeek],
    dates: &[CivilDate],
) {
    if dates.is_empty() {
        return;
    }
    let at = Timestamp::now();
    match record(repos, (tenant, athlete), before, dates, at).await {
        Ok(true) => {
            // With no engine behind it, the hourly sweep tells them.
            if let Some(wakes) = wakes {
                wakes.own_plan_quiet_at(tenant, athlete, at + QUIET).await;
            }
        }
        Ok(false) => {}
        Err(e) => {
            warn!(user_id = %athlete, error = %e, "Own plan notice: the change was not recorded; the coach is not told");
        }
    }
}

/// Record `dates` for [`plan_changed`]; `false` when no human coach receives
/// the athlete.
async fn record(
    repos: &RepositoryRegistry,
    (tenant, athlete): (TenantId, Uuid),
    before: &[PlanWeek],
    dates: &[CivilDate],
    at: Timestamp,
) -> AppResult<bool> {
    if self_coached(repos, athlete).await?.is_some() {
        return Ok(false);
    }
    let changed = dates
        .iter()
        .map(|&date| {
            Ok(ChangedPlanDate {
                date,
                was: fingerprint(before, date)?,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    repos
        .own_plan_changes
        .record_changed(tenant, athlete, &changed, at)
        .await?;
    Ok(true)
}

/// Tell the athlete's human coaches which dates of their own plan they
/// changed, when they have left it alone for [`QUIET_MINUTES`] at `now`.
///
/// Returns how many coaches were told: none while a later change stands, when
/// everything was undone, or with no notification service, which leaves the
/// recorded dates where they are.
///
/// # Errors
///
/// The repository errors of taking the dates and of reading the live plan and
/// the athlete.
pub async fn settle_own_plan_change(
    repos: &RepositoryRegistry,
    notifications: Option<&Arc<NotificationService>>,
    (tenant, athlete): (TenantId, Uuid),
    now: Timestamp,
) -> AppResult<usize> {
    let Some(service) = notifications else {
        return Ok(0);
    };
    // Read before the dates are taken: a plan or an athlete that cannot be
    // read leaves them for the next sweep.
    let live = live_weeks(repos, (tenant, athlete)).await?;
    let Some(user) = repos.users.get_global(athlete).await? else {
        return Ok(0);
    };
    let taken = repos
        .own_plan_changes
        .take_settled(tenant, athlete, now - QUIET)
        .await?;
    let mut differ = Vec::new();
    for changed in taken {
        if fingerprint(&live, changed.date)? != changed.was {
            differ.push(changed.date.to_string());
        }
    }
    if differ.is_empty() {
        return Ok(0);
    }
    Ok(tell_coaches(repos, service, &user, &differ).await)
}

/// The weeks of the athlete's live plan; none when they have no plan.
async fn live_weeks(
    repos: &RepositoryRegistry,
    (tenant, athlete): (TenantId, Uuid),
) -> AppResult<Vec<PlanWeek>> {
    let (tenant_id, user_id) = (tenant.to_string(), athlete.to_string());
    let Some(plan) = repos
        .training_plans
        .get_active_plan(&tenant_id, &user_id)
        .await?
    else {
        return Ok(Vec::new());
    };
    repos
        .training_plans
        .list_plan_weeks(&tenant_id, &user_id, &plan.id, false)
        .await
}

/// One notice naming `dates` to each human coach the athlete shares with; how
/// many were told.
async fn tell_coaches(
    repos: &RepositoryRegistry,
    service: &Arc<NotificationService>,
    athlete: &User,
    dates: &[String],
) -> usize {
    let coaches = sharing_coaches(repos, athlete.id).await;
    let athlete_name = person_name(athlete);
    let mut told: Vec<Uuid> = Vec::new();
    for sharing in &coaches {
        if told.contains(&sharing.coach.id) {
            continue;
        }
        let Ok(tenant) = Uuid::parse_str(&sharing.group.tenant_id) else {
            warn!(group_id = %sharing.group.id, "Own plan notice: the group's tenant is not an id; its coach is not told");
            continue;
        };
        told.push(sharing.coach.id);
        trigger_own_plan_changed_coach(
            service,
            sharing.coach.id,
            NoticeTenantId(tenant),
            athlete.id,
            &athlete_name,
            dates,
        )
        .await;
    }
    told.len()
}

/// Settle every athlete whose plan has been left alone for [`QUIET_MINUTES`]
/// at `now`: the changes whose own wake was lost. Returns how many coaches
/// were told.
///
/// One athlete that fails is logged and leaves the others settled.
///
/// # Errors
///
/// The repository error when the athletes cannot be listed.
pub async fn settle_own_plan_changes(
    repos: &RepositoryRegistry,
    notifications: Option<&Arc<NotificationService>>,
    now: Timestamp,
) -> AppResult<usize> {
    let mut told = 0;
    for athlete in repos.own_plan_changes.list_settled(now - QUIET).await? {
        match settle_own_plan_change(repos, notifications, athlete, now).await {
            Ok(count) => told += count,
            Err(e) => {
                warn!(user_id = %athlete.1, error = %e, "Own plan notice: an athlete's changes were not settled");
            }
        }
    }
    Ok(told)
}
