// ABOUTME: Activation on payment: a plan in force makes its pending account active and announces it once (carnet#1062)
// ABOUTME: Never an admin, a suspended account or a plan not in force; a coach seat gets coach access, an admin's grant record kept

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A paid plan is the athlete's own approval: the account it pays for is
//! made active through the one approval every surface takes, and announced
//! through the one announcement, as approved by the payment. Every applied
//! plan event calls it, so a renewal announces nothing twice. A payment
//! never decides what an admin decided, and a coach seat's renewals never
//! overwrite who granted its roster.

use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{Subscription, SubscriptionStatus, TenantId, User, UserStatus, UserTier};
use pierre_core::permissions::UserRole;
use pierre_database::RepositoryRegistry;
use pierre_services::admin_ops;
use pierre_services::invitation::IssuedInvitation;
use pierre_services::payment_activation::{
    activate_on_payment, PaymentActivation, PAID_PLAN_APPROVER,
};
use pierre_services::user_approval::{announce_approval, ApprovedAccount, UserApprovalNotifier};
use pierre_test_support::db::create_test_db;
use pierre_test_support::log_capture::capture_events;
use tracing::Level;
use uuid::Uuid;

/// A notifier that counts the accounts it was asked to tell.
#[derive(Default)]
struct CountingNotifier {
    approved: AtomicUsize,
}

impl CountingNotifier {
    fn approved(&self) -> usize {
        self.approved.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl UserApprovalNotifier for CountingNotifier {
    async fn notify_user_approved(
        &self,
        _user_id: Uuid,
        _email: &str,
        _display_name: Option<&str>,
    ) {
        self.approved.fetch_add(1, Ordering::SeqCst);
    }

    async fn notify_user_invited(&self, _invitation: &IssuedInvitation) -> bool {
        false
    }
}

/// An account in `status` with `role`, stored.
async fn account_as(repos: &RepositoryRegistry, status: UserStatus, role: UserRole) -> User {
    let mut user = User::new(
        format!("{}@example.com", Uuid::new_v4()),
        "hash".to_owned(),
        Some("Paying Athlete".to_owned()),
    );
    user.role = role;
    user.user_status = status;
    repos
        .users
        .create(&user)
        .await
        .expect("the account is stored");
    user
}

/// A plain account in `status`, stored.
async fn account(repos: &RepositoryRegistry, status: UserStatus) -> User {
    account_as(repos, status, UserRole::User).await
}

/// `user`'s plan on `tier` in `status`, stored as the webhook stores it.
async fn plan(repos: &RepositoryRegistry, user: &User, tier: UserTier, status: SubscriptionStatus) {
    let now = Timestamp::now();
    repos
        .subscriptions
        .upsert_subscription(&Subscription {
            id: Uuid::new_v4(),
            tenant_id: TenantId::generate(),
            user_id: user.id,
            provider: "stripe".to_owned(),
            provider_customer_id: format!("cus_{}", user.id.simple()),
            provider_subscription_id: Some(format!("sub_{}", user.id.simple())),
            status,
            plan_tier: tier,
            current_period_start: Some(now),
            current_period_end: Some(now + Elapsed::days(30)),
            cancel_at_period_end: false,
            canceled_at: None,
            trial_end: None,
            metadata: None,
            created_at: now,
            updated_at: now,
            last_event_at: None,
        })
        .await
        .expect("the plan row is written")
        .expect("a new plan row is never superseded");
}

/// The stored account.
async fn stored(repos: &RepositoryRegistry, user_id: Uuid) -> User {
    repos
        .users
        .get_global(user_id)
        .await
        .expect("a read")
        .expect("the account exists")
}

/// Whether the account holds coach access: the roster grant, and the
/// coaching role.
async fn coach_access(repos: &RepositoryRegistry, user_id: Uuid) -> (bool, bool) {
    (
        stored(repos, user_id).await.manages_roster,
        repos.users.coaches_others(user_id).await.expect("a read"),
    )
}

/// Activate `user_id` through `notifier`.
async fn activate(
    repos: &RepositoryRegistry,
    notifier: &CountingNotifier,
    user_id: Uuid,
) -> PaymentActivation {
    let notifier: &dyn UserApprovalNotifier = notifier;
    activate_on_payment(repos, Some(notifier), user_id)
        .await
        .expect("the activation runs")
}

#[tokio::test]
async fn a_pending_account_with_a_paid_plan_is_activated_and_announced_once() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();
    let athlete = account(repos, UserStatus::Pending).await;
    plan(
        repos,
        &athlete,
        UserTier::AthletePlus,
        SubscriptionStatus::Active,
    )
    .await;

    assert_eq!(
        activate(repos, &notifier, athlete.id).await,
        PaymentActivation::Activated,
        "bug: a pending account with a paid plan was not activated"
    );
    assert_eq!(
        stored(repos, athlete.id).await.user_status,
        UserStatus::Active,
        "bug: the activated account is not stored active"
    );
    let tenants = repos
        .tenants
        .list_for_user(athlete.id)
        .await
        .expect("a read");
    assert_eq!(tenants.len(), 1, "one tenant of its own");
    assert_eq!(
        tenants[0].owner_user_id, athlete.id,
        "bug: the activated account's tenant is not its own"
    );
    assert_eq!(
        repos
            .user_mcp_tokens
            .list_tokens(athlete.id)
            .await
            .expect("a read")
            .len(),
        1,
        "the default MCP token every approval creates"
    );
    assert_eq!(notifier.approved(), 1, "the athlete is told once");

    // The next event of the same plan (a renewal) finds it active.
    assert_eq!(
        activate(repos, &notifier, athlete.id).await,
        PaymentActivation::AlreadyActive,
        "bug: a second activation did not find the account already active"
    );
    assert_eq!(notifier.approved(), 1, "bug: a renewal announced again");
    assert_eq!(
        repos
            .tenants
            .list_for_user(athlete.id)
            .await
            .expect("a read")
            .len(),
        1,
        "bug: a renewal provisioned a second tenant"
    );
}

#[tokio::test]
async fn an_active_account_is_left_as_it_is_and_not_announced_again() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();
    let athlete = account(repos, UserStatus::Active).await;
    plan(
        repos,
        &athlete,
        UserTier::AthletePro,
        SubscriptionStatus::Active,
    )
    .await;

