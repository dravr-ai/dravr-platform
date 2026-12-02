// ABOUTME: CommitmentRepository round-trip — insert dedupe, due scan, verdict + report transitions, tenant isolation
// ABOUTME: Proves the storage layer a commitment sweep depends on, including the racing-tick no-ops
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Integration tests for the athlete-commitment repository.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_core::transport::TransportPolicy;
use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::{SweptVerdict, Unfinished};
use pierre_database::RepositoryRegistry;
use pierre_memory::commitments::{Commitment, CommitmentOutcome, CommitmentStatus};

use crate::db_fixtures;
use db_fixtures::create_test_db;

/// Build an open commitment due `days_out` days from now.
fn commitment(
    tenant: &str,
    user: &str,
    sport: Option<&str>,
    target: u32,
    days_out: i64,
) -> Commitment {
    let now = Timestamp::now();
    Commitment {
        id: uuid::Uuid::new_v4().to_string(),
        tenant_id: tenant.to_owned(),
        user_id: user.to_owned(),
        agent_id: Some("marathon-coach".to_owned()),
        conversation_id: Some("conv-1".to_owned()),
        statement: "three easy runs this week".to_owned(),
        sport: sport.map(str::to_owned),
        target_sessions: target,
        window_start: now,
        window_end: now + Elapsed::days(days_out),
        status: CommitmentStatus::Open,
        outcome: None,
        completed_sessions: None,
        swept_at: None,
        reported_at: None,
        created_at: now,
        updated_at: now,
        transport_policy: TransportPolicy::AnyTransport,
        ai_consent_sources: Vec::new(),
    }
}

/// When the row says its verdict reached the athlete, in epoch seconds. Read
/// by SQL: no repository read returns a commitment once it is reported or
/// expired.
async fn reported_at(db: &Database, tenant: &str, id: &str) -> Option<i64> {
    const SQL: &str =
        "SELECT reported_at FROM athlete_commitments WHERE tenant_id = $1 AND id = $2";
    match db.backend() {
        DatabaseBackend::SQLite(inner) => sqlx::query_scalar(SQL)
            .bind(tenant)
            .bind(id)
            .fetch_one(inner.pool())
            .await
            .unwrap(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => sqlx::query_scalar(SQL)
            .bind(tenant)
            .bind(id)
            .fetch_one(inner.pool())
            .await
            .unwrap(),
    }
}

#[tokio::test]
async fn insert_round_trips_every_field() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = commitment("t1", "u1", Some("run"), 3, 7);
    assert!(repos.commitments.insert_commitment(&c).await.unwrap());

    let open = repos
        .commitments
        .list_open_commitments("t1", "u1", 10, TransportPolicy::FirstPartyOnly)
        .await
        .unwrap();
    assert_eq!(open.len(), 1);
    let got = &open[0];
    assert_eq!(got.id, c.id);
    assert_eq!(got.target_sessions, 3);
    assert_eq!(got.sport.as_deref(), Some("run"));
    assert_eq!(got.agent_id.as_deref(), Some("marathon-coach"));
    assert_eq!(got.conversation_id.as_deref(), Some("conv-1"));
    assert_eq!(got.statement, "three easy runs this week");
    assert_eq!(got.status, CommitmentStatus::Open);
    assert_eq!(got.outcome, None);
    assert_eq!(got.completed_sessions, None);
    assert_eq!(
        got.window_end.epoch_seconds(),
        c.window_end.epoch_seconds(),
        "the window survives the epoch-second round trip"
    );
}

#[tokio::test]
async fn absent_optional_fields_round_trip_as_none() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let mut c = commitment("t1", "u1", None, 2, 5);
    c.agent_id = None;
    c.conversation_id = None;
    assert!(repos.commitments.insert_commitment(&c).await.unwrap());

    let got = repos
        .commitments
        .list_open_commitments("t1", "u1", 10, TransportPolicy::FirstPartyOnly)
        .await
        .unwrap()
        .remove(0);
    // Stored as '' so the duplicate guard can compare them; they must not come
    // back as empty strings.
    assert_eq!(got.agent_id, None);
    assert_eq!(got.conversation_id, None);
    assert_eq!(got.sport, None);
}

