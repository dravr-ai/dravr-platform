// ABOUTME: The Strava and WHOOP owner syncs a push starts, where Cloud Tasks delivers: queued once per event, run in a request
// ABOUTME: Pins the task a Strava write queues and its stable name, the OIDC gate on both delivery routes, and a settled delivery

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1920. Under request-based CPU, an owner sync left running after
//! the push was answered is throttled, and lost with the instance. Where
//! turns run on Cloud Tasks, the sync is queued under a name drawn from the
//! owner and the event, and runs inside the request Cloud Tasks delivers.
//! This suite drives the real webhook, the real delivery routes and a stub
//! queue, with Google stood in for. The Wahoo fetch is pinned end to end in
//! `webhook_wahoo_test`.
//
// This `//!` must precede the crate-level `#![cfg]`: when a feature is off the
// cfg empties the module, and the doc keeps `missing_docs` quiet.
#![cfg(feature = "health-sync")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::Router;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::webhooks::WebhookRoutes;
use serde_json::{json, Value};

use crate::common;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::cloud_tasks_stub::{
    cloud_tasks_turn_runner, QueueStub, SERVICE_ACCOUNT, TARGET,
};
use crate::helpers::google_token::{GoogleClaims, TestSigner};

/// The subscription id the server's Strava app registered.
const SUBSCRIPTION_ID: u64 = 424_242;

/// A Strava athlete id no stored grant captured.
const UNKNOWN_STRAVA_OWNER: u64 = 987_654_321;

/// One instance on the Cloud Tasks runner.
struct Instance {
    resources: Arc<ServerContext>,
    queue: Arc<QueueStub>,
    signer: Arc<TestSigner>,
}

impl Instance {
    async fn boot() -> Self {
        let signer = Arc::new(TestSigner::generate());
        let jwks = signer.serve_jwks().await;
        let queue = QueueStub::accepting();
        let runner =
            cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
        let mut config = common::test_server_config();
        config.webhooks.strava_subscription_ids = vec![SUBSCRIPTION_ID];
        let resources = common::create_test_server_resources_with_config_and_runner(config, runner)
            .await
            .unwrap();
        Self {
            resources,
            queue,
            signer,
        }
    }

    fn webhooks(&self) -> Router {
        WebhookRoutes::routes(Arc::clone(&self.resources))
    }

    async fn push_strava(&self, event: &Value) -> StatusCode {
        AxumTestRequest::post("/webhooks/strava")
            .header("content-type", "application/json")
            .json(event)
            .send(self.webhooks())
            .await
            .status_code()
    }

    /// Post `body` to `path` as Cloud Tasks would, signed when `signed`.
    async fn deliver(&self, path: &str, body: &Value, signed: bool) -> (StatusCode, Value) {
        let mut request = AxumTestRequest::post(path)
            .header("content-type", "application/json")
            .json(body);
        if signed {
            let token = self
                .signer
                .mint(&GoogleClaims::cloud_tasks(TARGET, SERVICE_ACCOUNT));
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        let response = request.send(self.webhooks()).await;
        let status = response.status_code();
        let answer = if status == StatusCode::OK {
            response.json()
        } else {
            Value::Null
        };
        (status, answer)
    }
}

fn strava_event(aspect_type: &str, event_time: u64) -> Value {
    json!({
        "object_type": "activity",
        "object_id": 15_000_000_001_u64,
        "aspect_type": aspect_type,
        "owner_id": UNKNOWN_STRAVA_OWNER,
        "subscription_id": SUBSCRIPTION_ID,
        "event_time": event_time,
    })
}

/// A Strava activity write queues its owner's fetch and spawns nothing; the
/// same event resent names the same task, an update of the activity at a
/// later time does not; the delivery is refused without a token, and a
/// signed one closes its task.
#[tokio::test]
async fn a_strava_write_queues_one_named_sync_per_event() {
    let instance = Instance::boot().await;
    let event = strava_event("create", 1_764_000_000);

    assert_eq!(instance.push_strava(&event).await, StatusCode::OK);
    assert_eq!(instance.push_strava(&event).await, StatusCode::OK);
    assert_eq!(
        instance
            .push_strava(&strava_event("update", 1_764_000_090))
            .await,
        StatusCode::OK
    );
    assert!(
        instance.resources.common.turns.is_empty(),
        "bug: the answering instance spawned the sync instead of queuing it"
    );

    let received = instance.queue.received();
    assert_eq!(received.len(), 3, "one create per event");
    assert_eq!(
        received[0].url(),
        format!("{TARGET}/internal/provider-sync/strava"),
        "bug: the sync is not queued to its delivery route"
    );
    assert_eq!(
        received[0].name(),
        received[1].name(),
        "bug: a resent Strava event queues a second sync"
    );
    assert_ne!(
        received[0].name(),
        received[2].name(),
        "bug: a later update of the activity is folded into the create"
    );
    assert!(
        !received[0]
            .name()
            .contains(&UNKNOWN_STRAVA_OWNER.to_string()),
        "bug: the task name carries the Strava athlete id"
    );

    let body = received[0].delivery_body();
    assert_eq!(
        body["event"]["owner_id"], UNKNOWN_STRAVA_OWNER,
        "bug: the delivery does not carry the event"
    );
    let (status, _) = instance
        .deliver("/internal/provider-sync/strava", &body, false)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no token, no sync");

    let (status, answer) = instance
        .deliver("/internal/provider-sync/strava", &body, true)
        .await;
    assert_eq!(status, StatusCode::OK, "Cloud Tasks must stop retrying it");
    assert_eq!(answer["status"], "done", "bug: the delivery did not settle");
}

/// A deletion is erased before Strava is answered and queues nothing: only
/// an activity write has a fetch to run.
#[tokio::test]
async fn a_strava_delete_queues_no_sync() {
    let instance = Instance::boot().await;
    assert_eq!(
        instance
            .push_strava(&strava_event("delete", 1_764_000_000))
            .await,
        StatusCode::OK
    );
    assert!(
        instance.queue.received().is_empty(),
        "bug: a deletion queued a fetch"
    );
}

/// The WHOOP delivery is refused without a token minted for this service; a
/// signed one for a WHOOP user nobody linked runs no sync and closes its
/// task, since a retry would find nobody either.
#[tokio::test]
async fn a_whoop_delivery_is_verified_and_settles() {
    let instance = Instance::boot().await;
    let body = json!({
        "provider_user_id": "whoop-user-nobody-linked",
        "events": ["recovery.updated:r-1"],
    });

    let (status, _) = instance
        .deliver("/internal/provider-sync/whoop", &body, false)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no token, no sync");

    let (status, answer) = instance
        .deliver("/internal/provider-sync/whoop", &body, true)
        .await;
    assert_eq!(status, StatusCode::OK, "Cloud Tasks must stop retrying it");
    assert_eq!(answer["status"], "done", "bug: the delivery did not settle");
}
