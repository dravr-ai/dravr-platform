// ABOUTME: A read holding a relayed Garmin run back for its missing AI consent puts the switch under a web reply (carnet#1968)
// ABOUTME: The web turn carries and stores the ai_consent block; a messaging or phone turn keeps the settings link instead

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The AI consent switch in the thread, end to end minus the model.
//!
//! A Garmin watch's run that Strava relayed waits for the athlete's Garmin AI
//! consent (carnet#1953). On the web app the executor's withheld note tells
//! the model the switch is shown under its reply and lists it in
//! `consent_switch`, with no `settings_link` for it; the turn collects that
//! list and the reply carries an `ai_consent` block, stored with the row so
//! the history re-serves it. Everywhere else the note keeps the settings
//! link and no block is made.

use crate::common::{
    create_test_server_resources_with_llm_and_config, create_test_user, test_server_config,
};
use crate::helpers::axum_test::AxumTestRequest;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::StatusCode;
use dravr_tronc::dates::{Elapsed, Timestamp};
use futures_util::stream;
use pierre_chat_pipeline::{
    CommandPersistence, InputSource, PipelineHooks, ReplyBlock, ReplyBlockKind, ServedTurn,
    SurfaceId, SurfaceProfile, SurfaceRequest, TurnEnvelope, TurnOrigin, TurnRequest,
};
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, MessageRole, StreamChunk,
    TokenUsage,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    ActivityBuilder, AiConsentOffer, ConnectionType, ConversationTurnId, SportType, TenantId, User,
    AI_CONSENT_BLOCK_TYPE,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_mcp_server::services::messaging_ingress::surface::messaging_surface_request;
use pierre_tool_runtime::consent_offers::consent_offers_in_payload;
use pierre_tool_runtime::context::TURN_DIRECT_MESSAGE;
use pierre_tool_runtime::protocol::{UniversalRequest, UniversalToolExecutor};
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::{json, Value};
use uuid::Uuid;

/// The web app the deployment names, so a note that may link does.
const FRONTEND_URL: &str = "https://app.example.test";

/// The settings page a linked note hands the model.
const SETTINGS_LINK: &str = "https://app.example.test/#settings/privacy";

/// Heads the ordinary turn directive: how the coaching call is told apart
/// from the background passes a turn spawns.
const COACHING_CALL_MARKER: &str = "# This turn";

const GET_ACTIVITIES_CALL: &str = "<tool_call>\n{\"name\": \"get_activities\", \"arguments\": {\"limit\": 5, \"mode\": \"summary\"}}\n</tool_call>";

/// The athlete, with Strava holding a Garmin watch's run and a Wahoo ride,
/// and no Garmin AI consent given.
struct Athlete {
    user_id: Uuid,
    user: User,
    tenant: TenantId,
}

/// Served from the Strava cache with no network: a Garmin connection with no
/// session is elected primary (the fixture `turn_locale_activity_list_test`
/// uses).
async fn athlete_with_a_relayed_garmin_run(resources: &Arc<ServerContext>) -> Athlete {
    let (user_id, user) = create_test_user(&resources.agent.database)
        .await
        .expect("test user");
    let repos = &resources.common.repos;
    let tenant = repos
        .tenants
        .list_for_user(user.id)
        .await
        .expect("list tenants")
        .first()
        .expect("user has a tenant")
        .id;
    repos
        .provider_connections
        .register_connection(user_id, tenant, "strava", &ConnectionType::OAuth, None)
        .await
        .unwrap();
    let watch_run = ActivityBuilder::new(
        "strava-run-garmin-watch".to_owned(),
        "Tempo".to_owned(),
        SportType::Run,
        Timestamp::now() - Elapsed::days(1),
        3_000,
        "strava".to_owned(),
    )
    .device_name("Garmin Forerunner 965")
    .build();
    let wahoo_ride = ActivityBuilder::new(
        "strava-ride-wahoo".to_owned(),
        "Endurance".to_owned(),
        SportType::Ride,
        Timestamp::now() - Elapsed::days(2),
        5_400,
        "strava".to_owned(),
    )
    .device_name("Wahoo ELEMNT BOLT")
    .build();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant, "strava", &[watch_run, wahoo_ride])
        .await
        .unwrap();
    repos
        .provider_connections
        .register_connection(user_id, tenant, "garmin", &ConnectionType::OAuth, None)
        .await
        .unwrap();
    Athlete {
        user_id,
        user,
        tenant,
    }
}

