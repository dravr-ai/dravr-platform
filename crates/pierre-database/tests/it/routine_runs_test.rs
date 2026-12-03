// ABOUTME: A coach's morning brief in the routines repository: created once, changed by its owner, its runs and their items
// ABOUTME: Pins that only a new hour or state unschedules it, and that a listed item counts as acted on once, in its tenant

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{
    BriefSettings, LeftOut, Routine, RoutineKind, RoutineScope, RoutineState, RoutineTrigger,
    RunOutcome, Schedule, TenantId, User, Weekdays, MORNING_BRIEF_HOUR,
};
use pierre_database::repositories::{
    HeldAtListing, ListedItem, NewBuiltinRoutine, NewRoutineRun, NextFiring, RoutineChange,
};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("brief-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Brief Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

fn every_morning() -> Schedule {
    Schedule::try_new(Weekdays::EVERY_DAY, MORNING_BRIEF_HOUR).unwrap()
}

/// The coach's brief, created in `tenant`.
async fn brief(repos: &RepositoryRegistry, tenant: TenantId, coach: Uuid) -> Routine {
    repos
        .routines
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id: tenant,
            owner: coach,
            kind: RoutineKind::MorningBrief,
            scope: RoutineScope::Roster,
            trigger: RoutineTrigger::Schedule(every_morning()),
            at: Timestamp::now(),
        })
        .await
        .unwrap();
    repos
        .routines
        .builtin_routine(tenant, coach, RoutineKind::MorningBrief)
        .await
        .unwrap()
        .expect("bug: the brief just created reads back as none")
}

#[tokio::test]
async fn a_brief_is_created_once_and_keeps_what_its_owner_set() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let coach = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let created = brief(repos, tenant, coach).await;
    assert_eq!(
        created.state,
        RoutineState::Active,
        "bug: a coach's brief starts on"
    );
    assert_eq!(
        created.scope,
        RoutineScope::Roster,
        "bug: a brief speaks about the roster"
    );
    assert_eq!(
        created.schedule(),
        Some(every_morning()),
        "bug: a brief is created on the schedule it was given"
    );

    let paused = RoutineChange {
        state: RoutineState::Paused,
        hour: MORNING_BRIEF_HOUR,
        brief: BriefSettings::default(),
    };
    repos
        .routines
        .update_routine(tenant, created.id, &paused, Timestamp::now())
        .await
        .unwrap();
    let again = repos
        .routines
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id: tenant,
            owner: coach,
            kind: RoutineKind::MorningBrief,
            scope: RoutineScope::Roster,
            trigger: RoutineTrigger::Schedule(every_morning()),
            at: Timestamp::now(),
        })
        .await
        .unwrap();
    assert!(!again, "bug: a second brief was created for the same coach");
    let kept = repos
        .routines
        .routine(tenant, created.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        kept.state,
        RoutineState::Paused,
        "bug: the reconcile switched a paused brief back on"
    );
}

#[tokio::test]
async fn a_new_hour_or_state_unschedules_the_brief_and_new_settings_alone_do_not() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let coach = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let created = brief(repos, tenant, coach).await;
    // On the hour: the column keeps milliseconds, and real slots are hours.
    let slot = Timestamp::parse_from_rfc3339("2026-11-25T12:00:00Z").unwrap();
    let schedule = |expected| async move {
        repos
            .routines
            .schedule_routine(
                tenant,
                created.id,
                expected,
                NextFiring {
                    slot: Some(slot),
                    fire: Some(slot),
                    deferrals: 0,
                },
                Timestamp::now(),
            )
            .await
            .unwrap()
    };
    assert!(
        schedule(None).await,
        "bug: the new brief could not be scheduled"
    );

    let muted = RoutineChange {
        state: RoutineState::Active,
        hour: MORNING_BRIEF_HOUR,
        brief: BriefSettings {
            reasons_off: vec!["plan_ended".to_owned()],
            muted: vec![Uuid::new_v4()],
        },
    };
    repos
        .routines
        .update_routine(tenant, created.id, &muted, Timestamp::now())
        .await
        .unwrap();
    let read = repos
        .routines
        .routine(tenant, created.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        read.next_fire,
        Some(slot),
        "bug: a settings change dropped the pending firing"
    );
    assert_eq!(
        read.brief, muted.brief,
        "bug: the settings did not read back"
    );

    let new_hour = MORNING_BRIEF_HOUR + 1;
    let moved = RoutineChange {
        hour: new_hour,
        ..muted
    };
    repos
        .routines
        .update_routine(tenant, created.id, &moved, Timestamp::now())
        .await
        .unwrap();
    let read = repos
        .routines
        .routine(tenant, created.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        read.next_fire, None,
        "bug: a new hour kept the old schedule's firing"
    );
    assert_eq!(
        read.schedule().map(Schedule::hour),
        Some(new_hour),
        "bug: the new hour did not read back"
    );
}

