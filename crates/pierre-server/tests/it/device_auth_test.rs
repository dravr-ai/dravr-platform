// ABOUTME: Device Authorization Grant (RFC 8628) end-to-end tests through the admin handlers
// ABOUTME: authorization -> pending poll -> admin approve -> token poll mints an admin JWT; a token without the super-admin flag is 403
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers::date_golden::restamp;
use pierre_test_support::log_capture::{self, CapturedLog};
use pierre_test_support::messaging_strings::shared_messaging_strings;

use pierre_config::mcp::AppBehaviorConfig;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::State;
use axum::http::header::{RETRY_AFTER, USER_AGENT};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::cageux_config::CageuxConfigRegistry;
use pierre_contremaitre::harness_config_registry::HarnessConfigRegistry;
use pierre_contremaitre::persona_contracts::PersonaContractRegistry;
use pierre_core::admin::jwt::{AdminJwtManager, TokenScope};
use pierre_core::admin::models::{
    AdminPermission, AdminPermissions, CreateAdminTokenRequest, ValidatedAdminToken,
};
use pierre_core::models::{DeviceAuthorization, User, UserStatus};
use pierre_core::permissions::UserRole;
use pierre_mcp_server::constants::system_config::STARTER_MONTHLY_LIMIT;
use pierre_middleware::PeerAddress;
use pierre_routes_admin::handlers::device_auth::{
    handle_device_approve, handle_device_authorization, handle_device_token,
};
use pierre_routes_admin::{AdminApiContext, AdminApiContextInit};
use pierre_tool_runtime::guardian::GuardianConfigRegistry;
use secrecy::ExposeSecret;
use serde_json::{json, Value};
use uuid::Uuid;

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
        jwt_secret: "test_admin_jwt_secret_for_device_auth".to_owned(),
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

fn super_admin_token() -> ValidatedAdminToken {
    ValidatedAdminToken {
        token_id: format!("cookie:{}", Uuid::new_v4()),
        service_name: "admin@example.com".to_owned(),
        permissions: AdminPermissions::super_admin(),
        is_super_admin: true,
        tenant_id: None,
        user_info: None,
        operator_user_id: None,
    }
}

fn non_super_admin_token() -> ValidatedAdminToken {
    ValidatedAdminToken {
        token_id: format!("cookie:{}", Uuid::new_v4()),
        service_name: "regular-admin@example.com".to_owned(),
        permissions: AdminPermissions::new(vec![AdminPermission::ManageAdminTokens]),
        is_super_admin: false,
        tenant_id: None,
        user_info: None,
        operator_user_id: None,
    }
}

/// The reasons of the refused approvals `events` holds, in order.
fn refusals(events: &CapturedLog) -> Vec<String> {
    events
        .events()
        .iter()
        .filter(|event| event.field("abuse_signal") == Some("admin_device_refused"))
        .map(|event| event.field("reason").expect("a reason").to_owned())
        .collect()
}

/// A caller whose connection comes from 198.51.100.`last`.
fn from(last: u8) -> PeerAddress {
    PeerAddress(Some([198, 51, 100, last].into()))
}

async fn body_json(resp: Response) -> Value {
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn token_poll(device_code: &str) -> Value {
    json!({ "grant_type": DEVICE_GRANT, "device_code": device_code })
}

#[tokio::test]
async fn device_flow_mints_admin_token_after_super_admin_approval() {
    let context = build_context().await;

    // 1. Start authorization → device_code + user_code.
    let resp = handle_device_authorization(State(context.clone()), from(4), HeaderMap::new())
        .await
        .expect("authorization");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let device_code = body["device_code"].as_str().unwrap().to_owned();
    let user_code = body["user_code"].as_str().unwrap().to_owned();
    assert_ne!(device_code, "");
    assert!(user_code.contains('-'), "user_code is grouped: {user_code}");

    // 2. Poll before approval → authorization_pending.
    let resp = handle_device_token(
        State(context.clone()),
        from(4),
        HeaderMap::new(),
        Json(token_poll(&device_code)),
    )
    .await
    .expect("pending poll");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(resp).await["error"], "authorization_pending");

    // 3. Admin approves.
    let resp = handle_device_approve(
        State(context.clone()),
        Extension(super_admin_token()),
        Json(json!({ "user_code": user_code })),
    )
    .await
    .expect("approve");
    assert_eq!(resp.status(), StatusCode::OK);

    // 4. Poll after approval → a real admin JWT.
    let resp = handle_device_token(
        State(context.clone()),
        from(4),
        HeaderMap::new(),
        Json(token_poll(&device_code)),
    )
    .await
    .expect("approved poll");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let access_token = body["access_token"].as_str().unwrap();
    assert_eq!(body["token_type"], "Bearer");
    assert_eq!(
        access_token.split('.').count(),
        3,
        "access_token is a signed JWT, got: {access_token}"
    );

    // 5. Single-use: a second poll finds nothing (row consumed).
    let resp = handle_device_token(
        State(context),
        from(4),
        HeaderMap::new(),
        Json(token_poll(&device_code)),
    )
    .await
    .expect("second poll");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(resp).await["error"], "expired_token");
}

