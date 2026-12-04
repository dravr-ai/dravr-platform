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
    ActivityFilter, CheckInCadence, CustomSettings, LeftOut, Review, Routine, RoutineKind,
    RoutineScope, RoutineState, RoutineTrigger, RunOutcome, Schedule, SportFamily, TenantId,
    Weekdays, MAX_ACTIVE_CUSTOM_ROUTINES, MORNING_BRIEF_HOUR,
};
use pierre_core::models::{PostPurpose, BREAK_BASELINE_PURPOSE};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::{
    Activation, BaselineWithdrawal, ConsentEventKind, CustomChange, Granted, NewBaselineGrant,
    NewBuiltinRoutine, NewCustomRoutine, NewRoutineRun, NextFiring, WhoseActivity, Withdrawal,
    Withdrawn, CONSENT_SOURCE_ACCOUNT_RESET, CONSENT_SOURCE_CARD, CONSENT_SOURCE_RECONCILE,
    CONSENT_SOURCE_SETTINGS, RESET_KEEP, USER_EXPORT_TABLES,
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
        review: Review::default(),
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
            tenant_id,
            owner,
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
/// the two that replaced it (one per person, one per group), as migration
/// `20261202090000_routines_group_scope` does. On a database that migration
/// already ran over, every statement here finds its work done.
async fn swap_the_builtin_index(db: &Database) {
    const STATEMENTS: [&str; 3] = [
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_routines_builtin_per_person \
         ON routines (tenant_id, owner_user_id, kind) WHERE kind <> 'custom' AND scope <> 'group'",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_routines_builtin_per_group \
         ON routines (tenant_id, scope_ref, kind) WHERE kind <> 'custom' AND scope = 'group'",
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
        check_ins[0].schedule().map(Schedule::days),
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
        let routines = repos
            .routines
            .event_routines(tenant_id, who, WhoseActivity::Own)
            .await
            .unwrap();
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

/// Now, to the millisecond a stored stamp keeps.
fn whole_millis() -> Timestamp {
    Timestamp::from_epoch_millis(Timestamp::now().epoch_millis()).unwrap()
}

/// The card text a grant records in these tests.
const CARD_TEXT: &str = "Routine to confirm: Unusual breaks\nHow: the dates of your sessions";

fn grant(tenant_id: TenantId, owner: Uuid, hour: u32, at: Timestamp) -> NewBaselineGrant<'static> {
    NewBaselineGrant {
        tenant_id,
        owner,
        hour,
        first_slot: Some(at + Elapsed::hours(1)),
        source: CONSENT_SOURCE_CARD,
        surface: Some("telegram"),
        locale: "fr",
        wording: CARD_TEXT,
        at,
    }
}

fn withdrawal(routine: &Routine, how: Withdrawal, at: Timestamp) -> BaselineWithdrawal<'static> {
    BaselineWithdrawal {
        tenant_id: routine.tenant_id,
        owner: routine.owner_user_id,
        routine_id: routine.id,
        how,
        source: CONSENT_SOURCE_SETTINGS,
        surface: None,
        at,
    }
}

/// The athlete's receipts as (event, source), oldest first.
async fn receipts(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
) -> Vec<(ConsentEventKind, String)> {
    repos
        .routine_consents
        .consent_events(tenant_id, user_id, BREAK_BASELINE_PURPOSE)
        .await
        .unwrap()
        .into_iter()
        .map(|event| (event.event, event.source))
        .collect()
}

#[tokio::test]
async fn the_grant_and_the_row_commit_together_on_both_backends() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let now = whole_millis();

    let granted = repos
        .routine_consents
        .grant_baseline_nudge(&grant(tenant_id, owner, 9, now))
        .await
        .unwrap();
    let Granted::Created(id) = granted else {
        panic!("bug: a first grant did not create the routine: {granted:?}");
    };
    let routine = read(repos, tenant_id, id).await;
    assert_eq!(
        (
            routine.kind,
            routine.scope,
            routine.state,
            routine
                .schedule()
                .map(|schedule| (schedule.days(), schedule.hour())),
            routine.next_fire,
        ),
        (
            RoutineKind::BaselineNudge,
            RoutineScope::Me,
            RoutineState::Active,
            Some((Weekdays::EVERY_DAY, 9)),
            Some(now + Elapsed::hours(1)),
        ),
        "bug: a grant did not write the routine active, every day at its hour, with its first slot"
    );
    let events = repos
        .routine_consents
        .consent_events(tenant_id, owner, BREAK_BASELINE_PURPOSE)
        .await
        .unwrap();
    assert_eq!(
        events.len(),
        1,
        "bug: one grant wrote other than one receipt"
    );
    assert_eq!(
        (
            events[0].event,
            events[0].source.as_str(),
            events[0].surface.as_deref(),
            events[0].locale.as_deref(),
            events[0].wording.as_deref(),
            events[0].occurred_at,
        ),
        (
            ConsentEventKind::Granted,
            CONSENT_SOURCE_CARD,
            Some("telegram"),
            Some("fr"),
            Some(CARD_TEXT),
            now,
        ),
        "bug: the receipt does not hold the card text, its language, where and when"
    );

    // A grant on a routine already on moves nothing and records nothing.
    let again = repos
        .routine_consents
        .grant_baseline_nudge(&grant(tenant_id, owner, 7, now))
        .await
        .unwrap();
    assert_eq!(
        again,
        Granted::AlreadyOn(id),
        "bug: a second grant made a second routine"
    );
    assert_eq!(
        read(repos, tenant_id, id)
            .await
            .schedule()
            .map(Schedule::hour),
        Some(9),
        "bug: a grant on a routine already on moved its hour"
    );
    assert_eq!(
        receipts(repos, tenant_id, owner).await.len(),
        1,
        "bug: a grant on a routine already on wrote a second receipt"
    );
    // One per athlete, and it is not one built with the agent.
    assert_eq!(
        repos
            .routines
            .count_active_custom(tenant_id, owner)
            .await
            .unwrap(),
        0,
        "bug: the unusual-break routine counts toward the limit"
    );
    // Another athlete's receipts are their own.
    let (other, other_tenant) = seed_user(&db).await;
    assert!(
        receipts(repos, other_tenant, other).await.is_empty()
            && receipts(repos, other_tenant, owner).await.is_empty(),
        "bug: a receipt is read across athletes or tenants"
    );
}

