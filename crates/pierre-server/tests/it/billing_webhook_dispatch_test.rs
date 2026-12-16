// ABOUTME: Integration test for the billing webhook → DB → tier mutation pipeline
// ABOUTME: Drives dispatch_billing_event with synthetic BillingEvents (no provider HTTP layer involved)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::items_after_statements
)]

use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::Timestamp;
use pierre_core::billing::{BillingEvent, SubscriptionEventPayload};
use pierre_core::models::CoachingPersona;
use pierre_core::models::{SubscriptionStatus, Tenant, TenantId, User, UserStatus, UserTier};
use pierre_core::permissions::UserRole;
use pierre_database::backends::factory::Database;
use pierre_database::repositories::UserTierOverride;
use pierre_routes_billing::dispatch_billing_event;
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

const TEST_PROVIDER: &str = "dummy";

fn upsert_payload(
    tenant_id: TenantId,
    user_id: Uuid,
    customer_id: &str,
    subscription_id: Option<&str>,
    plan_tier: &str,
    status: &str,
) -> SubscriptionEventPayload {
    SubscriptionEventPayload {
        provider_customer_id: customer_id.to_owned(),
        provider_subscription_id: subscription_id.map(str::to_owned),
        tenant_id: tenant_id.to_string(),
        user_id: user_id.to_string(),
        plan_tier: plan_tier.to_owned(),
        status: status.to_owned(),
        current_period_start: Some(Timestamp::now()),
        current_period_end: Some(Timestamp::now() + Elapsed::days(30)),
        cancel_at_period_end: false,
        canceled_at: None,
        trial_end: None,
        metadata: None,
    }
}

async fn seed_starter_user_and_tenant(db: &Database) -> (Uuid, TenantId) {
    let repos = db.repositories();
    let user_id = Uuid::new_v4();
    let tenant_id = TenantId::generate();
    let now = Timestamp::now();

    let user = User {
        id: user_id,
        email: format!("phase5b+{user_id}@example.com"),
        display_name: Some("Phase 5B Test".to_owned()),
        password_hash: bcrypt::hash("password123", bcrypt::DEFAULT_COST).unwrap(),
        tier: UserTier::Starter,
        is_active: true,
        user_status: UserStatus::Active,
        role: UserRole::User,
        approved_by: Some(user_id),
        approved_at: Some(now),
        created_at: now,
        last_active: now,
        firebase_uid: None,
        auth_provider: String::new(),
        analytics_consent: false,
        analytics_consent_at: None,
        locale: "en".to_owned(),
        coaching_persona: CoachingPersona::Casual,
        manages_roster: false,
        timezone: None,
        theme: None,
    };
    repos.users.create(&user).await.unwrap();

    let tenant = Tenant {
        id: tenant_id,
        name: format!("Tenant {tenant_id}"),
        slug: format!("tenant-{tenant_id}"),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: user_id,
        created_at: now,
        updated_at: now,
    };
    repos.tenants.create(&tenant).await.unwrap();
    repos
        .users
        .update_tenant_id(user_id, tenant_id)
        .await
        .unwrap();

    (user_id, tenant_id)
}

#[tokio::test]
async fn subscription_upserted_flips_tier_and_plan() {
    let db = create_test_db().await.unwrap();
    let (user_id, tenant_id) = seed_starter_user_and_tenant(&db).await;
    let repos = db.repositories();

    // Sanity: user starts as Starter, tenant as starter.
    let user_before = repos.users.get_global(user_id).await.unwrap().unwrap();
    assert_eq!(user_before.tier, UserTier::Starter);
    let tenant_before = repos.tenants.get_by_id(tenant_id).await.unwrap();
    assert_eq!(tenant_before.plan, "starter");

    let customer_id = format!("cus_test_{}", Uuid::new_v4().simple());
    let subscription_id = format!("sub_test_{}", Uuid::new_v4().simple());
    let event = BillingEvent::SubscriptionUpserted(Box::new(upsert_payload(
        tenant_id,
        user_id,
        &customer_id,
        Some(&subscription_id),
        "professional",
        "active",
    )));

    let auth_repos = repos.auth_repos();
    let usage_repos = repos.usage_repos();
    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &event,
    )
    .await
    .expect("dispatch should succeed");

    let user_after = repos.users.get_global(user_id).await.unwrap().unwrap();
    assert_eq!(user_after.tier, UserTier::Professional);

    let tenant_after = repos.tenants.get_by_id(tenant_id).await.unwrap();
    assert_eq!(tenant_after.plan, "professional");

    let by_user = repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await
        .unwrap()
        .expect("subscription persisted");
    assert_eq!(by_user.status, SubscriptionStatus::Active);
    assert_eq!(by_user.plan_tier, UserTier::Professional);
    assert_eq!(by_user.provider, TEST_PROVIDER);
    assert_eq!(by_user.provider_customer_id, customer_id);
    assert_eq!(
        by_user.provider_subscription_id.as_deref(),
        Some(subscription_id.as_str())
    );

    let by_provider_sub = repos
        .subscriptions
        .get_subscription_by_provider_subscription_id(TEST_PROVIDER, &subscription_id)
        .await
        .unwrap();
    assert!(by_provider_sub.is_some());
}

