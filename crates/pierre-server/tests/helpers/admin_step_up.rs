// ABOUTME: An admin confirming a console action with a passkey, as the web app does: the options POST, then the action's body with the proof
// ABOUTME: Runs the server's own HTTP composition, with webauthn-rs's software authenticator

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Every binary that loads `helpers` compiles this; only the admin console suites call it.
#![allow(dead_code)]

use std::sync::Arc;

use pierre_auth::passkeys::RequestChallengeResponse;
use pierre_core::models::User;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use url::Url;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_authenticator_rs::WebauthnAuthenticator;

use super::axum_test::{AxumTestRequest, AxumTestResponse};
use super::device_approval::app;
use super::passkey::{enrol_passkey, passkeys_on, PASSKEY_ORIGIN};
use crate::common;

/// A server with passkeys on, which the gated console actions take.
pub(crate) async fn server_with_passkeys() -> Arc<ServerContext> {
    common::init_server_config();
    common::init_test_http_clients();
    common::create_test_server_resources_with_config(passkeys_on(common::test_server_config()))
        .await
        .unwrap()
}

/// What `POST /api/admin/step-up/options` answers the session `bearer` for
/// `action`.
pub(crate) async fn step_up_options(
    resources: &Arc<ServerContext>,
    bearer: &str,
    action: &Value,
) -> AxumTestResponse {
    AxumTestRequest::post("/api/admin/step-up/options")
        .header("authorization", bearer)
        .json(action)
        .send(app(resources))
        .await
}

/// The proof `authenticator` gives the session `bearer` for `action`, as the
/// action's body carries it under `passkey`.
pub(crate) async fn proof_for(
    resources: &Arc<ServerContext>,
    bearer: &str,
    action: &Value,
    authenticator: &mut SoftPasskey,
) -> Value {
    let options = step_up_options(resources, bearer, action).await;
    assert_eq!(
        options.status(),
        200,
        "the step-up options answer: {}",
        options.body_text()
    );
    assert_eq!(
        options.header("cache-control"),
        Some("no-store"),
        "bug: the step-up challenge may be cached"
    );
    let challenge: Value = options.json();
    let request: RequestChallengeResponse =
        serde_json::from_value(challenge["options"].clone()).unwrap();
    let response = authenticator
        .do_authentication(Url::parse(PASSKEY_ORIGIN).unwrap(), request)
        .expect("the soft passkey answers the assertion");
    json!({
        "ceremony_id": challenge["ceremony_id"],
        "response": serde_json::to_value(&response).unwrap(),
    })
}

/// The account whose session `bearer` is.
async fn signed_in(resources: &Arc<ServerContext>, bearer: &str) -> User {
    let session = resources
        .auth
        .auth_middleware
        .authenticate_request(Some(bearer))
        .await
        .expect("the admin's session authenticates");
    resources
        .common
        .repos
        .users
        .get_global(session.user_id)
        .await
        .unwrap()
        .expect("the signed-in admin exists")
}

/// `body`, confirmed for `action` by the admin whose session `bearer` is,
/// with a passkey of theirs enrolled here and past its hold.
pub(crate) async fn confirmed(
    resources: &Arc<ServerContext>,
    bearer: &str,
    action: &Value,
    mut body: Value,
) -> Value {
    let admin = signed_in(resources, bearer).await;
    let mut passkey = enrol_passkey(resources, &admin).await;
    body["passkey"] = proof_for(resources, bearer, action, &mut passkey).await;
    body
}