#[tokio::test]
async fn a_second_pause_writes_no_second_withdrawal() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let now = whole_millis();
    let id = repos
        .routine_consents
        .grant_baseline_nudge(&grant(tenant_id, owner, 9, now))
        .await
        .unwrap()
        .routine_id();
    let routine = read(repos, tenant_id, id).await;
    let consents = &repos.routine_consents;

    let later = now + Elapsed::minutes(5);
    assert_eq!(
        consents
            .withdraw_baseline_nudge(&withdrawal(&routine, Withdrawal::Pause, later))
            .await
            .unwrap(),
        Withdrawn::Done,
        "bug: an active routine could not be paused"
    );
    let paused = read(repos, tenant_id, id).await;
    assert_eq!(
        (paused.state, paused.next_slot, paused.next_fire),
        (RoutineState::Paused, None, None),
        "bug: a pause left the routine on, or scheduled"
    );
    assert_eq!(
        consents
            .withdraw_baseline_nudge(&withdrawal(&routine, Withdrawal::Pause, later))
            .await
            .unwrap(),
        Withdrawn::AlreadyOff,
        "bug: a second pause withdrew again"
    );
    assert_eq!(
        receipts(repos, tenant_id, owner).await,
        [
            (ConsentEventKind::Granted, CONSENT_SOURCE_CARD.to_owned()),
            (
                ConsentEventKind::Withdrawn,
                CONSENT_SOURCE_SETTINGS.to_owned()
            ),
        ],
        "bug: two pauses wrote other than one withdrawal"
    );
    // The hour of a paused routine does not move: a new card turns it on.
    assert!(
        !consents
            .set_baseline_hour(tenant_id, owner, id, 7, Some(later), later)
            .await
            .unwrap(),
        "bug: a paused routine was given an hour, and a next slot, with no card"
    );

    // A new card resumes the same row, at the hour it names, with a receipt.
    let resumed = consents
        .grant_baseline_nudge(&grant(tenant_id, owner, 7, later))
        .await
        .unwrap();
    assert_eq!(
        resumed,
        Granted::Resumed(id),
        "bug: a new grant did not resume the paused row"
    );
    let on = read(repos, tenant_id, id).await;
    assert_eq!(
        (on.state, on.schedule().map(Schedule::hour), on.deferrals),
        (RoutineState::Active, Some(7), 0),
        "bug: a resumed routine is not on at the hour its new card named"
    );
    assert!(
        consents
            .set_baseline_hour(tenant_id, owner, id, 6, Some(later), later)
            .await
            .unwrap(),
        "bug: the hour of a routine that is on could not be moved"
    );

    // Deleting takes the runs and the claims of the breaks it told; the
    // receipts stay, and a claim of another purpose is not touched.
    let claims = &repos.platform_post_claims;
    let purpose = PostPurpose::Routine.as_str();
    let told = format!("{id}:break:2026-11-20");
    for subject in [told.as_str(), "someone-elses:break:2026-11-20"] {
        claims
            .claim_platform_post_once(tenant_id, owner, purpose, subject, later, later)
            .await
            .unwrap()
            .expect("test setup bug: a fresh claim was refused");
    }
    repos
        .routine_runs
        .record_quiet_run(&NewRoutineRun {
            routine: &on,
            slot: later,
            ran_at: later,
            outcome: RunOutcome::Empty,
            items: &[],
            left_out: LeftOut::default(),
        })
        .await
        .unwrap();
    assert_eq!(
        consents
            .withdraw_baseline_nudge(&withdrawal(&on, Withdrawal::Delete, later))
            .await
            .unwrap(),
        Withdrawn::Done,
        "bug: an active routine could not be deleted"
    );
    assert_eq!(
        repos.routines.routine(tenant_id, id).await.unwrap(),
        None,
        "bug: a deleted routine is still stored"
    );
    assert_eq!(
        repos.routine_runs.last_run(tenant_id, id).await.unwrap(),
        None,
        "bug: a deleted routine left its runs behind"
    );
    assert!(
        claims
            .claim_platform_post_once(tenant_id, owner, purpose, &told, later, later)
            .await
            .unwrap()
            .is_some(),
        "bug: a deleted routine left the claim of a break it told"
    );
    assert_eq!(
        claims
            .claim_platform_post_once(
                tenant_id,
                owner,
                purpose,
                "someone-elses:break:2026-11-20",
                later - Elapsed::hours(1),
                later
            )
            .await
            .unwrap(),
        None,
        "bug: deleting the routine removed a claim that is not one of its breaks"
    );
    assert_eq!(
        receipts(repos, tenant_id, owner)
            .await
            .iter()
            .map(|(event, _)| *event)
            .collect::<Vec<_>>(),
        [
            ConsentEventKind::Granted,
            ConsentEventKind::Withdrawn,
            ConsentEventKind::Granted,
            ConsentEventKind::Withdrawn,
        ],
        "bug: the receipts did not outlive the routine, each grant closed by its withdrawal"
    );
    assert_eq!(
        consents
            .withdraw_baseline_nudge(&withdrawal(&on, Withdrawal::Delete, later))
            .await
            .unwrap(),
        Withdrawn::NotFound,
        "bug: deleting a routine that is gone did something"
    );
}