#[tokio::test]
async fn subscription_canceled_downgrades_to_starter() {
    let db = create_test_db().await.unwrap();
    let (user_id, tenant_id) = seed_starter_user_and_tenant(&db).await;
    let repos = db.repositories();

    repos
        .users
        .set_tier(user_id, UserTier::Professional)
        .await
        .unwrap();
    repos
        .tenants
        .set_plan(tenant_id, "professional")
        .await
        .unwrap();

    let customer_id = format!("cus_test_{}", Uuid::new_v4().simple());
    let subscription_id = format!("sub_test_{}", Uuid::new_v4().simple());

    // Seed an active subscription so the cancel path has a row to update.
    let upsert = BillingEvent::SubscriptionUpserted(Box::new(upsert_payload(
        tenant_id,
        user_id,
        &customer_id,
        Some(&subscription_id),
        "professional",
        "active",
    )));
    let auth_repos = repos.auth_repos();
    let usage_repos = repos.usage_repos();
    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &upsert,
    )
    .await
    .unwrap();

    let cancel = BillingEvent::SubscriptionCanceled {
        provider_subscription_id: subscription_id.clone(),
        canceled_at: Some(Timestamp::now()),
    };

    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &cancel,
    )
    .await
    .expect("dispatch should succeed");

    let user_after = repos.users.get_global(user_id).await.unwrap().unwrap();
    assert_eq!(user_after.tier, UserTier::Starter);
    let tenant_after = repos.tenants.get_by_id(tenant_id).await.unwrap();
    assert_eq!(tenant_after.plan, "starter");

    let row = repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, SubscriptionStatus::Canceled);
    assert!(row.canceled_at.is_some());
}

#[tokio::test]
async fn payment_failed_flips_status_to_past_due() {
    let db = create_test_db().await.unwrap();
    let (user_id, tenant_id) = seed_starter_user_and_tenant(&db).await;
    let repos = db.repositories();

    let customer_id = format!("cus_test_{}", Uuid::new_v4().simple());
    let subscription_id = format!("sub_test_{}", Uuid::new_v4().simple());

    let upsert = BillingEvent::SubscriptionUpserted(Box::new(upsert_payload(
        tenant_id,
        user_id,
        &customer_id,
        Some(&subscription_id),
        "professional",
        "active",
    )));
    let auth_repos = repos.auth_repos();
    let usage_repos = repos.usage_repos();
    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &upsert,
    )
    .await
    .unwrap();

    let payment_failed = BillingEvent::PaymentFailed {
        provider_subscription_id: subscription_id.clone(),
    };
    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &payment_failed,
    )
    .await
    .expect("payment_failed dispatch should succeed");

    let row = repos
        .subscriptions
        .get_subscription_by_provider_subscription_id(TEST_PROVIDER, &subscription_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, SubscriptionStatus::PastDue);

    // Tier downgrade is *not* applied here — that is the dunning cron's
    // responsibility once the grace period elapses (provider-specific,
    // wired in dravr-stripe / dravr-revenuecat / etc.).
    let user_after = repos.users.get_global(user_id).await.unwrap().unwrap();
    assert_eq!(user_after.tier, UserTier::Professional);
}

