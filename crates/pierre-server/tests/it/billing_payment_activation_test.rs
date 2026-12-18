// ABOUTME: Activation on payment through the billing webhook: a paid plan makes its pending account active, announced once (carnet#1062)
// ABOUTME: Replays, an admin override, a suspended account, a held address, an admin, a first payment, a coach seat and a retried put-back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A plan in force (trialing or active) is the athlete's approval: the
//! webhook makes the pending account it pays for active, with its own
//! tenant, and raises one `user.approved` naming the payment. A payment never
//! decides what an admin decided: a suspended account and an address a
//! deleted account holds stay as they are, logged at ERROR for a refund, and
//! the event is recorded so the provider does not send it for days. An
//! activation that could not finish answers non-2xx and is not recorded, so
//! the provider's retry finishes it.
//!
//! The provider here carries a plain JSON subscription in place of a signed
//! vendor payload: signature verification is each real provider's concern.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::sync::Arc;

use async_trait::async_trait;
use axum::http::StatusCode;
use common::{acting_on, create_test_server_resources_with_billing_provider};
use dravr_tronc::dates::{Elapsed, Timestamp};
use helpers::axum_test::AxumTestRequest;
use helpers::notify_capture::{capture_logs, CapturedEvents, NotifyEvent};
use pierre_core::billing::prices::PriceBook;
use pierre_core::billing::{
    BillingEvent, BillingProvider, CheckoutRequest, CheckoutResponse, EventEnvelope,
    ExtraAthletesRequest, ExtrasClosed, ExtrasOpened, ExtrasOpening, ExtrasSubscription, Invoice,
    LivePlan, PortalRequest, PortalResponse, ResumeResponse, SeatExtras, SubscriptionEventPayload,
    WebhookPayload,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Tenant, TenantId, User, UserStatus, UserTier};
use pierre_core::permissions::UserRole;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::UserTierOverride;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_billing::billing_routes;
use pierre_services::admin_ops::AccountCaller;
use pierre_services::payment_activation::PAID_PLAN_APPROVER;
use pierre_services::user_removal::{remove_user, ExternalIdentities, UserRemoval};
use serde_json::{json, Value};
use tracing::Level;
use uuid::Uuid;

const PROVIDER: &str = "activation";

/// When the first event of each test happened (2027-01-01T00:00:00Z).
const FIRST_EVENT_AT: i64 = 1_798_761_600;

/// A billing provider whose webhook is a plain JSON subscription event:
/// its id, status, plan and when it happened. Everything else the webhook
/// may reach answers as a provider with nothing to say does.
struct ActivationBilling;

fn not_in_these_tests(what: &str) -> AppError {
    AppError::internal(format!("{what} is not part of these tests"))
}