#[tokio::test]
async fn non_super_admin_cannot_approve_device_login() {
    let context = build_context().await;

    let resp = handle_device_authorization(State(context.clone()), from(4), HeaderMap::new())
        .await
        .expect("authorization");
    let body = body_json(resp).await;
    let device_code = body["device_code"].as_str().unwrap().to_owned();
    let user_code = body["user_code"].as_str().unwrap().to_owned();

    // An approval attempt by a token without the super-admin flag is
    // forbidden, and counted by the alert on refused approvals.
    let (events, guard) = log_capture::capture_events();
    let resp = handle_device_approve(
        State(context.clone()),
        Extension(non_super_admin_token()),
        Json(json!({ "user_code": user_code })),
    )
    .await
    .expect("approve attempt");
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    drop(guard);
    assert_eq!(refusals(&events), ["not a super-admin token"]);

    // And the login is still pending — no token can be minted.
    let resp = handle_device_token(
        State(context),
        from(4),
        HeaderMap::new(),
        Json(token_poll(&device_code)),
    )
    .await
    .expect("poll still pending");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(resp).await["error"], "authorization_pending");
}

#[tokio::test]
async fn unknown_device_code_is_rejected() {
    let context = build_context().await;
    let resp = handle_device_token(
        State(context),
        from(4),
        HeaderMap::new(),
        Json(token_poll("deadbeef-not-a-real-code")),
    )
    .await
    .expect("poll unknown");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(resp).await["error"], "expired_token");
}

/// A login nobody approved in time answers 410 "expired" until the next
/// login starts, which deletes the expired rows (carnet#1589). From then on
/// its code is no row at all, and the answer is the 404 of a code that was
/// never issued: so that 404 says the code is unknown or expired, not only
/// unknown, and tells the admin to start a new login.
#[tokio::test]
async fn an_expired_login_swept_by_the_next_one_is_answered_as_unknown_or_expired() {
    let context = build_context().await;
    let lapsed = "LAPS-ED00";
    let now = Timestamp::now().epoch_seconds();
    context
        .repos
        .oauth2_server
        .create_device_authorization(&DeviceAuthorization {
            device_code_hash: "hash-of-a-lapsed-device-code".to_owned(),
            user_code: lapsed.to_owned(),
            status: "pending".to_owned(),
            approved_by: None,
            created_at: now - 700,
            expires_at: now - 100,
            client_address: None,
            client_agent: None,
        })
        .await
        .unwrap();
    let approve = || {
        handle_device_approve(
            State(context.clone()),
            Extension(super_admin_token()),
            Json(json!({ "user_code": lapsed })),
        )
    };

    let (events, guard) = log_capture::capture_events();
    let resp = approve().await.expect("approve an expired login");
    assert_eq!(resp.status(), StatusCode::GONE, "expired, and still a row");

    handle_device_authorization(State(context.clone()), from(4), HeaderMap::new())
        .await
        .expect("the next login");
    let resp = approve().await.expect("approve a swept login");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    drop(guard);
    assert_eq!(refusals(&events), ["code expired", "no such login"]);
    let message = body_json(resp).await["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        message,
        format!("Unknown or expired user_code: {lapsed}. Start a new login for a new code.")
    );
}