#[tokio::test]
async fn admin_tier_override_blocks_webhook_tier_change() {
    let db = create_test_db().await.unwrap();
    let (overridden_user, overridden_tenant) = seed_starter_user_and_tenant(&db).await;
    let (plain_user, plain_tenant) = seed_starter_user_and_tenant(&db).await;
    let repos = db.repositories();

    // Admin pins the first user to Enterprise (set_tier + override marker),
    // mirroring what handle_set_user_tier does.
    repos
        .users
        .set_tier(overridden_user, UserTier::Enterprise)
        .await
        .unwrap();
    let now = Timestamp::now();
    repos
        .user_tier_overrides
        .upsert(&UserTierOverride {
            user_id: overridden_user,
            tier: UserTier::Enterprise,
            note: Some("admin tier override via test".to_owned()),
            set_by: None,
            set_at: now,
            updated_at: now,
        })
        .await
        .unwrap();

    let auth_repos = repos.auth_repos();
    let usage_repos = repos.usage_repos();

    // A Stripe upsert for a DIFFERENT entitled tier (Professional) must NOT
    // clobber the overridden user's Enterprise tier.
    let overridden_event = BillingEvent::SubscriptionUpserted(Box::new(upsert_payload(
        overridden_tenant,
        overridden_user,
        &format!("cus_test_{}", Uuid::new_v4().simple()),
        Some(&format!("sub_test_{}", Uuid::new_v4().simple())),
        "professional",
        "active",
    )));
    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &overridden_event,
    )
    .await
    .expect("dispatch should succeed");

    // Tier unchanged (override respected) but the subscription row still landed.
    let overridden_after = repos
        .users
        .get_global(overridden_user)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(overridden_after.tier, UserTier::Enterprise);
    assert!(repos
        .subscriptions
        .get_subscription_by_user(overridden_user)
        .await
        .unwrap()
        .is_some());

    // The same event for a user WITHOUT an override DOES flip the tier — the
    // gate only fires for overridden users.
    let plain_event = BillingEvent::SubscriptionUpserted(Box::new(upsert_payload(
        plain_tenant,
        plain_user,
        &format!("cus_test_{}", Uuid::new_v4().simple()),
        Some(&format!("sub_test_{}", Uuid::new_v4().simple())),
        "professional",
        "active",
    )));
    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &plain_event,
    )
    .await
    .expect("dispatch should succeed");

    let plain_after = repos.users.get_global(plain_user).await.unwrap().unwrap();
    assert_eq!(plain_after.tier, UserTier::Professional);
}

#[tokio::test]
async fn admin_tier_override_blocks_cancel_downgrade() {
    let db = create_test_db().await.unwrap();
    let (user_id, tenant_id) = seed_starter_user_and_tenant(&db).await;
    let repos = db.repositories();

    repos
        .users
        .set_tier(user_id, UserTier::Enterprise)
        .await
        .unwrap();
    let now = Timestamp::now();
    repos
        .user_tier_overrides
        .upsert(&UserTierOverride {
            user_id,
            tier: UserTier::Enterprise,
            note: Some("admin tier override via test".to_owned()),
            set_by: None,
            set_at: now,
            updated_at: now,
        })
        .await
        .unwrap();

    let customer_id = format!("cus_test_{}", Uuid::new_v4().simple());
    let subscription_id = format!("sub_test_{}", Uuid::new_v4().simple());
    let auth_repos = repos.auth_repos();
    let usage_repos = repos.usage_repos();

    // Seed a subscription row so the cancel path has something to update.
    let upsert = BillingEvent::SubscriptionUpserted(Box::new(upsert_payload(
        tenant_id,
        user_id,
        &customer_id,
        Some(&subscription_id),
        "professional",
        "active",
    )));
    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &upsert,
    )
    .await
    .unwrap();

    let cancel = BillingEvent::SubscriptionCanceled {
        provider_subscription_id: subscription_id.clone(),
        canceled_at: Some(Timestamp::now()),
    };
    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &cancel,
    )
    .await
    .expect("dispatch should succeed");

    // Override respected — no downgrade — but the subscription is canceled.
    let user_after = repos.users.get_global(user_id).await.unwrap().unwrap();
    assert_eq!(user_after.tier, UserTier::Enterprise);
    let row = repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, SubscriptionStatus::Canceled);
}

