// ABOUTME: The index swap that lets a coaching group hold a routine, run over a database that already holds routines
// ABOUTME: Pins that it applies over existing rows, twice, and that one built-in per person and one per group both hold after it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1795: `20261202090000_routines_group_scope.sql`.
//!
//! The test database is already migrated, so the swap is first undone (the
//! old index back, the two new ones gone), rows of every kind a live
//! database holds are written under the old index, and the migration's own
//! statements are then run over them: the state a deploy meets.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Timestamp, Weekday};
use pierre_core::models::{
    ActivityFilter, CheckInCadence, CustomSettings, Review, RoutineKind, RoutineScope,
    RoutineTrigger, Schedule, TenantId, Weekdays, BASELINE_NUDGE_HOUR, GROUP_DIGEST_HOUR,
    MAX_ACTIVE_CUSTOM_ROUTINES, MORNING_BRIEF_HOUR,
};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::{NewBuiltinRoutine, NewCustomRoutine, NewGroupRoutine};
use uuid::Uuid;

use crate::db_fixtures::{create_test_db, seed_user};

/// The migration as each backend applies it.
const SQLITE_MIGRATION: &str =
    include_str!("../../../../migrations/20261202090000_routines_group_scope.sql");
#[cfg(feature = "postgresql")]
const POSTGRES_MIGRATION: &str =
    include_str!("../../../../migrations_pg/20261202090000_routines_group_scope.sql");

/// The schema as it stood before the migration.
const UNDO: [&str; 3] = [
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_routines_builtin_per_owner \
     ON routines (tenant_id, owner_user_id, kind) WHERE kind <> 'custom'",
    "DROP INDEX IF EXISTS idx_routines_builtin_per_person",
    "DROP INDEX IF EXISTS idx_routines_builtin_per_group",
];

/// A second check-in for the owner of the rows already there, inserted with
/// no conflict clause: only a unique index can refuse it.
const SQLITE_SECOND_CHECK_IN: &str =
    "INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, trigger_kind, state, \
     created_at_ms, updated_at_ms) \
     SELECT 'second-check-in', tenant_id, owner_user_id, 'check_in', 'me', 'schedule', 'active', \
     0, 0 FROM routines WHERE kind = 'check_in'";
#[cfg(feature = "postgresql")]
const POSTGRES_SECOND_CHECK_IN: &str =
    "INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, trigger_kind, state, \
     created_at_ms, updated_at_ms) \
     SELECT gen_random_uuid(), tenant_id, owner_user_id, 'check_in', 'me', 'schedule', 'active', \
     0, 0 FROM routines WHERE kind = 'check_in'";

/// The statements of a migration file: its text without comment lines, split
/// at each `;`.
fn statements(migration: &str) -> Vec<String> {
    let sql: String = migration
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    sql.split(';')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .map(str::to_owned)
        .collect()
}

async fn execute(db: &Database, statement: &str) -> Result<(), sqlx::Error> {
    match db.backend() {
        DatabaseBackend::SQLite(inner) => {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(inner.pool())
                .await?;
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(inner.pool())
                .await?;
        }
    }
    Ok(())
}

/// Run the migration's own statements, as this backend's file holds them.
async fn migrate(db: &Database) {
    let migration = match db.backend() {
        DatabaseBackend::SQLite(_) => SQLITE_MIGRATION,
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(_) => POSTGRES_MIGRATION,
    };
    let statements = statements(migration);
    assert_eq!(
        statements.len(),
        3,
        "bug: the migration is no longer two creations and one drop: {statements:?}"
    );
    for statement in statements {
        execute(db, &statement)
            .await
            .unwrap_or_else(|e| panic!("bug: the migration failed over existing rows: {e}"));
    }
}

/// The names of the unique indexes that keep a built-in to one row.
async fn builtin_indexes(db: &Database) -> Vec<String> {
    let mut names: Vec<String> = match db.backend() {
        DatabaseBackend::SQLite(inner) => sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index' \
             AND name LIKE 'idx_routines_builtin_per_%'",
        )
        .fetch_all(inner.pool())
        .await
        .unwrap(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => sqlx::query_scalar(
            "SELECT indexname::text FROM pg_indexes WHERE schemaname = current_schema() \
             AND indexname LIKE 'idx_routines_builtin_per_%'",
        )
        .fetch_all(inner.pool())
        .await
        .unwrap(),
    };
    names.sort();
    names
}

fn daily_at(hour: u32) -> Schedule {
    Schedule::try_new(Weekdays::EVERY_DAY, hour).unwrap()
}

fn builtin(tenant_id: TenantId, owner: Uuid, kind: RoutineKind) -> NewBuiltinRoutine {
    let (scope, trigger) = match kind {
        RoutineKind::MorningBrief => (
            RoutineScope::Roster,
            RoutineTrigger::Schedule(daily_at(MORNING_BRIEF_HOUR)),
        ),
        RoutineKind::ActivityLanded => (
            RoutineScope::Me,
            RoutineTrigger::ActivityLanded(ActivityFilter::default()),
        ),
        _ => (
            RoutineScope::Me,
            RoutineTrigger::Schedule(daily_at(BASELINE_NUDGE_HOUR)),
        ),
    };
    NewBuiltinRoutine {
        tenant_id,
        owner,
        kind,
        scope,
        trigger,
        at: Timestamp::now(),
    }
}

