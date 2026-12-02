// ABOUTME: The Garmin push inbox as Cloud Tasks drives it: a parked batch claimed by id once, an overdue listing, an enqueue count
// ABOUTME: Pins that a held, settled or spent row is never claimed, and that giving up blanks the payload

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pierre_database::repositories::{GarminPushInboxRow, JobLease, INBOX_FAILED, INBOX_PENDING};
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

const NOW_MS: i64 = 1_764_000_000_000;
const LEASE_MS: i64 = 600_000;
const MAX_ATTEMPTS: i64 = 8;

/// A batch the route parked at `received_at_ms`: due then, unclaimed.
fn parked(received_at_ms: i64) -> GarminPushInboxRow {
    GarminPushInboxRow {
        id: Uuid::new_v4().to_string(),
        summary_type: "activities".to_owned(),
        received_at_ms,
        payload: r#"{"activities":[]}"#.to_owned(),
        status: INBOX_PENDING.to_owned(),
        attempts: 0,
        last_error: None,
        processed_at_ms: None,
        leased_until_ms: received_at_ms,
        lease_token: None,
        enqueue_seq: 0,
    }
}

#[tokio::test]
async fn a_parked_batch_is_claimed_by_its_delivery_once() {
    let db = create_test_db().await.unwrap();
    let inbox = &db.repositories().garmin_push_inbox;
    let row = parked(NOW_MS);
    inbox.record_push(&row).await.unwrap();

    let claimed = inbox
        .claim_push(&row.id, NOW_MS, LEASE_MS, MAX_ATTEMPTS)
        .await
        .unwrap()
        .expect("bug: a parked batch is not claimed by its delivery");
    assert_eq!(claimed.attempts, 1, "bug: the claim does not count its run");
    assert_eq!(
        claimed.leased_until_ms,
        NOW_MS + LEASE_MS,
        "bug: the claim does not lease the batch for the lease window"
    );
    assert!(
        claimed.lease_token.is_some(),
        "bug: the claim mints no token"
    );
    assert_eq!(
        claimed.enqueue_seq, 0,
        "bug: a claim changes the enqueue count"
    );
    assert!(
        inbox
            .claim_push(&row.id, NOW_MS + 1, LEASE_MS, MAX_ATTEMPTS)
            .await
            .unwrap()
            .is_none(),
        "bug: a batch a live run holds is claimed again"
    );

    let lease = JobLease {
        id: row.id.clone(),
        token: claimed.lease_token.unwrap(),
    };
    assert!(
        inbox.finish_push(&lease, NOW_MS + 2, None).await.unwrap(),
        "bug: the lease holder cannot settle its batch"
    );
    assert!(
        inbox
            .claim_push(&row.id, NOW_MS + LEASE_MS + 1, LEASE_MS, MAX_ATTEMPTS)
            .await
            .unwrap()
            .is_none(),
        "bug: a settled batch is claimed again"
    );
    assert_eq!(
        inbox.bump_push_enqueue(&row.id).await.unwrap(),
        None,
        "bug: a settled batch is enqueued again"
    );
}

#[tokio::test]
async fn a_batch_whose_runs_are_spent_is_not_claimed() {
    let db = create_test_db().await.unwrap();
    let inbox = &db.repositories().garmin_push_inbox;
    let mut row = parked(NOW_MS);
    row.attempts = MAX_ATTEMPTS;
    inbox.record_push(&row).await.unwrap();
    assert!(
        inbox
            .claim_push(&row.id, NOW_MS, LEASE_MS, MAX_ATTEMPTS)
            .await
            .unwrap()
            .is_none(),
        "bug: a batch past its attempts is run again"
    );
}

#[tokio::test]
async fn the_sweep_lists_only_overdue_batches_and_gives_up_on_one_past_its_enqueues() {
    let db = create_test_db().await.unwrap();
    let inbox = &db.repositories().garmin_push_inbox;
    let late = parked(NOW_MS - 600_000);
    let fresh = parked(NOW_MS - 1_000);
    let mut spent = parked(NOW_MS - 600_000);
    spent.attempts = MAX_ATTEMPTS;
    for row in [&late, &fresh, &spent] {
        inbox.record_push(row).await.unwrap();
    }

    let overdue = inbox
        .list_overdue_pushes(NOW_MS - 300_000, MAX_ATTEMPTS, 10)
        .await
        .unwrap();
    assert_eq!(
        overdue,
        vec![late.id.clone()],
        "bug: the sweep takes a batch inside the grace, or one whose runs are spent"
    );

    assert_eq!(
        inbox.bump_push_enqueue(&late.id).await.unwrap(),
        Some(1),
        "bug: the first enqueue is not counted as one"
    );
    assert_eq!(
        inbox.bump_push_enqueue(&late.id).await.unwrap(),
        Some(2),
        "bug: each enqueue is not counted"
    );
    assert_eq!(
        inbox.get_push(&late.id).await.unwrap().unwrap().enqueue_seq,
        2,
        "bug: the count is not kept on the row"
    );

    assert!(
        inbox
            .give_up_unclaimable_push(&late.id, "never claimed", NOW_MS)
            .await
            .unwrap(),
        "bug: an unclaimed overdue batch is not given up on"
    );
    let failed = inbox.get_push(&late.id).await.unwrap().unwrap();
    assert_eq!(
        failed.status, INBOX_FAILED,
        "bug: the batch is not given up on"
    );
    assert!(
        failed.payload.is_empty(),
        "bug: a given-up batch keeps the athlete's data"
    );
    assert_eq!(
        failed.last_error.as_deref(),
        Some("never claimed"),
        "bug: the given-up batch does not record why"
    );
    assert!(
        !inbox
            .give_up_unclaimable_push(&late.id, "again", NOW_MS)
            .await
            .unwrap(),
        "bug: a settled batch is given up on twice"
    );
}