#[tokio::test]
async fn a_listed_item_counts_as_acted_on_once_within_the_window_and_in_its_tenant() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let coach = fresh_user(repos).await;
    let athlete = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let created = brief(repos, tenant, coach).await;
    let ran_at = Timestamp::parse_from_rfc3339("2026-11-25T12:00:00Z").unwrap();
    let items = [ListedItem {
        athlete_user_id: athlete,
        reason: "nothing_received".to_owned(),
        also_open: vec!["plan_ended".to_owned()],
        held: None,
    }];
    repos
        .routine_runs
        .record_run(&NewRoutineRun {
            routine: &created,
            slot: ran_at,
            ran_at,
            outcome: RunOutcome::Posted,
            items: &items,
            left_out: LeftOut {
                not_sharing: 2,
                unreadable: 1,
                missed_unreadable: 3,
                missed_off: 4,
            },
        })
        .await
        .unwrap();
    let last = repos
        .routine_runs
        .last_run(tenant, created.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (last.outcome, last.items, last.left_out),
        (
            RunOutcome::Posted,
            1,
            LeftOut {
                not_sharing: 2,
                unreadable: 1,
                missed_unreadable: 3,
                missed_off: 4,
            }
        ),
        "bug: the run did not read back as recorded"
    );

    let since = ran_at - Elapsed::hours(1);
    let later = ran_at + Elapsed::hours(2);
    let elsewhere = repos
        .routine_runs
        .mark_listed_acted(
            TenantId::generate(),
            coach,
            athlete,
            since,
            "treated",
            later,
        )
        .await
        .unwrap();
    assert!(
        elsewhere.is_empty(),
        "bug: another tenant's action reached the item"
    );
    let too_late = repos
        .routine_runs
        .mark_listed_acted(
            tenant,
            coach,
            athlete,
            ran_at + Elapsed::hours(1),
            "treated",
            later,
        )
        .await
        .unwrap();
    assert!(
        too_late.is_empty(),
        "bug: an item listed before the window counted"
    );

    let first = repos
        .routine_runs
        .mark_listed_acted(tenant, coach, athlete, since, "treated", later)
        .await
        .unwrap();
    assert_eq!(
        first,
        ["nothing_received"],
        "bug: the listed item did not count"
    );
    let second = repos
        .routine_runs
        .mark_listed_acted(tenant, coach, athlete, since, "opened", later)
        .await
        .unwrap();
    assert!(second.is_empty(), "bug: one item counted twice");
}

