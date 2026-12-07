// ABOUTME: Pins that disconnecting a session-backed provider drops its session on the session-read service
// ABOUTME: DELETE /auth/sessions/{id} with the stored session id; a 404 or an unreachable service never blocks it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! The platform is the session-of-record for a signed-in session, but the shared
//! session-read service keeps its own copy of the athlete's provider cookies until
//! the session idles out. A disconnect therefore asks the service to drop it
//! (`DELETE /auth/sessions/{id}`, carnet#566), through the chokepoint every
//! disconnect surface funnels into (`disconnect_provider`).
//!
//! The service answers `404 session_not_found` for a session it no longer
//! holds, which is the state the disconnect asked for; a service that cannot
//! be reached never blocks the local deletion either.

use crate::common;

use secrecy::SecretString;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::delete;
use axum::{Json, Router};
use common::{
    create_test_server_resources_with_config, create_test_server_resources_with_sciotte,
    create_test_user_with_email, test_server_config,
};
use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth_providers::{
    GARMIN, SCIOTTE, SCIOTTE_GARMIN, SCIOTTE_TRAININGPEAKS, STRAVA, TOKEN_TYPE_SESSION,
    TRAININGPEAKS,
};
use pierre_core::models::{ConnectionType, TenantId, UserOAuthToken};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::oauth_flow::OAuthService;
use pierre_services::provider_revocation::{DisconnectReason, RevocationOutcome};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use uuid::Uuid;

/// What the stand-in service holds and every `DELETE` it was sent.
#[derive(Clone, Default)]
struct SessionReader {
    held: Arc<Mutex<HashSet<String>>>,
    deletes: Arc<Mutex<Vec<String>>>,
}

impl SessionReader {
    fn holding(sessions: &[&str]) -> Self {
        let reader = Self::default();
        reader
            .held
            .lock()
            .unwrap()
            .extend(sessions.iter().map(|s| (*s).to_owned()));
        reader
    }

    fn deletes(&self) -> Vec<String> {
        self.deletes.lock().unwrap().clone()
    }

    fn holds(&self, session: &str) -> bool {
        self.held.lock().unwrap().contains(session)
    }
}

/// The service's `DELETE /auth/sessions/{id}`, answered as the service
/// answers it: `200 removed` for a held session, `404 session_not_found`
/// otherwise.
async fn delete_session(
    State(reader): State<SessionReader>,
    Path(session_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    reader.deletes.lock().unwrap().push(session_id.clone());
    if reader.held.lock().unwrap().remove(&session_id) {
        (
            StatusCode::OK,
            Json(json!({ "status": "removed", "session_id": session_id })),
        )
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "session_not_found", "session_id": session_id })),
        )
    }
}

async fn spawn_session_reader(reader: SessionReader) -> String {
    let app = Router::new()
        .route("/auth/sessions/{id}", delete(delete_session))
        .with_state(reader);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

/// A loopback URL nothing listens on: the port is bound, read and released.
async fn unreachable_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}")
}

async fn user_with_tenant(resources: &Arc<ServerContext>) -> (Uuid, TenantId) {
    let email = format!("session-drop-{}@example.test", Uuid::new_v4());
    let (user_id, _) = create_test_user_with_email(&resources.agent.database, &email)
        .await
        .unwrap();
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()
        .first()
        .expect("the test user has a tenant")
        .id;
    (user_id, tenant_id)
}

/// A user connected to `backend` through a signed-in session stored as the
/// login route stores it: the serialized session in the token row.
async fn connected_by_session(
    resources: &Arc<ServerContext>,
    backend: &str,
    session_id: &str,
) -> (Uuid, TenantId) {
    let (user_id, tenant_id) = user_with_tenant(resources).await;
    let now = Timestamp::now();
    let session = json!({
        "session_id": session_id,
        "cookies": [],
        "created_at": now.to_rfc3339(),
    });
    let repos = &resources.common.repos;
    repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id,
            tenant_id: tenant_id.to_string(),
            provider: backend.to_owned(),
            access_token: SecretString::from(session.to_string()),
            refresh_token: None,
            token_type: TOKEN_TYPE_SESSION.to_owned(),
            expires_at: None,
            scope: None,
            provider_user_id: None,
            oauth_app_client_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    repos
        .provider_connections
        .register_connection(user_id, tenant_id, backend, &ConnectionType::Manual, None)
        .await
        .unwrap();
    (user_id, tenant_id)
}

async fn assert_disconnected(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) {
    let repos = &resources.common.repos;
    assert!(
        repos
            .oauth_tokens
            .get_token(user_id, tenant_id, backend)
            .await
            .unwrap()
            .is_none(),
        "the {backend} session row is deleted"
    );
    let connections = repos
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await
        .unwrap();
    assert!(
        connections.iter().all(|c| c.provider != backend),
        "the {backend} connection row is deleted: {connections:?}"
    );
}

async fn disconnect(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) -> RevocationOutcome {
    OAuthService::new(resources.data(), resources.common.config.clone())
        .disconnect_provider(
            user_id,
            provider,
            Some(tenant_id.as_uuid()),
            DisconnectReason::Athlete,
        )
        .await
        .unwrap_or_else(|e| panic!("disconnecting {provider} succeeds: {e}"))
}

