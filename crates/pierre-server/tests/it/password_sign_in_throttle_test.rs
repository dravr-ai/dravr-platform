// ABOUTME: Refused passwords are counted per client address and per account named; full windows refuse before the check
// ABOUTME: Past either window the hosted form answers 429; successes never count; a known browser skips the account window
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Since carnet#787 Dravr's apps sign in on the hosted login page
//! (`POST /oauth2/login`), so that is where a password is checked and where
//! the sign-in windows of carnet#804 are read and filled. `/oauth/token` no
//! longer takes a password at all.

use crate::common;
use crate::helpers;

use std::sync::Arc;

use axum::Router;
use common::{create_test_server_resources, create_test_user_with_email};
use futures_util::future::join_all;
use helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use helpers::first_party_sign_in::{
    first_party_router, fresh_state, is_redirect, submit_login, FirstPartyClient, Pkce, SignIn,
};
use pierre_core::constants::oauth_rate_limiting::{PASSWORD_LOGIN_ACCOUNT_RPM, PASSWORD_LOGIN_RPM};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_auth::AuthRoutes;
use pierre_services::link_token::generate_link_token;
use serde_json::{json, Value};
use uuid::Uuid;

/// The fixture user's password (`create_test_user_with_email`).
const PASSWORD: &str = "password123";

struct Setup {
    resources: Arc<ServerContext>,
}

impl Setup {
    async fn new() -> Self {
        Self {
            resources: create_test_server_resources().await.unwrap(),
        }
    }

    async fn athlete(&self) -> String {
        let email = format!("athlete-{}@example.com", Uuid::new_v4());
        create_test_user_with_email(&self.resources.agent.database, &email)
            .await
            .unwrap();
        email
    }

    /// The hosted login form, as Dravr's web app posts it, from `peer`.
    async fn sign_in(&self, peer: [u8; 4], email: &str, password: &str) -> AxumTestResponse {
        self.sign_in_through(first_party_router(&self.resources, peer), email, password)
            .await
    }

    /// The hosted login form, as Dravr's web app posts it, through `router`.
    async fn sign_in_through(
        &self,
        router: Router,
        email: &str,
        password: &str,
    ) -> AxumTestResponse {
        let client = FirstPartyClient::Web;
        let pkce = Pkce::generate();
        submit_login(
            router,
            client.client_id(),
            &client.redirect_uri(&self.resources.common.config.oauth2_server),
            &pkce.challenge,
            &fresh_state(),
            email,
            password,
        )
        .await
    }

    /// The hosted login form posted by a browser holding `cookie` (a
    /// `name=value` pair), from `peer`.
    async fn sign_in_from_browser(
        &self,
        peer: [u8; 4],
        email: &str,
        password: &str,
        cookie: &str,
    ) -> AxumTestResponse {
        let client = FirstPartyClient::Web;
        let pkce = Pkce::generate();
        let state = fresh_state();
        let redirect_uri = client.redirect_uri(&self.resources.common.config.oauth2_server);
        AxumTestRequest::post("/oauth2/login")
            .header("accept-language", "en")
            .header("cookie", cookie)
            .form(&[
                ("response_type", "code"),
                ("client_id", client.client_id()),
                ("redirect_uri", redirect_uri.as_str()),
                ("code_challenge", pkce.challenge.as_str()),
                ("code_challenge_method", "S256"),
                ("state", state.as_str()),
                ("email", email),
                ("password", password),
            ])
            .send(first_party_router(&self.resources, peer))
            .await
    }

    /// Fill `email`'s account window with wrong passwords from strangers'
    /// addresses, as the remote lockout of carnet#1088 does.
    async fn fill_account_window(&self, email: &str) {
        for attempt in 0..PASSWORD_LOGIN_ACCOUNT_RPM {
            let peer = [203, 0, 113, u8::try_from(attempt).unwrap()];
            let wrong = self.sign_in(peer, email, &format!("guess-{attempt}")).await;
            assert_checked_and_refused(&wrong, attempt);
        }
    }
}