#[tokio::test]
async fn idempotency_skips_duplicate_event_id() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    assert!(!repos
        .subscriptions
        .is_billing_event_processed(TEST_PROVIDER, "evt_x")
        .await
        .unwrap());
    repos
        .subscriptions
        .mark_billing_event_processed(TEST_PROVIDER, "evt_x", "subscription.upserted")
        .await
        .unwrap();
    assert!(repos
        .subscriptions
        .is_billing_event_processed(TEST_PROVIDER, "evt_x")
        .await
        .unwrap());

    // Calling mark again is a no-op (INSERT OR IGNORE / ON CONFLICT DO NOTHING).
    repos
        .subscriptions
        .mark_billing_event_processed(TEST_PROVIDER, "evt_x", "subscription.upserted")
        .await
        .unwrap();
}

#[tokio::test]
async fn ignored_event_is_a_noop() {
    let db = create_test_db().await.unwrap();
    let (user_id, _tenant_id) = seed_starter_user_and_tenant(&db).await;
    let repos = db.repositories();

    let auth_repos = repos.auth_repos();
    let usage_repos = repos.usage_repos();
    dispatch_billing_event(
        &auth_repos,
        &usage_repos,
        TEST_PROVIDER,
        Timestamp::now(),
        &BillingEvent::Ignored,
    )
    .await
    .expect("ignored events should dispatch cleanly");

    // No subscription row, no tier flip.
    assert!(repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await
        .unwrap()
        .is_none());
    let user_after = repos.users.get_global(user_id).await.unwrap().unwrap();
    assert_eq!(user_after.tier, UserTier::Starter);
}

/// Subscribe the seeded user at Professional, then send one more upsert in
/// `status`, a minute later by the provider's clock. Returns the user's tier,
/// the tenant's plan and the stored status afterwards.
async fn tier_after_status(status: &str) -> (UserTier, String, SubscriptionStatus) {
    let db = create_test_db().await.unwrap();
    let (user_id, tenant_id) = seed_starter_user_and_tenant(&db).await;
    let repos = db.repositories();
    let auth_repos = repos.auth_repos();
    let usage_repos = repos.usage_repos();
    let customer_id = format!("cus_test_{}", Uuid::new_v4().simple());
    let subscription_id = format!("sub_test_{}", Uuid::new_v4().simple());
    let first = Timestamp::now();

    for (at, event_status) in [(first, "active"), (first + Elapsed::minutes(1), status)] {
        let event = BillingEvent::SubscriptionUpserted(Box::new(upsert_payload(
            tenant_id,
            user_id,
            &customer_id,
            Some(&subscription_id),
            "professional",
            event_status,
        )));
        dispatch_billing_event(&auth_repos, &usage_repos, TEST_PROVIDER, at, &event)
            .await
            .expect("dispatch should succeed");
    }

    let user = repos.users.get_global(user_id).await.unwrap().unwrap();
    let tenant = repos.tenants.get_by_id(tenant_id).await.unwrap();
    let row = repos
        .subscriptions
        .get_subscription_by_user(user_id)
        .await
        .unwrap()
        .unwrap();
    (user.tier, tenant.plan, row.status)
}

#[tokio::test]
async fn a_subscription_that_stopped_paying_takes_the_tier_back() {
    // Unpaid after the last retry, a trial paused without a card, a first
    // payment that expired, a cancel sent as an update: each ends the tier.
    for (status, stored) in [
        ("unpaid", SubscriptionStatus::Unpaid),
        ("paused", SubscriptionStatus::Paused),
        ("incomplete_expired", SubscriptionStatus::IncompleteExpired),
        ("canceled", SubscriptionStatus::Canceled),
    ] {
        let (tier, plan, row_status) = tier_after_status(status).await;
        assert_eq!(tier, UserTier::Starter, "{status} must end the tier");
        assert_eq!(plan, "starter", "{status} must end the tenant plan");
        assert_eq!(row_status, stored, "{status} must be stored as such");
    }
}

