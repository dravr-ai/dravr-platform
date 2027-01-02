// ABOUTME: An admin approving a `pierre-cli auth login` on its page, as a browser does: code typed, login reviewed, passkey confirmed
// ABOUTME: Runs the server's own HTTP composition, its CSRF layer included, with webauthn-rs's software authenticator
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Every binary that loads `helpers` compiles this; only the device-login suites call it.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use pierre_auth::passkeys::RequestChallengeResponse;
use pierre_core::models::User;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use url::Url;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_authenticator_rs::WebauthnAuthenticator;

use super::axum_test::{AxumTestRequest, AxumTestResponse};
use super::consent_form::hidden_field;
use super::passkey::{PasskeyProof, PASSKEY_ORIGIN};

/// The server's own HTTP composition, its requests from 127.0.0.1.
pub(crate) fn app(resources: &Arc<ServerContext>) -> Router {
    ProviderToolRouter::build_http_app(resources)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_223))))
}

/// The session the hosted sign-in leaves for `user`, as a cookie header.
pub(crate) fn hosted_session(resources: &ServerContext, user: &User) -> String {
    let session = resources
        .auth
        .auth_manager
        .generate_authorization_session_token(user, &resources.auth.jwks_manager, None)
        .unwrap();
    format!("pierre_session={session}")
}

/// The page's first form: type `user_code`, and read the review it answers.
pub(crate) async fn review(
    resources: &Arc<ServerContext>,
    (cookie, user): (&str, &User),
    user_code: &str,
) -> AxumTestResponse {
    let csrf = resources.auth.csrf_manager.generate_token(user.id).unwrap();
    AxumTestRequest::post("/admin/device/review")
        .header("cookie", cookie)
        .form(&[("csrf_token", csrf.as_str()), ("user_code", user_code)])
        .send(app(resources))
        .await
}

/// What the page's script does on Approve: ask for a challenge bound to
/// `user_code`, and have `authenticator` answer it.
pub(crate) async fn device_proof(
    resources: &Arc<ServerContext>,
    (cookie, user): (&str, &User),
    user_code: &str,
    authenticator: &mut SoftPasskey,
) -> PasskeyProof {
    let csrf = resources.auth.csrf_manager.generate_token(user.id).unwrap();
    let options = AxumTestRequest::post("/admin/device/approval/options")
        .header("cookie", cookie)
        .header("x-csrf-token", &csrf)
        .json(&json!({ "user_code": user_code }))
        .send(app(resources))
        .await;
    assert_eq!(
        options.status(),
        200,
        "the approval options answer: {}",
        options.body_text()
    );
    let challenge: Value = options.json();
    let request: RequestChallengeResponse =
        serde_json::from_value(challenge["options"].clone()).unwrap();
    let response = authenticator
        .do_authentication(Url::parse(PASSKEY_ORIGIN).unwrap(), request)
        .expect("the soft passkey answers the assertion");
    PasskeyProof {
        ceremony_id: challenge["ceremony_id"].as_str().unwrap().to_owned(),
        response: serde_json::to_string(&response).unwrap(),
    }
}

/// Post the decision form `review_page` shows, with `proof` when Approve
/// was confirmed.
pub(crate) async fn decide(
    resources: &Arc<ServerContext>,
    cookie: &str,
    review_page: &str,
    decision: &str,
    proof: Option<&PasskeyProof>,
) -> AxumTestResponse {
    let hidden = |name: &str| {
        hidden_field(review_page, name)
            .unwrap_or_else(|| panic!("the review carries {name}: {review_page}"))
    };
    let mut form = vec![
        ("csrf_token", hidden("csrf_token")),
        ("user_code", hidden("user_code")),
        ("decision", decision.to_owned()),
    ];
    form.extend(proof.iter().flat_map(|proof| proof.fields()));
    AxumTestRequest::post("/admin/device/approve-web")
        .header("cookie", cookie)
        .form(&form)
        .send(app(resources))
        .await
}

/// The whole approval of `user_code` by `admin`, confirmed by
/// `authenticator`: the page the decision answers.
pub(crate) async fn approve(
    resources: &Arc<ServerContext>,
    admin: &User,
    user_code: &str,
    authenticator: &mut SoftPasskey,
) -> AxumTestResponse {
    let cookie = hosted_session(resources, admin);
    let reviewed = review(resources, (&cookie, admin), user_code).await;
    if reviewed.status() != 200 {
        return reviewed;
    }
    let page = reviewed.text();
    let proof = device_proof(resources, (&cookie, admin), user_code, authenticator).await;
    decide(resources, &cookie, &page, "approve", Some(&proof)).await
}
