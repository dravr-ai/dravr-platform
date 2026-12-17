// ABOUTME: A dead provider connection puts the reconnect offer on a turn whatever the model did with it
// ABOUTME: Pins what counts as dead, who is offered the reconnect, where its sentence goes and what the model is told

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The chat prompted for a reconnect only when a tool failed on the dead
//! connection, so a turn that called no tool answered around it (carnet#1934).
//!
//! The turns here run through `pierre_chat_pipeline::run` with a model that
//! calls no tool at all.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use futures_util::stream;
use pierre_auth::auth::IMPERSONATION_REFUSED_ACTION;
use pierre_chat_pipeline::stages::deterministic_reply::DETERMINISTIC_FINISH_REASON;
use pierre_chat_pipeline::{
    InputSource, MessagingTransportCaps, PipelineHooks, QuotaState, ReplyBlock, SurfaceId,
    SurfaceProfile, SurfaceRequest, TurnEnvelope, TurnInput, TurnOrigin,
};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_PROVIDER_REAUTH_REQUIRED_NO_LINK,
};
use pierre_contremaitre::messaging_strings::{
    KEY_PROVIDER_REAUTH_SERVED, KEY_PROVIDER_REAUTH_SERVED_NO_LINK,
};
use pierre_core::errors::AppError;
use pierre_core::models::PostPurpose;
use pierre_core::models::UsageAttribution;
use pierre_core::models::{
    ConnectionType, ConversationTurnId, CoverageTarget, GuidedFlow, OnboardingState, Pillar,
    TenantId, UserOAuthToken, MAX_PROBE_ATTEMPTS,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::repositories::admin_audit::AuditEventFilter;
use pierre_llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk,
};
use pierre_mcp_server::context::ServerContext;
use pierre_middleware::provider_link_token::HOSTED_SIGNIN_PATH;
use pierre_providers::ai_scope::{self, Provenance};
use pierre_services::provider_refresh::{dead_connections, UNREAD_PROVIDER_DIRECTIVE};
use pierre_tool_runtime::context::SUPPORT_SESSION;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::tool_access::CallerRole;
use uuid::Uuid;

use crate::common::{
    create_test_server_resources_with_chat_provider_and_config, create_test_user,
    test_server_config_usr_pwd_garmin,
};
use crate::helpers::impersonation::support_grant;

/// What the model answers, whatever it is asked, with no tool call.
const ANSWER: &str = "Salut ! Content de te lire ce matin.";

/// A model that answers [`ANSWER`] and keeps every prompt it was sent.
#[derive(Default)]
struct PlainAnswer {
    prompts: Mutex<Vec<String>>,
    models: Vec<String>,
}

