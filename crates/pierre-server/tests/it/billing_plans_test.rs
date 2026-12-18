// ABOUTME: GET /api/billing/plans — what each plan costs and includes, read from the price list and admin configuration
// ABOUTME: The same for every visitor but for the currency named first, and silent about offers
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::http::StatusCode;
use pierre_config::admin_types::ConfigScope;
use pierre_config::cohorts::BILLING_WINDOW_END_KEY;
use pierre_config::reply_allowance::{
    default_launch_monthly, default_monthly, monthly_key, DEFAULT_EXTRA_ATHLETE, EXTRA_ATHLETE_KEY,
};
use pierre_core::billing::prices::PriceBook;
use pierre_core::models::{UserStatus, UserTier};
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};

use crate::common::{create_test_server_resources, create_test_user, generate_test_token};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::billing_switch::{configure_billing, set_billing_open};

/// The plans an anonymous visitor in `country` is answered.
async fn plans(resources: &Arc<ServerContext>, country: Option<&str>) -> Value {
    let router =
        pierre_routes_billing::billing_routes::<ServerContext>().with_state(Arc::clone(resources));
    let mut request = AxumTestRequest::get("/api/billing/plans");
    if let Some(country) = country {
        request = request.header("x-client-region", country);
    }
    let response = request.send(router).await;
    assert_eq!(response.status_code(), StatusCode::OK);
    response.json()
}

fn plan<'body>(body: &'body Value, tier: &str) -> &'body Value {
    body["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|plan| plan["tier"] == tier)
        .unwrap_or_else(|| unreachable!("no {tier} plan in {body}"))
}

async fn configure(resources: &Arc<ServerContext>, key: &str, value: Value) {
    configure_billing(resources, ConfigScope::Global, key, value).await;
}

