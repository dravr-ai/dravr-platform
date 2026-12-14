// ABOUTME: Reusable e2e fixture for slash commands and guided walks — real webhook → ingress → pipeline → mock LLM
// ABOUTME: Builds linked members with own tenants, binds supergroups, posts DM/room turns, reads ledger and DB state
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The canonical fixture for driving a slash command or a guided-walk turn
//! through the REAL messaging path: a signed Telegram webhook into
//! `MessagingRoutes`, through ingress (ambient gate, slash dispatch, session
//! resolution) and the chat pipeline, against a deterministic routing mock at
//! the LLM seam. Nothing here shortcuts the wire — the handler-level fixtures
//! (`room_guided_walk_test`) prove component contracts; this proves the path.
//!
//! Wired the way PRODUCTION wires a provider: `chat_provider` set,
//! `llm_provider` None (`create_test_server_resources_with_chat_provider`) —
//! background fact extraction reads only `chat_provider` and silently skips
//! without it, which is exactly the inert-feature trap the `with_llm` helper
//! documents.

#![allow(dead_code)]

use pierre_core::transport::TransportPolicy;
use pierre_test_support::account::accept_current_terms;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::offline_channel::{name_fixture_bot, OfflineSendAdapters};
use async_trait::async_trait;
use axum::http::StatusCode;
use dravr_tronc::dates::Timestamp;
use futures_util::stream;
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk, TokenUsage,
};
use pierre_core::models::agents::{
    Agent, AgentCategory, AgentVisibility, CreateSystemAgentRequest,
};
use pierre_core::models::groups::{
    CoachConsents, CoachingGroup, GroupDigestMode, GroupMember, GroupRespondMode, GroupRole,
};
use pierre_core::models::{ConnectionType, OnboardingState, Tenant, TenantId, User, UserStatus};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::backends::{
    CreateChannelLinkParams, MessagingRepository, UpsertChannelConfigParams,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use pierre_memory::{FactSource, UserFact};
use serde_json::{json, Value};
use tokio::task::spawn_blocking;
use tokio::time::sleep;
use uuid::Uuid;

use super::axum_test::AxumTestRequest;
use super::language_classification::language_classification_reply;

/// Numeric bot id encoded in the fixture bot token's prefix.
pub(crate) const BOT_ID: i64 = 54_321;
/// Fixture bot token — canot derives the bot id from the prefix before `:`.
pub(crate) const BOT_TOKEN: &str = "54321:COMMAND_E2E_BOT";
/// Bot username seeded into canot's process-wide identity cache, so mention
/// detection never issues a live `getMe` from the suite.
pub(crate) const BOT_USERNAME: &str = "dravr_command_e2e_bot";
/// Webhook secret the fixture channel config registers and every post signs.
pub(crate) const TG_SECRET: &str = "command_e2e_tg_secret";

/// Bcrypt cost the fixture hashes its members' passwords at.
///
/// No fixture member ever authenticates by password: a member reaches the
/// server through a signed Telegram webhook and a channel link, so the stored
/// hash only has to be a well-formed bcrypt digest. At the test profile's
/// opt-level `bcrypt::DEFAULT_COST` (12) costs about a second per member, and
/// the catalog matrix builds one member per command in each of its two lanes.
const FIXTURE_BCRYPT_COST: u32 = 4;

/// System-prompt marker of a background fact-extraction request
/// (`PROVENANCE_ADDENDUM`, `pierre-services/src/memory_extraction.rs`).
const EXTRACTION_MARKER: &str = "## Provenance (required)";
/// System-prompt marker of a playbook advice-capture request
/// (the catalogue's `advice_extraction` system prompt).
const ADVICE_MARKER: &str = "You analyze a fitness coaching exchange";
/// System-prompt marker of the Layer-5 claim judge
/// (the catalogue's `claim_judge` system prompt).
const JUDGE_MARKER: &str = "You are the final-stage fact checker";

/// Deterministic routing mock for the ONE shared `chat_provider` seam.
///
/// That seam serves four consumers — the coaching turn, background fact
/// extraction, playbook advice capture, and the Layer-5 claim judge — so a
/// mock that answers them all with one reply corrupts every count and every
/// queue. Requests are classified by the background prompts' own markers;
/// only unmatched requests are coaching turns.
///
/// Mock is test-only (CLAUDE.md): the LLM boundary is the assertion point
/// itself here; the realistic counterpart is the live chat-eval lane.
pub(crate) struct RouterLlm {
    model: String,
    /// Coaching-turn replies, popped in order; the last one repeats. Keep
    /// them under 40 characters and free of advice cues ("commence",
    /// "essaie", "cette semaine"…) so `looks_like_recommendation` never
    /// routes a turn reply into advice capture mid-test.
    turn_replies: Mutex<Vec<String>>,
    /// Content-routed extraction replies: the first rule whose needle occurs
    /// in the request text wins; unmatched extractions answer `[]`. Routing
    /// by content rather than order is what makes the queue immune to the
    /// background workers' scheduling.
    extraction_rules: Mutex<Vec<(String, String)>>,
    pub turn_calls: Arc<AtomicUsize>,
    pub extraction_calls: Arc<AtomicUsize>,
    pub background_calls: Arc<AtomicUsize>,
    pub seen_turn_requests: Arc<Mutex<Vec<String>>>,
}

impl RouterLlm {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            model: "mock-model".to_owned(),
            turn_replies: Mutex::new(vec!["OK.".to_owned()]),
            extraction_rules: Mutex::new(Vec::new()),
            turn_calls: Arc::new(AtomicUsize::new(0)),
            extraction_calls: Arc::new(AtomicUsize::new(0)),
            background_calls: Arc::new(AtomicUsize::new(0)),
            seen_turn_requests: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Replace the coaching-turn reply script (popped in order, last repeats).
    pub(crate) fn set_turn_replies(&self, replies: &[&str]) {
        *self.turn_replies.lock().unwrap() = replies.iter().map(|r| (*r).to_owned()).collect();
    }

    /// When an extraction request's text contains `needle`, answer with
    /// `json_array` (the bare `RawFact` array `parse_raw_facts` expects).
    pub(crate) fn extraction_rule(&self, needle: &str, json_array: &str) {
        self.extraction_rules
            .lock()
            .unwrap()
            .push((needle.to_owned(), json_array.to_owned()));
    }

    fn reply_for(&self, request: &ChatRequest) -> String {
        if let Some(locale) = language_classification_reply(request) {
            self.background_calls.fetch_add(1, Ordering::SeqCst);
            return locale;
        }
        let text = serde_json::to_string(&request.messages).unwrap_or_default();
        if text.contains(EXTRACTION_MARKER) {
            self.extraction_calls.fetch_add(1, Ordering::SeqCst);
            let rules = self.extraction_rules.lock().unwrap();
            return rules
                .iter()
                .find(|(needle, _)| text.contains(needle.as_str()))
                .map_or_else(|| "[]".to_owned(), |(_, reply)| reply.clone());
        }
        if text.contains(ADVICE_MARKER) {
            self.background_calls.fetch_add(1, Ordering::SeqCst);
            return "[]".to_owned();
        }
        if text.contains(JUDGE_MARKER) {
            self.background_calls.fetch_add(1, Ordering::SeqCst);
            return r#"{"verdict":"unverifiable","confidence":0.2,"rationale":"mock judge"}"#
                .to_owned();
        }
        self.turn_calls.fetch_add(1, Ordering::SeqCst);
        self.seen_turn_requests.lock().unwrap().push(text);
        let mut replies = self.turn_replies.lock().unwrap();
        if replies.len() > 1 {
            replies.remove(0)
        } else {
            replies.first().cloned().unwrap_or_else(|| "OK.".to_owned())
        }
    }
}

#[async_trait]
impl LlmProvider for RouterLlm {
    fn name(&self) -> &'static str {
        "mock"
    }
    fn display_name(&self) -> &'static str {
        "Routing mock LLM (command e2e)"
    }
    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::STREAMING
            | LlmCapabilities::FUNCTION_CALLING
            | LlmCapabilities::SYSTEM_MESSAGES
    }
    fn default_model(&self) -> &str {
        &self.model
    }
    fn available_models(&self) -> &[String] {
        &[]
    }
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
        Ok(ChatResponse {
            replay_blocks: None,
            content: self.reply_for(request),
            model: self.model.clone(),
            usage: Some(TokenUsage::new(42, 11, 53)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }
    async fn complete_stream(&self, request: &ChatRequest) -> Result<ChatStream, AppError> {
        let chunk = StreamChunk {
            delta: self.reply_for(request),
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        };
        Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
    }
    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// One linked human: an Active user owning their own tenant, channel-linked
/// under the bot tenant.
#[derive(Clone)]
pub(crate) struct Member {
    pub user_id: Uuid,
    pub home_tenant: TenantId,
    pub channel_user_id: String,
}

/// The base fixture: server with production LLM wiring, a bot tenant with a
/// Telegram channel config, and the seeded bot-identity cache.
pub(crate) struct CommandE2e {
    pub resources: Arc<ServerContext>,
    pub llm: Arc<RouterLlm>,
    /// The offline factory every webhook of this fixture is routed on, kept
    /// so a test reads back what the bot was asked to put on the wire.
    pub adapters: Arc<OfflineSendAdapters>,
    /// The bot tenant's owner — the admin a system agent under that tenant
    /// is created by.
    pub bot_owner: Uuid,
    pub bot_tenant: TenantId,
    update_id: AtomicI64,
    sender_seq: AtomicI64,
}

/// `CommandE2e` plus one coaching group bound to a Telegram supergroup.
pub(crate) struct RoomE2e {
    pub base: Arc<CommandE2e>,
    pub group_id: Uuid,
    pub chat_id: i64,
}

/// The webhook ACK the ingress returns.
pub(crate) struct WebhookOutcome {
    pub status: StatusCode,
    pub body: Value,
}

impl WebhookOutcome {
    /// The ingress recognition proxy: a slash command handled synchronously
    /// stores no pipeline message.
    pub(crate) fn messages_stored(&self) -> i64 {
        self.body
            .get("messages_stored")
            .and_then(Value::as_i64)
            .unwrap_or(-1)
    }
}

/// The repo-root `commands/` catalog directory, from the crate manifest.
pub(crate) fn commands_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(|root| root.join("commands"))
        .expect("repo root resolves from CARGO_MANIFEST_DIR")
}

async fn create_user_with_own_tenant(resources: &ServerContext, email: &str) -> (Uuid, TenantId) {
    let password_hash =
        spawn_blocking(|| bcrypt::hash("CommandE2e123!", FIXTURE_BCRYPT_COST).unwrap())
            .await
            .unwrap();
    let mut user = User::new(
        email.to_owned(),
        password_hash,
        Some("Command E2e".to_owned()),
    );
    user.user_status = UserStatus::Active;
    user.approved_by = Some(user.id);
    user.approved_at = Some(Timestamp::now());
    let user_id = user.id;
    resources.common.repos.users.create(&user).await.unwrap();
    accept_current_terms(&resources.common.repos, user.id)
        .await
        .unwrap();

    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: format!("Own Tenant {email}"),
        slug: format!("cmd-e2e-{tenant_id}"),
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

impl CommandE2e {
    /// Wrap a pre-built server into the fixture: register the bot tenant,
    /// its Telegram channel config, and seed canot's bot-identity cache for
    /// mention detection.
    ///
    /// `resources` MUST come from
    /// `common::create_test_server_resources_with_chat_provider(llm)` — the
    /// production wiring (`chat_provider` set, `llm_provider` None). The
    /// `with_llm` factory starves background extraction silently, the
    /// documented inert-feature trap. The harness cannot build the server
    /// itself: `helpers/` compiles into every test binary, and `common` only
    /// exists in the binaries that declare it.
    pub(crate) async fn start(resources: Arc<ServerContext>, llm: Arc<RouterLlm>) -> Arc<Self> {
        Self::start_on(resources, llm, Arc::new(OfflineSendAdapters::default())).await
    }

    /// [`Self::start`] whose webhook route sends through `adapters` — pass the
    /// factory `resources` was built on, and [`Self::adapters`] then also holds
    /// what the platform posted into a chat on its own (the group chat poster).
    pub(crate) async fn start_on(
        resources: Arc<ServerContext>,
        llm: Arc<RouterLlm>,
        adapters: Arc<OfflineSendAdapters>,
    ) -> Arc<Self> {
        name_fixture_bot(BOT_ID, BOT_USERNAME);

        let (bot_owner, bot_tenant) = create_user_with_own_tenant(
            &resources,
            &format!("cmd_e2e_bot_{}@example.com", Uuid::new_v4()),
        )
        .await;

        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
        db.upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: bot_tenant,
            channel_type: "telegram",
            api_key: None,
            api_secret: None,
            webhook_secret: Some(TG_SECRET),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: Some(BOT_TOKEN),
            is_active: true,
        })
        .await
        .unwrap();

        Arc::new(Self {
            resources,
            llm,
            adapters,
            bot_owner,
            bot_tenant,
            update_id: AtomicI64::new(1_000),
            sender_seq: AtomicI64::new(7_000),
        })
    }

    /// A fresh linked member: own tenant, telegram link under the bot tenant,
    /// and (optionally) a synthetic provider connection so load snapshots and
    /// prefetches have a data source to name.
    pub(crate) async fn linked_member(&self, with_provider: bool) -> Member {
        let seq = self.sender_seq.fetch_add(1, Ordering::SeqCst);
        let email = format!("cmd_e2e_member_{seq}_{}@example.com", Uuid::new_v4());
        let (user_id, home_tenant) = create_user_with_own_tenant(&self.resources, &email).await;
        if with_provider {
            self.resources
                .common
                .repos
                .provider_connections
                .register_connection(
                    user_id,
                    home_tenant,
                    "synthetic",
                    &ConnectionType::Synthetic,
                    None,
                )
                .await
                .unwrap();
        }
        let channel_user_id = seq.to_string();
        let db: &dyn MessagingRepository = &*self.resources.common.repos.messaging;
        db.create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: self.bot_tenant,
            user_id: &user_id.to_string(),
            channel_type: "telegram",
            channel_user_id: &channel_user_id,
            display_name: Some("Command E2e Member"),
        })
        .await
        .unwrap();
        Member {
            user_id,
            home_tenant,
            channel_user_id,
        }
    }

    async fn post_update(&self, message: Value) -> WebhookOutcome {
        self.post_update_on(Arc::<OfflineSendAdapters>::clone(&self.adapters), message)
            .await
    }

    /// Post one update through the webhook route mounted on `adapters`.
    async fn post_update_on(
        &self,
        adapters: Arc<OfflineSendAdapters>,
        message: Value,
    ) -> WebhookOutcome {
        let update_id = self.update_id.fetch_add(1, Ordering::SeqCst);
        let router = MessagingRoutes::routes_with_adapters(Arc::clone(&self.resources), adapters);
        let resp = AxumTestRequest::post("/api/messaging/webhook/telegram")
            .header("content-type", "application/json")
            .header("x-telegram-bot-api-secret-token", TG_SECRET)
            .json(&json!({ "update_id": update_id, "message": message }))
            .send(router)
            .await;
        let status = resp.status_code();
        let body: Value = resp.json();
        assert_eq!(status, StatusCode::OK, "webhook rejected: {body}");
        WebhookOutcome { status, body }
    }

    /// A system agent under `tenant`, created by `owner`: the FK a coaching
    /// group needs, and the agent the channel-group bootstrap picks when a
    /// supergroup first speaks (`create_test_server_resources` seeds none).
    pub(crate) async fn seed_coach_agent(
        &self,
        owner: Uuid,
        tenant: TenantId,
        title: &str,
    ) -> Agent {
        self.resources
            .common
            .repos
            .agents
            .create_system_agent(
                owner,
                tenant,
                &CreateSystemAgentRequest {
                    title: title.to_owned(),
                    description: None,
                    system_prompt: "You are a concise test coach.".to_owned(),
                    category: AgentCategory::Training,
                    tags: vec![],
                    sample_prompts: vec![],
                    visibility: AgentVisibility::Global,
                },
            )
            .await
            .unwrap()
    }

    /// An UNADDRESSED supergroup text from the raw channel sender `sender`
    /// in `chat_id` — bound to a room or not, linked or not. The primitive
    /// every room send builds on; `RoomE2e` names the chat and the member.
    pub(crate) async fn send_group_text(
        &self,
        sender: i64,
        chat_id: i64,
        text: &str,
    ) -> WebhookOutcome {
        let message_id = self.update_id.fetch_add(1, Ordering::SeqCst);
        self.post_update(group_message(sender, chat_id, message_id, text))
            .await
    }

    /// A signed Telegram DM turn from `m` (private chat, chat id == sender).
    pub(crate) async fn send_dm(&self, m: &Member, text: &str) -> WebhookOutcome {
        let message_id = self.update_id.fetch_add(1, Ordering::SeqCst);
        let sender: i64 = m.channel_user_id.parse().unwrap();
        self.post_update(json!({
            "message_id": message_id,
            "from": { "id": sender, "first_name": "Member" },
            "chat": { "id": sender, "type": "private" },
            "text": text
        }))
        .await
    }

    /// [`Self::send_dm`] through a bot whose every send is refused, as the
    /// real host refused the fixture token: the turn runs, and its reply
    /// cannot be delivered.
    pub(crate) async fn send_dm_to_a_bot_that_cannot_send(
        &self,
        m: &Member,
        text: &str,
    ) -> WebhookOutcome {
        let message_id = self.update_id.fetch_add(1, Ordering::SeqCst);
        let sender: i64 = m.channel_user_id.parse().unwrap();
        self.post_update_on(
            Arc::new(OfflineSendAdapters::refusing_sends()),
            json!({
                "message_id": message_id,
                "from": { "id": sender, "first_name": "Member" },
                "chat": { "id": sender, "type": "private" },
                "text": text
            }),
        )
        .await
    }

    /// `(tenant id, channel message id)` of each outbound ledger row of
    /// `session_id`, oldest first.
    pub(crate) async fn outbound_ledger_keys_for_session(
        &self,
        session_id: &str,
    ) -> Vec<(String, String)> {
        const SQL: &str = "SELECT tenant_id, channel_message_id FROM messaging_messages \
             WHERE direction = 'outbound' AND session_id = $1 ORDER BY created_at ASC";
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_as(SQL)
                .bind(session_id)
                .fetch_all(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_as(SQL)
                .bind(session_id)
                .fetch_all(db.pool())
                .await
                .unwrap(),
        }
    }

    /// A signed Telegram DM from `m` sharing a map pin instead of text — the
    /// `location` object Telegram sends when the athlete taps "Location".
    pub(crate) async fn send_dm_location(
        &self,
        m: &Member,
        latitude: f64,
        longitude: f64,
    ) -> WebhookOutcome {
        self.send_dm_content(
            m,
            json!({ "location": { "latitude": latitude, "longitude": longitude } }),
        )
        .await
    }

    /// A signed Telegram DM from `m` whose message carries `content` — the
    /// non-text fields Telegram sends for a photo, a voice note or a sticker
    /// (`{"voice": {...}}`, `{"photo": [...], "caption": "..."}`) — in place
    /// of a `text`.
    pub(crate) async fn send_dm_content(&self, m: &Member, content: Value) -> WebhookOutcome {
        let message_id = self.update_id.fetch_add(1, Ordering::SeqCst);
        let sender: i64 = m.channel_user_id.parse().unwrap();
        let update = with_fields(
            json!({
                "message_id": message_id,
                "from": { "id": sender, "first_name": "Member" },
                "chat": { "id": sender, "type": "private" }
            }),
            &content,
        );
        self.post_update(update).await
    }

    /// The member's messaging session id under `tenant` for `chat_id`
    /// (DM: chat id == sender, tenant == their own).
    pub(crate) async fn session_id(
        &self,
        m: &Member,
        tenant: TenantId,
        chat_id: &str,
    ) -> Option<String> {
        self.resources
            .common
            .repos
            .messaging
            .get_session_by_channel_identity(tenant, "telegram", &m.channel_user_id, Some(chat_id))
            .await
            .ok()
            .flatten()
            .and_then(|s| s["id"].as_str().map(str::to_owned))
    }

    /// The conversation id the member's session under `tenant`/`chat_id`
    /// points at, when that session exists.
    pub(crate) async fn conversation_id(
        &self,
        m: &Member,
        tenant: TenantId,
        chat_id: &str,
    ) -> Option<String> {
        let session = self
            .resources
            .common
            .repos
            .messaging
            .get_session_by_channel_identity(tenant, "telegram", &m.channel_user_id, Some(chat_id))
            .await
            .ok()
            .flatten()?;
        session["pierre_conversation_id"]
            .as_str()
            .map(str::to_owned)
    }

    /// The guided-flow state on the conversation the member's session under
    /// `tenant`/`chat_id` points at. `None` when no session, no conversation,
    /// or no active walk.
    pub(crate) async fn onboarding_state(
        &self,
        m: &Member,
        tenant: TenantId,
        chat_id: &str,
    ) -> Option<OnboardingState> {
        let conversation_id = self.conversation_id(m, tenant, chat_id).await?;
        let conv = self
            .resources
            .common
            .repos
            .chat
            .get_conversation(&conversation_id, &m.user_id.to_string(), tenant)
            .await
            .ok()
            .flatten()?;
        OnboardingState::from_column(conv.onboarding_state.as_deref())
    }

    /// Facts for `m` by source under `tenant`, right now.
    pub(crate) async fn facts_now(
        &self,
        tenant: TenantId,
        m: &Member,
        source: FactSource,
    ) -> Vec<UserFact> {
        self.resources
            .common
            .repos
            .memory
            .list_user_facts_by_source(
                tenant,
                &m.user_id.to_string(),
                source,
                100,
                TransportPolicy::FirstPartyOnly,
            )
            .await
            .unwrap_or_default()
    }

    /// Poll (≤30s) until at least `at_least` facts of `source` exist for `m`
    /// under `tenant`; panics with the count on timeout.
    pub(crate) async fn wait_facts(
        &self,
        tenant: TenantId,
        m: &Member,
        source: FactSource,
        at_least: usize,
    ) -> Vec<UserFact> {
        for _ in 0..300 {
            let facts = self.facts_now(tenant, m, source).await;
            if facts.len() >= at_least {
                return facts;
            }
            sleep(Duration::from_millis(100)).await;
        }
        let facts = self.facts_now(tenant, m, source).await;
        panic!(
            "expected >= {at_least} {source:?} facts under {tenant}, found {}",
            facts.len()
        );
    }

    /// Poll (≤30s) until at least `want` non-empty outbound ledger rows exist
    /// for `session_id`; the delivery task persists them asynchronously after
    /// the context's offline adapter takes the channel send.
    pub(crate) async fn wait_outbound_for_session(&self, session_id: &str, want: i64) -> i64 {
        for _ in 0..1200 {
            let n = self.outbound_count_for_session(session_id).await;
            if n >= want {
                return n;
            }
            sleep(Duration::from_millis(25)).await;
        }
        let n = self.outbound_count_for_session(session_id).await;
        panic!("expected >= {want} outbound ledger rows for session {session_id}, found {n}");
    }

    /// Non-empty outbound ledger rows for `session_id`, right now.
    pub(crate) async fn outbound_count_for_session(&self, session_id: &str) -> i64 {
        const SQL: &str = "SELECT COUNT(*) FROM messaging_messages \
             WHERE direction = 'outbound' AND session_id = $1 \
               AND content_body IS NOT NULL AND content_body != ''";
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_scalar(SQL)
                .bind(session_id)
                .fetch_one(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(SQL)
                .bind(session_id)
                .fetch_one(db.pool())
                .await
                .unwrap(),
        }
    }

    /// Non-empty outbound ledger bodies for `session_id`, oldest first — the
    /// record of what the athlete was told, read back verbatim.
    pub(crate) async fn outbound_bodies_for_session(&self, session_id: &str) -> Vec<String> {
        const SQL: &str = "SELECT content_body FROM messaging_messages \
             WHERE direction = 'outbound' AND session_id = $1 \
               AND content_body IS NOT NULL AND content_body != '' \
             ORDER BY created_at ASC";
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_scalar(SQL)
                .bind(session_id)
                .fetch_all(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(SQL)
                .bind(session_id)
                .fetch_all(db.pool())
                .await
                .unwrap(),
        }
    }

    /// The content type of each non-empty outbound ledger row for
    /// `session_id`, oldest first, in step with
    /// [`Self::outbound_bodies_for_session`]: `card` for a message sent with
    /// buttons, `rich_text` or `text` otherwise.
    pub(crate) async fn outbound_types_for_session(&self, session_id: &str) -> Vec<String> {
        const SQL: &str = "SELECT content_type FROM messaging_messages \
             WHERE direction = 'outbound' AND session_id = $1 \
               AND content_body IS NOT NULL AND content_body != '' \
             ORDER BY created_at ASC";
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_scalar(SQL)
                .bind(session_id)
                .fetch_all(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(SQL)
                .bind(session_id)
                .fetch_all(db.pool())
                .await
                .unwrap(),
        }
    }

    /// The distinct `tenant_id`s the `direction` ledger rows of `session_id`
    /// were written under — the tenancy of a DM unit, read back from the
    /// rows themselves.
    pub(crate) async fn ledger_tenants_for_session(
        &self,
        session_id: &str,
        direction: &str,
    ) -> Vec<String> {
        const SQL: &str = "SELECT DISTINCT tenant_id FROM messaging_messages \
             WHERE session_id = $1 AND direction = $2";
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_scalar(SQL)
                .bind(session_id)
                .bind(direction)
                .fetch_all(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(SQL)
                .bind(session_id)
                .bind(direction)
                .fetch_all(db.pool())
                .await
                .unwrap(),
        }
    }

    /// Poll (≤30s) until `want` outbound ledger rows carry `needle`.
    pub(crate) async fn wait_outbound_containing(&self, needle: &str, want: i64) -> i64 {
        for _ in 0..1200 {
            let n = self.outbound_count_containing(needle).await;
            if n >= want {
                return n;
            }
            sleep(Duration::from_millis(25)).await;
        }
        let n = self.outbound_count_containing(needle).await;
        panic!("expected >= {want} outbound rows carrying {needle:?}, found {n}");
    }

    /// Outbound ledger rows carrying `needle`, right now.
    pub(crate) async fn outbound_count_containing(&self, needle: &str) -> i64 {
        const SQL: &str = "SELECT COUNT(*) FROM messaging_messages \
             WHERE direction = 'outbound' AND content_body LIKE '%' || $1 || '%'";
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_scalar(SQL)
                .bind(needle)
                .fetch_one(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(SQL)
                .bind(needle)
                .fetch_one(db.pool())
                .await
                .unwrap(),
        }
    }

    /// Inbound ledger rows whose body is exactly `body` (ambient capture).
    pub(crate) async fn count_inbound_with_body(&self, body: &str) -> i64 {
        const SQL: &str = "SELECT COUNT(*) FROM messaging_messages \
             WHERE direction = 'inbound' AND content_body = $1";
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_scalar(SQL)
                .bind(body)
                .fetch_one(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(SQL)
                .bind(body)
                .fetch_one(db.pool())
                .await
                .unwrap(),
        }
    }

    /// `(content_type, content_body)` of every inbound ledger row of
    /// `session_id` under `tenant`, oldest first — what the ingress recorded
    /// the athlete sending, read back through the repository that serves it.
    pub(crate) async fn inbound_rows_for_session(
        &self,
        tenant: TenantId,
        session_id: &str,
    ) -> Vec<(String, Option<String>)> {
        let db: &dyn MessagingRepository = &*self.resources.common.repos.messaging;
        db.get_session_messages(session_id, tenant, 100, 0)
            .await
            .unwrap()
            .into_iter()
            .filter(|row| row["direction"].as_str() == Some("inbound"))
            .map(|row| {
                (
                    row["content_type"].as_str().unwrap().to_owned(),
                    row["content_body"].as_str().map(ToOwned::to_owned),
                )
            })
            .collect()
    }

    /// Poll (≤10s) until the coaching-turn call count reaches `at_least`.
    /// Wait for a coaching turn whose request carries `needle` (the
    /// athlete's own words), among the turns recorded from index `from`. A
    /// count of turns cannot say which one ran: the agent proposal a new
    /// athlete is offered spends a model call of its own.
    pub(crate) async fn wait_turn_request_containing(
        &self,
        from: usize,
        needle: &str,
    ) -> Option<String> {
        for _ in 0..50 {
            let found = self.llm.seen_turn_requests.lock().unwrap()[from..]
                .iter()
                .find(|request| request.contains(needle))
                .cloned();
            if found.is_some() {
                return found;
            }
            sleep(Duration::from_millis(200)).await;
        }
        None
    }

    pub(crate) async fn wait_llm_turns(&self, at_least: usize) -> bool {
        for _ in 0..50 {
            if self.llm.turn_calls.load(Ordering::SeqCst) >= at_least {
                return true;
            }
            sleep(Duration::from_millis(200)).await;
        }
        false
    }
}

