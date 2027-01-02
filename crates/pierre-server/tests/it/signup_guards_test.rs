// ABOUTME: Self-serve sign-up guards end to end: kill switch, 24-hour ceiling, per-address window, Turnstile, verified activation
// ABOUTME: Drives the real register, signup-config, verify-email and admin settings routes over one database (carnet#1063)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Self-serve sign-up stays bounded once it can activate itself:
//!
//! 1. the admin's kill switch closes every self-serve door, and an admin's
//!    invitation still opens an account;
//! 2. the 24-hour ceiling refuses past the accounts it admits;
//!    both refusals are a 429 reading the paused message;
//! 3. one client address gets a window of sign-ups, resends and confirmation
//!    presses, and another address its own;
//! 4. with Turnstile configured, a missing or refused token is refused and
//!    an outage at Cloudflare is not;
//! 5. with sign-up open to verified addresses, proving the address — by the
//!    link, or before a later sign-in — is what activates the account, and an
//!    unproven one never activates; choosing the free plan activates nobody,
//!    and an account proven first is still asked its plan;
//! 6. the confirmation link is claimed only by the page's button, so a
//!    scanner following it spends nothing, a second press answers as the
//!    first, and an expired link re-sends from itself;
//! 7. the admin settings route reads and writes every knob, for a
//!    credential that reaches the whole platform and no other.

use crate::admin_token_routes_test::{bearer, mint, mint_bound};
use crate::common;
use crate::helpers;
use crate::passkey_enrolment_test::Mailbox;
use secrecy::SecretString;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::StatusCode;
use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use futures_util::future::join_all;
use helpers::axum_test::AxumTestRequest;
use helpers::billing_switch::set_billing_open;
use helpers::notify_capture::capture_logs;
use helpers::sign_up::{account_at, settle, with_bot_check, TEST_SITE_KEY};
use pierre_auth::dto::auth::{LoginRequest, RegisterRequest};
use pierre_auth::human_check::HumanCheckVerdict;
use pierre_auth::security::cookies::registering_browser_cookie_name;
use pierre_config::admin_types::ConfigScope;
use pierre_config::constants::oauth_rate_limiting::SIGN_UP_RPM;
use pierre_config::environment::{
    AppBehaviorConfig, BackupConfig, DatabaseConfig, DatabaseUrl, Environment, SecurityConfig,
    SecurityHeadersConfig, ServerConfig,
};
use pierre_core::admin::models::{AdminPermission, AdminPermissions};
use pierre_core::constants::legal::{
    MIN_AGE, PRIVACY_ACCEPTANCE_VERSION, PRIVACY_URL, TERMS_ACCEPTANCE_VERSION, TERMS_URL,
};
use pierre_core::models::{InvitationKind, TenantId, UserStatus};
use pierre_database::database::system_settings::{
    SETTING_SIGNUP_DAILY_LIMIT_RESET_AT, SETTING_SIGNUP_OPEN,
};
use pierre_mcp_server::constants::system_config::STARTER_MONTHLY_LIMIT;
use pierre_mcp_server::mcp::resources::{ServerContext, ServerContextOptions};
use pierre_routes_admin::{AdminApiContext, AdminApiContextInit, AdminRoutes};
use pierre_routes_auth::AuthRoutes;
use pierre_services::invitation::{self, InviteOutcome};
use pierre_services::link_token::generate_link_token;
use pierre_services::signup_domains::{
    MailHost, MailHostLookup, SignupDomains, EMAIL_DOMAIN_REFUSED,
};
use pierre_services::signup_policy::{
    resolve_signup_policy, set_signup_policy, SignupPolicyUpdate, SIGNUP_PAUSED,
};
use pierre_test_support::account::accept_current_terms;
use serde_json::{json, Value};
use uuid::Uuid;

const PASSWORD: &str = "securePassword123";

/// The cookie of the one browser these tests register and confirm in: the
/// form keeps a secret the browser already has.
fn browser_cookie() -> String {
    format!(
        "{}=AbCd1234EfGh5678.IjKl9012MnOp3456QrSt7890",
        registering_browser_cookie_name()
    )
}

/// A real server context over an in-memory database, with registration left
/// in the pending → admin-approval posture.
pub(crate) async fn context() -> ServerContext {
    common::init_server_config();
    let database = common::create_test_database().await.unwrap();
    let auth_manager = common::create_test_auth_manager();
    let cache = common::create_test_cache().await.unwrap();
    let temp_dir = tempfile::tempdir().unwrap();
    let config = Arc::new(ServerConfig {
        http_port: 8081,
        database: DatabaseConfig {
            url: DatabaseUrl::Memory,
            backup: BackupConfig {
                directory: temp_dir.path().to_path_buf(),
                ..Default::default()
            },
            ..Default::default()
        },
        app_behavior: AppBehaviorConfig {
            ci_mode: true,
            auto_approve_users: false,
            ..Default::default()
        },
        security: SecurityConfig {
            headers: SecurityHeadersConfig {
                environment: Environment::Testing,
            },
            ..Default::default()
        },
        ..Default::default()
    });
    ServerContext::new(
        (*database).clone(),
        (*auth_manager).clone(),
        "test_jwt_secret",
        common::offline_config(config),
        cache,
        ServerContextOptions {
            rsa_key_size_bits: Some(2048),
            jwks_manager: Some(common::get_shared_test_jwks()),
            llm_provider: None,
            chat_provider: None,
            extra_tools: Vec::new(),
            billing_provider: None,
            turn_runner: None,
            archive_imports: None,
            live_records: None,
            blobs: None,
            lab_reader: None,
            pdf_text_bin: None,
            contremaitre: None,
            #[cfg(feature = "client-messaging")]
            channel_adapters: common::offline_adapters(),
        },
    )
    .await
    .unwrap()
}

/// The auth routes as served behind a TCP peer at `client`, outside every
/// trusted network, so the peer is the client the window is keyed on.
pub(crate) fn auth_routes_from(resources: &ServerContext, client: Ipv4Addr) -> Router {
    AuthRoutes::routes(resources.auth_routes_context())
        .layer(MockConnectInfo(SocketAddr::new(IpAddr::V4(client), 40_000)))
}

fn auth_routes(resources: &ServerContext) -> Router {
    auth_routes_from(resources, Ipv4Addr::new(203, 0, 113, 7))
}