#[tokio::test]
async fn reaffirming_the_same_promise_does_not_stack() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let first = commitment("t1", "u1", Some("run"), 3, 7);
    let mut same = first.clone();
    same.id = uuid::Uuid::new_v4().to_string();
    same.statement = "3 easy runs, this week".to_owned();

    assert!(repos.commitments.insert_commitment(&first).await.unwrap());
    assert!(
        !repos.commitments.insert_commitment(&same).await.unwrap(),
        "an identical open commitment is dropped, and says so"
    );
    assert_eq!(
        repos
            .commitments
            .list_open_commitments("t1", "u1", 10, TransportPolicy::FirstPartyOnly)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_different_target_is_a_different_promise() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let three_runs = commitment("t1", "u1", Some("run"), 3, 7);
    let two_swims = commitment("t1", "u1", Some("swim"), 2, 7);
    assert!(repos
        .commitments
        .insert_commitment(&three_runs)
        .await
        .unwrap());
    assert!(repos
        .commitments
        .insert_commitment(&two_swims)
        .await
        .unwrap());
    assert_eq!(
        repos
            .commitments
            .list_open_commitments("t1", "u1", 10, TransportPolicy::FirstPartyOnly)
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn due_scan_returns_only_closed_windows_oldest_first() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let overdue_older = commitment("t1", "u1", Some("run"), 3, -5);
    let overdue_newer = commitment("t1", "u1", Some("ride"), 2, -1);
    let still_open = commitment("t1", "u1", Some("swim"), 1, 3);
    for c in [&overdue_older, &overdue_newer, &still_open] {
        repos.commitments.insert_commitment(c).await.unwrap();
    }

    let due = repos
        .commitments
        .due_commitments_of("t1", "u1", Timestamp::now().epoch_seconds(), 50)
        .await
        .unwrap();
    assert_eq!(due.len(), 2, "a future window is not due");
    assert_eq!(due[0].id, overdue_older.id, "oldest first");
    assert_eq!(due[1].id, overdue_newer.id);
}

#[tokio::test]
async fn recording_a_verdict_moves_it_out_of_the_due_scan() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = commitment("t1", "u1", Some("run"), 3, -1);
    repos.commitments.insert_commitment(&c).await.unwrap();

    let at = Timestamp::now();
    let verdict = SweptVerdict {
        tenant_id: "t1",
        commitment_id: &c.id,
        outcome: CommitmentOutcome::Partial,
        completed_sessions: 2,
        at,
        transport_policy: TransportPolicy::AnyTransport,
        ai_consent_sources: &[],
    };
    assert!(repos
        .commitments
        .record_commitment_verdict(&verdict)
        .await
        .unwrap());

    assert_eq!(
        repos
            .commitments
            .due_commitments_of("t1", "u1", Timestamp::now().epoch_seconds(), 50)
            .await
            .unwrap(),
        []
    );

    let pending = repos
        .commitments
        .unreported_commitments_of("t1", "u1", 50)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].outcome, Some(CommitmentOutcome::Partial));
    assert_eq!(pending[0].completed_sessions, Some(2));
    assert_eq!(pending[0].status, CommitmentStatus::Labeled);
    assert_eq!(
        pending[0].swept_at.map(Timestamp::epoch_seconds),
        Some(at.epoch_seconds())
    );
}

#[tokio::test]
async fn a_racing_second_sweep_writes_nothing() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = commitment("t1", "u1", Some("run"), 3, -1);
    repos.commitments.insert_commitment(&c).await.unwrap();

    let met = SweptVerdict {
        tenant_id: "t1",
        commitment_id: &c.id,
        outcome: CommitmentOutcome::Met,
        completed_sessions: 3,
        at: Timestamp::now(),
        transport_policy: TransportPolicy::AnyTransport,
        ai_consent_sources: &[],
    };
    let missed = SweptVerdict {
        outcome: CommitmentOutcome::Missed,
        completed_sessions: 0,
        ..met
    };
    assert!(repos
        .commitments
        .record_commitment_verdict(&met)
        .await
        .unwrap());
    assert!(
        !repos
            .commitments
            .record_commitment_verdict(&missed)
            .await
            .unwrap(),
        "the status predicate makes the second write a no-op, not an overwrite"
    );

    let pending = repos
        .commitments
        .unreported_commitments_of("t1", "u1", 50)
        .await
        .unwrap();
    assert_eq!(pending[0].outcome, Some(CommitmentOutcome::Met));
    assert_eq!(pending[0].completed_sessions, Some(3));
}

