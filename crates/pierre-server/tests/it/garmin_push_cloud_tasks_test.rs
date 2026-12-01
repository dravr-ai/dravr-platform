// ABOUTME: The Garmin push and the landing it detects, where Cloud Tasks delivers: each runs inside a request of its own
// ABOUTME: Pins the parked batch and its one task, the OIDC gate, a settled re-delivery, and the landing's own delivery

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1352. Under request-based CPU, work left running after a handler
//! answered is throttled, and lost with the instance. Where turns run on
//! Cloud Tasks, a pushed Garmin batch is therefore parked and enqueued, and
//! ingested inside the request Cloud Tasks delivers; a workout the ingest
//! lands is recorded in the landing ledger before the batch settles and run
//! as its own delivery. This suite drives the real webhook, the real
//! delivery routes and a stub queue, with Google stood in for.
//
// This `//!` must precede the crate-level `#![cfg]`: when a feature is off the
// cfg empties the module, and the doc keeps `missing_docs` quiet.
#![cfg(all(feature = "health-sync", feature = "provider-garmin"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{ConnectionType, TenantId, User, UserOAuthToken};
use pierre_database::repositories::{
    GarminPushInboxRow, LandingClaim, SessionLandingJobRow, INBOX_DONE, INBOX_PENDING,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::garmin_webhook::process_garmin_inbox;
use pierre_mcp_server::routes::session_landings::internal_landing_routes;
use pierre_mcp_server::routes::webhooks::WebhookRoutes;
use pierre_mcp_server::services::session_landing_jobs::sweep_landing_jobs;
use secrecy::SecretString;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::cloud_tasks_stub::{
    cloud_tasks_turn_runner, QueueStub, ReceivedTask, SERVICE_ACCOUNT, TARGET,
};
use crate::helpers::google_token::{GoogleClaims, TestSigner};

/// The path token the developer portal's URLs carry.
const PATH_TOKEN: &str = "garmin-path-token-cloud-tasks-0001";

/// Dravr's Garmin client id, as Garmin names it in its header.
const CLIENT_ID: &str = "garmin-client-cloud-tasks-0001";

/// The Garmin user id the seeded athlete's token captured.
const GARMIN_USER: &str = "garmin-user-cloud-tasks";

/// One instance on the Cloud Tasks runner, one Garmin athlete.
struct Instance {
    resources: Arc<ServerContext>,
    queue: Arc<QueueStub>,
    signer: Arc<TestSigner>,
    tenant_id: TenantId,
}

impl Instance {
    async fn boot() -> Self {
        let signer = Arc::new(TestSigner::generate());
        let jwks = signer.serve_jwks().await;
        let queue = QueueStub::accepting();
        let runner =
            cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
        let mut config = common::test_server_config();
        common::set_server_app(&mut config, "garmin", CLIENT_ID, "garmin-test-secret");
        config.webhooks.garmin_token = Some(SecretString::from(PATH_TOKEN));
        let resources = common::create_test_server_resources_with_config_and_runner(config, runner)
            .await
            .unwrap();
        let tenant_id = seed_athlete(&resources).await;
        Self {
            resources,
            queue,
            signer,
            tenant_id,
        }
    }

    fn webhooks(&self) -> Router {
        WebhookRoutes::routes(Arc::clone(&self.resources))
    }

    fn landings(&self) -> Router {
        internal_landing_routes(&self.resources).with_state(Arc::clone(&self.resources))
    }

    /// POST a genuine activities push of one recent ride.
    async fn push_ride(&self, activity_id: &str) -> StatusCode {
        let start = (Timestamp::now() - Elapsed::hours(3)).epoch_seconds();
        let body = json!({ "activities": [{
            "userId": GARMIN_USER,
            "summaryId": activity_id,
            "activityId": activity_id.parse::<u64>().unwrap(),
            "activityName": "Lunch ride",
            "activityType": "ROAD_BIKING",
            "startTimeInSeconds": start,
            "startTimeOffsetInSeconds": -14_400,
            "durationInSeconds": 3_600,
            "distanceInMeters": 28_400.0,
            "averageHeartRateInBeatsPerMinute": 139,
            "deviceName": "Edge 840",
        }] });
        AxumTestRequest::post(&format!("/webhooks/garmin/{PATH_TOKEN}/activities"))
            .header("content-type", "application/json")
            .header("garmin-client-id", CLIENT_ID)
            .json(&body)
            .send(self.webhooks())
            .await
            .status_code()
    }

    /// Deliver `task` to `router` as Cloud Tasks would, signed when `signed`.
    async fn deliver(
        &self,
        router: Router,
        task: &ReceivedTask,
        signed: bool,
    ) -> (StatusCode, Value) {
        let path = task.url().trim_start_matches(TARGET).to_owned();
        let mut request = AxumTestRequest::post(&path)
            .header("content-type", "application/json")
            .json(&task.delivery_body());
        if signed {
            let token = self
                .signer
                .mint(&GoogleClaims::cloud_tasks(TARGET, SERVICE_ACCOUNT));
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        let response = request.send(router).await;
        let status = response.status_code();
        let answer = if status.is_success() || status == StatusCode::CONFLICT {
            response.json()
        } else {
            Value::Null
        };
        (status, answer)
    }

    /// The tasks enqueued so far whose delivery path starts with `prefix`.
    fn tasks_to(&self, prefix: &str) -> Vec<ReceivedTask> {
        self.queue
            .received()
            .into_iter()
            .filter(|task| task.url().starts_with(&format!("{TARGET}{prefix}")))
            .collect()
    }
}

/// An athlete connected through the Garmin API: a `garmin` token that
/// captured [`GARMIN_USER`], and its connection row.
async fn seed_athlete(resources: &ServerContext) -> TenantId {
    let (user_id, _user, tenant_id) = common::create_test_user_with_plan(
        &resources.agent.database,
        &format!("garmin-cloud-tasks-{}@example.com", Uuid::new_v4()),
        "starter",
    )
    .await
    .unwrap();
    let now = Timestamp::now();
    let token = UserOAuthToken {
        id: Uuid::new_v4().to_string(),
        user_id,
        tenant_id: tenant_id.to_string(),
        provider: "garmin".to_owned(),
        access_token: SecretString::from("garmin_access_token_0123456789"),
        refresh_token: Some(SecretString::from("garmin_refresh")),
        token_type: "Bearer".to_owned(),
        expires_at: Some(now + Elapsed::hours(2)),
        scope: None,
        provider_user_id: Some(GARMIN_USER.to_owned()),
        oauth_app_client_id: None,
        created_at: now,
        updated_at: now,
    };
    let repos = &resources.common.repos;
    repos.oauth_tokens.upsert_token(&token).await.unwrap();
    repos
        .provider_connections
        .register_connection(user_id, tenant_id, "garmin", &ConnectionType::OAuth, None)
        .await
        .unwrap();
    tenant_id
}

/// The row id a delivery URL names, between `prefix` and `/run`.
fn row_id(task: &ReceivedTask, prefix: &str) -> String {
    task.url()
        .trim_start_matches(&format!("{TARGET}{prefix}"))
        .trim_end_matches("/run")
        .to_owned()
}

#[tokio::test]
async fn a_push_is_parked_and_ingested_inside_its_own_delivery() {
    let instance = Instance::boot().await;

    assert_eq!(
        instance.push_ride("930001").await,
        StatusCode::OK,
        "bug: a verified push is not acknowledged with 200"
    );
    assert!(
        instance.resources.common.turns.is_empty(),
        "bug: the push spawned its ingest in the process instead of enqueuing it"
    );
    let pushes = instance.tasks_to("/internal/garmin/pushes/");
    assert_eq!(
        pushes.len(),
        1,
        "bug: the stored batch is not enqueued once"
    );
    let push_id = row_id(&pushes[0], "/internal/garmin/pushes/");
    let inbox = &instance.resources.common.repos.garmin_push_inbox;
    let parked = inbox.get_push(&push_id).await.unwrap().unwrap();
    assert_eq!(
        parked.status, INBOX_PENDING,
        "bug: a stored batch is not parked pending"
    );
    assert_eq!(
        parked.attempts, 0,
        "bug: a parked batch counts a run nobody started"
    );
    assert!(
        parked.lease_token.is_none(),
        "bug: a parked batch is leased to the instance that will not run it"
    );

    let (status, _) = instance
        .deliver(instance.webhooks(), &pushes[0], false)
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "bug: an unsigned delivery runs the batch"
    );

    let (status, answer) = instance
        .deliver(instance.webhooks(), &pushes[0], true)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a signed delivery of a parked batch is refused"
    );
    assert_eq!(
        answer["status"], "ran",
        "bug: a signed delivery does not run the batch"
    );
    assert_eq!(
        inbox.get_push(&push_id).await.unwrap().unwrap().status,
        INBOX_DONE,
        "bug: the delivered batch is not settled inside its request"
    );

    let (status, answer) = instance
        .deliver(instance.webhooks(), &pushes[0], true)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a re-delivery of a settled batch is retried"
    );
    assert_eq!(
        answer["status"], "settled",
        "bug: a settled batch is ingested again"
    );
}

