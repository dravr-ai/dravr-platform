// ABOUTME: The legal gate on /mcp and API keys: a third-party credential whose account has no acceptance in force is refused
// ABOUTME: A delegated grant on /mcp gets 401 invalid_token; on /a2a, a pmcp_ token or API key a 403 naming where to accept (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The legal gate on third-party credentials
//!
//! An account with no acceptance of the Terms of Service and the Privacy
//! Policy in force is refused on the credentials a third-party client holds:
//!
//! - a delegated OAuth grant on `/mcp`: `401 invalid_token` with an
//!   `error_description` saying why, so the client refreshes, is refused,
//!   and re-authorizes through the hosted accept page;
//! - a delegated OAuth grant on `/a2a`, a personal MCP token (`pmcp_`) or an
//!   API key: a 403 `LegalAcceptanceRequired` naming the web app, where the
//!   person accepts.
//!
//! Dravr's own sessions are gated too, with a 403 that keeps the session
//! (`legal_gate_session_test`), and a refused request still counts as
//! activity for the Strava seat reclaimer.

use crate::common;
use crate::legal_gate::{
    accept_url, accepting_athlete, active_just_now, backdate_last_active, owing_athlete,
    server_with_web_app, Athlete, NOTICE_OPEN, NOTICE_OVER, WEB_APP,
};

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::Request;
use pierre_core::errors::ErrorCode;
use pierre_core::models::{CreateUserMcpTokenRequest, LegalRequirement, UserStatus};
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::auth::{McpAuthMiddleware, ScopedDoor};
use pierre_test_support::account::accept_current_terms;
use secrecy::ExposeSecret;
use serde_json::{json, Value};
use tower::ServiceExt;

/// What a request was answered with: status, `WWW-Authenticate`, body.
struct Answer {
    status: u16,
    challenge: Option<String>,
    body: Value,
}

async fn send(resources: &Arc<ServerContext>, request: Request<Body>) -> Answer {
    let response = ProviderToolRouter::build_http_app(resources)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status().as_u16();
    let challenge = response
        .headers()
        .get(WWW_AUTHENTICATE)
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Answer {
        status,
        challenge,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

/// `tools/list` on `/mcp` under `authorization`.
async fn mcp(resources: &Arc<ServerContext>, authorization: &str) -> Answer {
    let request = Request::post("/mcp")
        .header(CONTENT_TYPE, "application/json")
        .header(AUTHORIZATION, authorization)
        .body(Body::from(
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}).to_string(),
        ))
        .unwrap();
    send(resources, request).await
}

