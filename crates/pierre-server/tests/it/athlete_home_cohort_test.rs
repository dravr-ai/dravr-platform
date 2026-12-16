// ABOUTME: GET /api/me/cohort — the cohort an athlete is known by, its last day in Montreal and whether it holds now
// ABOUTME: Pins the shape Home's alpha banner reads: none, active alpha, ended alpha, and alpha before staff (carnet#2026)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#2026, slice S7: the read behind Home's alpha banner.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_config::admin_types::ConfigScope;
use pierre_config::cohorts::{BILLING_WINDOW_END_KEY, FOUNDING_PERCENT_OFF_KEY};
use pierre_core::models::{until_from_date, User, UserCohort, UserCohortGrant};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::athlete_home::athlete_home_routes;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use crate::common;
use crate::helpers::billing_switch::configure_billing;

async fn athlete(resources: &Arc<ServerContext>) -> User {
    let email = format!("cohort-{}@example.com", Uuid::new_v4());
    let (_, user, _) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .expect("test user");
    user
}

/// `GET /api/me/cohort` as `user`: the status and the body.
async fn own_cohort(resources: &Arc<ServerContext>, user: &User) -> (StatusCode, Value) {
    let token = common::generate_test_token(resources, user).await;
    let request = Request::builder()
        .uri("/api/me/cohort")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = athlete_home_routes()
        .with_state(Arc::clone(resources))
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn grant(
    resources: &Arc<ServerContext>,
    user: &User,
    cohort: UserCohort,
    until_at: Option<Timestamp>,
) {
    resources
        .common
        .repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            user_id: user.id,
            cohort,
            granted_at: Timestamp::now(),
            until_at,
            granted_by: None,
            note: None,
        })
        .await
        .unwrap();
}

/// Set the launch window's last day, so no answer depends on today's date.
async fn window_ends(resources: &Arc<ServerContext>, last_day: &str) {
    configure_billing(
        resources,
        ConfigScope::Global,
        BILLING_WINDOW_END_KEY,
        json!(last_day),
    )
    .await;
}

/// The last day of a membership ending `days` from today in Montreal, and
/// its stored end.
fn ending_in(days: i64) -> (CivilDate, Timestamp) {
    let today = Timestamp::now().utc_date();
    let last_day = today.checked_add_days(days).unwrap();
    (last_day, until_from_date(last_day).unwrap())
}

#[tokio::test]
async fn an_account_in_no_cohort_reads_none() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;

    let (status, body) = own_cohort(&resources, &user).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "cohort": null, "until": null, "active": false, "founding_offer": false })
    );
}

#[tokio::test]
async fn an_alpha_tester_reads_the_last_day_and_whether_it_holds() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;
    window_ends(&resources, "2099-12-31").await;
    let (last_day, until_at) = ending_in(30);
    grant(&resources, &user, UserCohort::Alpha, Some(until_at)).await;

    let (status, body) = own_cohort(&resources, &user).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "cohort": "alpha",
            "until": last_day.to_string(),
            "active": true,
            "founding_offer": true
        }),
        "the banner reads the day an admin typed, in Montreal"
    );

    // Ended: the cohort stays, and no longer holds.
    let ended = Timestamp::now() - Elapsed::days(2);
    grant(&resources, &user, UserCohort::Alpha, Some(ended)).await;
    let (_, body) = own_cohort(&resources, &user).await;
    assert_eq!(body["cohort"], "alpha", "{body}");
    assert_eq!(
        body["active"], false,
        "bug: an ended membership reads active: {body}"
    );
    assert_eq!(
        body["founding_offer"], true,
        "bug: an ended alpha membership loses the founding offer: {body}"
    );
}

#[tokio::test]
async fn the_founding_offer_is_named_only_while_an_admin_keeps_it_on() {
    let resources = common::create_test_server_resources().await.unwrap();
    window_ends(&resources, "2099-12-31").await;
    let offered = athlete(&resources).await;
    let refused = athlete(&resources).await;
    let (_, until_at) = ending_in(30);
    for user in [&offered, &refused] {
        grant(&resources, user, UserCohort::Alpha, Some(until_at)).await;
    }
    let id = refused.id.to_string();
    configure_billing(
        &resources,
        ConfigScope::User(&id),
        FOUNDING_PERCENT_OFF_KEY,
        json!(0),
    )
    .await;
    let (_, body) = own_cohort(&resources, &refused).await;
    assert_eq!(
        body["founding_offer"], false,
        "bug: an athlete set to 0% is promised the offer: {body}"
    );
    let (_, body) = own_cohort(&resources, &offered).await;
    assert_eq!(body["founding_offer"], true, "{body}");

    window_ends(&resources, "2020-01-31").await;
    let (status, body) = own_cohort(&resources, &offered).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["founding_offer"], false,
        "bug: the offer is promised after the launch window: {body}"
    );
}

#[tokio::test]
async fn an_alpha_tester_who_is_also_staff_reads_alpha() {
    let resources = common::create_test_server_resources().await.unwrap();
    let user = athlete(&resources).await;
    window_ends(&resources, "2099-12-31").await;
    grant(&resources, &user, UserCohort::Staff, None).await;
    let (status, body) = own_cohort(&resources, &user).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "cohort": "staff", "until": null, "active": true, "founding_offer": false })
    );

    let (last_day, until_at) = ending_in(10);
    grant(&resources, &user, UserCohort::Alpha, Some(until_at)).await;
    let (_, body) = own_cohort(&resources, &user).await;
    assert_eq!(
        body,
        json!({
            "cohort": "alpha",
            "until": last_day.to_string(),
            "active": true,
            "founding_offer": true
        }),
        "bug: an account in both cohorts is not known as alpha"
    );
}

#[tokio::test]
async fn an_anonymous_caller_is_refused() {
    let resources = common::create_test_server_resources().await.unwrap();
    let request = Request::builder()
        .uri("/api/me/cohort")
        .body(Body::empty())
        .unwrap();
    let response = athlete_home_routes()
        .with_state(Arc::clone(&resources))
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
