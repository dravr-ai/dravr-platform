// ABOUTME: Proving an address from another browser than the one that registered replaces the password and ends its sessions
// ABOUTME: And from the same browser changes nothing: the confirmation link, a password reset, and accounts from before the rule

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::dto::auth::{LoginRequest, RegisterRequest};
use pierre_auth::google_oidc::GOOGLE_PROVIDER;
use pierre_auth::security::cookies::{auth_cookie_name, registering_browser_cookie_name};
use pierre_core::models::{User, UserStatus, FEDERATED_ONLY_PASSWORD_HASH};
use pierre_database::backends::CreateLinkStateParams;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::auth::{AuthService, FederatedIdentity, ProviderSubject, SignupSource};
use pierre_services::link_token::generate_link_token;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{json, Value};
use tokio::time::timeout;
use uuid::Uuid;

use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::sign_up::{account_at, alter_store, settle, HIDE_SESSION_CUTOFF};
use crate::signup_guards_test::{auth_routes_from, mint_link, self_activating};

const FIRST_PASSWORD: &str = "chosenAtSignUp123";
const NEW_PASSWORD: &str = "chosenByTheOwner456";

/// `request` from a browser at `client` holding `cookie`, if any.
async fn send(
    resources: &ServerContext,
    client: u8,
    cookie: Option<&str>,
    path: &str,
    body: &Value,
) -> AxumTestResponse {
    let mut request = AxumTestRequest::post(path).json(body);
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    request
        .send(auth_routes_from(
            resources,
            Ipv4Addr::new(203, 0, 113, client),
        ))
        .await
}

/// The `name=value` the register form left in the browser.
fn kept_by_browser(response: &AxumTestResponse) -> String {
    let prefix = format!("{}=", registering_browser_cookie_name());
    let set = response
        .header_all("set-cookie")
        .into_iter()
        .find(|cookie| cookie.starts_with(&prefix))
        .expect("the register form leaves the browser a secret")
        .to_owned();
    assert!(set.contains("HttpOnly"), "no script reads it: {set}");
    set.split(';').next().unwrap().to_owned()
}

/// Register `email` in a fresh browser, returning what the browser keeps.
async fn register(resources: &ServerContext, client: u8, email: &str) -> String {
    let response = send(
        resources,
        client,
        None,
        "/api/auth/register",
        &json!({ "email": email, "password": FIRST_PASSWORD, "turnstile_token": "ok" }),
    )
    .await;
    assert_eq!(response.status(), 201, "{}", response.body_text());
    settle(resources).await;
    kept_by_browser(&response)
}

/// Press the confirmation button for a new link of `user_id`.
async fn confirm(resources: &ServerContext, cookie: Option<&str>, user_id: Uuid) -> Value {
    let token = mint_link(resources, user_id, 60).await;
    let response = send(
        resources,
        20,
        cookie,
        "/api/auth/verify-email",
        &json!({ "token": token }),
    )
    .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    response.json()
}

/// Sign in with a password, returning the session.
async fn sign_in(resources: &ServerContext, email: &str, password: &str) -> Option<String> {
    resources
        .account_service()
        .login(LoginRequest {
            email: email.to_owned(),
            password: SecretString::from(password.to_owned()),
            timezone: None,
        })
        .await
        .ok()
        .map(|login| {
            login
                .jwt_token
                .expect("a sign-in mints a session")
                .expose_secret()
                .to_owned()
        })
}

/// What restoring `session` answers.
async fn restore(resources: &ServerContext, session: &str) -> u16 {
    AxumTestRequest::get("/api/auth/session")
        .header("authorization", &format!("Bearer {session}"))
        .send(auth_routes_from(resources, Ipv4Addr::new(203, 0, 113, 21)))
        .await
        .status()
}

async fn set_new_password(resources: &ServerContext, code: &str) -> AxumTestResponse {
    let response = send(
        resources,
        20,
        None,
        "/api/auth/complete-reset",
        &json!({ "reset_token": code, "new_password": NEW_PASSWORD }),
    )
    .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    response
}

/// Store a reset code for `user_id`, returning what the email carries.
async fn mint_reset_code(resources: &ServerContext, user_id: Uuid) -> String {
    let code = generate_link_token();
    resources
        .common
        .repos
        .password_reset
        .store_token(user_id, &code.selector, &code.verifier_hash, "test")
        .await
        .unwrap();
    code.token
}

