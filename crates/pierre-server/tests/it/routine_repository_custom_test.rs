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
    ActivityFilter, CheckInCadence, CustomSettings, LeftOut, Routine, RoutineKind, RoutineScope,
    RoutineState, RoutineTrigger, RunOutcome, Schedule, SportFamily, TenantId, Weekdays,
    MAX_ACTIVE_CUSTOM_ROUTINES, MORNING_BRIEF_HOUR,
};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::{
    Activation, CustomChange, NewBuiltinRoutine, NewCustomRoutine, NewRoutineRun, NextFiring,
};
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
        on: None,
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
                trigger: RoutineTrigger::Schedule(daily_at(7)),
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
                trigger: RoutineTrigger::Schedule(daily_at(7)),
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
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id: tenant_id,
            owner: owner,
            kind: RoutineKind::MorningBrief,
            scope: RoutineScope::Roster,
            trigger: RoutineTrigger::Schedule(daily_at(MORNING_BRIEF_HOUR)),
            at: now,
        })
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
                    trigger: RoutineTrigger::Schedule(schedule),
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

/// Swap the unique index that keeps a built-in kind to one row per owner for
/// the two a later migration replaces it with (one per person, one per
/// group), as that migration does.
async fn swap_the_builtin_index(db: &Database) {
    const STATEMENTS: [&str; 3] = [
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_routines_builtin_per_person \
         ON routines (tenant_id, owner_user_id, kind) WHERE kind <> 'custom' AND scope <> 'group'",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_routines_builtin_per_group \
         ON routines (tenant_id, scope_ref, kind) WHERE scope = 'group'",
        "DROP INDEX IF EXISTS idx_routines_builtin_per_owner",
    ];
    for statement in STATEMENTS {
        match db.backend() {
            DatabaseBackend::SQLite(inner) => {
                sqlx::query(statement).execute(inner.pool()).await.unwrap();
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(inner) => {
                sqlx::query(statement).execute(inner.pool()).await.unwrap();
            }
        }
    }
}

/// The rollback floor for the index swap: once that index is replaced, a
/// write that named it fails every cadence change and every brief ensure.
/// These writes name none, so they hold on the old index and on the new ones.
#[tokio::test]
async fn the_cadence_write_survives_a_changed_unique_index() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    swap_the_builtin_index(&db).await;

    for cadence in [CheckInCadence::Daily, CheckInCadence::Weekly] {
        repos
            .check_in_preferences
            .set_check_in_cadence(tenant_id, owner, cadence, Timestamp::now())
            .await
            .unwrap_or_else(|e| panic!("bug: setting the cadence to {cadence:?} failed: {e}"));
    }
    let brief = NewBuiltinRoutine {
        tenant_id,
        owner,
        kind: RoutineKind::MorningBrief,
        scope: RoutineScope::Roster,
        trigger: RoutineTrigger::Schedule(daily_at(MORNING_BRIEF_HOUR)),
        at: Timestamp::now(),
    };
    let created = [
        repos.routines.ensure_builtin_routine(&brief).await.unwrap(),
        repos.routines.ensure_builtin_routine(&brief).await.unwrap(),
    ];

    assert_eq!(
        created,
        [true, false],
        "bug: a brief was not created once, then left alone, on the swapped index"
    );
    let routines = repos.routines.routines_of(tenant_id, owner).await.unwrap();
    let check_ins: Vec<&Routine> = routines
        .iter()
        .filter(|routine| routine.kind == RoutineKind::CheckIn)
        .collect();
    assert_eq!(
        check_ins.len(),
        1,
        "bug: two cadence writes left other than one check-in routine"
    );
    assert_eq!(
        check_ins[0].schedule().map(|schedule| schedule.days()),
        Some(Weekdays::of_cadence(CheckInCadence::Weekly)),
        "bug: the check-in is not on the cadence written last"
    );
}

