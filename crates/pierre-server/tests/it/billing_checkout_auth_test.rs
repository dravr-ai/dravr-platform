// ABOUTME: Pins that POST /api/billing/{checkout,portal} take their identity from the bearer token, never the body
// ABOUTME: An anonymous caller gets 401; a body naming another user or tenant is ignored; the portal customer is the caller's own row
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Until 2026-09-18 both handlers deserialized the provider input straight
//! off the wire and took no `AuthenticatedUser`, so an anonymous caller
//! could start a checkout attaching a paid tier to any tenant, and open the
//! hosted portal of any customer id it could guess (carnet#458). These
//! tests post through the real router with the `DummyProvider`, whose
//! deterministic URLs echo back exactly the ids the handler resolved, and
//! check both halves: the status, and whose identity reached the provider.

#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::helpers;
use crate::legal_gate;

use std::sync::Arc;

use axum::http::StatusCode;
use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_config::admin_types::ConfigScope;
use pierre_config::cohorts::{
    BILLING_WINDOW_END_KEY, FOUNDING_MONTHS_KEY, FOUNDING_PERCENT_OFF_KEY,
};
use pierre_core::billing::dummy::DUMMY_PROVIDER_NAME;
use pierre_core::models::{
    Subscription, SubscriptionStatus, Tenant, TenantId, User, UserCohort, UserCohortGrant,
    UserStatus, UserTier,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_test_support::account::delete_account;
use serde_json::{json, Value};
use uuid::Uuid;

use common::{
    create_test_server_resources, create_test_user, create_test_user_with_email,
    generate_test_token,
};
use helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use helpers::billing_switch::{configure_billing, set_billing_open};
use helpers::impersonation::{assert_refusal_audited, assert_support_refused, impersonation_of};
use helpers::notify_capture::{capture_notify, only};

/// One user who owns one tenant, the billing router over the shared resources,
/// and a bearer token whose `active_tenant_id` claim names that tenant.
struct Fixture {
    resources: Arc<ServerContext>,
    user: User,
    user_id: Uuid,
    tenant_id: TenantId,
    bearer: String,
}

impl Fixture {
    /// The fixture with billing open to everyone.
    async fn new() -> Self {
        let fixture = Self::with_billing_unset().await;
        set_billing_open(&fixture.resources, ConfigScope::Global, true).await;
        fixture
    }

    /// The fixture on a server whose billing switch nobody has set.
    async fn with_billing_unset() -> Self {
        let resources = create_test_server_resources()
            .await
            .expect("server resources");
        let (user_id, user) = create_test_user(&resources.agent.database)
            .await
            .expect("test user");
        let tenant_id = resources
            .common
            .repos
            .tenants
            .list_for_user(user_id)
            .await
            .unwrap()[0]
            .id;
        let token = generate_test_token(&resources, &user).await;
        Self {
            resources,
            user,
            user_id,
            tenant_id,
            bearer: format!("Bearer {token}"),
        }
    }

    fn router(&self) -> Router {
        pierre_routes_billing::billing_routes::<ServerContext>()
            .with_state(Arc::clone(&self.resources))
    }

    /// A bearer token for the same user whose session is on `tenant`, or on
    /// none.
    fn bearer_on(&self, tenant: Option<TenantId>) -> String {
        let token = self
            .resources
            .auth
            .auth_manager
            .generate_token_with_tenant(
                &self.user,
                &self.resources.auth.jwks_manager,
                tenant.map(|id| id.to_string()),
            )
            .unwrap();
        format!("Bearer {token}")
    }

    /// Join the fixture user to a tenant somebody else owns.
    async fn join_anothers_tenant(&self) -> TenantId {
        let (owner_id, _) = create_test_user_with_email(
            &self.resources.agent.database,
            &format!("owner-{}@example.com", Uuid::new_v4()),
        )
        .await
        .unwrap();
        let tenant = Tenant::new(
            "Another's".to_owned(),
            format!("anothers-{}", Uuid::new_v4()),
            None,
            "starter".to_owned(),
            owner_id,
        );
        let repos = &self.resources.common.repos;
        repos.tenants.create(&tenant).await.unwrap();
        repos
            .users
            .update_tenant_id(self.user_id, tenant.id)
            .await
            .unwrap();
        tenant.id
    }

    /// The answer to a valid checkout sent with `bearer`.
    async fn checkout_as(&self, bearer: &str) -> AxumTestResponse {
        AxumTestRequest::post("/api/billing/checkout")
            .header("Authorization", bearer)
            .json(&checkout_body())
            .send(self.router())
            .await
    }

    /// Seed an entitled subscription row for the fixture user under the
    /// dummy provider and return the provider customer id it carries.
    async fn seed_subscription(&self) -> String {
        let customer_id = format!("cus_own_{}", Uuid::new_v4().simple());
        let now = Timestamp::now();
        let sub = Subscription {
            id: Uuid::new_v4(),
            tenant_id: self.tenant_id,
            user_id: self.user_id,
            provider: DUMMY_PROVIDER_NAME.to_owned(),
            provider_customer_id: customer_id.clone(),
            provider_subscription_id: Some(format!("sub_own_{}", Uuid::new_v4().simple())),
            status: SubscriptionStatus::Active,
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
        };
        let stored = self
            .resources
            .common
            .repos
            .subscriptions
            .upsert_subscription(&sub)
            .await
            .unwrap()
            .expect("the write is applied");
        assert_eq!(
            stored.provider_customer_id, customer_id,
            "seeded row round-trips"
        );
        customer_id
    }

    /// End the seeded subscription, a minute later by the provider's clock.
    async fn end_subscription(&self) {
        let repos = &self.resources.common.repos;
        let mut row = repos
            .subscriptions
            .get_subscription_by_user(self.user_id)
            .await
            .unwrap()
            .unwrap();
        row.status = SubscriptionStatus::Canceled;
        row.canceled_at = Some(Timestamp::now());
        row.last_event_at = Some(Timestamp::now() + Elapsed::minutes(1));
        repos
            .subscriptions
            .upsert_subscription(&row)
            .await
            .unwrap()
            .expect("the cancel is applied");
    }

    /// The fixture user's own `GET /api/billing/subscription`.
    async fn read_subscription(&self) -> AxumTestResponse {
        AxumTestRequest::get("/api/billing/subscription")
            .header("Authorization", &self.bearer)
            .send(self.router())
            .await
    }

    /// Move the fixture user to `status`: its session stays the same.
    async fn park(&self, status: UserStatus) {
        self.resources
            .common
            .repos
            .users
            .update_status(self.user_id, status, None)
            .await
            .unwrap();
    }

    /// Put the fixture user in `cohort`, ending at `until_at`.
    async fn join_cohort(&self, cohort: UserCohort, until_at: Option<Timestamp>) {
        self.resources
            .common
            .repos
            .user_cohorts
            .upsert(&UserCohortGrant {
                user_id: self.user_id,
                cohort,
                granted_at: Timestamp::now() - Elapsed::days(60),
                until_at,
                granted_by: None,
                note: None,
            })
            .await
            .unwrap();
    }

    /// Make the user an alpha tester whose membership has ended, in a launch
    /// window that has not: the offer is what follows the membership.
    async fn join_alpha_during_the_launch(&self) {
        self.join_cohort(UserCohort::Alpha, Some(Timestamp::now() - Elapsed::days(1)))
            .await;
        configure_billing(
            &self.resources,
            ConfigScope::Global,
            BILLING_WINDOW_END_KEY,
            json!("2099-12-31"),
        )
        .await;
    }

    /// The checkout URL the dummy provider answers for the fixture user
    /// buying `tier`.
    async fn checkout_url(&self, tier: &str) -> String {
        let mut body = checkout_body();
        body["tier"] = json!(tier);
        let resp = AxumTestRequest::post("/api/billing/checkout")
            .header("Authorization", &self.bearer)
            .json(&body)
            .send(self.router())
            .await;
        assert_eq!(resp.status_code(), StatusCode::OK);
        let body: Value = resp.json();
        body["checkout_url"]
            .as_str()
            .expect("checkout_url is a string")
            .to_owned()
    }
}

/// The origin the test server serves its web app from. With no `FRONTEND_URL`
/// the first-party web origins hold only the issuer's, which
/// `OAuth2ServerConfig::default` puts here; a billing return URL must land on
/// one of them.
const WEB_APP: &str = "http://localhost:8081";

fn checkout_body() -> Value {
    json!({
        "tier": "professional",
        "success_url": format!("{WEB_APP}/billing?upgrade=success"),
        "cancel_url": format!("{WEB_APP}/billing?upgrade=cancel")
    })
}

#[tokio::test]
async fn checkout_without_a_token_is_unauthorized() {
    let fx = Fixture::new().await;
    let resp = AxumTestRequest::post("/api/billing/checkout")
        .json(&checkout_body())
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::UNAUTHORIZED,
        "an anonymous caller must not reach the billing provider"
    );
}

