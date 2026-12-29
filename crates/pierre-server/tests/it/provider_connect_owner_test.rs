// ABOUTME: A provider callback stores its grant only in a browser whose holder signed in to the account that started the connect
// ABOUTME: Red if one landing elsewhere exchanges its code, spends its state or stores a token before that (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "provider-intervals-icu")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_core::models::{OAuthClientState, TenantId, FEDERATED_ONLY_PASSWORD_HASH};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::calendar_sources::CalendarSourceRoutes;
use pierre_routes_auth::AuthRoutes;
use pierre_services::admin_ops::{
    clear_user_rate_limit_override, issue_password_reset_token, AccountCaller,
};
use pierre_services::oauth_flow::{AuthUrlOptions, OAuthService};
use serde_json::json;
use tokio::time::sleep;
use uuid::Uuid;

use crate::common::acting_on;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::first_party_sign_in::SignIn;
use crate::helpers::impersonation::impersonation_of;
use crate::helpers::starter_browser::{
    session_cookie, sign_in_from, sign_in_on_login_page, spend_request_budget, word_the_sign_in,
    Browser, LAPSED_TITLE, OTHER_ACCOUNT, PASSWORD, SIGN_IN_TITLE,
};
use crate::intervals_icu_oauth_test::{
    config_pointed_at, context_over, linked_user, mock_intervals, stored_token, MockIntervals,
    PROVIDER,
};

/// Where the iPhone app asks a connect to return.
const APP_RETURN: &str = "dravr://oauth-callback";

/// The code the provider sends back.
const CODE: &str = "icu-code-1";

/// Where a held callback goes on, or is given up.
const RESUME: &str = "/api/oauth/connect/resume";

/// The account that starts the connect.
const STARTER: &str = "starter@example.com";

/// Another account, signed in to by whoever the connect's link reached.
const SOMEONE_ELSE: &str = "someone-else@example.com";

/// One athlete's connect, started from the iPhone app and approved at the
/// provider, about to land on the callback.
struct Started {
    resources: Arc<ServerContext>,
    provider: Arc<MockIntervals>,
    user_id: Uuid,
    tenant: TenantId,
    state: String,
}

async fn started() -> Started {
    let (base, provider) = mock_intervals().await;
    let mut config = config_pointed_at(&base);
    // Where the sign-in returns: an origin the web app signs in on.
    config
        .base_url
        .clone_from(&config.oauth2_server.first_party_redirects.web_origins[0]);
    let resources = context_over(config).await;
    word_the_sign_in(&resources);
    let (user_id, tenant) = linked_user(&resources, STARTER).await;
    let state = OAuthService::new(resources.data(), resources.common.config.clone())
        .get_auth_url(
            user_id,
            tenant,
            PROVIDER,
            AuthUrlOptions {
                return_redirect: Some(APP_RETURN),
            },
        )
        .await
        .expect("the connect starts")
        .state;
    Started {
        resources,
        provider,
        user_id,
        tenant,
        state,
    }
}

impl Started {
    /// Send `request` from `browser`.
    async fn send(&self, browser: &mut Browser, request: AxumTestRequest) -> AxumTestResponse {
        browser
            .send(
                AuthRoutes::routes(self.resources.auth_routes_context()),
                request,
            )
            .await
    }

    /// Store a state of `user_id`'s, live for `lives_secs`, as the one the
    /// provider sends back.
    async fn wait_on(&mut self, state: &str, user_id: Option<Uuid>, lives_secs: i64) {
        state.clone_into(&mut self.state);
        let now = Timestamp::now();
        let stored = OAuthClientState {
            state: state.to_owned(),
            provider: PROVIDER.to_owned(),
            user_id,
            tenant_id: Some(self.tenant.to_string()),
            redirect_uri: "http://localhost:8081/api/oauth/callback/intervals_icu".to_owned(),
            scope: None,
            pkce_code_verifier: None,
            oauth_app_client_id: None,
            return_redirect: None,
            created_at: now,
            expires_at: now + Elapsed::seconds(lives_secs),
            used: false,
        };
        self.resources
            .common
            .repos
            .oauth_client_state
            .store_oauth_client_state(&stored)
            .await
            .unwrap();
    }

