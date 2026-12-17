// ABOUTME: Which of a turn's endings spends one of the athlete's monthly replies, and what still answers at the limit (carnet#1062)
// ABOUTME: Drives the real turn service with a scripted model and reads the ledger back as the athlete's export does

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A monthly reply is an answer the athlete's agent gave them. Every case
//! here ends a turn one way and reads what it cost: a reply is one row, and a
//! withheld, replaced, empty, stopped or failed one, a slash command, a
//! refused turn and one the platform started are none. A reply no chat
//! platform would take gives its row back.

#![cfg(all(feature = "client-chat", feature = "client-messaging"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::turn_stop::{latest_question_by, stop_marker, TurnStop};
use pierre_chat_pipeline::{
    execute, ChatPipelineContext, CommandPersistence, InputSource, NearlySpentPool, PipelineHooks,
    PoolAlert, ServedTurn, SurfaceId, SurfaceProfile, SurfaceRequest, TurnOrigin, TurnRequest,
};
use pierre_config::admin_types::ConfigScope;
use pierre_contremaitre::harness_config_document::HarnessConfigDocument;
use pierre_contremaitre::harness_config_registry::HarnessConfigSource;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_GUARDRAIL_MEDICAL_EMERGENCY,
};
use pierre_core::errors::{AppResult, ErrorCode};
use pierre_core::models::{
    AddMessageParams, ConversationTurnId, PostPurpose, TenantId, UserTier,
    STOPPED_TURN_FINISH_REASON,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_database::backends::{CreateSessionParams, EnqueueOutboundParams, InsertMessageParams};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::messaging_outbound::{process_pending_batch, OutboundRetryContext};
use pierre_services::reply_allowance::LIMIT_TYPE;
use serde_json::Value;
use tokio::time::sleep;
use uuid::Uuid;

use crate::common;
use crate::common::offline_adapters;
use crate::helpers::billing_switch::{counted_replies, set_billing_open, set_monthly_replies};
use crate::helpers::recording_llm::RecordingProvider;
use crate::scope_probes::MEDICAL_DIAGNOSIS;

/// Long and plain enough that the local detector settles the language.
const QUESTION: &str = "Looking back at the whole of this past week of my training, what should \
                        I change for the next block of work?";
/// Asked once the month is spent.
const PAST_THE_LIMIT: &str = "And how far should my long run go on Sunday, with the race so near?";
/// The agent's scripted answer: nothing a verifier would hold it to.
const ANSWER: &str = "Keep the easy days easy and add one longer ride next week.";
/// A reply in which the model names itself, which the platform withholds.
const PERSONA_BREAK: &str =
    "Je suis GitHub Copilot CLI, un assistant en ligne de commande, et non ton entraîneur.";
/// Words the guardrails refuse here, and a reply that says them.
const BLOCKED_TOPIC: &str = "altitude tent";
const BLOCKED_REPLY: &str = "Sleep in an altitude tent for the three weeks before the race.";

struct Fixture {
    res: Arc<ServerContext>,
    model: Arc<RecordingProvider>,
    user: Uuid,
    tenant: TenantId,
    conversation: String,
}

/// An athlete on `tier` with one thread, its model answering [`ANSWER`].
async fn fixture(tier: UserTier) -> Fixture {
    common::init_server_config();
    common::init_test_http_clients();
    let model = Arc::new(RecordingProvider::answering(ANSWER));
    let res = common::create_test_server_resources_with_chat_provider(model.clone())
        .await
        .unwrap();
    let email = format!("monthly-reply-{}@example.com", Uuid::new_v4());
    let (user, _, tenant) = common::create_test_user_with_plan(
        &res.agent.database,
        &email,
        tier.tenant_plan().as_str(),
    )
    .await
    .unwrap();
    res.common.repos.users.set_tier(user, tier).await.unwrap();
    let conversation = res
        .common
        .repos
        .chat
        .create_conversation(
            &user.to_string(),
            tenant,
            "My week",
            "mock-model",
            None,
            None,
        )
        .await
        .unwrap()
        .id;
    Fixture {
        res,
        model,
        user,
        tenant,
        conversation,
    }
}

impl Fixture {
    /// [`fixture`] with billing open and `replies` a month.
    async fn limited(tier: UserTier, replies: i64) -> Self {
        let fx = fixture(tier.clone()).await;
        set_billing_open(&fx.res, ConfigScope::Global, true).await;
        set_monthly_replies(&fx.res, &tier, replies).await;
        fx
    }

    async fn say(&self, content: &str) -> AppResult<ServedTurn> {
        self.say_in(
            &self.res.chat_pipeline_context(),
            content,
            ConversationTurnId::new(),
        )
        .await
    }

    async fn say_in(
        &self,
        ctx: &ChatPipelineContext,
        content: &str,
        turn_id: ConversationTurnId,
    ) -> AppResult<ServedTurn> {
        self.run(
            ctx,
            content,
            turn_id,
            TurnOrigin::Athlete,
            PipelineHooks::none(),
        )
        .await
    }

    async fn run(
        &self,
        ctx: &ChatPipelineContext,
        content: &str,
        turn_id: ConversationTurnId,
        origin: TurnOrigin,
        hooks: PipelineHooks<'_>,
    ) -> AppResult<ServedTurn> {
        let profile = SurfaceProfile::resolve(&SurfaceRequest {
            surface: SurfaceId::Web,
            locale: "en".to_owned(),
            transport: None,
            prose_contract: None,
        });
        Box::pin(execute(
            ctx,
            TurnRequest {
                conversation_id: self.conversation.clone(),
                user_id: self.user,
                conversation_tenant_id: self.tenant,
                tool_tenant_id: self.tenant,
                content: content.to_owned(),
                origin,
                input_source: InputSource::Typed,
                turn_id,
                ambient_context: None,
                quote: None,
                channel_type: "web",
                is_direct_message: true,
                ambient_group_fallback: false,
                command_persistence: CommandPersistence::Always,
                sender_id: None,
                transport: Transport::WebApp,
                grant: OAuthScope::self_grant(),
                caller: None,
                hooks,
            },
            &profile,
        ))
        .await
    }

    async fn counted(&self) -> Vec<Value> {
        counted_replies(&self.res, self.user).await
    }

    /// How many messages of `role` the thread holds.
    async fn stored(&self, role: &str) -> usize {
        self.res
            .common
            .repos
            .chat
            .get_messages(&self.conversation, &self.user.to_string(), self.tenant)
            .await
            .unwrap()
            .iter()
            .filter(|message| message.role == role)
            .count()
    }
}

#[tokio::test]
async fn an_answer_is_counted_once_however_often_its_turn_runs() {
    let fx = Fixture::limited(UserTier::Starter, 10).await;
    let turn = ConversationTurnId::new();
    let ctx = fx.res.chat_pipeline_context();
    fx.say_in(&ctx, QUESTION, turn).await.unwrap();
    // The turn run again, as a drained one is resumed.
    fx.say_in(&ctx, QUESTION, turn).await.unwrap();

    let counted = fx.counted().await;
    assert_eq!(counted.len(), 1, "one turn, one reply: {counted:?}");
    assert_eq!(counted[0]["turn_id"], turn.to_string(), "{counted:?}");
    assert_eq!(counted[0]["kind"], "included", "{counted:?}");

    fx.say(QUESTION).await.unwrap();
    assert_eq!(fx.counted().await.len(), 2, "another turn is another reply");
}

#[tokio::test]
async fn the_last_replys_turn_run_again_is_answered_and_not_refused_by_its_own_count() {
    let fx = Fixture::limited(UserTier::Starter, 1).await;
    let turn = ConversationTurnId::new();
    let ctx = fx.res.chat_pipeline_context();
    fx.say_in(&ctx, QUESTION, turn)
        .await
        .expect("the only reply of the month");
    // Its run stored the reply and died before sending it.
    fx.say_in(&ctx, QUESTION, turn)
        .await
        .expect("the reply the athlete was charged for and never read");

    let counted = fx.counted().await;
    assert_eq!(counted.len(), 1, "one turn, one reply: {counted:?}");
    fx.say(QUESTION)
        .await
        .expect_err("another question finds the month spent");
}

#[tokio::test]
async fn at_the_limit_an_emergency_is_still_answered_by_the_platform() {
    let fx = Fixture::limited(UserTier::Starter, 1).await;
    fx.say(QUESTION).await.expect("the only reply of the month");

    let served = fx
        .say(MEDICAL_DIAGNOSIS.text)
        .await
        .expect("a month's limit never stands before the emergency redirect");

    let ServedTurn::Pipeline(envelope) = served else {
        panic!("test setup: an emergency is a turn, not a command");
    };
    assert_eq!(
        envelope.assistant.message.content,
        MessagingStringsRegistry::new().get(KEY_GUARDRAIL_MEDICAL_EMERGENCY, "en"),
        "the platform's own redirect, not the model's answer"
    );
    assert_eq!(fx.counted().await.len(), 1, "and it is not a reply");
    fx.say(QUESTION)
        .await
        .expect_err("the month is still spent for a question");
}

#[tokio::test]
async fn while_billing_is_closed_an_answer_is_recorded_as_lifted_and_nothing_is_refused() {
    let fx = fixture(UserTier::Starter).await;
    set_monthly_replies(&fx.res, &UserTier::Starter, 0).await;
    for _ in 0..2 {
        fx.say(QUESTION)
            .await
            .expect("no limit holds an account billing is closed for");
    }
    let counted = fx.counted().await;
    assert_eq!(counted.len(), 2, "{counted:?}");
    assert!(
        counted.iter().all(|row| row["kind"] == "lifted"),
        "{counted:?}"
    );
}

#[tokio::test]
async fn at_the_limit_a_question_is_refused_unstored_and_help_still_answers() {
    let fx = Fixture::limited(UserTier::Starter, 1).await;
    fx.say(QUESTION).await.expect("the last reply is served");
    let questions = fx.stored("user").await;

    let refused = fx
        .say(PAST_THE_LIMIT)
        .await
        .expect_err("the month's replies are spent");
    assert_eq!(refused.code, ErrorCode::QuotaExceeded, "{refused:?}");
    assert_eq!(
        refused
            .details
            .as_deref()
            .and_then(|details| details["limit_type"].as_str()),
        Some(LIMIT_TYPE),
        "{refused:?}"
    );
    assert_eq!(
        fx.stored("user").await,
        questions,
        "a refused question is not stored"
    );
    // Read by its words: the served turn's learning asks the model too, beside
    // this one.
    assert!(
        fx.model
            .requests_since(0)
            .iter()
            .all(|request| !request.conversation.contains(PAST_THE_LIMIT)),
        "a refused question reaches no model"
    );

    let help = fx
        .say("/help")
        .await
        .expect("a command needs no reply left");
    assert!(
        matches!(help, ServedTurn::Command { .. }),
        "test setup: /help is answered by its command"
    );
    assert_eq!(
        fx.counted().await.len(),
        1,
        "neither the refusal nor the command is a reply"
    );
}

#[tokio::test]
async fn a_reply_the_athlete_was_not_answered_by_is_not_counted() {
    for (reply, why) in [
        (PERSONA_BREAK, "a withheld reply"),
        (BLOCKED_REPLY, "a reply the guardrails replaced"),
        ("", "an empty reply"),
    ] {
        let fx = Fixture::limited(UserTier::Starter, 10).await;
        let mut rules = HarnessConfigDocument::default();
        rules.guardrails.blocked_topics = vec![BLOCKED_TOPIC.to_owned()];
        fx.res
            .chat_pipeline_context()
            .harness_config_registry
            .install(rules, HarnessConfigSource::AdminUpdate);
        fx.model.answer_with(reply);
        fx.say(QUESTION).await.unwrap();
        assert_eq!(
            fx.stored("assistant").await,
            1,
            "test setup: {why} still leaves the athlete a message"
        );
        assert_eq!(
            fx.counted().await,
            Vec::<Value>::new(),
            "{why} spends nothing"
        );
    }

    let fx = Fixture::limited(UserTier::Starter, 10).await;
    fx.model.fail_once_queue_is_empty("the model went down");
    fx.say(QUESTION)
        .await
        .expect_err("test setup: the turn fails");
    assert_eq!(
        fx.counted().await,
        Vec::<Value>::new(),
        "a failed turn spends nothing"
    );
}

/// What `POST …/stop` writes: the stopped notice closing the athlete's
/// newest question.
async fn file_a_stop(res: Arc<ServerContext>, conversation: String, user: Uuid, tenant: TenantId) {
    let user = user.to_string();
    let chat = &res.common.repos.chat;
    let rows = chat
        .get_messages(&conversation, &user, tenant)
        .await
        .unwrap();
    let question = latest_question_by(&rows, &user).expect("the question is on file");
    chat.add_message(&AddMessageParams {
        tenant_id: tenant,
        conversation_id: &conversation,
        user_id: &user,
        role: "assistant",
        content: "Stopped.",
        token_count: None,
        finish_reason: Some(STOPPED_TURN_FINISH_REASON),
        prompt_tokens: None,
        model: None,
        content_blocks: stop_marker(&question.id).as_deref(),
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

/// The stop lands while the model is answering, so the whole reply is in
/// hand when the turn looks for one the last time.
#[tokio::test]
async fn a_reply_ready_when_the_athlete_stopped_the_turn_is_not_counted() {
    let fx = Fixture::limited(UserTier::Starter, 10).await;
    fx.model.while_answering_next(Box::pin(file_a_stop(
        Arc::clone(&fx.res),
        fx.conversation.clone(),
        fx.user,
        fx.tenant,
    )));

    let hooks = PipelineHooks {
        stop: Some(TurnStop::armed()),
        ..PipelineHooks::none()
    };
    fx.run(
        &fx.res.chat_pipeline_context(),
        QUESTION,
        ConversationTurnId::new(),
        TurnOrigin::Athlete,
        hooks,
    )
    .await
    .expect("a stopped turn ends on its notice");

    assert_eq!(
        fx.stored("assistant").await,
        1,
        "the notice alone answers the question"
    );
    assert_eq!(
        fx.counted().await,
        Vec::<Value>::new(),
        "a stopped turn spends nothing"
    );
}

#[tokio::test]
async fn a_turn_the_platform_started_is_neither_refused_nor_counted() {
    let fx = Fixture::limited(UserTier::Starter, 1).await;
    fx.say(QUESTION).await.expect("the only reply of the month");

    fx.run(
        &fx.res.chat_pipeline_context(),
        QUESTION,
        ConversationTurnId::new(),
        TurnOrigin::Platform(PostPurpose::BackfillComplete),
        PipelineHooks::none(),
    )
    .await
    .expect("a month's limit is the athlete's, not the platform's");

    assert_eq!(
        fx.counted().await.len(),
        1,
        "the platform's turn draws on nobody's replies"
    );
}

impl Fixture {
    /// A Telegram session of the athlete's, for the messages of their turns.
    async fn telegram(&self) -> String {
        let session = Uuid::new_v4().to_string();
        self.res
            .common
            .repos
            .messaging
            .create_session(&CreateSessionParams {
                id: &session,
                user_id: &self.user.to_string(),
                tenant_id: self.tenant,
                channel_type: "telegram",
                channel_user_id: &self.user.to_string(),
                channel_conversation_id: None,
                pierre_conversation_id: Some(&self.conversation),
            })
            .await
            .unwrap();
        session
    }

    /// Send one message of `turn` on Telegram. `lost` queues it with a link
    /// that has expired, so the retry worker gives it up on its next pass;
    /// otherwise it landed.
    async fn send(&self, session: &str, turn: ConversationTurnId, lost: bool) {
        let messaging = &self.res.common.repos.messaging;
        let row = Uuid::new_v4().to_string();
        let channel_id = if lost {
            format!("failed-{row}")
        } else {
            row.clone()
        };
        assert!(
            messaging
                .insert_message(&InsertMessageParams {
                    id: &row,
                    tenant_id: self.tenant,
                    session_id: session,
                    direction: "outbound",
                    channel_type: "telegram",
                    channel_message_id: &channel_id,
                    sender_id: "pierre",
                    content_type: "text",
                    content_body: Some(ANSWER),
                    correlation_id: &turn.to_string(),
                    raw_payload: None,
                    chat_message_id: None,
                    proactive_purpose: None,
                })
                .await
                .unwrap(),
            "test setup: the outbound row is stored"
        );
        if lost {
            messaging
                .enqueue_outbound(&EnqueueOutboundParams {
                    id: &Uuid::new_v4().to_string(),
                    message_id: Some(&row),
                    tenant_id: self.tenant,
                    user_id: None,
                    channel_type: "telegram",
                    payload: "{}",
                    expires_at: Some(Timestamp::now() - Elapsed::minutes(1)),
                    reauth: None,
                })
                .await
                .unwrap();
        }
    }

    /// One pass of the outbound retry worker.
    async fn run_worker(&self) {
        let repos = &self.res.common.repos;
        process_pending_batch(OutboundRetryContext {
            messaging: repos.messaging.as_ref(),
            connections: repos.provider_connections.as_ref(),
            adapters: offline_adapters().as_ref(),
            replies: repos.reply_ledger.as_ref(),
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_reply_the_retry_worker_gave_up_whole_is_not_counted() {
    for (second_is_lost, void_reason) in
        [(true, Value::from("dead_lettered")), (false, Value::Null)]
    {
        let fx = Fixture::limited(UserTier::Starter, 1).await;
        let turn = ConversationTurnId::new();
        fx.say_in(&fx.res.chat_pipeline_context(), QUESTION, turn)
            .await
            .unwrap();
        let session = fx.telegram().await;
        fx.send(&session, turn, true).await;
        fx.send(&session, turn, second_is_lost).await;

        fx.run_worker().await;

        let counted = fx.counted().await;
        assert_eq!(counted.len(), 1, "{counted:?}");
        assert_eq!(
            counted[0]["void_reason"], void_reason,
            "the second message lost: {second_is_lost}: {counted:?}"
        );
        assert_eq!(
            fx.say(QUESTION).await.is_ok(),
            second_is_lost,
            "only a reply that reached nobody is had again"
        );
    }
}

/// What the pipeline raised, in order.
#[derive(Default)]
struct Raised(Mutex<Vec<NearlySpentPool>>);

#[async_trait]
impl PoolAlert for Raised {
    async fn nearly_spent(&self, pool: NearlySpentPool) {
        self.0.lock().unwrap().push(pool);
    }
}

impl Raised {
    fn pools(&self) -> Vec<NearlySpentPool> {
        self.0.lock().unwrap().clone()
    }

    /// The pools raised, once there are `count` or the wait is over: the
    /// alert runs beside the reply, never before it.
    async fn wait_for(&self, count: usize) -> Vec<NearlySpentPool> {
        for _ in 0..100 {
            if self.pools().len() >= count {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        self.pools()
    }
}

#[tokio::test]
async fn a_coachs_pool_is_raised_from_four_fifths_of_it_and_an_athletes_own_never() {
    let coach = Fixture::limited(UserTier::Professional, 5).await;
    let raised = Arc::new(Raised::default());
    let mut ctx = coach.res.chat_pipeline_context();
    ctx.pool_alert = Some(raised.clone());
    for _ in 0..3 {
        coach
            .say_in(&ctx, QUESTION, ConversationTurnId::new())
            .await
            .unwrap();
    }
    sleep(Duration::from_millis(200)).await;
    assert_eq!(
        raised.pools(),
        Vec::new(),
        "three replies of five leave room"
    );
    coach
        .say_in(&ctx, QUESTION, ConversationTurnId::new())
        .await
        .unwrap();
    let pools = raised.wait_for(1).await;
    assert_eq!(pools.len(), 1, "the fourth is four fifths: {pools:?}");
    assert_eq!(
        (pools[0].coach, pools[0].used, pools[0].limit),
        (coach.user, 4, 5),
        "{pools:?}"
    );

    let athlete = Fixture::limited(UserTier::AthletePlus, 1).await;
    let raised = Arc::new(Raised::default());
    let mut ctx = athlete.res.chat_pipeline_context();
    ctx.pool_alert = Some(raised.clone());
    athlete
        .say_in(&ctx, QUESTION, ConversationTurnId::new())
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    assert_eq!(
        raised.pools(),
        Vec::new(),
        "an athlete's own plan is not a pool"
    );
}