#[async_trait]
impl BillingProvider for ActivationBilling {
    fn name(&self) -> &'static str {
        PROVIDER
    }

    async fn prices(&self) -> AppResult<Arc<PriceBook>> {
        PriceBook::catalogue().map(Arc::new)
    }

    async fn live_plans(&self, _provider_customer_id: &str) -> AppResult<Vec<LivePlan>> {
        Err(not_in_these_tests("a live plans read"))
    }

    async fn resume(&self, _provider_subscription_id: &str) -> AppResult<ResumeResponse> {
        Err(not_in_these_tests("a resume"))
    }

    async fn start_checkout(&self, _req: &CheckoutRequest) -> AppResult<CheckoutResponse> {
        Err(not_in_these_tests("a checkout"))
    }

    async fn open_portal(&self, _req: &PortalRequest) -> AppResult<PortalResponse> {
        Err(not_in_these_tests("the portal"))
    }

    async fn parse_webhook(&self, payload: WebhookPayload<'_>) -> AppResult<EventEnvelope> {
        let body: Value = serde_json::from_slice(payload.body)
            .map_err(|e| AppError::invalid_input(e.to_string()))?;
        let field = |key: &str| body[key].as_str().unwrap().to_owned();
        let occurred_at = Timestamp::from_epoch_seconds(body["at"].as_i64().unwrap()).unwrap();
        Ok(EventEnvelope {
            event_id: field("id"),
            event_type: "customer.subscription.updated".to_owned(),
            event: BillingEvent::SubscriptionUpserted(Box::new(SubscriptionEventPayload {
                provider_customer_id: field("customer"),
                provider_subscription_id: Some(field("subscription")),
                tenant_id: field("tenant_id"),
                user_id: field("user_id"),
                billed_tier: Some(field("plan_tier").parse().unwrap()),
                purchased_tier: None,
                status: field("status"),
                current_period_start: Some(occurred_at),
                current_period_end: Some(occurred_at + Elapsed::days(30)),
                cancel_at_period_end: false,
                canceled_at: None,
                trial_end: None,
                metadata: None,
            })),
            occurred_at,
        })
    }

    async fn list_invoices(&self, _provider_customer_id: &str) -> AppResult<Vec<Invoice>> {
        Err(not_in_these_tests("an invoice list"))
    }

    async fn set_extra_athletes(&self, _req: &ExtraAthletesRequest) -> AppResult<()> {
        Ok(())
    }

    async fn open_extras(&self, _req: &ExtrasOpening) -> AppResult<ExtrasOpened> {
        Err(not_in_these_tests("extra replies"))
    }

    async fn add_seat_extras(&self, _req: &SeatExtras) -> AppResult<ExtrasOpened> {
        Err(not_in_these_tests("extra replies"))
    }

    async fn close_extras(&self, _provider_subscription_id: &str) -> AppResult<ExtrasClosed> {
        Err(not_in_these_tests("extra replies"))
    }

    async fn live_extras(&self, _provider_customer_id: &str) -> AppResult<Vec<ExtrasSubscription>> {
        Ok(Vec::new())
    }

    async fn report_extra_reply(
        &self,
        _provider_customer_id: &str,
        _turn_id: Uuid,
        _delivered_at: Timestamp,
    ) -> AppResult<()> {
        Err(not_in_these_tests("an extra reply"))
    }

    async fn extra_replies_counted(
        &self,
        _provider_customer_id: &str,
        _from: Timestamp,
        _to: Timestamp,
    ) -> AppResult<u64> {
        Err(not_in_these_tests("extra replies"))
    }
}

/// The server, with the billing routes mounted over the provider above.
struct Billing {
    res: Arc<ServerContext>,
    router: axum::Router,
}

async fn billing() -> Billing {
    let res = create_test_server_resources_with_billing_provider(Arc::new(ActivationBilling))
        .await
        .unwrap();
    let router = billing_routes::<ServerContext>().with_state(Arc::clone(&res));
    Billing { res, router }
}

/// One plan event for `user_id`.
struct PlanEvent {
    id: &'static str,
    user_id: Uuid,
    tenant_id: TenantId,
    plan_tier: &'static str,
    status: &'static str,
    /// Seconds after [`FIRST_EVENT_AT`].
    after: i64,
}