    /// A browser that was asked to sign in, and did as the starter.
    async fn proven_browser(&self) -> Browser {
        let mut browser = Browser::default();
        let page = self.land(&mut browser).await.text();
        assert_sent_on(&sign_in_from(&self.resources, &mut browser, &page, STARTER).await);
        browser
    }

    /// `browser`, whose holder signed in before the password changed, is asked
    /// again, and goes on once they sign in with the password now set.
    async fn assert_asked_again(&self, browser: &mut Browser, how: &str) {
        let asked = self.land(browser).await.text();
        assert!(
            asked.contains(SIGN_IN_TITLE),
            "bug: a sign-in made before the password was {how} still proves the account: {asked}"
        );
        self.assert_nothing_stored(&format!("on a sign-in made before the password was {how}"))
            .await;
    }

    /// The provider sends `browser` back.
    async fn land(&self, browser: &mut Browser) -> AxumTestResponse {
        self.land_with(browser, CODE).await
    }

    /// The provider sends `browser` back with `code`.
    async fn land_with(&self, browser: &mut Browser, code: &str) -> AxumTestResponse {
        let uri = format!(
            "/api/oauth/callback/{PROVIDER}?code={code}&state={}",
            self.state
        );
        self.send(browser, AxumTestRequest::get(&uri)).await
    }

    /// `browser` goes on where its sign-in sent it.
    async fn resume(&self, browser: &mut Browser) -> AxumTestResponse {
        self.send(browser, AxumTestRequest::get(RESUME)).await
    }

    /// A browser signed in to the web app as another account.
    async fn other_browser(&self) -> Browser {
        let (other, _) = linked_user(&self.resources, SOMEONE_ELSE).await;
        Browser::holding(&session_cookie(&self.resources, other).await)
    }

    async fn assert_nothing_stored(&self, when: &str) {
        assert!(
            stored_token(&self.resources, self.user_id, self.tenant)
                .await
                .is_none(),
            "bug: a grant is stored {when}"
        );
        assert!(
            self.provider.exchanges.lock().unwrap().is_empty(),
            "bug: the code is exchanged {when}"
        );
    }

    async fn assert_connected(&self, how: &str) {
        assert!(
            stored_token(&self.resources, self.user_id, self.tenant)
                .await
                .is_some(),
            "bug: no connection is stored {how}"
        );
        assert_eq!(
            self.provider.exchanges.lock().unwrap().len(),
            1,
            "bug: the code was not exchanged exactly once {how}"
        );
    }

    async fn state_is_live(&self) -> bool {
        self.resources
            .common
            .repos
            .oauth_client_state
            .find_live_oauth_client_state(&self.state, PROVIDER, Timestamp::now())
            .await
            .unwrap()
            .is_some()
    }

    /// The browser went back to the app with `outcome`.
    fn assert_returned(response: &AxumTestResponse, outcome: &str) {
        assert_eq!(
            response.status_code(),
            StatusCode::FOUND,
            "bug: the browser is not sent back to the app"
        );
        let location = response.header("location").expect("a redirect");
        assert!(
            location.starts_with(APP_RETURN) && location.contains(outcome),
            "bug: the app is not told {outcome}: {location}"
        );
    }
}

/// The sign-in's return sent the browser on to the held callback.
fn assert_sent_on(response: &AxumTestResponse) {
    assert_eq!(
        (response.status_code(), response.header("location")),
        (StatusCode::SEE_OTHER, Some(RESUME)),
        "bug: a sign-in to the connect's account does not go on"
    );
}

