// ABOUTME: A private question's turn cut once its answer is stored: the run that settles it sends the answer, once
// ABOUTME: Settles what a dead run left, keeps a members-only answer off Slack, and never sends while the row stands

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The answer to a private question whose turn was cut (carnet#2141).
//!
//! A question asked privately from a group chat is answered by a recorded
//! turn: it stores the reply, takes its row off file, then sends the reply to
//! the asker alone. A run cut or dead between the first two steps leaves a
//! stored answer nobody was sent. Whoever settles the turn sends it, laid out
//! from its rows under the rules the first run would have sent it by, and
//! only the run that takes the row off file sends.

#![cfg(all(feature = "client-messaging", feature = "client-chat"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::KEY_PRIVATELY_APP_FALLBACK;
use pierre_core::models::messaging::{MessageContent, OutgoingMessage};
use pierre_core::models::{
    AddMessageParams, AnswerTo, AnsweringAgent, AskedPrivately, CarriedReads, ConversationTurnId,
    PersistedAction, PersistedReplyBlock, PrivateReach, SUPPORTED_LOCALES,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::backends::UpsertChannelConfigParams;
use pierre_database::repositories::{ReplyFence, ResumableTurnRow, TurnClaim, TurnLease};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use pierre_mcp_server::services::turn_lease::MAX_TURN_ATTEMPTS;
#[cfg(feature = "client-notifications")]
use pierre_notifications::{models::Notification, TenantId as NoticeTenantId};
use pierre_services::channel_adapters::ChannelAdapterFactory;
use serde_json::{json, Value};
#[cfg(feature = "client-notifications")]
use tokio::time;
use uuid::Uuid;

use crate::common::create_test_server_resources_with_chat_provider_and_runner;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::cloud_tasks_stub::{
    cloud_tasks_turn_runner, QueueStub, SERVICE_ACCOUNT, TARGET,
};
use crate::helpers::coach_roster_fixtures::{group_agent, person, Person};
use crate::helpers::google_token::{GoogleClaims, TestSigner};
use crate::helpers::offline_channel::OfflineSendAdapters;
use crate::helpers::recording_llm::RecordingProvider;

const ASK: &str = "How should I pace my long ride this Sunday?";
const ANSWER: &str = "Keep Sunday's long ride steady, in your endurance zone, and eat early.";

/// The room's line when the answer is in the app.
const APP_FALLBACK: &str = "Your answer is in the Dravr app.";

/// The button the stored answer carries.
const BUTTON: &str = "Open my plan";

const ROOM_CHAT: &str = "-1002141";
const ASKER_ON_CHAT: &str = "4242";

/// The notification type an agent's message raises: a persisted value,
/// stored on every notification row.
#[cfg(feature = "client-notifications")]
const AGENT_MESSAGE: &str = "coach_message";

/// The holder the run that died took its lease as.
const DEAD_RUN: &str = "dead-run";

/// One instance on the Cloud Tasks runner, and an athlete whose private
/// question waits in their own thread, asked in the app or from a group chat.
struct Asked {
    resources: Arc<ServerContext>,
    adapters: Arc<OfflineSendAdapters>,
    internal: Router,
    signer: Arc<TestSigner>,
    asker: Person,
    agent: String,
    home: String,
    question: String,
    row: ResumableTurnRow,
}

impl Asked {
    /// Asked from a group chat on `channel`.
    async fn on(channel: &str) -> Self {
        Self::reached(channel, |bot| PrivateReach::Chat {
            channel: channel.to_owned(),
            channel_tenant_id: bot.tenant.to_string(),
            room_chat_id: ROOM_CHAT.to_owned(),
            sender_channel_id: ASKER_ON_CHAT.to_owned(),
            thread_id: None,
        })
        .await
    }

    /// Asked in the app.
    #[cfg(feature = "client-notifications")]
    async fn in_the_app() -> Self {
        Self::reached("telegram", |_| PrivateReach::App).await
    }

    /// Asked with the reach `reach` gives for the owner of `channel`'s bot.
    async fn reached(channel: &str, reach: impl FnOnce(&Person) -> PrivateReach) -> Self {
        let queue = QueueStub::accepting();
        let signer = Arc::new(TestSigner::generate());
        let jwks = signer.serve_jwks().await;
        let runner =
            cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
        let base = create_test_server_resources_with_chat_provider_and_runner(
            Arc::new(RecordingProvider::answering(ANSWER)),
            runner,
        )
        .await
        .unwrap();
        let adapters = Arc::new(OfflineSendAdapters::default());
        let shared: Arc<dyn ChannelAdapterFactory> = Arc::<OfflineSendAdapters>::clone(&adapters);
        let mut context = (*base).clone();
        context.mcp.channel_adapters = Arc::clone(&shared);
        let resources = Arc::new(context);
        for locale in SUPPORTED_LOCALES {
            resources.mcp.messaging_strings_registry.update(
                KEY_PRIVATELY_APP_FALLBACK,
                locale,
                APP_FALLBACK.to_owned(),
                "private-answer-cut-test".to_owned(),
            );
        }

        let tag = Uuid::new_v4().simple().to_string();
        let asker = person(
            &resources,
            &format!("rider-{tag}@cut.example.com"),
            "Riley Rider",
        )
        .await;
        let bot = person(
            &resources,
            &format!("bot-{tag}@cut.example.com"),
            "Bot Owner",
        )
        .await;
        bot_on(&resources, &bot, channel).await;
        let agent = group_agent(&resources, &asker).await;
        let home = resources
            .common
            .repos
            .chat
            .create_conversation(
                &asker.id.to_string(),
                asker.tenant,
                "Home",
                "mock-model",
                None,
                None,
            )
            .await
            .unwrap()
            .id;
        let question = asked_in(&resources, &asker, &home, reach(&bot)).await;
        let row = recorded(&resources, &asker, &home, &question).await;
        Self {
            internal: MessagingRoutes::routes_with_adapters(Arc::clone(&resources), shared),
            resources,
            adapters,
            signer,
            asker,
            agent,
            home,
            question,
            row,
        }
    }

    fn repos(&self) -> &RepositoryRegistry {
        &self.resources.common.repos
    }

    /// Take the turn, `ago_ms` ago, as a run that then died, its lease run
    /// out ten seconds later.
    async fn claimed_by_a_dead_run(&self, ago_ms: i64) {
        let now = Timestamp::now().epoch_millis();
        let claimed = self
            .repos()
            .resumable_turns
            .claim_resumable_turn(
                self.asker.tenant,
                &self.row.id,
                &TurnLease {
                    leased_by: DEAD_RUN,
                    now_ms: now - ago_ms,
                    lease_until_ms: now - ago_ms + 10_000,
                    max_attempts: MAX_TURN_ATTEMPTS,
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(claimed, TurnClaim::Claimed(_)),
            "test setup bug: the dead run never held the turn"
        );
    }

    /// The dead run stored its answer, drawn from `sources`, and got no
    /// further.
    async fn answered_by_a_dead_run(&self, sources: &[String]) {
        self.claimed_by_a_dead_run(20_000).await;
        let turn = ConversationTurnId::from_uuid(Uuid::parse_str(&self.row.turn_id).unwrap());
        let reply_id = turn.reply_id();
        let blocks = serde_json::to_string(&[
            PersistedReplyBlock::AnswerTo(AnswerTo {
                question_id: self.question.clone(),
            }),
            PersistedReplyBlock::Actions {
                title: None,
                actions: vec![PersistedAction {
                    label: BUTTON.to_owned(),
                    action_type: "url".to_owned(),
                    value: "https://dravr.example.com/plan".to_owned(),
                }],
            },
        ])
        .unwrap();
        let user = self.asker.id.to_string();
        self.repos()
            .chat
            .add_fenced_message_about(
                &AddMessageParams {
                    tenant_id: self.asker.tenant,
                    conversation_id: &self.home,
                    user_id: &user,
                    role: "assistant",
                    content: ANSWER,
                    token_count: None,
                    finish_reason: Some("stop"),
                    prompt_tokens: None,
                    model: Some("mock-model"),
                    content_blocks: Some(&blocks),
                    transport_policy: TransportPolicy::AnyTransport,
                    channel_type: Some("web"),
                    about_user_id: None,
                    turn_attempted_write: None,
                    answered_by: Some(AnsweringAgent {
                        agent_id: &self.agent,
                        tenant_id: self.asker.tenant,
                    }),
                    ai_consent_sources: sources,
                },
                &CarriedReads::default(),
                &ReplyFence {
                    tenant_id: self.asker.tenant,
                    row_id: &self.row.id,
                    leased_by: DEAD_RUN,
                    lease_until_ms: Timestamp::now().epoch_millis() - 10_000,
                    reply_id: Some(&reply_id),
                },
            )
            .await
            .unwrap()
            .expect("test setup bug: the dead run lost the turn before it answered");
    }

    /// Deliver the turn as Cloud Tasks would, and assert it is done with.
    async fn delivered(&self) {
        let token = self
            .signer
            .mint(&GoogleClaims::cloud_tasks(TARGET, SERVICE_ACCOUNT));
        let response = AxumTestRequest::post(&format!("/internal/turns/{}/run", self.row.id))
            .header("content-type", "application/json")
            .header("authorization", &format!("Bearer {token}"))
            .json(&json!({ "tenant_id": self.asker.tenant.to_string(), "watch": false }))
            .send(self.internal.clone())
            .await;
        assert_eq!(response.status_code(), 200, "the delivery ends the turn");
        let answer: Value = response.json();
        assert_eq!(
            answer["status"], "finished",
            "bug: the delivery did not finish the turn: {answer}"
        );
    }

    /// Make the turn's row refuse to go, as a database refusing it does.
    async fn refuse_to_finish(&self) {
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => {
                sqlx::query(
                    "CREATE TRIGGER refuse_finish BEFORE DELETE ON messaging_resumable_turns \
                     BEGIN SELECT RAISE(ABORT, 'finish refused by the test'); END",
                )
                .execute(db.pool())
                .await
                .unwrap();
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => {
                for statement in [
                    "CREATE FUNCTION refuse_finish() RETURNS trigger AS $$ BEGIN \
                     RAISE EXCEPTION 'finish refused by the test'; END $$ LANGUAGE plpgsql",
                    "CREATE TRIGGER refuse_finish BEFORE DELETE ON messaging_resumable_turns \
                     FOR EACH ROW EXECUTE FUNCTION refuse_finish()",
                ] {
                    sqlx::query(statement).execute(db.pool()).await.unwrap();
                }
            }
        }
    }

    /// Let the row go again, its lease run out.
    async fn let_finish(&self) {
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => {
                sqlx::query("DROP TRIGGER refuse_finish")
                    .execute(db.pool())
                    .await
                    .unwrap();
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => {
                sqlx::query("DROP TRIGGER refuse_finish ON messaging_resumable_turns")
                    .execute(db.pool())
                    .await
                    .unwrap();
            }
        }
        self.repos()
            .resumable_turns
            .release_resumable_turn(
                self.asker.tenant,
                &self.row.id,
                Timestamp::now().epoch_millis() - 1_000,
            )
            .await
            .unwrap();
    }

    /// The asker's agent-message notifications, once one landed or it had
    /// its time, then a beat more so a second one would show.
    #[cfg(feature = "client-notifications")]
    async fn told(&self) -> Vec<Notification> {
        let service = self
            .resources
            .common
            .notification_service
            .as_ref()
            .expect("test setup bug: the context has no notification service");
        let read = || async move {
            let (rows, _, _) = service
                .list_notifications(
                    self.asker.id,
                    NoticeTenantId(self.asker.tenant.as_uuid()),
                    50,
                    0,
                    None,
                    false,
                )
                .await
                .unwrap();
            rows.into_iter()
                .filter(|row| row.notification_type == AGENT_MESSAGE)
                .collect::<Vec<Notification>>()
        };
        for _ in 0..40 {
            if !read().await.is_empty() {
                break;
            }
            time::sleep(Duration::from_millis(50)).await;
        }
        time::sleep(Duration::from_millis(200)).await;
        read().await
    }

    /// How many sends carried the answer's words.
    fn answers_sent(&self) -> usize {
        self.adapters
            .sends()
            .iter()
            .filter(|send| body(send).contains(ANSWER))
            .count()
    }
}

/// `channel`'s bot, in `owner`'s tenant.
async fn bot_on(resources: &ServerContext, owner: &Person, channel: &str) {
    let slack = channel == "slack";
    resources
        .common
        .repos
        .messaging
        .upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: owner.tenant,
            channel_type: channel,
            api_key: slack.then_some("xoxb-private-answer-cut"),
            api_secret: None,
            webhook_secret: Some("private-answer-cut-secret"),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: (!slack).then_some("12345:PRIVATE_ANSWER_CUT_BOT"),
            is_active: true,
        })
        .await
        .unwrap();
}

/// The asker's question in their own thread `home`, asked privately with
/// `reach`; its id.
async fn asked_in(
    resources: &ServerContext,
    asker: &Person,
    home: &str,
    reach: PrivateReach,
) -> String {
    let user = asker.id.to_string();
    let blocks = serde_json::to_string(&[
        PersistedReplyBlock::TurnAuthor {
            user_id: user.clone(),
        },
        PersistedReplyBlock::AskedPrivately(AskedPrivately {
            origin_message_id: Uuid::new_v4().to_string(),
            reach,
        }),
    ])
    .unwrap();
    resources
        .common
        .repos
        .chat
        .add_message(&AddMessageParams {
            tenant_id: asker.tenant,
            conversation_id: home,
            user_id: &user,
            role: "user",
            content: ASK,
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: Some(&blocks),
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: Some("web"),
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap()
        .id
}

/// The turn answering `question`, on file as the private asker records it.
async fn recorded(
    resources: &ServerContext,
    asker: &Person,
    home: &str,
    question: &str,
) -> ResumableTurnRow {
    let tenant = asker.tenant.to_string();
    let user = asker.id.to_string();
    let turn_id = Uuid::new_v4().to_string();
    let row = ResumableTurnRow {
        id: Uuid::new_v4().to_string(),
        tenant_id: tenant.clone(),
        channel_tenant_id: tenant.clone(),
        user_tenant_id: tenant,
        session_id: home.to_owned(),
        conversation: home.to_owned(),
        user_id: user.clone(),
        channel: "web".to_owned(),
        sender_id: user,
        conversation_id: None,
        channel_message_id: turn_id.clone(),
        thread_id: None,
        text_content: ASK.to_owned(),
        is_group_chat: false,
        locale: "en".to_owned(),
        turn_id,
        placeholder_message_id: None,
        attempts: 0,
        enqueue_seq: 0,
        created_at_ms: Timestamp::now().epoch_millis() - 60_000,
        surface: Some("web".to_owned()),
        input_source: None,
        question_message_id: Some(question.to_owned()),
        quote_entry_id: None,
        write_dispatched_at_ms: None,
    };
    let recorded = resources
        .common
        .repos
        .resumable_turns
        .record_resumable_turn(&row)
        .await
        .unwrap();
    assert!(recorded, "test setup bug: the turn row is not recorded");
    row
}

fn body(message: &OutgoingMessage) -> String {
    match &message.content {
        MessageContent::Text { body } => body.clone(),
        other => format!("{other:?}"),
    }
}

/// The run that settles a turn whose answer was stored sends that answer to
/// its asker alone, with its button under the agent's name, and a later
/// delivery sends nothing more: on the turn's next run, and on the one that
/// only closes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_turns_stored_answer_is_sent_once_by_the_run_that_settles_it() {
    for dead_runs in [1, MAX_TURN_ATTEMPTS] {
        let asked = Asked::on("telegram").await;
        for later in (1..dead_runs).rev() {
            asked.claimed_by_a_dead_run(20_000 * (later + 1)).await;
        }
        asked.answered_by_a_dead_run(&[]).await;

        asked.delivered().await;
        asked.delivered().await;

        let sends = asked.adapters.sends();
        assert_eq!(
            asked.answers_sent(),
            1,
            "bug: an answer stored before its turn was cut ({dead_runs} dead runs) is not sent once: {sends:?}"
        );
        assert!(
            sends.iter().all(|send| send.recipient_id == ASKER_ON_CHAT),
            "bug: a private answer was sent to the room: {sends:?}"
        );
        let agent = asked
            .repos()
            .agents
            .get_in_tenant(&asked.agent, asked.asker.tenant)
            .await
            .unwrap()
            .unwrap();
        assert!(
            sends.iter().any(|send| matches!(
                &send.content,
                MessageContent::Card { title, actions, .. }
                    if *title == agent.title && actions.iter().any(|action| action.label == BUTTON)
            )),
            "bug: the stored answer lost its button or its agent's name: {sends:?}"
        );
    }
}

/// The stored row says what the answer was drawn from, so an answer kept to
/// Dravr's members stays off Slack's in-channel reply when a later run sends
/// it, as when its own run does: the room hears only where it is.
#[cfg(feature = "provider-garmin")]
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_turns_members_only_answer_never_becomes_a_slack_ephemeral() {
    let asked = Asked::on("slack").await;
    asked.answered_by_a_dead_run(&["garmin".to_owned()]).await;

    asked.delivered().await;

    assert_eq!(
        asked.adapters.private_replies().len(),
        0,
        "bug: a members-only answer settled from its row was sent as a Slack ephemeral"
    );
    let sends = asked.adapters.sends();
    assert_eq!(
        sends
            .iter()
            .map(|send| (send.recipient_id.as_str(), body(send)))
            .collect::<Vec<_>>(),
        [(ROOM_CHAT, APP_FALLBACK.to_owned())],
        "bug: the room did not hear one line saying where the answer is"
    );
}

/// An answer asked for in the app is pushed there by the run that settles
/// its turn, once, naming nothing it says.
#[cfg(feature = "client-notifications")]
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_turns_in_app_answer_is_pushed_once_without_its_words() {
    let asked = Asked::in_the_app().await;
    asked.answered_by_a_dead_run(&[]).await;

    asked.delivered().await;
    asked.delivered().await;

    let told = asked.told().await;
    assert_eq!(
        told.len(),
        1,
        "bug: the asker is not told once that their answer landed: {told:?}"
    );
    assert!(
        !format!("{told:?}").contains(ANSWER),
        "bug: the push says what the private answer says: {told:?}"
    );
    assert!(
        asked.adapters.sends().is_empty(),
        "bug: an answer asked for in the app was sent on a chat"
    );
}

/// An answer whose agent can no longer be read is still pushed: the asker
/// learns it landed, whatever the push calls its author.
#[cfg(feature = "client-notifications")]
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_turns_in_app_answer_is_pushed_when_its_agent_cannot_be_read() {
    let mut asked = Asked::in_the_app().await;
    asked.agent = Uuid::new_v4().to_string();
    asked.answered_by_a_dead_run(&[]).await;

    asked.delivered().await;

    let told = asked.told().await;
    assert_eq!(
        told.len(),
        1,
        "bug: the asker is not told of an answer whose agent cannot be read: {told:?}"
    );
}

/// A run that answers but cannot take its row off file sends nothing, since
/// the run that settles the row will: the asker gets one answer, not two.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_is_sent_only_by_the_run_that_takes_the_turn_off_file() {
    let asked = Asked::on("telegram").await;
    asked.refuse_to_finish().await;
    asked.delivered().await;
    assert_eq!(
        asked.answers_sent(),
        0,
        "bug: a run whose turn is still on file sent the answer, so the next one sends it again"
    );

    asked.let_finish().await;
    asked.delivered().await;
    assert_eq!(
        asked.answers_sent(),
        1,
        "bug: the answer its own run could not send is not sent once by the next"
    );
}