/// `GET uri` under `authorization`.
async fn get(resources: &Arc<ServerContext>, uri: &str, authorization: &str) -> Answer {
    let request = Request::get(uri)
        .header(AUTHORIZATION, authorization)
        .body(Body::empty())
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

/// A personal MCP token the athlete minted in Settings.
async fn personal_token(resources: &ServerContext, athlete: &Athlete) -> String {
    let created = resources
        .common
        .repos
        .user_mcp_tokens
        .create_token(
            athlete.user.id,
            &CreateUserMcpTokenRequest {
                name: "Claude Desktop".to_owned(),
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    format!("Bearer {}", created.token_value.expose_secret())
}

/// An API key the athlete issued: sent bare on the REST routes, as a
/// bearer on `/mcp`.
async fn api_key(resources: &ServerContext, athlete: &Athlete) -> String {
    common::issue_test_api_key(&resources.agent.database, athlete.user.id, "legal-gate")
        .await
        .unwrap()
}

#[tokio::test]
async fn a_delegated_grant_of_an_owing_account_is_sent_to_reauthorize() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "mcp-grant").await;

    let answer = mcp(&resources, &delegated(&resources, &athlete)).await;
    assert_eq!(
        answer.status, 401,
        "bug: an MCP client re-authorizes on a 401 only: {}",
        answer.body
    );
    let challenge = answer.challenge.expect("a 401 carries its challenge");
    assert!(
        challenge.contains(r#"error="invalid_token""#),
        "bug: the challenge sends the client to refresh: {challenge}"
    );
    assert!(
        challenge.contains(r#"error_description="Accept the current Dravr Terms"#),
        "bug: the challenge names why: {challenge}"
    );
    assert!(
        challenge.contains("resource_metadata="),
        "bug: the challenge keeps its RFC 9728 pointer: {challenge}"
    );
}

#[tokio::test]
async fn a_personal_token_and_an_api_key_of_an_owing_account_are_told_where_to_accept() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "mcp-keys").await;
    let url = accept_url(&resources);

    for (credential, authorization) in [
        (
            "a personal MCP token",
            personal_token(&resources, &athlete).await,
        ),
        (
            "an API key",
            format!("Bearer {}", api_key(&resources, &athlete).await),
        ),
    ] {
        let answer = mcp(&resources, &authorization).await;
        assert_eq!(
            answer.status, 403,
            "bug: {credential} has no authorization to go back to: {}",
            answer.body
        );
        let reason = answer.body["error"]["message"].as_str().unwrap_or_default();
        assert!(
            reason.contains(&url),
            "bug: {credential}'s refusal must name where to accept ({url}): {}",
            answer.body
        );
    }

    // The same API key on a REST route: the 403 the clients match on.
    let answer = get(
        &resources,
        "/api/chat/conversations",
        &api_key(&resources, &athlete).await,
    )
    .await;
    assert_eq!(
        answer.status, 403,
        "bug: an API key of an owing account authenticated, so it is a 403: {}",
        answer.body
    );
    assert_eq!(
        answer.body["code"], "LegalAcceptanceRequired",
        "bug: the refusal carries the frozen code the clients match on: {}",
        answer.body
    );
    assert_eq!(
        answer.body["details"]["action"], "accept_legal_terms",
        "bug: the refusal carries the frozen action the clients match on: {}",
        answer.body
    );
    assert_eq!(
        answer.body["details"]["accept_url"],
        url.as_str(),
        "bug: the refusal names the web app as where to accept: {}",
        answer.body
    );
    assert_eq!(
        answer.body["details"]["required"]["effective_at"],
        LegalRequirement::CURRENT.effective_at,
        "bug: the refusal names the day the required versions block from: {}",
        answer.body
    );
}

#[tokio::test]
async fn every_third_party_credential_passes_once_the_account_accepted() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "mcp-accepted").await;
    let grant = delegated(&resources, &athlete);
    let token = personal_token(&resources, &athlete).await;
    let key = format!("Bearer {}", api_key(&resources, &athlete).await);
    assert_eq!(
        mcp(&resources, &grant).await.status,
        401,
        "test setup: refused first"
    );

    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();

    for (credential, authorization) in [
        ("a delegated grant", &grant),
        ("a personal MCP token", &token),
        ("an API key", &key),
    ] {
        let answer = mcp(&resources, authorization).await;
        assert_eq!(
            answer.status, 200,
            "bug: {credential} of an account that accepted is served: {}",
            answer.body
        );
    }
}

#[tokio::test]
async fn dravr_own_session_is_refused_with_403_and_never_sent_to_reauthorize() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "mcp-boundary").await;

    let session = format!(
        "Bearer {}",
        common::generate_test_token(&resources, &athlete.user).await
    );
    let answer = get(&resources, "/api/chat/conversations", &session).await;
    assert_eq!(
        answer.status, 403,
        "bug: an owing account's own session is refused with 403, which keeps it: {}",
        answer.body
    );
    assert!(
        answer.challenge.is_none(),
        "bug: the app keeps its session and shows its accept screen; no challenge sends it to re-authorize: {:?}",
        answer.challenge
    );
    assert_eq!(
        answer.body["code"], "LegalAcceptanceRequired",
        "bug: the refusal names what the account owes: {}",
        answer.body
    );
    assert!(
        answer.body["details"].get("reauthorize").is_none(),
        "bug: a session is never marked to re-authorize: {}",
        answer.body
    );
}

