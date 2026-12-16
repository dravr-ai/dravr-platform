// ABOUTME: Every account tier is storable: all five slugs round-trip through users and subscriptions on either backend
// ABOUTME: The two tables hold a CHECK naming the tiers, so a tier the enum has and a CHECK lacks fails here
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used)]
#![allow(missing_docs)]

use dravr_tronc::dates::Timestamp;
use pierre_core::models::{Subscription, SubscriptionStatus, UserTier};
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

use crate::common::create_test_user;

#[tokio::test]
async fn every_tier_is_stored_and_read_back_as_itself() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (user_id, _) = create_test_user(&db).await.unwrap();
    let tenant_id = repos.tenants.list_for_user(user_id).await.unwrap()[0].id;

    for tier in UserTier::ALL {
        repos.users.set_tier(user_id, tier.clone()).await.unwrap();
        let user = repos.users.get_global(user_id).await.unwrap().unwrap();
        assert_eq!(user.tier, tier, "bug: users.tier changed {tier}");

        let now = Timestamp::now();
        repos
            .subscriptions
            .upsert_subscription(&Subscription {
                id: Uuid::new_v4(),
                tenant_id,
                user_id,
                provider: "dummy".to_owned(),
                provider_customer_id: "cus_tiers".to_owned(),
                provider_subscription_id: Some("sub_tiers".to_owned()),
                status: SubscriptionStatus::Active,
                plan_tier: tier.clone(),
                current_period_start: Some(now),
                current_period_end: Some(now),
                cancel_at_period_end: false,
                canceled_at: None,
                trial_end: None,
                metadata: None,
                created_at: now,
                updated_at: now,
                last_event_at: Some(now),
            })
            .await
            .unwrap()
            .expect("the write is applied");
        let stored = repos
            .subscriptions
            .get_subscription_by_user(user_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.plan_tier, tier,
            "bug: subscriptions.plan_tier changed {tier}"
        );
    }
}
