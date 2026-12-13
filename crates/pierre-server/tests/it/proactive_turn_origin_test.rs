// ABOUTME: A platform-composed turn answers without writing a message the athlete never sent
// ABOUTME: Pins TurnOrigin::Platform — no user row, no read-marker advance, and the model still sees the question
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#246.
//!
//! The pipeline writes a turn's prompt to `chat_messages` as a `user` row
//! before it answers, and that is right for a message an athlete typed. The
//! backfill-completion re-entry composes its prompt — it re-asks the athlete's
//! own earlier question once their history has loaded — so the row it used to
//! leave behind was attributed to them and rendered in their own thread as
//! them asking the same thing twice.
//!
//! The write was load-bearing, which is why this could not simply be deleted:
//! the model reads the current question out of the history loaded *after* that
//! write. So the interesting assertion here is not only that no row is written
//! — it is that the model still receives the question anyway.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;
use crate::llm_usage_ledger_test::charges_of;
use pierre_core::models::PostPurpose;
use pierre_core::permissions::scopes::OAuthScope;

use pierre_core::transport::Transport;
use pierre_core::transport::TransportPolicy;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::stream;
use uuid::Uuid;

use common::{create_test_server_resources_with_llm, create_test_user_with_plan};
use helpers::notify_capture::{capture_notify, named, only};
use pierre_chat_pipeline::{
    CommandPersistence, InputSource, PipelineHooks, ServedTurn, SurfaceId, SurfaceProfile,
    SurfaceRequest, TurnOrigin, TurnRequest,
};
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, MessageRole, StreamChunk,
    TokenUsage,
};
use pierre_core::models::{AddMessageParams, ConversationTurnId, TenantId};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_providers::ai_scope::Provenance;
use pierre_runtime_context::default_admin_config;
use pierre_services::usage_counter::UsageCounterService;

const MOCK_REPLY: &str = "Voici tes sorties de 2022: trois courses en janvier, deux en février.";

/// Records the user-role text the pipeline actually handed the model, so a
/// test can prove the question reached it without a persisted row behind it.
///
/// One entry per completion, in call order, because a turn makes more than
/// one: the coaching dispatch first, then the background memory extractor with
/// its own `"User turn: … Return the JSON array only."` prompt. Keeping only
/// the latest captured the extractor and hid the turn under test.
#[derive(Default)]
struct CapturingProvider {
    /// The `user` messages of each request, oldest first, one Vec per call.
    calls: Mutex<Vec<Vec<String>>>,
}

impl CapturingProvider {
    /// The user messages of the coaching dispatch — the first completion of
    /// the turn, before any background pass.
    fn coaching_call(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .first()
            .cloned()
            .unwrap_or_default()
    }
}

#[async_trait]
impl LlmProvider for CapturingProvider {
    fn name(&self) -> &'static str {
        "capturing_mock"
    }
    fn display_name(&self) -> &'static str {
        "Capturing Mock LLM (turn origin)"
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
        self.calls.lock().unwrap().push(
            request
                .messages
                .iter()
                .filter(|m| m.role == MessageRole::User)
                .map(|m| m.content.clone())
                .collect(),
        );
        Ok(ChatResponse {
            replay_blocks: None,
            content: MOCK_REPLY.to_owned(),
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

struct Fixture {
    resources: Arc<ServerContext>,
    tenant_id: TenantId,
    user_id: Uuid,
    conversation_id: String,
    provider: Arc<CapturingProvider>,
}

/// An athlete with one conversation that already holds the exchange a backfill
/// re-entry follows: their question, and the placeholder that answered it.
async fn setup() -> Fixture {
    let provider = Arc::new(CapturingProvider::default());
    let resources = create_test_server_resources_with_llm(provider.clone())
        .await
        .unwrap();
    let repos = resources.agent.database.repositories();
    let (user_id, _user, _) = create_test_user_with_plan(
        &resources.agent.database,
        "proactive-turn@test.com",
        "professional",
    )
    .await
    .unwrap();
    let tenant_id = repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()
        .first()
        .unwrap()
        .id;
    let user = user_id.to_string();
    let conversation = repos
        .chat
        .create_conversation(&user, tenant_id, "Historique", "mock-model", None, None)
        .await
        .unwrap();

    for (role, content) in [
        ("user", "montre-moi mes sorties de 2022"),
        (
            "assistant",
            "Je récupère ton historique plus ancien, ça peut prendre une minute.",
        ),
    ] {
        repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: &conversation.id,
                user_id: &user,
                role,
                content,
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .unwrap();
    }

    Fixture {
        resources,
        tenant_id,
        user_id,
        conversation_id: conversation.id,
        provider,
    }
}

fn web_profile() -> SurfaceProfile {
    SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::Web,
        locale: "fr".to_owned(),
        transport: None,
        prose_contract: None,
    })
}

