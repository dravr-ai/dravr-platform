// ABOUTME: Routine rows a newer binary wrote: left out of this binary's reads, never failing the tenant's other routines
// ABOUTME: Pins that a rollback keeps a tenant's check-in firing beside a kind, scope or trigger it does not know

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! ADR-036: a rollback, or a rolling deploy, leaves an older binary reading
//! rows a newer one wrote.
//!
//! The routines table is shared by every binary that is live, so a row of a
//! kind, scope or trigger this binary has no name for can sit beside the
//! tenant's check-in. These tests write such rows as a newer binary would, by
//! SQL, and pin that the tenant's own routines are still read, scheduled and
//! fired, and that the unknown rows read as absent rather than as an error.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{CheckInCadence, RoutineKind, TenantId};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::services::routine_engine::WakeOutcome;
use pierre_mcp_server::services::routine_waker::Wake;
use uuid::Uuid;

use crate::check_in_post_test::{asked_for, at, athlete, fixture, Fixture};
use crate::messaging_fixtures::seed_user;
use crate::recording_post::RecordingPost;

/// What a newer binary stored in the three columns this one reads first.
#[derive(Clone, Copy)]
struct Spelling {
    kind: &'static str,
    scope: &'static str,
    trigger_kind: &'static str,
}

/// Write an active routine row for `owner` in `tenant_id` by SQL, as a newer
/// binary would, with an hour and days this binary would otherwise schedule.
async fn newer_row(fx: &Fixture, tenant_id: TenantId, owner: Uuid, spelling: Spelling) -> Uuid {
    const SQL: &str = "INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, \
                       scope_ref, trigger_kind, days_mask, local_hour, prompt, state, \
                       created_at_ms, updated_at_ms) \
                       VALUES ($1, $2, $3, $4, $5, 'ref', $6, 127, 8, 'a prompt', 'active', $7, $7)";
    let id = Uuid::new_v4();
    // After the check-in, so the list read reaches it past the known row too.
    let created = (Timestamp::now() + Elapsed::minutes(1)).epoch_millis();
    match fx.resources.agent.database.backend() {
        DatabaseBackend::SQLite(inner) => {
            sqlx::query(SQL)
                .bind(id.to_string())
                .bind(tenant_id.to_string())
                .bind(owner.to_string())
                .bind(spelling.kind)
                .bind(spelling.scope)
                .bind(spelling.trigger_kind)
                .bind(created)
                .execute(inner.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => {
            sqlx::query(SQL)
                .bind(id)
                .bind(tenant_id.as_uuid())
                .bind(owner)
                .bind(spelling.kind)
                .bind(spelling.scope)
                .bind(spelling.trigger_kind)
                .bind(created)
                .execute(inner.pool())
                .await
                .unwrap();
        }
    }
    id
}

/// A tenant after a rollback: one athlete's daily check-in, and three rows a
/// newer binary wrote, each unknown by one column only.
struct RolledBack {
    tenant_id: TenantId,
    athlete: Uuid,
    /// A second user, owning the event-triggered row written in this tenant.
    other: Uuid,
    /// kind `custom`.
    custom: Uuid,
    /// scope `group`, of a kind this binary knows.
    group_scoped: Uuid,
    /// `trigger_kind` `event`, of a kind and scope this binary knows.
    event_triggered: Uuid,
}

impl RolledBack {
    fn unknown(&self) -> [(&'static str, Uuid); 3] {
        [
            ("kind custom", self.custom),
            ("scope group", self.group_scoped),
            ("trigger_kind event", self.event_triggered),
        ]
    }
}

async fn rolled_back(fx: &Fixture) -> RolledBack {
    let (athlete_id, tenant_id) = athlete(fx, Some(CheckInCadence::Daily), None).await;
    let (other, _) = seed_user(&fx.resources.agent.database).await;
    let custom = newer_row(
        fx,
        tenant_id,
        athlete_id,
        Spelling {
            kind: "custom",
            scope: "me",
            trigger_kind: "schedule",
        },
    )
    .await;
    let group_scoped = newer_row(
        fx,
        tenant_id,
        athlete_id,
        Spelling {
            kind: "morning_brief",
            scope: "group",
            trigger_kind: "schedule",
        },
    )
    .await;
    let event_triggered = newer_row(
        fx,
        tenant_id,
        other,
        Spelling {
            kind: "check_in",
            scope: "me",
            trigger_kind: "event",
        },
    )
    .await;
    RolledBack {
        tenant_id,
        athlete: athlete_id,
        other,
        custom,
        group_scoped,
        event_triggered,
    }
}

/// One row of a newer kind does not fail the whole tenant's read: the list
/// read returns the tenant's check-in and leaves the three unknown rows out.
#[tokio::test]
async fn the_list_read_returns_the_known_routine_and_leaves_unknown_rows_out() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let tenant = rolled_back(&fx).await;

    let routines = fx
        .resources
        .common
        .repos
        .routines
        .active_routines(tenant.tenant_id)
        .await
        .expect("bug: a row this binary does not know failed the tenant's whole read");

    assert_eq!(
        routines.len(),
        1,
        "bug: the read returned something other than the tenant's one known routine: {routines:?}"
    );
    assert_eq!(
        (routines[0].owner_user_id, routines[0].kind),
        (tenant.athlete, RoutineKind::CheckIn),
        "bug: the routine the read kept is not the athlete's check-in"
    );
    for (what, id) in tenant.unknown() {
        assert!(
            routines.iter().all(|routine| routine.id != id),
            "bug: the row with {what} was returned as a routine this binary reads"
        );
    }
}

/// A read of one unknown row answers as a missing row does, by id and by its
/// owner's built-in kind; the known routine beside it still reads.
#[tokio::test]
async fn a_read_of_one_unknown_row_is_none() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let tenant = rolled_back(&fx).await;
    let routines = &fx.resources.common.repos.routines;

    for (what, id) in tenant.unknown() {
        let read = routines
            .routine(tenant.tenant_id, id)
            .await
            .unwrap_or_else(|e| panic!("bug: reading the row with {what} by id failed: {e}"));
        assert_eq!(
            read, None,
            "bug: the row with {what} read by id as a routine this binary knows"
        );
    }
    let group_scoped = routines
        .builtin_routine(tenant.tenant_id, tenant.athlete, RoutineKind::MorningBrief)
        .await
        .expect("bug: reading a built-in routine of an unknown scope failed");
    assert_eq!(
        group_scoped, None,
        "bug: a brief with scope group read as the owner's built-in brief"
    );
    let event_triggered = routines
        .builtin_routine(tenant.tenant_id, tenant.other, RoutineKind::CheckIn)
        .await
        .expect("bug: reading a built-in routine of an unknown trigger failed");
    assert_eq!(
        event_triggered, None,
        "bug: a check-in on an event trigger read as the owner's built-in check-in"
    );

    let check_in = routines
        .builtin_routine(tenant.tenant_id, tenant.athlete, RoutineKind::CheckIn)
        .await
        .unwrap()
        .expect("bug: the athlete's own check-in stopped reading beside unknown rows");
    assert_eq!(
        routines
            .routine(tenant.tenant_id, check_in.id)
            .await
            .unwrap(),
        Some(check_in),
        "bug: the known check-in does not read back by id beside unknown rows"
    );
}

/// The reconcile still schedules and fires the tenant's check-in: only its
/// wake is queued, nothing counts as an error, and a wake that names an
/// unknown row is stale rather than a failed delivery Cloud Tasks retries.
#[tokio::test]
async fn the_reconcile_still_schedules_and_fires_the_known_routine() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let tenant = rolled_back(&fx).await;
    let check_in = fx
        .resources
        .common
        .repos
        .routines
        .builtin_routine(tenant.tenant_id, tenant.athlete, RoutineKind::CheckIn)
        .await
        .unwrap()
        .expect("bug: the athlete's check-in does not read beside unknown rows");

    let outcome = fx.engine.reconcile(at(0, 0, 0)).await.unwrap();

    assert_eq!(
        outcome.errors, 0,
        "bug: rows this binary does not know counted as reconcile errors: {outcome:?}"
    );
    assert_eq!(
        outcome.routines, 1,
        "bug: the reconcile did not read exactly the tenant's one known routine: {outcome:?}"
    );
    let routine_wakes: Vec<Wake> = fx
        .wakes
        .queued()
        .into_iter()
        .filter(|wake| matches!(wake, Wake::Routine { .. }))
        .collect();
    assert_eq!(
        routine_wakes,
        vec![Wake::routine(
            tenant.tenant_id.as_uuid(),
            check_in.id,
            at(0, 8, 0)
        )],
        "bug: the reconcile did not queue the check-in's 08:00 wake, and only that one"
    );

    let stale = fx
        .engine
        .handle(
            Wake::routine(tenant.tenant_id.as_uuid(), tenant.custom, at(0, 8, 0)),
            at(0, 8, 0),
        )
        .await
        .expect("bug: a wake naming an unknown row failed its delivery");
    assert_eq!(
        stale,
        WakeOutcome::Stale,
        "bug: a wake naming a row this binary does not know did something"
    );

    let delivered = fx.run_to(at(0, 9, 0)).await;
    assert!(
        matches!(delivered.as_slice(), [(_, WakeOutcome::Posted(_))]),
        "bug: the check-in did not post at its slot beside unknown rows: {delivered:?}"
    );
    assert_eq!(
        asked_for(&fx, tenant.athlete).len(),
        1,
        "bug: the athlete was not checked in on exactly once"
    );
    assert!(
        asked_for(&fx, tenant.other).is_empty(),
        "bug: a routine this binary does not know posted"
    );
}
