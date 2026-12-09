// ABOUTME: An agent picked mid-session must reach the conversation the athlete is already in
// ABOUTME: Drives two real Telegram webhook turns with an activation between them
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    missing_docs,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::uninlined_format_args
)]

//! A messaging channel holds ONE long-lived conversation per athlete. The agent
//! was bound only when that conversation was created, so activating a different
//! one changed nothing the athlete could see — the previous agent kept
//! answering until `/reset` forged a fresh conversation, which is why `/reset`
//! became the way to change agent, at the cost of the whole thread.
//!
//! Two webhook turns with an activation between them is the smallest fixture
//! that can tell the fix from the bug: turn one opens the conversation, the
//! activation moves `tenant_users.selected_agent_id`, turn two must carry the
//! new agent on the SAME conversation row.

#[cfg(feature = "client-messaging")]
mod agent_rebind_tests {
    use crate::common::create_test_server_resources_with_llm;
    use crate::helpers::axum_test::AxumTestRequest;
    use async_trait::async_trait;
    use axum::http::StatusCode;
    use dravr_tronc::dates::Timestamp;
    use futures_util::stream;
    use pierre_core::errors::AppError;
    use pierre_core::llm::{
        ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk,
        TokenUsage,
    };
    use pierre_core::models::agents::{AgentCategory, AgentVisibility, CreateSystemAgentRequest};
    use pierre_core::models::{ConnectionType, Tenant, TenantId, User, UserStatus};
    use pierre_database::backends::factory::{Database, DatabaseBackend};
    use pierre_database::backends::{
        CreateChannelLinkParams, MessagingRepository, UpsertChannelConfigParams,
    };
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use pierre_test_support::account::accept_current_terms;
    use serde_json::json;
    use serial_test::serial;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::task::spawn_blocking;
    use tokio::time::sleep;
    use uuid::Uuid;

    /// Deterministic offline LLM. The counter marks how many turns completed,
    /// which is what the polls below wait on.
    struct MockLlm {
        calls: Arc<AtomicUsize>,
    }

    impl MockLlm {
        fn new() -> Self {
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
        fn counter(&self) -> Arc<AtomicUsize> {
            Arc::clone(&self.calls)
        }
    }

