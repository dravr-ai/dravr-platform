// ABOUTME: Round-trip test for the SubscriptionsRepository (Phase 5 billing foundation)
// ABOUTME: Asserts upsert + read-back across every lookup method on the SQLite backend
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::items_after_statements
)]

use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::{Subscription, SubscriptionStatus, TenantId, UserTier};
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

const TEST_PROVIDER: &str = "dummy";

fn sample_subscription() -> Subscription {
    Subscription {
        id: Uuid::new_v4(),
        tenant_id: TenantId::generate(),
        user_id: Uuid::new_v4(),
        provider: TEST_PROVIDER.to_owned(),
        provider_customer_id: format!("cus_test_{}", Uuid::new_v4().simple()),
        provider_subscription_id: Some(format!("sub_test_{}", Uuid::new_v4().simple())),
        status: SubscriptionStatus::Active,
        plan_tier: UserTier::Professional,
        current_period_start: Some(Timestamp::parse_from_rfc3339("2026-04-01T00:00:00Z").unwrap()),
        current_period_end: Some(Timestamp::parse_from_rfc3339("2026-05-01T00:00:00Z").unwrap()),
        cancel_at_period_end: false,
        canceled_at: None,
        trial_end: None,
        metadata: Some(serde_json::json!({"source": "checkout"})),
        created_at: Timestamp::parse_from_rfc3339("2026-04-01T00:00:00Z").unwrap(),
        updated_at: Timestamp::parse_from_rfc3339("2026-04-01T00:00:00Z").unwrap(),
        last_event_at: None,
    }
}

#[tokio::test]
async fn upsert_subscription_inserts_then_reads_back_via_every_lookup() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let sub = sample_subscription();

    let inserted = repos
        .subscriptions
        .upsert_subscription(&sub)
        .await
        .unwrap()
        .expect("the write is applied");
    assert_eq!(inserted.id, sub.id);
    assert_eq!(inserted.provider, TEST_PROVIDER);
    assert_eq!(inserted.provider_customer_id, sub.provider_customer_id);
    assert_eq!(inserted.status, SubscriptionStatus::Active);
    assert_eq!(inserted.plan_tier, UserTier::Professional);
    assert!(inserted.is_entitled());
    // The row is re-read after the write, so every typed column must survive
    // its storage round trip on this backend: the timestamps, the boolean and
    // the metadata JSON blob (TEXT on SQLite, jsonb on Postgres) compared as a
    // value, since the stored rendering is the repository's, not the caller's.
    assert_eq!(inserted.current_period_start, sub.current_period_start);
    assert_eq!(inserted.current_period_end, sub.current_period_end);
    assert_eq!(inserted.created_at, sub.created_at);
    assert_eq!(inserted.updated_at, sub.updated_at);
    assert!(!inserted.cancel_at_period_end);
    assert_eq!(
        inserted.metadata,
        Some(serde_json::json!({"source": "checkout"}))
    );

    let by_user = repos
        .subscriptions
        .get_subscription_by_user(sub.user_id)
        .await
        .unwrap()
        .expect("by-user lookup should hit");
    assert_eq!(by_user.id, sub.id);

    let by_provider_sub = repos
        .subscriptions
        .get_subscription_by_provider_subscription_id(
            TEST_PROVIDER,
            sub.provider_subscription_id.as_deref().unwrap(),
        )
        .await
        .unwrap()
        .expect("by-provider-subscription-id lookup should hit");
    assert_eq!(by_provider_sub.id, sub.id);

    let by_provider_cus = repos
        .subscriptions
        .get_subscription_by_provider_customer_id(TEST_PROVIDER, &sub.provider_customer_id)
        .await
        .unwrap()
        .expect("by-provider-customer-id lookup should hit");
    assert_eq!(by_provider_cus.id, sub.id);
}

#[tokio::test]
async fn upsert_subscription_updates_existing_row_on_status_change() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let mut sub = sample_subscription();
    repos.subscriptions.upsert_subscription(&sub).await.unwrap();

    sub.status = SubscriptionStatus::PastDue;
    sub.tenant_id = TenantId::generate();
    sub.updated_at = Timestamp::parse_from_rfc3339("2026-04-15T12:00:00Z").unwrap();
    let updated = repos
        .subscriptions
        .upsert_subscription(&sub)
        .await
        .unwrap()
        .expect("the write is applied");
    assert_eq!(updated.status, SubscriptionStatus::PastDue);
    assert!(!updated.is_entitled());
    assert_eq!(
        updated.tenant_id, sub.tenant_id,
        "bug: a plan bought for another tenant still moves the plan of the first"
    );

    // One row regardless of upsert count: the second upsert updated it in place.
    assert_eq!(updated.id, sub.id);
    let stored = repos
        .subscriptions
        .get_subscription_by_user(sub.user_id)
        .await
        .unwrap()
        .expect("the subscription reads back by its user");
    assert_eq!(stored.id, sub.id);
    assert_eq!(stored.status, SubscriptionStatus::PastDue);
}

// carnet#993: the time guard alone, on a row that was never canceled. The
// late write is a fraction of a second before the applied one and on the
// other side of a month boundary, so the stored times must compare in time
// order (on SQLite, as text) for it to be refused.
#[tokio::test]
async fn an_older_provider_event_never_overwrites_a_newer_one() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let applied_at = Timestamp::parse_from_rfc3339("2026-10-01T00:00:00Z").unwrap();
    let mut sub = sample_subscription();
    sub.last_event_at = Some(applied_at);
    repos
        .subscriptions
        .upsert_subscription(&sub)
        .await
        .unwrap()
        .expect("the first event is applied");

    let mut late = sub.clone();
    late.status = SubscriptionStatus::PastDue;
    late.last_event_at = Some(applied_at - Elapsed::milliseconds(1));
    let refused = repos
        .subscriptions
        .upsert_subscription(&late)
        .await
        .unwrap();
    assert!(
        refused.is_none(),
        "an older event is superseded: {refused:?}"
    );
    let stored = repos
        .subscriptions
        .get_subscription_by_user(sub.user_id)
        .await
        .unwrap()
        .expect("the subscription reads back by its user");
    assert_eq!(stored.status, SubscriptionStatus::Active);
    assert_eq!(stored.last_event_at, Some(applied_at));

    let mut newer = sub.clone();
    newer.status = SubscriptionStatus::PastDue;
    newer.last_event_at = Some(applied_at + Elapsed::seconds(1));
    let written = repos
        .subscriptions
        .upsert_subscription(&newer)
        .await
        .unwrap()
        .expect("a newer event is applied");
    assert_eq!(written.status, SubscriptionStatus::PastDue);
    assert_eq!(written.last_event_at, newer.last_event_at);
}

#[tokio::test]
async fn billing_event_idempotency_is_keyed_per_provider() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    assert!(!repos
        .subscriptions
        .is_billing_event_processed(TEST_PROVIDER, "evt_1")
        .await
        .unwrap());

    repos
        .subscriptions
        .mark_billing_event_processed(TEST_PROVIDER, "evt_1", "subscription.upserted")
        .await
        .unwrap();

    assert!(repos
        .subscriptions
        .is_billing_event_processed(TEST_PROVIDER, "evt_1")
        .await
        .unwrap());

    // The same event_id under a different provider is a different row.
    assert!(!repos
        .subscriptions
        .is_billing_event_processed("other_provider", "evt_1")
        .await
        .unwrap());

    // Re-marking the same (provider, event_id) is a no-op (idempotent).
    repos
        .subscriptions
        .mark_billing_event_processed(TEST_PROVIDER, "evt_1", "subscription.upserted")
        .await
        .unwrap();
}
