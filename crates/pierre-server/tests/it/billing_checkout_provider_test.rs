// ABOUTME: What the billing routes ask the provider for — the purchase, the live plans it checks first, a resume
// ABOUTME: A scripted provider records each call, and says whether two of one user's ever ran at once
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The platform decides what a checkout says about its buyer, and refuses a
//! second plan even when its own row has missed one the provider still bills.
//! These tests read the exact request a real provider would be sent.

#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_config::admin_types::ConfigScope;
use pierre_core::billing::prices::{BillingInterval, PriceBook};
use pierre_core::billing::{
    BillingProvider, CheckoutRequest, CheckoutResponse, EventEnvelope, ExtraAthletesRequest,
    ExtrasClosed, ExtrasOpened, ExtrasOpening, ExtrasSubscription, Invoice, LivePlan,
    PortalRequest, PortalResponse, ResumeResponse, SeatExtras, WebhookPayload,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Subscription, SubscriptionStatus, TenantId, User, UserTier};
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use tokio::time::sleep;
use uuid::Uuid;

use crate::common::{
    create_test_server_resources_with_billing_provider, create_test_user, generate_test_token,
};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::billing_switch::set_billing_open;

const PROVIDER: &str = "scripted";
const WEB_APP: &str = "http://localhost:8081";

/// A provider that records what it is asked, and answers each call slowly
/// enough for another one to overlap it when nothing stops it.
#[derive(Default)]
struct ScriptedBilling {
    live: Mutex<Vec<LivePlan>>,
    checkouts: Mutex<Vec<CheckoutRequest>>,
    resumed: Mutex<Vec<String>>,
    running: Mutex<usize>,
    most_running: Mutex<usize>,
}

impl ScriptedBilling {
    /// Stay busy for a moment, counting the calls running at once.
    async fn work(&self) {
        {
            let mut running = self.running.lock().unwrap();
            *running += 1;
            let mut most = self.most_running.lock().unwrap();
            *most = (*most).max(*running);
        }
        sleep(Duration::from_millis(60)).await;
        *self.running.lock().unwrap() -= 1;
    }

    fn only_checkout(&self) -> CheckoutRequest {
        let checkouts = self.checkouts.lock().unwrap();
        assert_eq!(checkouts.len(), 1, "exactly one checkout was expected");
        checkouts[0].clone()
    }
}