    assert_eq!(
        activate(repos, &notifier, athlete.id).await,
        PaymentActivation::AlreadyActive,
        "bug: an active account is not left as it is"
    );
    assert_eq!(
        notifier.approved(),
        0,
        "bug: an active account was announced again"
    );
    assert_eq!(
        coach_access(repos, athlete.id).await,
        (false, false),
        "an athlete plan grants no coach access"
    );
}

#[tokio::test]
async fn a_suspended_account_stays_suspended() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();
    let suspended = account(repos, UserStatus::Suspended).await;
    plan(
        repos,
        &suspended,
        UserTier::Professional,
        SubscriptionStatus::Active,
    )
    .await;

    let (activation, events) = {
        let (log, guard) = capture_events();
        let activation = activate(repos, &notifier, suspended.id).await;
        drop(guard);
        (activation, log.drain())
    };

    assert_eq!(
        activation,
        PaymentActivation::StaysSuspended,
        "bug: a suspended account that paid was not left suspended"
    );
    assert_eq!(
        stored(repos, suspended.id).await.user_status,
        UserStatus::Suspended,
        "bug: a payment reinstated a suspended account"
    );
    assert_eq!(
        notifier.approved(),
        0,
        "bug: a suspended account was announced as approved"
    );
    assert_eq!(
        coach_access(repos, suspended.id).await,
        (false, false),
        "bug: a suspended account got coach access"
    );
    assert!(
        events.iter().any(
            |event| event.level == Level::ERROR && event.field("standing") == Some("suspended")
        ),
        "the refund is asked for at ERROR: {events:?}"
    );
}

#[tokio::test]
async fn an_admin_account_is_untouched_whatever_its_status() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();
    for status in [
        UserStatus::Pending,
        UserStatus::Active,
        UserStatus::Suspended,
    ] {
        let admin = account_as(repos, status, UserRole::Admin).await;
        plan(
            repos,
            &admin,
            UserTier::Professional,
            SubscriptionStatus::Active,
        )
        .await;

        assert_eq!(
            activate(repos, &notifier, admin.id).await,
            PaymentActivation::AdminUntouched,
            "an admin {status}"
        );
        assert_eq!(
            stored(repos, admin.id).await.user_status,
            status,
            "bug: a payment changed an admin's status"
        );
        assert_eq!(
            coach_access(repos, admin.id).await,
            (false, false),
            "an admin {status}: untouched"
        );
    }
    assert_eq!(
        notifier.approved(),
        0,
        "bug: a payment announced an admin as approved"
    );
}

