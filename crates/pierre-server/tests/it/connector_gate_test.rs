// ABOUTME: A connector's own tool call names the caller's plan, the tool gate it would hit, the client, write and reach
// ABOUTME: Dravr's own surfaces name none of it, and the analytics sink forwards every field unchanged to PostHog

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#1062: which gates a plan sells is to be decided from the calls
//! outside clients make, so `messaging.tool_executed` — the per-call event
//! that reaches `PostHog` — carries, for a call an MCP client or an A2A agent
//! made itself, the caller's own tier (`plan_tier`), the tool-call gate that
//! tier would hold the call to (`gate`), the verified client (`client`),
//! whether the call counts as a write (`writes`), and how far back the rows
//! it served reach (`history_reach`, pinned over a real history by
//! `connector_history_reach_test`).
//!
//! The account under test is on the free plan while billing is closed, so it
//! is actually held to the paid tiers' tool cap: its own plan's gate differs
//! from the one it lives under, which is what the record must report.

use std::sync::Arc;

use dravr_tronc::notify::AnalyticsProvider;
use pierre_core::models::{TenantId, STARTER};
use pierre_core::permissions::impersonation::{CallerCredential, CredentialKind};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_mcp_server::analytics_sink::PierreAnalyticsProvider;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::usage_counter::increment_counter;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalResponse, UniversalToolExecutor};
use pierre_tool_runtime::support_session::CALLER_CREDENTIAL;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common;
use crate::helpers::notify_capture::{capture_notify, named, CapturedEvents, NotifyEvent};

/// Answers from the platform's own library, so it succeeds on a bare account
/// with no provider connected, on every transport.
const LIBRARY_TOOL: &str = "list_yoga_poses";

/// A write: it stores a goal on the athlete's own account, no provider
/// needed.
const WRITE_TOOL: &str = "set_goal";

/// The OAuth client the athlete connected.
const CLIENT_ID: &str = "connector-gate-client";

/// The event every dispatch reports.
const TOOL_EXECUTED: &str = "messaging.tool_executed";

/// The fields a connector call adds to [`TOOL_EXECUTED`].
const CONNECTOR_FIELDS: [&str; 5] = ["plan_tier", "gate", "client", "writes", "history_reach"];

/// A free-plan athlete on a fresh server, where billing is closed.
struct Athlete {
    res: Arc<ServerContext>,
    id: Uuid,
    tenant: TenantId,
}

async fn athlete() -> Athlete {
    common::init_server_config();
    common::init_test_http_clients();
    let res = common::create_test_server_resources().await.unwrap();
    let email = format!("connector-gate-{}@example.com", Uuid::new_v4());
    let (id, _user, tenant) =
        common::create_test_user_with_plan(&res.agent.database, &email, "starter")
            .await
            .unwrap();
    Athlete { res, id, tenant }
}

/// Bring the athlete's `daily_tool_calls` up by `count`.
async fn spend_tool_calls(athlete: &Athlete, count: i64) {
    increment_counter(
        athlete.res.common.repos.usage_counters.as_ref(),
        &athlete.tenant.to_string(),
        &athlete.id.to_string(),
        "daily_tool_calls",
        count,
    )
    .await
    .unwrap();
}

/// The credential an OAuth client's access token carries at the `/mcp` door.
fn oauth_client() -> CallerCredential {
    CallerCredential {
        kind: CredentialKind::OAuthGrant,
        client_id: Some(CLIENT_ID.to_owned()),
        binding: None,
        package_grant_id: None,
    }
}

/// The athlete's call of `tool` with `parameters` through `executor`.
async fn call_tool(
    athlete: &Athlete,
    executor: &UniversalToolExecutor,
    tool: &str,
    parameters: Value,
) -> UniversalResponse {
    let response = executor
        .execute_tool(UniversalRequest {
            tool_name: tool.to_owned(),
            parameters,
            user_id: athlete.id.to_string(),
            protocol: "test".to_owned(),
            tenant_id: Some(athlete.tenant.to_string()),
        })
        .await
        .unwrap_or_else(|e| panic!("{tool} raised: {e}"));
    assert!(
        response.success,
        "test setup bug: {tool} must answer: {:?}",
        response.error
    );
    response
}

/// The athlete's call of [`LIBRARY_TOOL`] through `executor`.
async fn call(athlete: &Athlete, executor: &UniversalToolExecutor) -> UniversalResponse {
    call_tool(athlete, executor, LIBRARY_TOOL, json!({})).await
}

/// The athlete's own call of `tool` over `transport`, as an outside client
/// makes one: the executor is built inside the client's credential scope and
/// binds that the caller writes its own reply, as the `/mcp` and A2A doors
/// build theirs.
async fn connector_call_of(
    athlete: &Athlete,
    transport: Transport,
    tool: &str,
    parameters: Value,
) -> UniversalResponse {
    CALLER_CREDENTIAL
        .scope(Some(oauth_client()), async {
            let executor = UniversalToolExecutor::new(athlete.res.clone())
                .with_scopes(OAuthScope::self_grant())
                .with_transport(transport)
                .with_caller_writing_reply();
            call_tool(athlete, &executor, tool, parameters).await
        })
        .await
}

/// The athlete's own call of [`LIBRARY_TOOL`] over `transport`.
async fn connector_call(athlete: &Athlete, transport: Transport) -> UniversalResponse {
    connector_call_of(athlete, transport, LIBRARY_TOOL, json!({})).await
}

/// The athlete's call from a chat turn in the web app.
async fn in_app_call(athlete: &Athlete) -> UniversalResponse {
    let executor = UniversalToolExecutor::new(athlete.res.clone())
        .with_scopes(OAuthScope::self_grant())
        .with_transport(Transport::WebApp)
        .with_turn_token(Uuid::new_v4().to_string());
    call(athlete, &executor).await
}