#[tokio::test]
async fn the_starters_own_browser_completes_without_being_asked() {
    let s = started().await;
    let mut own = Browser::holding(&session_cookie(&s.resources, s.user_id).await);

    let response = s.land(&mut own).await;

    Started::assert_returned(&response, "success=true");
    s.assert_connected("from the starter's own browser").await;
}

#[tokio::test]
async fn a_browser_with_no_session_finishes_once_it_signs_in_as_the_starter() {
    let s = started().await;
    let mut browser = Browser::default();

    let page = s.land(&mut browser).await;
    assert_eq!(
        page.status_code(),
        StatusCode::OK,
        "bug: a browser with no session is not shown the page"
    );
    assert_eq!(
        page.header("cache-control"),
        Some("no-store"),
        "bug: the sign-in page may be cached"
    );
    let body = page.text();
    assert!(body.contains(SIGN_IN_TITLE), "{body}");
    assert!(
        body.contains("s***@example.com") && !body.contains(STARTER),
        "bug: the page does not name the starter by a masked address: {body}"
    );
    assert!(
        !body.contains(CODE) && !body.contains(&s.state),
        "bug: the page shows the held callback: {body}"
    );
    s.assert_nothing_stored("before the browser signs in").await;
    assert!(
        s.state_is_live().await,
        "bug: asking spends the state the connect needs"
    );

    let signed_in = sign_in_from(&s.resources, &mut browser, &body, STARTER).await;
    assert_sent_on(&signed_in);
    Started::assert_returned(&s.resume(&mut browser).await, "success=true");
    s.assert_connected("after signing in").await;

    // Finished once: the browser holds nothing to finish again.
    let again = s.resume(&mut browser).await.text();
    assert!(again.contains(LAPSED_TITLE), "{again}");
}

/// A provider may name what the athlete granted on the callback alone. It is
/// stored with the grant, across a sign-in too, and the token answer's own word
/// goes first.
#[tokio::test]
async fn the_permissions_named_on_the_callback_are_stored_with_the_grant() {
    const GRANTED: &str = "read,activity:read";
    for token_answer_names_them in [false, true] {
        let s = started().await;
        s.provider
            .names_no_scope
            .store(!token_answer_names_them, Ordering::Relaxed);
        let mut browser = Browser::default();
        let landing = format!(
            "/api/oauth/callback/{PROVIDER}?code={CODE}&state={}&scope={GRANTED}",
            s.state
        );
        let page = s
            .send(&mut browser, AxumTestRequest::get(&landing))
            .await
            .text();
        assert_sent_on(&sign_in_from(&s.resources, &mut browser, &page, STARTER).await);
        s.resume(&mut browser).await;

        let stored = stored_token(&s.resources, s.user_id, s.tenant)
            .await
            .expect("the connect is stored after the sign-in")
            .scope;
        if token_answer_names_them {
            assert!(
                stored.as_deref().is_some_and(|scope| scope != GRANTED),
                "bug: the callback's scope replaces the token answer's: {stored:?}"
            );
        } else {
            assert_eq!(
                stored.as_deref(),
                Some(GRANTED),
                "bug: what the athlete granted is not recorded"
            );
        }
    }
}

/// The proof outlives the sign-in it was made for, so a connect started again
/// from the same browser is not asked twice.
#[tokio::test]
async fn a_browser_that_signed_in_finishes_the_next_callback_at_once() {
    let s = started().await;
    let mut browser = Browser::default();
    let page = s.land(&mut browser).await.text();
    sign_in_from(&s.resources, &mut browser, &page, STARTER).await;

    let landed = s.land(&mut browser).await;

    Started::assert_returned(&landed, "success=true");
    s.assert_connected("in a browser that signed in").await;
}