#[tokio::test]
async fn a_plan_not_in_force_activates_nothing() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();

    let no_plan = account(repos, UserStatus::Pending).await;
    assert_eq!(
        activate(repos, &notifier, no_plan.id).await,
        PaymentActivation::NotEntitled,
        "bug: an account with no plan row is not answered not entitled"
    );

    for status in [
        SubscriptionStatus::Incomplete,
        SubscriptionStatus::IncompleteExpired,
        SubscriptionStatus::PastDue,
        SubscriptionStatus::Unpaid,
        SubscriptionStatus::Paused,
        SubscriptionStatus::Canceled,
    ] {
        let athlete = account(repos, UserStatus::Pending).await;
        plan(repos, &athlete, UserTier::Professional, status).await;
        assert_eq!(
            activate(repos, &notifier, athlete.id).await,
            PaymentActivation::NotEntitled,
            "a plan {}",
            status.as_str()
        );
        assert_eq!(
            stored(repos, athlete.id).await.user_status,
            UserStatus::Pending,
            "bug: a plan not in force activated the account"
        );
        assert_eq!(
            coach_access(repos, athlete.id).await,
            (false, false),
            "bug: a plan not in force gave coach access"
        );
    }

    let deleted = Uuid::new_v4();
    assert_eq!(
        activate(repos, &notifier, deleted).await,
        PaymentActivation::NotEntitled,
        "no plan row and no account"
    );
    assert_eq!(
        notifier.approved(),
        0,
        "bug: a plan not in force announced the account"
    );
}

#[tokio::test]
async fn a_trialing_coach_seat_activates_and_grants_coach_access() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();
    let coach = account(repos, UserStatus::Pending).await;
    plan(
        repos,
        &coach,
        UserTier::Professional,
        SubscriptionStatus::Trialing,
    )
    .await;

    assert_eq!(
        activate(repos, &notifier, coach.id).await,
        PaymentActivation::Activated,
        "bug: a trialing coach seat did not activate its account"
    );
    assert_eq!(
        coach_access(repos, coach.id).await,
        (true, true),
        "bug: a coach seat did not grant the roster and the coaching role"
    );
    let grant = repos
        .users
        .manages_roster_admin_grant(coach.id)
        .await
        .expect("a read")
        .expect("the grant is recorded, so the TrainingPeaks reconciler keeps it");
    assert_eq!(grant.granted_by, None, "no admin made it");
    assert_eq!(
        notifier.approved(),
        1,
        "bug: a coach seat's activation was not announced exactly once"
    );
}

#[tokio::test]
async fn an_active_athlete_who_buys_a_seat_gets_coach_access() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();
    let athlete = account(repos, UserStatus::Active).await;
    plan(
        repos,
        &athlete,
        UserTier::Professional,
        SubscriptionStatus::Active,
    )
    .await;

    assert_eq!(
        activate(repos, &notifier, athlete.id).await,
        PaymentActivation::AlreadyActive,
        "bug: an active athlete who bought a seat is not answered already active"
    );
    assert_eq!(
        coach_access(repos, athlete.id).await,
        (true, true),
        "bug: an active athlete who bought a seat did not get coach access"
    );
    assert_eq!(notifier.approved(), 0, "an active account is not announced");
}

