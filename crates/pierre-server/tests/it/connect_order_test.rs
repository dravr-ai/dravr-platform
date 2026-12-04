// ABOUTME: The admin's connect order: sign-in first by default for every provider, OAuth first as the kill switch
// ABOUTME: Pins the card and the reconnect reading the one order, the order each sign-in card carries, and the super-admin route

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Connect order (carnet#1472, carnet#1494, carnet#1617).
//
// This `//!` precedes the module-level `#![cfg]` so the docs survive a build
// without the features.
//
// By default (sign-in first) a new connection of every provider with a
// sign-in signs in with usr/pwd, whatever the seats, and every sign-in card
// tells the client its order; a failed sign-in offers the sign-in extension,
// then the OAuth. A row still holding the retired extension-first order reads
// as sign-in first. Flipped to the OAuth first, a new connection
// goes through the provider's OAuth while a seat is free — the kill switch —
// and a reconnect still signs in: every surface reads one order. The order is
// flipped through `PUT /admin/settings/connect-order`, super-admin only.
#![cfg(all(feature = "provider-garmin", feature = "health-sync"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::garmin_sign_in_test::{
    athlete, calls_matching, hold_session, server, sign_in, spawn_switchable_session_reader,
    SessionReaderSwitch, LIVE_SESSION,
};
use crate::helpers::axum_test::AxumTestRequest;

use std::sync::Arc;

use axum::http::StatusCode;
use axum::Router;
use dravr_tronc::dates::Timestamp;
use pierre_auth::connect_order::{connect_order, set_connect_order, ConnectOrder};
use pierre_config::environment::ServerConfig;
use pierre_core::admin::models::{AdminPermission, CreateAdminTokenRequest};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_mcp_server::constants::system_config::STARTER_MONTHLY_LIMIT;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_admin::{AdminApiContext, AdminApiContextInit, AdminRoutes};
use pierre_routes_auth::AuthRoutes;
use secrecy::ExposeSecret;
use serde_json::{json, Value};

/// A config whose Garmin client holds `cap` seats, with `reader` as the
/// usr/pwd sign-in service.
fn config_with_cap(reader: &str, cap: u32) -> ServerConfig {
    let mut config = common::test_server_config_with_sciotte(reader);
    config.oauth.garmin_seat_cap = Some(cap);
    config
}

/// Put `provider`'s OAuth first, as `pierre-cli settings connect-order` does.
async fn oauth_first(resources: &Arc<ServerContext>, provider: &str) {
    set_connect_order(
        resources.common.repos.system_settings.as_ref(),
        provider,
        ConnectOrder::OAuthFirst,
    )
    .await
    .unwrap();
}

/// The `provider` card `GET /api/providers` serves the bearer of `token`.
async fn card(resources: &Arc<ServerContext>, token: &str, provider: &str) -> Value {
    let resp = AxumTestRequest::get("/api/providers")
        .header("authorization", &format!("Bearer {token}"))
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    let body: Value = serde_json::from_str(&resp.text()).unwrap();
    body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["provider"] == provider)
        .unwrap_or_else(|| panic!("the {provider} card is served: {body}"))
        .clone()
}

/// The Garmin card `GET /api/providers` serves the bearer of `token`.
async fn garmin_card(resources: &Arc<ServerContext>, token: &str) -> Value {
    card(resources, token, oauth_providers::SCIOTTE_GARMIN).await
}