#[tokio::test]
async fn a_password_reset_ends_the_proof() {
    let s = started().await;
    let mut browser = s.proven_browser().await;

    let repos = &s.resources.common.repos;
    let host = AccountCaller::host_cli(None);
    let token = issue_password_reset_token(repos, &acting_on(repos, &host, s.user_id).await)
        .await
        .unwrap();
    let reset = AxumTestRequest::post("/api/auth/complete-reset")
        .json(&json!({ "reset_token": token, "new_password": "AnotherPass456" }));
    let reset = s.send(&mut Browser::default(), reset).await;
    assert_eq!(reset.status(), 200, "{}", reset.body_text());

    s.assert_asked_again(&mut browser, "reset").await;
}

#[tokio::test]
async fn a_password_change_ends_the_proof() {
    let s = started().await;
    let mut browser = s.proven_browser().await;

    let session = session_cookie(&s.resources, s.user_id).await;
    let bearer = session.replacen(&format!("{}=", auth_cookie_name()), "Bearer ", 1);
    let change = AxumTestRequest::put("/api/user/change-password")
        .header("authorization", &bearer)
        .json(&json!({ "current_password": PASSWORD, "new_password": "AnotherPass456" }));
    let change = s.send(&mut Browser::default(), change).await;
    assert_eq!(change.status(), 200, "{}", change.body_text());

    s.assert_asked_again(&mut browser, "changed").await;
}

/// The sign-in may take longer than the connect it was asked for lives.
#[tokio::test]
async fn a_connect_that_lapsed_during_the_sign_in_says_to_start_again() {
    let mut s = started().await;
    s.wait_on("lapses-soon", Some(s.user_id), 3).await;
    let mut browser = s.proven_browser().await;
    while s.state_is_live().await {
        sleep(Duration::from_millis(100)).await;
    }

    let lapsed = s.resume(&mut browser).await;

    assert_eq!(
        lapsed.status_code(),
        StatusCode::BAD_REQUEST,
        "bug: a lapsed connect is redeemed: {:?}",
        lapsed.header("location")
    );
    assert!(
        lapsed.body_text().contains(LAPSED_TITLE),
        "bug: the reader is not told to start again: {}",
        lapsed.body_text()
    );
    s.assert_nothing_stored("for a connect that lapsed").await;
    assert!(
        !browser.cookie_names().contains(&"dravr_owner_signin"),
        "bug: the browser still holds the lapsed callback: {:?}",
        browser.cookie_names()
    );
}

/// A session that could not be checked is no answer to whose it is.
#[tokio::test]
async fn a_session_over_its_budget_is_not_read_as_nobody_signed_in() {
    let s = started().await;
    let mut own = Browser::holding(&session_cookie(&s.resources, s.user_id).await);
    spend_request_budget(&s.resources, s.user_id).await;

    let refused = s.land(&mut own).await;

    assert!(
        !refused.body_text().contains(SIGN_IN_TITLE),
        "bug: the starter's own browser is asked to sign in again"
    );
    s.assert_nothing_stored("for a session over its budget")
        .await;
    assert!(s.state_is_live().await, "bug: a refusal spends the state");

    clear_user_rate_limit_override(&s.resources.common.repos, s.user_id)
        .await
        .unwrap();
    s.land(&mut own).await;
    s.assert_connected("once the budget allows it").await;
}

/// The page that holds a callback passes the proxy in front of this server,
/// whose buffer for a whole response header is 4096 bytes. A code too long
/// for it is refused here, where the reader is sent back with an answer.
#[tokio::test]
async fn a_held_callback_never_outgrows_the_proxys_header_buffer() {
    /// What the held callback's cookie line may take of the 4096 bytes.
    const COOKIE_LINE: usize = 3300;
    let s = started().await;
    let mut held_lengths = Vec::new();
    for length in [100, 1000, 1500, 2000, 2400] {
        let mut browser = Browser::default();
        let answer = s.land_with(&mut browser, &"c".repeat(length)).await;
        let sent: usize = answer
            .header_all("set-cookie")
            .iter()
            .map(|cookie| "set-cookie: ".len() + cookie.len())
            .sum();
        assert!(
            sent <= COOKIE_LINE,
            "bug: a {length}-character code sets {sent} bytes of cookies"
        );
        if answer.body_text().contains(SIGN_IN_TITLE) {
            held_lengths.push(length);
        }
    }
    assert_eq!(
        held_lengths,
        [100, 1000, 1500],
        "a code far longer than any provider's is held, and one past the buffer is not"
    );
    s.assert_nothing_stored("for a browser that did not sign in")
        .await;
}

