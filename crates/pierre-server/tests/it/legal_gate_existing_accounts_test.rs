// ABOUTME: The legal gate asks an account created before it but never refuses it: sessions, MCP, API keys, refresh, sign-in, chat link
// ABOUTME: The same never-accepted account created after the cutoff is still refused (ChefFamille, 2026-12-14, carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # Existing accounts are asked, never refused
//!
//! An account created before `EXISTING_ACCOUNTS_CREATED_BEFORE` that never
//! accepted the Terms of Service and the Privacy Policy owes the acceptance
//! (`legal.outstanding`), but is never refused for it (`legal.blocking` is
//! false): its session, its delegated grant, its API key and its refresh
//! are all served, the hosted sign-in goes straight to the consent screen,
//! and the chat link page links it with its box left unticked. An account
//! created since, with the same empty record, is still refused, and so is
//! an id no account holds.

use crate::common;
use crate::helpers::axum_test::AxumTestRequest;
use crate::legal_acceptance_test::{app, authorize_uri, receipts, register_client};
use crate::legal_gate::{connect, existing_owing_athlete, owing_athlete, server_under, Athlete};
use crate::messaging_link_auth_test::create_channel_initiated_link_state;

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE};
use axum::http::Request;
use pierre_auth::oauth2_server::models::TokenRequest;
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_core::constants::legal::{PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION};
use pierre_core::models::LegalRequirement;
use pierre_database::backends::MessagingRepository;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

/// Gated routes: one behind the `AuthenticatedUser` extractor, one that
/// authenticates its headers itself.
const GATED: [&str; 2] = ["/api/chat/conversations", "/api/user/stats"];

/// The password the legal-gate fixtures hash.
const PASSWORD: &str = "password123";

/// Status and JSON body of `request` through the server's HTTP app.
async fn send(resources: &Arc<ServerContext>, request: Request<Body>) -> (u16, Value) {
    let response = ProviderToolRouter::build_http_app(resources)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// `GET uri` with `authorization`.
async fn get(resources: &Arc<ServerContext>, uri: &str, authorization: &str) -> (u16, Value) {
    let request = Request::get(uri)
        .header(AUTHORIZATION, authorization)
        .body(Body::empty())
        .unwrap();
    send(resources, request).await
}

/// `GET uri` with the web app's session cookie alone.
async fn get_by_cookie(resources: &Arc<ServerContext>, uri: &str, token: &str) -> (u16, Value) {
    let request = Request::get(uri)
        .header(COOKIE, format!("{}={token}", auth_cookie_name()))
        .body(Body::empty())
        .unwrap();
    send(resources, request).await
}

/// `tools/list` on `/mcp` under `authorization`.
async fn mcp(resources: &Arc<ServerContext>, authorization: &str) -> (u16, Value) {
    let request = Request::post("/mcp")
        .header(CONTENT_TYPE, "application/json")
        .header(AUTHORIZATION, authorization)
        .body(Body::from(
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}).to_string(),
        ))
        .unwrap();
    send(resources, request).await
}

/// The athlete's delegated OAuth grant, as an MCP client holds it.
fn delegated(resources: &ServerContext, athlete: &Athlete) -> String {
    format!(
        "Bearer {}",
        common::delegated_test_token_for_tenant(
            resources,
            athlete.user.id,
            Some(athlete.tenant_id.to_string())
        )
    )
}

#[tokio::test]
async fn an_existing_account_that_never_accepted_is_asked_and_served() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = existing_owing_athlete(&resources, "existing-session").await;
    let token = common::generate_test_token(&resources, &athlete.user).await;
    let bearer = format!("Bearer {token}");

    for uri in GATED {
        let (status, body) = get(&resources, uri, &bearer).await;
        assert_eq!(
            status, 200,
            "bug: an existing account's Bearer session is served on {uri}: {body}"
        );
        let (status, body) = get_by_cookie(&resources, uri, &token).await;
        assert_eq!(
            status, 200,
            "bug: an existing account's cookie session is served on {uri}: {body}"
        );
    }

    let (status, body) = get(&resources, "/api/auth/session", &bearer).await;
    assert_eq!(
        status, 200,
        "bug: an existing account's session is restored: {body}"
    );
    let legal = &body["user"]["legal"];
    assert_eq!(
        legal["outstanding"], true,
        "bug: an existing account is still asked for the acceptance: {legal}"
    );
    assert_eq!(
        legal["blocking"], false,
        "bug: an existing account is never refused for the Terms: {legal}"
    );
    assert!(
        legal.get("origin").is_none(),
        "bug: the origin is server-side policy, never sent: {legal}"
    );
    assert_eq!(
        legal["ask_only"], true,
        "bug: an existing account owing is asked with no deadline: {legal}"
    );
    assert!(
        legal["required"]["effective_at"].is_null(),
        "bug: no day changes anything for an existing account, so none is sent: {legal}"
    );
    assert!(
        legal["required"]["terms_version"].is_string(),
        "bug: the versions to accept are still named: {legal}"
    );
}