/// The known-device cookie a signed-in response set, as the `name=value`
/// pair the browser sends back.
fn known_device_cookie(response: &AxumTestResponse) -> String {
    response
        .header_all("set-cookie")
        .into_iter()
        .find(|cookie| cookie.contains("known_device="))
        .and_then(|cookie| cookie.split(';').next())
        .expect("a signed-in response sets the known-device cookie")
        .to_owned()
}

/// A password the form checked and refused: the generic page, no session.
fn assert_checked_and_refused(response: &AxumTestResponse, attempt: u32) {
    assert_eq!(
        response.status(),
        401,
        "attempt {attempt} is checked: {}",
        response.body_text()
    );
    assert!(response.header("set-cookie").is_none());
}

/// A sign-in the form admitted: the redirect back to `/oauth2/authorize`
/// with the authorization server's session.
fn assert_signed_in(response: &AxumTestResponse, attempt: u32) {
    assert!(
        is_redirect(response),
        "sign-in {attempt}: {} {}",
        response.status(),
        response.body_text()
    );
    assert!(response.header("set-cookie").is_some(), "sign-in {attempt}");
}

/// Refused unchecked: 429, a Retry-After, no session.
fn assert_throttled(response: &AxumTestResponse) {
    assert_eq!(response.status(), 429, "{}", response.body_text());
    let retry_after: u64 = response
        .header("retry-after")
        .expect("a Retry-After")
        .parse()
        .unwrap();
    assert!(retry_after >= 1);
    assert!(
        response.header("set-cookie").is_none(),
        "a refused sign-in never sets a session"
    );
}

/// Every refused password naming an account spends its window, from any
/// address: past it even the right password is refused with 429, so a
/// refusal never says whether a guess was right.
#[tokio::test]
async fn guesses_at_one_account_past_its_window_are_refused_with_429() {
    let setup = Setup::new().await;
    let email = setup.athlete().await;

    for attempt in 0..PASSWORD_LOGIN_ACCOUNT_RPM {
        // A fresh address per guess: the account's window, not the address's.
        let peer = [203, 0, 113, u8::try_from(attempt).unwrap()];
        let wrong = setup
            .sign_in(peer, &email, &format!("guess-{attempt}"))
            .await;
        assert_checked_and_refused(&wrong, attempt);
    }

    assert_throttled(&setup.sign_in([198, 51, 100, 1], &email, PASSWORD).await);
}

/// Guesses fired at once are each counted before any password is checked:
/// only the account's allowance is checked and refused with 401, and the rest
/// of the burst gets 429, rather than every guess in flight reading the same
/// pre-burst count and reaching the password check (carnet#908).
///
/// Every router is built before the burst fires, so the guesses in flight
/// share the test's one thread with nothing synchronous: an admitted guess
/// waiting on a database connection is never held past the pool's acquire
/// timeout by a later guess's setup, which would answer it 500 and leave the
/// window's allowance short of 401s (carnet#1871).
#[tokio::test]
async fn a_concurrent_burst_of_guesses_is_checked_only_as_often_as_the_window_admits() {
    let setup = Setup::new().await;
    let email = setup.athlete().await;
    let burst = PASSWORD_LOGIN_ACCOUNT_RPM * 3;

    // Each router is built in the closure, outside its guess's future:
    // `join_all` creates every future before it polls any, so the routers are
    // all built before the first guess is sent.
    let guesses = (0..burst).map(|attempt| {
        // A fresh address per guess: the account's window, not the address's.
        let peer = [203, 0, 113, u8::try_from(attempt).unwrap()];
        let router = first_party_router(&setup.resources, peer);
        let email = email.clone();
        let setup = &setup;
        async move {
            setup
                .sign_in_through(router, &email, &format!("guess-{attempt}"))
                .await
        }
    });
    let responses = join_all(guesses).await;

    let mut statuses: Vec<u16> = responses.iter().map(AxumTestResponse::status).collect();
    statuses.sort_unstable();
    let checked = responses.iter().filter(|r| r.status() == 401).count();
    let throttled: Vec<_> = responses.iter().filter(|r| r.status() == 429).collect();
    assert_eq!(
        checked,
        usize::try_from(PASSWORD_LOGIN_ACCOUNT_RPM).unwrap(),
        "only the window's allowance is checked; the burst answered {statuses:?}"
    );
    assert_eq!(
        checked + throttled.len(),
        responses.len(),
        "every guess is checked or throttled; the burst answered {statuses:?}"
    );
    for response in throttled {
        assert_throttled(response);
    }
}

