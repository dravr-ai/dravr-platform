// ABOUTME: The unusual-break routine's switch: turned on from its card, paused or deleted, its hour moved
// ABOUTME: One place for the consent writes and their events; the card, Settings and the engine call it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Turning the unusual-break routine on and off (carnet#1793, carnet#1797).
//!
//! The routine tells an athlete who trains without a human coach when their
//! current break is longer than any they took in their own last weeks. To do
//! that Dravr learns their pattern, which is profiling: nothing is read for
//! it until they turn it on, and nothing after they turn it off.
//!
//! - **On** ([`turn_on`]): only from the card that states what is read, and
//!   only for an athlete no human coach receives the training of
//!   ([`SelfCoached`]). The routine row is written active in their home
//!   tenant and the grant is recorded with the card's text, in one
//!   transaction.
//! - **Off** ([`turn_off`]): a pause or a delete, from Settings or from the
//!   chat. Either withdraws the consent and is recorded.
//! - **The hour** ([`set_hour`]) moves when it checks. It is not what was
//!   consented to, so the grant is untouched.
//!
//! A paused routine is turned back on only through a new card: there is no
//! resume here, so there is one consent path and one wording.
//!
//! Nothing here reads the athlete's training.

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{
    Routine, RoutineKind, RoutineState, Schedule, Weekdays, NO_WAKE_BEFORE_HOUR,
};
use pierre_database::repositories::{
    BaselineWithdrawal, Granted, NewBaselineGrant, Withdrawal, Withdrawn, CONSENT_SOURCE_CARD,
};
use pierre_database::RepositoryRegistry;
use tracing::info;

use crate::coach_sharing::SelfCoached;
use crate::user_routines::{owner_zone, Owner, RoutineScheduler};

/// The card an athlete confirmed, as their grant records it.
#[derive(Debug, Clone, Copy)]
pub struct ConfirmedCard<'card> {
    /// The hour of their own clock the routine checks at.
    pub hour: u32,
    /// Where the button was pressed.
    pub surface: &'card str,
    /// The language the card was drawn in.
    pub locale: &'card str,
    /// The card's full text, as it was drawn.
    pub wording: &'card str,
}

/// Whether `hour` is one the routine may check at: nothing fires before
/// [`NO_WAKE_BEFORE_HOUR`].
#[must_use]
pub const fn hour_allowed(hour: u32) -> bool {
    hour >= NO_WAKE_BEFORE_HOUR && hour < 24
}

/// The athlete's unusual-break routine, on or paused, if they have one.
///
/// # Errors
///
/// A database error when the routine cannot be read.
pub async fn nudge_of(repos: &RepositoryRegistry, owner: Owner) -> AppResult<Option<Routine>> {
    repos
        .routines
        .builtin_routine(owner.home, owner.user_id, RoutineKind::BaselineNudge)
        .await
}

/// Turn the routine on for the athlete `alone` proves is self-coached, as
/// the card they confirmed says, and queue its first wake.
///
/// The routine as it now stands; `None` when the card asks for an hour no
/// routine checks at.
///
/// A routine already on is left as it is, and nothing is recorded.
///
/// # Errors
///
/// A database error when the routine or the grant cannot be written.
pub async fn turn_on(
    repos: &RepositoryRegistry,
    scheduler: Option<&dyn RoutineScheduler>,
    owner: Owner,
    alone: &SelfCoached,
    card: &ConfirmedCard<'_>,
    now: Timestamp,
) -> AppResult<Option<Routine>> {
    let schedule = Schedule::try_new(Weekdays::EVERY_DAY, card.hour).filter(|_| {
        // The proof is for this athlete, or it proves nothing here.
        hour_allowed(card.hour) && alone.athlete() == owner.user_id
    });
    let Some(schedule) = schedule else {
        return Ok(None);
    };
    let zone = owner_zone(repos, owner.user_id).await?;
    let granted = repos
        .routine_consents
        .grant_baseline_nudge(&NewBaselineGrant {
            tenant_id: owner.home,
            owner: owner.user_id,
            hour: card.hour,
            first_slot: schedule.next_after(&zone, now),
            source: CONSENT_SOURCE_CARD,
            surface: Some(card.surface),
            locale: card.locale,
            wording: card.wording,
            at: now,
        })
        .await?;
    let Some(routine) = repos
        .routines
        .routine(owner.home, granted.routine_id())
        .await?
    else {
        return Ok(None);
    };
    if matches!(granted, Granted::Resumed(_)) {
        report_paused(&routine, false);
    }
    if let (Some(scheduler), Some(fire)) = (scheduler, routine.next_fire) {
        scheduler.wake_at(routine.tenant_id, routine.id, fire).await;
    }
    Ok(Some(routine))
}