#[tokio::test]
async fn checkout_names_the_token_user_and_tenant() {
    let fx = Fixture::new().await;
    let resp = AxumTestRequest::post("/api/billing/checkout")
        .header("Authorization", &fx.bearer)
        .json(&checkout_body())
        .send(fx.router())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);

    let body: Value = resp.json();
    let url = body["checkout_url"]
        .as_str()
        .expect("checkout_url is a string");
    assert!(
        url.starts_with("https://example.test/checkout?"),
        "dummy provider URL, got {url}"
    );
    assert!(
        url.contains("tier=professional"),
        "tier from the body: {url}"
    );
    assert!(
        url.contains(&format!("user={}", fx.user_id)),
        "user must be the token's subject: {url}"
    );
    assert!(
        url.contains(&format!("tenant={}", fx.tenant_id)),
        "tenant must be the one the token's user owns: {url}"
    );
}

#[tokio::test]
async fn checkout_ignores_a_smuggled_user_and_tenant() {
    let fx = Fixture::new().await;
    let other_user = Uuid::new_v4();
    let other_tenant = Uuid::new_v4();
    let mut body = checkout_body();
    body["user_id"] = json!(other_user.to_string());
    body["tenant_id"] = json!(other_tenant.to_string());

    let resp = AxumTestRequest::post("/api/billing/checkout")
        .header("Authorization", &fx.bearer)
        .json(&body)
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::OK,
        "a stale client that still sends identity keys keeps working"
    );

    let body: Value = resp.json();
    let url = body["checkout_url"]
        .as_str()
        .expect("checkout_url is a string");
    assert!(
        url.contains(&format!("user={}", fx.user_id)),
        "the body's user_id must not override the token: {url}"
    );
    assert!(
        url.contains(&format!("tenant={}", fx.tenant_id)),
        "the body's tenant_id must not override the token: {url}"
    );
    assert!(
        !url.contains(&other_user.to_string()) && !url.contains(&other_tenant.to_string()),
        "no smuggled id may reach the provider: {url}"
    );
}