/// The account window is keyed by the email named, not by an account found:
/// an address nobody signed up with is metered exactly like one in use, so
/// the 429 cannot be used to tell them apart.
#[tokio::test]
async fn an_unknown_email_is_metered_like_a_known_one() {
    let setup = Setup::new().await;
    let unknown = format!("nobody-{}@example.com", Uuid::new_v4());

    for attempt in 0..PASSWORD_LOGIN_ACCOUNT_RPM {
        let peer = [203, 0, 113, u8::try_from(attempt).unwrap()];
        let refused = setup.sign_in(peer, &unknown, "guess").await;
        assert_checked_and_refused(&refused, attempt);
    }
    // A spelling variant of the same address shares the window.
    let variant = format!("  {}  ", unknown.to_uppercase());
    assert_throttled(&setup.sign_in([198, 51, 100, 2], &variant, "guess").await);
}

/// One address trying many accounts (credential stuffing) is refused past
/// the address's window, though no single account reached its own.
#[tokio::test]
async fn one_address_trying_many_accounts_is_refused_with_429() {
    let setup = Setup::new().await;
    let peer = [192, 0, 2, 7];

    for attempt in 0..PASSWORD_LOGIN_RPM {
        let email = format!("stuffed-{attempt}-{}@example.com", Uuid::new_v4());
        let refused = setup.sign_in(peer, &email, "leaked").await;
        assert_checked_and_refused(&refused, attempt);
    }

    let email = setup.athlete().await;
    assert_throttled(&setup.sign_in(peer, &email, PASSWORD).await);

    // Another address is untouched by that window.
    let elsewhere = setup.sign_in([192, 0, 2, 8], &email, PASSWORD).await;
    assert_signed_in(&elsewhere, 0);
}

/// The windows guard the whole sign-in, not just the form: an athlete whose
/// account window is full cannot finish the apps' flow either, and no code
/// reaches the app.
#[tokio::test]
async fn a_full_window_stops_the_apps_sign_in_before_a_code_is_issued() {
    let setup = Setup::new().await;
    let email = setup.athlete().await;

    for attempt in 0..PASSWORD_LOGIN_ACCOUNT_RPM {
        let peer = [203, 0, 113, u8::try_from(attempt).unwrap()];
        let wrong = setup
            .sign_in(peer, &email, &format!("guess-{attempt}"))
            .await;
        assert_checked_and_refused(&wrong, attempt);
    }

    let refused = SignIn::new(&email, PASSWORD)
        .client(FirstPartyClient::Mobile)
        .arriving_from([198, 51, 100, 3])
        .run(&setup.resources)
        .await
        .login_refused();
    assert_throttled(&refused);
}

/// A sign-in whose password is right never spends a window: athletes behind
/// one shared address (a gym, a household) sign in as often as they need.
#[tokio::test]
async fn successful_sign_ins_never_fill_a_window() {
    let setup = Setup::new().await;
    let email = setup.athlete().await;
    let peer = [192, 0, 2, 9];

    for attempt in 0..=PASSWORD_LOGIN_RPM.max(PASSWORD_LOGIN_ACCOUNT_RPM) {
        assert_signed_in(&setup.sign_in(peer, &email, PASSWORD).await, attempt);
    }
}