/// An account made in a chat, or by Google or Apple, has no password anyone
/// knows. The page's link leads to where one is set, and the connect finishes.
#[tokio::test]
async fn an_account_with_no_password_finishes_after_setting_one() {
    let s = started().await;
    let repos = &s.resources.common.repos;
    repos
        .users
        .update_password(s.user_id, FEDERATED_ONLY_PASSWORD_HASH)
        .await
        .unwrap();
    let mut browser = Browser::default();
    let page = s.land(&mut browser).await.text();
    assert!(
        page.contains("/forgot-password\""),
        "bug: the page leads nobody to a password: {page}"
    );

    let host = AccountCaller::host_cli(None);
    let token = issue_password_reset_token(repos, &acting_on(repos, &host, s.user_id).await)
        .await
        .unwrap();
    let reset = AxumTestRequest::post("/api/auth/complete-reset")
        .json(&json!({ "reset_token": token, "new_password": PASSWORD }));
    let reset = s.send(&mut browser, reset).await;
    assert_eq!(reset.status(), 200, "{}", reset.body_text());

    let signed_in = sign_in_from(&s.resources, &mut browser, &page, STARTER).await;
    assert_sent_on(&signed_in);
    Started::assert_returned(&s.resume(&mut browser).await, "success=true");
    s.assert_connected("after setting a password").await;
}

#[tokio::test]
async fn a_declined_connect_stores_nothing_and_ends() {
    let s = started().await;
    let mut browser = Browser::default();
    s.land(&mut browser).await;

    let response = s.send(&mut browser, AxumTestRequest::post(RESUME)).await;

    Started::assert_returned(&response, "success=false");
    s.assert_nothing_stored("after the reader cancels").await;
    assert!(!s.state_is_live().await, "bug: a cancelled state is live");
}

#[tokio::test]
async fn a_browser_that_signs_in_to_another_account_is_refused_and_spends_nothing() {
    let s = started().await;
    linked_user(&s.resources, SOMEONE_ELSE).await;
    let mut browser = Browser::default();
    let page = s.land(&mut browser).await.text();

    let refused = sign_in_from(&s.resources, &mut browser, &page, SOMEONE_ELSE).await;
    assert_eq!(
        refused.status_code(),
        StatusCode::FORBIDDEN,
        "bug: a sign-in to another account goes on"
    );
    assert!(
        refused.body_text().contains(OTHER_ACCOUNT),
        "{}",
        refused.body_text()
    );
    let held = s.resume(&mut browser).await;
    assert_eq!(
        held.status_code(),
        StatusCode::OK,
        "bug: the callback is not held after another account's sign-in"
    );
    s.assert_nothing_stored("after another account signs in")
        .await;
    assert!(s.state_is_live().await, "bug: a refusal spends the state");

    // The reader's own second account still can.
    let signed_in = sign_in_from(&s.resources, &mut browser, &held.text(), STARTER).await;
    assert_sent_on(&signed_in);
    Started::assert_returned(&s.resume(&mut browser).await, "success=true");
}

#[tokio::test]
async fn a_browser_signed_in_to_the_web_app_as_another_account_is_refused() {
    let s = started().await;
    let mut other = s.other_browser().await;

    let refused = s.land(&mut other).await;

    assert_eq!(
        refused.status_code(),
        StatusCode::FORBIDDEN,
        "bug: another account's browser is not refused"
    );
    assert!(
        refused.body_text().contains(OTHER_ACCOUNT),
        "{}",
        refused.body_text()
    );
    s.resume(&mut other).await;
    s.assert_nothing_stored("in another account's browser")
        .await;
    assert!(s.state_is_live().await, "bug: a refusal spends the state");
}

