// ABOUTME: POST /internal/reply-overage/{turn_id}/send over the real router, on a stub Cloud Tasks queue and a scripted provider
// ABOUTME: Pins the OIDC gate, the route existing only where Cloud Tasks delivers, and the answer for each report outcome (carnet#1062)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The extra reply report delivery, driven through its router.
//!
//! A sold extra reply is reported inside the request Cloud Tasks delivers,
//! and the answer tells the queue what to do next: `200` closes the task,
//! `409` retries it. Every case here is a reply billed by a delivery nobody
//! signed, a reply reported twice, or a task closed while its reply still
//! waits.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::auth::AuthManager;
use pierre_core::billing::BillingProvider;
use pierre_database::repositories::{ExtrasOffer, ReplyCount, ReplyMetering};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::{ServerContext, ServerContextOptions};
use pierre_mcp_server::routes::reply_overage::internal_reply_overage_routes;
use pierre_services::reply_overage::REPORT_LEASE;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common;
use crate::extra_replies_report_test::live_plus;
use crate::extra_replies_test::{row, Payer, Reported, ScriptedExtras};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::cloud_tasks_stub::{
    cloud_tasks_turn_runner, QueueStub, ReceivedTask, SERVICE_ACCOUNT, TARGET,
};
use crate::helpers::google_token::{GoogleClaims, TestSigner};
use crate::reply_allowance_test::{store, Person};

/// Where every extra reply report is delivered, below the service's URL.
const ROUTE_PREFIX: &str = "/internal/reply-overage/";

/// The delivery path of `turn`'s report.
fn report_path(turn: &str) -> String {
    format!("{ROUTE_PREFIX}{turn}/send")
}

/// One instance on the Cloud Tasks runner, billing through the scripted
/// provider, and one Plus payer whose extra replies are live.
struct Instance {
    resources: Arc<ServerContext>,
    provider: Arc<ScriptedExtras>,
    queue: Arc<QueueStub>,
    signer: TestSigner,
    payer: Payer,
}

impl Instance {
    async fn boot() -> Self {
        common::init_server_config();
        common::init_test_http_clients();
        let signer = TestSigner::generate();
        let jwks = signer.serve_jwks().await;
        let queue = QueueStub::accepting();
        let runner =
            cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
        let provider = Arc::new(ScriptedExtras::default());
        let billing: Arc<dyn BillingProvider> = Arc::<ScriptedExtras>::clone(&provider);
        let database = common::create_test_database().await.unwrap();
        let cache = common::create_test_cache().await.unwrap();
        let resources = Arc::new(
            ServerContext::new(
                (*database).clone(),
                AuthManager::new(24),
                "test_admin_secret",
                common::offline_config(Arc::new(common::test_server_config())),
                cache,
                ServerContextOptions {
                    jwks_manager: Some(common::get_shared_test_jwks()),
                    billing_provider: Some(billing),
                    turn_runner: Some(runner),
                    ..ServerContextOptions::testing(common::offline_adapters())
                },
            )
            .await
            .unwrap(),
        );
        let payer = live_plus(&resources.common.repos, &provider).await;
        Self {
            resources,
            provider,
            queue,
            signer,
            payer,
        }
    }

    fn repos(&self) -> &RepositoryRegistry {
        &self.resources.common.repos
    }

    fn routes(&self) -> Router {
        internal_reply_overage_routes(&self.resources).with_state(Arc::clone(&self.resources))
    }

    /// A token Cloud Tasks mints for this service.
    fn token(&self) -> String {
        self.signer
            .mint(&GoogleClaims::cloud_tasks(TARGET, SERVICE_ACCOUNT))
    }

    /// POST the delivery of `turn`'s report, carrying `token` when one is
    /// given.
    async fn deliver(&self, turn: &str, token: Option<&str>) -> AxumTestResponse {
        let mut request = AxumTestRequest::post(&report_path(turn))
            .header("content-type", "application/json")
            .json(&json!({}));
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        request.send(self.routes()).await
    }

