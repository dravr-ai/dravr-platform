// ABOUTME: An OAuth channel link completes only for the Dravr account that started it (carnet#1580)
// ABOUTME: A browser with no session signs in to that account first; a foreign one is refused unspent; no return address gets a code
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! The link code in `state` names the account that started a Slack or Discord
//! link; the provider's code names whoever approved it. A link started on one
//! account and forwarded to someone else used to link that person's channel
//! identity to the sender, whose account then answered their DMs. These tests
//! hold the binding: the callback completes only in a browser signed in as
//! the starter, or whose holder signs in as them first, and never over an API
//! key. It hands the provider's code to no return address, whatever address
//! the caller named when it started the link. Every refusal leaves the link
//! code unspent and links nothing.
//!
//! The channels are left unconfigured in the callback tests, so a request
//! that gets past the binding fails at the configuration lookup, before any
//! provider is called: the tests stay offline, and "not refused as a foreign
//! session" is what they read.

use crate::common::{
    create_test_server_resources_with_config, create_test_tenant, issue_test_api_key,
    test_server_config,
};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::starter_browser::{
    sign_in_from, spend_request_budget, word_the_sign_in, Browser, LAPSED_TITLE, OTHER_ACCOUNT,
    SIGN_IN_TITLE,
};

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_core::models::{TenantId, User};
use pierre_database::backends::{CreateLinkStateParams, MessagingRepository};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::sleep;
use uuid::Uuid;

/// The account that starts every link here.
const STARTER: &str = "starter@example.com";

/// Where a held link callback goes on, or is given up.
const RESUME: &str = "/api/messaging/link/resume";

/// The provider's authorization code every callback here carries.
const PROVIDER_CODE: &str = "provider-auth-code";

struct Fixture {
    resources: Arc<ServerContext>,
    starter: User,
    starter_token: String,
    tenant_id: TenantId,
}

async fn fixture() -> Fixture {
    let mut config = test_server_config();
    "https://app.test".clone_into(&mut config.base_url);
    // As `OAuth2ServerConfig::from_env` lists it, for the sign-in a link asks for.
    config
        .oauth2_server
        .first_party_redirects
        .web_origins
        .push("https://app.test".to_owned());
    let resources = create_test_server_resources_with_config(config)
        .await
        .unwrap();
    word_the_sign_in(&resources);
    let (starter, starter_token) = create_test_tenant(&resources, STARTER).await.unwrap();
    let tenant_id = resources
        .agent
        .database
        .repositories()
        .tenants
        .list_for_user(starter.id)
        .await
        .unwrap()
        .first()
        .expect("the starter has a tenant")
        .id;
    Fixture {
        resources,
        starter,
        starter_token,
        tenant_id,
    }
}

impl Fixture {
    /// A pending Slack link the starter began, as `init` would store it.
    async fn pending_slack_link(&self) -> String {
        self.slack_link_live_for(Elapsed::minutes(10)).await
    }

    /// [`Self::pending_slack_link`], over after `lives`.
    async fn slack_link_live_for(&self, lives: Elapsed) -> String {
        let db: &dyn MessagingRepository = &*self.resources.common.repos.messaging;
        let code = Uuid::new_v4().to_string();
        let starter = self.starter.id.to_string();
        let expires_at = (Timestamp::now() + lives).to_rfc3339();
        db.create_link_state(&CreateLinkStateParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: self.tenant_id,
            user_id: Some(&starter),
            channel_type: "slack",
            code: &code,
            method: "oauth",
            channel_user_id: None,
            sender_name: None,
            expires_at: &expires_at,
        })
        .await
        .unwrap();
        code
    }

    async fn another_account_token(&self) -> String {
        create_test_tenant(&self.resources, "someone-else@example.com")
            .await
            .unwrap()
            .1
    }

    fn router(&self) -> axum::Router {
        MessagingRoutes::routes(Arc::clone(&self.resources))
    }

    /// The link code is still live and nothing was linked.
    async fn assert_unspent(&self, code: &str) {
        let db: &dyn MessagingRepository = &*self.resources.common.repos.messaging;
        assert!(
            db.get_link_state(code).await.unwrap().is_some(),
            "a refused completion leaves the link code unspent"
        );
        assert!(
            db.list_channel_links_for_user(&self.starter.id.to_string())
                .await
                .unwrap()
                .is_empty(),
            "a refused completion links nothing"
        );
    }
}