#[tokio::test]
async fn confirming_in_the_browser_that_registered_keeps_the_password_and_its_session() {
    let resources = self_activating().await;
    let email = "same-browser@example.com";
    let browser = register(&resources, 10, email).await;
    let waiting = sign_in(&resources, email, FIRST_PASSWORD).await.unwrap();

    let answer = confirm(
        &resources,
        Some(&browser),
        account_at(&resources, email).await.id,
    )
    .await;

    assert_eq!(
        answer,
        json!({ "status": "verified" }),
        "nothing more is asked"
    );
    assert_eq!(
        restore(&resources, &waiting).await,
        200,
        "the session opened while waiting goes on"
    );
    assert!(
        sign_in(&resources, email, FIRST_PASSWORD).await.is_some(),
        "the password chosen at sign-up signs in"
    );
}

#[tokio::test]
async fn confirming_in_another_browser_replaces_the_password_and_ends_its_sessions() {
    let resources = self_activating().await;
    let email = "other-browser@example.com";
    register(&resources, 10, email).await;
    let user_id = account_at(&resources, email).await.id;
    let earlier = sign_in(&resources, email, FIRST_PASSWORD).await.unwrap();
    let refresh = resources
        .account_service()
        .issue_refresh_token(
            user_id,
            None,
            "dravr-web".to_owned(),
            Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
    // A code to pair a chat with the account, minted from that session.
    let messaging = &resources.common.repos.messaging;
    let pairing = Uuid::new_v4().simple().to_string();
    messaging
        .create_link_state(&CreateLinkStateParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: resources
                .common
                .repos
                .tenants
                .list_for_user(user_id)
                .await
                .unwrap()[0]
                .id,
            user_id: Some(&user_id.to_string()),
            channel_type: "telegram",
            code: &pairing,
            method: "deep_link",
            channel_user_id: None,
            sender_name: None,
            expires_at: &(Timestamp::now() + Elapsed::minutes(10)).to_rfc3339(),
        })
        .await
        .unwrap();
    assert!(
        messaging.get_link_state(&pairing).await.unwrap().is_some(),
        "the code pairs a chat until the address is proven"
    );

    // The person at the link holds a secret of their own, as a browser that
    // once used the form does.
    let own = register(&resources, 11, "their-other-account@example.com").await;
    let answer = confirm(&resources, Some(&own), user_id).await;

    assert_eq!(answer["status"], "verified", "{answer}");
    assert_eq!(
        account_at(&resources, email).await.user_status,
        UserStatus::Active,
        "the address is proven all the same"
    );
    assert!(
        sign_in(&resources, email, FIRST_PASSWORD).await.is_none(),
        "the password chosen elsewhere no longer signs in"
    );
    assert_eq!(
        restore(&resources, &earlier).await,
        401,
        "nor does a session it opened"
    );
    assert!(
        resources
            .account_service()
            .refresh_session(&refresh)
            .await
            .is_err(),
        "nor one it would renew"
    );
    assert!(
        messaging.get_link_state(&pairing).await.unwrap().is_none(),
        "nor a chat paired with a code it minted"
    );

    set_new_password(
        &resources,
        answer["reset_token"]
            .as_str()
            .expect("a code to set a password with"),
    )
    .await;
    let session = sign_in(&resources, email, NEW_PASSWORD)
        .await
        .expect("the new password signs in");
    assert_eq!(
        restore(&resources, &session).await,
        200,
        "and its session is served"
    );
}

#[tokio::test]
async fn registering_a_taken_address_again_changes_neither_its_password_nor_its_browser() {
    let resources = self_activating().await;
    let email = "registered-twice@example.com";
    let first = register(&resources, 10, email).await;
    let before = account_at(&resources, email).await;

    let second = register(&resources, 11, email).await;
    assert_ne!(first, second, "each browser has a secret of its own");
    assert_eq!(
        account_at(&resources, email).await.password_hash,
        before.password_hash,
        "the password is still the first one"
    );

    let answer = confirm(&resources, Some(&first), before.id).await;
    assert!(
        answer.get("reset_token").is_none(),
        "the first browser is still the one that registered: {answer}"
    );
}