#[tokio::test]
async fn every_plan_shows_the_price_list_by_interval_and_currency() {
    let resources = create_test_server_resources().await.unwrap();
    let body = plans(&resources, None).await;
    let tiers: Vec<&str> = body["plans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|plan| plan["tier"].as_str().unwrap())
        .collect();
    assert_eq!(
        tiers,
        UserTier::ALL
            .iter()
            .map(UserTier::as_str)
            .collect::<Vec<_>>()
    );

    let book = PriceBook::catalogue().unwrap();
    for tier in &UserTier::ALL {
        let sold: Vec<Value> = book
            .plan_prices(tier)
            .map(|price| json!({ "interval": price.interval, "amounts": price.amounts }))
            .collect();
        assert_eq!(
            plan(&body, tier.as_str())["prices"],
            json!(sold),
            "bug: {tier} is shown at another price than it is sold at"
        );
    }
    assert_eq!(body["currencies"], json!(["usd", "cad", "eur"]));
    for plan in body["plans"].as_array().unwrap() {
        assert!(
            plan.get("included_usd").is_none(),
            "bug: a plan still shows a dollar allowance nothing enforces: {plan}"
        );
    }
}

#[tokio::test]
async fn what_a_coach_or_an_athlete_pays_past_the_plan_is_shown_where_it_applies() {
    let resources = create_test_server_resources().await.unwrap();
    let body = plans(&resources, None).await;
    let book = PriceBook::catalogue().unwrap();
    for tier in &UserTier::ALL {
        let shown = plan(&body, tier.as_str());
        assert_eq!(
            shown["extra_reply"],
            json!(book.extra_reply(tier).map(|price| &price.amounts)),
            "bug: {tier}'s extra reply"
        );
        let coach = *tier == UserTier::Professional;
        assert_eq!(
            shown["included_athletes"],
            if coach { json!(15) } else { Value::Null },
            "bug: {tier}'s included athletes"
        );
        assert_eq!(
            shown["extra_athlete"].is_object(),
            coach,
            "bug: {tier}'s extra athlete"
        );
        assert_eq!(
            shown["replies_per_extra_athlete"],
            if coach {
                json!(DEFAULT_EXTRA_ATHLETE)
            } else {
                Value::Null
            },
            "bug: {tier}'s replies for each extra athlete"
        );
    }
}

#[tokio::test]
async fn the_replies_shown_follow_admin_configuration() {
    let resources = create_test_server_resources().await.unwrap();
    configure(&resources, BILLING_WINDOW_END_KEY, json!("2099-12-31")).await;
    let body = plans(&resources, None).await;
    assert_eq!(body["launch_ends_on"], "2099-12-31");
    for tier in &UserTier::ALL {
        let shown = plan(&body, tier.as_str());
        assert_eq!(shown["monthly_replies"], json!(default_monthly(tier)));
        assert_eq!(
            shown["launch_monthly_replies"],
            json!(default_launch_monthly(tier)),
            "bug: {tier}'s launch allowance"
        );
    }

    configure(&resources, &monthly_key(&UserTier::AthletePlus), json!(77)).await;
    configure(&resources, EXTRA_ATHLETE_KEY, json!(55)).await;
    configure(&resources, BILLING_WINDOW_END_KEY, json!("2020-01-31")).await;
    let body = plans(&resources, None).await;
    assert_eq!(
        plan(&body, "athlete_plus")["monthly_replies"],
        77,
        "bug: the plan page shows another allowance than the one configured"
    );
    assert_eq!(
        plan(&body, "professional")["replies_per_extra_athlete"],
        55,
        "bug: the plan page shows another pool than the one configured"
    );
    assert_eq!(body["launch_ends_on"], Value::Null);
    assert_eq!(
        plan(&body, "athlete_plus")["launch_monthly_replies"],
        Value::Null,
        "bug: the launch allowance is still shown once the launch is over"
    );
}

#[tokio::test]
async fn the_plans_are_on_sale_only_to_whom_billing_is_open() {
    let resources = create_test_server_resources().await.unwrap();
    let (invited, user) = create_test_user(&resources.agent.database).await.unwrap();
    let bearer = format!("Bearer {}", generate_test_token(&resources, &user).await);
    let open = async |bearer: Option<&str>| {
        let router = pierre_routes_billing::billing_routes::<ServerContext>()
            .with_state(Arc::clone(&resources));
        let mut request = AxumTestRequest::get("/api/billing/plans");
        if let Some(bearer) = bearer {
            request = request.header("authorization", bearer);
        }
        let response = request.send(router).await;
        assert_eq!(response.status_code(), StatusCode::OK);
        response.json::<Value>()["open"].clone()
    };
    assert_eq!(open(Some(&bearer)).await, false, "bug: open before launch");

    let invited = invited.to_string();
    set_billing_open(&resources, ConfigScope::User(&invited), true).await;
    assert_eq!(open(Some(&bearer)).await, true, "bug: an invited account");
    assert_eq!(open(None).await, false, "bug: a visitor sees one account's");
    assert_eq!(
        open(Some("Bearer not-a-token")).await,
        false,
        "bug: a session that ended is not a visitor"
    );

    set_billing_open(&resources, ConfigScope::Global, true).await;
    assert_eq!(open(None).await, true, "bug: closed after launch");
}

/// A pending account reads as itself, so billing opened for it alone shows
/// it the plans on sale (carnet#1062).
#[tokio::test]
async fn a_pending_account_is_shown_its_own_switch() {
    let resources = create_test_server_resources().await.unwrap();
    let (pending, user) = create_test_user(&resources.agent.database).await.unwrap();
    resources
        .common
        .repos
        .users
        .update_status(pending, UserStatus::Pending, None)
        .await
        .unwrap();
    let bearer = format!("Bearer {}", generate_test_token(&resources, &user).await);
    let pending = pending.to_string();
    set_billing_open(&resources, ConfigScope::User(&pending), true).await;

    let router =
        pierre_routes_billing::billing_routes::<ServerContext>().with_state(Arc::clone(&resources));
    let response = AxumTestRequest::get("/api/billing/plans")
        .header("authorization", &bearer)
        .send(router)
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::OK,
        "bug: a pending account cannot read the plans"
    );
    assert_eq!(
        response.json::<Value>()["open"],
        true,
        "bug: a pending account billing was opened for is told it is closed"
    );
}

#[tokio::test]
async fn the_page_opens_in_the_visitors_currency_and_names_no_offer() {
    let resources = create_test_server_resources().await.unwrap();
    for (country, currency) in [(None, "usd"), (Some("CA"), "cad"), (Some("FR"), "eur")] {
        let body = plans(&resources, country).await;
        assert_eq!(body["currency"], currency, "bug: shown to {country:?}");
        let text = body.to_string().to_lowercase();
        assert!(
            !text.contains("founding") && !text.contains("trial"),
            "bug: the public plans say an offer exists: {text}"
        );
    }
}