/// A sign-in is finished only by the browser that began it, whoever it signs
/// in as.
#[tokio::test]
async fn a_sign_in_begun_in_another_browser_proves_nothing() {
    let s = started().await;
    let mut beginner = Browser::default();
    let page = s.land(&mut beginner).await.text();
    let mut reader = Browser::default();
    s.land(&mut reader).await;

    let back = sign_in_on_login_page(&s.resources, &page, STARTER, None).await;
    let answer = s.send(&mut reader, AxumTestRequest::get(&back)).await;

    assert_eq!(
        answer.status_code(),
        StatusCode::BAD_REQUEST,
        "bug: a sign-in begun elsewhere is taken as this browser's"
    );
    s.resume(&mut reader).await;
    s.assert_nothing_stored("on a sign-in begun in another browser")
        .await;
}

/// The login page asks again whatever session the browser holds on it, so
/// one the browser came with never answers for its holder.
#[tokio::test]
async fn a_session_already_on_the_login_page_does_not_answer_for_the_reader() {
    let s = started().await;
    let mut browser = Browser::default();
    let page = s.land(&mut browser).await.text();
    let token = session_cookie(&s.resources, s.user_id).await;
    let (_, token) = token.split_once('=').unwrap();

    // Panics unless the button leads to the login form.
    let session = format!("pierre_session={token}; __Host-pierre_session={token}");
    sign_in_on_login_page(&s.resources, &page, STARTER, Some(&session)).await;

    s.resume(&mut browser).await;
    s.assert_nothing_stored("on a session the browser came with")
        .await;
}

#[tokio::test]
async fn a_browser_holding_no_callback_has_nothing_to_resume() {
    let s = started().await;
    let mut browser = Browser::default();

    for request in [AxumTestRequest::get(RESUME), AxumTestRequest::post(RESUME)] {
        let answer = s.send(&mut browser, request).await;
        assert_eq!(
            answer.status_code(),
            StatusCode::BAD_REQUEST,
            "bug: a browser holding nothing resumes something"
        );
    }
    assert!(
        s.state_is_live().await,
        "bug: a browser holding nothing ends another's connect"
    );
}

/// Two connects may be under way in one browser: a page left open for one
/// answers for that one alone.
#[tokio::test]
async fn giving_up_a_connect_the_browser_no_longer_holds_leaves_the_one_it_does() {
    let s = started().await;
    let mut browser = s.proven_browser().await;

    let calendar = browser
        .send(
            CalendarSourceRoutes::routes(Arc::clone(&s.resources)),
            AxumTestRequest::post("/api/calendar-sources/connect/resume"),
        )
        .await;
    assert_eq!(
        calendar.status_code(),
        StatusCode::BAD_REQUEST,
        "bug: a calendar connect the browser does not hold is given up"
    );

    Started::assert_returned(&s.resume(&mut browser).await, "success=true");
    s.assert_connected("after another connect's page was answered")
        .await;
}

#[tokio::test]
async fn signing_out_forgets_the_proof() {
    let s = started().await;
    let mut browser = Browser::default();
    let page = s.land(&mut browser).await.text();
    sign_in_from(&s.resources, &mut browser, &page, STARTER).await;
    assert!(
        browser.cookie_names().contains(&"dravr_owner"),
        "the browser holds the proof: {:?}",
        browser.cookie_names()
    );

    s.send(&mut browser, AxumTestRequest::post("/api/auth/logout"))
        .await;

    assert!(
        !browser.cookie_names().contains(&"dravr_owner"),
        "bug: a browser signed out of Dravr still proves the account"
    );
    s.land(&mut browser).await;
    s.assert_nothing_stored("after signing out").await;
}