async fn register(router: Router, email: &str, token: Option<&str>) -> (u16, Value) {
    let mut body = json!({ "email": email, "password": PASSWORD });
    if let Some(token) = token {
        body["turnstile_token"] = json!(token);
    }
    let response = AxumTestRequest::post("/api/auth/register")
        .header("cookie", &browser_cookie())
        .json(&body)
        .send(router)
        .await;
    let status = response.status();
    let text = response.body_text();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn signup_config(router: Router) -> Value {
    let response = AxumTestRequest::get("/api/auth/signup-config")
        .send(router)
        .await;
    assert_eq!(response.status(), 200);
    response.json()
}

async fn status_of(resources: &ServerContext, email: &str) -> UserStatus {
    account_at(resources, email).await.user_status
}

async fn set_policy(resources: &ServerContext, update: SignupPolicyUpdate) {
    let human_check = resources.auth.human_check.is_some();
    set_signup_policy(&resources.agent.database, update, human_check)
        .await
        .unwrap();
}

async fn context_with_check(verdict: HumanCheckVerdict) -> Arc<ServerContext> {
    with_bot_check(&context().await, verdict)
}

// ---------------------------------------------------------------------------
// 1. The kill switch
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_closed_switch_refuses_the_register_form_and_says_so_up_front() {
    let resources = context().await;
    set_policy(
        &resources,
        SignupPolicyUpdate {
            open: Some(false),
            ..Default::default()
        },
    )
    .await;

    let (status, body) = register(auth_routes(&resources), "closed@example.com", None).await;
    assert_eq!(
        status, 429,
        "a paused sign-up is a spent quota, told in words"
    );
    assert!(
        body.to_string().contains(SIGNUP_PAUSED),
        "the refusal reads the paused message: {body}"
    );
    assert!(
        resources
            .common
            .repos
            .users
            .get_by_email("closed@example.com")
            .await
            .unwrap()
            .is_none(),
        "a refused sign-up writes no account"
    );
    let config = signup_config(auth_routes(&resources)).await;
    assert_eq!(config["open"], false);
    assert_eq!(config["open_with_code"], false, "no code opens the switch");
}

#[tokio::test]
async fn a_closed_switch_closes_the_stranger_doors_but_not_an_admins_invitation() {
    let resources = context().await;
    set_policy(
        &resources,
        SignupPolicyUpdate {
            open: Some(false),
            ..Default::default()
        },
    )
    .await;
    let service = resources.account_service();

    let refused = service
        .self_register(RegisterRequest {
            analytics_consent: None,
            product_updates_email: None,
            email: "stranger@example.com".to_owned(),
            password: SecretString::from(PASSWORD.to_owned()),
            display_name: None,
            legal_acceptance: None,
        })
        .await
        .expect_err("the link page and in-chat sign-up go through self_register");
    assert!(refused.message.ends_with(SIGNUP_PAUSED));

    let issued = match invitation::issue(
        &resources.common.repos,
        "admin-invited@example.com",
        None,
        InvitationKind::Account,
    )
    .await
    .expect("issuing must succeed")
    {
        InviteOutcome::Issued(issued) => issued,
        other => panic!("the address has no account and a fresh budget: {other:?}"),
    };
    let (response, _) = service
        .accept_invitation(&issued.token, PASSWORD.to_owned(), None, None, None, None)
        .await
        .expect("an admin's invitation is not a self-serve sign-up");
    assert_eq!(response.user_status, UserStatus::Active);
}

#[tokio::test]
async fn reopening_the_switch_admits_sign_ups_again() {
    let resources = context().await;
    set_policy(
        &resources,
        SignupPolicyUpdate {
            open: Some(false),
            ..Default::default()
        },
    )
    .await;
    set_policy(
        &resources,
        SignupPolicyUpdate {
            open: Some(true),
            ..Default::default()
        },
    )
    .await;

    let (status, _) = register(auth_routes(&resources), "reopened@example.com", None).await;
    assert_eq!(status, 201);
    assert_eq!(signup_config(auth_routes(&resources)).await["open"], true);
}

// ---------------------------------------------------------------------------
// 2. The 24-hour ceiling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_ceiling_admits_up_to_its_limit_then_refuses() {
    let resources = context().await;
    let existing = resources
        .common
        .repos
        .users
        .count_created_since(Timestamp::now() - Elapsed::hours(24))
        .await
        .unwrap();
    // Room for exactly one more account in the window.
    set_policy(
        &resources,
        SignupPolicyUpdate {
            daily_limit: Some(existing + 1),
            ..Default::default()
        },
    )
    .await;

    let (first, _) = register(
        auth_routes_from(&resources, Ipv4Addr::new(203, 0, 113, 10)),
        "under-ceiling@example.com",
        None,
    )
    .await;
    assert_eq!(first, 201, "the ceiling admits up to its limit");

    let (second, body) = register(
        auth_routes_from(&resources, Ipv4Addr::new(203, 0, 113, 11)),
        "over-ceiling@example.com",
        None,
    )
    .await;
    assert_eq!(second, 429, "past the ceiling, from any address: {body}");
    assert!(body.to_string().contains(SIGNUP_PAUSED), "{body}");
    let config = signup_config(auth_routes(&resources)).await;
    assert_eq!(config["open"], false);
    assert_eq!(config["open_with_code"], true, "a code is past the ceiling");
}

#[tokio::test]
async fn the_ceiling_counts_only_the_last_24_hours() {
    let resources = context().await;
    let users = &resources.common.repos.users;
    let before = users
        .count_created_since(Timestamp::now() - Elapsed::hours(24))
        .await
        .unwrap();
    let (status, _) = register(auth_routes(&resources), "counted@example.com", None).await;
    assert_eq!(status, 201);

    let window = users
        .count_created_since(Timestamp::now() - Elapsed::hours(24))
        .await
        .unwrap();
    assert_eq!(window, before + 1, "a new account falls in the window");
    let future = users
        .count_created_since(Timestamp::now() + Elapsed::hours(1))
        .await
        .unwrap();
    assert_eq!(future, 0, "nothing was created after now");
}

// ---------------------------------------------------------------------------
// 3. The per-address window
// ---------------------------------------------------------------------------

#[tokio::test]
async fn one_address_gets_a_window_of_sign_ups_and_another_address_its_own() {
    let resources = context().await;
    // The window under test, not the hourly ceiling every address shares.
    set_policy(
        &resources,
        SignupPolicyUpdate {
            hourly_limit: Some(0),
            ..Default::default()
        },
    )
    .await;
    let crowded = Ipv4Addr::new(198, 51, 100, 20);

    for n in 0..SIGN_UP_RPM {
        let (status, body) = register(
            auth_routes_from(&resources, crowded),
            &format!("window-{n}@example.com"),
            None,
        )
        .await;
        assert_eq!(status, 201, "sign-up {n} is within the window: {body}");
    }

    let response = AxumTestRequest::post("/api/auth/register")
        .json(&json!({ "email": "window-over@example.com", "password": PASSWORD }))
        .send(auth_routes_from(&resources, crowded))
        .await;
    assert_eq!(response.status(), 429, "past the address's window");
    assert!(
        response.header("retry-after").is_some(),
        "the refusal says when to retry"
    );

    let (elsewhere, _) = register(
        auth_routes_from(&resources, Ipv4Addr::new(198, 51, 100, 21)),
        "window-elsewhere@example.com",
        None,
    )
    .await;
    assert_eq!(elsewhere, 201, "another address keeps its own window");
}