#[tokio::test]
async fn an_account_whose_browser_is_unknown_asks_for_a_new_password() {
    let resources = self_activating().await;
    let email = "link-page@example.com";
    resources
        .account_service()
        .self_register_on_link_page(RegisterRequest {
            email: email.to_owned(),
            password: SecretString::from(FIRST_PASSWORD),
            display_name: None,
            analytics_consent: None,
            product_updates_email: None,
            legal_acceptance: None,
        })
        .await
        .unwrap();
    let user_id = account_at(&resources, email).await.id;
    // An admin lets it in before anyone proved the address.
    resources
        .common
        .repos
        .users
        .update_status(user_id, UserStatus::Active, None)
        .await
        .unwrap();

    let answer = confirm(&resources, None, user_id).await;
    assert!(
        answer["reset_token"].is_string(),
        "being in use vouches for no one: {answer}"
    );
    assert!(
        sign_in(&resources, email, FIRST_PASSWORD).await.is_none(),
        "the unproven password is gone"
    );
}

/// An account as it was before sign-up recorded browsers.
async fn recorded_nothing(resources: &ServerContext, email: &str, status: UserStatus) -> User {
    let hash = AuthService::hash_password(SecretString::from(FIRST_PASSWORD))
        .await
        .unwrap();
    let mut user = User::new(email.to_owned(), hash, None);
    user.user_status = status;
    resources.common.repos.users.create(&user).await.unwrap();
    user
}

#[tokio::test]
async fn a_link_sent_before_browsers_were_recorded_asks_for_a_new_password() {
    let resources = self_activating().await;
    let waiting = recorded_nothing(&resources, "waiting@example.com", UserStatus::Pending).await;
    let answer = confirm(&resources, None, waiting.id).await;
    assert!(answer["reset_token"].is_string(), "{answer}");
    assert_eq!(
        account_at(&resources, &waiting.email).await.password_hash,
        FEDERATED_ONLY_PASSWORD_HASH,
        "no password opens the account until a new one is set"
    );

    let in_use = recorded_nothing(&resources, "in-use@example.com", UserStatus::Active).await;
    let answer = confirm(&resources, None, in_use.id).await;
    assert_eq!(
        answer,
        json!({ "status": "verified" }),
        "an account already in use is left as it is"
    );
    assert_eq!(
        account_at(&resources, &in_use.email).await.password_hash,
        in_use.password_hash,
        "its password included"
    );
}

#[tokio::test]
async fn a_reset_before_the_address_is_proven_ends_what_another_browser_opened() {
    let resources = self_activating().await;
    let email = "reset-first@example.com";
    register(&resources, 10, email).await;
    let user = account_at(&resources, email).await;
    let earlier = sign_in(&resources, email, FIRST_PASSWORD).await.unwrap();

    let code = mint_reset_code(&resources, user.id).await;
    set_new_password(&resources, &code).await;
    resources
        .common
        .repos
        .users
        .update_status(user.id, UserStatus::Active, None)
        .await
        .unwrap();

    assert_eq!(
        restore(&resources, &earlier).await,
        401,
        "the earlier session ended with the password it was opened by"
    );
    let session = sign_in(&resources, email, NEW_PASSWORD).await.unwrap();
    assert_eq!(
        restore(&resources, &session).await,
        200,
        "the new one is served"
    );
}

#[tokio::test]
async fn a_password_set_with_a_reset_code_is_kept_by_confirming_from_the_same_browser() {
    let resources = self_activating().await;
    let email = "reset-then-confirm@example.com";
    register(&resources, 10, email).await;
    let user_id = account_at(&resources, email).await.id;

    let code = mint_reset_code(&resources, user_id).await;
    let browser = kept_by_browser(&set_new_password(&resources, &code).await);

    let answer = confirm(&resources, Some(&browser), user_id).await;
    assert_eq!(
        answer,
        json!({ "status": "verified" }),
        "nothing more is asked"
    );
    assert!(
        sign_in(&resources, email, NEW_PASSWORD).await.is_some(),
        "the password just set signs in"
    );
}