#[tokio::test]
async fn the_minted_token_acts_as_the_approving_admin_and_names_no_email() {
    let context = build_context().await;
    let mut admin = User::new(
        "approving-admin@example.com".to_owned(),
        "hash".to_owned(),
        Some("Admin".to_owned()),
    );
    admin.role = UserRole::Admin;
    admin.user_status = UserStatus::Active;
    context.repos.users.create(&admin).await.unwrap();

    let resp = handle_device_authorization(State(context.clone()), from(4), HeaderMap::new())
        .await
        .expect("authorization");
    let body = body_json(resp).await;
    let device_code = body["device_code"].as_str().unwrap().to_owned();
    let user_code = body["user_code"].as_str().unwrap().to_owned();

    let approver = ValidatedAdminToken {
        operator_user_id: Some(admin.id),
        ..super_admin_token()
    };
    let resp = handle_device_approve(
        State(context.clone()),
        Extension(approver),
        Json(json!({ "user_code": user_code })),
    )
    .await
    .expect("approve");
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = handle_device_token(
        State(context.clone()),
        from(4),
        HeaderMap::new(),
        Json(token_poll(&device_code)),
    )
    .await
    .expect("approved poll");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    // The CLI that asked is told who approved it.
    assert_eq!(body["subject"], "approving-admin@example.com");

    let minted: Vec<_> = context
        .repos
        .admin
        .list_tokens(false)
        .await
        .unwrap()
        .into_iter()
        .filter(|token| token.operator_user_id == Some(admin.id))
        .collect();
    assert_eq!(minted.len(), 1, "one token acts as the approving admin");
    assert_eq!(
        minted[0].service_name,
        format!("device-cli:{}", admin.id),
        "the name is a label carrying the admin's id, never their email"
    );
    assert!(minted[0].is_super_admin);
}

/// A whole device login approved with a service token: the admin JWT the CLI
/// is handed, and the seconds it is told the token lasts.
async fn device_login(context: &Arc<AdminApiContext>) -> (String, i64) {
    let started = handle_device_authorization(State(context.clone()), from(4), HeaderMap::new())
        .await
        .expect("authorization");
    let started = body_json(started).await;
    handle_device_approve(
        State(context.clone()),
        Extension(super_admin_token()),
        Json(json!({ "user_code": started["user_code"] })),
    )
    .await
    .expect("approve");
    let minted = handle_device_token(
        State(context.clone()),
        from(4),
        HeaderMap::new(),
        Json(token_poll(started["device_code"].as_str().unwrap())),
    )
    .await
    .expect("approved poll");
    let minted = body_json(minted).await;
    (
        minted["access_token"].as_str().unwrap().to_owned(),
        minted["expires_in"]
            .as_i64()
            .expect("the CLI is told the token's lifetime"),
    )
}

/// What the admin gate reads off a super-admin token stored as `service`.
async fn stored_super_admin(context: &AdminApiContext, service: &str) -> ValidatedAdminToken {
    let minted = context
        .repos
        .admin
        .create_token(
            &CreateAdminTokenRequest::super_admin(service.to_owned()),
            &context.admin_jwt_secret,
            context.jwks_manager.as_ref(),
        )
        .await
        .unwrap();
    context
        .auth_service
        .authenticate(minted.jwt_token.expose_secret(), None)
        .await
        .expect("a stored token authenticates")
}