#[tokio::test]
async fn checkout_without_a_tenant_claim_names_the_users_own_tenant() {
    let fx = Fixture::new().await;
    let resp = AxumTestRequest::post("/api/billing/checkout")
        .header("Authorization", &fx.bearer_on(None))
        .json(&checkout_body())
        .send(fx.router())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);

    let body: Value = resp.json();
    let url = body["checkout_url"]
        .as_str()
        .expect("checkout_url is a string");
    assert!(
        url.contains(&format!("tenant={}", fx.tenant_id)),
        "a token without a tenant claim still checks out on the user's tenant: {url}"
    );
    assert!(
        url.contains(&format!("user={}", fx.user_id)),
        "user must still be the token's subject: {url}"
    );
}

#[tokio::test]
async fn a_buyer_working_in_anothers_tenant_checks_out_on_their_own() {
    let fx = Fixture::new().await;
    let anothers = fx.join_anothers_tenant().await;
    let resp = fx.checkout_as(&fx.bearer_on(Some(anothers))).await;
    assert_eq!(
        resp.status_code(),
        StatusCode::OK,
        "bug: a member of another's tenant cannot check out"
    );

    let body: Value = resp.json();
    let url = body["checkout_url"]
        .as_str()
        .expect("checkout_url is a string");
    assert!(
        url.contains(&format!("tenant={}", fx.tenant_id)) && !url.contains(&anothers.to_string()),
        "bug: the subscription attaches to a tenant the buyer does not own: {url}"
    );
}

