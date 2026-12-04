// ABOUTME: Every tool that reads a provider hands a dead connection to the turn as a reconnect, never as words
// ABOUTME: Stored rows answer first and carry the offer and the date they stop; with none the typed error stands

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! On 2026-11-16 an athlete's Garmin session was dead. `get_activities` named
//! the disconnect with no link: its live read's typed refusal was rendered as
//! an error payload. `get_sleep_sessions` and `get_recovery_metrics` answered
//! from stored rows as if nothing had happened. Every tool here is driven over
//! the dispatch a chat turn uses, against a session service that answers `401`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::mem::replace;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use dravr_tronc::dates::{Elapsed, Timestamp};
use embacle::types::ToolCallRequest;
use futures_util::stream;
use pierre_core::errors::protocol::ProtocolError;
use pierre_core::errors::AppError;
use pierre_core::models::{
    ActivityBuilder, ConnectionStatus, ConnectionType, ReauthMark, SportType, TenantId,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::repositories::SyncCursorRow;
use pierre_llm::{
    ChatMessage, ChatProvider, ChatRequest, ChatResponse, ChatStream, FunctionDeclaration,
    LlmCapabilities, LlmProvider, StreamChunk, Tool,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_tool_runtime::guardian::TurnKey;
use pierre_tool_runtime::protocol::{UniversalExecutor, UniversalRequest, UniversalResponse};
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::tool_execution::run_tool_loop;
use pierre_tool_runtime::tool_loop_io::{ToolLoopParams, ToolLoopResult};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::common::{create_test_server_resources_with_sciotte, create_test_user};
use crate::helpers::sciotte_mock::seed_sciotte_session;

const TURN: &str = "dead-connection-turn";
const STORED_RIDE: &str = "stored-ride-1";

/// A session service that no longer honours the athlete's session.
async fn spawn_signed_out_reader() -> String {
    let app = Router::new()
        .route(
            "/auth/import-session",
            post(|| async { Json(json!({ "session_id": "dead-session" })) }),
        )
        .fallback(|| async {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "session_expired" })),
            )
        });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

struct Athlete {
    resources: Arc<ServerContext>,
    id: Uuid,
    tenant: TenantId,
}

impl Athlete {
    async fn new() -> Self {
        let resources = create_test_server_resources_with_sciotte(&spawn_signed_out_reader().await)
            .await
            .unwrap();
        let (id, user) = create_test_user(&resources.agent.database).await.unwrap();
        let tenant = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()[0]
            .id;
        Self {
            resources,
            id,
            tenant,
        }
    }

    /// A Strava session the service refuses, the platform not knowing yet.
    async fn with_signed_out_strava() -> Self {
        let athlete = Self::new().await;
        seed_sciotte_session(&athlete.resources, athlete.id, athlete.tenant).await;
        athlete.connect("sciotte").await;
        athlete
    }

    /// A Garmin session flagged dead, its sleep and recovery last synced at
    /// the instant returned.
    async fn with_flagged_garmin() -> (Self, Timestamp) {
        let athlete = Self::new().await;
        athlete.connect("sciotte_garmin").await;
        athlete.flag("sciotte_garmin").await;
        // Whole seconds: PostgreSQL keeps microseconds, so a finer stamp reads back changed.
        let stopped = Timestamp::now().trunc_subsecs(0) - Elapsed::days(7);
        for data_type in ["sleep", "recovery", "health"] {
            athlete
                .resources
                .common
                .repos
                .sync_cursors
                .upsert_sync_cursor(&SyncCursorRow {
                    id: Uuid::new_v4().to_string(),
                    user_id: athlete.id.to_string(),
                    tenant_id: athlete.tenant.to_string(),
                    provider: "garmin".to_owned(),
                    data_type: data_type.to_owned(),
                    cursor_value: None,
                    last_sync_at: Some(stopped),
                    last_sync_status: "completed".to_owned(),
                    records_synced: 1,
                    error_message: None,
                    retry_count: 0,
                    next_retry_at: None,
                })
                .await
                .unwrap();
        }
        (athlete, stopped)
    }