#[async_trait]
impl LlmProvider for PlainAnswer {
    fn name(&self) -> &'static str {
        "plain_answer"
    }
    fn display_name(&self) -> &'static str {
        "Plain-answer mock"
    }
    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
    }
    fn default_model(&self) -> &'static str {
        "plain-answer-model"
    }
    fn available_models(&self) -> &[String] {
        &self.models
    }
    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
        self.prompts.lock().unwrap().push(
            request
                .messages
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        Ok(ChatResponse {
            replay_blocks: None,
            content: ANSWER.to_owned(),
            model: "plain-answer-model".to_owned(),
            usage: None,
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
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

/// An athlete with one thread, on a server whose model calls no tool.
struct Athlete {
    resources: Arc<ServerContext>,
    model: Arc<PlainAnswer>,
    user_id: Uuid,
    tenant: TenantId,
    conversation_id: String,
}

async fn athlete() -> Athlete {
    let model = Arc::new(PlainAnswer::default());
    let provider: Arc<dyn LlmProvider> = model.clone();
    let resources = create_test_server_resources_with_chat_provider_and_config(
        provider,
        test_server_config_usr_pwd_garmin(),
    )
    .await
    .unwrap();
    let (user_id, _) = create_test_user(&resources.agent.database).await.unwrap();
    let tenant = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()
        .first()
        .expect("user has a tenant")
        .id;
    let conversation_id = resources
        .common
        .repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant,
            "reconnect offer",
            "plain-answer-model",
            None,
            None,
        )
        .await
        .unwrap()
        .id;
    Athlete {
        resources,
        model,
        user_id,
        tenant,
        conversation_id,
    }
}

impl Athlete {
    /// Connect `backend`: its connection row and its token row.
    async fn connect(&self, backend: &str) {
        let repos = &self.resources.common.repos;
        repos
            .provider_connections
            .register_connection(
                self.user_id,
                self.tenant,
                backend,
                &ConnectionType::OAuth,
                None,
            )
            .await
            .unwrap();
        repos
            .oauth_tokens
            .upsert_token(&UserOAuthToken::new(
                self.user_id,
                self.tenant.to_string(),
                backend.to_owned(),
                "access".to_owned(),
                Some("refresh".to_owned()),
                Some(Timestamp::now() + Elapsed::hours(6)),
                None,
            ))
            .await
            .unwrap();
    }

    /// Flag `backend`'s connection `needs_reauth`.
    async fn flag(&self, backend: &str) {
        self.resources
            .common
            .repos
            .provider_connections
            .mark_needs_reauth(
                self.user_id,
                self.tenant,
                backend,
                Some("test"),
                Timestamp::now(),
            )
            .await
            .unwrap();
    }

    /// The backends of the athlete's dead connections.
    async fn dead(&self) -> Vec<String> {
        dead_connections(
            &self.resources.common.repos,
            self.resources.provider_registry(),
            self.user_id,
            self.tenant,
        )
        .await
        .into_iter()
        .map(|connection| connection.backend)
        .collect()
    }

    fn input(&self) -> TurnInput {
        TurnInput {
            origin: TurnOrigin::Athlete,
            input_source: InputSource::Typed,
            conversation_id: self.conversation_id.clone(),
            user_id: self.user_id.to_string(),
            conversation_tenant_id: self.tenant,
            tool_tenant_id: self.tenant,
            is_direct_message: true,
            content: "Bonjour !".to_owned(),
            turn_id: ConversationTurnId::new(),
            ambient_context: None,
            quote: None,
            quota: QuotaState::Ok,
            mentioned_agent: None,
            steps_after: None,
            grant: OAuthScope::self_grant(),
            role: CallerRole::default(),
            served_outside: false,
            usage: UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
            replies: None,
        }
    }

    async fn run(&self, input: TurnInput, profile: &SurfaceProfile) -> TurnEnvelope {
        self.run_over(Transport::WebApp, input, profile, &PipelineHooks::none())
            .await
    }

    async fn run_over(
        &self,
        transport: Transport,
        mut input: TurnInput,
        profile: &SurfaceProfile,
        hooks: &PipelineHooks<'_>,
    ) -> TurnEnvelope {
        // As `turn_service` marks a turn its transport serves outside Dravr's
        // own surfaces (carnet#1966).
        input.served_outside = !transport.is_first_party();
        let ctx = self.resources.chat_pipeline_context();
        ai_scope::serve_over(
            transport,
            pierre_chat_pipeline::run(&ctx, input, profile, hooks),
        )
        .await
        .expect("the turn is served")
    }
}

fn web() -> SurfaceProfile {
    SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::Web,
        locale: "fr".to_owned(),
        transport: None,
        prose_contract: None,
    })
}

/// A chat channel, with buttons or without.
fn channel(buttons: bool) -> SurfaceProfile {
    SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::Telegram,
        locale: "fr".to_owned(),
        transport: Some(MessagingTransportCaps {
            max_message_length: 4096,
            renders_media_natively: true,
            renders_cards_natively: buttons,
        }),
        prose_contract: None,
    })
}

/// The offer's sentence, as the catalogue words it.
fn sentence() -> String {
    MessagingStringsRegistry::new().render(KEY_PROVIDER_REAUTH_SERVED_NO_LINK, "fr", &["Garmin"])
}

/// The offer's sentence where no control carries its link.
fn linked_sentence(url: &str) -> String {
    MessagingStringsRegistry::new().render(KEY_PROVIDER_REAUTH_SERVED, "fr", &["Garmin", url])
}