/// Assert `resp` is the refusal of a purchase while billing is closed.
fn assert_billing_closed(resp: AxumTestResponse, when: &str) {
    assert_eq!(
        resp.status_code(),
        StatusCode::FORBIDDEN,
        "bug: a checkout went through {when}"
    );
    let body: Value = resp.json();
    assert_eq!(
        body["details"]["reason"], "billing_closed",
        "bug: the checkout {when} was refused for another reason: {body}"
    );
}

#[tokio::test]
async fn checkout_is_refused_until_billing_is_opened() {
    let fx = Fixture::with_billing_unset().await;
    assert_billing_closed(
        fx.checkout_as(&fx.bearer).await,
        "on a server nobody opened",
    );

    set_billing_open(&fx.resources, ConfigScope::Global, true).await;
    assert_eq!(
        fx.checkout_as(&fx.bearer).await.status_code(),
        StatusCode::OK,
        "bug: opening billing did not open checkout"
    );

    set_billing_open(&fx.resources, ConfigScope::Global, false).await;
    assert_billing_closed(fx.checkout_as(&fx.bearer).await, "after billing closed");
}

/// The switch stops purchases, not what is already bought: a subscriber still
/// reads their subscription and reaches the portal to pay, change or cancel.
#[tokio::test]
async fn a_closed_switch_leaves_an_existing_subscription_manageable() {
    let fx = Fixture::with_billing_unset().await;
    let customer_id = fx.seed_subscription().await;

    let resp = AxumTestRequest::get("/api/billing/subscription")
        .header("Authorization", &fx.bearer)
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::OK,
        "bug: closing billing hid a subscription that exists"
    );
    let body: Value = resp.json();
    assert_eq!(
        body["provider_customer_id"], customer_id,
        "bug: the subscription read is not the caller's: {body}"
    );

    let resp = AxumTestRequest::post("/api/billing/portal")
        .header("Authorization", &fx.bearer)
        .json(&json!({ "return_url": format!("{WEB_APP}/billing") }))
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::OK,
        "bug: closing billing locked a subscriber out of the portal"
    );
}

#[tokio::test]
async fn an_accounts_own_switch_wins_over_the_system_wide_one() {
    let fx = Fixture::with_billing_unset().await;
    let user = fx.user_id.to_string();
    let (_, other) = create_test_user_with_email(
        &fx.resources.agent.database,
        &format!("other-{}@example.com", Uuid::new_v4()),
    )
    .await
    .unwrap();
    let other_bearer = format!(
        "Bearer {}",
        generate_test_token(&fx.resources, &other).await
    );

    set_billing_open(&fx.resources, ConfigScope::User(&user), true).await;
    assert_eq!(
        fx.checkout_as(&fx.bearer).await.status_code(),
        StatusCode::OK,
        "bug: the account billing was opened for cannot check out"
    );
    assert_billing_closed(
        fx.checkout_as(&other_bearer).await,
        "for an account billing was not opened for",
    );

    set_billing_open(&fx.resources, ConfigScope::Global, true).await;
    set_billing_open(&fx.resources, ConfigScope::User(&user), false).await;
    assert_billing_closed(
        fx.checkout_as(&fx.bearer).await,
        "for an account billing was closed for",
    );
}

#[tokio::test]
async fn a_tenants_row_does_not_open_billing() {
    let fx = Fixture::with_billing_unset().await;
    let tenant = fx.tenant_id.to_string();
    set_billing_open(&fx.resources, ConfigScope::Tenant(&tenant), true).await;
    assert_billing_closed(
        fx.checkout_as(&fx.bearer).await,
        "on a tenant's row, which billing does not read",
    );
}

#[tokio::test]
async fn an_alpha_tester_gets_the_founding_offer_on_an_athlete_plan_only() {
    let fx = Fixture::new().await;
    fx.join_alpha_during_the_launch().await;
    for tier in ["athlete_plus", "athlete_pro"] {
        let url = fx.checkout_url(tier).await;
        assert!(
            url.contains("promotion=founding_athlete&percent_off=50&months=12"),
            "bug: an alpha tester's {tier} checkout carried no founding offer: {url}"
        );
        assert!(
            !url.contains("trial_days="),
            "bug: an athlete's plan starts with a trial: {url}"
        );
    }
    let url = fx.checkout_url("professional").await;
    assert!(
        !url.contains("promotion=") && !url.contains("trial_days="),
        "bug: an alpha athlete got an offer on the coach's plan: {url}"
    );
}