#[tokio::test]
async fn a_seat_renewal_keeps_an_admins_roster_grant_record() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();
    let admin = account_as(repos, UserStatus::Active, UserRole::Admin).await;
    let coach = account(repos, UserStatus::Active).await;
    admin_ops::set_user_manages_roster(repos, coach.id, true, Some(admin.id))
        .await
        .expect("the admin's grant");
    let granted = repos
        .users
        .manages_roster_admin_grant(coach.id)
        .await
        .expect("a read")
        .expect("the admin's grant is recorded");
    plan(
        repos,
        &coach,
        UserTier::Professional,
        SubscriptionStatus::Active,
    )
    .await;

    for _renewal in 0..2 {
        assert_eq!(
            activate(repos, &notifier, coach.id).await,
            PaymentActivation::AlreadyActive,
            "bug: a seat renewal did not find the coach already active"
        );
    }

    let kept = repos
        .users
        .manages_roster_admin_grant(coach.id)
        .await
        .expect("a read")
        .expect("the grant is still recorded");
    assert_eq!(
        kept.granted_by,
        Some(admin.id),
        "bug: a renewal overwrote the admin who granted the roster"
    );
    assert_eq!(
        kept.granted_at, granted.granted_at,
        "bug: a renewal re-stamped the grant"
    );
    assert_eq!(
        coach_access(repos, coach.id).await,
        (true, true),
        "bug: a seat renewal took coach access away"
    );
}

#[tokio::test]
async fn an_admin_tier_override_keeps_a_seat_s_revoked_coach_access_revoked() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();
    let admin = account_as(repos, UserStatus::Active, UserRole::Admin).await;
    let coach = account(repos, UserStatus::Active).await;
    plan(
        repos,
        &coach,
        UserTier::Professional,
        SubscriptionStatus::Active,
    )
    .await;
    admin_ops::set_user_tier(
        repos,
        coach.id,
        UserTier::Professional,
        Some("coach access revoked by support".to_owned()),
        Some(admin.id),
    )
    .await
    .expect("the admin's tier override");
    admin_ops::set_user_manages_roster(repos, coach.id, false, Some(admin.id))
        .await
        .expect("the admin's revoke");

    assert_eq!(
        activate(repos, &notifier, coach.id).await,
        PaymentActivation::AlreadyActive,
        "bug: a seat renewal under an override did not find the coach already active"
    );
    assert_eq!(
        coach_access(repos, coach.id).await,
        (false, false),
        "bug: a seat renewal gave back coach access an admin override holds revoked"
    );

    assert!(
        admin_ops::clear_user_tier_override(repos, coach.id)
            .await
            .expect("the override is cleared"),
        "the override row existed"
    );
    assert_eq!(
        activate(repos, &notifier, coach.id).await,
        PaymentActivation::AlreadyActive,
        "bug: the next renewal did not find the coach already active"
    );
    assert_eq!(
        coach_access(repos, coach.id).await,
        (true, true),
        "bug: with the override cleared, the paid seat did not give coach access again"
    );
}

#[tokio::test]
async fn the_shared_announcement_notifies_the_account_once() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let notifier = CountingNotifier::default();
    let athlete = account(repos, UserStatus::Active).await;

    let told: &dyn UserApprovalNotifier = &notifier;
    let (log, guard) = capture_events();
    announce_approval(
        repos,
        Some(told),
        &ApprovedAccount {
            id: athlete.id,
            email: &athlete.email,
            display_name: athlete.display_name.as_deref(),
        },
        PAID_PLAN_APPROVER,
    )
    .await;
    drop(guard);

    assert_eq!(
        notifier.approved(),
        1,
        "bug: the shared announcement did not notify the account exactly once"
    );
    let approved: Vec<_> = log
        .drain()
        .into_iter()
        .filter(|event| event.target == "notify" && event.field("event") == Some("user.approved"))
        .collect();
    assert_eq!(approved.len(), 1, "one user.approved: {approved:?}");
    assert_eq!(
        approved[0].field("user_id"),
        Some(athlete.id.to_string().as_str()),
        "bug: user.approved names another account"
    );
    assert_eq!(
        approved[0].field("approved_by"),
        Some("payment"),
        "bug: user.approved does not name the payment as the approver"
    );
}

#[tokio::test]
async fn an_announcement_without_a_notifier_still_raises_the_event() {
    let db = create_test_db().await.expect("a test database");
    let repos = db.repositories();
    let athlete = account(repos, UserStatus::Active).await;

    let (log, guard) = capture_events();
    announce_approval(
        repos,
        None,
        &ApprovedAccount {
            id: athlete.id,
            email: &athlete.email,
            display_name: None,
        },
        "admin@example.com",
    )
    .await;
    drop(guard);

    let events = log.drain();
    assert_eq!(
        events
            .iter()
            .filter(
                |event| event.target == "notify" && event.field("event") == Some("user.approved")
            )
            .count(),
        1,
        "the approvals room still hears of it: {events:?}"
    );
}
