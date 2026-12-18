// ABOUTME: GET and PUT /api/billing/extra-replies over the real billing router: caps, a coach seat, a support session (carnet#1062)
// ABOUTME: Opting out always works, opting in needs a cap and billing open, and an alpha account is told none are sold

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The payer's own choice decides what they are billed for, so every case
//! here is one where the route could bill somebody who did not choose it,
//! or keep billing somebody who chose to stop.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::http::StatusCode;
use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_config::admin_types::ConfigScope;
use pierre_core::billing::ExtrasRefusal;
use pierre_core::models::{
    Subscription, SubscriptionStatus, UserCohort, UserCohortGrant, UserTier,
};
use pierre_database::repositories::ExtrasSettings;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::{
    create_test_server_resources, create_test_server_resources_with_billing_provider,
    create_test_tenant,
};
use crate::extra_replies_test::ScriptedExtras;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::billing_switch::set_billing_open;
use crate::helpers::impersonation::{
    assert_refusal_audited, assert_support_refused, impersonation_of,
};
use crate::helpers::notify_capture::{capture_notify, named, only};

/// What a refused support session is audited as attempting.
const ATTEMPTED: &str = "change extra replies";

/// A payer on a plan of `tier` in `status`, with their own session and an
/// admin's support session on them.
struct Account {
    resources: Arc<ServerContext>,
    id: Uuid,
    session: String,
    support: String,
}

async fn account(tier: UserTier, status: SubscriptionStatus) -> Account {
    account_over(create_test_server_resources().await.unwrap(), tier, status).await
}