fn callback_uri(state: &str) -> String {
    format!("/api/messaging/link/callback/slack?state={state}&code={PROVIDER_CODE}")
}

fn session_cookie(token: &str) -> String {
    format!("{}={token}", auth_cookie_name())
}

/// Slack answered a browser with no session: it is shown the sign-in, and
/// `Browser` holds the callback.
async fn held(f: &Fixture, state: &str) -> (Browser, String) {
    let mut browser = Browser::default();
    let page = browser
        .send(f.router(), AxumTestRequest::get(&callback_uri(state)))
        .await;
    assert_eq!(
        page.status(),
        200,
        "bug: a browser with no session is not shown the page"
    );
    let page = page.text();
    assert!(
        page.contains(SIGN_IN_TITLE),
        "bug: a browser with no session is not asked to sign in: {page}"
    );
    (browser, page)
}

#[tokio::test]
async fn a_browser_with_no_session_links_nothing_before_it_signs_in() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;

    let (mut browser, page) = held(&f, &state).await;
    for spelled in [state.as_str(), PROVIDER_CODE] {
        assert!(
            !page.contains(spelled),
            "bug: the page spells out what the callback carried: {page}"
        );
    }
    f.assert_unspent(&state).await;

    // Going on without the sign-in is asked for it again.
    let resumed = browser.send(f.router(), AxumTestRequest::get(RESUME)).await;
    assert!(
        resumed.text().contains(SIGN_IN_TITLE),
        "bug: a link goes on before its browser signs in"
    );
    f.assert_unspent(&state).await;
}

#[tokio::test]
async fn a_browser_that_signs_in_as_the_starter_gets_past_the_binding() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;
    let (mut browser, page) = held(&f, &state).await;

    let signed_in = sign_in_from(&f.resources, &mut browser, &page, STARTER).await;
    assert_eq!(
        signed_in.header("location"),
        Some(RESUME),
        "bug: the sign-in does not go on to the link's callback"
    );
    let resumed = browser.send(f.router(), AxumTestRequest::get(RESUME)).await;

    // As in the starter's own browser: it fails next at the unconfigured
    // channel.
    let status = resumed.status();
    let body = resumed.text();
    assert_eq!(
        status, 500,
        "bug: a browser that signed in as the starter is held back: {body}"
    );
    f.assert_unspent(&state).await;
}

/// The sign-in may take longer than the link it was asked for lives.
#[tokio::test]
async fn a_link_that_lapsed_during_the_sign_in_says_to_start_again() {
    let f = fixture().await;
    let state = f.slack_link_live_for(Elapsed::seconds(3)).await;
    let (mut browser, page) = held(&f, &state).await;
    sign_in_from(&f.resources, &mut browser, &page, STARTER).await;
    let db: &dyn MessagingRepository = &*f.resources.common.repos.messaging;
    while db.get_link_state(&state).await.unwrap().is_some() {
        sleep(Duration::from_millis(100)).await;
    }

    let lapsed = browser
        .send(f.router(), AxumTestRequest::get(RESUME))
        .await
        .text();

    assert!(
        lapsed.contains(LAPSED_TITLE),
        "bug: the reader is not told to start again: {lapsed}"
    );
    assert!(
        !browser
            .cookie_names()
            .contains(&"__Host-dravr_owner_signin"),
        "bug: the browser still holds the lapsed callback: {:?}",
        browser.cookie_names()
    );
}

/// A session that could not be checked is no answer to whose it is.
#[tokio::test]
async fn a_session_over_its_budget_is_refused_as_over_budget() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;
    spend_request_budget(&f.resources, f.starter.id).await;

    let resp = AxumTestRequest::get(&callback_uri(&state))
        .header("cookie", &session_cookie(&f.starter_token))
        .send(f.router())
        .await;

    let status = resp.status();
    let body = resp.text();
    assert_eq!(
        status, 429,
        "bug: a starter over their budget is read as nobody signed in: {body}"
    );
    f.assert_unspent(&state).await;
}