/// A device login is approved with a passkey or with a super-admin token
/// minted outside the device grant. The token of a device login approves
/// none, under each name the grant and the migrations have stored one as;
/// it may still deny one.
#[tokio::test]
async fn a_device_login_approves_no_other_login_and_may_deny_one() {
    let context = build_context().await;
    let (token, _) = device_login(&context).await;
    let fresh = context
        .auth_service
        .authenticate(&token, None)
        .await
        .expect("a fresh login authenticates");
    let callers = [
        fresh.clone(),
        stored_super_admin(&context, "device-cli:unresolved").await,
        stored_super_admin(&context, "device-cli:deleted-account").await,
    ];

    let started = handle_device_authorization(State(context.clone()), from(5), HeaderMap::new())
        .await
        .expect("authorization");
    let started = body_json(started).await;
    let decide = |caller: ValidatedAdminToken, action: &'static str| {
        handle_device_approve(
            State(context.clone()),
            Extension(caller),
            Json(json!({ "user_code": started["user_code"], "action": action })),
        )
    };
    let status = || async {
        context
            .repos
            .oauth2_server
            .get_device_authorization_by_user_code(started["user_code"].as_str().unwrap())
            .await
            .unwrap()
            .expect("the login is still a row")
            .status
    };

    for caller in callers {
        let name = caller.service_name.clone();
        let (events, guard) = log_capture::capture_events();
        let refused = decide(caller, "approve").await.expect("an answer");
        drop(guard);
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{name}");
        assert_eq!(refusals(&events), ["a device login's token"], "{name}");
        let body = body_json(refused).await;
        assert_eq!(body["success"], false, "{name}: {body}");
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .contains("a device login cannot approve another one"),
            "{name}: {body}"
        );
        assert_eq!(status().await, "pending", "{name}: nothing was decided");
    }

    let denied = decide(fresh, "deny").await.expect("an answer");
    assert_eq!(denied.status(), StatusCode::OK, "a device login may deny");
    assert_eq!(status().await, "denied", "the login was denied");
}

/// A super-admin token minted outside the device grant approves a login.
#[tokio::test]
async fn a_super_admin_service_token_approves_a_device_login() {
    let context = build_context().await;
    let caller = stored_super_admin(&context, "break-glass").await;
    let started = handle_device_authorization(State(context.clone()), from(5), HeaderMap::new())
        .await
        .expect("authorization");
    let started = body_json(started).await;
    let approved = handle_device_approve(
        State(context.clone()),
        Extension(caller),
        Json(json!({ "user_code": started["user_code"] })),
    )
    .await
    .expect("an answer");
    assert_eq!(approved.status(), StatusCode::OK, "the approval is taken");
    let minted = handle_device_token(
        State(context),
        from(5),
        HeaderMap::new(),
        Json(token_poll(started["device_code"].as_str().unwrap())),
    )
    .await
    .expect("approved poll");
    assert_eq!(minted.status(), StatusCode::OK, "the poll mints the token");
}

/// A device login's token lasts 30 days, on its row and in the JWT alike,
/// and the CLI is told so.
#[tokio::test]
async fn a_device_login_lasts_thirty_days() {
    let context = build_context().await;
    let (token, expires_in) = device_login(&context).await;
    let thirty_days = 30 * 24 * 60 * 60;
    assert!(
        (thirty_days - 60..=thirty_days).contains(&expires_in),
        "the CLI is told 30 days: {expires_in}"
    );

    let validated = context
        .auth_service
        .authenticate(&token, None)
        .await
        .expect("a fresh login authenticates");
    let claimed = validated.user_info.expect("the claims")["exp"]
        .as_i64()
        .unwrap()
        - Timestamp::now().epoch_seconds();
    assert!(
        (thirty_days - 60..=thirty_days).contains(&claimed),
        "the JWT ends with the row: {claimed}"
    );
    let row = context
        .repos
        .admin
        .get_token_by_id(&validated.token_id)
        .await
        .unwrap()
        .expect("the minted row");
    let stored = row.expires_at.expect("the row expires") - Timestamp::now();
    assert!(
        (29..=30).contains(&stored.num_days()),
        "the row lasts 30 days: {stored}"
    );
}

/// The row's expiry is honoured though the JWT is good for longer: what the
/// migration writes on a token minted with no expiry ends that token.
#[tokio::test]
async fn a_token_whose_row_expired_is_refused_though_its_jwt_has_not() {
    let context = build_context().await;
    let (token, _) = device_login(&context).await;
    let id = context
        .auth_service
        .authenticate(&token, None)
        .await
        .expect("premise: the login authenticates")
        .token_id;
    restamp(
        &context.database,
        "UPDATE admin_tokens SET expires_at = $1 WHERE id = $2",
        Timestamp::now() - Elapsed::hours(1),
        &id,
        None,
    )
    .await;
    let refused = context
        .auth_service
        .authenticate(&token, None)
        .await
        .expect_err("the row has expired");
    assert!(
        refused.message.contains("expired"),
        "the caller is told why: {refused}"
    );
}