/// [`account`] on `resources`, whose billing provider the caller chose.
async fn account_over(
    resources: Arc<ServerContext>,
    tier: UserTier,
    status: SubscriptionStatus,
) -> Account {
    let email = format!("extras-route-{}@example.com", Uuid::new_v4());
    let (user, token) = create_test_tenant(&resources, &email).await.unwrap();
    let repos = &resources.common.repos;
    repos.users.set_tier(user.id, tier.clone()).await.unwrap();
    let tenant_id = repos.tenants.list_for_user(user.id).await.unwrap()[0].id;
    let now = Timestamp::now();
    repos
        .subscriptions
        .upsert_subscription(&Subscription {
            id: Uuid::new_v4(),
            tenant_id,
            user_id: user.id,
            provider: resources.billing.billing_provider.name().to_owned(),
            provider_customer_id: format!("cus_{}", user.id.simple()),
            provider_subscription_id: Some(format!("sub_plan_{}", user.id.simple())),
            status,
            plan_tier: tier,
            current_period_start: Some(now - Elapsed::days(3)),
            current_period_end: Some(now + Elapsed::days(27)),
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
        .expect("test setup: the plan row is written");
    let session = format!("Bearer {token}");
    let support = impersonation_of(&resources, &session).await;
    Account {
        resources,
        id: user.id,
        session,
        support,
    }
}

impl Account {
    fn routes(&self) -> Router {
        pierre_routes_billing::billing_routes::<ServerContext>()
            .with_state(Arc::clone(&self.resources))
    }

    async fn put(&self, bearer: &str, body: &Value) -> AxumTestResponse {
        AxumTestRequest::put("/api/billing/extra-replies")
            .header("authorization", bearer)
            .json(body)
            .send(self.routes())
            .await
    }

    async fn get(&self) -> Value {
        let response = AxumTestRequest::get("/api/billing/extra-replies")
            .header("authorization", &self.session)
            .send(self.routes())
            .await;
        assert_eq!(
            response.status_code(),
            StatusCode::OK,
            "the payer reads their extra replies: {}",
            response.body_text()
        );
        response.json()
    }

    async fn settings(&self) -> Option<ExtrasSettings> {
        self.resources
            .common
            .repos
            .reply_overage_settings
            .get(self.id)
            .await
            .unwrap()
    }

    async fn billing_open(&self, open: bool) {
        set_billing_open(&self.resources, ConfigScope::Global, open).await;
    }
}

fn status(response: &AxumTestResponse, expected: StatusCode, what: &str) {
    assert_eq!(
        response.status_code(),
        expected,
        "{what}: {}",
        response.body_text()
    );
}

#[tokio::test]
async fn opting_in_needs_a_cap() {
    let plus = account(UserTier::AthletePlus, SubscriptionStatus::Active).await;
    plus.billing_open(true).await;

    for (cap, why) in [
        (Value::Null, "no cap"),
        (json!(0), "a cap of zero"),
        (json!(10_001), "a cap past 10,000"),
    ] {
        let response = plus
            .put(
                &plus.session,
                &json!({ "enabled": true, "monthly_cap": cap }),
            )
            .await;
        status(
            &response,
            StatusCode::BAD_REQUEST,
            &format!("bug: a Plus payer opted in with {why}"),
        );
    }
    assert!(
        plus.settings().await.is_none_or(|row| !row.enabled),
        "bug: a refused opt-in was stored"
    );

    let response = plus
        .put(
            &plus.session,
            &json!({ "enabled": true, "monthly_cap": 50 }),
        )
        .await;
    status(
        &response,
        StatusCode::OK,
        "bug: an opt-in with a cap is refused",
    );
    let view: Value = response.json();
    assert_eq!(
        (
            &view["enabled"],
            &view["monthly_cap"],
            &view["cap_required"]
        ),
        (&json!(true), &json!(50), &json!(true)),
        "bug: the opt-in does not read back as chosen: {view}"
    );
    assert_eq!(
        view["unit_price"]["usd"],
        json!(30),
        "bug: a Plus payer is not shown the Plus price: {view}"
    );
}

#[tokio::test]
async fn a_coach_cannot_turn_extras_off_or_write_enabled() {
    let coach = account(UserTier::Professional, SubscriptionStatus::Active).await;
    coach.billing_open(true).await;

    let response = coach
        .put(
            &coach.session,
            &json!({ "enabled": false, "monthly_cap": null }),
        )
        .await;
    status(
        &response,
        StatusCode::BAD_REQUEST,
        "bug: a coach seat's automatic extra replies were turned off",
    );

    let response = coach
        .put(
            &coach.session,
            &json!({ "enabled": true, "monthly_cap": 20 }),
        )
        .await;
    status(&response, StatusCode::OK, "bug: a coach cannot set a cap");
    let view: Value = response.json();
    assert_eq!(
        (&view["automatic"], &view["monthly_cap"], &view["enabled"]),
        (&json!(true), &json!(20), &json!(false)),
        "bug: a coach's cap does not read back, or their PUT wrote the Plus opt-in: {view}"
    );
    let row = coach
        .settings()
        .await
        .expect("bug: the coach's cap was not stored");
    assert!(
        !row.enabled,
        "bug: a coach's PUT wrote the Plus opt-in, which a later Plus plan would read"
    );
    assert_eq!(
        row.monthly_cap_units,
        Some(20),
        "bug: the coach's cap was not stored"
    );
}

#[tokio::test]
async fn a_support_session_cannot_change_extras() {
    let plus = account(UserTier::AthletePlus, SubscriptionStatus::Active).await;
    plus.billing_open(true).await;
    let opt_in = json!({ "enabled": true, "monthly_cap": 50 });

    let response = plus.put(&plus.support, &opt_in).await;
    assert_support_refused(response.status(), &response.body_text(), ATTEMPTED);
    assert_refusal_audited(&plus.resources, plus.id, ATTEMPTED).await;
    assert!(
        plus.settings().await.is_none(),
        "bug: a support session's opt-in was stored"
    );

    let response = plus.put(&plus.session, &opt_in).await;
    status(
        &response,
        StatusCode::OK,
        "bug: the payer's own opt-in is refused",
    );
}

#[tokio::test]
async fn opting_out_works_while_billing_is_closed() {
    let plus = account(UserTier::AthletePlus, SubscriptionStatus::Active).await;
    plus.billing_open(false).await;
    let now = Timestamp::now();
    let mut row = ExtrasSettings::off(plus.id, now);
    row.enabled = true;
    row.monthly_cap_units = Some(50);
    plus.resources
        .common
        .repos
        .reply_overage_settings
        .save(&row)
        .await
        .unwrap();

    let response = plus
        .put(
            &plus.session,
            &json!({ "enabled": false, "monthly_cap": 50 }),
        )
        .await;
    status(
        &response,
        StatusCode::OK,
        "bug: an opt-out is refused while billing is closed",
    );
    let stored = plus.settings().await.expect("the payer's row exists");
    assert!(!stored.enabled, "bug: the opt-out was not stored");
    assert_eq!(
        stored.monthly_cap_units,
        Some(50),
        "bug: an opt-out cleared the cap a closing subscription still needs"
    );

    let response = plus
        .put(
            &plus.session,
            &json!({ "enabled": true, "monthly_cap": 50 }),
        )
        .await;
    status(
        &response,
        StatusCode::FORBIDDEN,
        "bug: an opt-in passes while billing is closed",
    );
    assert!(
        response.body_text().contains("billing_closed"),
        "bug: the refusal does not say billing is closed: {}",
        response.body_text()
    );
}

#[tokio::test]
async fn an_alpha_account_is_told_extras_are_not_sold() {
    let plus = account(UserTier::AthletePlus, SubscriptionStatus::Active).await;
    plus.billing_open(true).await;
    plus.resources
        .common
        .repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            user_id: plus.id,
            cohort: UserCohort::Alpha,
            granted_at: Timestamp::now() - Elapsed::days(1),
            until_at: None,
            granted_by: None,
            note: None,
        })
        .await
        .unwrap();

    let view = plus.get().await;
    assert_eq!(
        (&view["state"], &view["unavailable_reason"]),
        (&json!("unavailable"), &json!("cohort")),
        "bug: an alpha account is not told extra replies are not sold to it: {view}"
    );

    let response = plus
        .put(
            &plus.session,
            &json!({ "enabled": true, "monthly_cap": 50 }),
        )
        .await;
    status(
        &response,
        StatusCode::BAD_REQUEST,
        "bug: an alpha account opted in to extra replies",
    );
    assert!(
        response.body_text().contains("cohort"),
        "bug: the refusal does not name the grant: {}",
        response.body_text()
    );
    assert!(
        plus.settings().await.is_none_or(|row| !row.enabled),
        "bug: an alpha account's opt-in was stored"
    );
}