#[tokio::test]
async fn a_pushed_workout_lands_as_its_own_delivery() {
    let instance = Instance::boot().await;
    assert_eq!(
        instance.push_ride("930002").await,
        StatusCode::OK,
        "bug: a verified push is not acknowledged with 200"
    );
    let pushes = instance.tasks_to("/internal/garmin/pushes/");
    let (status, _) = instance
        .deliver(instance.webhooks(), &pushes[0], true)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a signed delivery of the batch is refused"
    );

    let landings = instance.tasks_to("/internal/landings/");
    assert_eq!(
        landings.len(),
        1,
        "bug: the workout the batch landed is not recorded and enqueued once"
    );
    assert_eq!(
        landings[0].delivery_body()["tenant_id"],
        instance.tenant_id.to_string(),
        "bug: the landing task does not name its tenant"
    );
    let landing_id = row_id(&landings[0], "/internal/landings/");
    assert!(
        instance.resources.common.turns.is_empty(),
        "bug: the landing was spawned in the process instead of enqueued"
    );

    let (status, _) = instance
        .deliver(instance.landings(), &landings[0], false)
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "bug: an unsigned delivery runs the landing"
    );
    let (status, answer) = instance
        .deliver(instance.landings(), &landings[0], true)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a signed delivery of the landing is refused"
    );
    assert_eq!(
        answer["status"], "ran",
        "bug: the delivered landing did not run"
    );
    assert_eq!(
        instance
            .resources
            .common
            .repos
            .session_landing_jobs
            .claim_landing(
                instance.tenant_id,
                &landing_id,
                Timestamp::now().epoch_millis(),
                60_000,
                3
            )
            .await
            .unwrap(),
        LandingClaim::Missing,
        "bug: a landing that ran is still on file"
    );
    let (status, answer) = instance
        .deliver(instance.landings(), &landings[0], true)
        .await;
    assert_eq!(status, StatusCode::OK, "bug: a landing that ran is retried");
    assert_eq!(answer["status"], "gone", "bug: a landing runs twice");
}