/// What an admin sets applies to the next checkout, and one account's own
/// value wins over everyone's.
#[tokio::test]
async fn the_founding_offer_is_what_an_admin_set() {
    let fx = Fixture::new().await;
    fx.join_alpha_during_the_launch().await;
    let set = async |scope: ConfigScope<'_>, key: &str, value: u32| {
        configure_billing(&fx.resources, scope, key, json!(value)).await;
    };

    set(ConfigScope::Global, FOUNDING_PERCENT_OFF_KEY, 30).await;
    set(ConfigScope::Global, FOUNDING_MONTHS_KEY, 6).await;
    let url = fx.checkout_url("athlete_plus").await;
    assert!(
        url.contains("percent_off=30&months=6"),
        "bug: the checkout ignores the discount an admin set: {url}"
    );

    let user = fx.user_id.to_string();
    set(ConfigScope::User(&user), FOUNDING_PERCENT_OFF_KEY, 100).await;
    let url = fx.checkout_url("athlete_plus").await;
    assert!(
        url.contains("percent_off=100&months=6"),
        "bug: one account's waived price is not read: {url}"
    );

    set(ConfigScope::User(&user), FOUNDING_PERCENT_OFF_KEY, 0).await;
    let url = fx.checkout_url("athlete_plus").await;
    assert!(
        !url.contains("promotion="),
        "bug: an offer set to 0% is still applied: {url}"
    );
}

#[tokio::test]
async fn the_founding_offer_ends_with_the_launch_window() {
    let fx = Fixture::new().await;
    fx.join_alpha_during_the_launch().await;
    configure_billing(
        &fx.resources,
        ConfigScope::Global,
        BILLING_WINDOW_END_KEY,
        json!("2020-01-31"),
    )
    .await;
    let url = fx.checkout_url("athlete_plus").await;
    assert!(
        !url.contains("promotion="),
        "bug: the founding offer outlives the launch window: {url}"
    );
}

#[tokio::test]
async fn a_founding_coach_gets_their_price_and_a_sixty_day_trial_on_the_coach_plan_only() {
    let fx = Fixture::new().await;
    fx.join_cohort(UserCohort::FoundingCoach, None).await;
    let url = fx.checkout_url("professional").await;
    assert!(
        url.contains("promotion=foundingcoach") && url.contains("trial_days=60"),
        "bug: a founding coach's checkout lacks their price or their trial: {url}"
    );
    let url = fx.checkout_url("athlete_plus").await;
    assert!(
        !url.contains("promotion=") && !url.contains("trial_days="),
        "bug: a founding coach got an offer on an athlete's plan: {url}"
    );
}

#[tokio::test]
async fn a_founding_coach_is_given_the_trial_once() {
    let fx = Fixture::new().await;
    fx.join_cohort(UserCohort::FoundingCoach, None).await;
    fx.seed_subscription().await;
    fx.end_subscription().await;
    let url = fx.checkout_url("professional").await;
    assert!(
        !url.contains("trial_days="),
        "bug: a coach who had the plan before starts another trial: {url}"
    );
    assert!(
        url.contains("promotion=foundingcoach"),
        "bug: a returning founding coach lost their price: {url}"
    );
}

/// The row holds the latest plan only, and that one came with no trial.
#[tokio::test]
async fn a_founding_coach_who_tried_the_plan_gets_no_trial_after_an_athletes_plan() {
    let fx = Fixture::new().await;
    fx.join_cohort(UserCohort::FoundingCoach, None).await;
    fx.seed_subscription().await;
    let repos = &fx.resources.common.repos;
    let mut row = repos
        .subscriptions
        .get_subscription_by_user(fx.user_id)
        .await
        .unwrap()
        .unwrap();
    row.plan_tier = UserTier::AthletePlus;
    row.trial_end = Some(Timestamp::now() - Elapsed::days(90));
    repos
        .subscriptions
        .upsert_subscription(&row)
        .await
        .unwrap()
        .expect("the write is applied");
    fx.end_subscription().await;
    let url = fx.checkout_url("professional").await;
    assert!(
        !url.contains("trial_days="),
        "bug: a coach who had the trial before starts another: {url}"
    );
}