/// A plain Telegram supergroup text message: the update every room send
/// wraps in a signed webhook.
fn group_message(sender: i64, chat_id: i64, message_id: i64, text: &str) -> Value {
    json!({
        "message_id": message_id,
        "from": { "id": sender, "first_name": "Member" },
        "chat": {
            "id": chat_id,
            "type": "supergroup",
            "title": "Command E2e Group"
        },
        "text": text
    })
}

/// `message` with every field of `content` set on it: the non-text fields
/// Telegram sends for a photo, a voice note, a sticker or a location, laid onto
/// an update.
fn with_fields(mut message: Value, content: &Value) -> Value {
    let fields = content.as_object().expect("content is a JSON object");
    for (key, value) in fields {
        message[key] = value.clone();
    }
    message
}

impl RoomE2e {
    /// Bind a fresh supergroup: a system agent + a `CoachingGroup` pre-bound
    /// to `chat_id` under the bot tenant in `mode`, with `owner` enrolled.
    pub(crate) async fn bind_room(
        base: Arc<CommandE2e>,
        chat_id: i64,
        mode: GroupRespondMode,
        owner: &Member,
    ) -> Self {
        let agent = base
            .seed_coach_agent(owner.user_id, base.bot_tenant, "Command E2e Coach")
            .await;

        let group_id = Uuid::new_v4();
        let now = Timestamp::now();
        let group = CoachingGroup {
            id: group_id,
            tenant_id: base.bot_tenant.to_string(),
            name: format!("Command E2e Group {chat_id}"),
            description: None,
            agent_id: agent.id.to_string(),
            owner_id: owner.user_id,
            coach_user_id: None,
            peer_data_sharing: true,
            respond_mode: mode,
            digest_mode: GroupDigestMode::Off,
            max_members: 10,
            is_active: true,
            channel_type: Some("telegram".to_owned()),
            channel_chat_id: Some(chat_id.to_string()),
            chat_connection: None,
            created_at: now,
            updated_at: now,
        };
        base.resources
            .common
            .repos
            .groups
            .create_group(base.bot_tenant, &group)
            .await
            .unwrap();

        let room = Self {
            base,
            group_id,
            chat_id,
        };
        room.add_member(owner, GroupRole::Owner).await;
        room
    }

