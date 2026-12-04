// ABOUTME: HTTP integration tests for POST /api/providers/intervals_icu/link-credentials
// ABOUTME: Pins the status codes — a rejected API key is 400, only a dead session is 401
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "provider-intervals-icu")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! End-to-end tests for the Intervals.icu link endpoint.
//!
//! The status code this endpoint returns for a *rejected API key* is load-bearing
//! well beyond this route. The shared `@pierre/api-client` response interceptor
//! treats any 401 as a dead session: it clears stored auth and fires the
//! sign-out callback. So when this handler answered a bad athlete-id/API-key
//! pair with 401, a mistyped key logged the athlete out of Dravr entirely.
//!
//! Intervals.icu is stubbed on loopback (the registry's default config carries
//! the base URL), so these tests never touch the network.

use crate::common;
use crate::common::{offline_provider_config, offline_provider_registry};
use crate::helpers;

use common::{create_test_server_resources, create_test_user};
use helpers::axum_test::AxumTestRequest;
use helpers::impersonation::{assert_refusal_audited, assert_support_refused, impersonation_of};

use axum::http::StatusCode;
use axum::Router;
use dravr_barrage::record_log::entry::EntryKind;
use dravr_barrage::{LiveSource, Scope, SourceKey};
use pierre_core::constants::oauth::{NoticeKind, GARMIN, GARMIN_WORKOUT_TRANSFER, INTERVALS_ICU};
use pierre_core::models::{PhysiologicalSex, SportType, TenantId, UserPhysiologicalProfile};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::provider_notice::consent_state;
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// One-shot loopback stub standing in for Intervals.icu. Answers a single
/// request with `status_line` + `body` and returns the captured request head.
async fn stub_once(status_line: &'static str, body: &'static str) -> (String, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut head = Vec::new();
        let mut buf = [0_u8; 1024];
        loop {
            let n = socket.read(&mut buf).await.expect("read request");
            if n == 0 {
                break;
            }
            head.extend_from_slice(&buf[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let response = format!(
            "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket
            .write_all(response.as_bytes())
            .await
            .expect("write response");
        socket.flush().await.expect("flush response");
        String::from_utf8_lossy(&head).into_owned()
    });
    (format!("http://{addr}"), handle)
}

/// Stand up the auth router with the Intervals.icu provider pointed at `base_url`.
async fn setup(base_url: String) -> (Router, String) {
    let linked = setup_linked_user(base_url).await;
    (linked.router, linked.auth)
}

/// The router, its caller's bearer header, and the caller's ids and server
/// context, for a test that inspects what a route stored.
struct LinkedUser {
    router: Router,
    auth: String,
    resources: Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
}

async fn setup_linked_user(base_url: String) -> LinkedUser {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, user) = create_test_user(&resources.agent.database).await.unwrap();
    // The handler acts in the tenant the token names, once the membership
    // table confirms it; the link is stored and read back under that tenant.
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .expect("list tenants")
        .first()
        .expect("user owns a tenant")
        .id;
    let token = resources
        .auth
        .auth_manager
        .generate_token_with_tenant(
            &user,
            &resources.auth.jwks_manager,
            Some(tenant_id.to_string()),
        )
        .unwrap();

    let mut config = offline_provider_config(INTERVALS_ICU).unwrap();
    config.api_base_url = base_url;
    let mut registry = offline_provider_registry();
    registry.set_default_config(INTERVALS_ICU, config);

    let mut context = resources.auth_routes_context();
    context.provider_registry = Arc::new(registry);

    let router = pierre_routes_auth::AuthRoutes::routes(context);
    LinkedUser {
        router,
        auth: format!("Bearer {token}"),
        resources,
        user_id,
        tenant_id,
    }
}

#[tokio::test]
async fn rejected_api_key_is_400_so_the_client_does_not_sign_the_user_out() {
    // Intervals.icu rejects the key. The athlete's Dravr session is untouched,
    // so the answer must be 400 (bad field in the request body) — never 401,
    // which the api-client interceptor reads as "session dead" and signs out on.
    let (base_url, stub) = stub_once("HTTP/1.1 401 Unauthorized", "{}").await;
    let (router, auth) = setup(base_url).await;

    let response = AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
        .header("authorization", &auth)
        .json(&json!({ "athlete_id": "i123456", "api_key": "wrong-key" }))
        .send(router)
        .await;

    assert_eq!(
        response.status_code(),
        StatusCode::BAD_REQUEST,
        "a rejected provider key is a bad request body, not a dead session"
    );
    assert_ne!(
        response.status_code(),
        StatusCode::UNAUTHORIZED,
        "401 here would clear the athlete's stored auth and sign them out"
    );

    let body: serde_json::Value = response.json();
    let rendered = body.to_string();
    assert!(
        rendered.contains("Intervals.icu rejected those credentials"),
        "the error must name the real problem; got: {rendered}"
    );

    stub.await.expect("stub task joins");
}

#[tokio::test]
async fn a_missing_session_is_still_401() {
    // The 400 above is scoped to provider-credential rejection. An actually
    // unauthenticated caller must still get 401 — that is the signal the
    // interceptor is right to sign out on.
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", r#"{"id":"i123456"}"#).await;
    let (router, _) = setup(base_url).await;

    let response = AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
        .json(&json!({ "athlete_id": "i123456", "api_key": "some-key" }))
        .send(router)
        .await;

    assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);
    stub.abort();
}