#[tokio::test]
async fn a_buyer_outside_the_offers_cohorts_pays_full_price() {
    let fx = Fixture::new().await;
    // Staff are uncapped, not testers, and a founding coach taken out of the
    // cohort is no longer one.
    let ended = Some(Timestamp::now() - Elapsed::days(1));
    for cohort in [
        None,
        Some((UserCohort::Staff, None)),
        Some((UserCohort::FoundingCoach, ended)),
    ] {
        if let Some((cohort, until_at)) = cohort {
            fx.join_cohort(cohort, until_at).await;
        }
        for tier in ["athlete_plus", "professional"] {
            let url = fx.checkout_url(tier).await;
            assert!(
                !url.contains("promotion=") && !url.contains("trial_days="),
                "bug: a {tier} buyer in {cohort:?} got an offer: {url}"
            );
        }
    }
}

#[tokio::test]
async fn portal_without_a_token_is_unauthorized() {
    let fx = Fixture::new().await;
    fx.seed_subscription().await;
    let resp = AxumTestRequest::post("/api/billing/portal")
        .json(&json!({ "return_url": format!("{WEB_APP}/billing") }))
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::UNAUTHORIZED,
        "an anonymous caller must not open any customer's portal"
    );
}

#[tokio::test]
async fn portal_without_a_subscription_row_is_not_found() {
    let fx = Fixture::new().await;
    let resp = AxumTestRequest::post("/api/billing/portal")
        .header("Authorization", &fx.bearer)
        .json(&json!({ "return_url": format!("{WEB_APP}/billing") }))
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::NOT_FOUND,
        "no row means no customer to open a portal for"
    );
    // The handler's wording is sanitized off the wire; the code is what a
    // client can act on.
    let body: Value = resp.json();
    assert_eq!(
        body["code"], "ResourceNotFound",
        "the 404 is a missing-row error, got {body}"
    );
}

#[tokio::test]
async fn portal_opens_the_callers_own_customer() {
    let fx = Fixture::new().await;
    let customer_id = fx.seed_subscription().await;

    // A body naming another customer must not pick whose portal opens.
    let resp = AxumTestRequest::post("/api/billing/portal")
        .header("Authorization", &fx.bearer)
        .json(&json!({
            "return_url": format!("{WEB_APP}/billing"),
            "provider_customer_id": "cus_someone_else"
        }))
        .send(fx.router())
        .await;
    assert_eq!(resp.status_code(), StatusCode::OK);

    let body: Value = resp.json();
    let url = body["portal_url"].as_str().expect("portal_url is a string");
    assert_eq!(
        url,
        format!("https://example.test/portal?customer={customer_id}"),
        "the portal customer is the caller's own subscription row"
    );
}

#[tokio::test]
async fn checkout_is_refused_while_the_user_has_a_live_subscription() {
    let fx = Fixture::new().await;
    fx.seed_subscription().await;
    let resp = AxumTestRequest::post("/api/billing/checkout")
        .header("Authorization", &fx.bearer)
        .json(&checkout_body())
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::CONFLICT,
        "a second checkout would bill the user twice"
    );
    // The 409's message is sanitized off the wire; the action is what a
    // client reads to send the user to the portal.
    let body: Value = resp.json();
    assert_eq!(
        body["details"]["action"], "open_billing_portal",
        "bug: the refusal does not point at the portal: {body}"
    );
}

#[tokio::test]
async fn checkout_after_a_canceled_subscription_reuses_its_customer() {
    let fx = Fixture::new().await;
    let customer_id = fx.seed_subscription().await;
    fx.end_subscription().await;

    let resp = AxumTestRequest::post("/api/billing/checkout")
        .header("Authorization", &fx.bearer)
        .json(&checkout_body())
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::OK,
        "bug: a canceled subscription still blocked a new checkout"
    );
    let body: Value = resp.json();
    let url = body["checkout_url"].as_str().expect("checkout_url");
    assert!(
        url.contains(&format!("customer={customer_id}")),
        "a returning subscriber keeps their customer: {url}"
    );
}

