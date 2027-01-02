// ABOUTME: Browser device-approval tests — an admin's credentials approve; wrong ones and a user's are rejected
// ABOUTME: Exercises the credential-gated (sudo-style) approval page handlers directly
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use pierre_test_support::messaging_strings::shared_messaging_strings;

use pierre_config::mcp::AppBehaviorConfig;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Query, State};
use axum::http::header::{COOKIE, RETRY_AFTER, SET_COOKIE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Form, Json};
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::cageux_config::CageuxConfigRegistry;
use pierre_contremaitre::harness_config_registry::HarnessConfigRegistry;
use pierre_contremaitre::persona_contracts::PersonaContractRegistry;
use pierre_core::constants::oauth_rate_limiting::PASSWORD_LOGIN_ACCOUNT_RPM;
use pierre_core::models::{DeviceAuthorization, User, UserStatus, FEDERATED_ONLY_PASSWORD_HASH};
use pierre_core::permissions::UserRole;
use pierre_mcp_server::constants::system_config::STARTER_MONTHLY_LIMIT;
use pierre_middleware::PeerAddress;
use pierre_routes_admin::handlers::device_auth::handle_device_token;
use pierre_routes_admin::handlers::device_web::{
    handle_device_approve_web, handle_device_page, DeviceApproveForm, DevicePageQuery,
};
use pierre_routes_admin::{AdminApiContext, AdminApiContextInit};
use pierre_tool_runtime::guardian::GuardianConfigRegistry;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const TEST_PASSWORD: &str = "Sup3rSecret!";
/// What every refused sign-in reads.
const REFUSED: &str = "That sign-in was not accepted.";
const USER_CODE: &str = "WDJB-MJHT";
/// The `device_code` the CLI holds for the pending row; only its hash is stored.
const DEVICE_CODE: &str = "device-code-for-the-web-approval-test";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

async fn build_context() -> Arc<AdminApiContext> {
    let database = common::create_test_database().await.unwrap();
    let auth_manager = common::create_test_auth_manager();
    let jwks_manager = common::get_shared_test_jwks();

    let database_arc = Arc::new((*database).clone());
    let repos_arc = Arc::clone(database_arc.repositories());

    let context = AdminApiContext::new(AdminApiContextInit {
        database: database_arc,
        repos: repos_arc,
        jwt_secret: "test_admin_jwt_secret_for_device_web".to_owned(),
        auth_manager,
        jwks_manager,
        admin_api_key_monthly_limit: STARTER_MONTHLY_LIMIT,
        harness_config_registry: Arc::new(HarnessConfigRegistry::bootstrap()),
        guardian_config_registry: Arc::new(GuardianConfigRegistry::bootstrap()),
        prompt_registry: Arc::new(pierre_contremaitre::PromptRegistry::new()),
        tool_description_registry: Arc::new(pierre_contremaitre::ToolDescriptionRegistry::new()),
        evidence_registry: Arc::new(pierre_contremaitre::EvidenceRegistry::new()),
        messaging_strings_registry: shared_messaging_strings(),
        cageux_config_registry: Arc::new(CageuxConfigRegistry::from_env()),
        persona_contract_registry: Arc::new(PersonaContractRegistry::new()),
        training_catalogue_registry: Arc::new(pierre_contremaitre::TrainingCatalogueRegistry::new()),
        contremaitre_config: None,
        app_behavior: AppBehaviorConfig::default(),
    });

    Arc::new(context)
}

async fn make_user(context: &AdminApiContext, email: &str, role: UserRole) -> Uuid {
    let mut user = User::new(
        email.to_owned(),
        bcrypt::hash(TEST_PASSWORD, bcrypt::DEFAULT_COST).unwrap(),
        Some("Test".to_owned()),
    );
    user.role = role;
    context.repos.users.create(&user).await.unwrap();
    user.id
}

async fn create_pending(context: &AdminApiContext) {
    let now = Timestamp::now().epoch_seconds();
    let record = DeviceAuthorization {
        device_code_hash: hex::encode(Sha256::digest(DEVICE_CODE.as_bytes())),
        user_code: USER_CODE.to_owned(),
        status: "pending".to_owned(),
        approved_by: None,
        created_at: now,
        expires_at: now + 600,
        client_address: None,
        client_agent: None,
    };
    context
        .repos
        .oauth2_server
        .create_device_authorization(&record)
        .await
        .unwrap();
}

fn approve_form(email: &str, password: &str, action: &str) -> Form<DeviceApproveForm> {
    Form(DeviceApproveForm {
        email: email.to_owned(),
        password: password.to_owned(),
        user_code: USER_CODE.to_owned(),
        action: Some(action.to_owned()),
    })
}

/// Sign in on the approval page from 198.51.100.4.
async fn approve_web(context: &Arc<AdminApiContext>, form: Form<DeviceApproveForm>) -> Response {
    handle_device_approve_web(
        State(Arc::clone(context)),
        PeerAddress(Some([198, 51, 100, 4].into())),
        HeaderMap::new(),
        form,
    )
    .await
}