    /// Deliver `turn`'s report signed as Cloud Tasks signs it: the status and
    /// the answer, or the raw body when it is not JSON.
    async fn signed(&self, turn: Uuid) -> (StatusCode, Value) {
        let response = self
            .deliver(&turn.to_string(), Some(self.token().as_str()))
            .await;
        let text = response.body_text();
        (
            response.status_code(),
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// Sell one extra reply of the payer's, to be reported no later than
    /// `send_by`, and return its turn.
    async fn sell(&self, send_by: Option<Timestamp>) -> Uuid {
        let repos = self.repos();
        let live = row(repos, &self.payer).await;
        let turn_id = Uuid::new_v4();
        let count = ReplyCount {
            turn_id,
            asker: self.payer.id,
            payer: self.payer.id,
            tier: self.payer.tier.clone(),
            period_start: Timestamp::now() - Elapsed::days(3),
            metering: ReplyMetering::UpTo(0),
            extras: Some(ExtrasOffer {
                price_key: live.price_key.expect("a live row has a price"),
                carrier: live.carrier.expect("a live row has a carrier"),
                send_by,
            }),
        };
        let asker = Person {
            id: self.payer.id,
            tenant: self.payer.tenant,
        };
        store(repos, &asker, &count).await;
        assert!(
            repos
                .reply_ledger
                .extra_reply_due_at(turn_id)
                .await
                .unwrap()
                .is_some(),
            "test setup: the reply past the allowance is sold as an extra reply"
        );
        turn_id
    }

    /// Sell one extra reply due at once, as one is when its plan ends before
    /// its hold would.
    async fn sell_due(&self) -> Uuid {
        let turn = self.sell(Some(Timestamp::now())).await;
        let due = self
            .repos()
            .reply_ledger
            .extra_reply_due_at(turn)
            .await
            .unwrap()
            .expect("test setup: the sold reply waits to be reported");
        assert!(
            due <= Timestamp::now(),
            "test setup: the extra reply is due at once, not at {due}"
        );
        turn
    }

    /// The payer's extra replies still waiting to be reported.
    async fn unsent(&self) -> i64 {
        self.repos()
            .reply_ledger
            .pending_extras(self.payer.id)
            .await
            .unwrap()
            .unsent
    }

    /// Every report that reached the provider.
    fn reports(&self) -> Vec<Reported> {
        self.provider.reports.lock().unwrap().clone()
    }

    /// The report tasks queued so far.
    fn report_tasks(&self) -> Vec<ReceivedTask> {
        let prefix = format!("{TARGET}{ROUTE_PREFIX}");
        self.queue
            .received()
            .into_iter()
            .filter(|task| task.url().starts_with(&prefix))
            .collect()
    }
}

#[tokio::test]
async fn a_delivery_without_a_token_minted_for_this_service_reports_nothing() {
    let instance = Instance::boot().await;
    let turn = instance.sell_due().await;
    let other_audience = instance.signer.mint(&GoogleClaims::cloud_tasks(
        "https://someone-else.run.app",
        SERVICE_ACCOUNT,
    ));
    let intruder = instance.signer.mint(&GoogleClaims::cloud_tasks(
        TARGET,
        "intruder@example-project.iam.gserviceaccount.com",
    ));

    for (token, what) in [
        (None, "no token"),
        (Some(other_audience.as_str()), "a token for another service"),
        (Some(intruder.as_str()), "a token for another identity"),
    ] {
        let response = instance.deliver(&turn.to_string(), token).await;
        assert_eq!(
            response.status_code(),
            StatusCode::UNAUTHORIZED,
            "bug: a delivery with {what} is let in: {}",
            response.body_text()
        );
    }
    assert!(
        instance.reports().is_empty(),
        "bug: an unverified delivery reached the provider"
    );
    assert_eq!(
        instance.unsent().await,
        1,
        "bug: an unverified delivery settled the reply"
    );

    let response = instance
        .deliver("not-a-turn", Some(instance.token().as_str()))
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::BAD_REQUEST,
        "bug: a signed delivery naming no turn is not refused as bad input: {}",
        response.body_text()
    );

    let (status, answer) = instance.signed(turn).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: the refused deliveries left the signed one refused: {answer}"
    );
    assert_eq!(
        answer["status"], "sent",
        "bug: the refused deliveries left the reply unreportable: {answer}"
    );
}

#[tokio::test]
async fn the_route_is_not_mounted_where_turns_run_in_process() {
    let resources = common::create_test_server_resources().await.unwrap();
    assert!(
        resources.common.turn_runner.cloud_tasks().is_none(),
        "test setup: the default test context runs turns in process"
    );

    let response = AxumTestRequest::post(&report_path(&Uuid::new_v4().to_string()))
        .header("content-type", "application/json")
        .header("authorization", "Bearer any-token")
        .json(&json!({}))
        .send(internal_reply_overage_routes(&resources).with_state(Arc::clone(&resources)))
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::NOT_FOUND,
        "bug: a report delivery is served with no queue to deliver it: {}",
        response.body_text()
    );
    // The runner check answers 404 too, with an error body: only an empty
    // body proves no route matched.
    assert!(
        response.body_text().is_empty(),
        "bug: the route is mounted without Cloud Tasks and only the runner check refuses it: {}",
        response.body_text()
    );
}