#[tokio::test]
async fn reporting_is_single_shot_and_recorded() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = commitment("t1", "u1", Some("run"), 3, -1);
    repos.commitments.insert_commitment(&c).await.unwrap();
    repos
        .commitments
        .record_commitment_verdict(&SweptVerdict {
            tenant_id: "t1",
            commitment_id: &c.id,
            outcome: CommitmentOutcome::Met,
            completed_sessions: 3,
            at: Timestamp::now(),
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    assert!(
        repos
            .commitments
            .unfinished_commitments("t1", "u1")
            .await
            .unwrap()
            .labeled,
        "a labeled verdict waits for the athlete's routine"
    );
    assert_eq!(
        reported_at(&db, "t1", &c.id).await,
        None,
        "a verdict that is only labeled has reached nobody yet"
    );

    let at = Timestamp::now();
    assert!(repos
        .commitments
        .mark_commitment_reported("t1", &c.id, at)
        .await
        .unwrap());
    assert!(
        !repos
            .commitments
            .mark_commitment_reported("t1", &c.id, at)
            .await
            .unwrap(),
        "a second reporter pass over the same row delivers nothing"
    );

    assert_eq!(
        repos
            .commitments
            .unreported_commitments_of("t1", "u1", 50)
            .await
            .unwrap(),
        []
    );
    assert_eq!(
        repos
            .commitments
            .unfinished_commitments("t1", "u1")
            .await
            .unwrap(),
        Unfinished::default(),
        "a reported verdict leaves nothing for the athlete's routine to count or say"
    );
    assert_eq!(
        reported_at(&db, "t1", &c.id).await,
        Some(at.epoch_seconds()),
        "the row records when this athlete heard their verdict"
    );
}

#[tokio::test]
async fn cancelling_removes_it_from_every_scan() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = commitment("t1", "u1", Some("run"), 3, -1);
    repos.commitments.insert_commitment(&c).await.unwrap();

    assert!(repos
        .commitments
        .cancel_commitment("t1", &c.id)
        .await
        .unwrap());
    assert!(
        !repos
            .commitments
            .cancel_commitment("t1", &c.id)
            .await
            .unwrap(),
        "double-cancel returns false"
    );

    assert_eq!(
        repos
            .commitments
            .due_commitments_of("t1", "u1", Timestamp::now().epoch_seconds(), 50)
            .await
            .unwrap(),
        []
    );
    assert_eq!(
        repos
            .commitments
            .list_open_commitments("t1", "u1", 10, TransportPolicy::FirstPartyOnly)
            .await
            .unwrap(),
        []
    );
}

#[tokio::test]
async fn expiring_closes_a_verdict_that_never_landed() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = commitment("t1", "u1", Some("run"), 3, -1);
    repos.commitments.insert_commitment(&c).await.unwrap();
    repos
        .commitments
        .record_commitment_verdict(&SweptVerdict {
            tenant_id: "t1",
            commitment_id: &c.id,
            outcome: CommitmentOutcome::Missed,
            completed_sessions: 0,
            at: Timestamp::now(),
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    assert!(repos
        .commitments
        .expire_commitment("t1", &c.id)
        .await
        .unwrap());
    assert_eq!(
        repos
            .commitments
            .unreported_commitments_of("t1", "u1", 50)
            .await
            .unwrap(),
        []
    );
    assert_eq!(
        repos
            .commitments
            .unfinished_commitments("t1", "u1")
            .await
            .unwrap(),
        Unfinished::default(),
        "an expired verdict is neither waiting nor due: the athlete's routine can rest"
    );
    assert_eq!(
        reported_at(&db, "t1", &c.id).await,
        None,
        "an expired verdict never reached the athlete, so the row records no delivery"
    );
}

#[tokio::test]
async fn every_write_is_tenant_scoped() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let mine = commitment("t1", "u1", Some("run"), 3, -1);
    repos.commitments.insert_commitment(&mine).await.unwrap();

    // Another tenant knows the id but must not be able to touch the row.
    assert!(!repos
        .commitments
        .cancel_commitment("t2", &mine.id)
        .await
        .unwrap());
    assert!(!repos
        .commitments
        .expire_commitment("t2", &mine.id)
        .await
        .unwrap());
    assert!(!repos
        .commitments
        .record_commitment_verdict(&SweptVerdict {
            tenant_id: "t2",
            commitment_id: &mine.id,
            outcome: CommitmentOutcome::Missed,
            completed_sessions: 0,
            at: Timestamp::now(),
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: &[],
        })
        .await
        .unwrap());

    assert_eq!(
        repos
            .commitments
            .list_open_commitments("t2", "u1", 10, TransportPolicy::FirstPartyOnly)
            .await
            .unwrap(),
        []
    );
    assert_eq!(
        repos
            .commitments
            .list_open_commitments("t1", "u1", 10, TransportPolicy::FirstPartyOnly)
            .await
            .unwrap()
            .len(),
        1,
        "the row survived every cross-tenant attempt"
    );
}