#[tokio::test]
async fn a_link_given_up_is_over() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;
    let (mut browser, _) = held(&f, &state).await;

    let given_up = browser
        .send(f.router(), AxumTestRequest::post(RESUME))
        .await
        .text();

    assert!(given_up.contains(LAPSED_TITLE), "{given_up}");
    let db: &dyn MessagingRepository = &*f.resources.common.repos.messaging;
    assert!(
        db.get_link_state(&state).await.unwrap().is_none(),
        "bug: a link given up can still be completed"
    );
}

#[tokio::test]
async fn a_resume_with_nothing_held_says_so() {
    let f = fixture().await;
    for request in [AxumTestRequest::get(RESUME), AxumTestRequest::post(RESUME)] {
        let page = request.send(f.router()).await.text();
        assert!(page.contains(LAPSED_TITLE), "{page}");
    }
}

#[tokio::test]
async fn a_link_completed_in_another_accounts_browser_is_refused() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;
    let other = f.another_account_token().await;

    let resp = AxumTestRequest::get(&callback_uri(&state))
        .header("cookie", &session_cookie(&other))
        .send(f.router())
        .await;

    assert_eq!(
        resp.status(),
        403,
        "another account's session is not the starter's"
    );
    let page = resp.text();
    assert!(page.contains(OTHER_ACCOUNT), "{page}");
    f.assert_unspent(&state).await;
}

#[tokio::test]
async fn the_starters_own_browser_gets_past_the_binding() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;

    let resp = AxumTestRequest::get(&callback_uri(&state))
        .header("cookie", &session_cookie(&f.starter_token))
        .send(f.router())
        .await;

    let status = resp.status();
    let body = resp.text();
    // The starter's session vouches for the link, so it fails next at the
    // unconfigured channel (a 500), before the provider and before the code
    // is spent.
    assert_eq!(
        status, 500,
        "the starter's session vouches for the link: {body}"
    );
    f.assert_unspent(&state).await;
}

/// The callback answers a browser signed in as the starter, and the starter's
/// API key is no such browser: alone it is asked to sign in, beside a session
/// cookie that no longer authenticates it is refused, and neither spends
/// anything.
#[tokio::test]
async fn the_starters_api_key_completes_no_link() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;
    let key = issue_test_api_key(&f.resources.agent.database, f.starter.id, "starter")
        .await
        .unwrap();

    let alone = AxumTestRequest::get(&callback_uri(&state))
        .header("authorization", &key)
        .send(f.router())
        .await;
    assert_eq!(
        alone.status(),
        200,
        "bug: an API key alone is not answered with the sign-in page"
    );
    assert!(
        alone.text().contains(SIGN_IN_TITLE),
        "bug: an API key vouched for the browser that finishes a link"
    );
    f.assert_unspent(&state).await;

    let beside_a_spent_session = AxumTestRequest::get(&callback_uri(&state))
        .header("authorization", &key)
        .header("cookie", &session_cookie("spent"))
        .send(f.router())
        .await;
    assert_eq!(
        beside_a_spent_session.status(),
        403,
        "bug: a request made with an API key finished a link"
    );
    f.assert_unspent(&state).await;
}

/// No route finishes a link with a bearer token: a provider code completes a
/// link only through the callback, in the starter's signed-in browser.
#[tokio::test]
async fn no_route_completes_a_link_with_a_bearer_token() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;

    let resp = AxumTestRequest::post("/api/messaging/link/complete/slack")
        .header("authorization", &format!("Bearer {}", f.starter_token))
        .json(&json!({ "state": state, "code": PROVIDER_CODE }))
        .send(f.router())
        .await;

    assert_eq!(
        resp.status(),
        404,
        "bug: a route completes a link with a bearer token, outside the starter's browser"
    );
    f.assert_unspent(&state).await;
}