/// A server naming its web app, its model the `provider` given.
async fn server(provider: Arc<dyn LlmProvider>) -> Arc<ServerContext> {
    let mut config = test_server_config();
    config.frontend_url = Some(FRONTEND_URL.to_owned());
    create_test_server_resources_with_llm_and_config(provider, config)
        .await
        .expect("resources")
}

/// The withheld note a model's `get_activities` reads over `transport`.
async fn withheld_note(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    transport: Transport,
) -> Value {
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(resources);
    let response = UniversalToolExecutor::new(runtime)
        .with_scopes(OAuthScope::self_grant())
        .with_transport(transport)
        .execute_tool(UniversalRequest {
            tool_name: "get_activities".to_owned(),
            parameters: json!({ "limit": 5, "mode": "summary" }),
            user_id: athlete.user_id.to_string(),
            protocol: "mcp".to_owned(),
            tenant_id: Some(athlete.tenant.to_string()),
        })
        .await
        .expect("get_activities dispatches");
    assert!(response.success, "get_activities ran: {:?}", response.error);
    response.result.expect("a payload")
}

/// Asks for `get_activities` on the coaching call, then answers in prose.
struct ListingProvider {
    tool_call: Mutex<Option<&'static str>>,
    /// Every message of the coaching calls, as the model read them.
    read: Arc<Mutex<Vec<String>>>,
}

impl ListingProvider {
    fn listing() -> Arc<dyn LlmProvider> {
        Arc::new(Self {
            tool_call: Mutex::new(Some(GET_ACTIVITIES_CALL)),
            read: Arc::default(),
        })
    }

    /// One that answers from what the platform pre-loaded and calls nothing,
    /// with what its coaching calls read.
    fn answering() -> (Arc<dyn LlmProvider>, Arc<Mutex<Vec<String>>>) {
        let read = Arc::default();
        let provider = Arc::new(Self {
            tool_call: Mutex::new(None),
            read: Arc::clone(&read),
        });
        (provider, read)
    }
}