/// Every reconnect control of the reply, as `(provider, url, text)`.
fn offers(envelope: &TurnEnvelope) -> Vec<(String, String, String)> {
    envelope
        .assistant
        .blocks
        .iter()
        .filter_map(|block| match block {
            ReplyBlock::Reconnect {
                provider,
                url,
                text,
                ..
            } => Some((provider.clone(), url.clone(), text.clone())),
            _ => None,
        })
        .collect()
}

// ============================================================================
// What is dead
// ============================================================================

#[tokio::test]
async fn a_flagged_session_with_nothing_beside_it_is_dead() {
    let athlete = athlete().await;
    athlete.connect("sciotte_garmin").await;
    assert!(
        athlete.dead().await.is_empty(),
        "a live session is not dead"
    );
    athlete.flag("sciotte_garmin").await;
    assert_eq!(athlete.dead().await, ["sciotte_garmin"]);
}

#[tokio::test]
async fn one_live_half_of_a_pair_keeps_its_provider_alive() {
    for (flagged, live) in [("sciotte_garmin", "garmin"), ("garmin", "sciotte_garmin")] {
        let athlete = athlete().await;
        athlete.connect(flagged).await;
        athlete.connect(live).await;
        athlete.flag(flagged).await;
        assert!(
            athlete.dead().await.is_empty(),
            "{live} serves in the place of a dead {flagged}"
        );
    }
}

/// Both halves dead is one dead provider, reconnected through its session; a
/// second provider flagged later comes first.
#[tokio::test]
async fn a_dead_pair_is_one_provider_and_the_last_flagged_comes_first() {
    let athlete = athlete().await;
    for backend in ["garmin", "sciotte_garmin", "whoop"] {
        athlete.connect(backend).await;
    }
    athlete.flag("garmin").await;
    athlete.flag("sciotte_garmin").await;
    assert_eq!(athlete.dead().await, ["sciotte_garmin"]);
    athlete.flag("whoop").await;
    assert_eq!(athlete.dead().await, ["whoop", "sciotte_garmin"]);
}

// ============================================================================
// The offer rides the turn
// ============================================================================

/// The turn the athletes got: no tool call, and not a word of the reconnect.
/// It now carries the one control, with the sentence beside it, and the
/// agent's answer is stored as the agent wrote it.
#[tokio::test]
async fn a_turn_with_no_tool_call_carries_the_offer_of_a_dead_connection() {
    let athlete = athlete().await;
    athlete.connect("sciotte_garmin").await;
    athlete.flag("sciotte_garmin").await;

    let envelope = athlete.run(athlete.input(), &web()).await;

    assert!(envelope.telemetry.tools_called.is_empty(), "no tool ran");
    let offered = offers(&envelope);
    let [(provider, url, text)] = offered.as_slice() else {
        panic!("exactly one offer rides the reply: {offered:?}");
    };
    assert_eq!(provider, "sciotte_garmin");
    assert_eq!(*text, sentence());
    assert!(
        !text.contains(url.as_str()),
        "the control carries the link: {text}"
    );
    assert_eq!(envelope.assistant.prose(), ANSWER);
    assert_eq!(
        envelope.assistant.message.content, ANSWER,
        "the stored turn is the agent's: the sentence is never replayed to it"
    );

    let code = url.rsplit("/r/").next().expect("a short link");
    let target = athlete
        .resources
        .common
        .repos
        .short_links
        .resolve_short_link(code)
        .await
        .unwrap()
        .expect("the link resolves");
    assert!(
        target.contains(HOSTED_SIGNIN_PATH),
        "the session sign-in comes first, never OAuth: {target}"
    );
}

/// What the model is told: disconnected and since when, not to read it again,
/// and not the late-sync directive that has it keep quiet.
#[tokio::test]
async fn the_model_is_told_the_provider_is_disconnected_not_late() {
    let athlete = athlete().await;
    athlete.connect("sciotte_garmin").await;
    athlete.flag("sciotte_garmin").await;

    athlete.run(athlete.input(), &web()).await;

    let prompts = athlete.model.prompts.lock().unwrap().join("\n");
    assert!(
        prompts.contains("- garmin: its data stopped on "),
        "the model learns the provider is disconnected and since when"
    );
    assert!(
        prompts.contains("- ✗ garmin: disconnected"),
        "the connected list does not name it as one to fetch from"
    );
    assert!(
        !prompts.contains(UNREAD_PROVIDER_DIRECTIVE),
        "a dead connection is not a late sync to keep quiet about"
    );
}