/// Configure Slack as an OAuth channel for the starter's tenant and start a
/// link with `body`; returns the response status and, on success, the stored
/// link state.
async fn start_slack_link(f: &Fixture, body: Option<Value>) -> (u16, Option<Value>) {
    let auth = format!("Bearer {}", f.starter_token);
    let configured = AxumTestRequest::put("/api/messaging/channels/slack")
        .header("authorization", &auth)
        .json(&json!({
            "enabled": true,
            "credentials": {
                "api_key": "slack-client-id",
                "api_secret": "slack-client-secret",
                "webhook_secret": "slack-signing-secret"
            }
        }))
        .send(f.router())
        .await;
    assert!(configured.status() < 300, "{}", configured.text());

    let mut request =
        AxumTestRequest::post("/api/messaging/link/init/slack").header("authorization", &auth);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let resp = request.send(f.router()).await;
    let status = resp.status();
    if status != 200 {
        return (status, None);
    }
    let init: Value = resp.json();
    let linking_url = init["linking_url"].as_str().unwrap();
    let state = url::Url::parse(linking_url)
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
        .expect("the authorize URL carries the link code as state");
    let db: &dyn MessagingRepository = &*f.resources.common.repos.messaging;
    (status, db.get_link_state(&state).await.unwrap())
}

/// Whatever return address a caller names when it starts a link, the link
/// completes only in the starter's signed-in browser: the callback hands the
/// provider's code to no address: not the `dravr://` app scheme, not a
/// foreign origin, not an Expo Go address.
#[tokio::test]
async fn a_named_return_address_receives_no_code() {
    let f = fixture().await;

    for named in [
        "dravr://messaging/link-callback",
        "https://evil.example/messaging/link-callback",
        "dravr://messaging/link-callback?next=https://evil.example",
        "exp://192.168.1.20:8082/--/messaging/link-callback",
    ] {
        let (status, stored) = start_slack_link(&f, Some(json!({ "app_return_uri": named }))).await;
        assert_eq!(status, 200, "{named}");
        let state = stored.unwrap()["code"].as_str().unwrap().to_owned();

        let resp = AxumTestRequest::get(&callback_uri(&state))
            .send(f.router())
            .await;
        assert_eq!(
            resp.header("location"),
            None,
            "{named} must not receive the code"
        );
        let page = resp.text();
        assert!(
            page.contains(SIGN_IN_TITLE) && !page.contains(named),
            "{named}: the browser is asked to sign in, and told no address: {page}"
        );
        f.assert_unspent(&state).await;
    }
}

/// A declined authorization with no signed-in browser behind it links
/// nothing and spends nothing; the provider's own error text is never
/// reflected.
#[tokio::test]
async fn a_declined_link_is_refused_without_reflecting_the_provider() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;

    let resp = AxumTestRequest::get(&format!(
        "/api/messaging/link/callback/slack?state={state}&error=access_denied&error_description=%3Cscript%3E"
    ))
    .send(f.router())
    .await;

    assert_eq!(
        resp.status(),
        400,
        "a callback with no provider code has no identity to link"
    );
    assert_eq!(
        resp.header("location"),
        None,
        "bug: a declined link redirects somewhere"
    );
    assert!(
        !resp.text().contains("<script>"),
        "bug: the provider's error text is reflected"
    );
    f.assert_unspent(&state).await;
}

/// A link code minted for another linking method is not finished by a
/// provider's code.
#[tokio::test]
async fn a_code_not_started_as_an_oauth_link_is_refused() {
    let f = fixture().await;
    let db: &dyn MessagingRepository = &*f.resources.common.repos.messaging;
    let code = Uuid::new_v4().to_string();
    let starter = f.starter.id.to_string();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();
    db.create_link_state(&CreateLinkStateParams {
        id: &Uuid::new_v4().to_string(),
        tenant_id: f.tenant_id,
        user_id: Some(&starter),
        channel_type: "slack",
        code: &code,
        method: "deep_link",
        channel_user_id: None,
        sender_name: None,
        expires_at: &expires_at,
    })
    .await
    .unwrap();

    let resp = AxumTestRequest::get(&callback_uri(&code))
        .header("cookie", &session_cookie(&f.starter_token))
        .send(f.router())
        .await;

    assert_eq!(resp.status(), 400);
    assert!(resp.text().contains("not started as an OAuth link"));
    f.assert_unspent(&code).await;
}