impl Billing {
    /// An account in `status` with `role`, owning a tenant of its own, as a
    /// sign-up is. Its id and tenant.
    async fn account(&self, email: &str, status: UserStatus, role: UserRole) -> (Uuid, TenantId) {
        let repos = &self.res.common.repos;
        let user = self.stored_account(email, status, role).await;
        let tenant_id = TenantId::generate();
        let now = Timestamp::now();
        repos
            .tenants
            .create(&Tenant {
                id: tenant_id,
                name: format!("Tenant for {email}"),
                slug: format!("test-tenant-{tenant_id}"),
                domain: None,
                plan: "starter".to_owned(),
                owner_user_id: user.id,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        repos
            .users
            .update_tenant_id(user.id, tenant_id)
            .await
            .unwrap();
        (user.id, tenant_id)
    }

    /// An account in `status` with `role`, in no tenant yet.
    async fn stored_account(&self, email: &str, status: UserStatus, role: UserRole) -> User {
        let mut user = User::new(
            email.to_owned(),
            "hash".to_owned(),
            Some("Paying Athlete".to_owned()),
        );
        user.role = role;
        user.user_status = status;
        self.res.common.repos.users.create(&user).await.unwrap();
        user
    }

    /// `POST /webhooks/{provider}` with `event`; the status answered.
    async fn send(&self, event: &PlanEvent) -> StatusCode {
        AxumTestRequest::post(&format!("/webhooks/{PROVIDER}"))
            .json(&json!({
                "id": event.id,
                "customer": format!("cus_{}", event.user_id.simple()),
                "subscription": format!("sub_{}", event.user_id.simple()),
                "tenant_id": event.tenant_id.to_string(),
                "user_id": event.user_id.to_string(),
                "plan_tier": event.plan_tier,
                "status": event.status,
                "at": FIRST_EVENT_AT + event.after,
            }))
            .send(self.router.clone())
            .await
            .status_code()
    }

    async fn stored(&self, user_id: Uuid) -> User {
        self.res
            .common
            .repos
            .users
            .get_global(user_id)
            .await
            .unwrap()
            .expect("the account exists")
    }

    async fn processed(&self, event_id: &str) -> bool {
        self.res
            .common
            .repos
            .subscriptions
            .is_billing_event_processed(PROVIDER, event_id)
            .await
            .unwrap()
    }

    async fn tenants_of(&self, user_id: Uuid) -> Vec<TenantId> {
        self.res
            .common
            .repos
            .tenants
            .list_for_user(user_id)
            .await
            .unwrap()
            .into_iter()
            .map(|tenant| tenant.id)
            .collect()
    }
}

/// The `user.approved` events raised for `user_id`.
fn approvals(lines: &CapturedEvents, user_id: Uuid) -> Vec<NotifyEvent> {
    let user_id = user_id.to_string();
    lines
        .events()
        .into_iter()
        .filter(|line| {
            line.fields.get("event").map(String::as_str) == Some("user.approved")
                && line.fields.get("user_id") == Some(&user_id)
        })
        .collect()
}

/// The ERROR lines asking for a refund of `user_id`'s plan, for `standing`.
fn refund_errors(lines: &CapturedEvents, user_id: Uuid, standing: &str) -> usize {
    let user_id = user_id.to_string();
    lines
        .events()
        .into_iter()
        .filter(|line| {
            line.level == Level::ERROR
                && line.fields.get("standing").map(String::as_str) == Some(standing)
                && line.fields.get("user_id") == Some(&user_id)
        })
        .count()
}

#[tokio::test]
async fn a_pending_athlete_who_pays_is_active_with_their_own_tenant() {
    let billing = billing().await;
    let (athlete, tenant) = billing
        .account("pays@example.com", UserStatus::Pending, UserRole::User)
        .await;

    let (lines, _guard) = capture_logs();
    let status = billing
        .send(&PlanEvent {
            id: "evt_paid",
            user_id: athlete,
            tenant_id: tenant,
            plan_tier: "athlete_plus",
            status: "active",
            after: 0,
        })
        .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the webhook refused a plan event for a pending account"
    );
    assert!(
        billing.processed("evt_paid").await,
        "bug: an activated account's event is not recorded as processed"
    );
    let stored = billing.stored(athlete).await;
    assert_eq!(
        stored.user_status,
        UserStatus::Active,
        "bug: a pending account that paid is not active"
    );
    assert_eq!(
        billing.tenants_of(athlete).await,
        vec![tenant],
        "the tenant it signed up with, and no second one"
    );
    let approved = approvals(&lines, athlete);
    assert_eq!(approved.len(), 1, "announced once: {approved:?}");
    assert_eq!(
        approved[0].field("approved_by"),
        PAID_PLAN_APPROVER,
        "bug: user.approved does not name the payment as the approver"
    );
    assert_eq!(
        approved[0].field("tenant_id"),
        tenant.to_string(),
        "bug: user.approved is not attributed to the account's own tenant"
    );
    let coaches_others = billing
        .res
        .common
        .repos
        .users
        .coaches_others(athlete)
        .await
        .unwrap();
    assert_eq!(
        (stored.manages_roster, coaches_others),
        (false, false),
        "an athlete plan grants no coach access"
    );
}

#[tokio::test]
async fn a_replayed_event_changes_nothing() {
    let billing = billing().await;
    let (athlete, tenant) = billing
        .account("replayed@example.com", UserStatus::Pending, UserRole::User)
        .await;
    let event = |id, after| PlanEvent {
        id,
        user_id: athlete,
        tenant_id: tenant,
        plan_tier: "athlete_pro",
        status: "active",
        after,
    };

    let (lines, _guard) = capture_logs();
    assert_eq!(
        billing.send(&event("evt_first", 0)).await,
        StatusCode::OK,
        "bug: the first plan event was refused"
    );
    assert_eq!(
        billing.send(&event("evt_first", 0)).await,
        StatusCode::OK,
        "the same event again"
    );
    assert_eq!(
        billing.send(&event("evt_renewal", 60)).await,
        StatusCode::OK,
        "a new event of the same plan"
    );

    assert_eq!(
        billing.stored(athlete).await.user_status,
        UserStatus::Active,
        "bug: a replayed event changed the account's standing"
    );
    assert_eq!(
        approvals(&lines, athlete).len(),
        1,
        "bug: a replay or a renewal announced the account again"
    );
    assert_eq!(
        billing.tenants_of(athlete).await,
        vec![tenant],
        "bug: a replayed event gave the account another tenant"
    );
}

#[tokio::test]
async fn activation_runs_under_an_admin_tier_override() {
    let billing = billing().await;
    let (athlete, tenant) = billing
        .account("pinned@example.com", UserStatus::Pending, UserRole::User)
        .await;
    let repos = &billing.res.common.repos;
    repos
        .users
        .set_tier(athlete, UserTier::Enterprise)
        .await
        .unwrap();
    let now = Timestamp::now();
    repos
        .user_tier_overrides
        .upsert(&UserTierOverride {
            user_id: athlete,
            tier: UserTier::Enterprise,
            note: Some("pinned by an admin".to_owned()),
            set_by: None,
            set_at: now,
            updated_at: now,
        })
        .await
        .unwrap();

    let (lines, _guard) = capture_logs();
    let status = billing
        .send(&PlanEvent {
            id: "evt_pinned",
            user_id: athlete,
            tenant_id: tenant,
            plan_tier: "athlete_plus",
            status: "active",
            after: 0,
        })
        .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the webhook refused a plan event under an admin tier override"
    );
    let stored = billing.stored(athlete).await;
    assert_eq!(
        stored.user_status,
        UserStatus::Active,
        "bug: the override's early return skipped the activation"
    );
    assert_eq!(stored.tier, UserTier::Enterprise, "the pinned tier stands");
    assert_eq!(approvals(&lines, athlete).len(), 1, "bug: an admin tier override kept the payment from activating the account, or announced it twice");
}