#[tokio::test]
async fn a_live_connection_carries_no_offer() {
    let athlete = athlete().await;
    athlete.connect("sciotte_garmin").await;

    let envelope = athlete.run(athlete.input(), &web()).await;

    assert_eq!(offers(&envelope), []);
    assert_eq!(envelope.assistant.prose(), ANSWER);
}

/// A guided walk asks its next question over a dead connection too.
#[tokio::test]
async fn a_guided_walks_turn_carries_the_offer() {
    let athlete = athlete().await;
    athlete.connect("sciotte_garmin").await;
    athlete.flag("sciotte_garmin").await;
    assert!(athlete
        .resources
        .common
        .repos
        .chat
        .set_conversation_onboarding_state(
            &athlete.conversation_id,
            Some(&OnboardingState::start_now_column(GuidedFlow::Pillars)),
            athlete.tenant,
        )
        .await
        .unwrap());

    let envelope = athlete.run(athlete.input(), &web()).await;

    assert_eq!(offers(&envelope).len(), 1);
}

/// The wrap-up of a walk that just finished is the platform's own reply, with
/// no model behind it: it carries the offer as the walk's other turns do.
#[tokio::test]
async fn a_walks_wrap_up_carries_the_offer() {
    let athlete = athlete().await;
    athlete.connect("sciotte_garmin").await;
    athlete.flag("sciotte_garmin").await;
    let mut state = OnboardingState::start(
        (Timestamp::now() - Elapsed::minutes(10)).to_rfc3339(),
        GuidedFlow::Pillars,
    )
    .with_subject(athlete.user_id.to_string());
    for _ in 0..MAX_PROBE_ATTEMPTS {
        for pillar in Pillar::ALL {
            state = state.with_delivered_probe(CoverageTarget::Pillar(pillar).slug());
        }
        state = state.with_delivered_probe(CoverageTarget::NorthStar.slug());
    }
    assert!(athlete
        .resources
        .common
        .repos
        .chat
        .set_conversation_onboarding_state(
            &athlete.conversation_id,
            Some(&state.to_column().unwrap()),
            athlete.tenant,
        )
        .await
        .unwrap());

    let envelope = athlete.run(athlete.input(), &web()).await;

    assert_eq!(
        envelope.assistant.finish_reason.as_deref(),
        Some(DETERMINISTIC_FINISH_REASON),
        "the platform answered the turn itself"
    );
    assert_eq!(offers(&envelope).len(), 1);
}

/// A chat channel reads the sentence in the reply: the link rides its button,
/// or the sentence where it has none.
#[tokio::test]
async fn a_channel_reads_the_sentence_in_the_reply_with_one_link() {
    for buttons in [true, false] {
        let athlete = athlete().await;
        athlete.connect("sciotte_garmin").await;
        athlete.flag("sciotte_garmin").await;

        let envelope = athlete
            .run_over(
                Transport::Messaging,
                athlete.input(),
                &channel(buttons),
                &PipelineHooks::none(),
            )
            .await;

        let prose = envelope.assistant.prose();
        assert!(prose.starts_with(ANSWER), "{prose}");
        let offered = offers(&envelope);
        let [(_, url, text)] = offered.as_slice() else {
            panic!("the channel is handed the control: {offered:?}");
        };
        assert!(text.is_empty(), "the prose says the sentence: {text}");
        let said = if buttons {
            sentence()
        } else {
            linked_sentence(url)
        };
        assert_eq!(prose.matches(&said).count(), 1, "{prose}");
        assert_eq!(
            prose.contains(url.as_str()),
            !buttons,
            "the link is in the text exactly where no button carries it: {prose}"
        );
    }
}

