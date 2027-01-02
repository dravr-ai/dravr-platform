// ABOUTME: The page an admin approves a CLI login on: hosted sign-in, typed code, passkey bound to that code
// ABOUTME: Drives the server's own HTTP composition; every refusal leaves the login pending and is logged under one signal
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_core::models::{Tenant, TenantId, User, UserStatus, FEDERATED_ONLY_PASSWORD_HASH};
use pierre_core::permissions::UserRole;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_test_support::account::accept_current_terms;
use pierre_test_support::log_capture;
use serde_json::{json, Value};
use tracing::Level;

use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::consent_form::hidden_field;
use crate::helpers::device_approval::{app, approve, decide, device_proof, hosted_session, review};
use crate::helpers::passkey::{enrol_passkey, enrol_passkey_held_until, passkeys_on};
use crate::helpers::sign_up::{alter_store, HIDE_SESSION_CUTOFF};

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// A server with passkeys on.
async fn server() -> Arc<ServerContext> {
    common::init_server_config();
    common::init_test_http_clients();
    common::create_test_server_resources_with_config(passkeys_on(common::test_server_config()))
        .await
        .unwrap()
}

/// An active account that signs in with Google or Apple alone: it has no
/// password, so what approves here is never one. It owns a tenant, as every
/// account that signed in once does.
async fn account(resources: &ServerContext, email: &str, role: UserRole) -> User {
    let mut user = User::new(
        email.to_owned(),
        FEDERATED_ONLY_PASSWORD_HASH.to_owned(),
        Some("Test".to_owned()),
    );
    user.user_status = UserStatus::Active;
    user.role = role;
    resources.common.repos.users.create(&user).await.unwrap();
    accept_current_terms(&resources.common.repos, user.id)
        .await
        .unwrap();
    let tenant = TenantId::generate();
    let repos = &resources.common.repos;
    repos
        .tenants
        .create(&Tenant {
            id: tenant,
            name: email.to_owned(),
            slug: format!("device-{tenant}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user.id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    repos.users.update_tenant_id(user.id, tenant).await.unwrap();
    user
}

/// Start a login as the CLI does: its device code and its user code.
async fn start_login(resources: &Arc<ServerContext>) -> (String, String) {
    let response = AxumTestRequest::post("/admin/device/authorization")
        .header("user-agent", "pierre-cli/0.3.0 (macos)")
        .send(app(resources))
        .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    let started: Value = response.json();
    assert!(
        started["verification_uri"]
            .as_str()
            .is_some_and(|uri| uri.ends_with("/admin/device")),
        "the CLI is told the page: {started}"
    );
    assert!(
        started.get("verification_uri_complete").is_none(),
        "no link carries the code: {started}"
    );
    (
        started["device_code"].as_str().unwrap().to_owned(),
        started["user_code"].as_str().unwrap().to_owned(),
    )
}

async fn open_page(
    resources: &Arc<ServerContext>,
    path: &str,
    cookie: Option<&str>,
) -> AxumTestResponse {
    let request = AxumTestRequest::get(path);
    let request = match cookie {
        Some(cookie) => request.header("cookie", cookie),
        None => request,
    };
    request.send(app(resources)).await
}

async fn status_of(resources: &ServerContext, user_code: &str) -> String {
    resources
        .common
        .repos
        .oauth2_server
        .get_device_authorization_by_user_code(user_code)
        .await
        .unwrap()
        .expect("the login is stored")
        .status
}

/// A browser with no session signs in on the hosted login page and comes
/// back to the form, whose code is the admin's to type: nothing in the URL
/// fills it, and the page holds no password field.
#[tokio::test]
async fn a_signed_out_browser_signs_in_on_the_hosted_page_and_comes_back() {
    let resources = server().await;
    let admin = account(&resources, "admin@example.com", UserRole::Admin).await;
    let (_, user_code) = start_login(&resources).await;

    let sent = open_page(
        &resources,
        &format!("/admin/device?user_code={user_code}"),
        None,
    )
    .await;
    assert_eq!(sent.status(), 303, "{}", sent.body_text());
    let sign_in = sent.header("location").unwrap().to_owned();
    assert!(
        sign_in.contains("/oauth2/authorize?") && !sign_in.contains(&user_code),
        "the hosted sign-in, without the code: {sign_in}"
    );
    let authorize = sign_in
        .strip_prefix("http://localhost:8081")
        .expect("the sign-in is on the issuer")
        .to_owned();
    let login = open_page(&resources, &authorize, None).await;
    assert!(
        login
            .header("location")
            .is_some_and(|to| to.starts_with("/oauth2/login?")),
        "with no session, the login page: {}",
        login.body_text()
    );

    // The sign-in, whichever it was, leaves the session and returns here.
    let cookie = hosted_session(&resources, &admin);
    let back = open_page(&resources, &authorize, Some(&cookie)).await;
    let back = back.header("location").unwrap().to_owned();
    let back = back
        .strip_prefix("http://localhost:8081")
        .expect("back on the issuer");
    assert!(back.starts_with("/admin/device?code="), "{back}");
    let bare = open_page(&resources, back, Some(&cookie)).await;
    assert_eq!(bare.status(), 303, "the code leaves the address bar");
    assert_eq!(bare.header("location"), Some("/admin/device"), "bare page");

    let form = open_page(
        &resources,
        &format!("/admin/device?user_code={user_code}"),
        Some(&cookie),
    )
    .await;
    assert_eq!(form.status(), 200, "{}", form.body_text());
    assert_eq!(form.header("cache-control"), Some("no-store"), "uncached");
    let page = form.text();
    assert!(
        page.contains("name=\"user_code\""),
        "a field for it: {page}"
    );
    assert!(!page.contains(&user_code), "never prefilled: {page}");
    assert!(!page.contains("password"), "no password asked: {page}");
}

/// A refused sign-in says so instead of sending the browser round again.
#[tokio::test]
async fn a_refused_sign_in_stops_on_a_page() {
    let resources = server().await;
    let page = open_page(&resources, "/admin/device?error=access_denied", None).await;
    assert_eq!(page.status(), 401, "{}", page.body_text());
    assert!(
        page.body_text().contains("/oauth2/authorize?"),
        "with the way to sign in"
    );
}

/// An admin with no password types the code, sees who started the login, and
/// approves with a passkey; the CLI's token acts as that admin.
#[tokio::test]
async fn an_admin_reviews_and_approves_with_a_passkey() {
    let resources = server().await;
    let admin = account(&resources, "admin@example.com", UserRole::Admin).await;
    let mut passkey = enrol_passkey(&resources, &admin).await;
    let (device_code, user_code) = start_login(&resources).await;
    let cookie = hosted_session(&resources, &admin);

    // Typed without its hyphen and in small letters.
    let typed = user_code.replace('-', " ").to_lowercase();
    let reviewed = review(&resources, (&cookie, &admin), &typed).await;
    assert_eq!(reviewed.status(), 200, "{}", reviewed.body_text());
    let page = reviewed.text();
    for shown in ["pierre-cli on macOS", "127.0.0.1", "Started:", &user_code] {
        assert!(page.contains(shown), "the review shows {shown}: {page}");
    }

    let proof = device_proof(&resources, (&cookie, &admin), &user_code, &mut passkey).await;
    let approved = decide(&resources, &cookie, &page, "approve", Some(&proof)).await;
    assert_eq!(approved.status(), 200, "{}", approved.body_text());
    assert!(approved.body_text().contains("Login approved"), "approved");

    let polled = AxumTestRequest::post("/admin/device/token")
        .json(&json!({ "grant_type": DEVICE_GRANT, "device_code": device_code }))
        .send(app(&resources))
        .await;
    assert_eq!(polled.status(), 200, "{}", polled.body_text());
    let token: Value = polled.json();
    assert_eq!(token["subject"], "admin@example.com", "the approver");

    let again = review(&resources, (&cookie, &admin), &user_code).await;
    assert_eq!(again.status(), 404, "a used code names no login");
}

/// A browser signed in to the web app as an athlete signs in on the page as
/// an admin: the page reads the hosted sign-in's account throughout, and the
/// admin approves.
#[tokio::test]
async fn an_admin_approves_beside_another_accounts_web_session() {
    let resources = server().await;
    let admin = account(&resources, "admin@example.com", UserRole::Admin).await;
    let athlete = account(&resources, "athlete@example.com", UserRole::User).await;
    let mut passkey = enrol_passkey(&resources, &admin).await;
    let (_, user_code) = start_login(&resources).await;
    let web = common::generate_test_token(&resources, &athlete).await;
    let cookie = format!(
        "{}={web}; {}",
        auth_cookie_name(),
        hosted_session(&resources, &admin)
    );

    let page = review(&resources, (&cookie, &admin), &user_code)
        .await
        .text();
    // The athlete's own token starts no ceremony on the admin's page.
    let athletes = resources
        .auth
        .csrf_manager
        .generate_token(athlete.id)
        .unwrap();
    let refused = AxumTestRequest::post("/admin/device/approval/options")
        .header("cookie", &cookie)
        .header("x-csrf-token", &athletes)
        .json(&json!({ "user_code": user_code }))
        .send(app(&resources))
        .await;
    assert_eq!(refused.status(), 403, "{}", refused.body_text());

    let proof = device_proof(&resources, (&cookie, &admin), &user_code, &mut passkey).await;
    let approved = decide(&resources, &cookie, &page, "approve", Some(&proof)).await;
    assert_eq!(approved.status(), 200, "{}", approved.body_text());
    assert_eq!(status_of(&resources, &user_code).await, "approved");
}

/// A session ended since it was issued approves nothing, and one the server
/// cannot check is its own fault: a 503 the alert on refusals does not count,
/// never a request to sign in again.
#[tokio::test]
async fn an_ended_session_approves_nothing_and_an_unreadable_one_is_a_fault() {
    let resources = server().await;
    let admin = account(&resources, "admin@example.com", UserRole::Admin).await;
    let mut passkey = enrol_passkey(&resources, &admin).await;
    let (_, user_code) = start_login(&resources).await;
    let cookie = hosted_session(&resources, &admin);
    let page = review(&resources, (&cookie, &admin), &user_code)
        .await
        .text();
    let proof = device_proof(&resources, (&cookie, &admin), &user_code, &mut passkey).await;

    resources
        .common
        .repos
        .account_access
        .end_sessions_before(admin.id, i64::MAX)
        .await
        .unwrap();
    let ended = decide(&resources, &cookie, &page, "approve", Some(&proof)).await;
    assert_eq!(ended.status(), 401, "{}", ended.body_text());
    assert_eq!(status_of(&resources, &user_code).await, "pending");

    alter_store(&resources, HIDE_SESSION_CUTOFF).await;
    common::init_test_logging();
    let (events, guard) = log_capture::capture_events();
    let opened = open_page(&resources, "/admin/device", Some(&cookie)).await;
    let decided = decide(&resources, &cookie, &page, "approve", Some(&proof)).await;
    drop(guard);
    for answer in [&opened, &decided] {
        assert_eq!(answer.status(), 503, "{}", answer.body_text());
    }
    assert!(
        events
            .events()
            .iter()
            .all(|event| event.field("abuse_signal").is_none()),
        "a fault is no refusal"
    );
    assert_eq!(status_of(&resources, &user_code).await, "pending");
}

/// A proof is made for one login: it approves no other, and it is spent.
#[tokio::test]
async fn a_proof_approves_only_the_login_it_was_made_for() {
    let resources = server().await;
    let admin = account(&resources, "admin@example.com", UserRole::Admin).await;
    let mut passkey = enrol_passkey(&resources, &admin).await;
    let (_, first) = start_login(&resources).await;
    let (_, second) = start_login(&resources).await;
    let cookie = hosted_session(&resources, &admin);

    let proof = device_proof(&resources, (&cookie, &admin), &first, &mut passkey).await;
    let second_page = review(&resources, (&cookie, &admin), &second).await.text();
    let refused = decide(&resources, &cookie, &second_page, "approve", Some(&proof)).await;
    assert_eq!(refused.status(), 403, "{}", refused.body_text());
    assert_eq!(status_of(&resources, &second).await, "pending");

    let first_page = review(&resources, (&cookie, &admin), &first).await.text();
    let spent = decide(&resources, &cookie, &first_page, "approve", Some(&proof)).await;
    assert_eq!(spent.status(), 403, "{}", spent.body_text());
    assert_eq!(status_of(&resources, &first).await, "pending");

    let approved = approve(&resources, &admin, &first, &mut passkey).await;
    assert_eq!(approved.status(), 200, "the control: a proof of its own");
    assert_eq!(status_of(&resources, &first).await, "approved");
    let decided = review(&resources, (&cookie, &admin), &first).await;
    assert_eq!(decided.status(), 409, "a decided login is not asked again");
}

/// An account that is no active admin, a post without the page's token, an
/// approval without a proof, a code nobody was given and an expired session
/// approve nothing, and each leaves one line under the signal the alert
/// counts, which names neither the account nor the code.
#[tokio::test]
async fn every_refusal_leaves_the_login_pending_and_one_signal() {
    let resources = server().await;
    let admin = account(&resources, "admin@example.com", UserRole::Admin).await;
    let mut passkey = enrol_passkey(&resources, &admin).await;
    let athlete = account(&resources, "athlete@example.com", UserRole::User).await;
    let (_, user_code) = start_login(&resources).await;
    let admin_cookie = hosted_session(&resources, &admin);
    let athlete_cookie = hosted_session(&resources, &athlete);
    let page = review(&resources, (&admin_cookie, &admin), &user_code)
        .await
        .text();
    let proof = device_proof(
        &resources,
        (&admin_cookie, &admin),
        &user_code,
        &mut passkey,
    )
    .await;
    let others_token = resources
        .auth
        .csrf_manager
        .generate_token(athlete.id)
        .unwrap();
    let forged_page = page.replace(&hidden_field(&page, "csrf_token").unwrap(), &others_token);

    common::init_test_logging();
    let (events, guard) = log_capture::capture_events();
    let mut answers = Vec::new();
    answers.push((
        "a user",
        403,
        review(&resources, (&athlete_cookie, &athlete), &user_code).await,
    ));
    // The token of another account's page.
    answers.push((
        "another account's token",
        403,
        review(&resources, (&admin_cookie, &athlete), &user_code).await,
    ));
    answers.push((
        "a good proof with another account's token",
        403,
        decide(
            &resources,
            &admin_cookie,
            &forged_page,
            "approve",
            Some(&proof),
        )
        .await,
    ));
    answers.push((
        "no proof",
        403,
        decide(&resources, &admin_cookie, &page, "approve", None).await,
    ));
    answers.push((
        "no such code",
        404,
        review(&resources, (&admin_cookie, &admin), "BBBB-BBBB").await,
    ));
    answers.push((
        "no session",
        401,
        review(&resources, ("theme=dark", &admin), &user_code).await,
    ));
    drop(guard);

    for (who, status, answer) in &answers {
        assert_eq!(answer.status(), *status, "{who}: {}", answer.body_text());
    }
    let signals: Vec<_> = events
        .events()
        .into_iter()
        .filter(|event| event.field("abuse_signal") == Some("admin_device_refused"))
        .collect();
    assert_eq!(signals.len(), answers.len(), "{signals:#?}");
    for signal in &signals {
        assert_eq!(signal.level, Level::WARN, "{signal:?}");
        let line = format!("{signal:?}");
        for private in [user_code.as_str(), "example.com", "127.0.0.1"] {
            assert!(!line.contains(private), "the line names {private}: {line}");
        }
    }
    assert_eq!(status_of(&resources, &user_code).await, "pending");

    let taken = decide(&resources, &admin_cookie, &page, "approve", Some(&proof)).await;
    assert_eq!(
        taken.status(),
        200,
        "the control: the same proof with the page's own token"
    );
}

/// With no passkey, and with one still on hold, the review says what to do
/// and when, and offers Deny alone; the ceremony does not start either. The
/// web app's own session is enough to deny.
#[tokio::test]
async fn without_a_usable_passkey_the_page_points_at_settings() {
    let resources = server().await;
    let admin = account(&resources, "admin@example.com", UserRole::Admin).await;
    let (_, user_code) = start_login(&resources).await;
    let web = common::generate_test_token(&resources, &admin).await;
    let cookie = format!("{}={web}", auth_cookie_name());

    let none = review(&resources, (&cookie, &admin), &user_code).await;
    assert_eq!(none.status(), 200, "{}", none.body_text());
    let none = none.text();
    assert!(
        none.contains("your account has none") && none.contains("Settings"),
        "where to add one: {none}"
    );

    let usable_from = Timestamp::now() + Elapsed::hours(24);
    enrol_passkey_held_until(&resources, &admin, usable_from).await;
    let held = review(&resources, (&cookie, &admin), &user_code)
        .await
        .text();
    assert!(
        held.contains("It can approve a login from 20") && held.contains("UTC"),
        "when it may: {held}"
    );
    for page in [&none, &held] {
        assert!(
            !page.contains("value=\"approve\"") && page.contains("value=\"deny\""),
            "Deny alone: {page}"
        );
    }

    let csrf = resources
        .auth
        .csrf_manager
        .generate_token(admin.id)
        .unwrap();
    let options = AxumTestRequest::post("/admin/device/approval/options")
        .header("cookie", &cookie)
        .header("x-csrf-token", &csrf)
        .json(&json!({ "user_code": user_code }))
        .send(app(&resources))
        .await;
    assert_eq!(options.status(), 403, "{}", options.body_text());

    let denied = decide(&resources, &cookie, &held, "deny", None).await;
    assert_eq!(denied.status(), 200, "{}", denied.body_text());
    assert_eq!(status_of(&resources, &user_code).await, "denied");
}