#[tokio::test]
async fn accepted_api_key_links_the_account_and_echoes_the_athlete() {
    // The happy path, end to end through the corrected Basic auth: the stub
    // accepts, the handler persists, and the response carries the real athlete
    // identity a returns-empty stub could not produce.
    let (base_url, stub) = stub_once(
        "HTTP/1.1 200 OK",
        r#"{"id":"i123456","name":"Test Athlete"}"#,
    )
    .await;
    let (router, auth) = setup(base_url).await;

    let response = AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
        .header("authorization", &auth)
        .json(&json!({ "athlete_id": "i123456", "api_key": "good-key" }))
        .send(router)
        .await;

    assert_eq!(response.status_code(), StatusCode::OK);
    let body: serde_json::Value = response.json();
    assert_eq!(body["status"], "connected");
    assert_eq!(body["provider"], "intervals_icu");
    assert_eq!(body["athlete"]["id"], "i123456");
    assert_eq!(body["athlete"]["name"], "Test Athlete");

    // The link call must have carried the literal `API_KEY` Basic username —
    // the athlete id belongs in the path only.
    let head = stub.await.expect("stub task joins");
    assert!(
        head.starts_with("GET /api/v1/athlete/i123456 "),
        "athlete id addresses the path; got head: {head}"
    );
    assert!(
        !head.contains("i123456:good-key"),
        "the athlete id must never appear in the credential pair"
    );
}

/// An accepted key is a connect: one `connect` entry in the athlete's log,
/// under the intervals.icu source (carnet#1542).
#[tokio::test]
async fn an_accepted_api_key_logs_the_connect_under_its_source() {
    let (base_url, stub) = stub_once(
        "HTTP/1.1 200 OK",
        r#"{"id":"i123456","name":"Test Athlete"}"#,
    )
    .await;
    let linked = setup_linked_user(base_url).await;

    let response = AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
        .header("authorization", &linked.auth)
        .json(&json!({ "athlete_id": "i123456", "api_key": "good-key" }))
        .send(linked.router)
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::OK,
        "bug: the stubbed provider accepted the key"
    );
    stub.await.expect("stub task joins");

    let connects: Vec<_> = linked
        .resources
        .common
        .activity_records
        .log_entries(
            &Scope::new(linked.tenant_id.as_uuid(), linked.user_id),
            0,
            10,
        )
        .await
        .expect("the log reads")
        .into_iter()
        .filter(|entry| entry.kind == EntryKind::Connect)
        .collect();
    let [connect] = connects.as_slice() else {
        panic!("bug: the link did not log exactly one connect: {connects:?}");
    };
    assert_eq!(
        connect.source,
        SourceKey::Live(LiveSource::IntervalsIcu),
        "bug: the connect was logged under the wrong source"
    );
}