#[tokio::test]
async fn verification_resends_count_in_the_same_window() {
    let resources = context().await;
    let client = Ipv4Addr::new(198, 51, 100, 30);
    for _ in 0..SIGN_UP_RPM {
        let response = AxumTestRequest::post("/api/auth/resend-verification")
            .json(&json!({ "email": "nobody@example.com" }))
            .send(auth_routes_from(&resources, client))
            .await;
        assert_eq!(
            response.status(),
            200,
            "the neutral answer, within the window"
        );
    }
    let response = AxumTestRequest::post("/api/auth/resend-verification")
        .json(&json!({ "email": "nobody@example.com" }))
        .send(auth_routes_from(&resources, client))
        .await;
    assert_eq!(
        response.status(),
        429,
        "one address cannot spread resends across many accounts"
    );
}

#[tokio::test]
async fn confirmation_presses_count_in_the_same_window() {
    let resources = context().await;
    let client = Ipv4Addr::new(198, 51, 100, 31);
    for _ in 0..SIGN_UP_RPM {
        assert_eq!(
            press_confirm_from(&resources, client, "unknown.verifier").await,
            "invalid",
            "an answer, within the window"
        );
    }
    let response = AxumTestRequest::post("/api/auth/verify-email")
        .json(&json!({ "token": "unknown.verifier" }))
        .send(auth_routes_from(&resources, client))
        .await;
    assert_eq!(
        response.status(),
        429,
        "one address cannot press through tokens faster than a person would"
    );
}

// ---------------------------------------------------------------------------
// 4. The bot check
// ---------------------------------------------------------------------------

#[tokio::test]
async fn without_turnstile_keys_the_form_runs_unchecked() {
    let resources = context().await;
    let config = signup_config(auth_routes(&resources)).await;
    assert_eq!(config["turnstile_site_key"], Value::Null);
    let (status, _) = register(auth_routes(&resources), "unchecked@example.com", None).await;
    assert_eq!(status, 201);
}

/// The register and invitation forms show the required legal box before any
/// session exists, so the public config carries what it shows and sends back:
/// the server's versions, links and minimum age, never a client copy
/// (carnet#1081).
#[tokio::test]
async fn the_config_hands_the_form_the_legal_requirement() {
    let resources = context().await;
    let legal = &signup_config(auth_routes(&resources)).await["legal"];
    assert_eq!(legal["terms_version"], TERMS_ACCEPTANCE_VERSION, "{legal}");
    assert_eq!(
        legal["privacy_version"], PRIVACY_ACCEPTANCE_VERSION,
        "{legal}"
    );
    assert_eq!(legal["min_age"], MIN_AGE, "{legal}");
    assert_eq!(legal["terms_url"], TERMS_URL, "{legal}");
    assert_eq!(legal["privacy_url"], PRIVACY_URL, "{legal}");
}

#[tokio::test]
async fn a_configured_check_hands_the_form_its_site_key() {
    let resources = context_with_check(HumanCheckVerdict::Passed).await;
    assert_eq!(
        signup_config(auth_routes(&resources)).await["turnstile_site_key"],
        TEST_SITE_KEY
    );
}

#[tokio::test]
async fn a_sign_up_without_a_token_is_refused_when_the_check_is_on() {
    let resources = context_with_check(HumanCheckVerdict::Passed).await;
    let (status, _) = register(auth_routes(&resources), "no-token@example.com", None).await;
    assert_eq!(status, 403);
    let (empty, _) = register(auth_routes(&resources), "empty-token@example.com", Some("")).await;
    assert_eq!(empty, 403, "an empty token is no token");
}