/// A held Strava signed-in session is dropped from the service by its id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_is_dropped() {
    let reader = SessionReader::holding(&["sess-strava-held"]);
    let resources =
        &create_test_server_resources_with_sciotte(&spawn_session_reader(reader.clone()).await)
            .await
            .unwrap();
    let (user_id, tenant_id) = connected_by_session(resources, SCIOTTE, "sess-strava-held").await;

    let outcome = disconnect(resources, user_id, tenant_id, STRAVA).await;

    assert_eq!(
        reader.deletes(),
        vec!["sess-strava-held".to_owned()],
        "exactly one DELETE, naming the stored session"
    );
    assert!(
        !reader.holds("sess-strava-held"),
        "the service no longer holds the cookies"
    );
    assert_eq!(
        outcome,
        RevocationOutcome::NoGrant,
        "a signed-in session is no grant at the provider"
    );
    assert_disconnected(resources, user_id, tenant_id, SCIOTTE).await;
}

/// A session the service no longer holds answers 404, and the disconnect
/// still completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_already_gone_still_disconnects() {
    let reader = SessionReader::default();
    let resources =
        &create_test_server_resources_with_sciotte(&spawn_session_reader(reader.clone()).await)
            .await
            .unwrap();
    let (user_id, tenant_id) =
        connected_by_session(resources, SCIOTTE_GARMIN, "sess-garmin-idled-out").await;

    disconnect(resources, user_id, tenant_id, GARMIN).await;

    assert_eq!(
        reader.deletes().last().map(String::as_str),
        Some("sess-garmin-idled-out"),
        "the DELETE names the stored session even when the service lost it"
    );
    assert_disconnected(resources, user_id, tenant_id, SCIOTTE_GARMIN).await;
}

/// A service that cannot be reached never blocks the local deletion: the
/// session's idle lifetime on the service is the backstop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_service_never_blocks_the_disconnect() {
    let resources = &create_test_server_resources_with_sciotte(&unreachable_url().await)
        .await
        .unwrap();
    let (user_id, tenant_id) =
        connected_by_session(resources, SCIOTTE_TRAININGPEAKS, "sess-tp-unreachable").await;

    disconnect(resources, user_id, tenant_id, TRAININGPEAKS).await;

    assert_disconnected(resources, user_id, tenant_id, SCIOTTE_TRAININGPEAKS).await;
}

/// With several read services, a disconnect asks every one of them to drop
/// the session, not only the one its id names: a sign-in that ran on the
/// first read service, or a change in their number, can leave a copy on
/// another (carnet#1504). One that holds nothing answers 404 and the
/// disconnect still completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disconnect_drops_the_session_from_every_read_service() {
    let holder = SessionReader::holding(&["sess-strava-sharded"]);
    let other = SessionReader::default();
    let mut config = test_server_config();
    config.external_services.sciotte.read_urls = vec![
        spawn_session_reader(other.clone()).await,
        spawn_session_reader(holder.clone()).await,
    ];
    let resources = &create_test_server_resources_with_config(config)
        .await
        .unwrap();
    let (user_id, tenant_id) =
        connected_by_session(resources, SCIOTTE, "sess-strava-sharded").await;

    disconnect(resources, user_id, tenant_id, STRAVA).await;

    for (service, reader) in [("first", &other), ("second", &holder)] {
        assert_eq!(
            reader.deletes(),
            vec!["sess-strava-sharded".to_owned()],
            "the {service} read service was asked to drop the session"
        );
    }
    assert!(
        !holder.holds("sess-strava-sharded"),
        "the service that held the cookies no longer does"
    );
    assert_disconnected(resources, user_id, tenant_id, SCIOTTE).await;
}

/// A read service that cannot be reached never stops the others: the next one
/// still drops the session, and the disconnect completes (carnet#1504).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_read_service_never_stops_the_others_dropping_the_session() {
    let holder = SessionReader::holding(&["sess-garmin-sharded"]);
    // The reachable service binds first: a port released before it bound
    // could be handed to it, and it would then answer for the unreachable
    // one too and be asked to drop the session twice.
    let reachable = spawn_session_reader(holder.clone()).await;
    let mut config = test_server_config();
    config.external_services.sciotte.read_urls = vec![unreachable_url().await, reachable];
    let resources = &create_test_server_resources_with_config(config)
        .await
        .unwrap();
    let (user_id, tenant_id) =
        connected_by_session(resources, SCIOTTE_GARMIN, "sess-garmin-sharded").await;

    disconnect(resources, user_id, tenant_id, GARMIN).await;

    assert_eq!(
        holder.deletes(),
        vec!["sess-garmin-sharded".to_owned()],
        "the reachable service was still asked to drop the session"
    );
    assert!(
        !holder.holds("sess-garmin-sharded"),
        "the reachable service no longer holds the cookies"
    );
    assert_disconnected(resources, user_id, tenant_id, SCIOTTE_GARMIN).await;
}
