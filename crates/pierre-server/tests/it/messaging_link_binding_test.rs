// ABOUTME: An OAuth channel link completes only for the Dravr account that started it (carnet#1580)
// ABOUTME: Forwarded links and foreign sessions are refused unspent; no code is handed to a return address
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
//! the starter, and it hands the provider's code to no return address,
//! whatever address the caller named when it started the link. Every refusal
//! leaves the link code unspent and links nothing.
//!
//! The channels are left unconfigured in the callback tests, so a request
//! that gets past the binding fails at the configuration lookup, before any
//! provider is called: the tests stay offline, and "not refused as a foreign
//! session" is what they read.

use crate::common::{create_test_server_resources, create_test_tenant};
use crate::helpers::axum_test::AxumTestRequest;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_core::models::{TenantId, User};
use pierre_database::backends::{CreateLinkStateParams, MessagingRepository};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

/// The refusal a caller who did not start the link reads.
const NOT_THE_STARTER: &str = "This link was started from another Dravr account";

/// The provider's authorization code every callback here carries.
const PROVIDER_CODE: &str = "provider-auth-code";

struct Fixture {
    resources: Arc<ServerContext>,
    starter: User,
    starter_token: String,
    tenant_id: TenantId,
}

async fn fixture() -> Fixture {
    let resources = create_test_server_resources().await.unwrap();
    let (starter, starter_token) = create_test_tenant(&resources, "starter@example.com")
        .await
        .unwrap();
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
        let db: &dyn MessagingRepository = &*self.resources.common.repos.messaging;
        let code = Uuid::new_v4().to_string();
        let starter = self.starter.id.to_string();
        let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();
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

#[tokio::test]
async fn a_forwarded_link_is_refused_in_a_browser_with_no_session() {
    let f = fixture().await;
    let state = f.pending_slack_link().await;

    let resp = AxumTestRequest::get(&callback_uri(&state))
        .send(f.router())
        .await;

    assert_eq!(resp.status(), 403, "no session vouches for the starter");
    let body = resp.text();
    assert!(body.contains(NOT_THE_STARTER), "{body}");
    f.assert_unspent(&state).await;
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
    assert!(resp.text().contains(NOT_THE_STARTER));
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
    assert!(!body.contains(NOT_THE_STARTER), "{body}");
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
            resp.status(),
            403,
            "{named}: no session vouches for the starter"
        );
        assert_eq!(
            resp.header("location"),
            None,
            "{named} must not receive the code"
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
