// ABOUTME: An A2A tool message is held to the usage caps an /mcp tool call is: refused past one, served under it
// ABOUTME: Drives the real A2A router over the shared counters, blocking and streaming, and reads what a served call charges

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#2196: `/mcp` and A2A pass a direct tool call through one check,
//! `pierre_services::quota_policy::check_tool_call`. A refused message opens
//! no task and answers as A2A's other spent budgets do: 429, `Retry-After`,
//! and the `RATE_LIMIT_EXCEEDED` reason.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::Router;
use pierre_core::models::TenantId;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_runtime_context::default_admin_config;
use pierre_services::usage_counter::UsageCounterService;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::a2a_cross_user_isolation_test::a2a_router_from;
use crate::coach_athlete_reads_test::{run, UPLOAD};
use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};

/// A read-only tool that needs no provider connection, so only a cap can
/// refuse the call.
const HARMLESS_TOOL: &str = "get_connection_status";
/// Past any tier's cap, burst included.
const PAST_ANY_CAP: i64 = 1_000_000;
/// Breaks the read the caps make, on either backend.
const DROP_COUNTERS: &str = "DROP TABLE usage_counters";

struct Fixture {
    resources: Arc<ServerContext>,
    routes: Router,
    bearer: String,
    user_id: Uuid,
    tenant: TenantId,
}

async fn fixture(email: &str) -> Fixture {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user, bearer) = common::create_test_mcp_tenant(&resources, email)
        .await
        .unwrap();
    let tenants = resources
        .common
        .repos
        .tenants
        .list_for_user(user.id)
        .await
        .unwrap();
    Fixture {
        routes: a2a_router_from(&resources),
        bearer,
        user_id: user.id,
        tenant: tenants.first().expect("the athlete's tenant").id,
        resources,
    }
}

impl Fixture {
    fn counters(&self) -> UsageCounterService<'_> {
        UsageCounterService::new(
            self.resources.common.repos.usage_counters.as_ref(),
            default_admin_config(),
        )
    }

    async fn spend(&self, counter: &str) {
        self.counters()
            .increment(
                &self.tenant.to_string(),
                &self.user_id.to_string(),
                counter,
                PAST_ANY_CAP,
            )
            .await
            .unwrap();
    }

    async fn spent(&self, counter: &str) -> i64 {
        self.counters()
            .get_current(&self.tenant.to_string(), &self.user_id.to_string(), counter)
            .await
            .unwrap()
    }

    fn request(&self, method: &str, params: &Value) -> AxumTestRequest {
        AxumTestRequest::post("/a2a/jsonrpc")
            .header("A2A-Version", "1.0")
            .header("Authorization", &format!("Bearer {}", self.bearer))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
    }

    /// `method` carrying one call of `tool` with `parameters`.
    async fn send(&self, method: &str, tool: &str, parameters: Value) -> AxumTestResponse {
        let params = json!({ "message": {
            "messageId": Uuid::new_v4().to_string(),
            "role": "ROLE_USER",
            "parts": [{ "data": { "tool_name": tool, "parameters": parameters } }],
        } });
        self.request(method, &params)
            .send(self.routes.clone())
            .await
    }

    /// How many tasks the athlete's app holds.
    async fn tasks(&self) -> usize {
        let listed: Value = self
            .request("ListTasks", &json!({}))
            .send(self.routes.clone())
            .await
            .json();
        listed["result"]["tasks"].as_array().unwrap().len()
    }
}

/// `response` is A2A's answer to a spent budget.
fn assert_rate_limited(response: AxumTestResponse) {
    assert_eq!(
        response.status(),
        429,
        "bug: a spent cap is not answered as a rate limit"
    );
    assert!(
        response.header("retry-after").is_some(),
        "a spent cap says when to come back"
    );
    let body: Value = response.json();
    assert_eq!(
        body["error"]["data"][0]["reason"], "RATE_LIMIT_EXCEEDED",
        "{body}"
    );
}

#[tokio::test]
async fn a_tool_message_is_served_under_the_tool_cap_and_refused_past_it() {
    let fx = fixture("a2a-quota-tools@example.com").await;

    let served: Value = fx
        .send("SendMessage", HARMLESS_TOOL, json!({}))
        .await
        .json();
    assert_eq!(
        served["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "with calls left the message is served: {served}"
    );
    assert_eq!(
        fx.tasks().await,
        1,
        "bug: a served message does not open exactly one task"
    );

    fx.spend("daily_tool_calls").await;
    for method in ["SendMessage", "SendStreamingMessage"] {
        assert_rate_limited(fx.send(method, HARMLESS_TOOL, json!({})).await);
    }
    assert_eq!(fx.tasks().await, 1, "a refused message opens no task");
}

/// The activity-mode counters stop `get_activities` in the spent mode alone.
#[tokio::test]
async fn a_spent_activity_mode_refuses_that_mode_and_no_other_call() {
    let fx = fixture("a2a-quota-mode@example.com").await;
    fx.spend("daily_activity_detailed").await;

    assert_rate_limited(
        fx.send(
            "SendMessage",
            "get_activities",
            json!({ "mode": "detailed" }),
        )
        .await,
    );
    assert_eq!(fx.tasks().await, 0, "a refused message opens no task");

    for (tool, parameters) in [("get_activities", json!({})), (HARMLESS_TOOL, json!({}))] {
        let response = fx.send("SendMessage", tool, parameters).await;
        assert_eq!(response.status(), 200, "{tool}");
        let body: Value = response.json();
        assert!(body["result"]["task"]["id"].is_string(), "{tool}: {body}");
    }
}

#[tokio::test]
async fn a_served_activity_read_is_charged_once_on_its_mode() {
    let fx = fixture("a2a-quota-charge@example.com").await;
    fx.resources
        .common
        .repos
        .activity_cache
        .upsert_activities(fx.user_id, &fx.tenant, UPLOAD, &[run("upload-1", 1)])
        .await
        .unwrap();

    let served: Value = fx
        .send(
            "SendMessage",
            "get_activities",
            json!({ "provider": UPLOAD, "mode": "detailed" }),
        )
        .await
        .json();
    assert_eq!(
        served["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "{served}"
    );
    assert_eq!(
        fx.spent("daily_activity_detailed").await,
        1,
        "bug: a detailed read is not charged once on the day"
    );
    assert_eq!(
        fx.spent("weekly_activity_detailed").await,
        1,
        "bug: a detailed read is not charged once on the week"
    );
    assert_eq!(
        fx.spent("daily_activity_summary").await,
        0,
        "bug: a detailed read is charged on the summary counter"
    );

    fx.send("SendMessage", HARMLESS_TOOL, json!({})).await;
    assert_eq!(
        fx.spent("daily_activity_detailed").await,
        1,
        "another tool charges no activity read"
    );
}

/// Caps that cannot be read refuse the call, as on `/mcp`, and are not
/// reported as spent.
#[tokio::test]
async fn unreadable_caps_refuse_the_message_without_calling_them_spent() {
    let fx = fixture("a2a-quota-unread@example.com").await;
    match fx.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(DROP_COUNTERS).execute(db.pool()).await.unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(DROP_COUNTERS).execute(db.pool()).await.unwrap();
        }
    }

    let response = fx.send("SendMessage", HARMLESS_TOOL, json!({})).await;
    assert_ne!(
        response.status(),
        429,
        "bug: caps that could not be read are reported as spent"
    );
    let body: Value = response.json();
    assert!(body["result"].is_null(), "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("could not be verified")),
        "{body}"
    );
    assert_eq!(fx.tasks().await, 0, "a refused message opens no task");
}