#[tokio::test]
async fn a_missing_payment_method_is_shown_until_a_put_asks_again() {
    let plus = account(UserTier::AthletePlus, SubscriptionStatus::Active).await;
    plus.billing_open(true).await;
    // The provider refused the opt-in: the customer has no card to bill.
    let mut refused = ExtrasSettings::off(plus.id, Timestamp::now());
    refused.enabled = true;
    refused.monthly_cap_units = Some(50);
    refused.price_key = Some("reply_overage_plus".to_owned());
    refused.refused_for = Some(ExtrasRefusal::NoPaymentMethod);
    refused.last_error = Some("the customer has no payment method".to_owned());
    plus.resources
        .common
        .repos
        .reply_overage_settings
        .save(&refused)
        .await
        .unwrap();

    let view = plus.get().await;
    assert_eq!(
        (&view["state"], &view["unavailable_reason"]),
        (&json!("unavailable"), &json!("no_payment_method")),
        "bug: a payer the provider refused for a missing card is not told to add one: {view}"
    );

    // The payer added a card and opts in again: the provider is asked again.
    let response = plus
        .put(
            &plus.session,
            &json!({ "enabled": true, "monthly_cap": 50 }),
        )
        .await;
    status(
        &response,
        StatusCode::OK,
        "bug: an opt-in after a missing card is refused",
    );
    let asked = plus.settings().await.expect("the payer's row exists");
    assert_ne!(
        asked.refused_for,
        Some(ExtrasRefusal::NoPaymentMethod),
        "bug: the opt-in kept the old refusal instead of asking the provider again"
    );
    assert_ne!(
        plus.get().await["unavailable_reason"],
        json!("no_payment_method"),
        "bug: the payer is still told to add a card once the provider was asked again"
    );

    let response = plus
        .put(
            &plus.session,
            &json!({ "enabled": false, "monthly_cap": 50 }),
        )
        .await;
    status(&response, StatusCode::OK, "bug: the opt-out is refused");
    assert_eq!(
        plus.settings()
            .await
            .expect("the payer's row exists")
            .refused_for,
        None,
        "bug: an opt-out keeps a refusal no provider answer stands behind"
    );
}