    #[async_trait]
    impl LlmProvider for MockLlm {
        fn name(&self) -> &'static str {
            "mock"
        }
        fn display_name(&self) -> &'static str {
            "Mock LLM (tests)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::STREAMING
                | LlmCapabilities::FUNCTION_CALLING
                | LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            "mock-model"
        }
        fn available_models(&self) -> &[String] {
            &[]
        }
        async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, AppError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ChatResponse {
                replay_blocks: None,
                content: "Bien reçu.".to_owned(),
                model: "mock-model".to_owned(),
                usage: Some(TokenUsage::new(10, 3, 13)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }
        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(Box::pin(stream::iter(vec![Ok(StreamChunk {
                delta: "Bien reçu.".to_owned(),
                is_final: true,
                finish_reason: Some("stop".to_owned()),
            })])))
        }
        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    async fn create_user_with_own_tenant(
        resources: &ServerContext,
        email: &str,
    ) -> (Uuid, TenantId) {
        let password_hash =
            spawn_blocking(|| bcrypt::hash("Rebind123!", bcrypt::DEFAULT_COST).unwrap())
                .await
                .unwrap();
        let mut user = User::new(
            email.to_owned(),
            password_hash,
            Some("Rebind Athlete".to_owned()),
        );
        user.user_status = UserStatus::Active;
        user.approved_by = Some(user.id);
        user.approved_at = Some(Timestamp::now());
        let user_id = user.id;
        resources.common.repos.users.create(&user).await.unwrap();
        accept_current_terms(&resources.common.repos, user_id)
            .await
            .unwrap();

        let tenant_id = TenantId::generate();
        let tenant = Tenant {
            id: tenant_id,
            name: format!("Rebind Tenant {email}"),
            slug: format!("rebind-tenant-{tenant_id}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user_id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        };
        resources
            .common
            .repos
            .tenants
            .create(&tenant)
            .await
            .unwrap();
        resources
            .common
            .repos
            .users
            .update_tenant_id(user_id, tenant_id)
            .await
            .unwrap();
        (user_id, tenant_id)
    }

    /// Wait until at least `n` turns have reached the LLM.
    async fn wait_for_turns(calls: &Arc<AtomicUsize>, n: usize) -> bool {
        for _ in 0..60 {
            if calls.load(Ordering::SeqCst) >= n {
                return true;
            }
            sleep(Duration::from_millis(200)).await;
        }
        false
    }

    /// The conversation id the messaging session points at, once it exists.
    async fn session_conversation_id(resources: &ServerContext, user_id: Uuid) -> Option<String> {
        // `messaging_sessions.user_id` is a `uuid` column on PostgreSQL and text
        // on SQLite; the cast lets one bound text id serve both.
        optional_text(
            &resources.agent.database,
            "SELECT pierre_conversation_id FROM messaging_sessions \
             WHERE CAST(user_id AS TEXT) = $1",
            &user_id.to_string(),
        )
        .await
    }

    async fn conversation_agent(
        resources: &ServerContext,
        conversation_id: &str,
    ) -> Option<String> {
        optional_text(
            &resources.agent.database,
            "SELECT agent_id FROM chat_conversations WHERE id = $1",
            conversation_id,
        )
        .await
    }

    async fn conversation_title(
        resources: &ServerContext,
        conversation_id: &str,
    ) -> Option<String> {
        optional_text(
            &resources.agent.database,
            "SELECT title FROM chat_conversations WHERE id = $1",
            conversation_id,
        )
        .await
    }

    /// A system agent in `tenant_id`, created by `user_id` — not selected.
    async fn system_agent(
        resources: &ServerContext,
        user_id: Uuid,
        tenant_id: TenantId,
        title: &str,
    ) -> String {
        resources
            .common
            .repos
            .agents
            .create_system_agent(
                user_id,
                tenant_id,
                &CreateSystemAgentRequest {
                    title: title.to_owned(),
                    description: None,
                    system_prompt: format!("Tu es {title}."),
                    category: AgentCategory::Training,
                    tags: vec![],
                    sample_prompts: vec![],
                    visibility: AgentVisibility::Global,
                },
            )
            .await
            .unwrap()
            .id
            .to_string()
    }

    /// One private-chat Telegram turn from `sender_id`.
    async fn dm_turn(resources: &Arc<ServerContext>, secret: &str, update_id: i64, text: &str) {
        let router = MessagingRoutes::routes(Arc::clone(resources));
        let resp = AxumTestRequest::post("/api/messaging/webhook/telegram")
            .header("content-type", "application/json")
            .header("x-telegram-bot-api-secret-token", secret)
            .json(&json!({
                "update_id": update_id,
                "message": {
                    "message_id": update_id,
                    "from": { "id": 78, "first_name": "Fallback" },
                    "chat": { "id": 78, "type": "private" },
                    "text": text
                }
            }))
            .send(router)
            .await;
        assert_eq!(resp.status_code(), StatusCode::OK);
    }

    /// A DM is 1 athlete + 1 agent. An athlete who never picked one used to
    /// get a thread with no agent at all — answered by the house prompt, with
    /// nothing to name the row after — because only the room bootstrap fell
    /// back to the tenant's system agent. The forge, the rebind and the stored
    /// title all follow that fallback now.
    #[tokio::test]
    #[serial]
    async fn a_dm_with_no_selection_takes_the_system_agent_and_its_name() {
        let mock = MockLlm::new();
        let calls = mock.counter();
        let resources = create_test_server_resources_with_llm(Arc::new(mock))
            .await
            .unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) =
            create_user_with_own_tenant(&resources, "fallback_athlete@example.com").await;
        resources
            .common
            .repos
            .provider_connections
            .register_connection(
                user_id,
                tenant_id,
                "synthetic",
                &ConnectionType::Synthetic,
                None,
            )
            .await
            .unwrap();
        let tg_secret = "fallback_tg_secret";
        db.upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            channel_type: "telegram",
            api_key: None,
            api_secret: None,
            webhook_secret: Some(tg_secret),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: Some("12345:FALLBACK_BOT"),
            is_active: true,
        })
        .await
        .unwrap();
        db.create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: &user_id.to_string(),
            channel_type: "telegram",
            channel_user_id: "78",
            display_name: Some("Fallback Sender"),
        })
        .await
        .unwrap();

        // The tenant's one system agent — present, never selected.
        let house = system_agent(&resources, user_id, tenant_id, "Agent Maison").await;

        // Turn 1 — opens the session with no selection: the thread binds to
        // the system agent and is named after it.
        dm_turn(&resources, tg_secret, 8001, "Salut").await;
        assert!(
            wait_for_turns(&calls, 1).await,
            "first turn never reached the LLM"
        );
        let conversation_id = session_conversation_id(&resources, user_id)
            .await
            .expect("turn 1 must have opened a conversation");
        assert_eq!(
            conversation_agent(&resources, &conversation_id)
                .await
                .as_deref(),
            Some(house.as_str()),
            "a DM forged with no selection must bind the tenant's system agent, as a room does"
        );
        assert_eq!(
            conversation_title(&resources, &conversation_id)
                .await
                .as_deref(),
            Some("Agent Maison"),
            "a 1:1 thread is titled with its agent's name, which is what both clients print"
        );

        // The athlete picks a second agent; the same thread follows, name
        // included.
        let picked = system_agent(&resources, user_id, tenant_id, "Agent Marathon").await;
        resources
            .common
            .repos
            .agents
            .activate_agent(&picked, user_id, tenant_id)
            .await
            .unwrap()
            .expect("activation must resolve the agent");
        dm_turn(&resources, tg_secret, 8002, "Analyse ma charge").await;
        assert!(
            wait_for_turns(&calls, 2).await,
            "second turn never reached the LLM"
        );
        assert_eq!(
            conversation_agent(&resources, &conversation_id)
                .await
                .as_deref(),
            Some(picked.as_str())
        );
        assert_eq!(
            conversation_title(&resources, &conversation_id)
                .await
                .as_deref(),
            Some("Agent Marathon"),
            "a title that named the previous agent follows the rebind"
        );

        // A title the athlete typed is theirs: the next rebind leaves it.
        resources
            .common
            .repos
            .chat
            .update_conversation_title(
                &conversation_id,
                &user_id.to_string(),
                tenant_id,
                "Bloc hivernal",
            )
            .await
            .unwrap();

        // Deselecting no longer strands the thread without an agent: it falls
        // back to the tenant's system agent, the newest first, like a forge.
        assert!(resources
            .common
            .repos
            .agents
            .deactivate_agent(user_id, tenant_id)
            .await
            .unwrap());
        dm_turn(&resources, tg_secret, 8003, "Et maintenant ?").await;
        assert!(
            wait_for_turns(&calls, 3).await,
            "third turn never reached the LLM"
        );
        let after_deselect = conversation_agent(&resources, &conversation_id).await;
        assert!(
            after_deselect.is_some(),
            "deselection must fall back to a system agent, never to no agent"
        );
        assert_eq!(
            conversation_title(&resources, &conversation_id)
                .await
                .as_deref(),
            Some("Bloc hivernal"),
            "a typed title is never restamped"
        );
    }

    /// One nullable text column selected by `sql` with `$1` bound to `bind`,
    /// on whichever backend the test database is.
    async fn optional_text(db: &Database, sql: &'static str, bind: &str) -> Option<String> {
        let row: Option<(Option<String>,)> = match db.backend() {
            DatabaseBackend::SQLite(sqlite) => sqlx::query_as(sql)
                .bind(bind)
                .fetch_optional(sqlite.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => sqlx::query_as(sql)
                .bind(bind)
                .fetch_optional(pg.pool())
                .await
                .unwrap(),
        };
        row.and_then(|r| r.0)
    }

    #[tokio::test]
    #[serial]
    async fn activating_an_agent_rebinds_the_live_messaging_conversation() {
        let mock = MockLlm::new();
        let calls = mock.counter();
        let resources = create_test_server_resources_with_llm(Arc::new(mock))
            .await
            .unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) =
            create_user_with_own_tenant(&resources, "rebind_athlete@example.com").await;
        resources
            .common
            .repos
            .provider_connections
            .register_connection(
                user_id,
                tenant_id,
                "synthetic",
                &ConnectionType::Synthetic,
                None,
            )
            .await
            .unwrap();

        let tg_secret = "rebind_tg_secret";
        db.upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            channel_type: "telegram",
            api_key: None,
            api_secret: None,
            webhook_secret: Some(tg_secret),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: Some("12345:REBIND_BOT"),
            is_active: true,
        })
        .await
        .unwrap();

        let sender_id = "77";
        db.create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: &user_id.to_string(),
            channel_type: "telegram",
            channel_user_id: sender_id,
            display_name: Some("Rebind Sender"),
        })
        .await
        .unwrap();

        // Turn 1 — opens the session and its one conversation, with no agent
        // selected yet.
        let router = MessagingRoutes::routes(Arc::clone(&resources));
        let resp = AxumTestRequest::post("/api/messaging/webhook/telegram")
            .header("content-type", "application/json")
            .header("x-telegram-bot-api-secret-token", tg_secret)
            .json(&json!({
                "update_id": 7001,
                "message": {
                    "message_id": 1,
                    "from": { "id": 77, "first_name": "Rebind" },
                    "chat": { "id": 77, "type": "private" },
                    "text": "Salut"
                }
            }))
            .send(router)
            .await;
        assert_eq!(resp.status_code(), StatusCode::OK);
        assert!(
            wait_for_turns(&calls, 1).await,
            "first turn never reached the LLM"
        );

        let conversation_id = session_conversation_id(&resources, user_id)
            .await
            .expect("turn 1 must have opened a conversation");
        assert_eq!(
            conversation_agent(&resources, &conversation_id).await,
            None,
            "fixture precondition: no coach selected before the activation"
        );

        // The athlete picks an agent — exactly what /agents does.
        let agent = resources
            .common
            .repos
            .agents
            .create_system_agent(
                user_id,
                tenant_id,
                &CreateSystemAgentRequest {
                    title: "Agent Marathon".to_owned(),
                    description: None,
                    system_prompt: "Tu es un coach marathon.".to_owned(),
                    category: AgentCategory::Training,
                    tags: vec![],
                    sample_prompts: vec![],
                    visibility: AgentVisibility::Global,
                },
            )
            .await
            .unwrap();
        let agent_id = agent.id.to_string();
        resources
            .common
            .repos
            .agents
            .activate_agent(&agent_id, user_id, tenant_id)
            .await
            .unwrap()
            .expect("activation must resolve the coach");

        // Turn 2 — same session, same conversation, new agent.
        let router = MessagingRoutes::routes(Arc::clone(&resources));
        let resp = AxumTestRequest::post("/api/messaging/webhook/telegram")
            .header("content-type", "application/json")
            .header("x-telegram-bot-api-secret-token", tg_secret)
            .json(&json!({
                "update_id": 7002,
                "message": {
                    "message_id": 2,
                    "from": { "id": 77, "first_name": "Rebind" },
                    "chat": { "id": 77, "type": "private" },
                    "text": "Analyse ma charge"
                }
            }))
            .send(router)
            .await;
        assert_eq!(resp.status_code(), StatusCode::OK);
        assert!(
            wait_for_turns(&calls, 2).await,
            "second turn never reached the LLM"
        );

        // The thread survived: still the same conversation row.
        assert_eq!(
            session_conversation_id(&resources, user_id)
                .await
                .as_deref(),
            Some(conversation_id.as_str()),
            "the rebind must reuse the conversation, not forge a new one — forging is /reset"
        );
        // And it now belongs to the agent the athlete picked. Before the fix this
        // stayed NULL for the life of the session.
        assert_eq!(
            conversation_agent(&resources, &conversation_id).await,
            Some(agent_id.clone()),
            "the selected coach must reach the conversation already in flight"
        );
    }
}
