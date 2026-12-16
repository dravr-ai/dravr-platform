// ABOUTME: Covers the per-user billing lock under contention: one holder per user, and no burst of holders that stops the pool
// ABOUTME: Runs on SQLite and PostgreSQL alike; the pool each held lock pins a connection of exists on PostgreSQL
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;
use std::time::Duration;

use pierre_database::repositories::SubscriptionsRepository;
use pierre_test_support::db::create_concurrent_test_db;
use tokio::task::JoinSet;
use tokio::time;
use uuid::Uuid;

/// More users at once than any test pool has connections.
const USERS: usize = 24;

/// A burst of renewals: each event holds its own user's lock, calls the
/// provider, then reads and writes rows. On PostgreSQL every held lock pins a
/// connection, so holders that filled the pool would all wait for one more.
#[tokio::test]
async fn a_burst_of_billing_locks_leaves_connections_to_work_with() {
    let db = create_concurrent_test_db().await.unwrap();
    let subscriptions: Arc<dyn SubscriptionsRepository> =
        Arc::clone(&db.repositories().subscriptions);
    let mut burst = JoinSet::new();
    for _ in 0..USERS {
        let subscriptions = Arc::clone(&subscriptions);
        burst.spawn(async move {
            let user_id = Uuid::new_v4();
            let _guard = subscriptions.lock_billing(user_id).await?;
            // The call to the provider, long enough for the burst to pile up.
            time::sleep(Duration::from_millis(100)).await;
            subscriptions.get_subscription_by_user(user_id).await
        });
    }
    let served = time::timeout(Duration::from_secs(15), async {
        let mut served = 0;
        while let Some(read) = burst.join_next().await {
            assert!(
                read.unwrap().unwrap().is_none(),
                "bug: a new user has a subscription"
            );
            served += 1;
        }
        served
    })
    .await
    .expect("bug: every connection is held by a lock whose holder waits for another one");
    assert_eq!(served, USERS);
}

#[tokio::test]
async fn one_users_billing_has_one_holder() {
    let db = create_concurrent_test_db().await.unwrap();
    let subscriptions: Arc<dyn SubscriptionsRepository> =
        Arc::clone(&db.repositories().subscriptions);
    let user_id = Uuid::new_v4();
    let first = subscriptions.lock_billing(user_id).await.unwrap();
    let mut waiter = {
        let subscriptions = Arc::clone(&subscriptions);
        tokio::spawn(async move { subscriptions.lock_billing(user_id).await.map(drop) })
    };
    assert!(
        time::timeout(Duration::from_millis(200), &mut waiter)
            .await
            .is_err(),
        "bug: two changes to one user's billing ran at once"
    );
    drop(first);
    time::timeout(Duration::from_secs(10), waiter)
        .await
        .expect("bug: a dropped lock was not released")
        .unwrap()
        .unwrap();
}