/// One run of `routine` at `ran_at` that listed `items`.
async fn run_at(
    repos: &RepositoryRegistry,
    routine: &Routine,
    ran_at: Timestamp,
    outcome: RunOutcome,
    items: &[ListedItem],
) {
    repos
        .routine_runs
        .record_run(&NewRoutineRun {
            routine,
            slot: ran_at,
            ran_at,
            outcome,
            items,
            left_out: LeftOut::default(),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_window_of_runs_reads_newest_first_with_whom_each_listed_and_only_in_its_tenant() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let coach = fresh_user(repos).await;
    let (ana, ben) = (fresh_user(repos).await, fresh_user(repos).await);
    let tenant = TenantId::generate();
    let created = brief(repos, tenant, coach).await;
    let monday = Timestamp::parse_from_rfc3339("2026-11-30T12:00:00Z").unwrap();
    let tuesday = monday + Elapsed::hours(24);
    let wednesday = tuesday + Elapsed::hours(24);
    let listed = |athlete: Uuid, reason: &str| ListedItem {
        athlete_user_id: athlete,
        reason: reason.to_owned(),
        also_open: Vec::new(),
        held: None,
    };
    run_at(
        repos,
        &created,
        monday,
        RunOutcome::Posted,
        &[listed(ana, "plan_ended")],
    )
    .await;
    run_at(
        repos,
        &created,
        tuesday,
        RunOutcome::Posted,
        &[
            listed(ana, "nothing_received"),
            listed(ben, "planned_sessions_missed"),
        ],
    )
    .await;
    run_at(repos, &created, wednesday, RunOutcome::Empty, &[]).await;
    repos
        .routine_runs
        .mark_listed_acted(
            tenant,
            coach,
            ben,
            tuesday - Elapsed::hours(1),
            "treated",
            wednesday,
        )
        .await
        .unwrap();

    // The window opens after Monday's run: an instant is not after itself.
    let runs = repos
        .routine_runs
        .runs_since(tenant, created.id, monday, 10)
        .await
        .unwrap();
    let ran: Vec<(Timestamp, RunOutcome)> = runs
        .iter()
        .map(|read| (read.run.ran_at, read.run.outcome))
        .collect();
    assert_eq!(
        ran,
        [
            (wednesday, RunOutcome::Empty),
            (tuesday, RunOutcome::Posted)
        ],
        "bug: the window does not hold exactly the runs after `since`, newest first"
    );
    assert!(
        runs[0].items.is_empty(),
        "bug: a run that listed nobody reads back with someone"
    );
    let mut on_tuesday: Vec<(Uuid, &str, bool)> = runs[1]
        .items
        .iter()
        .map(|item| (item.athlete_user_id, item.reason.as_str(), item.acted))
        .collect();
    on_tuesday.sort_unstable_by_key(|(_, reason, _)| *reason);
    assert_eq!(
        on_tuesday,
        [
            (ana, "nothing_received", false),
            (ben, "planned_sessions_missed", true)
        ],
        "bug: a run does not read back the athletes it listed, their reason and whether each \
         was acted on"
    );
    assert!(
        runs[1].items.iter().all(|item| item.listed_at == tuesday),
        "bug: an item does not read back when it was listed"
    );

    let capped = repos
        .routine_runs
        .runs_since(tenant, created.id, monday - Elapsed::hours(1), 2)
        .await
        .unwrap();
    assert_eq!(
        capped
            .iter()
            .map(|read| read.run.ran_at)
            .collect::<Vec<_>>(),
        [wednesday, tuesday],
        "bug: the cap does not keep the newest runs"
    );

    let elsewhere = repos
        .routine_runs
        .runs_since(
            TenantId::generate(),
            created.id,
            monday - Elapsed::hours(1),
            10,
        )
        .await
        .unwrap();
    assert!(
        elsewhere.is_empty(),
        "bug: another tenant read this routine's runs by its id"
    );
}

/// The reasons open beside the listed one are stored on the athlete's one
/// row and read back in order; a row with none holds NULL, as every row
/// written before the column does, and reads back as none.
#[tokio::test]
async fn the_reasons_open_beside_the_listed_one_read_back_and_change_no_other_read() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let coach = fresh_user(repos).await;
    let (ana, ben) = (fresh_user(repos).await, fresh_user(repos).await);
    let tenant = TenantId::generate();
    let created = brief(repos, tenant, coach).await;
    let ran_at = Timestamp::parse_from_rfc3339("2026-12-01T12:00:00Z").unwrap();
    let items = [
        ListedItem {
            athlete_user_id: ana,
            reason: "deep_fatigue_streak".to_owned(),
            also_open: vec!["unverified_figure".to_owned(), "plan_ended".to_owned()],
            held: None,
        },
        ListedItem {
            athlete_user_id: ben,
            reason: "plan_ended".to_owned(),
            also_open: Vec::new(),
            held: Some(HeldAtListing {
                training: true,
                plan: false,
            }),
        },
    ];
    run_at(repos, &created, ran_at, RunOutcome::Posted, &items).await;

    let runs = repos
        .routine_runs
        .runs_since(tenant, created.id, ran_at - Elapsed::hours(1), 10)
        .await
        .unwrap();
    let mut read: Vec<(Uuid, &str, Vec<&str>)> = runs[0]
        .items
        .iter()
        .map(|item| {
            (
                item.athlete_user_id,
                item.reason.as_str(),
                item.also_open.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    read.sort_unstable_by_key(|(_, reason, _)| *reason);
    assert_eq!(
        read,
        [
            (
                ana,
                "deep_fatigue_streak",
                vec!["unverified_figure", "plan_ended"]
            ),
            (ben, "plan_ended", Vec::new()),
        ],
        "bug: the reasons open beside the listed one do not read back in order, or a row with \
         none reads back with some"
    );
    assert_eq!(
        runs[0].run.items, 2,
        "bug: the run counts reasons, not the athletes it listed"
    );
    let mut held: Vec<(Uuid, Option<HeldAtListing>)> = runs[0]
        .items
        .iter()
        .map(|item| (item.athlete_user_id, item.held))
        .collect();
    held.sort_unstable_by_key(|(_, held)| held.is_some());
    assert_eq!(
        held,
        [
            (ana, None),
            (
                ben,
                Some(HeldAtListing {
                    training: true,
                    plan: false
                })
            ),
        ],
        "bug: what was held back when the brief ran does not read back, or a row that \
         recorded nothing reads back with something"
    );

    // Handled still marks the athlete's one row, under the listed reason.
    let marked = repos
        .routine_runs
        .mark_listed_acted(
            tenant,
            coach,
            ana,
            ran_at - Elapsed::hours(1),
            "treated",
            ran_at + Elapsed::hours(1),
        )
        .await
        .unwrap();
    assert_eq!(
        marked,
        ["deep_fatigue_streak"],
        "bug: Handled marks something other than the one reason the brief listed"
    );
}