/// A return URL off the origins the web app is served from is refused before
/// anything reaches the provider, which would otherwise send the user there
/// after paying.
#[tokio::test]
async fn a_return_url_off_the_web_app_is_refused() {
    let fx = Fixture::new().await;
    let off_app = "https://evil.test/billing";

    let mut body = checkout_body();
    body["success_url"] = json!(off_app);
    let resp = AxumTestRequest::post("/api/billing/checkout")
        .header("Authorization", &fx.bearer)
        .json(&body)
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::BAD_REQUEST,
        "bug: a checkout returning to {off_app} was not refused"
    );
    let refusal: Value = resp.json();
    assert_eq!(
        refusal["code"], "InvalidInput",
        "bug: the checkout was refused for another reason: {refusal}"
    );

    let resp = AxumTestRequest::post("/api/billing/portal")
        .header("Authorization", &fx.bearer)
        .json(&json!({ "return_url": off_app }))
        .send(fx.router())
        .await;
    assert_eq!(
        resp.status_code(),
        StatusCode::BAD_REQUEST,
        "bug: a portal returning to {off_app} was not refused"
    );
}

/// A pending account pays before it is let in (carnet#1062): it checks out
/// on its own tenant, and the event says it was pending.
#[tokio::test]
async fn a_pending_account_checks_out_on_its_own_tenant() {
    let fx = Fixture::new().await;
    fx.park(UserStatus::Pending).await;

    let (events, guard) = capture_notify();
    let resp = fx.checkout_as(&fx.bearer).await;
    drop(guard);
    assert_eq!(
        resp.status_code(),
        StatusCode::OK,
        "bug: a pending account cannot pay: {}",
        resp.body_text()
    );
    let body: Value = resp.json();
    let url = body["checkout_url"].as_str().expect("checkout_url");
    assert!(
        url.contains(&format!("user={}", fx.user_id))
            && url.contains(&format!("tenant={}", fx.tenant_id)),
        "bug: a pending account checked out on another account or tenant: {url}"
    );

    let started = only(&events, "checkout.started");
    assert_eq!(
        started.field("interval"),
        "month",
        "bug: checkout.started does not name the billing interval"
    );
    assert_eq!(
        started.field("currency"),
        "usd",
        "bug: checkout.started does not name the currency"
    );
    assert_eq!(
        started.field("founding"),
        "false",
        "bug: checkout.started names a founding offer the account does not carry"
    );
    assert_eq!(
        started.field("account_status"),
        "pending",
        "bug: checkout.started hides that the buyer awaits approval"
    );
}

#[tokio::test]
async fn a_pending_alpha_tester_checks_out_with_the_founding_offer() {
    let fx = Fixture::new().await;
    fx.park(UserStatus::Pending).await;
    fx.join_alpha_during_the_launch().await;

    let (events, guard) = capture_notify();
    let url = fx.checkout_url("athlete_plus").await;
    drop(guard);
    assert!(
        url.contains("promotion=founding_athlete"),
        "bug: a pending alpha tester lost the founding offer: {url}"
    );
    let started = only(&events, "checkout.started");
    assert_eq!(
        started.field("founding"),
        "true",
        "bug: checkout.started does not say the founding offer applied"
    );
    assert_eq!(
        started.field("account_status"),
        "pending",
        "bug: checkout.started hides that the alpha tester awaits approval"
    );
}

#[tokio::test]
async fn an_active_buyer_is_named_active() {
    let fx = Fixture::new().await;
    let (events, guard) = capture_notify();
    let resp = fx.checkout_as(&fx.bearer).await;
    drop(guard);
    assert_eq!(
        resp.status_code(),
        StatusCode::OK,
        "bug: an active account cannot check out"
    );
    assert_eq!(
        only(&events, "checkout.started").field("account_status"),
        "active",
        "bug: checkout.started does not name an active buyer as active"
    );
}

#[tokio::test]
async fn a_pending_account_meets_the_switch_its_own_row_opens() {
    let fx = Fixture::with_billing_unset().await;
    fx.park(UserStatus::Pending).await;
    assert_billing_closed(
        fx.checkout_as(&fx.bearer).await,
        "for a pending account nobody opened billing for",
    );
    let user = fx.user_id.to_string();
    set_billing_open(&fx.resources, ConfigScope::User(&user), true).await;
    assert_eq!(
        fx.checkout_as(&fx.bearer).await.status_code(),
        StatusCode::OK,
        "bug: billing opened for one pending account does not let it pay"
    );
}