#[tokio::test]
async fn a_token_cloudflare_refuses_is_refused_and_writes_no_account() {
    let resources = context_with_check(HumanCheckVerdict::Failed).await;
    let (status, _) = register(auth_routes(&resources), "bot@example.com", Some("forged")).await;
    assert_eq!(status, 403);
    assert!(resources
        .common
        .repos
        .users
        .get_by_email("bot@example.com")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_vouched_token_signs_up() {
    let resources = context_with_check(HumanCheckVerdict::Passed).await;
    let (status, _) = register(auth_routes(&resources), "human@example.com", Some("ok")).await;
    assert_eq!(status, 201);
}

#[tokio::test]
async fn cloudflare_out_of_reach_does_not_close_sign_up() {
    let resources = context_with_check(HumanCheckVerdict::Unavailable).await;
    let (status, _) = register(auth_routes(&resources), "outage@example.com", Some("ok")).await;
    assert_eq!(
        status, 201,
        "the window and the ceiling still bound sign-up during an outage"
    );
}

// ---------------------------------------------------------------------------
// 5. Activation on a verified address
// ---------------------------------------------------------------------------

/// Sign-up open to verified addresses, behind a bot check that vouches for
/// every token.
pub(crate) async fn self_activating() -> Arc<ServerContext> {
    let resources = context_with_check(HumanCheckVerdict::Passed).await;
    set_policy(
        &resources,
        SignupPolicyUpdate {
            activate_on_verified_email: Some(true),
            ..Default::default()
        },
    )
    .await;
    resources
}

/// Store a confirmation link for `user_id` valid for `ttl_minutes` (negative
/// for one already expired), returning the token it mails.
pub(crate) async fn mint_link(
    resources: &ServerContext,
    user_id: Uuid,
    ttl_minutes: i64,
) -> String {
    let generated = generate_link_token();
    resources
        .common
        .repos
        .email_verification
        .store_token(
            user_id,
            &generated.selector,
            &generated.verifier_hash,
            ttl_minutes,
        )
        .await
        .unwrap();
    generated.token
}

/// Press the confirmation page's button for `token`, returning the outcome.
async fn press_confirm(resources: &ServerContext, token: &str) -> String {
    press_confirm_from(resources, Ipv4Addr::new(203, 0, 113, 7), token).await
}

/// Press the confirmation page's button for `token` from `client`.
async fn press_confirm_from(resources: &ServerContext, client: Ipv4Addr, token: &str) -> String {
    let response = AxumTestRequest::post("/api/auth/verify-email")
        .header("cookie", &browser_cookie())
        .json(&json!({ "token": token }))
        .send(auth_routes_from(resources, client))
        .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    let body: Value = response.json();
    body["status"].as_str().unwrap().to_owned()
}

/// Follow a confirmation link minted for `user_id` the whole way, as a person
/// does: the link opens the page, the page's button confirms.
async fn follow_confirmation_link(resources: &ServerContext, user_id: Uuid) -> String {
    let token = mint_link(resources, user_id, 60).await;
    press_confirm(resources, &token).await
}

#[tokio::test]
async fn an_unproven_sign_up_waits_and_is_told_to_confirm_its_address() {
    let resources = self_activating().await;
    let (status, body) =
        register(auth_routes(&resources), "unproven@example.com", Some("ok")).await;
    assert_eq!(status, 201);
    assert_eq!(
        body["user_status"], "pending",
        "nobody proved the address yet"
    );
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("Confirm your email address"),
        "the sign-up is told what activates it, not to wait for an admin: {body}"
    );
}

#[tokio::test]
async fn following_the_confirmation_link_activates_the_account() {
    let resources = self_activating().await;
    let user_id = registered(&resources, "proven@example.com").await;

    assert_eq!(
        follow_confirmation_link(&resources, user_id).await,
        "verified",
        "a proven address on a self-activating sign-up is ready to sign in"
    );
    assert_eq!(
        status_of(&resources, "proven@example.com").await,
        UserStatus::Active
    );
}

#[tokio::test]
async fn without_self_activation_a_proven_address_still_waits_for_review() {
    let resources = context().await;
    let user_id = registered(&resources, "reviewed@example.com").await;

    assert_eq!(
        follow_confirmation_link(&resources, user_id).await,
        "verified_pending",
        "a proven address still waits for a human when sign-up does not self-activate"
    );
    assert_eq!(
        status_of(&resources, "reviewed@example.com").await,
        UserStatus::Pending
    );
}

async fn login(resources: &ServerContext, email: &str) -> Value {
    let request: LoginRequest =
        serde_json::from_value(json!({ "email": email, "password": PASSWORD })).unwrap();
    let response = resources.account_service().login(request).await.unwrap();
    serde_json::to_value(response.user).unwrap()
}

#[tokio::test]
async fn an_address_proven_before_sign_up_opened_activates_at_the_next_sign_in() {
    let resources = context_with_check(HumanCheckVerdict::Passed).await;
    let user_id = registered(&resources, "early@example.com").await;
    resources
        .common
        .repos
        .email_verification
        .mark_verified(user_id)
        .await
        .unwrap();

    set_policy(
        &resources,
        SignupPolicyUpdate {
            activate_on_verified_email: Some(true),
            ..Default::default()
        },
    )
    .await;
    login(&resources, "early@example.com").await;
    assert_eq!(
        status_of(&resources, "early@example.com").await,
        UserStatus::Active
    );
}

#[tokio::test]
async fn an_unproven_address_never_activates_at_sign_in() {
    let resources = self_activating().await;
    register(
        auth_routes(&resources),
        "never-proven@example.com",
        Some("ok"),
    )
    .await;
    login(&resources, "never-proven@example.com").await;
    assert_eq!(
        status_of(&resources, "never-proven@example.com").await,
        UserStatus::Pending
    );
}

/// A session of `user_id`'s own, the terms accepted, so the plan step is
/// read as the person signing up reads it.
async fn own_session(resources: &Arc<ServerContext>, user_id: Uuid) -> String {
    accept_current_terms(&resources.common.repos, user_id)
        .await
        .unwrap();
    // SECURITY: Global lookup — a test fixture reading the account it made
    let user = resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await
        .unwrap()
        .expect("the account exists");
    format!(
        "Bearer {}",
        common::generate_test_token(resources, &user).await
    )
}

/// `request` on the plan step as `bearer`, answering 200 with the step.
async fn plan_step_call(
    resources: &Arc<ServerContext>,
    bearer: &str,
    request: AxumTestRequest,
) -> Value {
    let response = request
        .header("Authorization", bearer)
        .send(
            pierre_routes_billing::billing_routes::<ServerContext>()
                .with_state(Arc::clone(resources)),
        )
        .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    response.json()
}

/// Sign up with billing open to everyone.
async fn open_billing(policy_on: bool) -> Arc<ServerContext> {
    let resources = if policy_on {
        self_activating().await
    } else {
        Arc::new(context().await)
    };
    set_billing_open(&resources, ConfigScope::Global, true).await;
    resources
}

/// Choosing the free plan activates nobody by itself (carnet#1062, D1): the
/// proven address does, under the self-activating setting.
#[tokio::test]
async fn the_free_plan_chosen_then_the_address_proven_activates() {
    let resources = open_billing(true).await;
    let user_id = registered(&resources, "free-first@example.com").await;
    let bearer = own_session(&resources, user_id).await;

    let chosen = plan_step_call(
        &resources,
        &bearer,
        AxumTestRequest::put("/api/billing/plan-step").json(&json!({ "choice": "starter" })),
    )
    .await;
    assert_eq!(
        chosen["user_status"], "pending",
        "bug: choosing the free plan activated the account by itself"
    );

    let token = mint_link(&resources, user_id, 60).await;
    assert_eq!(
        press_confirm(&resources, &token).await,
        "verified",
        "bug: the confirmation link did not verify the address"
    );
    assert_eq!(
        status_of(&resources, "free-first@example.com").await,
        UserStatus::Active,
        "bug: choosing the free plan then proving the address did not activate the account"
    );
}

/// Activation does not wait for the plan step, and the step still asks the
/// account it activated (D2).
#[tokio::test]
async fn an_address_proven_first_activates_and_is_still_asked_its_plan() {
    let resources = open_billing(true).await;
    let user_id = registered(&resources, "proven-first@example.com").await;
    let token = mint_link(&resources, user_id, 60).await;
    assert_eq!(
        press_confirm(&resources, &token).await,
        "verified",
        "bug: the confirmation link did not verify the address"
    );
    assert_eq!(
        status_of(&resources, "proven-first@example.com").await,
        UserStatus::Active,
        "bug: proving the address first did not activate the account"
    );

    let bearer = own_session(&resources, user_id).await;
    let step = plan_step_call(
        &resources,
        &bearer,
        AxumTestRequest::get("/api/billing/plan-step"),
    )
    .await;
    assert_eq!(
        step["ask"], true,
        "bug: an account activated before it chose is never asked: {step}"
    );
}

/// With the setting off, neither the choice nor the proven address lets the
/// account in: it waits for review.
#[tokio::test]
async fn with_the_setting_off_the_free_plan_and_a_proven_address_still_wait_for_review() {
    let resources = open_billing(false).await;
    let user_id = registered(&resources, "reviewed-free@example.com").await;
    let bearer = own_session(&resources, user_id).await;
    plan_step_call(
        &resources,
        &bearer,
        AxumTestRequest::put("/api/billing/plan-step").json(&json!({ "choice": "starter" })),
    )
    .await;

    let token = mint_link(&resources, user_id, 60).await;
    assert_eq!(
        press_confirm(&resources, &token).await,
        "verified_pending",
        "bug: with the setting off the confirmation link did not answer verified_pending"
    );
    assert_eq!(
        status_of(&resources, "reviewed-free@example.com").await,
        UserStatus::Pending,
        "bug: with the setting off a proven address and the free plan activated the account"
    );
}

// ---------------------------------------------------------------------------
// 6. The confirmation link itself
// ---------------------------------------------------------------------------

/// Verification links minted for `user_id` in the last hour.
async fn links_minted(resources: &ServerContext, user_id: Uuid) -> i64 {
    resources
        .common
        .repos
        .email_verification
        .count_recent_tokens(user_id, Timestamp::now() - Elapsed::hours(1))
        .await
        .unwrap()
}

async fn registered(resources: &ServerContext, email: &str) -> Uuid {
    let (status, body) = register(auth_routes(resources), email, Some("ok")).await;
    assert_eq!(status, 201, "{body}");
    // The links counted below are the test's own, not the registration's.
    settle(resources).await;
    account_at(resources, email).await.id
}

#[tokio::test]
async fn following_the_link_opens_the_page_and_spends_nothing() {
    let resources = self_activating().await;
    let user_id = registered(&resources, "scanned@example.com").await;
    let token = mint_link(&resources, user_id, 60).await;

    // What a mail scanner does: GET the link, every time it sees it.
    for _ in 0..3 {
        let response = AxumTestRequest::get(&format!("/api/auth/verify-email?token={token}"))
            .send(auth_routes(&resources))
            .await;
        let location = response.header("location").expect("forwards to the page");
        assert!(
            location.ends_with(&format!("/verify-email#token={token}")),
            "the token rides in the fragment, never a query string: {location}"
        );
    }
    assert_eq!(
        status_of(&resources, "scanned@example.com").await,
        UserStatus::Pending,
        "a GET proves nothing"
    );
    assert_eq!(
        press_confirm(&resources, &token).await,
        "verified",
        "the person's own press still finds the link unspent"
    );
}

#[tokio::test]
async fn a_second_press_answers_as_the_first_did() {
    let resources = self_activating().await;
    let user_id = registered(&resources, "twice@example.com").await;
    let token = mint_link(&resources, user_id, 60).await;

    assert_eq!(
        press_confirm(&resources, &token).await,
        "verified",
        "the first press proves the address"
    );
    assert_eq!(
        press_confirm(&resources, &token).await,
        "verified",
        "a spent link on a proven address is not an expired link"
    );
}

#[tokio::test]
async fn a_spent_link_on_a_pending_account_still_says_it_waits_for_review() {
    let resources = context().await;
    let user_id = registered(&resources, "twice-pending@example.com").await;
    let token = mint_link(&resources, user_id, 60).await;

    assert_eq!(
        press_confirm(&resources, &token).await,
        "verified_pending",
        "the first press proves the address of an account still in review"
    );
    assert_eq!(
        press_confirm(&resources, &token).await,
        "verified_pending",
        "a second press on a pending account is not told the link expired"
    );
}

#[tokio::test]
async fn an_expired_link_resends_from_the_link_without_the_address() {
    let resources = self_activating().await;
    let user_id = registered(&resources, "expired@example.com").await;
    let token = mint_link(&resources, user_id, -1).await;

    assert_eq!(
        press_confirm(&resources, &token).await,
        "expired",
        "a genuine link past its lifetime on an unproven address is expired, not invalid"
    );

    let before = links_minted(&resources, user_id).await;
    let response = AxumTestRequest::post("/api/auth/resend-verification")
        .json(&json!({ "token": token }))
        .send(auth_routes(&resources))
        .await;
    assert_eq!(
        response.status(),
        200,
        "a resend by link answers with the neutral message"
    );
    settle(&resources).await;
    assert_eq!(
        links_minted(&resources, user_id).await,
        before + 1,
        "the link names its owner, so a fresh one is issued to them"
    );
}

#[tokio::test]
async fn a_wrong_verifier_learns_nothing_and_mails_nothing() {
    let resources = self_activating().await;
    let user_id = registered(&resources, "guessed@example.com").await;
    let token = mint_link(&resources, user_id, -1).await;
    let (selector, _) = token.split_once('.').unwrap();
    let forged = format!("{selector}.not-the-verifier");

    assert_eq!(
        press_confirm(&resources, &forged).await,
        "invalid",
        "a selector with the wrong verifier reveals nothing about the account"
    );

    let before = links_minted(&resources, user_id).await;
    let response = AxumTestRequest::post("/api/auth/resend-verification")
        .json(&json!({ "token": forged }))
        .send(auth_routes(&resources))
        .await;
    assert_eq!(response.status(), 200, "the same neutral answer");
    settle(&resources).await;
    assert_eq!(
        links_minted(&resources, user_id).await,
        before,
        "a selector alone cannot send mail"
    );
}

#[tokio::test]
async fn a_locked_out_link_answers_no_one_even_with_the_right_verifier() {
    let resources = self_activating().await;
    let user_id = registered(&resources, "locked@example.com").await;
    let token = mint_link(&resources, user_id, 60).await;
    let (selector, _) = token.split_once('.').unwrap();
    let forged = format!("{selector}.not-the-verifier");

    // Spend every attempt the token allows on wrong guesses, each from its
    // own address so no address window refuses one: the cap under test is
    // the token's, and spreading guesses across addresses does not escape it.
    for n in 0..5 {
        assert_eq!(
            press_confirm_from(&resources, Ipv4Addr::new(198, 51, 100, 40 + n), &forged).await,
            "invalid",
            "a wrong verifier is refused"
        );
    }
    assert_eq!(
        press_confirm(&resources, &token).await,
        "invalid",
        "past the attempt cap the real verifier no longer confirms, nor learns the link is expired"
    );

    let before = links_minted(&resources, user_id).await;
    let response = AxumTestRequest::post("/api/auth/resend-verification")
        .json(&json!({ "token": token }))
        .send(auth_routes(&resources))
        .await;
    assert_eq!(response.status(), 200, "the same neutral answer");
    settle(&resources).await;
    assert_eq!(
        links_minted(&resources, user_id).await,
        before,
        "a locked-out link cannot be used to mail a fresh one"
    );
    assert_eq!(
        status_of(&resources, "locked@example.com").await,
        UserStatus::Pending,
        "a locked-out link proves nothing"
    );
}

#[tokio::test]
async fn a_resend_names_the_account_one_way_only() {
    let resources = context().await;
    for body in [
        json!({}),
        json!({ "email": "a@example.com", "token": "s.v" }),
    ] {
        let response = AxumTestRequest::post("/api/auth/resend-verification")
            .json(&body)
            .send(auth_routes(&resources))
            .await;
        assert_eq!(response.status(), 400, "{body}");
    }
}

// ---------------------------------------------------------------------------
// 7. The admin settings route
// ---------------------------------------------------------------------------

fn admin_api(resources: &Arc<ServerContext>, human_check_configured: bool) -> Router {
    let mut context = AdminApiContext::new(AdminApiContextInit {
        database: resources.agent.database.clone(),
        repos: resources.common.repos.clone(),
        jwt_secret: resources.auth.admin_jwt_secret.to_string(),
        auth_manager: resources.auth.auth_manager.clone(),
        jwks_manager: resources.auth.jwks_manager.clone(),
        admin_api_key_monthly_limit: STARTER_MONTHLY_LIMIT,
        harness_config_registry: resources.fitness.harness_config_registry.clone(),
        guardian_config_registry: resources.fitness.guardian_config_registry.clone(),
        prompt_registry: resources.mcp.prompt_registry.clone(),
        tool_description_registry: resources.mcp.tool_description_registry.clone(),
        evidence_registry: resources.mcp.evidence_registry.clone(),
        messaging_strings_registry: resources.mcp.messaging_strings_registry.clone(),
        cageux_config_registry: resources.fitness.cageux_config_registry.clone(),
        persona_contract_registry: resources.fitness.persona_contract_registry.clone(),
        training_catalogue_registry: resources.mcp.training_catalogue_registry.clone(),
        contremaitre_config: None,
        app_behavior: resources.common.config.app_behavior.clone(),
    });
    context.human_check_configured = human_check_configured;
    AdminRoutes::routes(context)
}

/// A super-admin token's header, as `pierre-cli` sends.
async fn platform_bearer(resources: &Arc<ServerContext>) -> String {
    let token = mint(
        resources,
        "signup-settings",
        AdminPermissions::super_admin().to_vec(),
        true,
    )
    .await
    .unwrap();
    bearer(&token)
}

/// The header of a token bound to no tenant, without the super-admin flag.
async fn admin_bearer(resources: &Arc<ServerContext>, permissions: Vec<AdminPermission>) -> String {
    bearer(
        &mint(resources, "signup-settings", permissions, false)
            .await
            .unwrap(),
    )
}

#[tokio::test]
async fn the_admin_route_reads_and_writes_every_knob() {
    let resources = Arc::new(context().await);
    let bearer = platform_bearer(&resources).await;

    let shown: Value = AxumTestRequest::get("/admin/settings/signup")
        .header("authorization", &bearer)
        .send(admin_api(&resources, true))
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(shown["data"]["open"], true);
    assert_eq!(shown["data"]["hourly_limit"], 5, "five an hour by default");
    assert_eq!(
        shown["data"]["daily_limit"], 25,
        "twenty-five a day by default"
    );
    assert_eq!(shown["data"]["counted_last_hour"], 0, "{shown}");
    assert_eq!(shown["data"]["activate_on_verified_email"], false);
    assert_eq!(shown["data"]["turnstile_configured"], true);
    assert!(shown["data"]["counted"].is_i64());
    assert!(shown["data"]["counted_since"].is_string());

    let updated: Value = AxumTestRequest::put("/admin/settings/signup")
        .header("authorization", &bearer)
        .json(&json!({
            "open": false,
            "daily_limit": 0,
            "hourly_limit": 12,
            "activate_on_verified_email": true
        }))
        .send(admin_api(&resources, true))
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(updated["data"]["open"], false);
    assert_eq!(updated["data"]["daily_limit"], 0);
    assert_eq!(updated["data"]["activate_on_verified_email"], true);

    // A partial write leaves the other knobs as stored.
    let partial: Value = AxumTestRequest::put("/admin/settings/signup")
        .header("authorization", &bearer)
        .json(&json!({ "open": true }))
        .send(admin_api(&resources, true))
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(partial["data"]["open"], true);
    assert_eq!(partial["data"]["hourly_limit"], 12, "{partial}");
    assert_eq!(partial["data"]["daily_limit"], 0);
    assert_eq!(partial["data"]["activate_on_verified_email"], true);
}

#[tokio::test]
async fn the_admin_route_refuses_an_out_of_range_ceiling_and_a_token_without_manage_users() {
    let resources = Arc::new(context().await);
    let bearer = platform_bearer(&resources).await;
    let response = AxumTestRequest::put("/admin/settings/signup")
        .header("authorization", &bearer)
        .json(&json!({ "daily_limit": -1 }))
        .send(admin_api(&resources, false))
        .await;
    assert_eq!(response.status(), 400);

    let reader = admin_bearer(&resources, vec![AdminPermission::ListKeys]).await;
    let response = AxumTestRequest::put("/admin/settings/signup")
        .header("authorization", &reader)
        .json(&json!({ "open": false }))
        .send(admin_api(&resources, false))
        .await;
    assert_eq!(response.status(), 403);
    assert_eq!(
        signup_config(auth_routes(&resources)).await["open"],
        true,
        "a refused write changes nothing"
    );
}

/// The settings apply to every tenant's sign-ups, so `ManageUsers` alone does
/// not reach them: a token without the super-admin flag, bound to one tenant
/// or to none, neither reads nor changes them, nor restarts the count.
#[tokio::test]
async fn the_admin_route_refuses_a_token_that_does_not_reach_the_platform() {
    let resources = Arc::new(context().await);
    let manage_users = || vec![AdminPermission::ManageUsers];
    let unbound = admin_bearer(&resources, manage_users()).await;
    let bound = mint_bound(
        &resources,
        "tenant-desk",
        manage_users(),
        TenantId::generate(),
    )
    .await
    .unwrap();
    let policy = resolve_signup_policy(&resources.agent.database, true).await;

    for (who, token) in [("unbound", unbound), ("bound", bearer(&bound))] {
        for (what, request) in [
            ("read", AxumTestRequest::get("/admin/settings/signup")),
            (
                "write",
                AxumTestRequest::put("/admin/settings/signup").json(&json!({
                    "open": false, "daily_limit": 0, "activate_on_verified_email": true
                })),
            ),
            (
                "reset",
                AxumTestRequest::post("/admin/settings/signup/reset").json(&json!({})),
            ),
        ] {
            let response = request
                .header("authorization", &token)
                .send(admin_api(&resources, true))
                .await;
            let status = response.status();
            let answer = response.body_text();
            assert_eq!(status, 403, "{what}, {who}: {answer}");
            assert!(
                answer.contains("applies to the whole platform"),
                "{what}, {who}: refused by the scope rule, not by a permission: {answer}"
            );
        }
    }

    assert_eq!(
        resolve_signup_policy(&resources.agent.database, true).await,
        policy,
        "a refused write changes no setting"
    );
    assert!(
        resources
            .agent
            .database
            .get_system_setting(SETTING_SIGNUP_DAILY_LIMIT_RESET_AT)
            .await
            .unwrap()
            .is_none(),
        "a refused reset restarts no count"
    );
}

/// Activation on a proven address needs the bot check: the route refuses to
/// turn it on without one, and one stored while a check was configured stops
/// activating the moment the check is gone.
#[tokio::test]
async fn activation_on_a_proven_address_needs_the_bot_check() {
    let bare = Arc::new(context().await);
    let bearer = platform_bearer(&bare).await;
    let refused = AxumTestRequest::put("/admin/settings/signup")
        .header("authorization", &bearer)
        .json(&json!({ "activate_on_verified_email": true, "open": false }))
        .send(admin_api(&bare, false))
        .await;
    assert_eq!(refused.status(), 400, "{}", refused.body_text());
    assert_eq!(
        signup_config(auth_routes(&bare)).await["open"],
        true,
        "a refused write stores none of its fields"
    );

    let checked = with_bot_check(&bare, HumanCheckVerdict::Passed);
    set_policy(
        &checked,
        SignupPolicyUpdate {
            activate_on_verified_email: Some(true),
            ..Default::default()
        },
    )
    .await;
    let shown: Value = AxumTestRequest::get("/admin/settings/signup")
        .header("authorization", &bearer)
        .send(admin_api(&bare, false))
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(
        shown["data"]["activate_on_verified_email"], false,
        "{shown}"
    );
    assert_eq!(
        shown["data"]["activation_needs_human_check"], true,
        "{shown}"
    );

    let user_id = registered(&bare, "no-check@example.com").await;
    assert_eq!(
        follow_confirmation_link(&bare, user_id).await,
        "verified_pending",
        "with no check in force a proven address waits for review"
    );
    let user_id = registered(&checked, "with-check@example.com").await;
    assert_eq!(
        follow_confirmation_link(&checked, user_id).await,
        "verified",
        "the control: the same setting behind a check activates"
    );
}

// ---------------------------------------------------------------------------
// 8. The hourly ceiling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_hourly_ceiling_refuses_past_its_places_and_says_which_bound_it_was() {
    let resources = context().await;
    set_policy(
        &resources,
        SignupPolicyUpdate {
            hourly_limit: Some(2),
            ..Default::default()
        },
    )
    .await;
    // A weak password opens no account, so it uses up no place.
    for n in 0..3 {
        let response = AxumTestRequest::post("/api/auth/register")
            .json(&json!({ "email": format!("weak-{n}@example.com"), "password": "short" }))
            .send(auth_routes_from(
                &resources,
                Ipv4Addr::new(198, 51, 100, 60),
            ))
            .await;
        assert_eq!(response.status(), 400, "weak password {n}");
    }
    for n in 0..2 {
        let (status, body) = register(
            auth_routes(&resources),
            &format!("burst-{n}@example.com"),
            None,
        )
        .await;
        assert_eq!(status, 201, "place {n}: {body}");
    }
    assert_eq!(signup_config(auth_routes(&resources)).await["open"], false);

    let (logs, guard) = capture_logs();
    let (status, body) = register(auth_routes(&resources), "burst-over@example.com", None).await;
    drop(guard);
    assert_eq!(status, 429, "the third of two: {body}");
    assert!(body.to_string().contains(SIGNUP_PAUSED), "{body}");
    assert!(
        logs.events().iter().any(|line| line
            .fields
            .get("abuse_signal")
            .is_some_and(|signal| signal == "sign_up_burst")),
        "the refusal carries the field its alert counts"
    );
}