    pub(crate) async fn add_member(&self, m: &Member, role: GroupRole) {
        let now = Timestamp::now();
        self.base
            .resources
            .common
            .repos
            .groups
            .add_member(&GroupMember {
                id: Uuid::new_v4(),
                group_id: self.group_id,
                user_id: m.user_id,
                tenant_id: self.base.bot_tenant.to_string(),
                role,
                peer_sharing_consent: false,
                coach_sharing_consent: false,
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

    /// An UNADDRESSED room message — plain supergroup text, no mention.
    pub(crate) async fn send_room(&self, m: &Member, text: &str) -> WebhookOutcome {
        self.send_room_from(m.channel_user_id.parse().unwrap(), text)
            .await
    }

    /// An UNADDRESSED room message from a raw channel sender id — the way
    /// to speak as someone who holds no channel link.
    pub(crate) async fn send_room_from(&self, sender: i64, text: &str) -> WebhookOutcome {
        self.base.send_group_text(sender, self.chat_id, text).await
    }

    /// An ADDRESSED room message: `@bot_username text`.
    pub(crate) async fn send_room_addressed(&self, m: &Member, text: &str) -> WebhookOutcome {
        self.send_room(m, &format!("@{BOT_USERNAME} {text}")).await
    }

    /// An ADDRESSED room message of the other shape canot recognises: a
    /// reply to one of the bot's own messages, no mention in the text.
    pub(crate) async fn send_room_reply_to_bot(&self, m: &Member, text: &str) -> WebhookOutcome {
        let sender: i64 = m.channel_user_id.parse().unwrap();
        let message_id = self.base.update_id.fetch_add(1, Ordering::SeqCst);
        let mut message = group_message(sender, self.chat_id, message_id, text);
        message["reply_to_message"] = json!({
            "message_id": message_id - 1,
            "from": { "id": BOT_ID, "is_bot": true, "first_name": "Dravr" },
            "text": "Solid week so far."
        });
        self.base.post_update(message).await
    }

    /// A room message from `m` carrying `content` in place of a `text`, as
    /// [`CommandE2e::send_dm_content`] does for a DM. Unaddressed unless
    /// `content` addresses the bot itself, with a `reply_to_message` from it.
    pub(crate) async fn send_room_content(&self, m: &Member, content: Value) -> WebhookOutcome {
        let sender: i64 = m.channel_user_id.parse().unwrap();
        let message_id = self.base.update_id.fetch_add(1, Ordering::SeqCst);
        let mut message = group_message(sender, self.chat_id, message_id, "");
        message
            .as_object_mut()
            .expect("a group message is a JSON object")
            .remove("text");
        self.base.post_update(with_fields(message, &content)).await
    }

    /// A slash command in the room. Slash commands bypass the ambient gate by
    /// design, so no mention is needed.
    pub(crate) async fn send_room_slash(&self, m: &Member, command: &str) -> WebhookOutcome {
        self.send_room(m, command).await
    }

    /// The member's ROOM session id (bot tenant, this chat).
    pub(crate) async fn session_id(&self, m: &Member) -> Option<String> {
        self.base
            .session_id(m, self.base.bot_tenant, &self.chat_id.to_string())
            .await
    }

    /// The guided-flow state on the member's own room conversation.
    pub(crate) async fn onboarding_state(&self, m: &Member) -> Option<OnboardingState> {
        self.base
            .onboarding_state(m, self.base.bot_tenant, &self.chat_id.to_string())
            .await
    }

    /// The member's own room conversation id, when their session exists.
    pub(crate) async fn conversation_id(&self, m: &Member) -> Option<String> {
        self.base
            .conversation_id(m, self.base.bot_tenant, &self.chat_id.to_string())
            .await
    }

    /// `chat_messages` rows in `conversation_id` whose content carries
    /// `needle` — the room-transcript persistence contract.
    pub(crate) async fn chat_rows_carrying(&self, conversation_id: &str, needle: &str) -> i64 {
        const SQL: &str = "SELECT COUNT(*) FROM chat_messages \
             WHERE conversation_id = $1 AND content LIKE '%' || $2 || '%'";
        match self.base.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query_scalar(SQL)
                .bind(conversation_id)
                .bind(needle)
                .fetch_one(db.pool())
                .await
                .unwrap(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(SQL)
                .bind(conversation_id)
                .bind(needle)
                .fetch_one(db.pool())
                .await
                .unwrap(),
        }
    }
}
