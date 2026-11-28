// ABOUTME: Routines built with the agent in the repository: the limit on active ones, ownership, deletion and edits
// ABOUTME: Pins that a fourth active routine is refused, built-ins never count, and a reword keeps the pending firing

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1793: the rows behind a routine its owner built with the agent.
//!
//! Driven through the repository on whichever backend the factory selects, so
//! the statements written once for both run on each.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{
    CheckInCadence, CustomSettings, LeftOut, Routine, RoutineKind, RoutineScope, RoutineState,
    RunOutcome, Schedule, TenantId, Weekdays, MAX_ACTIVE_CUSTOM_ROUTINES, MORNING_BRIEF_HOUR,
};
use pierre_database::repositories::{Activation, CustomChange, NewCustomRoutine, NewRoutineRun};
use pierre_database::RepositoryRegistry;
use uuid::Uuid;

use crate::db_fixtures::{create_test_db, seed_user};

const INSTRUCTION: &str = "Ask me how my legs feel this morning.";

fn daily_at(hour: u32) -> Schedule {
    Schedule::try_new(Weekdays::EVERY_DAY, hour).unwrap()
}

fn titled(title: &str) -> CustomSettings {
    CustomSettings {
        title: title.to_owned(),
        asks: false,
        push: true,
    }
}

/// Ask for a daily 07:00 routine for `owner`, first firing at `first_slot`.
async fn ask(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    owner: Uuid,
    first_slot: Timestamp,
) -> Activation<Uuid> {
    let settings = titled("Legs check");
    repos
        .routines
        .create_custom_routine(
            &NewCustomRoutine {
                tenant_id,
                owner,
                scope: RoutineScope::Me,
                subject: None,
                schedule: daily_at(7),
                instruction: INSTRUCTION,
                settings: &settings,
                first_slot: Some(first_slot),
                at: Timestamp::now(),
            },
            MAX_ACTIVE_CUSTOM_ROUTINES,
        )
        .await
        .unwrap()
}

/// A routine that was created, by its id.
async fn built(repos: &RepositoryRegistry, tenant_id: TenantId, owner: Uuid) -> Uuid {
    match ask(
        repos,
        tenant_id,
        owner,
        Timestamp::now() + Elapsed::hours(1),
    )
    .await
    {
        Activation::Done(id) => id,
        Activation::AtLimit { active } => {
            panic!("bug: a routine under the limit was refused with {active} active")
        }
    }
}

async fn read(repos: &RepositoryRegistry, tenant_id: TenantId, id: Uuid) -> Routine {
    repos
        .routines
        .routine(tenant_id, id)
        .await
        .unwrap()
        .expect("bug: a routine that was created reads back as none")
}

/// Set `routine`'s state, keeping everything else it holds.
async fn set_state(
    repos: &RepositoryRegistry,
    routine: &Routine,
    state: RoutineState,
) -> Activation<bool> {
    let settings = titled("Legs check");
    repos
        .routines
        .update_custom_routine(
            routine.tenant_id,
            routine.owner_user_id,
            routine.id,
            &CustomChange {
                schedule: daily_at(7),
                instruction: INSTRUCTION,
                settings: &settings,
                state,
                next: None,
            },
            MAX_ACTIVE_CUSTOM_ROUTINES,
            Timestamp::now(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn a_fourth_active_routine_is_refused_and_a_paused_one_does_not_count() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let mut ids = Vec::new();
    for _ in 0..MAX_ACTIVE_CUSTOM_ROUTINES {
        ids.push(built(repos, tenant_id, owner).await);
    }
    let soon = Timestamp::now() + Elapsed::hours(1);
    assert_eq!(
        ask(repos, tenant_id, owner, soon).await,
        Activation::AtLimit {
            active: MAX_ACTIVE_CUSTOM_ROUTINES
        },
        "bug: a routine past the limit on active ones was created"
    );
    assert_eq!(
        repos
            .routines
            .routines_of(tenant_id, owner)
            .await
            .unwrap()
            .len(),
        ids.len(),
        "bug: the refused routine left a row behind"
    );

    let first = read(repos, tenant_id, ids[0]).await;
    assert_eq!(
        set_state(repos, &first, RoutineState::Paused).await,
        Activation::Done(true),
        "bug: pausing a routine was refused"
    );
    assert!(
        matches!(
            ask(repos, tenant_id, owner, soon).await,
            Activation::Done(_)
        ),
        "bug: a paused routine still counts toward the limit on active ones"
    );
}

#[tokio::test]
async fn resuming_into_a_full_set_is_refused() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let paused = built(repos, tenant_id, owner).await;
    let paused = read(repos, tenant_id, paused).await;
    set_state(repos, &paused, RoutineState::Paused).await;
    for _ in 0..MAX_ACTIVE_CUSTOM_ROUTINES {
        built(repos, tenant_id, owner).await;
    }

    assert_eq!(
        set_state(repos, &paused, RoutineState::Active).await,
        Activation::AtLimit {
            active: MAX_ACTIVE_CUSTOM_ROUTINES
        },
        "bug: a routine was resumed into a full set of active ones"
    );
    assert_eq!(
        read(repos, tenant_id, paused.id).await.state,
        RoutineState::Paused,
        "bug: the refused resume changed the routine"
    );
    // An active one edited while the set is full is not an activation.
    let active = repos.routines.active_routines(tenant_id).await.unwrap();
    assert_eq!(
        set_state(repos, &active[0], RoutineState::Active).await,
        Activation::Done(true),
        "bug: editing an already-active routine was refused as if it were a resume"
    );
}

#[tokio::test]
async fn built_in_routines_never_count_toward_the_limit() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let now = Timestamp::now();
    repos
        .check_in_preferences
        .set_check_in_cadence(tenant_id, owner, CheckInCadence::Daily, now)
        .await
        .unwrap();
    repos
        .routines
        .ensure_builtin_routine(
            tenant_id,
            owner,
            RoutineKind::MorningBrief,
            RoutineScope::Roster,
            daily_at(MORNING_BRIEF_HOUR),
            now,
        )
        .await
        .unwrap();

    for _ in 0..MAX_ACTIVE_CUSTOM_ROUTINES {
        built(repos, tenant_id, owner).await;
    }
    assert_eq!(
        repos
            .routines
            .count_active_custom(tenant_id, owner)
            .await
            .unwrap(),
        MAX_ACTIVE_CUSTOM_ROUTINES,
        "bug: an active check-in or brief was counted as a routine its owner built"
    );
    let kinds: Vec<RoutineKind> = repos
        .routines
        .routines_of(tenant_id, owner)
        .await
        .unwrap()
        .iter()
        .map(|routine| routine.kind)
        .collect();
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| **kind != RoutineKind::Custom)
            .count(),
        2,
        "bug: the owner's list lost a built-in: {kinds:?}"
    );
}