#[tokio::test]
async fn a_quiet_routine_keeps_one_quiet_run_and_its_posted_ones() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let now = whole_millis();
    let id = repos
        .routine_consents
        .grant_baseline_nudge(&grant(tenant_id, owner, 9, now))
        .await
        .unwrap()
        .routine_id();
    let routine = read(repos, tenant_id, id).await;
    let run = |outcome, day: i64| NewRoutineRun {
        routine: &routine,
        slot: now + Elapsed::days(day),
        ran_at: now + Elapsed::days(day),
        outcome,
        items: &[],
        left_out: LeftOut::default(),
    };
    let runs = &repos.routine_runs;
    runs.record_quiet_run(&run(RunOutcome::Empty, 0))
        .await
        .unwrap();
    runs.record_run(&run(RunOutcome::Posted, 1)).await.unwrap();
    runs.record_quiet_run(&run(RunOutcome::Skipped, 2))
        .await
        .unwrap();
    runs.record_quiet_run(&run(RunOutcome::Empty, 3))
        .await
        .unwrap();

    let last = runs.last_run(tenant_id, id).await.unwrap().expect("a run");
    assert_eq!(
        (last.outcome, last.ran_at),
        (RunOutcome::Empty, now + Elapsed::days(3)),
        "bug: the latest quiet run is not the routine's last run"
    );
    // Remove the rolling quiet row: what is left is the posted run alone,
    // so the two earlier quiet rows were already replaced.
    runs.record_quiet_run(&run(RunOutcome::Empty, -1))
        .await
        .unwrap();
    let after = runs.last_run(tenant_id, id).await.unwrap().expect("a run");
    assert_eq!(
        (after.outcome, after.ran_at),
        (RunOutcome::Posted, now + Elapsed::days(1)),
        "bug: quiet runs piled up, or a posted run was swept with them"
    );
    assert!(
        runs.record_quiet_run(&run(RunOutcome::Posted, 4))
            .await
            .is_err(),
        "bug: a posted run was recorded as a quiet one, which would sweep it later"
    );
}