#[tokio::test]
async fn a_confirmation_page_closed_while_waiting_still_proves_the_address() {
    let resources = self_activating().await;
    let email = "closed-page@example.com";
    register(&resources, 10, email).await;
    let user_id = account_at(&resources, email).await.id;

    let token = mint_link(&resources, user_id, 60).await;
    let body = json!({ "token": token });
    // Ending the sessions alone waits over a second.
    let answered = timeout(
        Duration::from_millis(500),
        send(&resources, 20, None, "/api/auth/verify-email", &body),
    )
    .await;
    assert!(answered.is_err(), "the page left before its answer");
    settle(&resources).await;

    assert!(
        resources
            .common
            .repos
            .email_verification
            .is_verified(user_id)
            .await
            .unwrap(),
        "the spent link proved the address"
    );
    assert!(
        sign_in(&resources, email, FIRST_PASSWORD).await.is_none(),
        "and the password chosen elsewhere is gone"
    );
}

#[tokio::test]
async fn a_google_account_that_did_not_verify_the_address_ends_with_the_proof() {
    let resources = self_activating().await;
    let email = "unverified-google@example.com";
    let identity = |subject| FederatedIdentity {
        firebase_uid: Some("firebase-uid-of-a-stranger"),
        subject: Some(ProviderSubject {
            provider: GOOGLE_PROVIDER,
            subject,
        }),
        revocable_token: None,
        email: email.to_owned(),
        email_verified: false,
        display_name: None,
        provider: GOOGLE_PROVIDER,
        signup_source: SignupSource::Firebase,
        locale: None,
    };
    // One Firebase account, its Google account swapped for another each time.
    let subjects = [
        "108000000000002224009",
        "108000000000002224010",
        "108000000000002224011",
    ];
    let accounts = resources.account_service();
    for subject in subjects {
        accounts
            .login_with_federated_identity(identity(subject))
            .await
            .expect("the stranger signs in, opening the account the first time");
    }
    let user_id = account_at(&resources, email).await.id;

    let answer = confirm(&resources, None, user_id).await;
    assert!(
        answer["reset_token"].is_string(),
        "the person at the link sets a password of their own: {answer}"
    );
    for subject in subjects {
        assert!(
            accounts
                .login_with_federated_identity(identity(subject))
                .await
                .is_err(),
            "the stranger's Google account {subject} no longer signs in"
        );
    }
}

#[tokio::test]
async fn a_google_account_that_cannot_be_marked_unproven_does_not_sign_in() {
    let resources = self_activating().await;
    let email = "unmarked-google@example.com";
    let identity = || FederatedIdentity {
        firebase_uid: Some("firebase-uid-left-unmarked"),
        subject: None,
        revocable_token: None,
        email: email.to_owned(),
        email_verified: false,
        display_name: None,
        provider: GOOGLE_PROVIDER,
        signup_source: SignupSource::Firebase,
        locale: None,
    };
    let accounts = resources.account_service();

    alter_store(
        &resources,
        "ALTER TABLE users RENAME COLUMN password_browser_hash TO password_browser_hidden",
    )
    .await;
    let refused = accounts.login_with_federated_identity(identity()).await;
    alter_store(
        &resources,
        "ALTER TABLE users RENAME COLUMN password_browser_hidden TO password_browser_hash",
    )
    .await;

    assert!(
        refused.is_err_and(|e| e.is_server_fault()),
        "the sign-in fails as the write did"
    );
    let left = account_at(&resources, email).await;
    assert_eq!(
        left.firebase_uid, None,
        "what is left carries no link that would read as proven"
    );
    assert!(
        accounts
            .login_with_federated_identity(identity())
            .await
            .is_err(),
        "nor does trying again open it"
    );
    let answer = confirm(&resources, None, left.id).await;
    assert!(
        answer["reset_token"].is_string(),
        "the person at the link sets a password of their own: {answer}"
    );
}

