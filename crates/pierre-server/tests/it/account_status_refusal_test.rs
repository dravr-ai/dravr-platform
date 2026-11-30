// ABOUTME: A pending or suspended account is refused with 403 and its own code on REST, MCP and A2A, never a 401
// ABOUTME: A 401 makes web, mobile and iOS refresh then sign out; the account's state is what a client must show
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # Authenticated, not admitted
//!
//! The user-status gate refuses a pending or suspended account after its
//! credential authenticated. `/api/auth/session` always answered that with a
//! 403 naming the state; every route behind the `AuthenticatedUser` extractor
//! folded it into `401 AuthInvalid`, and a 401 sends every client through a
//! refresh and then a sign-out — a pending athlete was signed out instead of
//! seeing the pending screen (carnet#1884).
//!
//! `/mcp` and the A2A binding answered the same account with a 401 too, which
//! sends an `OAuth` client to re-authorize for a grant that is refused again.
//!
//! Each route below is driven through the production composition, so the
//! refusal is the one a client receives.

use crate::common;

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::Request;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::{User, UserStatus};
use pierre_core::permissions::UserRole;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use serial_test::serial;
use tower::ServiceExt;

/// A chat route, a `/api/me` route, a coach route — and the session restore
/// that already answered 403, so all four are pinned to one answer.
const ROUTES: [&str; 4] = [
    "/api/chat/conversations",
    "/api/me/access-feed",
    "/api/coach/roster",
    "/api/auth/session",
];

/// A new account in `status`, with the `Authorization` value of its
/// first-party session and of a delegated grant an agent would hold.
struct Gated {
    session: String,
    delegated: String,
}

async fn gated(resources: &Arc<ServerContext>, email: &str, status: UserStatus) -> Gated {
    let password_hash = bcrypt::hash("password123", bcrypt::DEFAULT_COST).unwrap();
    let mut user = User::new(email.to_owned(), password_hash, Some("Gated".to_owned()));
    user.role = UserRole::User;
    user.user_status = status;
    if status == UserStatus::Suspended {
        user.approved_by = Some(user.id);
        user.approved_at = Some(Timestamp::now());
    }
    resources.common.repos.users.create(&user).await.unwrap();
    Gated {
        session: format!(
            "Bearer {}",
            common::generate_test_token(resources, &user).await
        ),
        delegated: format!(
            "Bearer {}",
            common::delegated_test_token_for_tenant(resources, user.id, None)
        ),
    }
}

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

async fn get(resources: &Arc<ServerContext>, uri: &str, authorization: &str) -> (u16, Value) {
    let request = Request::get(uri)
        .header(AUTHORIZATION, authorization)
        .body(Body::empty())
        .unwrap();
    send(resources, request).await
}

/// A JSON-RPC call on `uri` (`/mcp` or the A2A binding) with `authorization`.
async fn rpc(
    resources: &Arc<ServerContext>,
    uri: &str,
    method: &str,
    params: &Value,
    authorization: &str,
) -> (u16, Value) {
    let request = Request::post(uri)
        .header(CONTENT_TYPE, "application/json")
        .header("A2A-Version", "1.0")
        .header(AUTHORIZATION, authorization)
        .body(Body::from(
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string(),
        ))
        .unwrap();
    send(resources, request).await
}

async fn assert_refused_as(status: UserStatus, email: &str, code: &str, a2a_reason: &str) {
    let resources = common::create_test_server_resources().await.unwrap();
    let account = gated(&resources, email, status).await;
    for uri in ROUTES {
        let (http, body) = get(&resources, uri, &account.session).await;
        assert_eq!(
            http, 403,
            "GET {uri}: a {status:?} account authenticated and is refused with 403, not signed out: {body}"
        );
        assert_eq!(
            body["code"], code,
            "GET {uri}: the refusal names the account's state: {body}"
        );
    }

    let (http, body) = rpc(
        &resources,
        "/mcp",
        "tools/call",
        &json!({"name": "get_athlete", "arguments": {}}),
        &account.delegated,
    )
    .await;
    assert_eq!(
        http, 403,
        "POST /mcp: a {status:?} account's grant is refused with 403, not sent to re-authorize: {body}"
    );

    let (http, body) = rpc(
        &resources,
        "/a2a/jsonrpc",
        "GetExtendedAgentCard",
        &json!({}),
        &account.delegated,
    )
    .await;
    assert_eq!(
        http, 403,
        "POST /a2a/jsonrpc: a {status:?} account's grant is refused with 403: {body}"
    );
    assert_eq!(
        body["error"]["data"][0]["reason"], a2a_reason,
        "POST /a2a/jsonrpc: the refusal names the account's state: {body}"
    );
}

#[tokio::test]
#[serial]
async fn a_pending_account_is_refused_with_403_account_pending_everywhere() {
    assert_refused_as(
        UserStatus::Pending,
        "status-gate-pending@example.com",
        "AccountPending",
        "ACCOUNT_PENDING",
    )
    .await;
}

#[tokio::test]
#[serial]
async fn a_suspended_account_is_refused_with_403_account_suspended_everywhere() {
    assert_refused_as(
        UserStatus::Suspended,
        "status-gate-suspended@example.com",
        "AccountSuspended",
        "ACCOUNT_SUSPENDED",
    )
    .await;
}

#[tokio::test]
#[serial]
async fn a_dead_credential_is_still_a_401() {
    // The gate's pass-through is for an authenticated account only: a token
    // that does not verify still sends the client to sign in again.
    let resources = common::create_test_server_resources().await.unwrap();
    for uri in ROUTES {
        let (http, body) = get(&resources, uri, "Bearer not-a-jwt").await;
        assert_eq!(http, 401, "GET {uri}: a dead credential is a 401: {body}");
    }
}