#[tokio::test]
async fn disconnect_removes_a_linked_api_key_and_its_connection() {
    // The disconnect route goes through the shared disconnect chokepoint. For
    // an API-key link that is local only: the stored key and the Manual
    // connection are gone, and nothing is sent upstream (the one-shot stub
    // serves the link call alone).
    let (base_url, stub) = stub_once(
        "HTTP/1.1 200 OK",
        r#"{"id":"i123456","name":"Test Athlete"}"#,
    )
    .await;
    let linked = setup_linked_user(base_url).await;

    let response = AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
        .header("authorization", &linked.auth)
        .json(&json!({ "athlete_id": "i123456", "api_key": "good-key" }))
        .send(linked.router.clone())
        .await;
    assert_eq!(response.status_code(), StatusCode::OK);
    stub.await.expect("stub task joins");

    let repos = &linked.resources.common.repos;
    assert!(
        repos
            .oauth_tokens
            .get_token(linked.user_id, linked.tenant_id, INTERVALS_ICU)
            .await
            .unwrap()
            .is_some(),
        "the link stored the key"
    );

    let response = AxumTestRequest::delete("/api/providers/intervals_icu/disconnect")
        .header("authorization", &linked.auth)
        .send(linked.router)
        .await;
    assert_eq!(response.status_code(), StatusCode::NO_CONTENT);

    assert!(
        repos
            .oauth_tokens
            .get_token(linked.user_id, linked.tenant_id, INTERVALS_ICU)
            .await
            .unwrap()
            .is_none(),
        "the stored key is deleted"
    );
    let connections = repos
        .provider_connections
        .get_for_user(linked.user_id, Some(linked.tenant_id))
        .await
        .unwrap();
    assert!(
        connections.iter().all(|c| c.provider != INTERVALS_ICU),
        "the Manual connection is removed"
    );
}

#[tokio::test]
async fn linking_records_the_sex_the_profile_reports_only_when_none_is_held() {
    // The link reads the athlete's Intervals.icu profile anyway; the sex it
    // reports fills an empty profile.
    let (base_url, stub) = stub_once(
        "HTTP/1.1 200 OK",
        r#"{"id":"i123456","name":"Test Athlete","sex":"F"}"#,
    )
    .await;
    let linked = setup_linked_user(base_url).await;
    let response = AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
        .header("authorization", &linked.auth)
        .json(&json!({ "athlete_id": "i123456", "api_key": "good-key" }))
        .send(linked.router)
        .await;
    assert_eq!(response.status_code(), StatusCode::OK);
    stub.await.expect("stub task joins");
    let profiles = linked
        .resources
        .common
        .repos
        .user_physiological_profile
        .as_ref();
    let stored = profiles
        .get_user_physiological_profile(linked.tenant_id, linked.user_id)
        .await
        .unwrap()
        .expect("the reported sex created the profile");
    assert_eq!(stored.sex, Some(PhysiologicalSex::Female));

    // A sex the athlete stated is never replaced by a relink.
    let (base_url, stub) = stub_once(
        "HTTP/1.1 200 OK",
        r#"{"id":"i123456","name":"Test Athlete","sex":"F"}"#,
    )
    .await;
    let other = setup_linked_user(base_url).await;
    let mut own = UserPhysiologicalProfile::new(other.user_id, SportType::Run);
    own.sex = Some(PhysiologicalSex::Male);
    let profiles = other
        .resources
        .common
        .repos
        .user_physiological_profile
        .as_ref();
    profiles
        .upsert_user_physiological_profile(other.tenant_id, other.user_id, &own)
        .await
        .unwrap();
    let response = AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
        .header("authorization", &other.auth)
        .json(&json!({ "athlete_id": "i123456", "api_key": "good-key" }))
        .send(other.router)
        .await;
    assert_eq!(response.status_code(), StatusCode::OK);
    stub.await.expect("stub task joins");
    let stored = profiles
        .get_user_physiological_profile(other.tenant_id, other.user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.sex, Some(PhysiologicalSex::Male));
}