#[tokio::test]
async fn a_change_that_landed_is_answered_though_the_price_list_cannot_be_read() {
    let provider = Arc::new(ScriptedExtras::default());
    let resources =
        create_test_server_resources_with_billing_provider(Arc::<ScriptedExtras>::clone(&provider))
            .await
            .unwrap();
    let plus = account_over(resources, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    plus.billing_open(true).await;
    provider.prices_unreadable.store(true, Ordering::SeqCst);

    let response = plus
        .put(
            &plus.session,
            &json!({ "enabled": true, "monthly_cap": 50 }),
        )
        .await;
    status(
        &response,
        StatusCode::OK,
        "bug: an opt-in that was recorded is answered with an error",
    );
    let view: Value = response.json();
    assert_eq!(
        (&view["enabled"], &view["unit_price"]),
        (&json!(true), &Value::Null),
        "bug: the answer to a recorded opt-in does not say it landed: {view}"
    );
    assert!(
        plus.settings().await.is_some_and(|row| row.enabled),
        "test setup: the opt-in is stored"
    );

    let read = AxumTestRequest::get("/api/billing/extra-replies")
        .header("authorization", &plus.session)
        .send(plus.routes())
        .await;
    assert_ne!(
        read.status_code(),
        StatusCode::OK,
        "bug: a read shows no unit price as if the plan sold none: {}",
        read.body_text()
    );
}

#[tokio::test]
async fn an_opt_in_the_plan_never_sells_announces_refused_by_plan() {
    let plus = account(UserTier::AthletePlus, SubscriptionStatus::Active).await;
    plus.billing_open(true).await;
    plus.resources
        .common
        .repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            user_id: plus.id,
            cohort: UserCohort::Alpha,
            granted_at: Timestamp::now() - Elapsed::days(1),
            until_at: None,
            granted_by: None,
            note: None,
        })
        .await
        .unwrap();
    let tenant_id = plus
        .resources
        .common
        .repos
        .subscriptions
        .get_subscription_by_user(plus.id)
        .await
        .unwrap()
        .expect("test setup: the plan row exists")
        .tenant_id;
    let (events, _guard) = capture_notify();

    let response = plus
        .put(
            &plus.session,
            &json!({ "enabled": true, "monthly_cap": 50 }),
        )
        .await;
    status(
        &response,
        StatusCode::BAD_REQUEST,
        "test setup: an alpha account's opt-in is refused",
    );
    let refused = only(&events, "extra_replies.refused");
    assert_eq!(
        (
            refused.field("refused_by"),
            refused.field("cause"),
            refused.field("plan_tier"),
            refused.field("tenant_id"),
            refused.field("user_id"),
        ),
        (
            "plan",
            "cohort",
            "athlete_plus",
            tenant_id.to_string().as_str(),
            plus.id.to_string().as_str(),
        ),
        "bug: an opt-in the plan never sells is not announced as the plan's refusal"
    );
    assert!(
        named(&events, "extra_replies.turned_on").is_empty(),
        "bug: a refused opt-in was announced as turned on"
    );
}