    async fn connect(&self, backend: &str) {
        self.resources
            .common
            .repos
            .provider_connections
            .register_connection(self.id, self.tenant, backend, &ConnectionType::Manual, None)
            .await
            .unwrap();
    }

    async fn flag(&self, backend: &str) {
        let marked = self
            .resources
            .common
            .repos
            .provider_connections
            .mark_needs_reauth(
                self.id,
                self.tenant,
                backend,
                Some("session_expired"),
                Timestamp::now() + Elapsed::seconds(1),
            )
            .await
            .unwrap();
        assert_eq!(marked, ReauthMark::Flagged);
    }

    async fn status(&self, backend: &str) -> ConnectionStatus {
        self.resources
            .common
            .repos
            .provider_connections
            .get_for_user(self.id, Some(self.tenant))
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.provider == backend)
            .expect("the connection")
            .status
    }

    async fn store_a_ride(&self) {
        let ride = ActivityBuilder::new(
            STORED_RIDE,
            "Sortie en cache",
            SportType::Ride,
            Timestamp::now() - Elapsed::days(2),
            3_600,
            "sciotte",
        )
        .distance_meters(30_000.0)
        .build();
        self.resources
            .common
            .repos
            .activity_cache
            .upsert_activities(self.id, &self.tenant, "sciotte", &[ride])
            .await
            .unwrap();
    }

    fn executor(&self) -> UniversalExecutor {
        UniversalExecutor::new(self.resources.clone())
            .with_scopes(OAuthScope::self_grant())
            .with_transport(Transport::WebApp)
            .with_conversation_id("conversation-of-the-turn".to_owned())
            .with_turn_token(TURN.to_owned())
    }

    /// `tool` as the turn's model calls it.
    async fn call(&self, tool: &str, args: Value) -> Result<UniversalResponse, ProtocolError> {
        self.call_through(self.executor(), tool, args).await
    }

    async fn call_through(
        &self,
        executor: UniversalExecutor,
        tool: &str,
        args: Value,
    ) -> Result<UniversalResponse, ProtocolError> {
        executor
            .execute_tool(UniversalRequest {
                tool_name: tool.to_owned(),
                parameters: args,
                user_id: self.id.to_string(),
                protocol: "chat".to_owned(),
                tenant_id: Some(self.tenant.to_string()),
            })
            .await
    }

    /// What `tool` answered; it must succeed.
    async fn served(&self, tool: &str, args: Value) -> Value {
        let response = self.call(tool, args).await.unwrap_or_else(|e| {
            panic!("bug: {tool} failed instead of serving what is stored: {e}")
        });
        assert!(response.success, "{tool}: {:?}", response.error);
        response.result.expect("a payload")
    }

    /// The backend the turn was left to offer, taken from the store every
    /// tool loop takes it from.
    fn offered(&self) -> Option<String> {
        let runtime: Arc<dyn ToolRuntime> = self.resources.clone();
        runtime
            .reconnect_offers()
            .take_offer(&TurnKey::new(Some(self.tenant.as_uuid()), TURN))
    }
}

fn dead_backend(answer: Result<UniversalResponse, ProtocolError>) -> Option<String> {
    answer
        .err()
        .and_then(|e| e.provider_auth_required_provider().map(ToOwned::to_owned))
}