#[tokio::test]
async fn an_orphaned_grant_is_closed_by_the_reconcile() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let (other, other_tenant) = seed_user(&db).await;
    let now = whole_millis();
    let consents = &repos.routine_consents;
    let id = consents
        .grant_baseline_nudge(&grant(tenant_id, owner, 9, now))
        .await
        .unwrap()
        .routine_id();
    consents
        .grant_baseline_nudge(&grant(other_tenant, other, 9, now))
        .await
        .unwrap();
    assert_eq!(
        consents.close_orphan_grants(tenant_id, now).await.unwrap(),
        0,
        "bug: a grant whose routine is on was closed"
    );

    // An older binary's reset wipes the row and knows nothing of receipts.
    delete_routine_row(&db, id).await;

    assert_eq!(
        consents.close_orphan_grants(tenant_id, now).await.unwrap(),
        1,
        "bug: a grant with no routine left was not closed"
    );
    assert_eq!(
        receipts(repos, tenant_id, owner).await,
        [
            (ConsentEventKind::Granted, CONSENT_SOURCE_CARD.to_owned()),
            (
                ConsentEventKind::Withdrawn,
                CONSENT_SOURCE_RECONCILE.to_owned()
            ),
        ],
        "bug: an orphaned grant does not end on a withdrawal the reconcile recorded"
    );
    assert_eq!(
        consents.close_orphan_grants(tenant_id, now).await.unwrap(),
        0,
        "bug: a history already closed was closed again"
    );
    assert_eq!(
        receipts(repos, other_tenant, other).await.len(),
        1,
        "bug: closing one tenant's orphans touched another tenant's receipts"
    );
}