/// `GetExtendedAgentCard` on `/a2a/jsonrpc` under `authorization`.
async fn a2a(resources: &Arc<ServerContext>, authorization: &str) -> Answer {
    let request = Request::post("/a2a/jsonrpc")
        .header(CONTENT_TYPE, "application/json")
        .header("A2A-Version", "1.0")
        .header(AUTHORIZATION, authorization)
        .body(Body::from(
            json!({"jsonrpc": "2.0", "id": 1, "method": "GetExtendedAgentCard", "params": {}})
                .to_string(),
        ))
        .unwrap();
    send(resources, request).await
}

#[tokio::test]
async fn an_a2a_grant_of_an_owing_account_is_told_where_to_accept() {
    let resources = server_with_web_app().await;
    let athlete = owing_athlete(&resources, "a2a-grant").await;
    let grant = delegated(&resources, &athlete);

    let answer = a2a(&resources, &grant).await;
    assert_eq!(
        answer.status, 403,
        "bug: an agent cannot show the accept page, so it is never sent to re-authorize: {}",
        answer.body
    );
    assert!(
        answer.challenge.is_none(),
        "bug: a 403 carries no challenge that would send the agent to re-authorize: {:?}",
        answer.challenge
    );
    assert_eq!(
        answer.body["error"]["data"][0]["reason"], "LEGAL_ACCEPTANCE_REQUIRED",
        "bug: the refusal names its reason: {}",
        answer.body
    );
    let message = answer.body["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains(WEB_APP),
        "bug: the refusal names where to accept ({WEB_APP}): {}",
        answer.body
    );

    // The person accepts on the web; the same grant works, no re-authorizing.
    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let answer = a2a(&resources, &grant).await;
    assert_eq!(
        answer.status, 200,
        "bug: the agent's grant is served once the account accepted: {}",
        answer.body
    );
}

#[tokio::test]
async fn an_api_key_or_a_personal_token_is_no_credential_at_a2a() {
    let resources = server_with_web_app().await;
    for (label, accepted) in [("a2a-keys-owing", false), ("a2a-keys-accepted", true)] {
        let athlete = owing_athlete(&resources, label).await;
        if accepted {
            accept_current_terms(&resources.common.repos, athlete.user.id)
                .await
                .unwrap();
        }
        for (credential, authorization) in [
            (
                "a personal MCP token",
                personal_token(&resources, &athlete).await,
            ),
            (
                "an API key",
                format!("Bearer {}", api_key(&resources, &athlete).await),
            ),
        ] {
            let answer = a2a(&resources, &authorization).await;
            assert_eq!(
                answer.status, 401,
                "bug: {credential} authenticates no A2A call, accepted ({accepted}) or not: {}",
                answer.body
            );
            assert_ne!(
                answer.body["error"]["data"][0]["reason"], "LEGAL_ACCEPTANCE_REQUIRED",
                "bug: {credential} is refused as a credential before any account is read: {}",
                answer.body
            );
        }
    }
}

/// An A2A client the athlete registered, and the `client_credentials` token
/// it holds: the agent acts as the athlete who registered it.
async fn a2a_client_token(resources: &ServerContext, athlete: &Athlete) -> String {
    let credentials = resources
        .a2a
        .a2a_client_manager
        .register_client(
            pierre_a2a::ClientRegistrationRequest {
                name: format!("legal-gate-cc-{}", athlete.user.id),
                description: "an agent acting for the athlete who registered it".into(),
                capabilities: vec!["fitness-data-analysis".into()],
                redirect_uris: vec![],
                contact_email: "cc@example.com".into(),
            },
            athlete.user.id,
        )
        .await
        .unwrap();
    let token = resources
        .auth
        .auth_manager
        .generate_client_credentials_token(
            &resources.auth.jwks_manager,
            &credentials.client_id,
            &["fitness:read".to_owned()],
            None,
            None,
        )
        .unwrap();
    format!("Bearer {token}")
}