/// The athlete opens a platform post from its stored row, which carries no
/// block, so the row holds the sentence.
#[tokio::test]
async fn a_platform_post_stores_the_sentence() {
    let athlete = athlete().await;
    athlete.connect("sciotte_garmin").await;
    athlete.flag("sciotte_garmin").await;
    let mut input = athlete.input();
    input.origin = TurnOrigin::Platform(PostPurpose::CheckIn);
    let hooks = PipelineHooks {
        supplied_findings: Some(Provenance::new()),
        ..PipelineHooks::none()
    };

    let envelope = athlete
        .run_over(Transport::WebApp, input, &web(), &hooks)
        .await;

    assert!(envelope.posted, "the post is admitted");
    assert_eq!(
        envelope.assistant.message.content,
        format!("{ANSWER}\n\n{}", sentence())
    );
    let offered = offers(&envelope);
    assert_eq!(offered.len(), 1);
    assert!(offered[0].2.is_empty(), "said once, in the post");
}

// ============================================================================
// Who is offered nothing
// ============================================================================

/// A room reads the reply, and an external caller is not the athlete: neither
/// is shown the offer, nor a sentence about a connection that is not theirs.
#[tokio::test]
async fn a_room_and_an_external_caller_are_offered_nothing() {
    let athlete = athlete().await;
    athlete.connect("sciotte_garmin").await;
    athlete.flag("sciotte_garmin").await;

    let mut in_room = athlete.input();
    in_room.is_direct_message = false;
    let room = athlete.run(in_room, &web()).await;
    let external = athlete
        .run_over(
            Transport::A2a,
            athlete.input(),
            &channel(false),
            &PipelineHooks::none(),
        )
        .await;

    for envelope in [room, external] {
        assert_eq!(offers(&envelope), []);
        assert_eq!(envelope.assistant.prose(), ANSWER);
    }
}

/// An admin acting as the athlete is not the athlete: no control, and nothing
/// to refuse or audit, since nobody asked for the provider.
#[tokio::test]
async fn a_support_sessions_turn_is_offered_nothing() {
    let athlete = athlete().await;
    athlete.connect("sciotte_garmin").await;
    athlete.flag("sciotte_garmin").await;
    let support = support_grant(&athlete.resources, athlete.user_id).await;

    let envelope = SUPPORT_SESSION
        .scope(Some(support), athlete.run(athlete.input(), &web()))
        .await;

    assert_eq!(offers(&envelope), []);
    assert_eq!(envelope.assistant.prose(), ANSWER);
    let refusals = athlete
        .resources
        .common
        .repos
        .admin_audit
        .list(
            &AuditEventFilter {
                action_prefix: Some(IMPERSONATION_REFUSED_ACTION.to_owned()),
                ..AuditEventFilter::default()
            },
            200,
        )
        .await
        .unwrap();
    assert!(refusals.is_empty(), "nothing was asked for: {refusals:?}");
}

// ============================================================================
// One offer a turn
// ============================================================================

/// A read that failed on the dead connection blanks the turn: its own offer
/// is the only one, whatever else is dead, and it says its sentence once.
#[tokio::test]
async fn a_turn_a_read_blanked_carries_its_own_offer_alone() {
    let athlete = athlete().await;
    athlete.connect("whoop").await;
    athlete.flag("whoop").await;
    athlete
        .resources
        .common
        .repos
        .provider_connections
        .register_connection(
            athlete.user_id,
            athlete.tenant,
            "sciotte",
            &ConnectionType::Manual,
            None,
        )
        .await
        .unwrap();
    let mut input = athlete.input();
    input.content = "Propose-moi une sortie basée sur mon activité d'hier".to_owned();

    let envelope = athlete.run(input, &web()).await;

    let offered = offers(&envelope);
    let [(provider, url, text)] = offered.as_slice() else {
        panic!("exactly one offer rides the reply: {offered:?}");
    };
    assert_eq!(provider, "sciotte", "the one the read failed on");
    let blanked = MessagingStringsRegistry::new().render(
        KEY_PROVIDER_REAUTH_REQUIRED_NO_LINK,
        "fr",
        &["Strava"],
    );
    assert_eq!(envelope.assistant.prose(), blanked);
    assert_eq!(
        envelope.assistant.message.content, blanked,
        "the stored row is never a control and no words"
    );
    assert!(text.is_empty(), "the prose says it: {text}");
    assert!(!blanked.contains(url.as_str()), "one link: the control's");
}
