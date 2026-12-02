// ABOUTME: The deployment's own Overpass instance (OVERPASS_SELF_HOSTED_*) reaches the tool runtime route discovery reads
// ABOUTME: Builds a context per configuration and pins the origin and the identity-token audience it hands discover_routes
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! `discover_routes` builds its Overpass walk from `ToolRuntime::own_overpass`
//! (carnet#1940). These tests build a server context from a configuration
//! naming the instance and read back what the walk would be handed. Nothing is
//! queried: a context's test configuration always names a refused
//! `overpass_api_base`, which outranks the own instance.

use crate::common;

use pierre_tool_runtime::runtime::ToolRuntime;

/// A loopback origin: the context only holds it, nothing dials it.
const OWN_ORIGIN: &str = "http://127.0.0.1:9";

#[tokio::test]
async fn a_configured_own_instance_reaches_the_runtime_with_its_audience() {
    let mut config = common::test_server_config();
    let services = &mut config.external_services;
    services.overpass_self_hosted_url = Some(OWN_ORIGIN.to_owned());
    services.overpass_self_hosted_audience = Some("dravr-overpass-test".to_owned());
    let resources = common::create_test_server_resources_with_config(config)
        .await
        .expect("test server resources");

    let own = resources
        .own_overpass()
        .expect("bug: a configured OVERPASS_SELF_HOSTED_URL built no own instance");
    assert_eq!(
        own.origin, OWN_ORIGIN,
        "bug: the own instance is not the configured origin"
    );
    assert_eq!(
        own.id_tokens.as_ref().map(|source| source.audience()),
        Some("dravr-overpass-test"),
        "bug: the identity tokens are not addressed to the configured audience"
    );
}

#[tokio::test]
async fn an_own_instance_without_an_audience_sends_no_token() {
    let mut config = common::test_server_config();
    config.external_services.overpass_self_hosted_url = Some(OWN_ORIGIN.to_owned());
    let resources = common::create_test_server_resources_with_config(config)
        .await
        .expect("test server resources");

    let own = resources
        .own_overpass()
        .expect("bug: a configured OVERPASS_SELF_HOSTED_URL built no own instance");
    assert!(
        own.id_tokens.is_none(),
        "bug: an instance with no audience was given an identity-token source"
    );
}

#[tokio::test]
async fn no_own_instance_is_configured_by_default() {
    let resources = common::create_test_server_resources_with_config(common::test_server_config())
        .await
        .expect("test server resources");

    assert!(
        resources.own_overpass().is_none(),
        "bug: a configuration naming no OVERPASS_SELF_HOSTED_URL built an own instance"
    );
}