#[tokio::test]
async fn a_suspended_account_that_pays_stays_suspended_and_logs_an_error() {
    let billing = billing().await;
    let (athlete, tenant) = billing
        .account(
            "suspended@example.com",
            UserStatus::Suspended,
            UserRole::User,
        )
        .await;

    let (lines, _guard) = capture_logs();
    let status = billing
        .send(&PlanEvent {
            id: "evt_suspended",
            user_id: athlete,
            tenant_id: tenant,
            plan_tier: "professional",
            status: "active",
            after: 0,
        })
        .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "answered, so it is not sent for days"
    );
    assert!(
        billing.processed("evt_suspended").await,
        "bug: a suspended payer's event is not recorded, so the provider retries it for days"
    );
    let stored = billing.stored(athlete).await;
    assert_eq!(
        stored.user_status,
        UserStatus::Suspended,
        "bug: a payment reinstated a suspended account"
    );
    assert!(
        !stored.manages_roster,
        "bug: a suspended account got coach access"
    );
    assert!(
        approvals(&lines, athlete).is_empty(),
        "bug: a suspended account was announced as approved"
    );
    assert_eq!(
        refund_errors(&lines, athlete, "suspended"),
        1,
        "a person is asked to refund it"
    );
}

#[tokio::test]
async fn a_held_address_that_pays_stays_pending_and_logs_an_error() {
    let billing = billing().await;
    let repos = &billing.res.common.repos;
    let email = "returning-payer@example.com";
    let deleted = billing
        .stored_account(email, UserStatus::Active, UserRole::User)
        .await
        .id;
    let holder = AccountCaller::account_holder(deleted);
    let removal = remove_user(
        repos,
        None,
        &ExternalIdentities::default(),
        None,
        None,
        &acting_on(repos, &holder, deleted).await,
    )
    .await
    .unwrap();
    assert!(
        matches!(removal, UserRemoval::Removed(_)),
        "test setup: the first account is deleted, which tombstones its address: {removal:?}"
    );
    let (athlete, tenant) = billing
        .account(email, UserStatus::Pending, UserRole::User)
        .await;

    let (lines, _guard) = capture_logs();
    let status = billing
        .send(&PlanEvent {
            id: "evt_held",
            user_id: athlete,
            tenant_id: tenant,
            plan_tier: "athlete_plus",
            status: "active",
            after: 0,
        })
        .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the webhook refused a plan event for a held address"
    );
    assert!(
        billing.processed("evt_held").await,
        "bug: a held address's event is not recorded, so the provider retries it for days"
    );
    assert_eq!(
        billing.stored(athlete).await.user_status,
        UserStatus::Pending,
        "bug: a payment approved an address a deleted account holds"
    );
    assert!(
        approvals(&lines, athlete).is_empty(),
        "bug: a held address was announced as approved"
    );
    assert_eq!(
        refund_errors(&lines, athlete, "held_address"),
        1,
        "bug: a held address that paid is not logged once at ERROR for a refund"
    );
}