#[tokio::test]
async fn sign_ups_arriving_together_keep_no_more_places_than_the_ceiling() {
    let resources = context().await;
    set_policy(
        &resources,
        SignupPolicyUpdate {
            hourly_limit: Some(2),
            ..Default::default()
        },
    )
    .await;
    let service = resources.account_service();
    let outcomes = join_all((0..6).map(|n| {
        service.self_register(RegisterRequest {
            analytics_consent: None,
            product_updates_email: None,
            email: format!("together-{n}@example.com"),
            password: SecretString::from(PASSWORD.to_owned()),
            display_name: None,
            legal_acceptance: None,
        })
    }))
    .await;
    let admitted = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    assert!(
        admitted <= 2,
        "{admitted} accounts were opened under a ceiling of two"
    );
}

#[tokio::test]
async fn an_environment_that_approves_everyone_has_no_hourly_ceiling() {
    let mut resources = context().await;
    let mut config = (*resources.common.config).clone();
    config.app_behavior.auto_approve_users = true;
    config.app_behavior.auto_approve_users_from_env = true;
    resources.common.config = Arc::new(config);
    set_policy(
        &resources,
        SignupPolicyUpdate {
            hourly_limit: Some(1),
            ..Default::default()
        },
    )
    .await;
    for n in 0..3 {
        let (status, body) = register(
            auth_routes(&resources),
            &format!("dev-{n}@example.com"),
            None,
        )
        .await;
        assert_eq!(status, 201, "sign-up {n}: {body}");
        assert_eq!(body["user_status"], "active", "{body}");
        assert!(
            body["user_id"].is_string(),
            "an active account is named: {body}"
        );
    }
}

