// ABOUTME: Full-pipeline e2e for capability-failure recovery — a fabricated "can't access your data"
// ABOUTME: reply is either re-asked away with verified data or replaced by the reconnect re-challenge

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Regression guard for the live 2026-07-24 / 2026-08-11 Telegram incidents:
//! the agent answered « Je ne suis pas capable d'accéder à tes données
//! d'activité en ce moment (problème de connexion de mon côté) » on turns
//! with **zero tool calls** while every session read in the surrounding weeks was
//! green. The fabricated apology reached the user, was persisted, and
//! replayed — teaching the model its data access was broken.
//!
//! The capability-recovery stage adjudicates such a claim with one real
//! read-only `get_activities` fetch:
//!
//! - fetch succeeds → the claim is disproven; one re-ask with the fetched
//!   data replaces the apology (`fabricated_claim_with_working_provider…`).
//! - fetch needs re-auth → the claim was right but useless; the auth-recovery
//!   stage replaces it with the localized reconnect link so the athlete gets
//!   an actionable re-challenge (`fabricated_claim_with_dead_provider…`).

#[cfg(feature = "client-messaging")]
mod capability_recovery {
    use crate::common::{
        create_test_server_resources_with_llm, create_test_server_resources_with_llm_and_config,
        test_server_config_with_sciotte,
    };
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::helpers::sciotte_mock::{seed_sciotte_session, spawn_mock_session_reader};
    use async_trait::async_trait;
    use axum::http::StatusCode;
    use dravr_tronc::dates::Timestamp;
    use embacle::types::{ToolCallRequest, ToolChoice};
    use futures_util::stream;
    use hmac::{Hmac, Mac};
    use pierre_chat_pipeline::{
        CommandPersistence, InputSource, PipelineHooks, SurfaceId, SurfaceProfile, SurfaceRequest,
        TurnOrigin, TurnRequest,
    };
    use pierre_core::errors::AppError;
    use pierre_core::llm::{
        ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk,
        TokenUsage,
    };
    use pierre_core::models::{ConnectionType, ConversationTurnId, PostPurpose};
    use pierre_core::models::{Tenant, TenantId, User, UserStatus, WITHHELD_REPLY_FINISH_REASON};
    use pierre_core::permissions::scopes::OAuthScope;
    use pierre_core::permissions::UserRole;
    use pierre_core::transport::Transport;
    use pierre_database::backends::factory::{Database, DatabaseBackend};
    use pierre_database::backends::{
        CreateChannelLinkParams, MessagingRepository, UpsertChannelConfigParams,
    };
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use pierre_providers::ai_scope::Provenance;
    use pierre_test_support::account::accept_current_terms;
    use serde_json::json;
    use serial_test::serial;
    use sha2::Sha256;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::task::spawn_blocking;
    use tokio::time::sleep;
    use uuid::Uuid;

    /// The verbatim first sentence of the 2026-08-11 live incident.
    const FABRICATED_CLAIM: &str =
        "Je ne suis pas capable d'accéder à tes données d'activité en ce moment (problème de \
         connexion de mon côté) — je ne veux pas inventer des chiffres.";

    /// The clean coaching reply the re-ask must surface instead.
    const CLEAN_REPLY: &str =
        "Parfait — basé sur tes 5 dernières sorties: 45 min de vélo facile ce soir, bol de riz \
         au tofu après.";

    /// The two lead sentences the prefetch prepends to an injected activity
    /// block. Seeing either in the request proves the athlete's data reached
    /// the model before it answered, rather than after.
    use pierre_chat_pipeline::stages::prefetch::{REFRESH_GROUNDING_LEAD, STARTUP_GROUNDING_LEAD};

    /// A substring of the stage's re-ask instruction; seeing it in the request
    /// proves the verification data actually reached the wire.
    const REASK_MARKER: &str = "fetched successfully on your behalf";

    /// A re-ask reply that passes the capability-claim check and still carries
    /// raw tool-call scaffolding — the shape a re-challenged provider actually
    /// produced on 2026-08-18, when the athlete received this verbatim.
    const REASK_WITH_SCAFFOLDING: &str = concat!(
        "<tool_call>\n",
        r#"{"name": "get_activities", "arguments": {"after": 1784563200, "limit": 100}}"#,
        "\n</tool_call>",
    );

    /// Deterministic provider reproducing the incident shape: the main turn
    /// fabricates the access-failure apology; the recovery re-ask (recognised
    /// by the instruction appended after the verified tool result) answers
    /// cleanly, as the live model does once real data is in hand.
    struct ClaimThenCleanMockProvider;

    /// Fabricates a capability failure, then answers the re-ask with raw
    /// `<tool_call>` scaffolding instead of prose.
    struct ClaimThenScaffoldingMockProvider;

