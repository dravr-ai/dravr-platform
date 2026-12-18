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
use pierre_core::errors::{AppResult, ErrorCode};
use pierre_core::models::CoachingPersona;
use pierre_core::models::{SubscriptionStatus, Tenant, TenantId, User, UserStatus, UserTier};
use pierre_core::permissions::UserRole;
use pierre_database::backends::factory::Database;
use pierre_database::repositories::UserTierOverride;
use pierre_routes_billing::{dispatch_billing_event, EventOutcome};
use pierre_test_support::db::create_test_db;
use pierre_test_support::log_capture::capture_events;
use tracing::Level;
use uuid::Uuid;

pub(crate) const TEST_PROVIDER: &str = "dummy";

pub(crate) fn upsert_payload(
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
        billed_tier: Some(plan_tier.parse().unwrap()),
        purchased_tier: None,
        status: status.to_owned(),
        current_period_start: Some(Timestamp::now()),
        current_period_end: Some(Timestamp::now() + Elapsed::days(30)),
        cancel_at_period_end: false,
        canceled_at: None,
        trial_end: None,
        metadata: None,
    }
}

pub(crate) async fn seed_starter_user_and_tenant(db: &Database) -> (Uuid, TenantId) {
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
        user_id: user_id.to_string(),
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
        user_id: user_id.to_string(),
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
        user_id: user_id.to_string(),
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

/// A seeded account and the events the provider sends about it, each a minute
/// after the one before by the provider's clock.
struct Account {
    db: Database,
    user_id: Uuid,
    tenant_id: TenantId,
    sent: i64,
}

impl Account {
    async fn new() -> Self {
        let db = create_test_db().await.unwrap();
        let (user_id, tenant_id) = seed_starter_user_and_tenant(&db).await;
        Self {
            db,
            user_id,
            tenant_id,
            sent: 0,
        }
    }

    /// A payload for `subscription` of this account, on a customer of its own.
    fn payload(&self, subscription: &str, tier: &str, status: &str) -> SubscriptionEventPayload {
        upsert_payload(
            self.tenant_id,
            self.user_id,
            &format!("cus_{subscription}"),
            Some(subscription),
            tier,
            status,
        )
    }

    async fn send(&mut self, event: &BillingEvent) -> AppResult<EventOutcome> {
        self.sent += 1;
        let at = Timestamp::from_epoch_seconds(1_765_000_000 + self.sent * 60).unwrap();
        self.send_at(event, at).await
    }

    async fn send_at(&self, event: &BillingEvent, at: Timestamp) -> AppResult<EventOutcome> {
        let repos = self.db.repositories();
        dispatch_billing_event(
            &repos.auth_repos(),
            &repos.usage_repos(),
            TEST_PROVIDER,
            at,
            event,
        )
        .await
    }

    async fn upsert(&mut self, payload: SubscriptionEventPayload) -> EventOutcome {
        self.send(&BillingEvent::SubscriptionUpserted(Box::new(payload)))
            .await
            .unwrap()
    }

    async fn cancel(&mut self, subscription: &str) -> AppResult<EventOutcome> {
        let event = BillingEvent::SubscriptionCanceled {
            provider_subscription_id: subscription.to_owned(),
            user_id: self.user_id.to_string(),
            canceled_at: None,
        };
        self.send(&event).await
    }

    /// The user's tier, and the subscription and status on their row.
    async fn holds(&self) -> (UserTier, Option<(String, SubscriptionStatus)>) {
        let repos = self.db.repositories();
        let user = repos.users.get_global(self.user_id).await.unwrap().unwrap();
        let row = repos
            .subscriptions
            .get_subscription_by_user(self.user_id)
            .await
            .unwrap()
            .map(|row| (row.provider_subscription_id.unwrap(), row.status));
        (user.tier, row)
    }
}

fn holding(
    tier: UserTier,
    subscription: &str,
    status: SubscriptionStatus,
) -> (UserTier, Option<(String, SubscriptionStatus)>) {
    (tier, Some((subscription.to_owned(), status)))
}

#[tokio::test]
async fn a_second_live_plan_never_overwrites_the_first() {
    let (log, _guard) = capture_events();
    let mut account = Account::new().await;
    let first = account.payload("sub_first", "athlete_pro", "active");
    assert_eq!(account.upsert(first).await, EventOutcome::Applied);

    let second = account.payload("sub_second", "athlete_plus", "active");
    assert_eq!(
        account.upsert(second).await,
        EventOutcome::NotApplied,
        "bug: a second live plan was applied"
    );
    let first_in_force = holding(
        UserTier::AthletePro,
        "sub_first",
        SubscriptionStatus::Active,
    );
    assert_eq!(
        account.holds().await,
        first_in_force,
        "bug: the second plan took the first one's row or tier"
    );
    let error = log
        .events()
        .into_iter()
        .find(|event| event.level == Level::ERROR && event.field("second_subscription").is_some())
        .expect("bug: a user billed twice raised no error");
    assert_eq!(error.field("first_subscription"), Some("sub_first"));
    assert_eq!(error.field("second_subscription"), Some("sub_second"));

    // Ending the second one is not the end of the plan in force.
    assert_eq!(
        account.cancel("sub_second").await.unwrap(),
        EventOutcome::Superseded
    );
    assert_eq!(
        account.holds().await,
        first_in_force,
        "bug: ending the duplicate ended the plan"
    );
}

#[tokio::test]
async fn a_paid_plan_takes_over_from_a_paused_or_unfinished_one() {
    for status in ["paused", "unpaid", "incomplete", "canceled"] {
        let mut account = Account::new().await;
        let first = account.payload("sub_first", "professional", status);
        account.upsert(first).await;
        let second = account.payload("sub_second", "athlete_plus", "active");
        assert_eq!(account.upsert(second).await, EventOutcome::Applied);
        let paid = holding(
            UserTier::AthletePlus,
            "sub_second",
            SubscriptionStatus::Active,
        );
        // Each plan has a customer of its own here, so the row read back is
        // the one written last.
        assert_eq!(
            account.holds().await,
            paid,
            "bug: a user pays for a plan beside a {status} one and has no tier"
        );
        if status == "canceled" {
            continue;
        }
        account.cancel("sub_first").await.unwrap();
        assert_eq!(
            account.holds().await,
            holding(
                UserTier::AthletePlus,
                "sub_second",
                SubscriptionStatus::Active
            ),
            "bug: ending the {status} plan that was replaced ended the paid one"
        );
    }
}

#[tokio::test]
async fn an_entitled_subscription_billing_no_known_plan_changes_nothing() {
    let (log, _guard) = capture_events();
    let mut account = Account::new().await;
    let unknown = SubscriptionEventPayload {
        billed_tier: None,
        ..account.payload("sub_unknown", "athlete_plus", "active")
    };
    assert_eq!(account.upsert(unknown).await, EventOutcome::NotApplied);
    assert_eq!(
        account.holds().await,
        (UserTier::Starter, None),
        "bug: a plan nobody knows was written"
    );
    assert!(
        log.events().iter().any(|event| {
            event.level == Level::ERROR && event.field("subscription") == Some("sub_unknown")
        }),
        "bug: a subscriber with no tier raised no error"
    );
}

#[tokio::test]
async fn the_tier_is_the_price_billed_then_the_one_stored_then_the_one_bought() {
    let mut account = Account::new().await;
    let bought = SubscriptionEventPayload {
        billed_tier: None,
        purchased_tier: Some(UserTier::AthletePlus),
        ..account.payload("sub_1", "athlete_plus", "active")
    };
    account.upsert(bought.clone()).await;
    assert_eq!(
        account.holds().await.0,
        UserTier::AthletePlus,
        "bug: a subscriber on a replaced price lost the plan they bought"
    );

    // Switched to Pro in the portal, then renewed once that price had been
    // replaced: the purchase still says Plus.
    let switched = account.payload("sub_1", "athlete_pro", "active");
    account.upsert(switched).await;
    assert_eq!(account.holds().await.0, UserTier::AthletePro);
    account.upsert(bought).await;
    assert_eq!(
        account.holds().await.0,
        UserTier::AthletePro,
        "bug: a renewal took the subscriber back to the plan they switched from"
    );
}

#[tokio::test]
async fn a_portal_switch_moves_the_tier_and_the_period() {
    let mut account = Account::new().await;
    let monthly = account.payload("sub_1", "athlete_plus", "active");
    account.upsert(monthly).await;
    let year_end = Timestamp::now() + Elapsed::days(365);
    let yearly = SubscriptionEventPayload {
        current_period_end: Some(year_end),
        ..account.payload("sub_1", "athlete_pro", "active")
    };
    assert_eq!(account.upsert(yearly).await, EventOutcome::Applied);
    let row = account
        .db
        .repositories()
        .subscriptions
        .get_subscription_by_user(account.user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.plan_tier, UserTier::AthletePro);
    assert_eq!(
        row.current_period_end.map(Timestamp::epoch_seconds),
        Some(year_end.epoch_seconds()),
        "bug: a switch to yearly kept the monthly period"
    );
}

#[tokio::test]
async fn a_paused_seat_has_no_tier_until_it_is_resumed() {
    let mut account = Account::new().await;
    for (status, tier) in [
        ("trialing", UserTier::Professional),
        ("paused", UserTier::Starter),
        ("active", UserTier::Professional),
    ] {
        let seat = account.payload("sub_seat", "professional", status);
        assert_eq!(account.upsert(seat).await, EventOutcome::Applied);
        let (held, _) = account.holds().await;
        assert_eq!(held, tier, "bug: a {status} seat leaves the user on {held}");
    }
}

#[tokio::test]
async fn a_failed_payment_marks_only_a_plan_in_force() {
    let mut account = Account::new().await;
    let failed = BillingEvent::PaymentFailed {
        provider_subscription_id: "sub_seat".to_owned(),
    };
    assert_eq!(
        account.send(&failed).await.unwrap(),
        EventOutcome::NotApplied,
        "bug: a failed payment for an unknown subscription is an error the provider retries"
    );

    let seat = account.payload("sub_seat", "professional", "paused");
    account.upsert(seat).await;
    assert_eq!(
        account.send(&failed).await.unwrap(),
        EventOutcome::NotApplied
    );
    assert_eq!(
        account.holds().await,
        holding(UserTier::Starter, "sub_seat", SubscriptionStatus::Paused),
        "bug: a resume whose payment failed is no longer paused, so it cannot be resumed again"
    );
}

#[tokio::test]
async fn a_cancellation_ahead_of_its_plan_is_sent_again() {
    let mut account = Account::new().await;
    let refusal = account
        .cancel("sub_1")
        .await
        .expect_err("bug: a cancellation with no row was taken as done");
    assert_eq!(refusal.code, ErrorCode::ResourceNotFound);

    // The same, for someone whose earlier plan ended before this one began.
    let ended = account.payload("sub_before", "athlete_plus", "canceled");
    account.upsert(ended).await;
    assert!(
        account.cancel("sub_1").await.is_err(),
        "bug: a cancellation ahead of its plan was lost, and the plan then never ends"
    );
}

#[tokio::test]
async fn a_first_payment_settled_in_the_same_second_stays_settled() {
    let account = Account::new().await;
    let at = Timestamp::from_epoch_seconds(1_765_000_000).unwrap();
    let mut outcomes = Vec::new();
    for status in ["active", "incomplete"] {
        let event = BillingEvent::SubscriptionUpserted(Box::new(account.payload(
            "sub_1",
            "athlete_plus",
            status,
        )));
        outcomes.push(account.send_at(&event, at).await.unwrap());
    }
    assert_eq!(outcomes, [EventOutcome::Applied, EventOutcome::Superseded]);
    assert_eq!(
        account.holds().await,
        holding(UserTier::AthletePlus, "sub_1", SubscriptionStatus::Active),
        "bug: the event of an unpaid start, delivered late, undid the payment"
    );
}

#[tokio::test]
async fn only_a_pause_of_the_second_that_ended_it_is_late() {
    for (ended, stored) in [
        ("active", SubscriptionStatus::Active),
        ("past_due", SubscriptionStatus::PastDue),
    ] {
        let account = Account::new().await;
        let at = Timestamp::from_epoch_seconds(1_765_000_000).unwrap();
        let send = async |status: &str, after: i64| {
            let payload = account.payload("sub_1", "athlete_plus", status);
            let event = BillingEvent::SubscriptionUpserted(Box::new(payload));
            let outcome = account.send_at(&event, at + Elapsed::seconds(after)).await;
            (outcome.unwrap(), account.holds().await.1)
        };
        let held = |status| Some(("sub_1".to_owned(), status));
        let paused = held(SubscriptionStatus::Paused);

        assert_eq!(
            send("paused", 0).await,
            (EventOutcome::Applied, paused.clone())
        );
        assert_eq!(send(ended, 60).await, (EventOutcome::Applied, held(stored)));
        // What the resume said before its payment settled, delivered late.
        assert_eq!(
            send("paused", 60).await,
            (EventOutcome::Superseded, held(stored)),
            "bug: an unpaid resume, delivered late, undid the {ended} plan"
        );
        assert_eq!(
            send("paused", 120).await,
            (EventOutcome::Applied, paused),
            "bug: a pause that came after the {ended} plan was refused"
        );
    }
}

#[tokio::test]
async fn an_event_for_an_account_not_here_is_taken_and_changes_nothing() {
    let (log, _guard) = capture_events();
    let mut account = Account::new().await;
    // Another environment on the same provider account, or someone who left.
    account.user_id = Uuid::new_v4();
    let elsewhere = account.payload("sub_elsewhere", "athlete_plus", "active");
    assert_eq!(
        account.upsert(elsewhere).await,
        EventOutcome::NotApplied,
        "bug: the provider is asked to resend an event nobody here can apply"
    );
    assert_eq!(
        account.cancel("sub_elsewhere").await.unwrap(),
        EventOutcome::NotApplied,
        "bug: the end of a plan of another environment is resent for days"
    );
    let errors = log
        .events()
        .into_iter()
        .filter(|event| {
            event.level == Level::ERROR && event.field("subscription") == Some("sub_elsewhere")
        })
        .count();
    assert_eq!(
        errors, 2,
        "bug: a plan that bills nobody here is not reported"
    );
}

#[tokio::test]
async fn a_status_nobody_knows_takes_no_tier_away() {
    let (log, _guard) = capture_events();
    let mut account = Account::new().await;
    let live = account.payload("sub_1", "athlete_plus", "active");
    account.upsert(live).await;
    let unheard_of = account.payload("sub_1", "athlete_plus", "on_hold");
    assert_eq!(account.upsert(unheard_of).await, EventOutcome::NotApplied);
    assert_eq!(
        account.holds().await,
        holding(UserTier::AthletePlus, "sub_1", SubscriptionStatus::Active),
        "bug: a status the platform does not know rewrote the plan"
    );
    assert!(
        log.events().iter().any(|event| {
            event.level == Level::ERROR && event.field("status") == Some("on_hold")
        }),
        "bug: a status the platform does not know raised no error"
    );
}

#[tokio::test]
async fn a_trial_is_remembered_through_the_plans_after_it() {
    let mut account = Account::new().await;
    let trial_end = Timestamp::from_epoch_seconds(1_770_000_000).unwrap();
    let mut trial = account.payload("sub_coach", "professional", "trialing");
    trial.trial_end = Some(trial_end);
    let customer = trial.provider_customer_id.clone();
    account.upsert(trial).await;
    account.cancel("sub_coach").await.unwrap();
    // The same customer comes back for an athlete's plan, sold with no trial.
    let later = SubscriptionEventPayload {
        provider_customer_id: customer,
        ..account.payload("sub_plus", "athlete_plus", "active")
    };
    assert_eq!(account.upsert(later).await, EventOutcome::Applied);
    let row = account
        .db
        .repositories()
        .subscriptions
        .get_subscription_by_user(account.user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.plan_tier, UserTier::AthletePlus);
    assert_eq!(
        row.trial_end.map(Timestamp::epoch_seconds),
        Some(trial_end.epoch_seconds()),
        "bug: a founding coach who bought an athlete's plan since gets a second free trial"
    );
}