#[async_trait]
impl LlmProvider for ListingProvider {
    fn name(&self) -> &'static str {
        "listing_mock"
    }
    fn display_name(&self) -> &'static str {
        "Listing Mock LLM (AI consent switch)"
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
        let coaching = request
            .messages
            .iter()
            .any(|m| m.role == MessageRole::System && m.content.contains(COACHING_CALL_MARKER));
        let tool_call = if coaching {
            self.read
                .lock()
                .unwrap()
                .extend(request.messages.iter().map(|m| m.content.clone()));
            self.tool_call.lock().unwrap().take()
        } else {
            None
        };
        Ok(ChatResponse {
            replay_blocks: None,
            content: tool_call.map_or_else(
                || "Your endurance ride two days ago was steady.".to_owned(),
                ToOwned::to_owned,
            ),
            model: "mock-model".to_owned(),
            usage: Some(TokenUsage::new(25, 15, 40)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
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

/// One coaching turn asking for the athlete's activities, over `transport`
/// on `profile`; returns the envelope and the conversation it ran in.
async fn turn(
    resources: &Arc<ServerContext>,
    athlete: &Athlete,
    profile: &SurfaceProfile,
    transport: Transport,
    channel_type: &'static str,
) -> (TurnEnvelope, String) {
    let conversation = resources
        .common
        .repos
        .chat
        .create_conversation(
            &athlete.user_id.to_string(),
            athlete.tenant,
            "Runs",
            "mock-model",
            None,
            None,
        )
        .await
        .expect("conversation")
        .id;
    let served = pierre_chat_pipeline::execute(
        &resources.chat_pipeline_context(),
        TurnRequest {
            origin: TurnOrigin::Athlete,
            input_source: InputSource::Typed,
            conversation_id: conversation.clone(),
            user_id: athlete.user_id,
            conversation_tenant_id: athlete.tenant,
            tool_tenant_id: athlete.tenant,
            content: "How did my last sessions go?".to_owned(),
            turn_id: ConversationTurnId::new(),
            ambient_context: None,
            quote: None,
            channel_type,
            transport,
            is_direct_message: true,
            ambient_group_fallback: false,
            command_persistence: CommandPersistence::Always,
            sender_id: None,
            caller: None,
            hooks: PipelineHooks::none(),
            grant: OAuthScope::self_grant(),
        },
        profile,
    )
    .await
    .expect("the turn is served");
    let ServedTurn::Pipeline(envelope) = served else {
        panic!("a coaching question is answered by the pipeline, not a command");
    };
    (*envelope, conversation)
}

/// Premise: the turn's own `get_activities` round produced a list.
fn assert_tool_round(envelope: &TurnEnvelope) {
    assert!(
        envelope.telemetry.activity_list_captured,
        "premise: the turn's get_activities round produced a list — tools called: {:?}",
        envelope.telemetry.tools_called
    );
}

fn in_app(surface: SurfaceId) -> SurfaceProfile {
    SurfaceProfile::resolve(&SurfaceRequest {
        surface,
        locale: "en".to_owned(),
        transport: None,
        prose_contract: None,
    })
}

/// The switches a reply's blocks carry.
fn switches(envelope: &TurnEnvelope) -> Vec<&[AiConsentOffer]> {
    envelope
        .assistant
        .blocks
        .iter()
        .filter_map(|block| match block {
            ReplyBlock::AiConsent { consents } => Some(consents.as_slice()),
            _ => None,
        })
        .collect()
}

/// The `ai_consent` entries a reply's stored row carries.
fn stored_switches(envelope: &TurnEnvelope) -> Vec<Value> {
    envelope
        .assistant
        .message
        .content_blocks
        .as_deref()
        .and_then(|blocks| serde_json::from_str::<Vec<Value>>(blocks).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| entry["type"] == AI_CONSENT_BLOCK_TYPE)
        .collect()
}

fn garmin_via_strava() -> AiConsentOffer {
    AiConsentOffer {
        provider: "garmin".to_owned(),
        relayed_through: vec!["strava".to_owned()],
    }
}

/// The note sends the athlete to the switch on the web app, and to the
/// settings link on the phone app, in a messaging chat and in a web group
/// thread.
#[tokio::test]
async fn the_note_points_to_the_switch_on_the_web_app_and_the_link_elsewhere() {
    let resources = server(ListingProvider::listing()).await;
    let athlete = athlete_with_a_relayed_garmin_run(&resources).await;

    let web = withheld_note(&resources, &athlete, Transport::WebApp).await;
    let note = &web["_withheld"];
    assert_eq!(
        note["consent_missing"],
        json!(["garmin"]),
        "premise: the Garmin watch's run waits for the Garmin consent: {web}"
    );
    assert_eq!(
        note["consent_switch"],
        json!(["garmin"]),
        "bug: the web note must list the consent whose switch the reply carries: {note}"
    );
    assert!(
        note.get("settings_link").is_none(),
        "bug: the web note still hands the model a link for a consent with a switch: {note}"
    );
    assert_eq!(
        consent_offers_in_payload(&web).into_offers(),
        [garmin_via_strava()],
        "bug: the reader every tool loop shares must raise the switch, with the relay the run came through"
    );

    for transport in [Transport::Messaging, Transport::MobileApp] {
        let elsewhere = withheld_note(&resources, &athlete, transport).await;
        let note = &elsewhere["_withheld"];
        assert_eq!(
            note["settings_link"], SETTINGS_LINK,
            "bug: {transport:?} draws no switch, so its note must keep the settings link: {note}"
        );
        assert!(
            note.get("consent_switch").is_none(),
            "bug: {transport:?} lists a switch no surface there draws: {note}"
        );
    }

    // A web group thread: each member would see a switch for their own
    // consent, so the note keeps the link.
    let group = TURN_DIRECT_MESSAGE
        .scope(
            Some(false),
            withheld_note(&resources, &athlete, Transport::WebApp),
        )
        .await;
    let note = &group["_withheld"];
    assert_eq!(
        note["settings_link"], SETTINGS_LINK,
        "bug: a web group thread draws no switch for the athlete, so its note must keep the link: {note}"
    );
    assert!(
        note.get("consent_switch").is_none(),
        "bug: a web group thread lists a switch its members would each read as their own: {note}"
    );
}

/// The web turn carries the switch under its reply, stores it with the row,
/// and the history re-serves it.
#[tokio::test]
async fn a_web_turn_carries_the_switch_and_the_history_serves_it_again() {
    let resources = server(ListingProvider::listing()).await;
    let athlete = athlete_with_a_relayed_garmin_run(&resources).await;

    let (envelope, conversation) = turn(
        &resources,
        &athlete,
        &in_app(SurfaceId::Web),
        Transport::WebApp,
        "web",
    )
    .await;
    assert_tool_round(&envelope);
    assert_eq!(
        switches(&envelope),
        [[garmin_via_strava()].as_slice()],
        "bug: the web reply must carry one switch block for the consent its read held back"
    );
    let kinds: Vec<ReplyBlockKind> = envelope
        .assistant
        .blocks
        .iter()
        .map(ReplyBlock::kind)
        .collect();
    let at = kinds
        .iter()
        .position(|kind| *kind == ReplyBlockKind::AiConsent)
        .expect("the switch block");
    assert!(
        kinds[..at]
            .iter()
            .all(|kind| matches!(kind, ReplyBlockKind::Prose | ReplyBlockKind::ActivityList)),
        "bug: the switch follows the prose and the activity list: {kinds:?}"
    );
    assert_eq!(
        stored_switches(&envelope),
        [json!({
            "type": AI_CONSENT_BLOCK_TYPE,
            "consents": [{ "provider": "garmin", "relayed_through": ["strava"] }],
        })],
        "bug: the switch must be stored with the reply so a reload draws it"
    );

    let token = resources
        .auth
        .auth_manager
        .generate_token_with_tenant(
            &athlete.user,
            &resources.auth.jwks_manager,
            Some(athlete.tenant.to_string()),
        )
        .unwrap();
    let body: Value =
        AxumTestRequest::get(&format!("/api/chat/conversations/{conversation}/messages"))
            .header("Authorization", &format!("Bearer {token}"))
            .send(ChatRoutes::routes(Arc::clone(&resources)))
            .await
            .assert_status(StatusCode::OK)
            .json();
    let reply = body["messages"]
        .as_array()
        .expect("the thread's rows")
        .iter()
        .find(|row| row["role"] == "assistant")
        .unwrap_or_else(|| panic!("no assistant row: {body}"));
    assert_eq!(
        reply["ai_consent"],
        json!({ "consents": [{ "provider": "garmin", "relayed_through": ["strava"] }] }),
        "bug: the history must serve the switch the live reply carried: {reply}"
    );
}

/// A messaging turn reading the same run makes no block and stores none: its
/// note linked the settings.
#[tokio::test]
async fn a_messaging_turn_makes_no_switch() {
    let resources = server(ListingProvider::listing()).await;
    let athlete = athlete_with_a_relayed_garmin_run(&resources).await;
    let telegram = SurfaceProfile::resolve(&messaging_surface_request(
        ChannelType::Telegram,
        "en".to_owned(),
        None,
    ));

    let (envelope, _) = turn(
        &resources,
        &athlete,
        &telegram,
        Transport::Messaging,
        "telegram",
    )
    .await;
    assert_tool_round(&envelope);
    assert!(
        switches(&envelope).is_empty(),
        "bug: a messaging reply carries a switch block it cannot draw"
    );
    assert!(
        stored_switches(&envelope).is_empty(),
        "bug: a messaging reply stores a switch its note never offered"
    );
}

/// The window the platform pre-loads before the model speaks tells the model
/// what it held back, and the reply carries that switch even when the model
/// reads nothing more itself.
#[tokio::test]
async fn a_pre_loaded_window_offers_the_switch_it_told_the_model_of() {
    let (provider, read) = ListingProvider::answering();
    let resources = server(provider).await;
    let athlete = athlete_with_a_relayed_garmin_run(&resources).await;

    let (envelope, _) = turn(
        &resources,
        &athlete,
        &in_app(SurfaceId::Web),
        Transport::WebApp,
        "web",
    )
    .await;
    assert!(
        envelope
            .telemetry
            .tools_called
            .iter()
            .any(|t| t == "get_activities")
            && !envelope.telemetry.activity_list_captured,
        "premise: the platform pre-loaded the window and the model called nothing: {:?}",
        envelope.telemetry.tools_called
    );
    let read = read.lock().unwrap().join("\n");
    assert!(
        read.contains("Endurance") && read.contains("switch for that consent under your reply"),
        "bug: the pre-loaded window reached the model as if nothing were held back"
    );
    assert_eq!(
        switches(&envelope),
        [[garmin_via_strava()].as_slice()],
        "bug: the reply must carry the switch the pre-loaded window's note told the model of"
    );
    assert_eq!(
        stored_switches(&envelope).len(),
        1,
        "bug: the pre-loaded window's switch must be stored so a reload draws it"
    );
}