#[async_trait]
impl BillingProvider for ScriptedBilling {
    fn name(&self) -> &'static str {
        PROVIDER
    }

    async fn prices(&self) -> AppResult<Arc<PriceBook>> {
        PriceBook::catalogue().map(Arc::new)
    }

    async fn live_plans(&self, _provider_customer_id: &str) -> AppResult<Vec<LivePlan>> {
        Ok(self.live.lock().unwrap().clone())
    }

    async fn resume(&self, provider_subscription_id: &str) -> AppResult<ResumeResponse> {
        self.work().await;
        self.resumed
            .lock()
            .unwrap()
            .push(provider_subscription_id.to_owned());
        Ok(ResumeResponse {
            status: "active".to_owned(),
        })
    }

    async fn start_checkout(&self, req: &CheckoutRequest) -> AppResult<CheckoutResponse> {
        self.work().await;
        self.checkouts.lock().unwrap().push(req.clone());
        Ok(CheckoutResponse {
            checkout_url: "https://example.test/session".to_owned(),
        })
    }

    async fn open_portal(&self, _req: &PortalRequest) -> AppResult<PortalResponse> {
        self.work().await;
        Ok(PortalResponse {
            portal_url: "https://example.test/portal".to_owned(),
        })
    }

    async fn parse_webhook(&self, _payload: WebhookPayload<'_>) -> AppResult<EventEnvelope> {
        Err(AppError::internal("no webhook is part of these tests"))
    }

    async fn list_invoices(&self, _provider_customer_id: &str) -> AppResult<Vec<Invoice>> {
        Err(AppError::internal("no invoice is part of these tests"))
    }

    async fn set_extra_athletes(&self, _req: &ExtraAthletesRequest) -> AppResult<()> {
        Err(AppError::internal("no athlete is part of these tests"))
    }

    async fn open_extras(&self, req: &ExtrasOpening) -> AppResult<ExtrasOpened> {
        Err(AppError::internal(format!(
            "extra replies ({}) are not part of these tests",
            req.provider_customer_id
        )))
    }

    async fn add_seat_extras(&self, req: &SeatExtras) -> AppResult<ExtrasOpened> {
        Err(AppError::internal(format!(
            "extra replies ({}) are not part of these tests",
            req.provider_subscription_id
        )))
    }

    async fn close_extras(&self, provider_subscription_id: &str) -> AppResult<ExtrasClosed> {
        Err(AppError::internal(format!(
            "extra replies ({provider_subscription_id}) are not part of these tests"
        )))
    }

    async fn live_extras(&self, provider_customer_id: &str) -> AppResult<Vec<ExtrasSubscription>> {
        Err(AppError::internal(format!(
            "extra replies ({provider_customer_id}) are not part of these tests"
        )))
    }

    async fn report_extra_reply(
        &self,
        provider_customer_id: &str,
        turn_id: Uuid,
        _delivered_at: Timestamp,
    ) -> AppResult<()> {
        Err(AppError::internal(format!(
            "extra reply {turn_id} ({provider_customer_id}) is not part of these tests"
        )))
    }

    async fn extra_replies_counted(
        &self,
        provider_customer_id: &str,
        _from: Timestamp,
        _to: Timestamp,
    ) -> AppResult<u64> {
        Err(AppError::internal(format!(
            "extra replies ({provider_customer_id}) are not part of these tests"
        )))
    }
}

/// One signed-in buyer who owns their tenant, billed by a scripted provider.
struct Buyer {
    resources: Arc<ServerContext>,
    billing: Arc<ScriptedBilling>,
    user: User,
    tenant_id: TenantId,
    bearer: String,
}

impl Buyer {
    /// A buyer billing is closed to.
    async fn before_launch() -> Self {
        let billing = Arc::new(ScriptedBilling::default());
        let resources = create_test_server_resources_with_billing_provider(
            Arc::<ScriptedBilling>::clone(&billing),
        )
        .await
        .unwrap();
        let (user_id, user) = create_test_user(&resources.agent.database).await.unwrap();
        let tenants = &resources.common.repos.tenants;
        let tenant_id = tenants.list_for_user(user_id).await.unwrap()[0].id;
        let bearer = format!("Bearer {}", generate_test_token(&resources, &user).await);
        Self {
            resources,
            billing,
            user,
            tenant_id,
            bearer,
        }
    }

    async fn new() -> Self {
        let buyer = Self::before_launch().await;
        set_billing_open(&buyer.resources, ConfigScope::Global, true).await;
        buyer
    }

    fn router(&self) -> Router {
        pierre_routes_billing::billing_routes::<ServerContext>()
            .with_state(Arc::clone(&self.resources))
    }

    async fn post(&self, path: &str, body: &Value) -> AxumTestResponse {
        AxumTestRequest::post(path)
            .header("Authorization", &self.bearer)
            .json(body)
            .send(self.router())
            .await
    }

    async fn checkout(&self, choice: Value) -> AxumTestResponse {
        self.post("/api/billing/checkout", &checkout_body(choice))
            .await
    }