#[tokio::test]
async fn a_support_session_on_a_pending_account_opens_no_checkout() {
    let fx = Fixture::new().await;
    fx.park(UserStatus::Pending).await;
    let support = impersonation_of(&fx.resources, &fx.bearer).await;
    let resp = fx.checkout_as(&support).await;
    assert_support_refused(resp.status(), &resp.body_text(), "start a billing checkout");
    assert_refusal_audited(&fx.resources, fx.user_id, "start a billing checkout").await;
}

#[tokio::test]
async fn a_suspended_account_cannot_check_out() {
    let fx = Fixture::new().await;
    fx.park(UserStatus::Suspended).await;
    let resp = fx.checkout_as(&fx.bearer).await;
    assert_eq!(
        resp.status_code(),
        StatusCode::FORBIDDEN,
        "bug: a suspended account reached a checkout"
    );
    assert_eq!(
        resp.json::<Value>()["code"],
        "AccountSuspended",
        "bug: a suspended account is refused for another reason than its suspension"
    );
}

#[tokio::test]
async fn a_pending_account_owing_the_terms_cannot_check_out() {
    let fx = Fixture::new().await;
    let owing = legal_gate::owing_athlete(&fx.resources, "checkout").await;
    fx.resources
        .common
        .repos
        .users
        .update_status(owing.user.id, UserStatus::Pending, None)
        .await
        .unwrap();
    let bearer = format!(
        "Bearer {}",
        generate_test_token(&fx.resources, &owing.user).await
    );
    let resp = fx.checkout_as(&bearer).await;
    assert_eq!(
        resp.status_code(),
        StatusCode::FORBIDDEN,
        "bug: a pending account owing the terms reached a checkout"
    );
    assert_eq!(
        resp.json::<Value>()["code"],
        "LegalAcceptanceRequired",
        "bug: a pending account pays past the terms it owes"
    );
}

/// A payment would activate the account past the hold a deleted account's
/// address keeps; the person clears the tombstone first.
#[tokio::test]
async fn a_pending_account_whose_address_is_held_cannot_check_out() {
    let fx = Fixture::new().await;
    let email = format!("held-{}@example.com", Uuid::new_v4());
    let database = &fx.resources.agent.database;
    let (gone, _) = create_test_user_with_email(database, &email).await.unwrap();
    delete_account(&fx.resources.common.repos, gone, None)
        .await
        .unwrap();
    let (returning, _) = create_test_user_with_email(database, &email).await.unwrap();
    let repos = &fx.resources.common.repos;
    repos
        .users
        .update_status(returning, UserStatus::Pending, None)
        .await
        .unwrap();
    // SECURITY: Global lookup — a test fixture reading the account it made
    let user = repos.users.get_global(returning).await.unwrap().unwrap();
    let bearer = format!("Bearer {}", generate_test_token(&fx.resources, &user).await);

    let resp = fx.checkout_as(&bearer).await;
    assert_eq!(
        resp.status_code(),
        StatusCode::CONFLICT,
        "bug: a held address is not refused with a conflict"
    );
    assert_eq!(
        resp.json::<Value>()["details"]["error"],
        "import_tombstoned",
        "bug: a held address paid its way past its tombstone"
    );
    assert!(
        repos
            .subscriptions
            .get_subscription_by_user(returning)
            .await
            .unwrap()
            .is_none(),
        "bug: a refused checkout left a subscription row"
    );
}

#[tokio::test]
async fn a_pending_account_reads_the_subscription_it_paid_for() {
    let fx = Fixture::new().await;
    fx.park(UserStatus::Pending).await;
    assert_eq!(
        fx.read_subscription().await.status_code(),
        StatusCode::NOT_FOUND,
        "a pending account with no plan reads none"
    );
    let customer_id = fx.seed_subscription().await;
    let resp = fx.read_subscription().await;
    assert_eq!(
        resp.status_code(),
        StatusCode::OK,
        "bug: a pending account cannot read the plan it paid for"
    );
    assert_eq!(
        resp.json::<Value>()["provider_customer_id"],
        customer_id,
        "bug: a pending account read another account's subscription"
    );
}