#[tokio::test]
async fn a_new_account_that_never_accepted_is_still_refused() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "new-session").await;
    let token = common::generate_test_token(&resources, &athlete.user).await;
    let (status, body) = get(&resources, GATED[0], &format!("Bearer {token}")).await;
    assert_eq!(
        status, 403,
        "bug: a new account that never accepted is refused: {body}"
    );
    assert_eq!(
        body["code"], "LegalAcceptanceRequired",
        "bug: the refusal names the legal acceptance: {body}"
    );
}

#[tokio::test]
async fn an_id_no_account_holds_is_strict() {
    let resources = common::create_test_server_resources().await.unwrap();
    let status = resources
        .common
        .repos
        .legal_acceptances
        .legal_status(Uuid::new_v4())
        .await
        .unwrap();
    assert!(
        status.outstanding && status.blocking,
        "bug: nothing vouches that a missing account predates the gate: {status:?}"
    );
}

#[tokio::test]
async fn an_existing_accounts_third_party_credentials_are_served() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = existing_owing_athlete(&resources, "existing-mcp").await;

    let (status, body) = mcp(&resources, &delegated(&resources, &athlete)).await;
    assert_eq!(
        status, 200,
        "bug: an existing account's delegated grant is served on /mcp: {body}"
    );
    assert!(
        body["result"]["tools"].is_array(),
        "bug: an existing account's delegated grant lists the tools: {body}"
    );

    let key = common::issue_test_api_key(&resources.agent.database, athlete.user.id, "existing")
        .await
        .unwrap();
    let (status, body) = mcp(&resources, &format!("Bearer {key}")).await;
    assert_eq!(
        status, 200,
        "bug: an existing account's API key is served on /mcp: {body}"
    );
    assert!(
        body["result"]["tools"].is_array(),
        "bug: an existing account's API key lists the tools: {body}"
    );
}

#[tokio::test]
async fn an_existing_accounts_refresh_is_served() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = existing_owing_athlete(&resources, "existing-refresh").await;
    let connection = connect(&resources, &athlete).await;

    let refreshed = server_under(&resources, LegalRequirement::CURRENT)
        .token(TokenRequest {
            grant_type: "refresh_token".to_owned(),
            code: None,
            redirect_uri: None,
            client_id: connection.client_id.clone(),
            client_secret: SecretString::from(connection.client_secret.clone()),
            scope: None,
            refresh_token: Some(SecretString::from(connection.refresh_token.clone())),
            code_verifier: None,
            resource: None,
        })
        .await
        .unwrap_or_else(|e| {
            panic!("bug: an existing account's refresh is never refused for the Terms: {e:?}")
        });
    assert!(
        !refreshed.access_token.expose_secret().is_empty(),
        "bug: the refresh issues an access token"
    );
}

#[tokio::test]
async fn the_hosted_sign_in_lets_an_existing_account_through_to_consent() {
    common::init_server_config();
    let resources = common::create_test_server_resources().await.unwrap();
    let client_id = register_client(&resources).await;
    let athlete = existing_owing_athlete(&resources, "existing-authorize").await;
    let session = common::generate_test_token(&resources, &athlete.user).await;

    let page = AxumTestRequest::get(&authorize_uri(&client_id))
        .header("cookie", &format!("{}={session}", auth_cookie_name()))
        .send(app(&resources))
        .await;
    let html = page.text();
    assert!(
        !html.contains("action=\"/oauth2/legal-accept\""),
        "bug: the accept step must not hold an existing account's sign-in: {html}"
    );
    assert!(
        html.contains("action=\"/oauth2/consent\""),
        "bug: an existing account goes on to the consent screen: {html}"
    );
}

#[tokio::test]
async fn the_link_page_links_an_existing_account_with_its_box_unticked() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let athlete = existing_owing_athlete(&resources, "existing-link").await;

    for (channel_user_id, ticked) in [("tg-existing-plain", false), ("tg-existing-ticked", true)] {
        let code = create_channel_initiated_link_state(
            db,
            athlete.tenant_id,
            "telegram",
            channel_user_id,
            None,
            false,
        )
        .await;
        let mut form = vec![
            ("code", code.as_str()),
            ("email", athlete.user.email.as_str()),
            ("password", PASSWORD),
            ("action", "login"),
            ("terms_version", TERMS_ACCEPTANCE_VERSION),
            ("privacy_version", PRIVACY_ACCEPTANCE_VERSION),
        ];
        if ticked {
            form.push(("legal_accept", "yes"));
        }
        let response = AxumTestRequest::post("/messaging/link/auth")
            .form(&form)
            .send(MessagingRoutes::routes(resources.clone()))
            .await;
        let body = response.text();
        assert!(
            body.contains("<h1>Account Linked!</h1>"),
            "bug: an existing account is linked (box ticked: {ticked}), got: {body}"
        );
        let recorded = receipts(&resources, athlete.user.id).await.len();
        assert_eq!(
            recorded,
            usize::from(ticked),
            "bug: only a ticked box records the acceptance (ticked: {ticked})"
        );
    }
}