    /// Put a subscription in `status` on the buyer's row.
    async fn holds(&self, status: SubscriptionStatus) {
        let now = Timestamp::now();
        self.resources
            .common
            .repos
            .subscriptions
            .upsert_subscription(&Subscription {
                id: Uuid::new_v4(),
                tenant_id: self.tenant_id,
                user_id: self.user.id,
                provider: PROVIDER.to_owned(),
                provider_customer_id: "cus_buyer".to_owned(),
                provider_subscription_id: Some("sub_buyer".to_owned()),
                status,
                plan_tier: UserTier::Professional,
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
            .unwrap()
            .expect("the row is written");
    }
}

/// A checkout body with `choice` (a plan, an interval, a currency) in it.
fn checkout_body(choice: Value) -> Value {
    let mut body = json!({
        "success_url": format!("{WEB_APP}/billing?upgrade=success"),
        "cancel_url": format!("{WEB_APP}/billing?upgrade=cancel"),
    });
    let Value::Object(choice) = choice else {
        panic!("a checkout choice is an object, not {choice}");
    };
    body.as_object_mut().unwrap().extend(choice);
    body
}

/// Assert `response` refuses a second plan and points at the portal.
fn assert_sent_to_the_portal(response: AxumTestResponse, when: &str) {
    assert_eq!(
        response.status_code(),
        StatusCode::CONFLICT,
        "bug: a second plan could be bought {when}"
    );
    let body: Value = response.json();
    assert_eq!(
        body["details"]["action"], "open_billing_portal",
        "bug: the refusal {when} does not point at the portal: {body}"
    );
}

#[tokio::test]
async fn a_first_purchase_sends_the_choice_and_the_account() {
    let buyer = Buyer::new().await;
    let choice = json!({ "tier": "athlete_pro", "interval": "year", "currency": "EUR" });
    let response = buyer.checkout(choice).await;
    assert_eq!(response.status_code(), StatusCode::OK);
    let sent = buyer.billing.only_checkout();
    assert_eq!(sent.tier, UserTier::AthletePro);
    assert_eq!(sent.interval, BillingInterval::Year);
    assert_eq!(sent.currency, "eur");
    assert_eq!(sent.user_id, buyer.user.id.to_string());
    assert_eq!(sent.tenant_id, buyer.tenant_id.to_string());
    assert_eq!(
        sent.customer_email.as_deref(),
        Some(buyer.user.email.as_str()),
        "bug: a first purchase does not carry the account's email"
    );
    assert_eq!(sent.locale, buyer.user.locale);
    assert_eq!(sent.provider_customer_id, None);
    assert_eq!(sent.ended_subscription_id, None);
}

#[tokio::test]
async fn a_returning_buyer_is_the_same_customer_making_a_new_purchase() {
    let buyer = Buyer::new().await;
    buyer.holds(SubscriptionStatus::Canceled).await;
    let response = buyer.checkout(json!({ "tier": "athlete_plus" })).await;
    assert_eq!(response.status_code(), StatusCode::OK);
    let sent = buyer.billing.only_checkout();
    assert_eq!(sent.provider_customer_id.as_deref(), Some("cus_buyer"));
    assert_eq!(
        sent.ended_subscription_id.as_deref(),
        Some("sub_buyer"),
        "bug: buying again can be answered with the session already paid"
    );
    assert_eq!(sent.customer_email, None);
}

#[tokio::test]
async fn the_visitors_country_picks_the_currency_unless_they_do() {
    for (country, chosen, currency) in [
        (None, None, "usd"),
        (Some("CA"), None, "cad"),
        (Some("CA"), Some("usd"), "usd"),
    ] {
        let buyer = Buyer::new().await;
        let mut choice = json!({ "tier": "athlete_plus" });
        if let Some(chosen) = chosen {
            choice["currency"] = json!(chosen);
        }
        let mut request = AxumTestRequest::post("/api/billing/checkout")
            .header("Authorization", &buyer.bearer)
            .json(&checkout_body(choice));
        if let Some(country) = country {
            request = request.header("x-client-region", country);
        }
        let response = request.send(buyer.router()).await;
        assert_eq!(response.status_code(), StatusCode::OK);
        assert_eq!(
            buyer.billing.only_checkout().currency,
            currency,
            "bug: a visitor from {country:?} choosing {chosen:?} is billed in another currency"
        );
    }
}

#[tokio::test]
async fn what_is_not_sold_is_refused_before_the_provider_is_asked() {
    let buyer = Buyer::new().await;
    for choice in [
        json!({ "tier": "gold" }),
        json!({ "tier": "starter" }),
        json!({ "tier": "enterprise" }),
        json!({ "tier": "professional", "interval": "year" }),
        json!({ "tier": "athlete_plus", "currency": "jpy" }),
    ] {
        let response = buyer.checkout(choice.clone()).await;
        assert_eq!(
            response.status_code(),
            StatusCode::BAD_REQUEST,
            "bug: {choice} was not refused as a bad request"
        );
    }
    assert!(
        buyer.billing.checkouts.lock().unwrap().is_empty(),
        "bug: the provider was asked for something nobody sells"
    );
}

#[tokio::test]
async fn a_plan_the_provider_still_bills_blocks_a_second_one_the_row_has_missed() {
    let buyer = Buyer::new().await;
    buyer.holds(SubscriptionStatus::Canceled).await;
    buyer.billing.live.lock().unwrap().push(LivePlan {
        provider_subscription_id: "sub_missed".to_owned(),
        status: "active".to_owned(),
    });
    let response = buyer.checkout(json!({ "tier": "athlete_plus" })).await;
    assert_sent_to_the_portal(response, "beside one the provider still bills");
    assert!(buyer.billing.checkouts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn one_users_calls_to_the_provider_never_overlap() {
    let portal = json!({ "return_url": format!("{WEB_APP}/billing") });
    let nothing = json!({});

    let returning = Buyer::new().await;
    returning.holds(SubscriptionStatus::Canceled).await;
    let (first, second, opened) = tokio::join!(
        returning.checkout(json!({ "tier": "athlete_plus" })),
        returning.checkout(json!({ "tier": "athlete_pro" })),
        returning.post("/api/billing/portal", &portal),
    );
    let paused = Buyer::new().await;
    paused.holds(SubscriptionStatus::Paused).await;
    let (resumed, managed) = tokio::join!(
        paused.post("/api/billing/resume", &nothing),
        paused.post("/api/billing/portal", &portal),
    );

    for response in [first, second, opened, resumed, managed] {
        assert_eq!(response.status_code(), StatusCode::OK);
    }
    for buyer in [returning, paused] {
        assert_eq!(
            *buyer.billing.most_running.lock().unwrap(),
            1,
            "bug: two of one user's calls to the provider ran at once"
        );
    }
}

#[tokio::test]
async fn only_a_paused_plan_is_resumed() {
    for status in [SubscriptionStatus::Active, SubscriptionStatus::Canceled] {
        let buyer = Buyer::new().await;
        buyer.holds(status).await;
        let response = buyer.post("/api/billing/resume", &json!({})).await;
        assert_eq!(
            response.status_code(),
            StatusCode::BAD_REQUEST,
            "bug: a plan in {status:?} was resumed"
        );
        assert!(
            buyer.billing.resumed.lock().unwrap().is_empty(),
            "bug: the provider was asked to resume a plan in {status:?}"
        );
    }
}

#[tokio::test]
async fn a_paused_subscriber_resumes_their_own_plan_even_while_billing_is_closed() {
    let buyer = Buyer::before_launch().await;
    let nothing = json!({});
    let response = buyer.post("/api/billing/resume", &nothing).await;
    assert_eq!(
        response.status_code(),
        StatusCode::NOT_FOUND,
        "bug: an account with no plan resumed one"
    );

    buyer.holds(SubscriptionStatus::Paused).await;
    let response = buyer.post("/api/billing/resume", &nothing).await;
    assert_eq!(response.status_code(), StatusCode::OK);
    let body: Value = response.json();
    assert_eq!(body, json!({ "status": "active" }));
    assert_eq!(*buyer.billing.resumed.lock().unwrap(), ["sub_buyer"]);
    let users = &buyer.resources.common.repos.users;
    assert_eq!(
        users.get_global(buyer.user.id).await.unwrap().unwrap().tier,
        buyer.user.tier,
        "bug: the tier moved before the provider's webhook said the plan is active"
    );

    let response = AxumTestRequest::post("/api/billing/resume")
        .json(&nothing)
        .send(buyer.router())
        .await;
    assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);
}
