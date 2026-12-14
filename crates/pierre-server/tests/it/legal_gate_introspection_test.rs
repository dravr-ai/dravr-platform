// ABOUTME: The legal gate on introspection: a blocked account's delegated token reads active:false at /oauth2/introspect and /oauth2/token-validate
// ABOUTME: Status comes first: a pending or suspended account's token reads as it did before the gate (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The legal gate on introspection (stage 1)
//!
//! A resource server that introspects a token must read it as `/mcp` would
//! serve it: a delegated token whose active account has no legal acceptance
//! in force is `{"active": false}`, and the SDK's `/oauth2/token-validate`
//! calls it invalid. Once the person accepts, the same token is active again.
//! A pending or suspended account is refused for its status where it is
//! served, so introspection reads its token as it always did.

use crate::common;
use crate::helpers::axum_test::AxumTestRequest;
use crate::legal_gate::{connect, owing_athlete, Athlete};

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use base64::{engine::general_purpose, Engine as _};
use pierre_auth::oauth2_server::client_registration::ClientRegistrationManager;
use pierre_core::models::UserStatus;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_test_support::account::accept_current_terms;
use serde_json::{json, Value};
use uuid::Uuid;

/// A server naming one resource server allowed to introspect, and its
/// credentials.
struct Introspected {
    resources: Arc<ServerContext>,
    basic: String,
}

async fn introspected() -> Introspected {
    let introspector = format!("legal-gate-rs-{}", Uuid::new_v4().simple());
    let mut config = common::test_server_config();
    config.oauth2_server.introspection_clients = vec![introspector.clone()];
    let resources = common::create_test_server_resources_with_config(config)
        .await
        .unwrap();
    let secret = ClientRegistrationManager::new(resources.common.repos.oauth2_server.clone())
        .register_client_credentials_client(&introspector, "Resource server")
        .await
        .unwrap();
    let basic = general_purpose::STANDARD.encode(format!("{introspector}:{secret}"));
    Introspected { resources, basic }
}

fn app(resources: &Arc<ServerContext>) -> axum::Router {
    ProviderToolRouter::build_http_app(resources)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_663))))
}

/// What `/oauth2/introspect` and `/oauth2/token-validate` say of `token`.
async fn readings(world: &Introspected, token: &str) -> (Value, Value) {
    let introspection = AxumTestRequest::post("/oauth2/introspect")
        .header("authorization", &format!("Basic {}", world.basic))
        .form(&[("token", token), ("token_type_hint", "access_token")])
        .send(app(&world.resources))
        .await;
    assert_eq!(
        introspection.status(),
        200,
        "test setup: introspection answers: {}",
        introspection.body_text()
    );
    let validated = AxumTestRequest::post("/oauth2/token-validate")
        .header("authorization", &format!("Bearer {token}"))
        .json(&json!({}))
        .send(app(&world.resources))
        .await;
    assert_eq!(
        validated.status(),
        200,
        "test setup: token-validate answers: {}",
        validated.body_text()
    );
    (
        serde_json::from_str(&introspection.body_text()).unwrap(),
        serde_json::from_str(&validated.body_text()).unwrap(),
    )
}

async fn set_status(world: &Introspected, athlete: &Athlete, status: UserStatus) {
    world
        .resources
        .common
        .repos
        .users
        .update_status(athlete.user.id, status, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_blocked_accounts_delegated_token_is_inactive_until_it_accepts() {
    let world = introspected().await;
    let athlete = owing_athlete(&world.resources, "introspect-owing").await;
    let connection = connect(&world.resources, &athlete).await;

    let (introspection, validated) = readings(&world, &connection.access_token).await;
    assert_eq!(
        introspection,
        json!({"active": false, "health_inactive_cause": "unknown"}),
        "bug: a resource server must read the token as /mcp serves it: refused"
    );
    assert_eq!(
        validated["valid"], false,
        "bug: the SDK's check reads introspection: {validated}"
    );

    accept_current_terms(&world.resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let (introspection, validated) = readings(&world, &connection.access_token).await;
    assert_eq!(
        introspection["active"], true,
        "bug: the same token is active once the account accepted: {introspection}"
    );
    assert_eq!(
        validated,
        json!({"valid": true}),
        "bug: the same token validates once the account accepted: {validated}"
    );
}

#[tokio::test]
async fn a_pending_or_suspended_accounts_token_reads_by_its_grant_alone() {
    let world = introspected().await;
    for status in [UserStatus::Pending, UserStatus::Suspended] {
        let athlete = owing_athlete(&world.resources, "introspect-held").await;
        let connection = connect(&world.resources, &athlete).await;
        set_status(&world, &athlete, status).await;

        let (introspection, validated) = readings(&world, &connection.access_token).await;
        assert_eq!(
            introspection["active"], true,
            "bug: a {status:?} account's token is active by its grant alone, its status being refused where it is served: {introspection}"
        );
        assert_eq!(
            validated,
            json!({"valid": true}),
            "bug: a {status:?} account's token validates by its grant alone: {validated}"
        );
    }
}

/// An A2A client `athlete` registered and the `client_credentials` token it
/// holds, which acts as the athlete.
async fn a2a_client_token(world: &Introspected, athlete: &Athlete) -> String {
    let resources = &world.resources;
    let credentials = resources
        .a2a
        .a2a_client_manager
        .register_client(
            pierre_a2a::ClientRegistrationRequest {
                name: format!("introspect-cc-{}", athlete.user.id),
                description: "an agent acting for the athlete who registered it".into(),
                capabilities: vec!["fitness-data-analysis".into()],
                redirect_uris: vec![],
                contact_email: "cc@example.com".into(),
            },
            athlete.user.id,
        )
        .await
        .unwrap();
    resources
        .auth
        .auth_manager
        .generate_client_credentials_token(
            &resources.auth.jwks_manager,
            &credentials.client_id,
            &["fitness:read".to_owned()],
            None,
            None,
        )
        .unwrap()
}

#[tokio::test]
async fn an_a2a_client_token_of_a_blocked_owner_is_inactive_until_it_accepts() {
    // The client acts as its owner, and `/a2a` refuses it while the owner
    // owes the Terms: a resource server reads it the same way.
    let world = introspected().await;
    let athlete = owing_athlete(&world.resources, "introspect-cc-owing").await;
    let token = a2a_client_token(&world, &athlete).await;

    let (introspection, _) = readings(&world, &token).await;
    assert_eq!(
        introspection,
        json!({"active": false, "health_inactive_cause": "unknown"}),
        "bug: a resource server must read the client's token as /a2a serves it: refused"
    );

    accept_current_terms(&world.resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let (introspection, _) = readings(&world, &token).await;
    assert_eq!(
        introspection["active"], true,
        "bug: the same token is active once its owner accepted: {introspection}"
    );
}

#[tokio::test]
async fn an_a2a_client_token_of_a_pending_or_suspended_owner_reads_by_its_client_alone() {
    let world = introspected().await;
    for status in [UserStatus::Pending, UserStatus::Suspended] {
        let athlete = owing_athlete(&world.resources, "introspect-cc-held").await;
        let token = a2a_client_token(&world, &athlete).await;
        set_status(&world, &athlete, status).await;

        let (introspection, _) = readings(&world, &token).await;
        assert_eq!(
            introspection["active"], true,
            "bug: a {status:?} owner's client token reads as a delegated token of that account does: {introspection}"
        );
    }
}