// ---------------------------------------------------------------------------
// 9. The closed switch holds the accounts already waiting
// ---------------------------------------------------------------------------

/// Closed, confirming an address still verifies it and activates nobody a
/// rule would have let in; an admin's own allow does. Open again, the waiting
/// account activates at its next sign-in.
#[tokio::test]
async fn a_closed_switch_holds_a_waiting_account_until_it_reopens() {
    let resources = self_activating().await;
    let waiting = registered(&resources, "held-back@example.com").await;
    let allowed = registered(&resources, "allowed-in@example.com").await;
    resources
        .common
        .repos
        .pre_approved_emails
        .allow("allowed-in@example.com", None, None)
        .await
        .unwrap();
    let switch = |open| {
        set_policy(
            &resources,
            SignupPolicyUpdate {
                open: Some(open),
                ..Default::default()
            },
        )
    };
    switch(false).await;

    assert_eq!(
        follow_confirmation_link(&resources, waiting).await,
        "verified_pending",
        "the address is proven, the account stays pending"
    );
    let login_while_closed = login(&resources, "held-back@example.com").await;
    assert_eq!(login_while_closed["user_status"], "pending");
    assert_eq!(login_while_closed["email_verified"], true);
    assert_eq!(
        follow_confirmation_link(&resources, allowed).await,
        "verified",
        "an admin allowed this address, whatever the switch says"
    );

    switch(true).await;
    login(&resources, "held-back@example.com").await;
    assert_eq!(
        status_of(&resources, "held-back@example.com").await,
        UserStatus::Active,
        "open again, the next sign-in applies the rule that was waiting"
    );
}