fn digest_of(tenant_id: TenantId, owner: Uuid, group: Uuid) -> NewGroupRoutine {
    NewGroupRoutine {
        tenant_id,
        owner,
        kind: RoutineKind::GroupDigest,
        group,
        schedule: Schedule::try_new(Weekdays::of(&[Weekday::Mon]), GROUP_DIGEST_HOUR).unwrap(),
        at: Timestamp::now(),
    }
}

/// A database that already holds a check-in, a brief, a landing reaction, an
/// unusual-break routine and two custom routines for one owner takes the
/// swap, twice, and keeps every row; afterwards a second built-in of one
/// kind for that person is still refused, and each of the owner's groups
/// holds one digest routine.
#[tokio::test]
async fn the_index_swap_applies_over_existing_rows_and_keeps_one_built_in_per_person() {
    let db = create_test_db().await;
    let repos = db.repositories();
    let (owner, tenant_id) = seed_user(&db).await;
    for statement in UNDO {
        execute(&db, statement).await.unwrap();
    }
    assert_eq!(
        builtin_indexes(&db).await,
        ["idx_routines_builtin_per_owner"],
        "the schema before the migration"
    );

    // Rows as a live database holds them, written under the old index.
    repos
        .check_in_preferences
        .set_check_in_cadence(tenant_id, owner, CheckInCadence::Daily, Timestamp::now())
        .await
        .unwrap();
    let kinds = [
        RoutineKind::MorningBrief,
        RoutineKind::ActivityLanded,
        RoutineKind::BaselineNudge,
    ];
    for kind in kinds {
        assert!(
            repos
                .routines
                .ensure_builtin_routine(&builtin(tenant_id, owner, kind))
                .await
                .unwrap(),
            "a first {kind} row"
        );
    }
    let settings = CustomSettings {
        title: "Legs check".to_owned(),
        asks: false,
        push: true,
        on: None,
        review: Review::default(),
    };
    for _ in 0..2 {
        repos
            .routines
            .create_custom_routine(
                &NewCustomRoutine {
                    tenant_id,
                    owner,
                    scope: RoutineScope::Me,
                    subject: None,
                    trigger: RoutineTrigger::Schedule(daily_at(7)),
                    instruction: "Ask me how my legs feel this morning.",
                    settings: &settings,
                    first_slot: None,
                    at: Timestamp::now(),
                },
                MAX_ACTIVE_CUSTOM_ROUTINES,
            )
            .await
            .unwrap();
    }
    let before = repos.routines.routines_of(tenant_id, owner).await.unwrap();
    assert_eq!(before.len(), 6, "six rows before the migration: {before:?}");

    migrate(&db).await;
    // Applied twice: a database that drifted, or a retried deploy.
    migrate(&db).await;

    assert_eq!(
        builtin_indexes(&db).await,
        [
            "idx_routines_builtin_per_group",
            "idx_routines_builtin_per_person"
        ],
        "bug: the migration left the old index, or did not create both new ones"
    );
    let after = repos.routines.routines_of(tenant_id, owner).await.unwrap();
    assert_eq!(after, before, "bug: the migration changed a routine row");

    // One built-in of a kind per person, as before: the generic ensure
    // creates nothing, and a plain insert is refused by the index itself.
    for kind in kinds {
        assert!(
            !repos
                .routines
                .ensure_builtin_routine(&builtin(tenant_id, owner, kind))
                .await
                .unwrap(),
            "bug: a second {kind} row was created for one person"
        );
    }
    repos
        .check_in_preferences
        .set_check_in_cadence(tenant_id, owner, CheckInCadence::Weekly, Timestamp::now())
        .await
        .expect("bug: a cadence write failed on the new indexes");
    let duplicate = match db.backend() {
        DatabaseBackend::SQLite(_) => SQLITE_SECOND_CHECK_IN,
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(_) => POSTGRES_SECOND_CHECK_IN,
    };
    assert!(
        execute(&db, duplicate).await.is_err(),
        "bug: nothing refuses a second check-in for one person after the swap"
    );

    // One digest per group, however many groups one owner has.
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    let created = [
        repos
            .routines
            .ensure_group_routine(&digest_of(tenant_id, owner, first))
            .await
            .unwrap(),
        repos
            .routines
            .ensure_group_routine(&digest_of(tenant_id, owner, second))
            .await
            .unwrap(),
        repos
            .routines
            .ensure_group_routine(&digest_of(tenant_id, owner, first))
            .await
            .unwrap(),
    ];
    assert_eq!(
        created,
        [true, true, false],
        "bug: an owner's second group got no digest routine, or one group got two"
    );
    let digests = repos
        .routines
        .group_routines(tenant_id, RoutineKind::GroupDigest)
        .await
        .unwrap();
    let mut held: Vec<_> = digests.iter().filter_map(|routine| routine.group).collect();
    held.sort_unstable();
    let mut groups = [first, second];
    groups.sort_unstable();
    assert_eq!(
        held, groups,
        "bug: the groups' digest routines do not read back, one each"
    );
    // Neither is among what its owner is shown.
    assert!(
        digests.iter().all(|row| !row.kind.listed_to_owner()),
        "bug: a group's digest routine is listed to its owner"
    );
}