#[tokio::test]
async fn open_list_is_scoped_to_the_athlete() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    repos
        .commitments
        .insert_commitment(&commitment("t1", "u1", Some("run"), 3, 7))
        .await
        .unwrap();
    repos
        .commitments
        .insert_commitment(&commitment("t1", "u2", Some("ride"), 2, 7))
        .await
        .unwrap();

    let mine = repos
        .commitments
        .list_open_commitments("t1", "u1", 10, TransportPolicy::FirstPartyOnly)
        .await
        .unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].sport.as_deref(), Some("run"));
}

// carnet#1157: a commitment names the consents it was recorded under, and its
// verdict adds those of the sessions it counted.
#[tokio::test]
async fn consent_sources_round_trip_and_a_verdict_adds_its_own() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let mut c = commitment("t1", "u1", Some("run"), 3, -1);
    c.ai_consent_sources = vec!["whoop".to_owned()];
    repos.commitments.insert_commitment(&c).await.unwrap();
    let due = repos
        .commitments
        .due_commitments_of("t1", "u1", Timestamp::now().epoch_seconds(), 50)
        .await
        .unwrap();
    assert_eq!(due[0].ai_consent_sources, vec!["whoop".to_owned()]);

    let garmin = vec!["garmin".to_owned()];
    assert!(repos
        .commitments
        .record_commitment_verdict(&SweptVerdict {
            tenant_id: "t1",
            commitment_id: &c.id,
            outcome: CommitmentOutcome::Met,
            completed_sessions: 3,
            at: Timestamp::now(),
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: &garmin,
        })
        .await
        .unwrap());
    let labeled = repos
        .commitments
        .unreported_commitments_of("t1", "u1", 50)
        .await
        .unwrap();
    assert_eq!(
        labeled[0].ai_consent_sources,
        vec!["garmin".to_owned(), "whoop".to_owned()]
    );
}

/// The routine engine reads one athlete at a time: their due commitments,
/// their waiting verdicts and what they have left never include another
/// athlete's, nor the same athlete's in another tenant.
#[tokio::test]
async fn one_athletes_due_commitments_never_include_anothers_or_another_tenants() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let now = Timestamp::now();
    let mine = commitment("t1", "u1", Some("run"), 3, -1);
    let theirs = commitment("t1", "u2", Some("ride"), 2, -1);
    let elsewhere = commitment("t2", "u1", Some("swim"), 1, -1);
    let later = commitment("t1", "u1", Some("ride"), 2, 7);
    for c in [&mine, &theirs, &elsewhere, &later] {
        repos.commitments.insert_commitment(c).await.unwrap();
    }

    let due = repos
        .commitments
        .due_commitments_of("t1", "u1", now.epoch_seconds(), 50)
        .await
        .unwrap();
    assert_eq!(
        due.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        [mine.id.as_str()],
        "bug: one athlete's due commitments include another's, another tenant's, or one not due"
    );
    let left = repos
        .commitments
        .unfinished_commitments("t1", "u1")
        .await
        .unwrap();
    assert_eq!(
        (
            left.next_window_end.map(Timestamp::epoch_seconds),
            left.labeled
        ),
        (Some(mine.window_end.epoch_seconds()), false),
        "bug: the earliest open window is not this athlete's own"
    );

    // Another athlete's verdict is labeled: it is not this one's to hear.
    repos
        .commitments
        .record_commitment_verdict(&SweptVerdict {
            tenant_id: "t1",
            commitment_id: &theirs.id,
            outcome: CommitmentOutcome::Met,
            completed_sessions: 2,
            at: now,
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    assert_eq!(
        repos
            .commitments
            .unreported_commitments_of("t1", "u1", 50)
            .await
            .unwrap(),
        [],
        "bug: one athlete's waiting verdicts include another's"
    );
    assert!(
        !repos
            .commitments
            .unfinished_commitments("t1", "u1")
            .await
            .unwrap()
            .labeled,
        "bug: another athlete's verdict reads as waiting for this one"
    );
    let mut athletes = repos
        .commitments
        .athletes_with_unfinished_commitments()
        .await
        .unwrap();
    athletes.sort();
    let named = |tenant: &str, user: &str| (tenant.to_owned(), user.to_owned());
    assert_eq!(
        athletes,
        [named("t1", "u1"), named("t1", "u2"), named("t2", "u1")],
        "bug: the reconcile's scan misses an athlete, or names one twice"
    );
}