/// The page the approval answers with, as HTML.
async fn approve_web_html(context: &Arc<AdminApiContext>, form: Form<DeviceApproveForm>) -> String {
    let response = approve_web(context, form).await;
    String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

async fn status_of(context: &AdminApiContext) -> String {
    context
        .repos
        .oauth2_server
        .get_device_authorization_by_user_code(USER_CODE)
        .await
        .unwrap()
        .expect("row exists")
        .status
}

#[tokio::test]
async fn page_renders_signin_and_approve_form() {
    let html = handle_device_page(Query(DevicePageQuery {
        user_code: Some(USER_CODE.to_owned()),
    }))
    .await
    .0;
    assert!(html.contains("type=\"password\""), "password field present");
    assert!(html.contains("name=\"email\""), "email field present");
    assert!(html.contains("value=\"approve\""), "approve button present");
    assert!(html.contains(USER_CODE), "user_code shown");
    // The admin's page draws with the shared Boreal sheet like every other
    // hosted page, not a private dark palette with a stock blue button.
    assert!(
        html.contains(&format!(r#"<div class="user-code">{USER_CODE}</div>"#)),
        "the code is shown in the mono code block"
    );
    assert!(html.contains("@media (prefers-color-scheme: dark)"));
    assert!(
        html.contains(r#"<button class="btn btn-primary btn-block" name="action" value="approve""#)
    );
    assert!(!html.contains("#3b82f6"), "the stock blue is gone");
}

#[tokio::test]
async fn admin_credentials_approve() {
    let context = build_context().await;
    let admin = make_user(&context, "admin@dravr.ai", UserRole::Admin).await;
    create_pending(&context).await;

    let html = approve_web_html(
        &context,
        approve_form("admin@dravr.ai", TEST_PASSWORD, "approve"),
    )
    .await;
    assert!(html.contains("Login approved"), "success page: {html}");

    let record = context
        .repos
        .oauth2_server
        .get_device_authorization_by_user_code(USER_CODE)
        .await
        .unwrap()
        .expect("row exists");
    assert_eq!(record.status, "approved");
    // The approval records who approved by user id, never by email.
    assert_eq!(
        record.approved_by.as_deref(),
        Some(admin.to_string().as_str())
    );

    // The CLI's next poll mints a token that acts as that admin.
    let resp = handle_device_token(
        State(context.clone()),
        PeerAddress(None),
        HeaderMap::new(),
        Json(json!({ "grant_type": DEVICE_GRANT, "device_code": DEVICE_CODE })),
    )
    .await
    .expect("approved poll");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(
        body["subject"], "admin@dravr.ai",
        "the CLI is told who approved"
    );

    let minted: Vec<_> = context
        .repos
        .admin
        .list_tokens(false)
        .await
        .unwrap()
        .into_iter()
        .filter(|token| token.operator_user_id == Some(admin))
        .collect();
    assert_eq!(minted.len(), 1, "one token acts as the approving admin");
    assert_eq!(minted[0].service_name, format!("device-cli:{admin}"));
    assert!(minted[0].is_super_admin);
}

#[tokio::test]
async fn deny_marks_denied() {
    let context = build_context().await;
    make_user(&context, "admin@dravr.ai", UserRole::Admin).await;
    create_pending(&context).await;

    let html = approve_web_html(
        &context,
        approve_form("admin@dravr.ai", TEST_PASSWORD, "deny"),
    )
    .await;
    assert!(html.contains("denied"), "denied page: {html}");
    assert_eq!(status_of(&context).await, "denied");
}

#[tokio::test]
async fn non_admin_credentials_cannot_approve() {
    let context = build_context().await;
    make_user(&context, "jf@dravr.ai", UserRole::User).await;
    create_pending(&context).await;

    let html = approve_web_html(
        &context,
        approve_form("jf@dravr.ai", TEST_PASSWORD, "approve"),
    )
    .await;
    assert!(html.contains(REFUSED), "rejection message: {html}");
    assert_eq!(status_of(&context).await, "pending", "still pending");
}

#[tokio::test]
async fn wrong_password_cannot_approve() {
    let context = build_context().await;
    make_user(&context, "admin@dravr.ai", UserRole::Admin).await;
    create_pending(&context).await;

    let html = approve_web_html(
        &context,
        approve_form("admin@dravr.ai", "not-the-password", "approve"),
    )
    .await;
    assert!(html.contains(REFUSED), "bad-credential message: {html}");
    assert_eq!(status_of(&context).await, "pending", "still pending");
}

/// The approval page signs in an admin, so its refused passwords count
/// in the sign-in windows (carnet#804): past the account's, even the right
/// password is refused with 429 before it is checked, and nothing is approved.
#[tokio::test]
async fn guesses_past_the_window_are_refused_with_429() {
    let context = build_context().await;
    make_user(&context, "admin@dravr.ai", UserRole::Admin).await;
    create_pending(&context).await;

    for attempt in 0..PASSWORD_LOGIN_ACCOUNT_RPM {
        let guess = format!("guess-{attempt}");
        let html =
            approve_web_html(&context, approve_form("admin@dravr.ai", &guess, "approve")).await;
        assert!(html.contains(REFUSED), "guess {attempt} is checked: {html}");
    }

    let refused = approve_web(
        &context,
        approve_form("admin@dravr.ai", TEST_PASSWORD, "approve"),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(refused.headers().get(RETRY_AFTER).is_some());
    assert_eq!(status_of(&context).await, "pending");
}

/// Strangers filling the admin's account window do not lock out the
/// browser that admin signed in from before: it presents its known-device
/// cookie and approves the pending login (carnet#1088).
#[tokio::test]
async fn a_browser_that_signed_in_before_approves_while_strangers_fill_the_window() {
    let context = build_context().await;
    make_user(&context, "admin@dravr.ai", UserRole::Admin).await;

    // An earlier sign-in, before any login is pending, earns the cookie.
    let earlier = approve_web(
        &context,
        approve_form("admin@dravr.ai", TEST_PASSWORD, "approve"),
    )
    .await;
    let cookie = earlier
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.contains("known_device="))
        .and_then(|value| value.split(';').next())
        .expect("a verified password sets the known-device cookie")
        .to_owned();

    create_pending(&context).await;
    for attempt in 0..PASSWORD_LOGIN_ACCOUNT_RPM {
        let guess = format!("guess-{attempt}");
        approve_web_html(&context, approve_form("admin@dravr.ai", &guess, "approve")).await;
    }
    let stranger = approve_web(
        &context,
        approve_form("admin@dravr.ai", TEST_PASSWORD, "approve"),
    )
    .await;
    assert_eq!(stranger.status(), StatusCode::TOO_MANY_REQUESTS);

    let mut headers = HeaderMap::new();
    headers.insert(COOKIE, cookie.parse().unwrap());
    let approved = handle_device_approve_web(
        State(Arc::clone(&context)),
        PeerAddress(Some([198, 51, 100, 4].into())),
        headers,
        approve_form("admin@dravr.ai", TEST_PASSWORD, "approve"),
    )
    .await;
    assert_eq!(approved.status(), StatusCode::OK);
    assert_eq!(status_of(&context).await, "approved");
}

/// Every refusal is one answer: an address no account holds, an account with
/// no password, a wrong password, and the right password of an account that
/// is no active admin differ in nothing the caller can read, not in a cookie
/// either, and the login stays pending.
#[tokio::test]
async fn every_refusal_is_the_same_401() {
    let context = build_context().await;
    make_user(&context, "admin@dravr.ai", UserRole::Admin).await;
    make_user(&context, "athlete@dravr.ai", UserRole::User).await;
    let mut federated = User::new(
        "google@dravr.ai".to_owned(),
        FEDERATED_ONLY_PASSWORD_HASH.to_owned(),
        Some("Test".to_owned()),
    );
    federated.role = UserRole::Admin;
    context.repos.users.create(&federated).await.unwrap();
    let mut suspended = User::new(
        "suspended@dravr.ai".to_owned(),
        bcrypt::hash(TEST_PASSWORD, bcrypt::DEFAULT_COST).unwrap(),
        Some("Test".to_owned()),
    );
    suspended.role = UserRole::Admin;
    suspended.user_status = UserStatus::Suspended;
    context.repos.users.create(&suspended).await.unwrap();
    create_pending(&context).await;

    let mut answers = Vec::new();
    for (email, password) in [
        ("nobody@dravr.ai", TEST_PASSWORD),
        ("google@dravr.ai", TEST_PASSWORD),
        ("admin@dravr.ai", "not-the-password"),
        ("athlete@dravr.ai", TEST_PASSWORD),
        ("suspended@dravr.ai", TEST_PASSWORD),
    ] {
        let response = approve_web(&context, approve_form(email, password, "approve")).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{email}");
        let headers = response.headers().clone();
        assert!(
            !headers.contains_key(SET_COOKIE),
            "{email} is given no cookie"
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        answers.push((email, headers, body));
    }
    let (_, headers, body) = &answers[0];
    for (email, other_headers, other_body) in &answers[1..] {
        assert_eq!(headers, other_headers, "{email}: the same headers");
        assert_eq!(body, other_body, "{email}: the same page");
    }
    assert_eq!(status_of(&context).await, "pending", "nothing was approved");
}

/// The right password of an account that is no admin keeps its hit in the
/// account's window, as a guess does: only an active admin's gives it back.
#[tokio::test]
async fn a_verified_password_that_is_no_admins_still_counts() {
    let context = build_context().await;
    make_user(&context, "athlete@dravr.ai", UserRole::User).await;
    create_pending(&context).await;
    let sign_in = || {
        approve_web(
            &context,
            approve_form("athlete@dravr.ai", TEST_PASSWORD, "approve"),
        )
    };
    for attempt in 0..PASSWORD_LOGIN_ACCOUNT_RPM {
        assert_eq!(
            sign_in().await.status(),
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} is checked"
        );
    }
    assert_eq!(
        sign_in().await.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the window is spent"
    );
}