/// The JWT's own expiry is honoured whatever the row says.
#[tokio::test]
async fn an_admin_jwt_past_its_expiry_is_refused() {
    let jwks = common::get_shared_test_jwks();
    let manager = AdminJwtManager::new();
    let sign = |expires_at: Timestamp| {
        manager
            .generate_token(
                "token-id",
                "device-cli:service",
                &AdminPermissions::super_admin(),
                &TokenScope {
                    is_super_admin: true,
                    expires_at: Some(expires_at),
                    tenant_id: None,
                },
                &*jwks,
            )
            .unwrap()
    };
    assert!(
        manager
            .validate_token(&sign(Timestamp::now() + Elapsed::hours(1)), &*jwks)
            .is_ok(),
        "premise: a live JWT verifies"
    );
    assert!(
        manager
            .validate_token(&sign(Timestamp::now() - Elapsed::hours(1)), &*jwks)
            .is_err(),
        "an expired JWT is refused"
    );
}

/// The admin who decides is shown who asked: the address the limiter meters,
/// and the program and system of the user agent, without its version.
#[tokio::test]
async fn a_login_records_who_started_it() {
    let context = build_context().await;
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, "pierre-cli/0.3.0 (Macintosh)".parse().unwrap());
    let started = handle_device_authorization(State(context.clone()), from(9), headers)
        .await
        .expect("authorization");
    let started = body_json(started).await;
    let stored = context
        .repos
        .oauth2_server
        .get_device_authorization_by_user_code(started["user_code"].as_str().unwrap())
        .await
        .unwrap()
        .expect("the pending login");
    assert_eq!(
        stored.client_address.as_deref(),
        Some("198.51.100.9"),
        "the address it was started from"
    );
    assert_eq!(
        stored.client_agent.as_deref(),
        Some("pierre-cli on macOS"),
        "the program and system, no version"
    );
}

/// Ten logins a minute start from one address; the next is refused with a
/// wait, and another address is not affected.
#[tokio::test]
async fn an_address_starts_ten_logins_a_minute() {
    let context = build_context().await;
    for n in 0..10 {
        let resp = handle_device_authorization(State(context.clone()), from(1), HeaderMap::new())
            .await
            .expect("authorization");
        assert_eq!(resp.status(), StatusCode::OK, "login {n} starts");
    }
    let refused = handle_device_authorization(State(context.clone()), from(1), HeaderMap::new())
        .await
        .expect("a refusal is an answer");
    assert_eq!(
        refused.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the 11th login is refused"
    );
    assert!(
        refused.headers().contains_key(RETRY_AFTER),
        "the refusal names a wait"
    );
    let elsewhere = handle_device_authorization(State(context), from(2), HeaderMap::new())
        .await
        .expect("authorization");
    assert_eq!(
        elsewhere.status(),
        StatusCode::OK,
        "another address is metered on its own"
    );
}

/// A minute of polling every 5 s is answered every time; a flood is told to
/// slow down, which the CLI answers by waiting longer.
#[tokio::test]
async fn a_poll_flood_is_told_to_slow_down_and_a_normal_poll_is_not() {
    let context = build_context().await;
    let started = handle_device_authorization(State(context.clone()), from(1), HeaderMap::new())
        .await
        .expect("authorization");
    let started = body_json(started).await;
    let device_code = started["device_code"].as_str().unwrap().to_owned();
    let poll = || async {
        let resp = handle_device_token(
            State(context.clone()),
            from(1),
            HeaderMap::new(),
            Json(token_poll(&device_code)),
        )
        .await
        .expect("poll");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "RFC 8628 errors");
        body_json(resp).await["error"].as_str().unwrap().to_owned()
    };
    for n in 0..12 {
        assert_eq!(poll().await, "authorization_pending", "poll {n}");
    }
    let mut last = String::new();
    for _ in 12..61 {
        last = poll().await;
    }
    assert_eq!(last, "slow_down", "the 61st poll in a minute");
}