fn request(fx: &Fixture, origin: TurnOrigin, content: &str) -> TurnRequest<'static> {
    TurnRequest {
        origin,
        input_source: InputSource::Typed,
        conversation_id: fx.conversation_id.clone(),
        user_id: fx.user_id,
        conversation_tenant_id: fx.tenant_id,
        tool_tenant_id: fx.tenant_id,
        content: content.to_owned(),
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
    }
}

/// The whole point: a platform turn never leaves behind a question the athlete
/// did not ask.
///
/// This athlete has no provider connected, so the reply grounds in nothing of
/// theirs and is withheld as well (carnet#831): the thread holds exactly what
/// it held before. That a grounded reply IS stored, alone, is pinned against a
/// real grounded turn in `platform_post_test`.
#[tokio::test]
async fn a_platform_turn_writes_no_message_the_athlete_never_sent() {
    let fx = setup().await;
    let ctx = fx.resources.chat_pipeline_context();
    let user = fx.user_id.to_string();

    let served = pierre_chat_pipeline::execute(
        &ctx,
        request(
            &fx,
            TurnOrigin::Platform(PostPurpose::BackfillComplete),
            "montre-moi mes sorties de 2022",
        ),
        &web_profile(),
    )
    .await
    .expect("the proactive turn is served");
    let ServedTurn::Pipeline(envelope) = served else {
        panic!("a plain-prose turn runs the pipeline");
    };
    assert!(
        !envelope.posted,
        "nothing of the athlete's grounds the reply, so it is withheld"
    );

    let rows = fx
        .resources
        .common
        .repos
        .chat
        .get_messages(&fx.conversation_id, &user, fx.tenant_id)
        .await
        .unwrap();

    let user_rows: Vec<_> = rows.iter().filter(|m| m.role == "user").collect();
    assert_eq!(
        user_rows.len(),
        1,
        "the athlete asked once; a proactive turn must not write a second ask: {rows:?}"
    );
    assert_eq!(user_rows[0].content, "montre-moi mes sorties de 2022");

    assert_eq!(
        rows.iter().filter(|m| m.role == "assistant").count(),
        1,
        "the placeholder alone — the withheld reply is not stored either: {rows:?}"
    );
}

/// The write that was removed was load-bearing: the model reads the current
/// question out of the history loaded after it. Removing the row without
/// replacing the path would have answered a question the model never saw, so
/// this asserts the question still arrives.
#[tokio::test]
async fn the_model_still_receives_a_platform_prompt_it_has_no_row_for() {
    let fx = setup().await;
    let ctx = fx.resources.chat_pipeline_context();

    pierre_chat_pipeline::execute(
        &ctx,
        request(
            &fx,
            TurnOrigin::Platform(PostPurpose::BackfillComplete),
            "montre-moi mes sorties de 2022, l'historique est prêt",
        ),
        &web_profile(),
    )
    .await
    .expect("the proactive turn is served");

    let seen = fx.provider.coaching_call();
    assert_eq!(
        seen.last().map(String::as_str),
        Some("montre-moi mes sorties de 2022, l'historique est prêt"),
        "the platform prompt must reach the model as the LAST user message, with \
         no row behind it — otherwise the model answers the older question: {seen:?}"
    );
}

/// An athlete turn is unchanged: their message is still written, still theirs,
/// and still the thing the model answers. The fix must not cost the ordinary
/// path anything.
#[tokio::test]
async fn an_athlete_turn_still_writes_the_message_they_sent() {
    let fx = setup().await;
    let ctx = fx.resources.chat_pipeline_context();
    let user = fx.user_id.to_string();

    pierre_chat_pipeline::execute(
        &ctx,
        request(&fx, TurnOrigin::Athlete, "et en 2023?"),
        &web_profile(),
    )
    .await
    .expect("the athlete turn is served");

    let rows = fx
        .resources
        .common
        .repos
        .chat
        .get_messages(&fx.conversation_id, &user, fx.tenant_id)
        .await
        .unwrap();
    let user_rows: Vec<_> = rows.iter().filter(|m| m.role == "user").collect();
    assert_eq!(
        user_rows.len(),
        2,
        "the athlete's own message is still persisted: {rows:?}"
    );
    assert_eq!(user_rows[1].content, "et en 2023?");

    let seen = fx.provider.coaching_call();
    assert_eq!(
        seen.last().map(String::as_str),
        Some("et en 2023?"),
        "and it is still the message the model answers: {seen:?}"
    );
}

/// Analytics counts how athletes produce their questions (carnet#828), and a
/// prompt the platform composed is none of them: it reports `platform`,
/// whatever input source the request carries. Its reply grounds in nothing
/// here and is withheld, so no answer is reported delivered; a delivered
/// platform answer reports `platform` too, pinned in `platform_post_test`.
#[tokio::test]
async fn a_platform_turn_reports_its_origin_as_platform() {
    let fx = setup().await;
    let ctx = fx.resources.chat_pipeline_context();
    let (events, _guard) = capture_notify();

    pierre_chat_pipeline::execute(
        &ctx,
        TurnRequest {
            input_source: InputSource::Draft,
            ..request(
                &fx,
                TurnOrigin::Platform(PostPurpose::BackfillComplete),
                "montre-moi mes sorties de 2022",
            )
        },
        &web_profile(),
    )
    .await
    .expect("the proactive turn is served");

    assert_eq!(
        only(&events, "chat.question_asked").field("origin"),
        "platform"
    );
    assert!(
        named(&events, "chat.answer_delivered").is_empty(),
        "a withheld reply reached nobody"
    );
}