/// With seats free and the default order, a new athlete's card recommends
/// the sign-in and their usr/pwd sign-in goes through; flipped to the OAuth
/// first, the same card recommends Garmin's OAuth.
#[tokio::test]
async fn the_default_order_takes_a_new_usr_pwd_sign_in_with_seats_free() {
    let (reader, calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server(config_with_cap(&reader, 5)).await;
    let (_user_id, _user, _tenant, token) = athlete(&resources).await;

    let card = garmin_card(&resources, &token).await;
    assert_eq!(
        card["recommended_backend"], "mirror",
        "bug: by default a new connection is sent to the OAuth: {card}"
    );
    assert_eq!(card["seats_left"], 5, "the seats are still counted: {card}");

    let (status, body) = sign_in(&resources, &token).await;
    assert_eq!(
        status, 200,
        "bug: the default order refused the sign-in: {body}"
    );
    assert_eq!(
        body["status"], "connected",
        "bug: the sign-in did not connect: {body}"
    );
    assert_eq!(
        calls_matching(&calls, "login").len(),
        1,
        "bug: the sign-in never reached the sign-in service, or reached it twice"
    );

    oauth_first(&resources, oauth_providers::GARMIN).await;
    let (_other, _user, _tenant, other_token) = athlete(&resources).await;
    assert_eq!(
        garmin_card(&resources, &other_token).await["recommended_backend"],
        "oauth",
        "bug: the kill switch left new connections on the sign-in"
    );
}

/// Strava flipped to the OAuth first sends a new athlete's Strava card to the
/// OAuth with seats to spare, and leaves the Garmin card on its sign-in.
#[tokio::test]
async fn an_oauth_first_strava_order_sends_only_the_strava_card_to_the_oauth() {
    let (reader, _calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server(config_with_cap(&reader, 5)).await;
    let (_user_id, _user, _tenant, token) = athlete(&resources).await;
    let strava = card(&resources, &token, oauth_providers::SCIOTTE).await;
    assert_eq!(
        strava["recommended_backend"], "mirror",
        "precondition: by default a new Strava connection signs in: {strava}"
    );

    oauth_first(&resources, oauth_providers::STRAVA).await;
    let strava = card(&resources, &token, oauth_providers::SCIOTTE).await;
    assert_eq!(
        strava["recommended_backend"], "oauth",
        "bug: the OAuth-first Strava order still sends a new connection to the sign-in: {strava}"
    );
    assert_eq!(
        garmin_card(&resources, &token).await["recommended_backend"],
        "mirror",
        "bug: Strava's order moved the Garmin card"
    );
}

/// A dead session's card recommends its sign-in under every order, though
/// seats are free: the order decides new connections only.
#[tokio::test]
async fn a_reconnect_signs_in_under_every_order() {
    let (reader, _calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server(config_with_cap(&reader, 5)).await;
    let (user_id, _user, tenant, token) = athlete(&resources).await;
    hold_session(&resources, user_id, tenant, LIVE_SESSION).await;
    resources
        .common
        .repos
        .provider_connections
        .mark_needs_reauth(
            user_id,
            tenant,
            oauth_providers::SCIOTTE_GARMIN,
            Some("session_expired"),
            Timestamp::now(),
        )
        .await
        .unwrap();

    // No order stored: the default.
    let card = garmin_card(&resources, &token).await;
    assert_eq!(card["needs_reauth"], true, "precondition: {card}");
    assert_eq!(
        card["recommended_backend"], "mirror",
        "bug: under the unset order a reconnect is sent to the OAuth: {card}"
    );

    for order in [ConnectOrder::SignInFirst, ConnectOrder::OAuthFirst] {
        set_connect_order(
            resources.common.repos.system_settings.as_ref(),
            oauth_providers::GARMIN,
            order,
        )
        .await
        .unwrap();
        let card = garmin_card(&resources, &token).await;
        assert_eq!(card["needs_reauth"], true, "precondition: {card}");
        assert_eq!(
            card["recommended_backend"], "mirror",
            "bug: under {order:?} a reconnect is sent to the OAuth: {card}"
        );
    }
}

// ---------------------------------------------------------------------------
// The admin route
// ---------------------------------------------------------------------------

fn admin_api(resources: &Arc<ServerContext>) -> Router {
    AdminRoutes::routes(AdminApiContext::new(AdminApiContextInit {
        database: resources.agent.database.clone(),
        repos: resources.common.repos.clone(),
        jwt_secret: resources.auth.admin_jwt_secret.to_string(),
        auth_manager: resources.auth.auth_manager.clone(),
        jwks_manager: resources.auth.jwks_manager.clone(),
        admin_api_key_monthly_limit: STARTER_MONTHLY_LIMIT,
        harness_config_registry: resources.fitness.harness_config_registry.clone(),
        guardian_config_registry: resources.fitness.guardian_config_registry.clone(),
        prompt_registry: resources.mcp.prompt_registry.clone(),
        tool_description_registry: resources.mcp.tool_description_registry.clone(),
        evidence_registry: resources.mcp.evidence_registry.clone(),
        messaging_strings_registry: resources.mcp.messaging_strings_registry.clone(),
        cageux_config_registry: resources.fitness.cageux_config_registry.clone(),
        persona_contract_registry: resources.fitness.persona_contract_registry.clone(),
        training_catalogue_registry: resources.mcp.training_catalogue_registry.clone(),
        contremaitre_config: None,
        app_behavior: resources.common.config.app_behavior.clone(),
    }))
}

async fn admin_bearer(resources: &Arc<ServerContext>, super_admin: bool) -> String {
    let token = resources
        .common
        .repos
        .admin
        .create_token(
            &CreateAdminTokenRequest {
                service_name: "connect-order".to_owned(),
                service_description: None,
                permissions: Some(vec![AdminPermission::ManageUsers]),
                expires_in_days: Some(1),
                is_super_admin: super_admin,
                tenant_id: None,
                operator_user_id: None,
            },
            resources.auth.admin_jwt_secret.as_ref(),
            &resources.auth.jwks_manager,
        )
        .await
        .unwrap();
    format!("Bearer {}", token.jwt_token.expose_secret())
}

/// An admin reads every provider's order, flips Strava's, and reads it
/// back; the store holds what the route said.
#[tokio::test]
async fn a_super_admin_flips_one_providers_order_and_reads_every_order_back() {
    let resources = common::create_test_server_resources().await.unwrap();
    let bearer = admin_bearer(&resources, true).await;

    let shown: Value = AxumTestRequest::get("/admin/settings/connect-order")
        .header("authorization", &bearer)
        .send(admin_api(&resources))
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(
        shown["data"]["orders"],
        json!({
            "coros": "sign_in_first",
            "garmin": "sign_in_first",
            "strava": "sign_in_first",
            "trainingpeaks": "sign_in_first",
        }),
        "bug: an unset order reads other than the sign-in first, or a provider has none: {shown}"
    );
    assert_eq!(
        shown["data"]["sign_in_only"],
        json!(["trainingpeaks", "coros"]),
        "bug: the providers with no OAuth are not marked for the admin to gray out: {shown}"
    );

    let set: Value = AxumTestRequest::put("/admin/settings/connect-order")
        .header("authorization", &bearer)
        .json(&json!({ "provider": "strava", "order": "oauth_first" }))
        .send(admin_api(&resources))
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(
        set["data"]["orders"],
        json!({
            "coros": "sign_in_first",
            "garmin": "sign_in_first",
            "strava": "oauth_first",
            "trainingpeaks": "sign_in_first",
        }),
        "bug: the flip reads back wrong, or touched another provider: {set}"
    );
    assert_eq!(
        connect_order(
            resources.common.repos.system_settings.as_ref(),
            oauth_providers::STRAVA
        )
        .await,
        ConnectOrder::OAuthFirst,
        "bug: the route reported a flip the store does not hold"
    );
}

/// The route takes each of the two orders, and the store holds what it
/// said.
#[tokio::test]
async fn a_super_admin_sets_each_order() {
    let resources = common::create_test_server_resources().await.unwrap();
    let bearer = admin_bearer(&resources, true).await;

    for order in [ConnectOrder::OAuthFirst, ConnectOrder::SignInFirst] {
        let set: Value = AxumTestRequest::put("/admin/settings/connect-order")
            .header("authorization", &bearer)
            .json(&json!({ "provider": "garmin", "order": order.as_str() }))
            .send(admin_api(&resources))
            .await
            .assert_status(StatusCode::OK)
            .json();
        assert_eq!(
            set["data"]["orders"]["garmin"],
            order.as_str(),
            "bug: the route refused or misread {order:?}: {set}"
        );
        assert_eq!(
            connect_order(
                resources.common.repos.system_settings.as_ref(),
                oauth_providers::GARMIN
            )
            .await,
            order,
            "bug: the route reported {order:?} the store does not hold"
        );
    }
}

/// The route refuses a token without super-admin, an unknown provider, an
/// unknown order, a provider with no OAuth (its order changes nothing) and
/// the retired extension-first order, and writes nothing for any of them.
#[tokio::test]
async fn the_route_refuses_a_plain_admin_and_unknown_values() {
    let resources = common::create_test_server_resources().await.unwrap();
    let plain = admin_bearer(&resources, false).await;
    let root = admin_bearer(&resources, true).await;
    let put = |bearer: String, body: Value| {
        let resources = resources.clone();
        async move {
            AxumTestRequest::put("/admin/settings/connect-order")
                .header("authorization", &bearer)
                .json(&body)
                .send(admin_api(&resources))
                .await
                .status()
        }
    };

    assert_eq!(
        put(
            plain,
            json!({ "provider": "garmin", "order": "oauth_first" })
        )
        .await,
        403,
        "bug: a plain admin flipped the connect order"
    );
    assert_eq!(
        put(
            root.clone(),
            json!({ "provider": "whoop", "order": "oauth_first" })
        )
        .await,
        400,
        "bug: a provider with no order was accepted"
    );
    assert_eq!(
        put(
            root.clone(),
            json!({ "provider": "garmin", "order": "sciotte_first" })
        )
        .await,
        400,
        "bug: an unknown order was accepted"
    );
    for provider in ["trainingpeaks", "coros"] {
        let fixed = AxumTestRequest::put("/admin/settings/connect-order")
            .header("authorization", &root)
            .json(&json!({ "provider": provider, "order": "oauth_first" }))
            .send(admin_api(&resources))
            .await;
        let (status, refusal) = (fixed.status(), fixed.text());
        assert_eq!(
            status, 400,
            "bug: {provider}, which has no OAuth, had its order set"
        );
        assert!(
            refusal.contains("no OAuth"),
            "bug: the refusal does not say {provider} has no OAuth: {refusal}"
        );
        assert_eq!(
            resources
                .common
                .repos
                .system_settings
                .get_setting(&format!("connect_order_{provider}"))
                .await
                .unwrap()
                .map(|row| row.value),
            None,
            "bug: a refused {provider} order was written"
        );
    }
    let retired = AxumTestRequest::put("/admin/settings/connect-order")
        .header("authorization", &root)
        .json(&json!({ "provider": "garmin", "order": "extension_first" }))
        .send(admin_api(&resources))
        .await;
    let (status, refusal) = (retired.status(), retired.text());
    assert_eq!(
        status, 400,
        "bug: the retired extension-first order was accepted"
    );
    assert!(
        refusal.contains("retired"),
        "bug: the refusal does not say the order is retired: {refusal}"
    );
    assert_eq!(
        resources
            .common
            .repos
            .system_settings
            .get_setting("connect_order_garmin")
            .await
            .unwrap()
            .map(|row| row.value),
        None,
        "bug: a refused request wrote the order"
    );
}

/// A row an admin stored under the retired extension-first order before
/// carnet#1617 reads as sign-in first, on the card and on the admin's read,
/// and is never rewritten by the read.
#[tokio::test]
async fn a_stored_extension_first_row_reads_as_sign_in_first_everywhere() {
    let (reader, _calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server(config_with_cap(&reader, 5)).await;
    let (_user_id, _user, _tenant, token) = athlete(&resources).await;
    let settings = resources.common.repos.system_settings.as_ref();
    // Pinned as a literal: the form an older build wrote to the row.
    settings
        .set_setting("connect_order_garmin", "extension_first")
        .await
        .unwrap();

    let card = garmin_card(&resources, &token).await;
    assert_eq!(
        card["recommended_backend"], "mirror",
        "bug: a retired extension-first row sends a new connection to the OAuth: {card}"
    );

    let bearer = admin_bearer(&resources, true).await;
    let shown: Value = AxumTestRequest::get("/admin/settings/connect-order")
        .header("authorization", &bearer)
        .send(admin_api(&resources))
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(
        shown["data"]["orders"]["garmin"], "sign_in_first",
        "bug: the admin reads a retired extension-first row as another order: {shown}"
    );
    assert_eq!(
        settings
            .get_setting("connect_order_garmin")
            .await
            .unwrap()
            .map(|row| row.value),
        Some("extension_first".to_owned()),
        "bug: a read rewrote the stored row"
    );
}