/// Delete a routine row behind the repository's back, as a binary from
/// before the receipts would.
async fn delete_routine_row(db: &Database, id: Uuid) {
    const SQL: &str = "DELETE FROM routines WHERE CAST(id AS TEXT) = $1";
    match db.backend() {
        DatabaseBackend::SQLite(inner) => {
            sqlx::query(SQL)
                .bind(id.to_string())
                .execute(inner.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => {
            sqlx::query(SQL)
                .bind(id.to_string())
                .execute(inner.pool())
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn a_reset_records_the_withdrawal_and_keeps_the_history() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let id = repos
        .routine_consents
        .grant_baseline_nudge(&grant(tenant_id, owner, 9, Timestamp::now()))
        .await
        .unwrap()
        .routine_id();
    assert!(
        RESET_KEEP
            .iter()
            .any(|(table, _)| *table == "routine_consent_events"),
        "bug: an account reset is not told to keep the consent receipts"
    );

    repos.account_reset.reset_account(owner).await.unwrap();

    assert_eq!(
        repos.routines.routine(tenant_id, id).await.unwrap(),
        None,
        "bug: a reset left the routine behind"
    );
    assert_eq!(
        receipts(repos, tenant_id, owner).await,
        [
            (ConsentEventKind::Granted, CONSENT_SOURCE_CARD.to_owned()),
            (
                ConsentEventKind::Withdrawn,
                CONSENT_SOURCE_ACCOUNT_RESET.to_owned()
            ),
        ],
        "bug: a reset wiped the receipts, or left them ending on a grant it took away"
    );
    // A second reset has no routine on to withdraw.
    repos.account_reset.reset_account(owner).await.unwrap();
    assert_eq!(
        receipts(repos, tenant_id, owner).await.len(),
        2,
        "bug: a reset recorded a withdrawal for a routine that was not on"
    );
}

#[tokio::test]
async fn the_export_carries_the_consent_history() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let (other, other_tenant) = seed_user(&db).await;
    let now = whole_millis();
    let id = repos
        .routine_consents
        .grant_baseline_nudge(&grant(tenant_id, owner, 9, now))
        .await
        .unwrap()
        .routine_id();
    let routine = read(repos, tenant_id, id).await;
    repos
        .routine_consents
        .withdraw_baseline_nudge(&withdrawal(&routine, Withdrawal::Delete, now))
        .await
        .unwrap();
    repos
        .routine_consents
        .grant_baseline_nudge(&grant(other_tenant, other, 9, now))
        .await
        .unwrap();

    let table = USER_EXPORT_TABLES
        .iter()
        .find(|table| table.name == "routine_consent_events")
        .expect("bug: the consent receipts are not in the athlete's export");
    let page = repos
        .user_export
        .export_page(table, owner, "")
        .await
        .unwrap();

    let events: Vec<(&str, Option<&str>)> = page
        .rows
        .iter()
        .map(|row| (row["event"].as_str().unwrap(), row["wording"].as_str()))
        .collect();
    assert_eq!(
        events,
        [("granted", Some(CARD_TEXT)), ("withdrawn", None)],
        "bug: the export does not carry the athlete's own grant, with the card text, and its withdrawal"
    );
}

/// carnet#1793, change offers: the count of unanswered posts reads a
/// routine's posted runs, newest first, after where its review starts.
#[tokio::test]
async fn recent_posts_reads_newest_first_after_the_floor_on_both_backends() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let (_, elsewhere) = seed_user(&db).await;
    let routine = read(repos, tenant_id, built(repos, tenant_id, owner).await).await;
    let start = Timestamp::from_epoch_millis(1_800_000_000_000).unwrap();
    let at = |hours: i64| start + Elapsed::hours(hours);
    let outcomes = [
        (0, RunOutcome::Posted),
        (1, RunOutcome::Withheld),
        (2, RunOutcome::Posted),
        (3, RunOutcome::Empty),
        (4, RunOutcome::Held),
        (5, RunOutcome::Posted),
        (6, RunOutcome::Skipped),
    ];
    for (hours, outcome) in outcomes {
        repos
            .routine_runs
            .record_run(&NewRoutineRun {
                routine: &routine,
                slot: at(hours),
                ran_at: at(hours),
                outcome,
                items: &[],
                left_out: LeftOut::default(),
            })
            .await
            .unwrap();
    }
    let posts = |tenant, since, limit| {
        let runs = &repos.routine_runs;
        async move {
            runs.recent_posts(tenant, routine.id, since, limit)
                .await
                .unwrap()
        }
    };

    assert_eq!(
        posts(tenant_id, None, 10).await,
        [at(5), at(2), at(0)],
        "bug: a routine's posts are not read newest first, or a run that posted nothing is among them"
    );
    assert_eq!(
        posts(tenant_id, Some(at(0)), 10).await,
        [at(5), at(2)],
        "bug: a post at the floor itself was counted: posts are counted strictly after it"
    );
    assert_eq!(
        posts(tenant_id, None, 2).await,
        [at(5), at(2)],
        "bug: the limit did not keep the latest posts"
    );
    assert!(
        posts(tenant_id, Some(at(5)), 10).await.is_empty(),
        "bug: a post was read from before the floor"
    );
    assert!(
        posts(elsewhere, None, 10).await.is_empty(),
        "bug: a routine's posts were read under another tenant"
    );
}

/// What its owner answered about a routine is written into its settings
/// alone: the rest of them, its schedule and every other row stay as they
/// were, and a built-in's row is never touched.
#[tokio::test]
async fn note_review_touches_only_a_custom_routine_of_that_tenant() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    let (_, elsewhere) = seed_user(&db).await;
    let id = built(repos, tenant_id, owner).await;
    let before = read(repos, tenant_id, id).await;
    let now = Timestamp::now();
    let review = Review {
        since_ms: Some(1_800_000_000_000),
        open: true,
        offers: 2,
        keep: false,
    };

    assert!(
        !repos
            .routines
            .note_review(elsewhere, id, review, now)
            .await
            .unwrap(),
        "bug: a routine's review was written from another tenant"
    );
    assert_eq!(
        read(repos, tenant_id, id).await,
        before,
        "bug: a refused write changed the routine"
    );
    assert!(repos
        .routines
        .note_review(tenant_id, id, review, now)
        .await
        .unwrap());
    let after = read(repos, tenant_id, id).await;
    let mut expected = before.clone();
    expected.custom.as_mut().unwrap().review = review;
    assert_eq!(
        after, expected,
        "bug: noting a review changed something other than the review: its title, its flags or its next firing"
    );
    // Kept: a later write replaces the review whole.
    assert!(repos
        .routines
        .note_review(tenant_id, id, review.kept(), now)
        .await
        .unwrap());
    assert_eq!(
        read(repos, tenant_id, id).await.custom.unwrap().review,
        Review {
            open: false,
            keep: true,
            ..review
        }
    );

    // A built-in routine keeps its own settings: the statement names the
    // custom kind.
    repos
        .routines
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id,
            owner,
            kind: RoutineKind::MorningBrief,
            scope: RoutineScope::Roster,
            trigger: RoutineTrigger::Schedule(daily_at(MORNING_BRIEF_HOUR)),
            at: now,
        })
        .await
        .unwrap();
    let brief = repos
        .routines
        .builtin_routine(tenant_id, owner, RoutineKind::MorningBrief)
        .await
        .unwrap()
        .expect("test setup bug: the brief was not created");
    assert!(
        !repos
            .routines
            .note_review(tenant_id, brief.id, review, now)
            .await
            .unwrap(),
        "bug: a built-in routine took a review"
    );
    assert_eq!(
        repos
            .routines
            .builtin_routine(tenant_id, owner, RoutineKind::MorningBrief)
            .await
            .unwrap(),
        Some(brief),
        "bug: a refused review changed a built-in routine"
    );
}