/// What `fx`'s athlete has spent of `counter` in its current period.
async fn spent(fx: &Fixture, counter: &str) -> i64 {
    UsageCounterService::new(
        fx.resources.common.repos.usage_counters.as_ref(),
        default_admin_config(),
    )
    .get_current(&fx.tenant_id.to_string(), &fx.user_id.to_string(), counter)
    .await
    .unwrap()
}

/// The messages `fx`'s athlete has spent of today's allowance.
async fn spent_today(fx: &Fixture) -> i64 {
    spent(fx, "daily_messages").await
}

/// Every counter a served turn charges: messages and tokens, daily and
/// weekly, and the conversation's own message count.
fn charged_counters(fx: &Fixture) -> [String; 5] {
    [
        "daily_messages".to_owned(),
        "weekly_messages".to_owned(),
        "daily_tokens".to_owned(),
        "weekly_tokens".to_owned(),
        format!("conversation_messages:{}", fx.conversation_id),
    ]
}

/// carnet#2021: a post the platform composed and withheld reached nobody, so
/// it spends none of the athlete's allowance; their own turn still does.
#[tokio::test]
async fn a_withheld_platform_turn_spends_none_of_the_athletes_allowance() {
    let fx = setup().await;
    let ctx = fx.resources.chat_pipeline_context();

    let served = pierre_chat_pipeline::execute(
        &ctx,
        request(
            &fx,
            TurnOrigin::Platform(PostPurpose::BackfillComplete),
            "montre-moi mes sorties de 2022",
        ),
        &web_profile(),
    )
    .await
    .expect("the proactive turn is served");
    let ServedTurn::Pipeline(envelope) = served else {
        panic!("a plain-prose turn runs the pipeline");
    };
    assert!(
        !envelope.posted,
        "test setup bug: nothing of the athlete's grounds the reply, so it should be withheld"
    );
    assert_eq!(
        spent_today(&fx).await,
        0,
        "bug: a withheld platform post spent a message of the athlete's allowance"
    );

    pierre_chat_pipeline::execute(
        &ctx,
        request(&fx, TurnOrigin::Athlete, "et en 2023?"),
        &web_profile(),
    )
    .await
    .expect("the athlete's turn is served");
    assert_eq!(
        spent_today(&fx).await,
        1,
        "bug: the athlete's own turn no longer spends a message"
    );
}

/// carnet#2083 (JF 2026-12-12): a post the platform started charges none of
/// the athlete's counters even when it is posted — a routine wake's reply
/// reached them, but they never asked for it. Its cost stays in `llm_usage`.
/// Their own turn still charges every counter.
#[tokio::test]
async fn a_posted_routine_wake_charges_none_of_the_athletes_counters() {
    let fx = setup().await;
    let ctx = fx.resources.chat_pipeline_context();

    let mut wake = request(
        &fx,
        TurnOrigin::Platform(PostPurpose::Routine),
        "Fais le point sur la semaine de l'athlète.",
    );
    // The findings the routine computed ground the reply, so it is posted.
    wake.hooks = PipelineHooks {
        supplied_findings: Some(Provenance::new()),
        ..PipelineHooks::none()
    };
    let served = pierre_chat_pipeline::execute(&ctx, wake, &web_profile())
        .await
        .expect("the routine wake is served");
    let ServedTurn::Pipeline(envelope) = served else {
        panic!("a plain-prose turn runs the pipeline");
    };
    assert!(
        envelope.posted,
        "test setup bug: supplied findings ground the reply, so it should be posted"
    );
    for counter in charged_counters(&fx) {
        assert_eq!(
            spent(&fx, &counter).await,
            0,
            "bug: a posted routine wake charged the athlete's {counter}"
        );
    }
    let charges = charges_of(&fx.resources.agent.database, &fx.user_id.to_string()).await;
    assert!(
        charges
            .iter()
            .any(|charge| charge.purpose.as_deref() == Some(PostPurpose::Routine.as_str())),
        "bug: the routine wake's model calls left no llm_usage row: {charges:?}"
    );

    pierre_chat_pipeline::execute(
        &ctx,
        request(&fx, TurnOrigin::Athlete, "et la semaine prochaine?"),
        &web_profile(),
    )
    .await
    .expect("the athlete's turn is served");
    for counter in charged_counters(&fx) {
        assert!(
            spent(&fx, &counter).await > 0,
            "bug: the athlete's own turn no longer charges {counter}"
        );
    }
}