#[tokio::test]
async fn a_support_session_on_the_starter_completes_nothing() {
    let s = started().await;
    let own = session_cookie(&s.resources, s.user_id).await;
    let bearer = own.replacen(&format!("{}=", auth_cookie_name()), "Bearer ", 1);
    let support = impersonation_of(&s.resources, &bearer).await.replacen(
        "Bearer ",
        &format!("{}=", auth_cookie_name()),
        1,
    );
    let mut browser = Browser::holding(&support);

    s.land(&mut browser).await;
    s.resume(&mut browser).await;

    s.assert_nothing_stored("under a support session").await;
}

/// A state row that names no account has nobody to ask, so its code is never
/// exchanged.
#[tokio::test]
async fn a_state_that_names_no_account_stores_nothing() {
    let mut s = started().await;
    s.wait_on("names-nobody", None, 600).await;

    let mut browser = Browser::default();
    s.land(&mut browser).await;
    s.resume(&mut browser).await;

    s.assert_nothing_stored("for a state that names no account")
        .await;
}

/// The web app's token endpoint opens a session, so a page elsewhere must not
/// be able to open one in the reader's browser.
#[tokio::test]
async fn a_token_request_from_another_sites_page_opens_no_session() {
    let s = started().await;
    let issued = SignIn::new(STARTER, PASSWORD)
        .issue_code(&s.resources)
        .await;
    let token_request = || {
        AxumTestRequest::post("/oauth/token").form(&[
            ("grant_type", "authorization_code"),
            ("client_id", issued.client_id),
            ("code", issued.code.as_str()),
            ("redirect_uri", issued.redirect_uri.as_str()),
            ("code_verifier", issued.verifier.as_str()),
        ])
    };
    let request = |origin: &str| {
        token_request()
            .header("sec-fetch-site", "cross-site")
            .header("origin", origin)
    };

    let mut browser = Browser::default();
    let refused = s
        .send(&mut browser, request("https://elsewhere.example"))
        .await;
    assert_eq!(refused.status(), 400, "{}", refused.body_text());
    assert!(
        browser.cookie_names().is_empty(),
        "bug: another site's page signed the browser in: {:?}",
        browser.cookie_names()
    );

    // A browser that does not say which site a page is on still names it.
    for origin in ["https://elsewhere.example", "null"] {
        let unnamed = token_request().header("origin", origin);
        let refused = s.send(&mut browser, unnamed).await;
        assert_eq!(refused.status(), 400, "{origin}: {}", refused.body_text());
        assert!(
            browser.cookie_names().is_empty(),
            "bug: a page at {origin} signed the browser in: {:?}",
            browser.cookie_names()
        );
    }

    // The web app on its own origin still signs in with the code, unspent.
    let web_app = s
        .resources
        .common
        .config
        .oauth2_server
        .first_party_redirects
        .web_origins[0]
        .clone();
    let signed_in = s.send(&mut browser, request(&web_app)).await;
    assert_eq!(signed_in.status(), 200, "{}", signed_in.body_text());
}

/// The web app in a browser that names no site, and an app or a tool that
/// names nothing at all, still sign in.
#[tokio::test]
async fn a_token_request_from_dravrs_own_page_or_app_opens_a_session() {
    let s = started().await;
    let web_app = s
        .resources
        .common
        .config
        .oauth2_server
        .first_party_redirects
        .web_origins[0]
        .clone();
    for origin in [Some(web_app.as_str()), None] {
        let issued = SignIn::new(STARTER, PASSWORD)
            .issue_code(&s.resources)
            .await;
        let mut request = AxumTestRequest::post("/oauth/token").form(&[
            ("grant_type", "authorization_code"),
            ("client_id", issued.client_id),
            ("code", issued.code.as_str()),
            ("redirect_uri", issued.redirect_uri.as_str()),
            ("code_verifier", issued.verifier.as_str()),
        ]);
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let signed_in = s.send(&mut Browser::default(), request).await;
        assert_eq!(
            signed_in.status(),
            200,
            "bug: {origin:?} is refused: {}",
            signed_in.body_text()
        );
    }
}