/// The same two writes on the index as it stands today: the second cadence
/// replaces the first on the one row, and unschedules it.
#[tokio::test]
async fn a_second_cadence_write_moves_the_one_check_in_and_unschedules_it() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let cadences = &repos.check_in_preferences;
    cadences
        .set_check_in_cadence(tenant_id, owner, CheckInCadence::Daily, Timestamp::now())
        .await
        .unwrap();
    let first = repos
        .routines
        .builtin_routine(tenant_id, owner, RoutineKind::CheckIn)
        .await
        .unwrap()
        .expect("bug: the cadence write created no check-in routine");
    let slot = Timestamp::now() + Elapsed::hours(3);
    let next = NextFiring {
        slot: Some(slot),
        fire: Some(slot),
        deferrals: 0,
    };
    assert!(
        repos
            .routines
            .schedule_routine(tenant_id, first.id, None, next, Timestamp::now())
            .await
            .unwrap(),
        "bug: a fresh check-in could not be scheduled"
    );

    cadences
        .set_check_in_cadence(tenant_id, owner, CheckInCadence::Off, Timestamp::now())
        .await
        .unwrap();

    let after = read(repos, tenant_id, first.id).await;
    assert_eq!(
        (after.state, after.next_slot, after.next_fire, after.trigger),
        (RoutineState::Paused, None, None, None),
        "bug: a cadence of off did not pause and unschedule the same check-in row"
    );
}

/// A routine an activity fires stores its filter and no slot, is read by the
/// landing's own query while active, and keeps its trigger when it changes.
#[tokio::test]
async fn an_event_routine_is_stored_with_its_filter_and_read_only_while_active() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let (other, _) = seed_user(&db).await;
    let rides = ActivityFilter::try_new(Some(SportFamily::Cycling), Some(90)).unwrap();
    let settings = CustomSettings {
        on: Some(rides),
        ..titled("Fuelling check")
    };
    let Activation::Done(id) = repos
        .routines
        .create_custom_routine(
            &NewCustomRoutine {
                tenant_id,
                owner,
                scope: RoutineScope::Me,
                subject: None,
                trigger: RoutineTrigger::ActivityLanded(rides),
                instruction: INSTRUCTION,
                settings: &settings,
                first_slot: None,
                at: Timestamp::now(),
            },
            MAX_ACTIVE_CUSTOM_ROUTINES,
        )
        .await
        .unwrap()
    else {
        panic!("bug: an event routine under the limit was not created");
    };
    built(repos, tenant_id, owner).await;

    let fired_by_an_activity = |who: Uuid| async move {
        let routines = repos.routines.event_routines(tenant_id, who).await.unwrap();
        routines
            .into_iter()
            .map(|routine| routine.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        fired_by_an_activity(owner).await,
        [id],
        "bug: the owner's event routine is not read, or their scheduled one is read with it"
    );
    assert!(
        fired_by_an_activity(other).await.is_empty(),
        "bug: another user was handed this owner's event routine"
    );
    let stored = read(repos, tenant_id, id).await;
    assert_eq!(
        (stored.trigger, stored.next_slot, stored.next_fire),
        (Some(RoutineTrigger::ActivityLanded(rides)), None, None),
        "bug: an event routine does not read back its filter with no slot"
    );
    assert_eq!(
        repos
            .routines
            .count_active_custom(tenant_id, owner)
            .await
            .unwrap(),
        2,
        "bug: an event routine does not count toward its owner's limit"
    );

    let runs = ActivityFilter::try_new(Some(SportFamily::Running), None).unwrap();
    let narrowed = CustomSettings {
        on: Some(runs),
        ..titled("Run check")
    };
    let paused = repos
        .routines
        .update_custom_routine(
            tenant_id,
            owner,
            id,
            &CustomChange {
                trigger: RoutineTrigger::ActivityLanded(runs),
                instruction: INSTRUCTION,
                settings: &narrowed,
                state: RoutineState::Paused,
                next: None,
            },
            MAX_ACTIVE_CUSTOM_ROUTINES,
            Timestamp::now(),
        )
        .await
        .unwrap();
    assert_eq!(
        paused,
        Activation::Done(true),
        "bug: an event routine could not be changed"
    );
    let after = read(repos, tenant_id, id).await;
    assert_eq!(
        (after.trigger, after.state),
        (
            Some(RoutineTrigger::ActivityLanded(runs)),
            RoutineState::Paused
        ),
        "bug: a changed event routine lost its trigger or did not take its filter"
    );
    assert!(
        fired_by_an_activity(owner).await.is_empty(),
        "bug: a paused event routine is still read by a landing"
    );
}