/// A stored switch that reads as neither open nor closed activates no waiting
/// account.
#[tokio::test]
async fn a_switch_that_cannot_be_read_holds_a_waiting_account() {
    let resources = self_activating().await;
    let waiting = registered(&resources, "unread@example.com").await;
    resources
        .agent
        .database
        .set_system_setting(SETTING_SIGNUP_OPEN, "maybe")
        .await
        .unwrap();

    assert_eq!(
        follow_confirmation_link(&resources, waiting).await,
        "verified_pending"
    );
    assert_eq!(
        status_of(&resources, "unread@example.com").await,
        UserStatus::Pending
    );
}

// ---------------------------------------------------------------------------
// 10. An address that already has an account
// ---------------------------------------------------------------------------

/// The form answers an address with an account as it answers a new one, and
/// changes nothing on the account.
#[tokio::test]
async fn an_address_with_an_account_is_answered_like_a_new_one() {
    for resources in [Arc::new(context().await), self_activating().await] {
        let (first, new) = register(auth_routes(&resources), "taken@example.com", Some("ok")).await;
        let before = account_at(&resources, "taken@example.com").await;
        let started = Instant::now();
        let (second, existing) =
            register(auth_routes(&resources), "Taken@Example.com", Some("ok")).await;
        assert!(
            started.elapsed() >= Duration::from_secs(1),
            "the answer waits for the time a new account takes"
        );
        assert_eq!((first, second), (201, 201), "{existing}");
        assert_eq!(new, existing, "one answer for both");
        assert!(new.get("user_id").is_none(), "no account is named: {new}");

        settle(&resources).await;
        let after = account_at(&resources, "taken@example.com").await;
        assert_eq!(before.id, after.id);
        assert_eq!(
            before.password_hash, after.password_hash,
            "the existing password stands"
        );
        assert_eq!(
            links_minted(&resources, after.id).await,
            1,
            "a second registration mints no link for the first one's account"
        );
    }
}