#[tokio::test]
async fn past_due_keeps_the_tier_through_the_dunning_window() {
    let (tier, plan, row_status) = tier_after_status("past_due").await;
    assert_eq!(
        tier,
        UserTier::Professional,
        "bug: past_due took the tier back inside the dunning window"
    );
    assert_eq!(
        plan, "professional",
        "bug: past_due took the tenant plan back inside the dunning window"
    );
    assert_eq!(
        row_status,
        SubscriptionStatus::PastDue,
        "bug: past_due was not stored as such"
    );
}

/// What one member's subscription did to the member and to the tenant it
/// names, which somebody else owns on `owner_plan`: the member's tier and the
/// tenant's plan once it is paid, then once it has ended.
async fn member_subscription_effect(plan_tier: &str, owner_plan: &str) -> [(UserTier, String); 2] {
    let db = create_test_db().await.unwrap();
    let (_, tenant_id) = seed_starter_user_and_tenant(&db).await;
    let (member_id, _) = seed_starter_user_and_tenant(&db).await;
    let repos = db.repositories();
    repos
        .users
        .update_tenant_id(member_id, tenant_id)
        .await
        .unwrap();
    repos.tenants.set_plan(tenant_id, owner_plan).await.unwrap();
    subscription_effect(&db, member_id, tenant_id, plan_tier).await
}

/// `user_id` pays for `plan_tier` on `tenant_id`, then cancels. Returns the
/// user's tier and the tenant's plan after each.
async fn subscription_effect(
    db: &Database,
    user_id: Uuid,
    tenant_id: TenantId,
    plan_tier: &str,
) -> [(UserTier, String); 2] {
    let repos = db.repositories();
    let auth_repos = repos.auth_repos();
    let usage_repos = repos.usage_repos();
    let subscription_id = format!("sub_test_{}", Uuid::new_v4().simple());
    let paid_at = Timestamp::now();
    let paid = BillingEvent::SubscriptionUpserted(Box::new(upsert_payload(
        tenant_id,
        user_id,
        &format!("cus_test_{}", Uuid::new_v4().simple()),
        Some(&subscription_id),
        plan_tier,
        "active",
    )));
    let canceled = BillingEvent::SubscriptionCanceled {
        provider_subscription_id: subscription_id,
        canceled_at: None,
    };

    let mut effect = Vec::new();
    for (at, event) in [(paid_at, paid), (paid_at + Elapsed::minutes(1), canceled)] {
        dispatch_billing_event(&auth_repos, &usage_repos, TEST_PROVIDER, at, &event)
            .await
            .unwrap_or_else(|e| panic!("{plan_tier} event {event:?}: {e}"));
        let user = repos.users.get_global(user_id).await.unwrap().unwrap();
        let tenant = repos.tenants.get_by_id(tenant_id).await.unwrap();
        effect.push((user.tier, tenant.plan));
    }
    effect.try_into().unwrap()
}

#[tokio::test]
async fn a_members_subscription_never_moves_a_tenant_they_do_not_own() {
    assert_eq!(
        member_subscription_effect("professional", "starter").await,
        [
            (UserTier::Professional, "starter".to_owned()),
            (UserTier::Starter, "starter".to_owned()),
        ],
        "bug: a member's purchase raised the owner's tenant"
    );
    assert_eq!(
        member_subscription_effect("professional", "enterprise").await,
        [
            (UserTier::Professional, "enterprise".to_owned()),
            (UserTier::Starter, "enterprise".to_owned()),
        ],
        "bug: a member's purchase or cancellation took the owner's tenant down"
    );
}

#[tokio::test]
async fn an_athlete_plan_raises_the_athlete_and_leaves_their_tenant_on_starter() {
    for (slug, tier) in [
        ("athlete_plus", UserTier::AthletePlus),
        ("athlete_pro", UserTier::AthletePro),
    ] {
        let db = create_test_db().await.unwrap();
        let (user_id, tenant_id) = seed_starter_user_and_tenant(&db).await;
        assert_eq!(
            subscription_effect(&db, user_id, tenant_id, slug).await,
            [
                (tier, "starter".to_owned()),
                (UserTier::Starter, "starter".to_owned()),
            ],
            "bug: {slug} was not applied, or reached tenants.plan"
        );
    }
}