/// The last [`TOOL_EXECUTED`] captured.
fn last_executed(events: &CapturedEvents) -> NotifyEvent {
    named(events, TOOL_EXECUTED)
        .pop()
        .unwrap_or_else(|| panic!("bug: no {TOOL_EXECUTED} was reported"))
}

/// The free plan's daily tool burst: 25 calls with a 1.5x burst.
const fn starter_burst() -> i64 {
    STARTER.daily_tool_calls * 3 / 2
}

#[tokio::test]
async fn a_connector_call_names_the_gate_its_own_plan_would_hit() {
    for transport in [Transport::McpHttp, Transport::A2a] {
        let athlete = athlete().await;
        // One call below the free plan's burst: its own plan still lets the
        // next call through.
        spend_tool_calls(&athlete, starter_burst() - 1).await;
        let (events, _guard) = capture_notify();

        connector_call(&athlete, transport).await;
        let first = last_executed(&events);
        for (field, expected) in [
            ("plan_tier", "starter"),
            ("gate", "none"),
            ("client", CLIENT_ID),
        ] {
            assert_eq!(
                first.fields.get(field).map(String::as_str),
                Some(expected),
                "bug: over {transport:?} the call one below the burst names {field}: {first:?}"
            );
        }

        // That call was charged after its gate was read: the next one meets
        // the free plan's burst, though billing is closed and the account is
        // held to the paid tiers' cap, which serves it.
        connector_call(&athlete, transport).await;
        let second = last_executed(&events);
        assert_eq!(
            second.fields.get("gate").map(String::as_str),
            Some("daily_tool_calls"),
            "bug: over {transport:?} the call at the free plan's burst names its daily gate: \
             {second:?}"
        );
        assert_eq!(
            second.fields.get("plan_tier").map(String::as_str),
            Some("starter"),
            "bug: the gate is the account's own plan's, not the cap it is held to: {second:?}"
        );
    }
}

#[tokio::test]
async fn an_in_app_tool_call_names_no_gate() {
    let athlete = athlete().await;
    let (events, _guard) = capture_notify();

    in_app_call(&athlete).await;
    let executed = last_executed(&events);
    assert_eq!(
        executed.fields.get("tool_name").map(String::as_str),
        Some(LIBRARY_TOOL),
        "test setup bug: the event is the in-app call's: {executed:?}"
    );
    for field in CONNECTOR_FIELDS {
        assert!(
            !executed.fields.contains_key(field),
            "bug: a call from Dravr's own surface names no {field}: {executed:?}"
        );
    }
}

#[tokio::test]
async fn the_plan_tier_reaches_the_analytics_properties_unchanged() {
    let athlete = athlete().await;
    let (events, _guard) = capture_notify();
    connector_call(&athlete, Transport::McpHttp).await;
    let executed = last_executed(&events);

    let capture = PierreAnalyticsProvider
        .capture_for(TOOL_EXECUTED, &executed.fields)
        .unwrap_or_else(|| panic!("bug: {TOOL_EXECUTED} must reach PostHog: {executed:?}"));
    let properties = capture
        .properties
        .as_object()
        .expect("the sink builds an object");
    for (field, expected) in [
        ("plan_tier", "starter"),
        ("gate", "none"),
        ("client", CLIENT_ID),
        ("history_reach", "none"),
        // The sink's own label, which is why the plan is not sent as `tier`.
        ("tier", "operational"),
    ] {
        assert_eq!(
            properties.get(field).and_then(Value::as_str),
            Some(expected),
            "bug: PostHog must read {field} as the record named it: {properties:?}"
        );
    }
    assert_eq!(
        properties.get("writes"),
        Some(&Value::Bool(false)),
        "bug: PostHog must read writes as a boolean it can filter on: {properties:?}"
    );
}

#[tokio::test]
async fn a_connector_write_is_named_a_write_on_mcp_and_a2a() {
    for transport in [Transport::McpHttp, Transport::A2a] {
        let athlete = athlete().await;
        let (events, _guard) = capture_notify();

        connector_call_of(
            &athlete,
            transport,
            WRITE_TOOL,
            json!({"goal_type": "distance", "target_value": 40, "timeframe": "week"}),
        )
        .await;
        let wrote = last_executed(&events);
        assert_eq!(
            wrote.fields.get("tool_name").map(String::as_str),
            Some(WRITE_TOOL),
            "test setup bug: the event is the write's: {wrote:?}"
        );
        assert_eq!(
            wrote.fields.get("writes").map(String::as_str),
            Some("true"),
            "bug: over {transport:?} a goal stored for the athlete is a write: {wrote:?}"
        );

        connector_call(&athlete, transport).await;
        let read = last_executed(&events);
        assert_eq!(
            read.fields.get("tool_name").map(String::as_str),
            Some(LIBRARY_TOOL),
            "test setup bug: the event is the library read's: {read:?}"
        );
        assert_eq!(
            read.fields.get("writes").map(String::as_str),
            Some("false"),
            "bug: over {transport:?} a library read is no write: {read:?}"
        );
    }
}

#[tokio::test]
async fn a_library_call_reaches_no_history() {
    for transport in [Transport::McpHttp, Transport::A2a] {
        let athlete = athlete().await;
        let (events, _guard) = capture_notify();

        connector_call(&athlete, transport).await;
        let executed = last_executed(&events);
        assert_eq!(
            executed.fields.get("history_reach").map(String::as_str),
            Some("none"),
            "bug: over {transport:?} a call serving none of the athlete's rows reaches no \
             history: {executed:?}"
        );
    }
}