#[tokio::test]
async fn an_admin_who_pays_is_untouched_and_the_event_is_not_retried() {
    let billing = billing().await;
    let (admin, tenant) = billing
        .account(
            "paying-admin@example.com",
            UserStatus::Pending,
            UserRole::Admin,
        )
        .await;

    let (lines, _guard) = capture_logs();
    let status = billing
        .send(&PlanEvent {
            id: "evt_admin",
            user_id: admin,
            tenant_id: tenant,
            plan_tier: "professional",
            status: "active",
            after: 0,
        })
        .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the rank rule's refusal reached the provider"
    );
    assert!(
        billing.processed("evt_admin").await,
        "bug: an admin's plan event is not recorded, so the provider retries it"
    );
    let stored = billing.stored(admin).await;
    assert_eq!(
        stored.user_status,
        UserStatus::Pending,
        "bug: a payment changed an admin's standing"
    );
    assert!(
        !stored.manages_roster,
        "bug: a payment gave an admin roster access"
    );
    assert!(
        approvals(&lines, admin).is_empty(),
        "bug: a payment announced an admin as approved"
    );
}

#[tokio::test]
async fn an_incomplete_first_payment_activates_only_once_paid() {
    let billing = billing().await;
    let (athlete, tenant) = billing
        .account(
            "first-payment@example.com",
            UserStatus::Pending,
            UserRole::User,
        )
        .await;
    let event = |id, status, after| PlanEvent {
        id,
        user_id: athlete,
        tenant_id: tenant,
        plan_tier: "athlete_plus",
        status,
        after,
    };

    let (lines, _guard) = capture_logs();
    assert_eq!(
        billing
            .send(&event("evt_incomplete", "incomplete", 0))
            .await,
        StatusCode::OK,
        "bug: the webhook refused an incomplete first payment"
    );
    assert_eq!(
        billing.stored(athlete).await.user_status,
        UserStatus::Pending,
        "bug: a payment not yet confirmed activated the account"
    );
    assert!(
        approvals(&lines, athlete).is_empty(),
        "bug: an incomplete payment announced the account as approved"
    );

    assert_eq!(
        billing.send(&event("evt_paid", "active", 5)).await,
        StatusCode::OK,
        "bug: the webhook refused the payment that completed the plan"
    );
    assert_eq!(
        billing.stored(athlete).await.user_status,
        UserStatus::Active,
        "bug: the completed payment did not activate the account"
    );
    assert_eq!(
        approvals(&lines, athlete).len(),
        1,
        "bug: the completed payment did not announce the account exactly once"
    );
}

#[tokio::test]
async fn a_trialing_founding_coach_seat_is_active_with_coach_access() {
    let billing = billing().await;
    let (coach, tenant) = billing
        .account(
            "founding-coach@example.com",
            UserStatus::Pending,
            UserRole::User,
        )
        .await;

    let (lines, _guard) = capture_logs();
    let status = billing
        .send(&PlanEvent {
            id: "evt_trial",
            user_id: coach,
            tenant_id: tenant,
            plan_tier: "professional",
            status: "trialing",
            after: 0,
        })
        .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the webhook refused a trialing coach seat"
    );
    let repos = &billing.res.common.repos;
    let stored = billing.stored(coach).await;
    assert_eq!(
        stored.user_status,
        UserStatus::Active,
        "bug: a trialing coach seat did not activate its account"
    );
    assert!(stored.manages_roster, "the seat's roster grant");
    assert!(
        repos
            .users
            .manages_roster_admin_grant(coach)
            .await
            .unwrap()
            .is_some(),
        "recorded, so the TrainingPeaks reconciler never takes it back"
    );
    assert!(
        repos.users.coaches_others(coach).await.unwrap(),
        "bug: a coach seat's account was not given the coaching role"
    );
    assert_eq!(
        approvals(&lines, coach).len(),
        1,
        "bug: a coach seat's activation was not announced exactly once"
    );
}