#[tokio::test]
async fn a_reset_on_an_account_google_proved_leaves_it_proven() {
    let resources = self_activating().await;
    let email = "proven-by-google@example.com";
    let users = &resources.common.repos.users;
    // As a Google sign-in left it before the proof was recorded on its own.
    let mut athlete = User::new(
        email.to_owned(),
        FEDERATED_ONLY_PASSWORD_HASH.to_owned(),
        None,
    );
    athlete.user_status = UserStatus::Pending;
    athlete.firebase_uid = Some("firebase-uid-of-the-athlete".to_owned());
    athlete.auth_provider = GOOGLE_PROVIDER.to_owned();
    users.create(&athlete).await.unwrap();

    let code = mint_reset_code(&resources, athlete.id).await;
    set_new_password(&resources, &code).await;

    let answer = confirm(&resources, None, athlete.id).await;
    assert_eq!(
        answer,
        json!({ "status": "verified" }),
        "confirming from another browser asks for nothing"
    );
    assert_eq!(
        account_at(&resources, email).await.firebase_uid,
        athlete.firebase_uid,
        "the athlete's Google sign-in stays"
    );
    assert!(
        sign_in(&resources, email, NEW_PASSWORD).await.is_some(),
        "and so does the password just set"
    );
}

#[tokio::test]
async fn an_ended_session_reads_as_signed_out_on_the_routes_a_waiting_account_reaches() {
    let resources = self_activating().await;
    let email = "waiting-session@example.com";
    register(&resources, 10, email).await;
    let user = account_at(&resources, email).await;
    let session = common::generate_test_token(&resources, &user).await;
    let redeem = |session: String| {
        let resources = Arc::clone(&resources);
        async move {
            AxumTestRequest::post("/api/user/signup-code/redeem")
                .header("authorization", &format!("Bearer {session}"))
                .json(&json!({ "code": "not-a-code" }))
                .send(auth_routes_from(&resources, Ipv4Addr::new(203, 0, 113, 22)))
                .await
                .status()
        }
    };
    assert_ne!(redeem(session.clone()).await, 401, "a live session is read");

    resources
        .common
        .repos
        .account_access
        .end_sessions_before(user.id, i64::MAX)
        .await
        .unwrap();
    assert_eq!(redeem(session).await, 401, "an ended one is not");
}

#[tokio::test]
async fn a_proof_cut_short_is_finished_by_the_next_one() {
    let resources = self_activating().await;
    let email = "cut-short@example.com";
    register(&resources, 10, email).await;
    let user_id = account_at(&resources, email).await.id;
    let earlier = sign_in(&resources, email, FIRST_PASSWORD).await.unwrap();
    // In use already, so only what the account recorded says whose password it is.
    resources
        .common
        .repos
        .users
        .update_status(user_id, UserStatus::Active, None)
        .await
        .unwrap();

    alter_store(
        &resources,
        "ALTER TABLE session_refresh_tokens RENAME TO session_refresh_tokens_hidden",
    )
    .await;
    let token = mint_link(&resources, user_id, 60).await;
    let failed = send(
        &resources,
        20,
        None,
        "/api/auth/verify-email",
        &json!({ "token": token }),
    )
    .await;
    assert_eq!(failed.status(), 500, "{}", failed.body_text());
    alter_store(
        &resources,
        "ALTER TABLE session_refresh_tokens_hidden RENAME TO session_refresh_tokens",
    )
    .await;

    let answer = confirm(&resources, None, user_id).await;
    assert!(
        answer["reset_token"].is_string(),
        "the next link still asks for a new password: {answer}"
    );
    assert_eq!(
        restore(&resources, &earlier).await,
        401,
        "and ends the session the first did not reach"
    );
}

#[tokio::test]
async fn a_session_whose_end_cannot_be_read_is_a_server_fault_not_a_sign_out() {
    let resources = self_activating().await;
    let user = recorded_nothing(&resources, "faulted@example.com", UserStatus::Active).await;
    let session = sign_in(&resources, &user.email, FIRST_PASSWORD)
        .await
        .unwrap();
    let by_cookie = || {
        AxumTestRequest::get("/api/auth/session")
            .header("cookie", &format!("{}={session}", auth_cookie_name()))
            .send(auth_routes_from(&resources, Ipv4Addr::new(203, 0, 113, 23)))
    };
    assert_eq!(by_cookie().await.status(), 200, "the session is served");

    alter_store(&resources, HIDE_SESSION_CUTOFF).await;
    assert_eq!(by_cookie().await.status(), 500, "on the web app's cookie");
    assert_eq!(
        restore(&resources, &session).await,
        500,
        "and on a bearer header"
    );
}