#[tokio::test]
async fn a_refused_live_read_serves_the_stored_window_with_the_reconnect_beside_it() {
    let athlete = Athlete::with_signed_out_strava().await;
    athlete.store_a_ride().await;

    let payload = athlete
        .served("get_activities", json!({ "limit": 10, "mode": "summary" }))
        .await;

    let ids: Vec<&str> = payload["activities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert_eq!(ids, [STORED_RIDE], "{payload}");
    let offer = &payload["reconnect_required"];
    assert_eq!(offer["provider"], "strava", "{payload}");
    assert_eq!(offer["reason"], "auth", "{payload}");
    assert!(
        offer["last_synced_at"].is_string(),
        "bug: the answer does not say when the data stops: {payload}"
    );
    assert!(
        payload.get("provider_unavailable").is_none(),
        "bug: a dead connection was worded as intact: {payload}"
    );
    assert_eq!(
        athlete.offered().as_deref(),
        Some("sciotte"),
        "bug: the turn was left no connection to offer"
    );
    assert_eq!(
        athlete.status("sciotte").await,
        ConnectionStatus::NeedsReauth,
        "bug: the refused session was not flagged"
    );
}

#[tokio::test]
async fn a_refused_live_read_with_nothing_stored_raises_the_typed_signal() {
    let athlete = Athlete::with_signed_out_strava().await;
    let answer = athlete
        .call("get_activities", json!({ "limit": 10, "mode": "summary" }))
        .await;
    assert_eq!(
        dead_backend(answer).as_deref(),
        Some("sciotte"),
        "bug: a dead connection was answered in words, with nothing to reconnect it with"
    );
}

/// The headless loop never reads the typed signal: its tools answer an ACP
/// subprocess. The refusal leaves the offer under the turn, which is where
/// that loop takes it from.
#[tokio::test]
async fn a_refusal_the_loop_never_reads_leaves_the_turn_its_offer() {
    let athlete = Athlete::with_signed_out_strava().await;

    let answer = athlete
        .call("get_activities", json!({ "limit": 10, "mode": "summary" }))
        .await;

    assert_eq!(dead_backend(answer).as_deref(), Some("sciotte"));
    assert_eq!(
        athlete.offered().as_deref(),
        Some("sciotte"),
        "bug: the refusal left the turn no connection to offer"
    );
}

/// The sign-in a first connection hands over is a refusal too, and offers no
/// reconnect: nothing the athlete had has expired.
#[tokio::test]
async fn a_first_connection_leaves_the_turn_no_reconnect() {
    let athlete = Athlete::new().await;

    let answer = athlete
        .call("connect_provider", json!({ "provider": "strava" }))
        .await;

    assert!(dead_backend(answer).is_some(), "the sign-in is handed over");
    assert_eq!(athlete.offered(), None);
}

#[tokio::test]
async fn every_activity_tool_raises_the_typed_signal_when_nothing_is_stored() {
    let asks = [
        ("get_athlete", json!({})),
        ("analyze_training_load", json!({})),
        ("calculate_fitness_score", json!({})),
        (
            "detect_patterns",
            json!({ "pattern_type": "training_blocks" }),
        ),
        (
            "analyze_performance_trends",
            json!({ "metric": "pace", "timeframe": "month" }),
        ),
        ("generate_recommendations", json!({})),
        (
            "predict_performance",
            json!({ "target_sport": "run", "target_distance": 10_000.0 }),
        ),
        ("get_activity_intelligence", json!({ "activity_id": "42" })),
        ("analyze_activity", json!({ "activity_id": "42" })),
        ("calculate_metrics", json!({ "activity_id": "42" })),
        (
            "compare_activities",
            json!({ "activity_id": "42", "comparison_type": "similar_activities" }),
        ),
        ("analyze_weather_impact", json!({ "activity_id": "42" })),
        ("suggest_goals", json!({})),
        (
            "analyze_goal_feasibility",
            json!({ "goal_type": "distance", "target_value": 100.0, "timeframe_days": 30 }),
        ),
    ];
    let mut swallowed = Vec::new();
    for (tool, args) in asks {
        // One athlete a tool: the first refusal flags the connection.
        let athlete = Athlete::with_signed_out_strava().await;
        let answer = athlete.call(tool, args).await;
        let said = format!("{answer:?}");
        if dead_backend(answer).as_deref() != Some("sciotte") {
            swallowed.push(format!("{tool}: {said}"));
        }
    }
    assert!(
        swallowed.is_empty(),
        "bug: tools answered a dead connection in words:\n{}",
        swallowed.join("\n")
    );
}

#[tokio::test]
async fn an_analytics_tool_serves_the_stored_activities_with_the_offer() {
    let athlete = Athlete::with_signed_out_strava().await;
    athlete.store_a_ride().await;
    let payload = athlete.served("calculate_fitness_score", json!({})).await;
    assert_eq!(
        payload["reconnect_required"]["disconnected"], "strava",
        "bug: stored activities answered as if they were live: {payload}"
    );
    assert!(
        !payload["reconnect_required"]
            .to_string()
            .contains("sciotte"),
        "bug: the model reads the backend's name: {payload}"
    );
    assert_eq!(athlete.offered().as_deref(), Some("sciotte"));
}

#[tokio::test]
async fn stored_wellness_says_its_source_died_and_when_its_data_stops() {
    let (athlete, stopped) = Athlete::with_flagged_garmin().await;
    for tool in [
        "get_sleep_sessions",
        "get_recovery_metrics",
        "get_health_snapshots",
    ] {
        for format in ["json", "toon"] {
            let payload = athlete.served(tool, json!({ "format": format })).await;
            let offer = &payload["reconnect_required"];
            assert_eq!(
                offer["disconnected"], "garmin",
                "{tool} {format}: {payload}"
            );
            assert_eq!(
                offer["last_synced_at"],
                stopped.to_rfc3339(),
                "{tool} {format}: the date the data stops: {payload}"
            );
            assert!(
                !payload.to_string().contains("sciotte"),
                "{tool} {format}: the model reads the backend's name: {payload}"
            );
            assert_eq!(
                athlete.offered().as_deref(),
                Some("sciotte_garmin"),
                "bug: {tool} {format} left the turn nothing to reconnect"
            );
        }
    }
}

#[tokio::test]
async fn the_status_and_sync_tools_offer_the_reconnect_they_report() {
    let (athlete, _) = Athlete::with_flagged_garmin().await;
    athlete.served("get_connection_status", json!({})).await;
    assert_eq!(
        athlete.offered().as_deref(),
        Some("sciotte_garmin"),
        "bug: an athlete told Garmin is disconnected was handed nothing to reconnect it with"
    );
    athlete.served("get_data_freshness", json!({})).await;
    assert_eq!(athlete.offered().as_deref(), Some("sciotte_garmin"));
    let refresh = athlete
        .call("refresh_provider_data", json!({ "provider": "garmin" }))
        .await;
    assert_eq!(
        dead_backend(refresh).as_deref(),
        Some("sciotte_garmin"),
        "bug: a sync of a disconnected provider was reported as started"
    );
}

#[tokio::test]
async fn a_healthy_athlete_and_a_one_shot_call_are_offered_nothing() {
    let (athlete, _) = Athlete::with_flagged_garmin().await;
    // A one-shot call answers no turn: its result says so, nothing is held.
    let one_shot = UniversalExecutor::new(athlete.resources.clone())
        .with_scopes(OAuthScope::self_grant())
        .with_transport(Transport::WebApp);
    let response = athlete
        .call_through(one_shot, "get_sleep_sessions", json!({}))
        .await
        .unwrap();
    assert_eq!(
        response.result.unwrap()["reconnect_required"]["disconnected"],
        "garmin"
    );
    assert_eq!(athlete.offered(), None);

    athlete
        .resources
        .common
        .repos
        .provider_connections
        .mark_active(athlete.id, athlete.tenant, "sciotte_garmin")
        .await
        .unwrap();
    let payload = athlete.served("get_sleep_sessions", json!({})).await;
    assert!(
        payload.get("reconnect_required").is_none(),
        "bug: a live connection is asked to reconnect: {payload}"
    );
    assert_eq!(athlete.offered(), None);
}

/// Calls the sleep and the status tools in one round, then answers.
struct SleepThenAnswer {
    asked: Mutex<bool>,
    native: bool,
    models: Vec<String>,
}

const ANSWER: &str = "Tu as bien dormi.";

#[async_trait]
impl LlmProvider for SleepThenAnswer {
    fn name(&self) -> &'static str {
        "sleep_then_answer"
    }
    fn display_name(&self) -> &'static str {
        "Sleep then answer"
    }
    fn capabilities(&self) -> LlmCapabilities {
        if self.native {
            LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
        } else {
            LlmCapabilities::SYSTEM_MESSAGES
        }
    }
    fn default_model(&self) -> &'static str {
        "round-model"
    }
    fn available_models(&self) -> &[String] {
        &self.models
    }
    async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, AppError> {
        let first = {
            let mut asked = self.asked.lock().unwrap();
            !replace(&mut *asked, true)
        };
        let names = ["get_sleep_sessions", "search_recipes"];
        let (content, tool_calls) = match (first, self.native) {
            (false, _) => (ANSWER.to_owned(), None),
            (true, true) => (
                String::new(),
                Some(
                    names
                        .iter()
                        .map(|name| ToolCallRequest {
                            id: format!("call-{name}"),
                            function_name: (*name).to_owned(),
                            arguments: json!({}),
                        })
                        .collect(),
                ),
            ),
            (true, false) => (
                names
                    .iter()
                    .map(|name| {
                        format!(
                            "<tool_call>{}</tool_call>",
                            json!({ "name": name, "arguments": {} })
                        )
                    })
                    .collect::<Vec<_>>()
                    .concat(),
                None,
            ),
        };
        Ok(ChatResponse {
            replay_blocks: None,
            content,
            model: "round-model".to_owned(),
            usage: None,
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls,
        })
    }
    async fn complete_stream(&self, request: &ChatRequest) -> Result<ChatStream, AppError> {
        let response = self.complete(request).await?;
        let chunk = StreamChunk {
            delta: response.content,
            is_final: true,
            finish_reason: response.finish_reason,
        };
        Ok(Box::pin(stream::once(async move { Ok(chunk) })))
    }
    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