/// Turn `routine` off: pause it or delete it, recording the withdrawal when
/// it was on. `source` and `surface` say how and where.
///
/// # Errors
///
/// A database error when the routine or the withdrawal cannot be written.
pub async fn turn_off(
    repos: &RepositoryRegistry,
    routine: &Routine,
    how: Withdrawal,
    (source, surface): (&str, Option<&str>),
    now: Timestamp,
) -> AppResult<Withdrawn> {
    let withdrawn = repos
        .routine_consents
        .withdraw_baseline_nudge(&BaselineWithdrawal {
            tenant_id: routine.tenant_id,
            owner: routine.owner_user_id,
            routine_id: routine.id,
            how,
            source,
            surface,
            at: now,
        })
        .await?;
    match (withdrawn, how) {
        (Withdrawn::NotFound, _) | (Withdrawn::AlreadyOff, Withdrawal::Pause) => {}
        (Withdrawn::Done, Withdrawal::Pause) => report_paused(routine, true),
        (Withdrawn::Done | Withdrawn::AlreadyOff, Withdrawal::Delete) => {
            info!(
                target: "notify",
                event = "routine.deleted",
                user_id = %routine.owner_user_id,
                tenant_id = %routine.tenant_id,
                kind = routine.kind.as_str(),
                scope = routine.scope.as_str(),
                "routine deleted"
            );
        }
    }
    Ok(withdrawn)
}

/// Move an active `routine` to check at `hour`, and queue the wake of its
/// next slot. The routine as it now stands; `None` when it is not on.
///
/// # Errors
///
/// A database error when the routine cannot be written.
pub async fn set_hour(
    repos: &RepositoryRegistry,
    scheduler: Option<&dyn RoutineScheduler>,
    routine: &Routine,
    hour: u32,
    now: Timestamp,
) -> AppResult<Option<Routine>> {
    let Some(schedule) = Schedule::try_new(Weekdays::EVERY_DAY, hour) else {
        return Ok(None);
    };
    if routine.state != RoutineState::Active {
        return Ok(None);
    }
    if routine.schedule().map(Schedule::hour) == Some(hour) {
        return Ok(Some(routine.clone()));
    }
    let zone = owner_zone(repos, routine.owner_user_id).await?;
    let moved = repos
        .routine_consents
        .set_baseline_hour(
            routine.tenant_id,
            routine.owner_user_id,
            routine.id,
            hour,
            schedule.next_after(&zone, now),
            now,
        )
        .await?;
    if !moved {
        return Ok(None);
    }
    let Some(after) = repos
        .routines
        .routine(routine.tenant_id, routine.id)
        .await?
    else {
        return Ok(None);
    };
    info!(
        target: "notify",
        event = "routine.modified",
        user_id = %after.owner_user_id,
        tenant_id = %after.tenant_id,
        kind = after.kind.as_str(),
        field = "hour",
        scope = after.scope.as_str(),
        "routine modified"
    );
    if let (Some(scheduler), Some(fire)) = (scheduler, after.next_fire) {
        scheduler.wake_at(after.tenant_id, after.id, fire).await;
    }
    Ok(Some(after))
}

/// Report the routine paused (a withdrawal) or resumed (a new grant).
fn report_paused(routine: &Routine, paused: bool) {
    info!(
        target: "notify",
        event = "routine.paused",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        kind = routine.kind.as_str(),
        paused,
        scope = routine.scope.as_str(),
        "routine paused or resumed"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_checks_from_five_to_twenty_three_and_never_in_the_small_hours() {
        assert!(
            !hour_allowed(4),
            "bug: the routine may check at 04:00, before anything may fire"
        );
        assert!(
            hour_allowed(5),
            "bug: 05:00, the first hour anything fires at, is refused"
        );
        assert!(hour_allowed(23), "bug: 23:00 is refused");
        assert!(!hour_allowed(24), "bug: an hour past 23 is accepted");
    }
}