/// `/oauth/token` no longer checks a password, so it has nothing to meter:
/// the password grant is refused as unsupported, never with a 429, and
/// never fills a window the hosted form reads.
#[tokio::test]
async fn the_password_grant_is_gone_and_spends_no_window() {
    let setup = Setup::new().await;
    let email = setup.athlete().await;
    let peer = [192, 0, 2, 10];

    for _ in 0..=PASSWORD_LOGIN_RPM.max(PASSWORD_LOGIN_ACCOUNT_RPM) {
        let response = AxumTestRequest::post("/oauth/token")
            .form(&[
                ("grant_type", "password"),
                ("client_id", "dravr-web"),
                ("username", email.as_str()),
                ("password", "a-wrong-guess"),
            ])
            .send(first_party_router(&setup.resources, peer))
            .await;
        assert_eq!(response.status(), 400, "{}", response.body_text());
        assert_eq!(response.json::<Value>()["error"], "unsupported_grant_type");
    }

    assert_signed_in(&setup.sign_in(peer, &email, PASSWORD).await, 0);
}

/// A stranger who knows an athlete's email fills the account window, which
/// refuses every new browser; the browser the athlete signed in from before
/// still signs in, and its wrong passwords are still checked (carnet#1088).
#[tokio::test]
async fn a_browser_that_signed_in_before_is_not_locked_out_by_strangers() {
    let setup = Setup::new().await;
    let email = setup.athlete().await;
    let home = [192, 0, 2, 20];

    let first = setup.sign_in(home, &email, PASSWORD).await;
    assert_signed_in(&first, 0);
    let cookie = known_device_cookie(&first);

    setup.fill_account_window(&email).await;
    assert_throttled(&setup.sign_in([198, 51, 100, 4], &email, PASSWORD).await);

    let typo = setup
        .sign_in_from_browser(home, &email, "a-typo", &cookie)
        .await;
    assert_checked_and_refused(&typo, 0);
    let back = setup
        .sign_in_from_browser(home, &email, PASSWORD, &cookie)
        .await;
    assert_signed_in(&back, 1);
    assert_ne!(known_device_cookie(&back), cookie, "each sign-in renews it");
}

/// The cookie is bound to the account it was earned on: an attacker who
/// signs in to their own account cannot use it to reach another's.
#[tokio::test]
async fn a_cookie_earned_on_another_account_does_not_skip_the_window() {
    let setup = Setup::new().await;
    let victim = setup.athlete().await;
    let attacker = setup.athlete().await;
    let peer = [192, 0, 2, 21];

    let own = setup.sign_in(peer, &attacker, PASSWORD).await;
    assert_signed_in(&own, 0);
    let cookie = known_device_cookie(&own);

    setup.fill_account_window(&victim).await;
    assert_throttled(
        &setup
            .sign_in_from_browser(peer, &victim, "guess", &cookie)
            .await,
    );
}

/// An athlete a stranger keeps out resets the password and signs in at once
/// from a browser never seen before.
#[tokio::test]
async fn a_completed_password_reset_opens_the_account_again() {
    let setup = Setup::new().await;
    let email = setup.athlete().await;
    setup.fill_account_window(&email).await;
    let new_browser = [198, 51, 100, 5];
    assert_throttled(&setup.sign_in(new_browser, &email, PASSWORD).await);

    let repos = &setup.resources.common.repos;
    let user = repos.users.get_by_email(&email).await.unwrap().unwrap();
    let token = generate_link_token();
    repos
        .password_reset
        .store_token_with_ttl(
            user.id,
            &token.selector,
            &token.verifier_hash,
            "self_service",
            15,
        )
        .await
        .unwrap();
    let chosen = "Chosen-after-the-reset-27";
    let reset = AxumTestRequest::post("/api/auth/complete-reset")
        .json(&json!({ "reset_token": token.token, "new_password": chosen }))
        .send(AuthRoutes::routes(setup.resources.auth_routes_context()))
        .await;
    assert_eq!(reset.status(), 200, "{}", reset.body_text());

    assert_signed_in(&setup.sign_in(new_browser, &email, chosen).await, 0);
}