#[tokio::test]
async fn the_sweeps_enqueue_overdue_rows_again_under_their_next_sequence() {
    let instance = Instance::boot().await;
    let repos = &instance.resources.common.repos;
    let late_ms = Timestamp::now().epoch_millis() - 600_000;

    let batch = GarminPushInboxRow {
        id: Uuid::new_v4().to_string(),
        summary_type: "activities".to_owned(),
        received_at_ms: late_ms,
        payload: json!({ "activities": [] }).to_string(),
        status: INBOX_PENDING.to_owned(),
        attempts: 0,
        last_error: None,
        processed_at_ms: None,
        leased_until_ms: late_ms,
        lease_token: None,
        enqueue_seq: 0,
    };
    repos.garmin_push_inbox.record_push(&batch).await.unwrap();
    let now_ms = Timestamp::now().epoch_millis();
    let fresh = GarminPushInboxRow {
        id: Uuid::new_v4().to_string(),
        received_at_ms: now_ms,
        leased_until_ms: now_ms,
        ..batch.clone()
    };
    repos.garmin_push_inbox.record_push(&fresh).await.unwrap();

    assert_eq!(
        process_garmin_inbox(&instance.resources).await.unwrap(),
        1,
        "bug: the sweep enqueues a batch whose first delivery is still on its way"
    );
    assert!(
        instance.resources.common.turns.is_empty(),
        "bug: the sweep runs the batch in the process instead of enqueuing it"
    );
    let pushes = instance.tasks_to("/internal/garmin/pushes/");
    assert_eq!(
        pushes.len(),
        1,
        "bug: the overdue batch is not enqueued exactly once"
    );
    assert_eq!(
        row_id(&pushes[0], "/internal/garmin/pushes/"),
        batch.id,
        "bug: the sweep enqueues a batch other than the overdue one"
    );
    assert!(
        pushes[0]
            .name()
            .ends_with(&format!("-garmin-push-{}-e1", batch.id)),
        "bug: the re-enqueue reuses the first task's name: {}",
        pushes[0].name()
    );

    let user = User::new(
        format!("landing-sweep-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        None,
    );
    let user_id = repos.users.create(&user).await.unwrap();
    let overdue = SessionLandingJobRow {
        id: Uuid::new_v4().to_string(),
        tenant_id: instance.tenant_id,
        user_id,
        provider: "garmin".to_owned(),
        activity_id: "930009".to_owned(),
        payload: "{}".to_owned(),
        created_at_ms: late_ms,
        leased_until_ms: late_ms,
        lease_token: None,
        attempts: 0,
        enqueue_seq: 0,
    };
    repos
        .session_landing_jobs
        .record_landing(&overdue)
        .await
        .unwrap();
    let sweep = sweep_landing_jobs(&instance.resources.mcp.session_landed)
        .await
        .unwrap();
    assert_eq!(
        sweep.enqueued, 1,
        "bug: an overdue landing is not enqueued again"
    );
    assert_eq!(sweep.ran, 0, "bug: the sweep runs a landing in the process");
    let landings = instance.tasks_to("/internal/landings/");
    assert_eq!(
        landings.len(),
        1,
        "bug: the overdue landing is not enqueued exactly once"
    );
    assert!(
        landings[0]
            .name()
            .ends_with(&format!("-landing-{}-e1", overdue.id)),
        "bug: the re-enqueue reuses the first task's name: {}",
        landings[0].name()
    );
}