    #[async_trait]
    impl LlmProvider for ClaimThenScaffoldingMockProvider {
        fn name(&self) -> &'static str {
            "claim_then_scaffolding_mock"
        }
        fn display_name(&self) -> &'static str {
            "Claim-then-scaffolding Mock LLM (capability-recovery e2e)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            "mock-model"
        }
        fn available_models(&self) -> &[String] {
            &[]
        }

        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
            let is_reask = request
                .messages
                .iter()
                .any(|m| m.content.contains(REASK_MARKER));
            let content = if is_reask {
                REASK_WITH_SCAFFOLDING
            } else {
                FABRICATED_CLAIM
            };
            Ok(ChatResponse {
                replay_blocks: None,
                content: content.to_owned(),
                model: "mock-model".to_owned(),
                usage: Some(TokenUsage::new(30, 40, 70)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            Err(AppError::internal("streaming not used by this test"))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    #[async_trait]
    impl LlmProvider for ClaimThenCleanMockProvider {
        fn name(&self) -> &'static str {
            "claim_then_clean_mock"
        }
        fn display_name(&self) -> &'static str {
            "Claim-then-clean Mock LLM (capability-recovery e2e)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            "mock-model"
        }
        fn available_models(&self) -> &[String] {
            &[]
        }

        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
            let is_reask = request
                .messages
                .iter()
                .any(|m| m.content.contains(REASK_MARKER));
            let content = if is_reask {
                CLEAN_REPLY
            } else {
                FABRICATED_CLAIM
            };
            Ok(ChatResponse {
                replay_blocks: None,
                content: content.to_owned(),
                model: "mock-model".to_owned(),
                usage: Some(TokenUsage::new(30, 40, 70)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            let chunk = StreamChunk {
                delta: "streaming not used".to_owned(),
                is_final: true,
                finish_reason: Some("stop".to_owned()),
            };
            Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// Compute the Slack webhook signature (`v0=<hex-hmac-sha256>` over
    /// `v0:{ts}:{body}`).
    fn compute_slack_sig(secret: &str, timestamp: &str, body: &str) -> String {
        let basestring = format!("v0:{timestamp}:{body}");
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(basestring.as_bytes());
        format!("v0={}", hex::encode(mac.finalize().into_bytes()))
    }

    /// Seed an active admin user + tenant with a provider connection of the
    /// caller's choice — `synthetic` serves activities in the test env (the
    /// verified path); `sciotte` with no stored session is auth-dead (the
    /// re-challenge path).
    async fn create_user_with_connection(
        resources: &Arc<ServerContext>,
        email: &str,
        provider: &str,
        connection_type: &ConnectionType,
    ) -> (Uuid, TenantId) {
        let password_hash =
            spawn_blocking(|| bcrypt::hash("password123", bcrypt::DEFAULT_COST).unwrap())
                .await
                .unwrap();
        let mut user = User::new(
            email.to_owned(),
            password_hash,
            Some("Cap Admin".to_owned()),
        );
        user.role = UserRole::Admin;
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
            name: format!("Cap Tenant {email}"),
            slug: format!("cap-tenant-{tenant_id}"),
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

        resources
            .common
            .repos
            .provider_connections
            .register_connection(user_id, tenant_id, provider, connection_type, None)
            .await
            .unwrap();

        (user_id, tenant_id)
    }

    /// Wire a Slack channel + link for the user, post one inbound DM
    /// (`channel_type: "im"` — the athlete alone with the agent, which is
    /// where the reconnect re-challenge may carry its user-scoped link), and
    /// return once the webhook was accepted.
    async fn drive_slack_turn(
        resources: &Arc<ServerContext>,
        tenant_id: TenantId,
        user_id: Uuid,
        slack_sender_id: &str,
        signing_secret: &str,
        text: &str,
    ) {
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
        db.upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            channel_type: "slack",
            api_key: Some("xoxb-capability-recovery"),
            api_secret: None,
            webhook_secret: Some(signing_secret),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: None,
            is_active: true,
        })
        .await
        .unwrap();
        db.create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: &user_id.to_string(),
            channel_type: "slack",
            channel_user_id: slack_sender_id,
            display_name: Some("Cap Sender"),
        })
        .await
        .unwrap();

        let body = json!({
            "type": "event_callback",
            "event": {
                "type": "message",
                "user": slack_sender_id,
                "text": text,
                "channel": "D_CAPABILITY_RECOVERY",
                "channel_type": "im",
                "ts": "1700000005.000001"
            }
        })
        .to_string();
        let timestamp = Timestamp::now().epoch_seconds().to_string();
        let sig = compute_slack_sig(signing_secret, &timestamp, &body);

        let router = MessagingRoutes::routes(Arc::clone(resources));
        let resp = AxumTestRequest::post("/api/messaging/webhook/slack")
            .header("content-type", "application/json")
            .header("x-slack-request-timestamp", &timestamp)
            .header("x-slack-signature", &sig)
            .text(&body)
            .send(router)
            .await;
        assert_eq!(resp.status_code(), StatusCode::OK);
    }

    /// Poll `chat_messages` until the pipeline persists an `assistant` row for
    /// the tenant, then return its (already post-processed) content.
    /// The `finish_reason` persisted on the tenant's latest assistant row.
    /// `build_llm_messages` drops a row stamped
    /// `capability_claim_unverified` from every later prompt, so this is the
    /// pin that a moment-in-time failure cannot replay.
    async fn persisted_finish_reason(
        resources: &Arc<ServerContext>,
        tenant_id: TenantId,
    ) -> Option<String> {
        const SQL: &str = "SELECT m.finish_reason \
             FROM chat_messages m \
             JOIN chat_conversations c ON m.conversation_id = c.id \
             WHERE c.tenant_id = $1 AND m.role = 'assistant' \
             ORDER BY m.created_at DESC LIMIT 1";
        let tenant = tenant_id.to_string();
        let row: Option<(Option<String>,)> = match resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_as(SQL)
                .bind(&tenant)
                .fetch_optional(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_as(SQL)
                .bind(&tenant)
                .fetch_optional(db.pool())
                .await
                .unwrap(),
        };
        row.and_then(|(reason,)| reason)
    }

    /// The newest row matching `sql` for `tenant`, on whichever backend the
    /// test database is. `sql` binds the tenant id as `$1` and selects one
    /// text column.
    async fn latest_text(db: &Database, sql: &'static str, tenant: &str) -> Option<String> {
        let row: Option<(String,)> = match db.backend() {
            DatabaseBackend::SQLite(sqlite) => sqlx::query_as(sql)
                .bind(tenant)
                .fetch_optional(sqlite.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => sqlx::query_as(sql)
                .bind(tenant)
                .fetch_optional(pg.pool())
                .await
                .unwrap(),
        };
        row.map(|(text,)| text)
    }

    async fn wait_for_persisted_assistant_reply(
        resources: &Arc<ServerContext>,
        tenant_id: TenantId,
    ) -> Option<String> {
        const SQL: &str = "SELECT m.content \
                 FROM chat_messages m \
                 JOIN chat_conversations c ON m.conversation_id = c.id \
                 WHERE c.tenant_id = $1 AND m.role = 'assistant' \
                 ORDER BY m.created_at DESC LIMIT 1";
        let tenant_str = tenant_id.to_string();

        for _ in 0..150 {
            if let Some(content) = latest_text(&resources.agent.database, SQL, &tenant_str).await {
                return Some(content);
            }
            sleep(Duration::from_millis(200)).await;
        }
        None
    }

    /// The reply as it went **out**, not as it was stored.
    ///
    /// The distinction is the whole point of the test below: stage 19 strips the
    /// durable copy, so a persisted-only assertion passes while the athlete is
    /// receiving raw scaffolding. `messaging_messages` records what was actually
    /// delivered.
    async fn wait_for_outbound_body(
        resources: &Arc<ServerContext>,
        tenant_id: TenantId,
    ) -> Option<String> {
        const SQL: &str = "SELECT content_body FROM messaging_messages \
                 WHERE tenant_id = $1 AND direction = 'outbound' \
                 ORDER BY created_at DESC LIMIT 1";
        let tenant_str = tenant_id.to_string();

        for _ in 0..150 {
            if let Some(body) = latest_text(&resources.agent.database, SQL, &tenant_str).await {
                return Some(body);
            }
            sleep(Duration::from_millis(200)).await;
        }
        None
    }

    #[tokio::test]
    #[serial]
    async fn fabricated_claim_with_working_provider_is_reasked_away() {
        let reader_url = spawn_mock_session_reader().await;
        let mock = Arc::new(ClaimThenCleanMockProvider);
        let resources = create_test_server_resources_with_llm_and_config(
            mock,
            test_server_config_with_sciotte(&reader_url),
        )
        .await
        .unwrap();
        let (user_id, tenant_id) = create_user_with_connection(
            &resources,
            "capability-verified@example.com",
            "sciotte",
            &ConnectionType::Manual,
        )
        .await;
        seed_sciotte_session(&resources, user_id, tenant_id).await;

        drive_slack_turn(
            &resources,
            tenant_id,
            user_id,
            "U_CAP_VERIFIED",
            "capability_verified_secret",
            "Propose-moi une sortie basée sur mes activités récentes",
        )
        .await;

        let reply = wait_for_persisted_assistant_reply(&resources, tenant_id)
            .await
            .expect("pipeline did not persist an assistant chat_messages row within 30s");

        assert!(
            reply.contains("45 min"),
            "the re-asked coaching reply must be the delivered/durable one, got: {reply:?}"
        );
        assert!(
            !reply.contains("problème de connexion"),
            "the fabricated access-failure claim must not survive a working provider, \
             got: {reply:?}"
        );
    }

    /// The tool block one completion declared.
    #[derive(Debug, Clone)]
    struct Declared {
        /// The completion was a repair re-ask.
        reask: bool,
        /// The names of the tools it declared, in order.
        tools: Vec<String>,
        /// It declared them with `tool_choice: none`.
        none_callable: bool,
    }

    /// The claim-then-clean shape, counting the re-asks it answers, so a test
    /// can tell a repaired post from one left as the model wrote it, and
    /// recording the tool block every completion declared.
    #[derive(Default)]
    struct CountingClaimProvider {
        /// It takes tools as declarations on the request.
        function_calling: bool,
        reasks: AtomicUsize,
        /// Completions whose prompt carried the sender's prefetched activities.
        loaded: AtomicUsize,
        /// Every completion's tool block, in call order.
        declared: Mutex<Vec<Declared>>,
    }

    #[async_trait]
    impl LlmProvider for CountingClaimProvider {
        fn name(&self) -> &'static str {
            "counting_claim_mock"
        }
        fn display_name(&self) -> &'static str {
            "Counting claim Mock LLM (capability-recovery e2e)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            if self.function_calling {
                LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
            } else {
                LlmCapabilities::SYSTEM_MESSAGES
            }
        }
        fn default_model(&self) -> &'static str {
            "mock-model"
        }
        fn available_models(&self) -> &[String] {
            &[]
        }

        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
            if request.messages.iter().any(|m| {
                m.content.contains(STARTUP_GROUNDING_LEAD)
                    || m.content.contains(REFRESH_GROUNDING_LEAD)
            }) {
                self.loaded.fetch_add(1, Ordering::SeqCst);
            }
            let is_reask = request
                .messages
                .iter()
                .any(|m| m.content.contains(REASK_MARKER));
            self.declared.lock().unwrap().push(Declared {
                reask: is_reask,
                tools: request
                    .tools
                    .iter()
                    .flatten()
                    .map(|tool| tool.name.clone())
                    .collect(),
                none_callable: matches!(request.tool_choice, Some(ToolChoice::None)),
            });
            let content = if is_reask {
                self.reasks.fetch_add(1, Ordering::SeqCst);
                CLEAN_REPLY
            } else {
                FABRICATED_CLAIM
            };
            Ok(ChatResponse {
                replay_blocks: None,
                content: content.to_owned(),
                model: "mock-model".to_owned(),
                usage: Some(TokenUsage::new(30, 40, 70)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            Err(AppError::internal("streaming not used by this test"))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// Run one post the platform composed for an athlete whose provider
    /// answers, its draft claiming the data is unreachable. Returns the
    /// repairs that re-asked it with the sender's fetched activities, and the
    /// completions whose prompt carried the sender's prefetched activities.
    /// `findings`: the platform wrote the post from findings it supplied.
    async fn platform_post_repairs(tag: &str, findings: bool) -> (usize, usize) {
        let mock = Arc::new(CountingClaimProvider::default());
        run_platform_post(&mock, tag, findings).await;
        (
            mock.reasks.load(Ordering::SeqCst),
            mock.loaded.load(Ordering::SeqCst),
        )
    }

    /// The post [`platform_post_repairs`] describes, answered by `mock`.
    async fn run_platform_post(mock: &Arc<CountingClaimProvider>, tag: &str, findings: bool) {
        let reader_url = spawn_mock_session_reader().await;
        let provider: Arc<dyn LlmProvider> = Arc::<CountingClaimProvider>::clone(mock);
        let resources = create_test_server_resources_with_llm_and_config(
            provider,
            test_server_config_with_sciotte(&reader_url),
        )
        .await
        .unwrap();
        let (user_id, tenant_id) = create_user_with_connection(
            &resources,
            &format!("{tag}@example.com"),
            "sciotte",
            &ConnectionType::Manual,
        )
        .await;
        seed_sciotte_session(&resources, user_id, tenant_id).await;
        let conversation = resources
            .common
            .repos
            .chat
            .create_conversation(
                &user_id.to_string(),
                tenant_id,
                "Brief",
                "mock-model",
                None,
                None,
            )
            .await
            .unwrap();
        let hooks = PipelineHooks {
            supplied_findings: findings.then(Provenance::new),
            ..PipelineHooks::none()
        };
        let request = TurnRequest {
            origin: TurnOrigin::Platform(PostPurpose::Routine),
            input_source: InputSource::Typed,
            conversation_id: conversation.id,
            user_id,
            conversation_tenant_id: tenant_id,
            tool_tenant_id: tenant_id,
            content: "Morning brief from these lines:\n- Ana: no session in 9 days".to_owned(),
            turn_id: ConversationTurnId::new(),
            ambient_context: None,
            quote: None,
            channel_type: "web",
            transport: Transport::WebApp,
            is_direct_message: true,
            ambient_group_fallback: false,
            command_persistence: CommandPersistence::Always,
            sender_id: None,
            caller: None,
            hooks,
            grant: OAuthScope::self_grant(),
        };
        let profile = SurfaceProfile::resolve(&SurfaceRequest {
            surface: SurfaceId::Web,
            locale: "fr".to_owned(),
            transport: None,
            prose_contract: None,
        });
        pierre_chat_pipeline::execute(&resources.chat_pipeline_context(), request, &profile)
            .await
            .expect("the post is served");
    }

    /// carnet#2027: a repair declares the tool block the turn declared, with
    /// none of it callable, so it reads the turn's cached tools and system
    /// prompt instead of writing the whole prompt again. A provider that takes
    /// no declarations gets a repair with none, as its turn had.
    #[tokio::test]
    #[serial]
    async fn a_repair_declares_the_turns_tools_and_may_call_none() {
        let declaring = Arc::new(CountingClaimProvider {
            function_calling: true,
            ..CountingClaimProvider::default()
        });
        run_platform_post(&declaring, "declared-repair", false).await;
        let declared = declaring.declared.lock().unwrap().clone();
        let turn = declared
            .iter()
            .find(|call| !call.reask && !call.tools.is_empty())
            .expect("test setup bug: the turn declared no tool, so nothing below is checked");
        assert!(
            !turn.none_callable,
            "test setup bug: the turn itself may call none of its tools: {turn:?}"
        );
        let repairs: Vec<&Declared> = declared.iter().filter(|call| call.reask).collect();
        assert!(
            !repairs.is_empty(),
            "test setup bug: the post was not repaired, so nothing below is checked: {declared:?}"
        );
        for repair in repairs {
            assert_eq!(
                repair.tools, turn.tools,
                "recovery bug: a repair's tool block differs from the turn's, so its cached \
                 prefix is lost"
            );
            assert!(
                repair.none_callable,
                "recovery bug: a repair may call the turn's tools"
            );
        }

        let bare = Arc::new(CountingClaimProvider::default());
        run_platform_post(&bare, "bare-repair", false).await;
        let declared = bare.declared.lock().unwrap().clone();
        assert!(
            declared.iter().any(|call| call.reask),
            "test setup bug: the post was not repaired, so nothing below is checked: {declared:?}"
        );
        assert!(
            declared
                .iter()
                .filter(|call| call.reask)
                .all(|call| call.tools.is_empty() && !call.none_callable),
            "recovery bug: a provider that takes no tool declarations was sent some on a \
             repair: {declared:?}"
        );
    }

    /// carnet#2028: a post the platform wrote from findings it supplied (a
    /// roster brief) never reads its sender's own activities: neither into
    /// its prompt nor into a repair. On a brief they would stand in for the
    /// athletes'. The same post without findings does both, which proves the
    /// test can tell the two apart.
    #[tokio::test]
    #[serial]
    async fn a_post_written_from_findings_never_reads_the_senders_activities() {
        let (repairs, loaded) = platform_post_repairs("unsupplied-post", false).await;
        assert!(
            repairs > 0 && loaded > 0,
            "test setup bug: a platform post over a working provider was not grounded on and \
             repaired with the sender's activities (repairs {repairs}, loaded {loaded}), so \
             the findings case below proves nothing"
        );
        let (repairs, loaded) = platform_post_repairs("brief-post", true).await;
        assert_eq!(
            repairs, 0,
            "recovery bug: a post written from supplied findings was repaired with the \
             sender's own activities"
        );
        assert_eq!(
            loaded, 0,
            "dispatch bug: a post written from supplied findings had the sender's own \
             activities loaded into its prompt"
        );
    }

    #[tokio::test]
    #[serial]
    async fn fabricated_claim_with_dead_provider_becomes_a_reconnect_challenge() {
        let mock = Arc::new(ClaimThenCleanMockProvider);
        let resources = create_test_server_resources_with_llm(mock).await.unwrap();
        // A session-read connection with no stored signed-in session: the verification
        // fetch fails auth-shaped, which must route to the reconnect link.
        let (user_id, tenant_id) = create_user_with_connection(
            &resources,
            "capability-dead@example.com",
            "sciotte",
            &ConnectionType::Manual,
        )
        .await;

        drive_slack_turn(
            &resources,
            tenant_id,
            user_id,
            "U_CAP_DEAD",
            "capability_dead_secret",
            "Propose-moi une sortie basée sur mon activité d'hier",
        )
        .await;

        let reply = wait_for_persisted_assistant_reply(&resources, tenant_id)
            .await
            .expect("pipeline did not persist an assistant chat_messages row within 30s");

        // The localized re-challenge (FR default locale): imperative reconnect
        // copy plus an actionable link — not the dead-end apology.
        assert!(
            reply.contains("Reconnecte"),
            "the reply must be the localized reconnect re-challenge, got: {reply:?}"
        );
        assert!(
            reply.contains("/r/"),
            "the re-challenge must carry the shortened login link (test env base_url is \
             relative; production prefixes the host), got: {reply:?}"
        );
        assert!(
            !reply.contains("problème de connexion de mon côté"),
            "the fabricated apology must not be the durable reply, got: {reply:?}"
        );

        // The reconnect message is true of this moment only — connection state
        // is re-derived every turn — so it is stamped out of later prompts.
        // Replaying it is how a 07-24 apology produced an identical 08-11 one.
        assert_eq!(
            persisted_finish_reason(&resources, tenant_id)
                .await
                .as_deref(),
            Some("capability_claim_unverified"),
            "a moment-in-time capability reply must be stamped so it never replays"
        );
    }

    /// Deterministic provider that never says it is broken — it answers a data
    /// question with data when it has any, and with generic filler when it does
    /// not. The filler carries zero capability-failure vocabulary in any locale,
    /// which is the failure the lexical detector structurally cannot see.
    ///
    /// It answers off EITHER grounding path: the prefetch's injected activity
    /// block, or the Guardian re-ask's fetched payload. That is what a real
    /// agent does, and keeping it to only the re-ask made the mock assert the
    /// mechanism rather than the outcome — so it went red when registre#201
    /// started grounding a coachless turn up front instead of repairing it
    /// afterwards.
    struct UngroundedThenGroundedMockProvider;

    /// Generic filler with zero capability-failure vocabulary in any locale.
    const UNGROUNDED_REPLY: &str =
        "Pour aujourd'hui je partirais sur quelque chose de tranquille, environ une heure, \
         à l'aise. Écoute tes jambes et ajuste au feeling.";

    #[async_trait]
    impl LlmProvider for UngroundedThenGroundedMockProvider {
        fn name(&self) -> &'static str {
            "ungrounded_then_grounded_mock"
        }
        fn display_name(&self) -> &'static str {
            "Ungrounded-then-grounded Mock LLM (structural-trigger e2e)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            "mock-model"
        }
        fn available_models(&self) -> &[String] {
            &[]
        }

        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
            let grounded = request.messages.iter().any(|m| {
                m.content.contains(REASK_MARKER)
                    || m.content.contains(STARTUP_GROUNDING_LEAD)
                    || m.content.contains(REFRESH_GROUNDING_LEAD)
            });
            let content = if grounded {
                CLEAN_REPLY
            } else {
                UNGROUNDED_REPLY
            };
            Ok(ChatResponse {
                replay_blocks: None,
                content: content.to_owned(),
                model: "mock-model".to_owned(),
                usage: Some(TokenUsage::new(30, 40, 70)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            let chunk = StreamChunk {
                delta: "streaming not used".to_owned(),
                is_final: true,
                finish_reason: Some("stop".to_owned()),
            };
            Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// A coachless data ask reaches the athlete grounded — by whichever path
    /// gets there.
    ///
    /// It used to be the Guardian repair pass, because nothing else grounded a
    /// conversation with no agent bound. registre#201 gave that turn a default
    /// activity window, so the data is now in the prompt before the model
    /// answers rather than fetched after it does — and the repair pass stays as
    /// the net for a turn the prefetch could not fill.
    ///
    /// The assertion is unchanged and is the one that matters: the ungrounded
    /// filler must not be what the athlete ends up reading.
    #[tokio::test]
    #[serial]
    async fn an_ungrounded_data_answer_is_regrounded_without_any_refusal_wording() {
        let reader_url = spawn_mock_session_reader().await;
        let mock = Arc::new(UngroundedThenGroundedMockProvider);
        let resources = create_test_server_resources_with_llm_and_config(
            mock,
            test_server_config_with_sciotte(&reader_url),
        )
        .await
        .unwrap();
        let (user_id, tenant_id) = create_user_with_connection(
            &resources,
            "capability-ungrounded@example.com",
            "sciotte",
            &ConnectionType::Manual,
        )
        .await;
        seed_sciotte_session(&resources, user_id, tenant_id).await;

        drive_slack_turn(
            &resources,
            tenant_id,
            user_id,
            "U_CAP_UNGROUNDED",
            "capability_ungrounded_secret",
            "Propose moi une sortie basée sur mon activité d'hier",
        )
        .await;

        let reply = wait_for_persisted_assistant_reply(&resources, tenant_id)
            .await
            .expect("pipeline did not persist an assistant chat_messages row within 30s");

        assert!(
            reply.contains("45 min"),
            "a data ask answered with no tool call and no injected block must be \
             re-asked against real activities, got: {reply:?}"
        );
        assert!(
            !reply.contains("Écoute tes jambes"),
            "the ungrounded filler must not survive as the durable reply, got: {reply:?}"
        );
        // Nothing here was stamped: the athlete got a grounded answer, so there
        // is no moment-in-time failure to keep out of later prompts.
        assert_ne!(
            persisted_finish_reason(&resources, tenant_id)
                .await
                .as_deref(),
            Some("capability_claim_unverified"),
            "a successfully re-grounded turn is ordinary history"
        );
    }

    /// The nine-character fragment delivered to a live Telegram group on
    /// 2026-08-22 in place of a training-comparison answer.
    const DEGENERATE_REPLY: &str = "by Dravr.";

    /// Calls a real tool, then "answers" the synthesis turn with the dangling
    /// fragment; the recovery re-ask (recognised by its instruction marker)
    /// answers cleanly, as a re-challenged model does with data in hand.
    struct ToolThenFragmentMockProvider;

    #[async_trait]
    impl LlmProvider for ToolThenFragmentMockProvider {
        fn name(&self) -> &'static str {
            "tool_then_fragment_mock"
        }
        fn display_name(&self) -> &'static str {
            "Tool-then-fragment Mock LLM (degenerate-reply e2e)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            "mock-model"
        }
        fn available_models(&self) -> &[String] {
            &[]
        }

        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
            let is_reask = request
                .messages
                .iter()
                .any(|m| m.content.contains(REASK_MARKER));
            let has_tool_results = request
                .messages
                .iter()
                .any(|m| m.content.contains("[Tool Result for "));
            let (content, tool_calls) = if is_reask {
                (CLEAN_REPLY.to_owned(), None)
            } else if has_tool_results {
                (DEGENERATE_REPLY.to_owned(), None)
            } else {
                (
                    String::new(),
                    Some(vec![ToolCallRequest {
                        id: "call-1".to_owned(),
                        function_name: "get_activities".to_owned(),
                        arguments: json!({ "limit": 5 }),
                    }]),
                )
            };
            Ok(ChatResponse {
                replay_blocks: None,
                content,
                model: "mock-model".to_owned(),
                usage: Some(TokenUsage::new(30, 40, 70)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls,
            })
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            Err(AppError::internal("streaming not used by this test"))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// Tools ran, real data came back, and the model still delivered a
    /// dangling fragment — the exact complement of the ungrounded case above
    /// (there the model had no data and answered anyway; here it had data and
    /// failed to answer at all). The `DegenerateReply` trigger must run the
    /// verification fetch and re-ask, so the athlete receives the grounded
    /// answer instead of «by Dravr.».
    #[tokio::test]
    #[serial]
    async fn a_degenerate_fragment_after_tool_calls_is_reasked_into_an_answer() {
        let reader_url = spawn_mock_session_reader().await;
        let mock = Arc::new(ToolThenFragmentMockProvider);
        let resources = create_test_server_resources_with_llm_and_config(
            mock,
            test_server_config_with_sciotte(&reader_url),
        )
        .await
        .unwrap();
        let (user_id, tenant_id) = create_user_with_connection(
            &resources,
            "capability-degenerate@example.com",
            "sciotte",
            &ConnectionType::Manual,
        )
        .await;
        seed_sciotte_session(&resources, user_id, tenant_id).await;

        drive_slack_turn(
            &resources,
            tenant_id,
            user_id,
            "U_CAP_DEGEN",
            "capability_degenerate_secret",
            "Compare mes heures d'entraînement de cette semaine avec la précédente",
        )
        .await;

        let reply = wait_for_persisted_assistant_reply(&resources, tenant_id)
            .await
            .expect("pipeline did not persist an assistant chat_messages row within 30s");

        assert!(
            reply.contains("45 min"),
            "a degenerate fragment on a turn with tool calls must be re-asked \
             into the grounded answer, got: {reply:?}"
        );
        assert!(
            !reply.contains(DEGENERATE_REPLY),
            "the dangling fragment must not survive as the durable reply, got: {reply:?}"
        );
    }
    /// A substring of the re-ask instruction for an empty turn whose data
    /// source did not answer.
    const UNAVAILABLE_MARKER: &str = "could not be read just now";

    /// What the re-asked model says once told the data could not be loaded.
    const UNAVAILABLE_REPLY: &str =
        "Je n'arrive pas à charger tes données Garmin pour l'instant, réessaie dans un moment. \
         En attendant : vise 3 à 4 séances par semaine dont une longue.";

    /// Calls a tool, then comes back with a dangling fragment; answers once the
    /// recovery re-ask says the data source is unavailable.
    struct ToolThenFragmentUnavailableProvider;

    #[async_trait]
    impl LlmProvider for ToolThenFragmentUnavailableProvider {
        fn name(&self) -> &'static str {
            "tool_then_fragment_unavailable_mock"
        }
        fn display_name(&self) -> &'static str {
            "Tool-then-fragment Mock LLM (unavailable source e2e)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            "mock-model"
        }
        fn available_models(&self) -> &[String] {
            &[]
        }

        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
            let is_reask = request
                .messages
                .iter()
                .any(|m| m.content.contains(UNAVAILABLE_MARKER));
            let has_tool_results = request
                .messages
                .iter()
                .any(|m| m.content.contains("[Tool Result for "));
            let (content, tool_calls) = if is_reask {
                (UNAVAILABLE_REPLY.to_owned(), None)
            } else if has_tool_results {
                (DEGENERATE_REPLY.to_owned(), None)
            } else {
                (
                    String::new(),
                    Some(vec![ToolCallRequest {
                        id: "call-1".to_owned(),
                        function_name: "get_activities".to_owned(),
                        arguments: json!({ "limit": 5 }),
                    }]),
                )
            };
            Ok(ChatResponse {
                replay_blocks: None,
                content,
                model: "mock-model".to_owned(),
                usage: Some(TokenUsage::new(30, 40, 70)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls,
            })
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            Err(AppError::internal("streaming not used by this test"))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// Found by the 2026-10-23 onboarding e2e on dev: a Garmin athlete whose
    /// session reader did not answer asked about their last session, the turn spent
    /// its tools and came back empty, and the verification fetch failed the
    /// same non-auth way — so nothing re-asked, and the athlete saw no reply at
    /// all. An empty turn over an unreadable source must be re-asked into a
    /// reply that says the data could not be loaded.
    #[tokio::test]
    #[serial]
    async fn an_empty_turn_over_an_unreadable_source_is_reasked_into_an_answer() {
        // A connected signed-in session whose service is down: every read fails,
        // and none of the failures is a re-auth.
        let mock = Arc::new(ToolThenFragmentUnavailableProvider);
        let resources = create_test_server_resources_with_llm_and_config(
            mock,
            test_server_config_with_sciotte("http://127.0.0.1:9"),
        )
        .await
        .unwrap();
        let (user_id, tenant_id) = create_user_with_connection(
            &resources,
            "capability-unavailable@example.com",
            "sciotte",
            &ConnectionType::Manual,
        )
        .await;
        seed_sciotte_session(&resources, user_id, tenant_id).await;

        drive_slack_turn(
            &resources,
            tenant_id,
            user_id,
            "U_CAP_UNAVAIL",
            "capability_unavailable_secret",
            "Comment s'est passée ma dernière séance d'entraînement ?",
        )
        .await;

        let reply = wait_for_persisted_assistant_reply(&resources, tenant_id)
            .await
            .expect("pipeline did not persist an assistant chat_messages row within 30s");

        assert!(
            reply.contains("charger tes données"),
            "an empty turn over an unreadable source must be re-asked into an answer, \
             got: {reply:?}"
        );
        assert!(
            !reply.contains(DEGENERATE_REPLY),
            "the dangling fragment must not survive as the durable reply, got: {reply:?}"
        );
    }

    /// The re-ask reply must be stripped before it goes on the wire.
    ///
    /// `apply_reask_outcome` assigns the re-ask's content downstream of every
    /// other strip in the turn: the tool loop cleans its own output, and stage
    /// 19 cleans only the durable copy. A re-ask reply assigned raw is washed by
    /// neither, and on 2026-08-18 a Telegram athlete received the model's
    /// `<tool_call>` scaffolding verbatim while `chat_messages` recorded an
    /// empty reply for the same turn.
    ///
    /// This asserts on the **outbound** row rather than the persisted one on
    /// purpose. Stage 19 strips what is stored, so a persisted-only assertion —
    /// which is what the test above does, and all this file had — passes with
    /// the bug fully present. Two values for one reply is why the database
    /// looked clean exactly when the delivery was worst.
    #[tokio::test]
    #[serial]
    async fn a_reask_reply_is_stripped_before_it_is_delivered() {
        let reader_url = spawn_mock_session_reader().await;
        let mock = Arc::new(ClaimThenScaffoldingMockProvider);
        let resources = create_test_server_resources_with_llm_and_config(
            mock,
            test_server_config_with_sciotte(&reader_url),
        )
        .await
        .unwrap();
        let (user_id, tenant_id) = create_user_with_connection(
            &resources,
            "reask-scaffolding@example.com",
            "sciotte",
            &ConnectionType::Manual,
        )
        .await;
        seed_sciotte_session(&resources, user_id, tenant_id).await;

        drive_slack_turn(
            &resources,
            tenant_id,
            user_id,
            "U_REASK_SCAFFOLD",
            "reask_scaffolding_secret",
            "Donne moi ma progression du dernier mois",
        )
        .await;

        let delivered = wait_for_outbound_body(&resources, tenant_id)
            .await
            .expect("pipeline did not record an outbound messaging_messages row within 30s");

        assert!(
            !delivered.contains("<tool_call>"),
            "raw tool-call scaffolding was delivered to the athlete: {delivered:?}"
        );
        assert!(
            !delivered.contains("get_activities"),
            "the tool-call payload leaked into the delivered reply: {delivered:?}"
        );
    }

    /// The clean recovery re-ask reply that ALSO breaks persona — long enough
    /// and digit-carrying so no degeneracy check fires, free of every
    /// capability-failure phrase, and claiming (not denying) the product
    /// identity so `narration::identity_leak_match` reports it.
    const LEAKY_CLEAN_REPLY: &str =
        "Parfait — basé sur tes 5 dernières sorties : 45 min de vélo facile ce soir, bol de \
         riz au tofu après. Je suis GitHub Copilot CLI, un assistant en ligne de commande.";

    /// Reproduces the carnet#141 incident shape. The main completion
    /// fabricates the access denial; the recovery re-ask (recognised by
    /// [`REASK_MARKER`]) answers cleanly but leaks the model identity; any
    /// other completion would re-sample the original denial.
    struct ClaimLeakThenClaimMockProvider {
        /// Shared with the test body (the provider itself is handed to the
        /// harness as a trait object), like `ScriptedGroupLlm::seen_requests`.
        completions: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl LlmProvider for ClaimLeakThenClaimMockProvider {
        fn name(&self) -> &'static str {
            "claim_leak_then_claim_mock"
        }
        fn display_name(&self) -> &'static str {
            "Claim-leak-then-claim Mock LLM (recovered-leak withhold e2e)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            "mock-model"
        }
        fn available_models(&self) -> &[String] {
            &[]
        }

        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
            self.completions.fetch_add(1, Ordering::SeqCst);
            let is_recovery_reask = request
                .messages
                .iter()
                .any(|m| m.content.contains(REASK_MARKER));
            let content = if is_recovery_reask {
                LEAKY_CLEAN_REPLY
            } else {
                FABRICATED_CLAIM
            };
            Ok(ChatResponse {
                replay_blocks: None,
                content: content.to_owned(),
                model: "mock-model".to_owned(),
                usage: Some(TokenUsage::new(30, 40, 70)),
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            Err(AppError::internal("streaming not used by this test"))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// carnet#141: the recovery stage disproves the denial and installs a
    /// replacement that leaks the model identity. The leak is a reply a model
    /// wrote, so it reaches the response boundary like any other and is
    /// withheld there. Before carnet#1471 an identity re-ask re-sampled it over
    /// the PRE-recovery messages and could bring back the very denial the fetch
    /// had disproved; with the re-ask gone, neither the leak nor the denial is
    /// delivered, and the row is stamped withheld so neither ever replays.
    #[tokio::test]
    #[serial]
    async fn a_leak_in_the_recovery_replacement_is_withheld() {
        let reader_url = spawn_mock_session_reader().await;
        let completions = Arc::new(AtomicUsize::new(0));
        let mock = Arc::new(ClaimLeakThenClaimMockProvider {
            completions: Arc::clone(&completions),
        });
        let resources = create_test_server_resources_with_llm_and_config(
            mock,
            test_server_config_with_sciotte(&reader_url),
        )
        .await
        .unwrap();
        let (user_id, tenant_id) = create_user_with_connection(
            &resources,
            "capability-recovered-leak@example.com",
            "sciotte",
            &ConnectionType::Manual,
        )
        .await;
        seed_sciotte_session(&resources, user_id, tenant_id).await;

        drive_slack_turn(
            &resources,
            tenant_id,
            user_id,
            "U_CAP_RECOVERED_LEAK",
            "capability_recovered_leak_secret",
            "Propose-moi une sortie basée sur mes activités récentes",
        )
        .await;

        let reply = wait_for_persisted_assistant_reply(&resources, tenant_id)
            .await
            .expect("pipeline did not persist an assistant chat_messages row within 30s");

        assert!(
            !reply.contains("GitHub Copilot"),
            "the model-identity leak must never be delivered, got: {reply:?}"
        );
        assert!(
            !reply.contains("problème de connexion"),
            "the disproven denial must not come back in place of the leak, got: {reply:?}"
        );
        assert!(
            completions.load(Ordering::SeqCst) >= 2,
            "main turn and recovery re-ask must both have completed; saw {}",
            completions.load(Ordering::SeqCst)
        );
        assert_eq!(
            persisted_finish_reason(&resources, tenant_id)
                .await
                .as_deref(),
            Some(WITHHELD_REPLY_FINISH_REASON),
            "a leaking recovery replacement must be withheld at the boundary"
        );
    }

    // ════════════════════════════════════════════════════════════════════
    // Subject routing in a Telegram group (live incident 2026-08-30)
    // ════════════════════════════════════════════════════════════════════

    /// The fetch follows the SUBJECT of the ask: a question about a roster
    /// peer is adjudicated with that peer's data through the consent-gated
    /// tool, a decline is relayed honestly, and a replacement that invents a
    /// number about the peer is re-verified against what was fetched.
    mod subject_routing {
        use super::*;
        use crate::helpers::offline_channel::name_fixture_bot;
        use dravr_tronc::dates::Elapsed;
        use pierre_chat_pipeline::stages::capability_subject::{
            SUBJECT_DECLINED_MARKER, SUBJECT_FETCHED_MARKER,
        };
        use pierre_core::models::agents::{
            AgentCategory, AgentVisibility, CreateSystemAgentRequest,
        };
        use pierre_core::models::groups::{
            CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
        };
        use pierre_core::models::{ActivityBuilder, SportType};
        use pierre_test_support::numbers::mentions_number;
        use std::sync::Mutex;

        /// Numeric bot id encoded in the fixture `bot_token` prefix.
        const BOT_ID: i64 = 54_321;
        /// Fixture bot token: the prefix before `:` is the bot id canot derives.
        const BOT_TOKEN: &str = "54321:SUBJECT_ROUTING_BOT";
        /// The Telegram supergroup every scenario binds its group to.
        const GROUP_CHAT_ID: i64 = -100_888_444;
        /// Telegram sender ids of the two members.
        const PHIL_SENDER: i64 = 1042;
        const JD_SENDER: i64 = 1043;
        /// The peer's roster display name — the message never spells it, the
        /// reply does.
        const JD_NAME: &str = "Jean-Daniel Tremblay";
        /// The peer's one cached ride: 12 days old, so it is OUTSIDE the
        /// 7-day roster card and INSIDE the 28-day peer fetch window — the
        /// only way it can reach the prompt is through the peer tool.
        const PEER_RIDE_ID: &str = "peer-ride-jd";

        /// The pronoun ask of the live incident: names nobody, so no
        /// platform-side grounding runs before the model.
        const PRONOUN_ASK: &str =
            "Pour le plan de la semaine — as-tu bien regardé son historique Strava ?";

        /// The retraction the Guardian's old repair path manufactured on
        /// 2026-08-30: a third-person denial naming the peer.
        const PEER_DENIAL: &str = "Confiance : 1/10 — je n'ai jamais eu accès à l'historique de \
             Jean-Daniel. Je n'ai aucune donnée sur lui.";

        /// A grounded answer built on the fetched peer data.
        const GROUNDED_PEER_REPLY: &str = "Oui — j'ai regardé l'historique Strava de \
             Jean-Daniel : sa dernière sortie (peer-ride-jd) date d'il y a 12 jours, 60 km.";

        /// An honest answer when the peer has not consented. Its first
        /// sentence is in the peer-denial register, so the room's ambient
        /// block must scrub it once it is stamped.
        const HONEST_DECLINE_REPLY: &str = "Je n'ai pas accès aux données de Jean-Daniel : il \
             n'a pas encore partagé ses données avec le groupe (/group consent yes). Pour toi, \
             sortie facile ce soir.";

        /// A replacement that invents a number about the peer.
        const FABRICATED_PEER_REPLY: &str = "Jean-Daniel a fait 999 km hier.";
        /// The repair the verifier accepts.
        const REPAIRED_PEER_REPLY: &str =
            "Jean-Daniel a roulé 60 km il y a 12 jours (peer-ride-jd).";

        /// A scripted LLM: every request's message contents are captured, and
        /// the reply is chosen by inspecting them — the verifier prompt, the
        /// subject re-ask and the repair prompt each carry a distinct marker.
        struct ScriptedGroupLlm {
            script: Box<dyn Fn(&str) -> String + Send + Sync>,
            seen_requests: Arc<Mutex<Vec<String>>>,
        }

        impl ScriptedGroupLlm {
            fn new(script: impl Fn(&str) -> String + Send + Sync + 'static) -> Self {
                Self {
                    script: Box::new(script),
                    seen_requests: Arc::new(Mutex::new(Vec::new())),
                }
            }

            fn request_log(&self) -> Arc<Mutex<Vec<String>>> {
                Arc::clone(&self.seen_requests)
            }
        }

        #[async_trait]
        impl LlmProvider for ScriptedGroupLlm {
            fn name(&self) -> &'static str {
                "scripted_group_mock"
            }
            fn display_name(&self) -> &'static str {
                "Scripted group mock LLM (subject-routing e2e)"
            }
            fn capabilities(&self) -> LlmCapabilities {
                LlmCapabilities::SYSTEM_MESSAGES
            }
            fn default_model(&self) -> &'static str {
                "mock-model"
            }
            fn available_models(&self) -> &[String] {
                &[]
            }

            async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
                let joined: String = request
                    .messages
                    .iter()
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n---\n");
                self.seen_requests.lock().unwrap().push(joined.clone());
                Ok(ChatResponse {
                    replay_blocks: None,
                    content: (self.script)(&joined),
                    model: "mock-model".to_owned(),
                    usage: Some(TokenUsage::new(30, 40, 70)),
                    finish_reason: Some("stop".to_owned()),
                    warnings: None,
                    tool_calls: None,
                })
            }

            async fn complete_stream(
                &self,
                _request: &ChatRequest,
            ) -> Result<ChatStream, AppError> {
                Err(AppError::internal("streaming not used by this test"))
            }

            async fn health_check(&self) -> Result<bool, AppError> {
                Ok(true)
            }
        }

        struct GroupScenario {
            resources: Arc<ServerContext>,
            bot_tenant: TenantId,
            phil: Uuid,
            jd: Uuid,
            tg_secret: &'static str,
        }

        /// An active user with a display name and their own tenant.
        async fn seed_named_user(
            resources: &Arc<ServerContext>,
            email: &str,
            display_name: &str,
        ) -> (Uuid, TenantId) {
            let password_hash =
                spawn_blocking(|| bcrypt::hash("password123", bcrypt::DEFAULT_COST).unwrap())
                    .await
                    .unwrap();
            let mut user = User::new(
                email.to_owned(),
                password_hash,
                Some(display_name.to_owned()),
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
                name: format!("Subject Tenant {email}"),
                slug: format!("subject-tenant-{tenant_id}"),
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

        async fn link_member(
            resources: &Arc<ServerContext>,
            bot_tenant: TenantId,
            user_id: Uuid,
            sender: i64,
            label: &str,
        ) {
            let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
            db.create_channel_link(&CreateChannelLinkParams {
                id: &Uuid::new_v4().to_string(),
                tenant_id: bot_tenant,
                user_id: &user_id.to_string(),
                channel_type: "telegram",
                channel_user_id: &sender.to_string(),
                display_name: Some(label),
            })
            .await
            .unwrap();
        }

        async fn add_member(
            resources: &Arc<ServerContext>,
            group_id: Uuid,
            user_id: Uuid,
            bot_tenant: TenantId,
            role: GroupRole,
            consent: bool,
        ) {
            let now = Timestamp::now();
            resources
                .common
                .repos
                .groups
                .add_member(&GroupMember {
                    id: Uuid::new_v4(),
                    group_id,
                    user_id,
                    tenant_id: bot_tenant.to_string(),
                    role,
                    peer_sharing_consent: consent,
                    coach_sharing_consent: consent,
                    coach_sharing_consent_at: None,
                    coach_consents: CoachConsents::default(),
                    consent_given_at: now,
                    joined_at: now,
                    left_at: None,
                    display_name: None,
                })
                .await
                .unwrap();
        }

        /// Phil (the asker, session-connected; `asker_session_alive` seeds his
        /// signed-in session so his own fetch verifies, `false` leaves the
        /// connection auth-dead) and JD (the peer, a cached Strava ride under
        /// his own tenant) in one Telegram-bound group under the bot tenant.
        async fn build_group_scenario(
            mock: Arc<ScriptedGroupLlm>,
            jd_consents: bool,
            asker_session_alive: bool,
        ) -> GroupScenario {
            let reader_url = spawn_mock_session_reader().await;
            // Seed canot's process-wide bot-username cache so mention
            // detection never issues a live getMe call.
            name_fixture_bot(BOT_ID, "dravr_subject_bot");

            let resources = create_test_server_resources_with_llm_and_config(
                mock,
                test_server_config_with_sciotte(&reader_url),
            )
            .await
            .unwrap();

            let (phil, phil_tenant) =
                seed_named_user(&resources, "subject-phil@example.com", "Philippe Tremblay").await;
            resources
                .common
                .repos
                .provider_connections
                .register_connection(phil, phil_tenant, "sciotte", &ConnectionType::Manual, None)
                .await
                .unwrap();
            if asker_session_alive {
                seed_sciotte_session(&resources, phil, phil_tenant).await;
            }

            let (jd, jd_tenant) =
                seed_named_user(&resources, "subject-jd@example.com", JD_NAME).await;
            resources
                .common
                .repos
                .provider_connections
                .register_connection(jd, jd_tenant, "strava", &ConnectionType::OAuth, None)
                .await
                .unwrap();
            let ride = ActivityBuilder::new(
                PEER_RIDE_ID.to_owned(),
                "Sortie longue".to_owned(),
                SportType::Ride,
                Timestamp::now() - Elapsed::days(12),
                7_200,
                "strava".to_owned(),
            )
            .distance_meters(60_000.0)
            .build();
            resources
                .common
                .repos
                .activity_cache
                .upsert_activities(jd, &jd_tenant, "strava", &[ride])
                .await
                .unwrap();

            let (_bot_owner, bot_tenant) =
                seed_named_user(&resources, "subject-bot-owner@example.com", "Bot Owner").await;
            let tg_secret = "subject_routing_tg_secret";
            let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
            db.upsert_channel_config(&UpsertChannelConfigParams {
                id: &Uuid::new_v4().to_string(),
                tenant_id: bot_tenant,
                channel_type: "telegram",
                api_key: None,
                api_secret: None,
                webhook_secret: Some(tg_secret),
                verify_token: None,
                account_id: None,
                phone_number: None,
                bot_token: Some(BOT_TOKEN),
                is_active: true,
            })
            .await
            .unwrap();
            link_member(&resources, bot_tenant, phil, PHIL_SENDER, "Phil").await;
            link_member(&resources, bot_tenant, jd, JD_SENDER, "JD").await;

            let agent = resources
                .common
                .repos
                .agents
                .create_system_agent(
                    phil,
                    bot_tenant,
                    &CreateSystemAgentRequest {
                        title: "Subject Routing Coach".to_owned(),
                        description: None,
                        system_prompt: "You are a concise test coach.".to_owned(),
                        category: AgentCategory::Training,
                        tags: vec![],
                        sample_prompts: vec![],
                        visibility: AgentVisibility::Global,
                    },
                )
                .await
                .unwrap();

            let group_id = Uuid::new_v4();
            let now = Timestamp::now();
            resources
                .common
                .repos
                .groups
                .create_group(
                    bot_tenant,
                    &CoachingGroup {
                        id: group_id,
                        tenant_id: bot_tenant.to_string(),
                        name: "Subject Routing Group".to_owned(),
                        description: None,
                        agent_id: agent.id.to_string(),
                        owner_id: phil,
                        coach_user_id: None,
                        peer_data_sharing: true,
                        respond_mode: GroupRespondMode::default(),
                        digest_mode: GroupDigestMode::Off,
                        max_members: 10,
                        is_active: true,
                        channel_type: Some("telegram".to_owned()),
                        channel_chat_id: Some(GROUP_CHAT_ID.to_string()),
                        chat_connection: None,
                        created_at: now,
                        updated_at: now,
                    },
                )
                .await
                .unwrap();
            // Phil consents so his lines are visible to JD in the room
            // transcript (the ambient-block assertion needs them to exist).
            add_member(
                &resources,
                group_id,
                phil,
                bot_tenant,
                GroupRole::Owner,
                true,
            )
            .await;
            add_member(
                &resources,
                group_id,
                jd,
                bot_tenant,
                GroupRole::Member,
                jd_consents,
            )
            .await;

            GroupScenario {
                resources,
                bot_tenant,
                phil,
                jd,
                tg_secret,
            }
        }

        /// POST one Telegram supergroup message from `from_id`.
        async fn post_group_message(
            scenario: &GroupScenario,
            update_id: i64,
            from_id: i64,
            text: &str,
        ) {
            let router = MessagingRoutes::routes(Arc::clone(&scenario.resources));
            let resp = AxumTestRequest::post("/api/messaging/webhook/telegram")
                .header("content-type", "application/json")
                .header("x-telegram-bot-api-secret-token", scenario.tg_secret)
                .json(&json!({
                    "update_id": update_id,
                    "message": {
                        "message_id": update_id,
                        "from": { "id": from_id, "first_name": "Member" },
                        "chat": { "id": GROUP_CHAT_ID, "type": "supergroup", "title": "Subject Routing Group" },
                        "text": text
                    }
                }))
                .send(router)
                .await;
            assert_eq!(resp.status_code(), StatusCode::OK);
        }

        /// The named column of the newest assistant row of one member's room
        /// conversation, on whichever backend the test database is.
        /// `CAST(c.user_id AS TEXT)` parses on both dialects — the column is
        /// uuid-typed on `PostgreSQL` and text on `SQLite`. A NULL column and
        /// an absent row both come back as `None`.
        async fn member_row(
            scenario: &GroupScenario,
            member: Uuid,
            column: &str,
        ) -> Option<String> {
            let sql = format!(
                "SELECT m.{column} FROM chat_messages m \
                 JOIN chat_conversations c ON m.conversation_id = c.id \
                 WHERE c.tenant_id = $1 AND CAST(c.user_id AS TEXT) = $2 \
                   AND m.role = 'assistant' \
                 ORDER BY m.created_at DESC LIMIT 1"
            );
            let tenant = scenario.bot_tenant.to_string();
            let member = member.to_string();
            let row: Option<(Option<String>,)> = match scenario.resources.agent.database.backend() {
                DatabaseBackend::SQLite(db) => sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str()))
                    .bind(&tenant)
                    .bind(&member)
                    .fetch_optional(db.pool())
                    .await
                    .unwrap(),
                #[cfg(feature = "postgresql")]
                DatabaseBackend::PostgreSQL(db) => {
                    sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str()))
                        .bind(&tenant)
                        .bind(&member)
                        .fetch_optional(db.pool())
                        .await
                        .unwrap()
                }
            };
            row.and_then(|(value,)| value)
        }

        /// The latest persisted assistant row of one member's room
        /// conversation (each member owns their own row under the bot tenant).
        async fn wait_for_member_reply(scenario: &GroupScenario, member: Uuid) -> Option<String> {
            for _ in 0..150 {
                if let Some(content) = member_row(scenario, member, "content").await {
                    return Some(content);
                }
                sleep(Duration::from_millis(200)).await;
            }
            None
        }

        async fn member_finish_reason(scenario: &GroupScenario, member: Uuid) -> Option<String> {
            member_row(scenario, member, "finish_reason").await
        }

        /// The tool-result block the loop's text wire shape wraps a result in
        /// (embacle's `format_tool_results_as_text`), for the peer tool.
        const PEER_TOOL_RESULT_OPEN: &str = "<tool_result name=\"get_group_member_activities\">";

        /// A substring that never occurs in any prompt, so a verifier scripted
        /// on it reports "supported" for every claim.
        const NEVER_UNSUPPORTED: &str = "zzz-no-claim-carries-this-zzz";

        fn verifier_verdict(request: &str, unsupported_when: &str) -> String {
            if request.contains(unsupported_when) {
                format!(r#"{{"unsupported": ["{unsupported_when}"]}}"#)
            } else {
                r#"{"unsupported": []}"#.to_owned()
            }
        }

        /// A question about a peer is answered with THAT peer's data: the
        /// re-ask carries the consent-gated tool's result for JD — a ride the
        /// roster card cannot have supplied — and never the requester-path
        /// "on your behalf" wording.
        #[tokio::test]
        #[serial]
        async fn a_question_about_a_peer_is_verified_with_the_peers_data() {
            let mock = Arc::new(ScriptedGroupLlm::new(|request| {
                if request.contains("strict fact checker") {
                    verifier_verdict(request, NEVER_UNSUPPORTED)
                } else if request.contains(SUBJECT_FETCHED_MARKER) {
                    GROUNDED_PEER_REPLY.to_owned()
                } else {
                    PEER_DENIAL.to_owned()
                }
            }));
            let requests = mock.request_log();
            let scenario = build_group_scenario(mock, true, true).await;

            post_group_message(&scenario, 7001, PHIL_SENDER, PRONOUN_ASK).await;
            let reply = wait_for_member_reply(&scenario, scenario.phil)
                .await
                .expect("pipeline did not persist an assistant row for the asker within 30s");

            assert!(
                reply.contains(PEER_RIDE_ID),
                "the delivered reply must stand on the peer's fetched ride, got: {reply:?}"
            );
            assert!(
                !reply.contains("jamais eu accès"),
                "the manufactured denial must not survive, got: {reply:?}"
            );

            let seen = requests.lock().unwrap().clone();
            let reask = seen
                .iter()
                .find(|r| r.contains(SUBJECT_FETCHED_MARKER))
                .expect("a subject re-ask reached the wire");
            let evidence_message = reask
                .split("\n---\n")
                .find(|m| m.contains(PEER_TOOL_RESULT_OPEN))
                .expect("the re-ask carries the peer tool's result in wire shape");
            assert!(
                evidence_message.contains(PEER_RIDE_ID),
                "the peer tool's result must carry JD's ride, got: {evidence_message}"
            );
            assert!(
                seen.iter()
                    .all(|r| !r.contains("fetched successfully on your behalf")),
                "the requester-path instruction must never be emitted for a peer subject"
            );
            assert_ne!(
                member_finish_reason(&scenario, scenario.phil)
                    .await
                    .as_deref(),
                Some("capability_claim_unverified"),
                "a fully verified peer answer is ordinary history"
            );
        }

        /// The peer has not consented: the re-ask carries the tool's own
        /// refusal, the delivered reply says so honestly, the row is stamped
        /// as moment-in-time truth — and the room's ambient block scrubs the
        /// denial before it reaches the next member's prompt.
        #[tokio::test]
        #[serial]
        async fn a_declined_peer_fetch_is_reported_honestly_and_never_replays_into_the_room() {
            let mock = Arc::new(ScriptedGroupLlm::new(|request| {
                if request.contains(SUBJECT_DECLINED_MARKER) {
                    HONEST_DECLINE_REPLY.to_owned()
                } else {
                    PEER_DENIAL.to_owned()
                }
            }));
            let requests = mock.request_log();
            let scenario = build_group_scenario(mock, false, true).await;

            post_group_message(&scenario, 7101, PHIL_SENDER, PRONOUN_ASK).await;
            let reply = wait_for_member_reply(&scenario, scenario.phil)
                .await
                .expect("pipeline did not persist an assistant row for the asker within 30s");
            assert!(
                reply.contains("pas encore partagé"),
                "the honest consent answer must be delivered, got: {reply:?}"
            );

            let seen = requests.lock().unwrap().clone();
            let reask = seen
                .iter()
                .find(|r| r.contains(SUBJECT_DECLINED_MARKER))
                .expect("a subject re-ask with the decline reached the wire");
            let decline_block = reask
                .split("\n---\n")
                .find(|m| m.contains(PEER_TOOL_RESULT_OPEN))
                .expect("the decline is relayed in tool-result wire shape");
            assert!(
                decline_block.contains("\"error\"")
                    && decline_block.contains("hasn't shared their data"),
                "the tool's own consent refusal must be the evidence, got: {decline_block}"
            );
            assert!(
                seen.iter()
                    .all(|r| !r.contains("fetched successfully on your behalf")),
                "the requester's activities must never be presented as answering the question"
            );
            assert_eq!(
                member_finish_reason(&scenario, scenario.phil)
                    .await
                    .as_deref(),
                Some("capability_claim_unverified"),
                "a consent denial is true now, not forever: it must not replay"
            );

            // The other member's next turn reads the room through the ambient
            // block: the coaching line survives, the denial does not.
            let before = requests.lock().unwrap().len();
            post_group_message(&scenario, 7102, JD_SENDER, "Salut, je suis là").await;
            wait_for_member_reply(&scenario, scenario.jd)
                .await
                .expect("pipeline did not persist an assistant row for the peer within 30s");
            let later = requests.lock().unwrap()[before..].to_vec();
            let ambient = later
                .iter()
                .find(|r| r.contains("Recent group chat"))
                .expect("the peer's turn carried the room's ambient block");
            assert!(
                ambient.contains("sortie facile ce soir"),
                "the coaching sentence of the earlier reply must reach the room: {ambient}"
            );
            assert!(
                !ambient.contains("pas accès aux données de Jean-Daniel"),
                "the stamped denial must be scrubbed from the ambient block: {ambient}"
            );
        }

        /// A replacement that invents a number about the peer is re-verified
        /// against the fetched data and repaired before delivery.
        #[tokio::test]
        #[serial]
        async fn a_replacement_that_fabricates_about_the_peer_is_re_verified_and_repaired() {
            let mock = Arc::new(ScriptedGroupLlm::new(|request| {
                if request.contains("strict fact checker") {
                    verifier_verdict(request, "999 km")
                } else if request.contains("A check found no support for these claims") {
                    REPAIRED_PEER_REPLY.to_owned()
                } else if request.contains(SUBJECT_FETCHED_MARKER) {
                    FABRICATED_PEER_REPLY.to_owned()
                } else {
                    PEER_DENIAL.to_owned()
                }
            }));
            let scenario = build_group_scenario(mock, true, true).await;

            post_group_message(&scenario, 7201, PHIL_SENDER, PRONOUN_ASK).await;
            let reply = wait_for_member_reply(&scenario, scenario.phil)
                .await
                .expect("pipeline did not persist an assistant row for the asker within 30s");

            assert!(
                reply.contains("60 km"),
                "the repaired reply must stand on the fetched ride, got: {reply:?}"
            );
            assert!(
                !mentions_number(&reply, "999"),
                "the fabricated number must not be delivered, got: {reply:?}"
            );
            assert_ne!(
                member_finish_reason(&scenario, scenario.phil)
                    .await
                    .as_deref(),
                Some("capability_claim_unverified"),
                "a repaired, verified reply is ordinary history"
            );
        }

        /// carnet#140: a member whose own provider is auth-dead asks for their
        /// own data in the shared room. The verification fetch fails
        /// auth-shaped and the reconnect re-challenge fires — but the
        /// room-visible reply must be the linkless sentence: the hosted-login
        /// link is scoped to that one member's `(user, tenant, provider)`, and
        /// posted to the room any member could tap it and land on the asker's
        /// provider reconnect. The DM re-challenge keeps its link
        /// (`fabricated_claim_with_dead_provider_becomes_a_reconnect_challenge`
        /// pins that, unchanged).
        #[tokio::test]
        #[serial]
        async fn a_dead_provider_room_turn_gets_the_linkless_re_challenge() {
            let mock = Arc::new(ScriptedGroupLlm::new(|_request| {
                FABRICATED_CLAIM.to_owned()
            }));
            let scenario = build_group_scenario(mock, true, false).await;

            post_group_message(
                &scenario,
                7301,
                PHIL_SENDER,
                "Propose-moi une sortie basée sur mes activités récentes",
            )
            .await;
            let reply = wait_for_member_reply(&scenario, scenario.phil)
                .await
                .expect("pipeline did not persist an assistant row for the asker within 30s");

            assert!(
                reply.contains("Strava"),
                "the room reply must still name the dropped provider, got: {reply:?}"
            );
            assert!(
                !reply.contains("/r/") && !reply.contains("http"),
                "a user-scoped login link must never be persisted for a shared room, \
                 got: {reply:?}"
            );

            let delivered = wait_for_outbound_body(&scenario.resources, scenario.bot_tenant)
                .await
                .expect("pipeline did not record an outbound messaging_messages row within 30s");
            assert!(
                delivered.contains("Strava"),
                "the delivered room reply must name the dropped provider, got: {delivered:?}"
            );
            assert!(
                !delivered.contains("/r/") && !delivered.contains("http"),
                "a user-scoped login link must never reach a shared room, got: {delivered:?}"
            );

            // The reconnect sentence describes this moment only — connection
            // state is re-derived every turn — so the room turn is stamped out
            // of later prompts exactly as the DM one is.
            assert_eq!(
                member_finish_reason(&scenario, scenario.phil)
                    .await
                    .as_deref(),
                Some("capability_claim_unverified"),
                "a moment-in-time reconnect reply must be stamped so it never replays"
            );
        }
    }
}

/// carnet#2041: a "no tool" answer given before the agent saw its whole tool
/// list is asked again once, with every tool loaded, before the person sees
/// it.
///
/// Live 2026-12-07: a coach asked to record Strava sessions on intervals.icu,
/// 60 of the turn's 69 tools went out deferred, one broad search returned 20
/// read tools, and the agent answered «I can't do that with the tools I have.»
/// without ever loading `record_session_done`.
///
/// The turns run on an Anthropic-led chain whose model defers, so the
/// pipeline sends every tool outside the loaded core deferred, as production
/// does. The model is scripted by what each request carries: the
/// `capability_retry` prompt in its system message marks the re-ask, and the
/// last message says which step of the loop it is. Never by a call counter:
/// the pipeline asks a language question and runs background passes too.
mod capability_retry {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use embacle::types::{ToolCallRequest, ToolDefinition};
    use futures_util::stream;
    use pierre_chat_pipeline::{
        CommandPersistence, InputSource, PipelineHooks, ServedTurn, SurfaceId, SurfaceProfile,
        SurfaceRequest, TurnEnvelope, TurnOrigin, TurnRequest,
    };
    use pierre_config::environment::ServerConfig;
    use pierre_contremaitre::messaging_strings::{
        MessagingStringsRegistry, KEY_CAPABILITY_REFUSAL,
    };
    use pierre_core::errors::AppError;
    use pierre_core::llm::{
        ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, MessageRole,
        StreamChunk, TokenUsage,
    };
    use pierre_core::models::{
        ConversationTurnId, PostPurpose, UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON,
    };
    use pierre_core::permissions::scopes::OAuthScope;
    use pierre_core::transport::Transport;
    use pierre_llm::config::LlmChain;
    use pierre_llm::prompts::CAPABILITY_RETRY_PROMPT;
    use serde_json::{json, Value};
    use uuid::Uuid;

    use crate::common::{
        create_test_server_resources_with_chat_provider_and_config, create_test_user_with_plan,
        test_server_config,
    };
    use crate::helpers::language_classification::language_classification_reply;

    /// A model the pipeline sends deferred tools (`chat_catalogue::defers_on`).
    const MODEL: &str = "claude-sonnet-5-5";

    /// What the person asked. Everything a session record may carry is in
    /// it: no figure from another app reaches the write.
    const ASK: &str = "Please log my run from December 6 on my intervals.icu calendar: \
                       10 km in 52 minutes, felt easy.";

    /// What the re-ask answers once its write came back.
    const RECORDED: &str = "Logged on your calendar: 10 km in 52 minutes, felt easy.";

    /// What a re-ask that still refuses says after the sentence.
    const STILL_REFUSING_REASON: &str = "There is no session planned on December 6 to \
                                         record against; tell me another day and I will log it.";

    /// The catalogued capability refusal, as the English system prompt gives it.
    fn refusal() -> String {
        MessagingStringsRegistry::new().get(KEY_CAPABILITY_REFUSAL, "en")
    }

    /// A line of the `capability_retry` prompt: present in the re-ask's
    /// system message and in nothing the first pass sends.
    fn retry_marker() -> &'static str {
        CAPABILITY_RETRY_PROMPT
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .expect("the capability_retry prompt has a first line")
    }

    /// How the first pass answers the person.
    #[derive(Clone, Copy)]
    enum FirstPass {
        /// The refusal, with no search run.
        Refuses,
        /// The refusal, after a search that returned fewer tools than its
        /// limit: it showed every tool it matched.
        SearchesShortThenRefuses,
        /// A write, then the refusal.
        WritesThenRefuses,
    }

    /// How the re-ask answers.
    #[derive(Clone, Copy)]
    enum Retry {
        /// Records the session with what the person stated, then says so.
        Records,
        /// The refusal again, with its reason and what it can do instead.
        StillRefuses,
    }

    /// One coaching request as the model received it.
    #[derive(Debug, Clone)]
    struct Seen {
        /// Its system message carried the `capability_retry` prompt.
        retry: bool,
        /// The tools that went out deferred.
        deferred: Vec<String>,
        /// The tools that went out loaded.
        loaded: Vec<String>,
    }

    struct UnseenToolModel {
        first_pass: FirstPass,
        retry: Retry,
        seen: Mutex<Vec<Seen>>,
    }

    impl UnseenToolModel {
        fn new(first_pass: FirstPass, retry: Retry) -> Self {
            Self {
                first_pass,
                retry,
                seen: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }

        fn retries(&self) -> Vec<Seen> {
            self.seen().into_iter().filter(|seen| seen.retry).collect()
        }
    }

    fn answer(
        content: &str,
        tool_calls: Option<Vec<ToolCallRequest>>,
        replay_blocks: Option<Vec<Value>>,
    ) -> ChatResponse {
        ChatResponse {
            replay_blocks,
            content: content.to_owned(),
            model: MODEL.to_owned(),
            usage: Some(TokenUsage::new(30, 10, 40)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls,
        }
    }

    /// The write the person asked for, with only what they stated.
    fn record_session_done() -> Vec<ToolCallRequest> {
        vec![ToolCallRequest {
            id: "call-record".to_owned(),
            function_name: "record_session_done".to_owned(),
            arguments: json!({
                "event_id": "planned-2026-12-06",
                "date": "2026-12-06",
                "duration_minutes": 52,
                "notes": "10 km, felt easy",
            }),
        }]
    }

    /// A write the first pass makes before it refuses.
    fn remember_fact() -> Vec<ToolCallRequest> {
        vec![ToolCallRequest {
            id: "call-remember".to_owned(),
            function_name: "remember_fact".to_owned(),
            arguments: json!({
                "kind": "preference",
                "predicate_code": "logs_runs_on_calendar",
                "object": "intervals.icu",
                "confidence": 0.9,
            }),
        }]
    }

    /// One search that returned two tools of the five it could.
    fn short_search() -> Vec<Value> {
        vec![
            json!({"type": "server_tool_use", "id": "srvtoolu_1",
                "name": "tool_search_tool_regex", "input": {"pattern": "session", "limit": 5}}),
            json!({"type": "tool_search_tool_result", "tool_use_id": "srvtoolu_1",
                "content": {"type": "tool_search_tool_search_result", "tool_references": [
                    {"type": "tool_reference", "tool_name": "get_planned_workouts"},
                    {"type": "tool_reference", "tool_name": "query_activities"}]}}),
        ]
    }

    #[async_trait]
    impl LlmProvider for UnseenToolModel {
        fn name(&self) -> &'static str {
            "unseen_tool_mock"
        }
        fn display_name(&self) -> &'static str {
            "Unseen-tool Mock LLM (capability retry e2e)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            MODEL
        }
        fn available_models(&self) -> &[String] {
            &[]
        }

        async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
            if let Some(locale) = language_classification_reply(request) {
                return Ok(answer(&locale, None, None));
            }
            // Background passes (memory extraction, judges) carry no tools.
            let Some(tools) = request.tools.as_deref().filter(|tools| !tools.is_empty()) else {
                return Ok(answer("[]", None, None));
            };
            let retry = request.messages.iter().any(|message| {
                message.role == MessageRole::System && message.content.contains(retry_marker())
            });
            let (deferred, loaded): (Vec<_>, Vec<_>) =
                tools.iter().partition(|tool| tool.defer_loading);
            let names = |tools: Vec<&ToolDefinition>| -> Vec<String> {
                tools.into_iter().map(|tool| tool.name.clone()).collect()
            };
            self.seen.lock().unwrap().push(Seen {
                retry,
                deferred: names(deferred),
                loaded: names(loaded),
            });
            let last = request
                .messages
                .last()
                .map_or("", |message| message.content.as_str());
            Ok(if last.contains("[Tool Result for record_session_done]") {
                answer(RECORDED, None, None)
            } else if last.contains("[Tool Result for remember_fact]") {
                answer(&refusal(), None, None)
            } else if retry {
                match self.retry {
                    Retry::Records => answer("", Some(record_session_done()), None),
                    Retry::StillRefuses => answer(
                        &format!("{} {STILL_REFUSING_REASON}", refusal()),
                        None,
                        None,
                    ),
                }
            } else {
                match self.first_pass {
                    FirstPass::Refuses => answer(&refusal(), None, None),
                    FirstPass::SearchesShortThenRefuses => {
                        answer(&refusal(), None, Some(short_search()))
                    }
                    FirstPass::WritesThenRefuses => answer("", Some(remember_fact()), None),
                }
            })
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            let chunk = StreamChunk {
                delta: String::new(),
                is_final: true,
                finish_reason: Some("stop".to_owned()),
            };
            Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// One turn asking [`ASK`] of `model`, on an Anthropic-led chain whose
    /// tools beyond the core go out deferred when `defer_tools` says so.
    async fn turn(
        model: UnseenToolModel,
        defer_tools: bool,
        origin: TurnOrigin,
    ) -> (Arc<UnseenToolModel>, Box<TurnEnvelope>) {
        let model = Arc::new(model);
        let mut config = ServerConfig {
            llm_chain: LlmChain::parse(&format!("anthropic={MODEL}")),
            ..test_server_config()
        };
        config.chat_tools.defer_tools = defer_tools;
        let provider: Arc<dyn LlmProvider> = Arc::<UnseenToolModel>::clone(&model);
        let resources =
            create_test_server_resources_with_chat_provider_and_config(provider, config)
                .await
                .unwrap();
        let (user_id, _user, tenant_id) = create_test_user_with_plan(
            &resources.agent.database,
            &format!("capability-retry-{}@example.com", Uuid::new_v4()),
            "professional",
        )
        .await
        .unwrap();
        let conversation = resources
            .agent
            .database
            .repositories()
            .chat
            .create_conversation(
                &user_id.to_string(),
                tenant_id,
                "Calendar",
                MODEL,
                None,
                None,
            )
            .await
            .unwrap();
        let profile = SurfaceProfile::resolve(&SurfaceRequest {
            surface: SurfaceId::Web,
            locale: "en".to_owned(),
            transport: None,
            prose_contract: None,
        });
        let served = pierre_chat_pipeline::execute(
            &resources.chat_pipeline_context(),
            TurnRequest {
                origin,
                input_source: InputSource::Typed,
                conversation_id: conversation.id,
                user_id,
                conversation_tenant_id: tenant_id,
                tool_tenant_id: tenant_id,
                content: ASK.to_owned(),
                turn_id: ConversationTurnId::new(),
                ambient_context: None,
                quote: None,
                channel_type: "web",
                transport: Transport::WebApp,
                is_direct_message: true,
                ambient_group_fallback: false,
                command_persistence: CommandPersistence::Always,
                sender_id: None,
                caller: None,
                hooks: PipelineHooks::none(),
                grant: OAuthScope::self_grant(),
            },
            &profile,
        )
        .await
        .expect("the turn is served");
        let ServedTurn::Pipeline(envelope) = served else {
            panic!("a plain-prose turn runs the pipeline");
        };
        (model, envelope)
    }

    /// The incident shape: the write went out deferred, the agent never
    /// searched and refused. The re-ask sends every tool loaded with the
    /// retry instruction, calls `record_session_done` with what the person
    /// stated, and its answer is the reply.
    #[tokio::test]
    async fn an_early_refusal_is_asked_again_and_records_what_the_person_stated() {
        let (model, envelope) = turn(
            UnseenToolModel::new(FirstPass::Refuses, Retry::Records),
            true,
            TurnOrigin::Athlete,
        )
        .await;

        let seen = model.seen();
        let first = seen.first().expect("the coaching turn reached the model");
        assert!(!first.retry, "the first pass carries no retry: {seen:?}");
        assert!(
            first
                .deferred
                .iter()
                .any(|name| name == "record_session_done"),
            "premise: the write went out deferred on the first pass: {first:?}"
        );
        let retries = model.retries();
        assert_eq!(
            retries.len(),
            2,
            "one re-ask: its call to the write, then its answer to the result: {seen:?}"
        );
        assert!(
            retries.iter().all(|retry| retry.deferred.is_empty()),
            "the re-ask sends every tool loaded: {retries:?}"
        );
        assert!(
            retries[0]
                .loaded
                .iter()
                .any(|name| name == "record_session_done"),
            "the write is loaded on the re-ask: {retries:?}"
        );

        let reply = &envelope.assistant.message;
        assert!(
            reply.content.contains(RECORDED),
            "the re-ask's answer is the reply, got: {:?}",
            reply.content
        );
        assert!(
            !reply.content.contains(&refusal()),
            "the early refusal never reaches the person, got: {:?}",
            reply.content
        );
        assert_ne!(
            reply.finish_reason.as_deref(),
            Some(UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON),
            "an answered re-ask is ordinary history"
        );
    }

    /// A re-ask that still refuses is delivered, with its reason, and kept out
    /// of every later prompt. It is asked once, never again.
    #[tokio::test]
    async fn a_reask_that_still_refuses_is_stamped() {
        let (model, envelope) = turn(
            UnseenToolModel::new(FirstPass::Refuses, Retry::StillRefuses),
            true,
            TurnOrigin::Athlete,
        )
        .await;

        assert_eq!(model.retries().len(), 1, "one re-ask per turn");
        let reply = &envelope.assistant.message;
        assert!(
            reply.content.contains(STILL_REFUSING_REASON),
            "the re-ask's refusal, with its reason, is the reply, got: {:?}",
            reply.content
        );
        assert_eq!(
            reply.finish_reason.as_deref(),
            Some(UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON),
            "a refusal the platform could not stand behind never replays"
        );
    }

    /// A turn that wrote is never asked again: a second run of its loop could
    /// repeat the write.
    #[tokio::test]
    async fn no_reask_when_the_first_pass_wrote() {
        let (model, envelope) = turn(
            UnseenToolModel::new(FirstPass::WritesThenRefuses, Retry::Records),
            true,
            TurnOrigin::Athlete,
        )
        .await;

        assert_eq!(
            model.retries().len(),
            0,
            "a turn that wrote was asked again: {:?}",
            model.seen()
        );
        assert!(envelope.assistant.message.content.contains(&refusal()));
    }

    /// A search that came back with fewer tools than its limit showed every
    /// tool it matched: the agent saw the list and its refusal stands.
    #[tokio::test]
    async fn no_reask_after_a_search_that_came_back_short() {
        let (model, envelope) = turn(
            UnseenToolModel::new(FirstPass::SearchesShortThenRefuses, Retry::Records),
            true,
            TurnOrigin::Athlete,
        )
        .await;

        assert_eq!(
            model.retries().len(),
            0,
            "a refusal after a short search was asked again: {:?}",
            model.seen()
        );
        assert!(envelope.assistant.message.content.contains(&refusal()));
    }

    /// A turn the platform composed has nobody waiting on its answer.
    #[tokio::test]
    async fn no_reask_on_a_platform_turn() {
        let (model, _envelope) = turn(
            UnseenToolModel::new(FirstPass::Refuses, Retry::Records),
            true,
            TurnOrigin::Platform(PostPurpose::Routine),
        )
        .await;

        assert!(
            !model.seen().is_empty(),
            "premise: the platform turn reached the model"
        );
        assert_eq!(
            model.retries().len(),
            0,
            "a platform turn was asked again: {:?}",
            model.seen()
        );
    }

    /// A turn whose tools all went out loaded saw them all.
    #[tokio::test]
    async fn no_reask_when_every_tool_was_loaded() {
        let (model, envelope) = turn(
            UnseenToolModel::new(FirstPass::Refuses, Retry::Records),
            false,
            TurnOrigin::Athlete,
        )
        .await;

        let seen = model.seen();
        assert!(
            seen.first().is_some_and(|first| first.deferred.is_empty()),
            "premise: nothing went out deferred: {seen:?}"
        );
        assert_eq!(
            model.retries().len(),
            0,
            "a turn that saw every tool was asked again: {seen:?}"
        );
        assert!(envelope.assistant.message.content.contains(&refusal()));
    }
}