/// A tenant owned by `owner` holding the slug an approval gives `sign_up`'s
/// own tenant, so that tenant cannot be provisioned. Its id.
async fn take_the_slug_of(res: &ServerContext, sign_up: Uuid, owner: Uuid) -> TenantId {
    let tenant_id = TenantId::generate();
    res.common
        .repos
        .tenants
        .create(&Tenant {
            id: tenant_id,
            name: "in the way".to_owned(),
            slug: format!("user-{}", sign_up.as_simple()),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: owner,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    tenant_id
}

/// Remove the tenant `tenant_id` and its memberships, past the repository,
/// which has no delete.
async fn remove_tenant(res: &ServerContext, tenant_id: TenantId) {
    for statement in [
        "DELETE FROM tenant_users WHERE CAST(tenant_id AS TEXT) = $1",
        "DELETE FROM tenants WHERE CAST(id AS TEXT) = $1",
    ] {
        match res.agent.database.backend() {
            DatabaseBackend::SQLite(backend) => {
                sqlx::query(statement)
                    .bind(tenant_id.to_string())
                    .execute(backend.pool())
                    .await
                    .unwrap();
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(backend) => {
                sqlx::query(statement)
                    .bind(tenant_id.to_string())
                    .execute(backend.pool())
                    .await
                    .unwrap();
            }
        }
    }
}

/// A paid account whose tenant cannot be made (its slug is taken): the
/// approval is put back, the webhook answers non-2xx and records nothing, so
/// the provider sends the event again. Once the tenant can be made, the same
/// event finishes: active, one tenant of its own, announced once.
#[tokio::test]
async fn an_activation_that_cannot_make_the_tenant_is_retried_until_it_lands() {
    let billing = billing().await;
    // The event names a tenant that stays, so only the activation fails.
    let (squatter, squatters_tenant) = billing
        .account("squatter@example.com", UserStatus::Active, UserRole::User)
        .await;
    let sign_up = billing
        .stored_account(
            "no-tenant-yet@example.com",
            UserStatus::Pending,
            UserRole::User,
        )
        .await;
    let in_the_way = take_the_slug_of(&billing.res, sign_up.id, squatter).await;
    let event = PlanEvent {
        id: "evt_put_back",
        user_id: sign_up.id,
        tenant_id: squatters_tenant,
        plan_tier: "athlete_plus",
        status: "active",
        after: 0,
    };

    let (lines, _guard) = capture_logs();
    let status = billing.send(&event).await;

    assert!(
        !status.is_success(),
        "bug: an activation that did not land was answered {status}, so the provider never retries"
    );
    assert!(
        !billing.processed("evt_put_back").await,
        "bug: an unfinished event was recorded as processed"
    );
    assert_eq!(
        billing.stored(sign_up.id).await.user_status,
        UserStatus::Pending,
        "bug: an approval put back left the account active"
    );
    assert!(
        approvals(&lines, sign_up.id).is_empty(),
        "bug: an approval put back was announced"
    );

    remove_tenant(&billing.res, in_the_way).await;
    assert_eq!(
        billing.send(&event).await,
        StatusCode::OK,
        "the provider's retry finishes it"
    );
    assert!(
        billing.processed("evt_put_back").await,
        "bug: the retried event is not recorded once the activation landed"
    );
    assert_eq!(
        billing.stored(sign_up.id).await.user_status,
        UserStatus::Active,
        "bug: the retry did not activate the account"
    );
    let tenants = billing.tenants_of(sign_up.id).await;
    assert_eq!(tenants.len(), 1, "one tenant of its own");
    assert_ne!(
        tenants[0], in_the_way,
        "bug: the account was put in the tenant that blocked its first approval"
    );
    assert_eq!(
        approvals(&lines, sign_up.id).len(),
        1,
        "bug: the retried activation was not announced exactly once"
    );
}