#[tokio::test]
async fn an_a2a_client_credential_of_an_owing_account_is_told_where_to_accept() {
    let resources = server_with_web_app().await;
    let athlete = owing_athlete(&resources, "a2a-client-credentials").await;
    let client = a2a_client_token(&resources, &athlete).await;

    // The client acts as the athlete who registered it, so it is a
    // third-party credential reaching that account's data, as a grant is.
    let answer = a2a(&resources, &client).await;
    assert_eq!(
        answer.status, 403,
        "bug: an A2A client acting for an account with no acceptance in force is served: {}",
        answer.body
    );
    assert_eq!(
        answer.body["error"]["data"][0]["reason"], "LEGAL_ACCEPTANCE_REQUIRED",
        "bug: the refusal names its reason: {}",
        answer.body
    );
    let message = answer.body["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains(WEB_APP),
        "bug: the refusal names where to accept ({WEB_APP}): {}",
        answer.body
    );

    // The person accepts on the web; the same client token works.
    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let answer = a2a(&resources, &client).await;
    assert_eq!(
        answer.status, 200,
        "bug: the client is served once its owner accepted: {}",
        answer.body
    );
}

#[tokio::test]
async fn an_a2a_client_of_a_pending_or_suspended_account_is_refused_for_its_status() {
    // Before the gate a client-credentials token read no account status: a
    // pending or suspended owner's agent was served. Status comes first, so
    // the refusal names the status even when the account also owes.
    let resources = server_with_web_app().await;
    for (status, reason) in [
        (UserStatus::Pending, "ACCOUNT_PENDING"),
        (UserStatus::Suspended, "ACCOUNT_SUSPENDED"),
    ] {
        let athlete = owing_athlete(&resources, "a2a-client-held").await;
        let client = a2a_client_token(&resources, &athlete).await;
        resources
            .common
            .repos
            .users
            .update_status(athlete.user.id, status, None)
            .await
            .unwrap();

        let answer = a2a(&resources, &client).await;
        assert_eq!(
            answer.status, 403,
            "bug: an A2A client of a {status:?} account is served: {}",
            answer.body
        );
        assert_eq!(
            answer.body["error"]["data"][0]["reason"], reason,
            "bug: the refusal names the account's status first: {}",
            answer.body
        );
    }
}

#[tokio::test]
async fn an_a2a_client_owners_previous_acceptance_holds_until_the_notice_runs_out() {
    // The middleware's admission of an A2A client's owner, which `/a2a`
    // runs for a client-credentials token, held to a bumped requirement.
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = accepting_athlete(&resources, "a2a-client-window").await;

    gate_under(&resources, NOTICE_OPEN)
        .admit_a2a_client_owner(athlete.user.id)
        .await
        .expect("inside the notice the previous acceptance is in force");
    let refused = gate_under(&resources, NOTICE_OVER)
        .admit_a2a_client_owner(athlete.user.id)
        .await
        .expect_err("past effective_at the previous acceptance lapsed");
    assert_eq!(
        refused.code,
        ErrorCode::LegalAcceptanceRequired,
        "bug: an account with no acceptance in force is refused for the Terms: {refused}"
    );
}

#[tokio::test]
async fn a_refused_request_still_counts_as_activity() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "mcp-activity").await;
    let grant = delegated(&resources, &athlete);
    let key = format!("Bearer {}", api_key(&resources, &athlete).await);

    for (credential, authorization, refused_with) in [
        ("a delegated grant", &grant, 401),
        ("an API key", &key, 403),
    ] {
        backdate_last_active(&resources, athlete.user.id).await;
        assert!(
            !active_just_now(&resources, athlete.user.id).await,
            "test setup: last_active is a month old"
        );
        assert_eq!(
            mcp(&resources, authorization).await.status,
            refused_with,
            "test setup: {credential} of an owing account is refused"
        );
        assert!(
            active_just_now(&resources, athlete.user.id).await,
            "bug: {credential} refused for the terms is a person in the accept loop, not an idle seat"
        );
    }
}