/// An admin acting as the athlete links no Intervals.icu key: it keeps
/// reading the athlete's account after the support session ends
/// (carnet#1634). The refusal reaches no provider and is audited; the
/// athlete's own link is served.
#[tokio::test]
async fn a_support_session_links_no_key() {
    let (base_url, stub) = stub_once(
        "HTTP/1.1 200 OK",
        r#"{"id":"i123456","name":"Test Athlete"}"#,
    )
    .await;
    let linked = setup_linked_user(base_url).await;
    let support = impersonation_of(&linked.resources, &linked.auth).await;
    let link = |authorization: &str| {
        AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
            .header("authorization", authorization)
            .json(&json!({ "athlete_id": "i123456", "api_key": "good-key" }))
            .send(linked.router.clone())
    };
    let stored = || async {
        linked
            .resources
            .common
            .repos
            .oauth_tokens
            .get_token(linked.user_id, linked.tenant_id, INTERVALS_ICU)
            .await
            .unwrap()
            .is_some()
    };

    let response = link(&support).await;
    assert_support_refused(
        response.status(),
        &response.body_text(),
        "link Intervals.icu",
    );
    assert!(!stored().await, "no key was stored");
    assert_refusal_audited(&linked.resources, linked.user_id, "link Intervals.icu").await;

    let response = link(&linked.auth).await;
    assert_eq!(
        response.status_code(),
        StatusCode::OK,
        "{}",
        response.body_text()
    );
    assert!(stored().await, "the athlete's own link stores the key");
    stub.await.expect("stub task joins");
}

/// Whether the athlete `linked` names has given Garmin's AI consent.
async fn garmin_ai_consent(linked: &LinkedUser) -> Option<bool> {
    consent_state(
        &linked.resources.common.repos,
        linked.tenant_id.as_uuid(),
        linked.user_id,
        GARMIN,
        NoticeKind::AiConsent,
    )
    .await
}

/// carnet#1953: intervals.icu relays a Garmin watch's recordings, so its link
/// offers Garmin's AI consent as one box. A ticked box is recorded under
/// Garmin's key; a box the link does not offer refuses it before Intervals.icu
/// is asked anything, the way an OAuth start refuses one.
#[tokio::test]
async fn the_garmin_ai_box_ticked_at_the_link_is_recorded_and_no_other_box_is_taken() {
    let (base_url, stub) = stub_once(
        "HTTP/1.1 200 OK",
        r#"{"id":"i123456","name":"Test Athlete"}"#,
    )
    .await;
    let linked = setup_linked_user(base_url).await;
    let link = |consents: serde_json::Value| {
        AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
            .header("authorization", &linked.auth)
            .json(&json!({ "athlete_id": "i123456", "api_key": "good-key", "consents": consents }))
            .send(linked.router.clone())
    };

    let refused = link(json!([GARMIN_WORKOUT_TRANSFER])).await;
    assert_eq!(
        refused.status_code(),
        StatusCode::BAD_REQUEST,
        "bug: a transfer to Garmin is taken at an intervals.icu link: {}",
        refused.body_text()
    );
    assert_eq!(garmin_ai_consent(&linked).await, Some(false));
    assert!(
        linked
            .resources
            .common
            .repos
            .oauth_tokens
            .get_token(linked.user_id, linked.tenant_id, INTERVALS_ICU)
            .await
            .unwrap()
            .is_none(),
        "a refused box links nothing"
    );

    let response = link(json!([GARMIN])).await;
    assert_eq!(
        response.status_code(),
        StatusCode::OK,
        "{}",
        response.body_text()
    );
    stub.await.expect("stub task joins");
    assert_eq!(
        garmin_ai_consent(&linked).await,
        Some(true),
        "bug: the Garmin AI box ticked at the intervals.icu link was not recorded"
    );
}