/// The owner of an address is told by mail what the form does not say, once a
/// day, whether or not the account has proven its address.
#[tokio::test]
async fn the_owner_of_an_address_is_told_by_mail_once_a_day() {
    let mailbox = Mailbox::start().await;
    let mut resources = context().await;
    resources.common.email_service = Some(common::loopback_email_service(&mailbox.origin));
    registered(&resources, "waiting@example.com").await;
    registered(&resources, "owner@example.com").await;
    let owner = account_at(&resources, "owner@example.com").await;
    resources
        .common
        .repos
        .users
        .update_status(owner.id, UserStatus::Active, None)
        .await
        .unwrap();
    let notices = || {
        mailbox
            .sent()
            .iter()
            .filter(|mail| mail.html.contains("You already have an account"))
            .map(|mail| mail.to.clone())
            .collect::<Vec<_>>()
    };
    settle(&resources).await;
    assert!(notices().is_empty(), "a new account gets no such mail");

    for (host, email) in [(91, "owner@example.com"), (92, "waiting@example.com")] {
        let client = Ipv4Addr::new(203, 0, 113, host);
        for _ in 0..2 {
            let (status, body) = register(auth_routes_from(&resources, client), email, None).await;
            assert_eq!(status, 201, "{body}");
            settle(&resources).await;
        }
    }
    assert_eq!(
        notices(),
        [
            ["owner@example.com".to_owned()],
            ["waiting@example.com".to_owned()]
        ],
        "two sign-ups each, one mail to each owner"
    );
}

/// A registration that opened no account leaves its place to the next one.
#[tokio::test]
async fn a_spent_hourly_place_is_returned_when_the_address_had_an_account() {
    let resources = context().await;
    set_policy(
        &resources,
        SignupPolicyUpdate {
            hourly_limit: Some(2),
            ..Default::default()
        },
    )
    .await;
    for _ in 0..3 {
        let (status, body) = register(auth_routes(&resources), "again@example.com", None).await;
        assert_eq!(status, 201, "{body}");
    }
    let (status, body) = register(
        auth_routes_from(&resources, Ipv4Addr::new(203, 0, 113, 90)),
        "second@example.com",
        None,
    )
    .await;
    assert_eq!(status, 201, "one place is still free: {body}");
}

// ---------------------------------------------------------------------------
// 11. The address's domain
// ---------------------------------------------------------------------------

/// A lookup that finds a mail server for `reachable.org` alone.
#[derive(Debug)]
struct OneMailHost;

#[async_trait]
impl MailHostLookup for OneMailHost {
    async fn mail_host(&self, domain: &str) -> MailHost {
        match domain {
            "reachable.org" => MailHost::Found,
            "resolver-down.org" => MailHost::Unknown,
            _ => MailHost::NotFound,
        }
    }
}

#[tokio::test]
async fn a_domain_no_confirmation_can_reach_opens_no_account() {
    let mut resources = context().await;
    resources.auth.mail_domains = Some(SignupDomains::new(Arc::new(OneMailHost)));
    set_policy(
        &resources,
        SignupPolicyUpdate {
            hourly_limit: Some(0),
            ..Default::default()
        },
    )
    .await;
    for (n, (email, expected)) in [
        ("runner@example.com", 400),
        ("runner@localhost.test", 400),
        ("runner@mailinator.com", 400),
        ("runner@nowhere.org", 400),
        ("runner@reachable.org", 201),
        ("runner@resolver-down.org", 201),
    ]
    .into_iter()
    .enumerate()
    {
        let peer = Ipv4Addr::new(203, 0, 113, 100 + u8::try_from(n).unwrap());
        let (status, body) = register(auth_routes_from(&resources, peer), email, None).await;
        assert_eq!(status, expected, "{email}: {body}");
        if expected == 400 {
            assert!(
                body.to_string().contains(EMAIL_DOMAIN_REFUSED),
                "{email} is told why: {body}"
            );
        }
    }
}