#[tokio::test]
async fn a_due_extra_reply_is_reported_once_and_its_redelivery_closes_the_task() {
    let instance = Instance::boot().await;
    let turn = instance.sell_due().await;

    let (status, answer) = instance.signed(turn).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a signed delivery of a due extra reply is refused or retried: {answer}"
    );
    assert_eq!(
        answer["status"], "sent",
        "bug: a due extra reply is not reported: {answer}"
    );
    let reports = instance.reports();
    assert_eq!(
        reports.len(),
        1,
        "bug: one delivery reached the meter other than once: {reports:?}"
    );
    assert_eq!(
        reports[0].turn_id, turn,
        "bug: the report carries another identifier, so the meter cannot dedupe it"
    );
    assert_eq!(
        reports[0].customer,
        instance.payer.customer(),
        "bug: the reply is billed to another customer"
    );
    assert_eq!(
        instance.unsent().await,
        0,
        "bug: a reported reply still waits"
    );

    let (status, answer) = instance.signed(turn).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a redelivery of a reported reply is retried forever: {answer}"
    );
    assert_eq!(
        answer["status"], "gone",
        "bug: a redelivery of a reported reply reports it again: {answer}"
    );
    assert_eq!(
        instance.reports().len(),
        1,
        "bug: a redelivery reached the meter a second time"
    );
    assert!(
        instance.report_tasks().is_empty(),
        "bug: a reported reply queued another report"
    );
}

#[tokio::test]
async fn a_failed_report_closes_its_task_and_queues_its_own_next_attempt() {
    let instance = Instance::boot().await;
    let turn = instance.sell_due().await;
    instance
        .provider
        .lose_next_report
        .store(true, Ordering::SeqCst);

    let (status, answer) = instance.signed(turn).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a failed report is retried by Cloud Tasks as well as by its own next task: {answer}"
    );
    assert_eq!(
        answer["status"], "retry",
        "bug: a failed report is not tried again: {answer}"
    );
    let tasks = instance.report_tasks();
    assert_eq!(
        tasks.len(),
        1,
        "bug: a failed report queued its next attempt other than once"
    );
    assert_eq!(
        tasks[0].url(),
        format!("{TARGET}{}", report_path(&turn.to_string())),
        "bug: the next attempt is delivered somewhere other than the reply's route"
    );
    assert!(
        tasks[0].name().ends_with(&format!("-extra-reply-{turn}-e1")),
        "bug: the next attempt is not named for its turn and attempt, so the queue may take it as done: {}",
        tasks[0].name()
    );
    assert_eq!(
        instance.unsent().await,
        1,
        "bug: a failed report is taken as sent"
    );
}

#[tokio::test]
async fn a_reply_not_due_or_held_by_a_live_sender_asks_cloud_tasks_to_retry() {
    let instance = Instance::boot().await;

    let held_back = instance.sell(None).await;
    let (status, answer) = instance.signed(held_back).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "bug: a reply still inside its hold closes its task, so it waits for the sweep: {answer}"
    );
    assert_eq!(
        answer["status"], "not_due",
        "bug: a reply still inside its hold is not answered as not due: {answer}"
    );

    let held = instance.sell_due().await;
    let now = Timestamp::now();
    instance
        .repos()
        .reply_ledger
        .claim_extra_reply(held, now, now + REPORT_LEASE, now - Elapsed::hours(20))
        .await
        .unwrap()
        .expect("test setup: a live sender claims the due reply");
    let (status, answer) = instance.signed(held).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "bug: a reply a live sender holds closes its task, so a sender that dies leaves it to the sweep: {answer}"
    );
    assert_eq!(
        answer["status"], "not_due",
        "bug: a reply a live sender holds is not answered as not due: {answer}"
    );

    assert!(
        instance.reports().is_empty(),
        "bug: a reply that is not due reached the provider"
    );
    assert!(
        instance.report_tasks().is_empty(),
        "bug: a delivery answered 409 also queued a report of its own"
    );
}