#[tokio::test]
async fn one_owners_routine_cannot_be_changed_or_deleted_by_another() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let (other, other_tenant) = seed_user(&db).await;
    let id = built(repos, tenant_id, owner).await;
    let before = read(repos, tenant_id, id).await;

    // Another user of the same tenant, then the owner's id in another tenant.
    for (as_tenant, as_owner) in [(tenant_id, other), (other_tenant, owner)] {
        let foreign = Routine {
            tenant_id: as_tenant,
            owner_user_id: as_owner,
            ..before.clone()
        };
        assert_eq!(
            set_state(repos, &foreign, RoutineState::Paused).await,
            Activation::Done(false),
            "bug: a routine was changed from outside its owner and tenant"
        );
        assert!(
            !repos
                .routines
                .delete_custom_routine(as_tenant, as_owner, id)
                .await
                .unwrap(),
            "bug: a routine was deleted from outside its owner and tenant"
        );
    }
    assert_eq!(
        read(repos, tenant_id, id).await,
        before,
        "bug: a refused change or delete still touched the routine"
    );
    assert!(
        repos
            .routines
            .routines_of(tenant_id, other)
            .await
            .unwrap()
            .is_empty(),
        "bug: one owner's routine is listed for another user of the tenant"
    );
}

#[tokio::test]
async fn deleting_a_routine_deletes_its_runs() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let id = built(repos, tenant_id, owner).await;
    let routine = read(repos, tenant_id, id).await;
    let now = Timestamp::now();
    repos
        .routine_runs
        .record_run(&NewRoutineRun {
            routine: &routine,
            slot: now,
            ran_at: now,
            outcome: RunOutcome::Posted,
            items: &[],
            left_out: LeftOut::default(),
        })
        .await
        .unwrap();
    assert!(
        repos
            .routine_runs
            .last_run(tenant_id, id)
            .await
            .unwrap()
            .is_some(),
        "bug: the run just recorded does not read back"
    );

    assert!(
        repos
            .routines
            .delete_custom_routine(tenant_id, owner, id)
            .await
            .unwrap(),
        "bug: its owner could not delete a routine they built"
    );
    assert_eq!(
        repos.routines.routine(tenant_id, id).await.unwrap(),
        None,
        "bug: a deleted routine still reads back"
    );
    assert_eq!(
        repos.routine_runs.last_run(tenant_id, id).await.unwrap(),
        None,
        "bug: a deleted routine left its runs behind"
    );
}

#[tokio::test]
async fn changing_only_the_wording_keeps_the_pending_firing() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let pending =
        Timestamp::from_epoch_millis(Timestamp::now().epoch_millis()).unwrap() + Elapsed::hours(3);
    let Activation::Done(id) = ask(repos, tenant_id, owner, pending).await else {
        panic!("bug: a first routine was refused");
    };
    let elsewhere = pending + Elapsed::days(1);
    let change = |schedule: Schedule, instruction: &'static str, settings: CustomSettings| async move {
        repos
            .routines
            .update_custom_routine(
                tenant_id,
                owner,
                id,
                &CustomChange {
                    schedule,
                    instruction,
                    settings: &settings,
                    state: RoutineState::Active,
                    next: Some(elsewhere),
                },
                MAX_ACTIVE_CUSTOM_ROUTINES,
                Timestamp::now(),
            )
            .await
            .unwrap()
    };

    let reworded = "Ask me how my legs feel before I look at the plan.";
    change(daily_at(7), reworded, titled("Morning legs")).await;
    let after = read(repos, tenant_id, id).await;
    assert_eq!(
        (after.next_slot, after.next_fire),
        (Some(pending), Some(pending)),
        "bug: rewording a routine moved the firing it was waiting for"
    );
    let custom = after
        .custom
        .expect("bug: a custom routine lost its instruction");
    assert_eq!(
        (custom.instruction.as_str(), custom.title.as_str()),
        (reworded, "Morning legs"),
        "bug: the new wording or title was not stored"
    );

    change(daily_at(6), reworded, titled("Morning legs")).await;
    let moved = read(repos, tenant_id, id).await;
    assert_eq!(
        (moved.next_slot, moved.next_fire),
        (Some(elsewhere), Some(elsewhere)),
        "bug: a new hour did not move the next firing to the slot it was given"
    );
    assert_eq!(
        moved.schedule(),
        Some(daily_at(6)),
        "bug: the new hour was not stored"
    );
}