async fn run_round(athlete: &Athlete, native: bool) -> ToolLoopResult {
    let chat_provider = ChatProvider::Custom(Arc::new(SleepThenAnswer {
        asked: Mutex::new(false),
        native,
        models: vec!["round-model".to_owned()],
    }));
    let tools = Tool {
        function_declarations: ["get_sleep_sessions", "search_recipes"]
            .into_iter()
            .map(|name| {
                FunctionDeclaration::new(
                    name.to_owned(),
                    "A tool of the turn".to_owned(),
                    Some(json!({ "type": "object", "properties": {} })),
                )
            })
            .collect(),
    };
    let user = athlete.id.to_string();
    let params = ToolLoopParams {
        provider: &chat_provider,
        executor: Arc::new(athlete.executor()),
        tools: &tools,
        model: "round-model",
        user_id: &user,
        tenant_id: athlete.tenant,
        max_iterations: 3,
        call_recorder: None,
        tool_message_recorder: None,
        temperature: None,
        stream_sink: None,
        mcp_servers: Vec::new(),
    };
    let mut messages = vec![
        ChatMessage::system("You are a test coach."),
        ChatMessage::user("j'ai bien dormi ?"),
    ];
    run_tool_loop(&params, &mut messages)
        .await
        .expect("the round completes")
}

/// One tool over a dead connection, another beside it: the agent's answer
/// stands and the turn carries the offer out of the loop, whichever loop ran.
#[tokio::test]
async fn a_round_over_a_dead_connection_keeps_its_answer_and_carries_the_offer() {
    for native in [true, false] {
        let (athlete, _) = Athlete::with_flagged_garmin().await;
        let result = run_round(&athlete, native).await;
        assert_eq!(result.content, ANSWER, "native={native}");
        assert_eq!(
            result.served_without_provider.as_deref(),
            Some("sciotte_garmin"),
            "bug: the turn lost the reconnect its tool served without (native={native})"
        );
        assert_eq!(result.pending_provider_auth_required, None);
    }
}