/// The middleware the server builds, holding accounts to `required`.
fn gate_under(resources: &ServerContext, required: LegalRequirement) -> McpAuthMiddleware {
    McpAuthMiddleware::new(
        (*resources.auth.auth_manager).clone(),
        Arc::clone(&resources.common.repos),
        Arc::clone(&resources.auth.jwks_manager),
        accept_url(resources),
    )
    .with_legal_requirement(required)
}

#[tokio::test]
async fn an_acceptance_of_the_previous_versions_holds_until_the_notice_runs_out() {
    let resources = common::create_test_server_resources().await.unwrap();
    // Accepted the versions in force today, which a bump makes the previous pair.
    let athlete = accepting_athlete(&resources, "mcp-window").await;
    let grant = delegated(&resources, &athlete);
    let key = api_key(&resources, &athlete).await;
    let mcp_resources = resources.common.config.oauth2_server.mcp_resources();

    let open = gate_under(&resources, NOTICE_OPEN);
    open.authenticate_scoped_request(Some(&grant), &mcp_resources, ScopedDoor::Mcp)
        .await
        .expect("inside the notice the previous acceptance is in force");
    open.authenticate_request(Some(&key))
        .await
        .expect("inside the notice an API key is served");

    let over = gate_under(&resources, NOTICE_OVER);
    let refused = over
        .authenticate_scoped_request(Some(&grant), &mcp_resources, ScopedDoor::Mcp)
        .await
        .expect_err("past effective_at the previous acceptance lapsed");
    assert_eq!(
        refused.code,
        ErrorCode::LegalAcceptanceRequired,
        "bug: an account with no acceptance in force is refused for the Terms: {refused}"
    );
    let refused = over
        .authenticate_request(Some(&key))
        .await
        .expect_err("past effective_at an API key is refused");
    assert_eq!(
        refused.code,
        ErrorCode::LegalAcceptanceRequired,
        "bug: an account with no acceptance in force is refused for the Terms: {refused}"
    );
    assert_eq!(
        refused.details.as_deref().unwrap()["required"]["effective_at"],
        NOTICE_OVER.effective_at,
        "bug: the refusal names the requirement it was held to"
    );

    // An account that never accepted has nothing in force, notice or not.
    let owing = owing_athlete(&resources, "mcp-window-owing").await;
    let refused = open
        .authenticate_scoped_request(
            Some(&delegated(&resources, &owing)),
            &mcp_resources,
            ScopedDoor::Mcp,
        )
        .await
        .expect_err("no acceptance is in force for an account that never accepted");
    assert_eq!(
        refused.code,
        ErrorCode::LegalAcceptanceRequired,
        "bug: an account with no acceptance in force is refused for the Terms: {refused}"
    );

    // A2A holds the same notice: served inside it, told where to accept after.
    let a2a_resources = resources.common.config.oauth2_server.a2a_resources();
    let a2a_resources: Vec<&str> = a2a_resources.iter().map(String::as_str).collect();
    open.authenticate_scoped_request(Some(&grant), &a2a_resources, ScopedDoor::A2a)
        .await
        .expect("inside the notice an A2A grant is served");
    let refused = over
        .authenticate_scoped_request(Some(&grant), &a2a_resources, ScopedDoor::A2a)
        .await
        .expect_err("past effective_at an A2A grant is refused");
    assert_eq!(
        refused.code,
        ErrorCode::LegalAcceptanceRequired,
        "bug: an account with no acceptance in force is refused for the Terms: {refused}"
    );
    assert!(
        refused
            .details
            .as_deref()
            .and_then(|details| details.get("reauthorize"))
            .is_none(),
        "bug: an agent is told where to accept, never sent to re-authorize: {refused:?}"
    );
}
