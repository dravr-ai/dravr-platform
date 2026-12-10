// ABOUTME: carnet#2048 P1 — a question a room cannot answer is asked again in its asker's Home or lane, as a turn of theirs
// ABOUTME: Drives the real ServerContext's private asker: the place, the words that travel, the claim, the answer key and delivery

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Answering privately (carnet#2048, design v3 P1).
//!
//! Each case asks through the seam the chat tool reaches —
//! `ToolRuntime::private_asker` on the real `ServerContext` — and reads what
//! lands: the question in the asker's Home (or their lane, when they keep
//! one), under their own tenant, carrying their words and nothing the room
//! held; one ask per message; the reply naming the question it answers; and,
//! for a question asked from a messaging group chat, the answer sent to the
//! asker's own id on the chat, never to the room.
//!
//! The model is scripted: it answers every call with one line, or reads the
//! asker's activities once first.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

#[cfg(all(feature = "client-messaging", feature = "client-chat"))]
mod asked_privately {
    use std::mem;
    use std::slice;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use embacle::types::ToolCallRequest;
    use futures_util::stream;
    use pierre_chat_pipeline::stages::persistence::{answers_question, asked_privately};
    use pierre_chat_pipeline::turn_stop::question_blocks;
    use pierre_contremaitre::messaging_strings::{
        KEY_PRIVATELY_APP_FALLBACK, KEY_TURN_INTERRUPTED,
    };
    use pierre_core::errors::AppError;
    use pierre_core::llm::{
        ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk,
    };
    use pierre_core::models::messaging::{MessageContent, OutgoingMessage};
    use pierre_core::models::{
        ActivityBuilder, AddMessageParams, AskedPrivately, ConnectionType, ConversationSubject,
        MessageRecord, PersistedReplyBlock, PostPurpose, PrivateReach, RoomQuote, SportType,
        TenantId, PROFESSIONAL, SUPPORTED_LOCALES,
    };
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::{CreateSessionParams, UpsertChannelConfigParams};
    use pierre_database::repositories::NewSubjectConversation;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use pierre_mcp_server::services::ask_privately::install_private_asker;
    use pierre_runtime_context::default_admin_config;
    use pierre_services::channel_adapters::ChannelAdapterFactory;
    use pierre_services::personal_thread::find_personal_thread;
    use pierre_services::usage_counter::UsageCounterService;
    use pierre_tool_runtime::context::SUPPORT_SESSION;
    use pierre_tool_runtime::private_asker::{AskPrivately, PrivateAskOutcome, PrivatePlace};
    use pierre_tool_runtime::runtime::ToolRuntime;
    use serde_json::json;
    use tokio::time::{sleep, Instant};
    use uuid::Uuid;

    use crate::common::{
        create_test_server_resources_with_chat_provider_and_runner,
        create_test_server_resources_with_chat_provider_on_adapters,
    };
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::helpers::cloud_tasks_stub::{
        cloud_tasks_turn_runner, QueueStub, SERVICE_ACCOUNT, TARGET,
    };
    use crate::helpers::coach_roster_fixtures::{
        coach, coached_group, group_agent, join, person, Person,
    };
    use crate::helpers::garmin_consent::give_garmin_ai_consent;
    use crate::helpers::google_token::{GoogleClaims, TestSigner};
    use crate::helpers::impersonation::support_grant;
    use crate::helpers::offline_channel::{Egress, OfflineSendAdapters};
    use crate::helpers::recording_llm::RecordingProvider;

    /// What the asker sent where it could not be answered.
    const ASK: &str = "How should I pace my long ride this Sunday?";

    /// The private turn's answer.
    const ANSWER: &str = "Keep Sunday's long ride steady, in your endurance zone, and eat early.";

    /// Room words the asker quoted: they never leave the room.
    const QUOTED: &str = "quoted-room-words-7c1e: my knee hurt on Tuesday's intervals";

    /// The room's line when the answer is in the app, as the catalogue will
    /// hold it once contremaitre ships it.
    const APP_FALLBACK: &str = "Your answer is in the Dravr app.";

    /// The group chat the messaging cases ask from, and the asker's own id on
    /// it.
    const ROOM_CHAT: &str = "-100777";
    const ASKER_ON_CHAT: &str = "4242";
    const SLACK_ROOM: &str = "C0ROOM";
    const SLACK_ASKER: &str = "U0ASKER";

    /// How long a test waits for the detached private turn.
    const PATIENCE: Duration = Duration::from_secs(20);

    /// A coach in a one-athlete room, on a context whose private asker is
    /// installed, with the room's copy the coach asks in.
    struct Room {
        res: Arc<ServerContext>,
        coach: Person,
        athlete: Person,
        group: Uuid,
        agent: String,
        conversation_id: String,
    }

    impl Room {
        async fn open(res: Arc<ServerContext>) -> Self {
            install_private_asker(&res);
            let tag = Uuid::new_v4().simple().to_string();
            let coach = coach(&res, &format!("coach-{tag}@ask.example.com"), "Casey Coach").await;
            let athlete = person(
                &res,
                &format!("athlete-{tag}@ask.example.com"),
                "Alex Athlete",
            )
            .await;
            let agent = group_agent(&res, &coach).await;
            let group = coached_group(&res, coach.tenant, coach.id, &agent, "Sunday Riders").await;
            join(&res, group, athlete.id, athlete.tenant, true).await;
            let room = res
                .common
                .repos
                .chat
                .create_conversation(
                    &coach.id.to_string(),
                    coach.tenant,
                    "Sunday Riders",
                    "mock-model",
                    Some(&agent),
                    Some(&group.to_string()),
                )
                .await
                .unwrap()
                .id;
            Self {
                res,
                coach,
                athlete,
                group,
                agent,
                conversation_id: room,
            }
        }

        /// The coach's message in the room, quoting `quote` when given.
        async fn coach_asks(&self, quote: Option<&RoomQuote>) -> String {
            sent(
                &self.res,
                &self.coach,
                (&self.conversation_id, self.coach.tenant),
                quote,
            )
            .await
        }

        /// The coach's thread about the room's athlete: their lane.
        async fn open_lane(&self) -> String {
            self.res
                .common
                .repos
                .chat
                .open_subject_conversation(&NewSubjectConversation {
                    user_id: &self.coach.id.to_string(),
                    tenant_id: self.coach.tenant,
                    title: "Alex Athlete",
                    model: "mock-model",
                    agent_id: &self.agent,
                    subject: ConversationSubject {
                        athlete_user_id: self.athlete.id,
                        group_id: self.group,
                    },
                })
                .await
                .unwrap()
                .conversation
                .id
        }

        fn request(&self, origin: &str, to_lane: bool) -> AskPrivately {
            AskPrivately {
                asker: self.coach.id,
                asker_tenant: self.coach.tenant,
                origin_message_id: origin.to_owned(),
                origin_conversation_id: self.conversation_id.clone(),
                origin_conversation_tenant: self.coach.tenant,
                to_lane,
            }
        }
    }

    /// `who`'s message `ASK` in `conversation`, filed under `tenant`, quoting
    /// `quote` when given, as the pipeline stores a question.
    async fn sent(
        res: &ServerContext,
        who: &Person,
        (conversation, tenant): (&str, TenantId),
        quote: Option<&RoomQuote>,
    ) -> String {
        let author = who.id.to_string();
        let blocks = question_blocks(&author, quote);
        res.common
            .repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id: tenant,
                conversation_id: conversation,
                user_id: &author,
                role: "user",
                content: ASK,
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: None,
                content_blocks: blocks.as_deref(),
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

    async fn ask(res: &ServerContext, request: AskPrivately) -> PrivateAskOutcome {
        res.private_asker()
            .expect("test setup bug: the private asker is installed")
            .ask_privately(request)
            .await
    }

    /// `who`'s Home under `tenant`.
    async fn home_of(res: &ServerContext, who: &Person, tenant: TenantId) -> Option<String> {
        find_personal_thread(&res.common.repos, &who.id.to_string(), tenant)
            .await
            .unwrap()
            .map(|conversation| conversation.id)
    }

    async fn rows(res: &ServerContext, who: &Person, conversation: &str) -> Vec<MessageRecord> {
        res.common
            .repos
            .chat
            .get_messages(conversation, &who.id.to_string(), who.tenant)
            .await
            .unwrap()
    }

    /// The question asked privately in `conversation`.
    async fn private_question(
        res: &ServerContext,
        who: &Person,
        conversation: &str,
    ) -> MessageRecord {
        rows(res, who, conversation)
            .await
            .into_iter()
            .find(|row| asked_privately(row).is_some())
            .expect("bug: no question was asked privately here")
    }

    /// The reply answering `question` in `conversation`, once the detached
    /// private turn stored it.
    async fn answer_to(
        res: &ServerContext,
        who: &Person,
        conversation: &str,
        question: &str,
    ) -> MessageRecord {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let held = rows(res, who, conversation).await;
            if let Some(reply) = held.iter().find(|row| answers_question(row, question)) {
                return reply.clone();
            }
            let held: Vec<(String, String)> = held
                .into_iter()
                .map(|row| (row.role, row.content))
                .collect();
            assert!(
                Instant::now() < deadline,
                "bug: the private turn never answered its question: {held:?}"
            );
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// The assistant row closing `conversation`, once one lands.
    async fn closing_row(res: &ServerContext, who: &Person, conversation: &str) -> MessageRecord {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(row) = rows(res, who, conversation)
                .await
                .into_iter()
                .rev()
                .find(|row| row.role == "assistant")
            {
                return row;
            }
            assert!(
                Instant::now() < deadline,
                "bug: nothing closed the private question"
            );
            sleep(Duration::from_millis(50)).await;
        }
    }

    fn quote_of(athlete: &Person) -> RoomQuote {
        RoomQuote {
            entry_id: Uuid::new_v4().to_string(),
            author_user_id: athlete.id.to_string(),
            author_display_name: "Alex Athlete".to_owned(),
            content: QUOTED.to_owned(),
            created_at: Timestamp::now().to_rfc3339(),
            transport_policy: TransportPolicy::AnyTransport,
        }
    }

    async fn recording_room() -> (Room, Arc<RecordingProvider>) {
        let model = Arc::new(RecordingProvider::answering(ANSWER));
        let adapters: Arc<dyn ChannelAdapterFactory> = Arc::new(OfflineSendAdapters::default());
        let res =
            create_test_server_resources_with_chat_provider_on_adapters(model.clone(), adapters)
                .await
                .unwrap();
        (Room::open(res).await, model)
    }

    /// The asker's words alone reach Home: never the room words their message
    /// quoted, in a row or in the model's prompt. The reply names the question
    /// it answers.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_askers_words_reach_home_and_the_reply_names_them() {
        let (room, model) = recording_room().await;
        let quote = quote_of(&room.athlete);
        let origin = room.coach_asks(Some(&quote)).await;

        let outcome = ask(&room.res, room.request(&origin, false)).await;
        assert_eq!(
            outcome,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "bug: {outcome:?}"
        );

        let home = home_of(&room.res, &room.coach, room.coach.tenant)
            .await
            .expect("bug: the asker has no Home after asking there");
        let question = private_question(&room.res, &room.coach, &home).await;
        assert_eq!(
            question.content, ASK,
            "bug: the asker's words did not travel verbatim"
        );
        let asked = asked_privately(&question).expect("the question's private ask");
        assert_eq!(
            asked.origin_message_id, origin,
            "bug: the ask names another message"
        );
        assert_eq!(
            asked.reach,
            PrivateReach::App,
            "bug: an in-app room's answer is not reached in the app"
        );

        let reply = answer_to(&room.res, &room.coach, &home, &question.id).await;
        assert_eq!(
            reply.content, ANSWER,
            "bug: the keyed reply is not the private turn's answer"
        );

        for row in rows(&room.res, &room.coach, &home).await {
            let blocks = row.content_blocks.unwrap_or_default();
            assert!(
                !row.content.contains(QUOTED)
                    && !blocks.contains(QUOTED)
                    && !blocks.contains("room_quote"),
                "bug: the room quote reached Home in a {} row: {blocks}",
                row.role
            );
        }
        let requests = model.requests_since(0);
        assert!(
            requests
                .iter()
                .any(|request| request.conversation.contains(ASK)),
            "bug: the private turn's model never read the question"
        );
        assert!(
            requests
                .iter()
                .all(|request| !request.conversation.contains(QUOTED)
                    && !request.system.contains(QUOTED)),
            "bug: the room quote reached the private turn's model"
        );
    }

    /// The coach of a one-athlete room asking about its athlete is answered in
    /// the lane they keep; without one, in Home.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_lane_when_the_coach_keeps_one_and_home_without() {
        let (room, _model) = recording_room().await;

        let first = room.coach_asks(None).await;
        let outcome = ask(&room.res, room.request(&first, true)).await;
        assert_eq!(
            outcome,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "bug: a coach with no lane is not answered in Home: {outcome:?}"
        );
        let home = home_of(&room.res, &room.coach, room.coach.tenant)
            .await
            .expect("bug: the coach with no lane has no Home");
        let in_home = private_question(&room.res, &room.coach, &home).await;
        answer_to(&room.res, &room.coach, &home, &in_home.id).await;

        let lane = room.open_lane().await;
        let second = room.coach_asks(None).await;
        let outcome = ask(&room.res, room.request(&second, true)).await;
        assert_eq!(
            outcome,
            PrivateAskOutcome::Asked(PrivatePlace::Lane),
            "bug: the coach's lane was not used: {outcome:?}"
        );
        let in_lane = private_question(&room.res, &room.coach, &lane).await;
        assert_eq!(
            asked_privately(&in_lane).map(|asked| asked.origin_message_id),
            Some(second),
            "bug: the lane holds another message's question"
        );
        answer_to(&room.res, &room.coach, &lane, &in_lane.id).await;
        let home_questions = rows(&room.res, &room.coach, &home)
            .await
            .iter()
            .filter(|row| asked_privately(row).is_some())
            .count();
        assert_eq!(
            home_questions, 1,
            "bug: the lane's question also landed in Home"
        );
    }

    /// A message is asked privately once: a repeat after its turn finished is
    /// told where it went and writes nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_repeat_after_the_turn_finished_writes_nothing() {
        let (room, model) = recording_room().await;
        let origin = room.coach_asks(None).await;
        assert_eq!(
            ask(&room.res, room.request(&origin, false)).await,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "test setup bug: the room's question was not asked in Home"
        );
        let home = home_of(&room.res, &room.coach, room.coach.tenant)
            .await
            .unwrap();
        let question = private_question(&room.res, &room.coach, &home).await;
        answer_to(&room.res, &room.coach, &home, &question.id).await;
        let held = rows(&room.res, &room.coach, &home).await.len();
        // The answered turn's own background passes (memory, judges) may still
        // be calling the model: count from once they have settled.
        let calls = settled_calls(&model).await;

        let again = ask(&room.res, room.request(&origin, false)).await;
        assert_eq!(
            again,
            PrivateAskOutcome::AlreadyAsked(PrivatePlace::Home),
            "bug: a repeat was asked again: {again:?}"
        );
        sleep(Duration::from_millis(500)).await;
        assert_eq!(
            rows(&room.res, &room.coach, &home).await.len(),
            held,
            "bug: a repeat wrote into Home"
        );
        assert_eq!(
            model.calls_so_far(),
            calls,
            "bug: a repeat ran a model turn"
        );
    }

    /// The model's call count once it has held still for a moment: the
    /// background passes an answered turn starts have finished.
    async fn settled_calls(model: &RecordingProvider) -> usize {
        let deadline = Instant::now() + PATIENCE;
        let mut seen = model.calls_so_far();
        loop {
            sleep(Duration::from_millis(250)).await;
            let now = model.calls_so_far();
            if now == seen {
                return now;
            }
            assert!(
                Instant::now() < deadline,
                "test setup bug: the answered turn's background passes never stopped calling \
                 the model ({now} calls)"
            );
            seen = now;
        }
    }

    /// The questions asked privately for `origin` in `who`'s Home; none when
    /// they have no Home.
    async fn asked_in_home(res: &ServerContext, who: &Person, origin: &str) -> Vec<MessageRecord> {
        let Some(home) = home_of(res, who, who.tenant).await else {
            return Vec::new();
        };
        rows(res, who, &home)
            .await
            .into_iter()
            .filter(|row| {
                asked_privately(row).is_some_and(|asked| asked.origin_message_id == origin)
            })
            .collect()
    }

    /// The claim a call took on asking `origin` at `at` before it stopped,
    /// never marked: it wrote no question, or wrote one and died.
    async fn unmarked_claim(room: &Room, origin: &str, at: Timestamp) {
        room.res
            .common
            .repos
            .platform_post_claims
            .claim_platform_post_once(
                room.coach.tenant,
                room.coach.id,
                PostPurpose::AnswerPrivately.as_str(),
                origin,
                at - Elapsed::minutes(1),
                at,
            )
            .await
            .unwrap()
            .expect("test setup bug: the message's claim was already held");
    }

    /// Long enough ago that a claim on asking privately taken then has
    /// lapsed.
    fn lapsed() -> Timestamp {
        Timestamp::now() - Elapsed::minutes(2)
    }

    /// The question a call asking `origin` wrote into `home` before it
    /// stopped, marked as the asker writes one.
    async fn written_by_a_stopped_call(room: &Room, home: &str, origin: &str) -> String {
        let author = room.coach.id.to_string();
        let blocks = serde_json::to_string(&[
            PersistedReplyBlock::TurnAuthor {
                user_id: author.clone(),
            },
            PersistedReplyBlock::AskedPrivately(AskedPrivately {
                origin_message_id: origin.to_owned(),
                reach: PrivateReach::App,
            }),
        ])
        .unwrap();
        room.res
            .common
            .repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id: room.coach.tenant,
                conversation_id: home,
                user_id: &author,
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

    /// A repeat is told where the question went, never where this call would
    /// ask: the coach asked with no lane, so in Home, and opened the lane
    /// after; a question asked in the lane is named there by a repeat that
    /// would ask in Home.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_repeat_names_the_place_the_question_went() {
        let (room, _model) = recording_room().await;
        let to_home = room.coach_asks(None).await;
        assert_eq!(
            ask(&room.res, room.request(&to_home, true)).await,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "test setup bug: a coach with no lane was not answered in Home"
        );
        let home = home_of(&room.res, &room.coach, room.coach.tenant)
            .await
            .unwrap();
        let in_home = private_question(&room.res, &room.coach, &home).await;
        answer_to(&room.res, &room.coach, &home, &in_home.id).await;

        let lane = room.open_lane().await;
        let again = ask(&room.res, room.request(&to_home, true)).await;
        assert_eq!(
            again,
            PrivateAskOutcome::AlreadyAsked(PrivatePlace::Home),
            "bug: a repeat named the lane opened after its question went to Home: {again:?}"
        );
        assert!(
            rows(&room.res, &room.coach, &lane)
                .await
                .iter()
                .all(|row| asked_privately(row).is_none()),
            "bug: a repeat asked the message again in the lane"
        );
        assert_eq!(
            asked_in_home(&room.res, &room.coach, &to_home).await.len(),
            1,
            "bug: a repeat asked the message again in Home"
        );

        let to_lane = room.coach_asks(None).await;
        assert_eq!(
            ask(&room.res, room.request(&to_lane, true)).await,
            PrivateAskOutcome::Asked(PrivatePlace::Lane),
            "test setup bug: the coach's lane was not used"
        );
        let again = ask(&room.res, room.request(&to_lane, false)).await;
        assert_eq!(
            again,
            PrivateAskOutcome::AlreadyAsked(PrivatePlace::Lane),
            "bug: a repeat that would ask in Home did not name the lane its question went to: \
             {again:?}"
        );
        assert!(
            asked_in_home(&room.res, &room.coach, &to_lane)
                .await
                .is_empty(),
            "bug: a repeat asked the lane's message again in Home"
        );
    }

    /// A claim whose call died before it wrote the question is never told
    /// "already asked": within its lease a repeat writes nothing and is
    /// refused; once the lease has lapsed, the message is asked, once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_claim_with_no_question_behind_it_is_asked_once_it_lapses() {
        let (room, _model) = recording_room().await;
        let held = room.coach_asks(None).await;
        unmarked_claim(&room, &held, Timestamp::now()).await;
        let within = ask(&room.res, room.request(&held, false)).await;
        assert!(
            matches!(within, PrivateAskOutcome::Refused(_)),
            "bug: a claim with no question behind it was reported as {within:?}"
        );
        assert!(
            asked_in_home(&room.res, &room.coach, &held)
                .await
                .is_empty(),
            "bug: a repeat within the claim's lease asked the message"
        );

        let abandoned = room.coach_asks(None).await;
        unmarked_claim(&room, &abandoned, lapsed()).await;
        let outcome = ask(&room.res, room.request(&abandoned, false)).await;
        assert_eq!(
            outcome,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "bug: a lapsed claim with no question behind it was not asked: {outcome:?}"
        );
        let asked = asked_in_home(&room.res, &room.coach, &abandoned).await;
        assert_eq!(
            asked.len(),
            1,
            "bug: the lapsed claim's message was not asked exactly once"
        );
        let home = home_of(&room.res, &room.coach, room.coach.tenant)
            .await
            .unwrap();
        answer_to(&room.res, &room.coach, &home, &asked[0].id).await;
    }

    /// Two calls racing on one message ask it once — a first ask, and the
    /// repeats of a lapsed claim with no question behind it: one asks, the
    /// other is told where, or that the claim is held.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_racing_calls_ask_once() {
        let (room, _model) = recording_room().await;
        let first = room.coach_asks(None).await;
        let abandoned = room.coach_asks(None).await;
        unmarked_claim(&room, &abandoned, lapsed()).await;

        for origin in [first, abandoned] {
            let racing =
                [room.request(&origin, false), room.request(&origin, false)].map(|request| {
                    let res = Arc::clone(&room.res);
                    tokio::spawn(async move { ask(&res, request).await })
                });
            let mut outcomes = Vec::new();
            for call in racing {
                outcomes.push(call.await.unwrap());
            }
            let asked = outcomes
                .iter()
                .filter(|outcome| **outcome == PrivateAskOutcome::Asked(PrivatePlace::Home))
                .count();
            assert_eq!(asked, 1, "bug: racing calls did not ask once: {outcomes:?}");
            assert!(
                outcomes.iter().all(|outcome| matches!(
                    outcome,
                    PrivateAskOutcome::Asked(PrivatePlace::Home)
                        | PrivateAskOutcome::AlreadyAsked(PrivatePlace::Home)
                        | PrivateAskOutcome::Refused(_)
                )),
                "bug: a racing call named another place: {outcomes:?}"
            );
            let questions = asked_in_home(&room.res, &room.coach, &origin).await;
            assert_eq!(
                questions.len(),
                1,
                "bug: racing calls wrote {} questions of one message",
                questions.len()
            );
        }
    }

    /// A question written by a call that stopped before it marked its claim
    /// is never asked twice: once the claim lapses, a repeat takes it over,
    /// is told it was asked, and its turn answers it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_question_whose_claim_was_never_marked_is_taken_over() {
        let (room, _model) = recording_room().await;
        let earlier = room.coach_asks(None).await;
        assert_eq!(
            ask(&room.res, room.request(&earlier, false)).await,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "test setup bug: the coach's first question was not asked in Home"
        );
        let home = home_of(&room.res, &room.coach, room.coach.tenant)
            .await
            .unwrap();
        let first = private_question(&room.res, &room.coach, &home).await;
        answer_to(&room.res, &room.coach, &home, &first.id).await;

        let origin = room.coach_asks(None).await;
        unmarked_claim(&room, &origin, lapsed()).await;
        let written = written_by_a_stopped_call(&room, &home, &origin).await;

        let again = ask(&room.res, room.request(&origin, false)).await;
        assert_eq!(
            again,
            PrivateAskOutcome::AlreadyAsked(PrivatePlace::Home),
            "bug: a question its stopped call wrote was not taken over: {again:?}"
        );
        let asked: Vec<String> = asked_in_home(&room.res, &room.coach, &origin)
            .await
            .into_iter()
            .map(|question| question.id)
            .collect();
        assert_eq!(
            asked,
            slice::from_ref(&written),
            "bug: the message was asked a second time"
        );
        let reply = answer_to(&room.res, &room.coach, &home, &written).await;
        assert_eq!(
            reply.content, ANSWER,
            "bug: the taken-over question was not answered by the asker's turn"
        );
    }

    /// An admin acting as the member asks nothing on their behalf, and takes
    /// no claim: the member's own ask afterwards goes through.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_support_session_asks_nothing() {
        let (room, _model) = recording_room().await;
        let origin = room.coach_asks(None).await;
        let grant = support_grant(&room.res, room.coach.id).await;

        let outcome = SUPPORT_SESSION
            .scope(Some(grant), ask(&room.res, room.request(&origin, false)))
            .await;
        assert!(
            matches!(outcome, PrivateAskOutcome::Refused(_)),
            "bug: a support session asked privately: {outcome:?}"
        );
        if let Some(home) = home_of(&room.res, &room.coach, room.coach.tenant).await {
            let asked = rows(&room.res, &room.coach, &home)
                .await
                .iter()
                .filter(|row| asked_privately(row).is_some())
                .count();
            assert_eq!(
                asked, 0,
                "bug: a support session wrote a question into Home"
            );
        }

        assert_eq!(
            ask(&room.res, room.request(&origin, false)).await,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "bug: the refused support session took the message's claim"
        );
    }

    /// A private turn refused by the asker's quota closes its question in
    /// Home with the failed-turn notice, and runs no model.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_spent_quota_closes_the_question_with_the_notice() {
        let (room, model) = recording_room().await;
        let counters = UsageCounterService::new(
            room.res.common.repos.usage_counters.as_ref(),
            default_admin_config(),
        );
        // The default burst lets a day reach one and a half times its cap.
        let spent = PROFESSIONAL.daily_messages * 3 / 2;
        counters
            .increment(
                &room.coach.tenant.to_string(),
                &room.coach.id.to_string(),
                "daily_messages",
                spent,
            )
            .await
            .unwrap();
        let origin = room.coach_asks(None).await;

        assert_eq!(
            ask(&room.res, room.request(&origin, false)).await,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "test setup bug: the room's question was not asked in Home"
        );
        let home = home_of(&room.res, &room.coach, room.coach.tenant)
            .await
            .unwrap();
        let notice = closing_row(&room.res, &room.coach, &home).await;
        assert_eq!(
            notice.finish_reason.as_deref(),
            Some("interrupted"),
            "bug: the refused private turn's question is not closed by the notice: {:?}",
            notice.content
        );
        assert!(
            SUPPORTED_LOCALES.iter().any(|locale| {
                room.res
                    .mcp
                    .messaging_strings_registry
                    .get(KEY_TURN_INTERRUPTED, locale)
                    == notice.content
            }),
            "bug: the closing row is not the failed-turn notice: {:?}",
            notice.content
        );
        assert!(
            model
                .requests_since(0)
                .iter()
                .all(|request| !request.conversation.contains(ASK)),
            "bug: a turn refused by its quota reached the model"
        );
    }

    /// A post landing in Home before the delivered run is never taken for the
    /// answer: the run answers the question and its reply names it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_post_landing_before_the_run_is_not_the_answer() {
        let signer = Arc::new(TestSigner::generate());
        let jwks = signer.serve_jwks().await;
        let queue = QueueStub::accepting();
        let runner =
            cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
        let model = Arc::new(RecordingProvider::answering(ANSWER));
        let res = create_test_server_resources_with_chat_provider_and_runner(model.clone(), runner)
            .await
            .unwrap();
        let room = Room::open(res).await;
        let router = MessagingRoutes::routes_with_adapters(
            Arc::clone(&room.res),
            Arc::new(OfflineSendAdapters::default()),
        );
        let origin = room.coach_asks(None).await;
        let before = queue.received().len();

        assert_eq!(
            ask(&room.res, room.request(&origin, false)).await,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "test setup bug: the room's question was not asked in Home"
        );
        let tasks = queue.received();
        assert_eq!(
            tasks.len(),
            before + 1,
            "bug: the private turn was not enqueued once"
        );
        let task = tasks.last().expect("the private turn's task");
        let home = home_of(&room.res, &room.coach, room.coach.tenant)
            .await
            .unwrap();
        let question = private_question(&room.res, &room.coach, &home).await;

        // A routine's post lands after the question, before any run.
        let coach_id = room.coach.id.to_string();
        room.res
            .common
            .repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id: room.coach.tenant,
                conversation_id: &home,
                user_id: &coach_id,
                role: "assistant",
                content: "Your morning brief: two athletes rode yesterday.",
                token_count: None,
                finish_reason: Some("stop"),
                prompt_tokens: None,
                model: Some("mock-model"),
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

        let token = signer.mint(&GoogleClaims::cloud_tasks(TARGET, SERVICE_ACCOUNT));
        let response = AxumTestRequest::post(&format!("/internal/turns/{}/run", task.turn_id()))
            .header("content-type", "application/json")
            .header("authorization", &format!("Bearer {token}"))
            .json(&task.delivery_body())
            .send(router)
            .await;
        assert_eq!(response.status_code(), 200, "the delivery runs the turn");
        let reply = answer_to(&room.res, &room.coach, &home, &question.id).await;
        assert_eq!(
            reply.content, ANSWER,
            "bug: the post that landed first was taken for the answer and the turn never ran"
        );
    }

    /// The bot's tenant a messaging group chat lives under, with its channel
    /// config, and the asker's own copy of the chat there with the session
    /// that writes into it.
    struct GroupChat {
        bot_tenant: TenantId,
        conversation: String,
        session: String,
    }

    impl GroupChat {
        async fn bound(
            res: &Arc<ServerContext>,
            asker: &Person,
            channel: &str,
            (room_chat, sender): (&str, &str),
        ) -> Self {
            let tag = Uuid::new_v4().simple().to_string();
            let bot = person(res, &format!("bot-{tag}@ask.example.com"), "Bot Owner").await;
            let messaging = res.common.repos.messaging.as_ref();
            let slack = channel == "slack";
            messaging
                .upsert_channel_config(&UpsertChannelConfigParams {
                    id: &Uuid::new_v4().to_string(),
                    tenant_id: bot.tenant,
                    channel_type: channel,
                    api_key: slack.then_some("xoxb-answer-privately"),
                    api_secret: None,
                    webhook_secret: Some("answer-privately-secret"),
                    verify_token: None,
                    account_id: None,
                    phone_number: None,
                    bot_token: (!slack).then_some("12345:ANSWER_PRIVATELY_BOT"),
                    is_active: true,
                })
                .await
                .unwrap();
            let conversation = res
                .common
                .repos
                .chat
                .create_conversation(
                    &asker.id.to_string(),
                    bot.tenant,
                    "Sunday Riders chat",
                    "mock-model",
                    None,
                    None,
                )
                .await
                .unwrap()
                .id;
            let session = Uuid::new_v4().to_string();
            messaging
                .create_session(&CreateSessionParams {
                    id: &session,
                    user_id: &asker.id.to_string(),
                    tenant_id: bot.tenant,
                    channel_type: channel,
                    channel_user_id: sender,
                    channel_conversation_id: Some(room_chat),
                    pierre_conversation_id: Some(&conversation),
                })
                .await
                .unwrap();
            messaging
                .record_session_chat(bot.tenant, &session, false)
                .await
                .unwrap();
            Self {
                bot_tenant: bot.tenant,
                conversation,
                session,
            }
        }

        async fn asks(&self, res: &ServerContext, asker: &Person) -> AskPrivately {
            let origin = sent(res, asker, (&self.conversation, self.bot_tenant), None).await;
            AskPrivately {
                asker: asker.id,
                asker_tenant: asker.tenant,
                origin_message_id: origin,
                origin_conversation_id: self.conversation.clone(),
                origin_conversation_tenant: self.bot_tenant,
                to_lane: false,
            }
        }

        /// The bodies the session's ledger holds for what was sent out.
        async fn ledgered(&self, res: &ServerContext) -> Vec<String> {
            res.common
                .repos
                .messaging
                .get_session_messages(&self.session, self.bot_tenant, 50, 0)
                .await
                .unwrap()
                .into_iter()
                .filter(|row| row["direction"] == "outbound")
                .filter_map(|row| row["content_body"].as_str().map(str::to_owned))
                .collect()
        }
    }

    /// The fallback line, set in every locale as the catalogue will hold it.
    fn with_app_fallback(res: &ServerContext) {
        for locale in SUPPORTED_LOCALES {
            res.mcp.messaging_strings_registry.update(
                KEY_PRIVATELY_APP_FALLBACK,
                locale,
                APP_FALLBACK.to_owned(),
                "answer-privately-test".to_owned(),
            );
        }
    }

    fn body(message: &OutgoingMessage) -> String {
        match &message.content {
            MessageContent::Text { body } => body.clone(),
            other => format!("{other:?}"),
        }
    }

    /// Until `wanted` holds of what the adapters sent, or the patience runs
    /// out.
    async fn egress_until(
        adapters: &OfflineSendAdapters,
        wanted: impl Fn(&[Egress]) -> bool,
    ) -> Vec<Egress> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let egress = adapters.egress();
            if wanted(&egress) || Instant::now() >= deadline {
                return egress;
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Asked from a bound group chat, the question lands in the asker's Home
    /// under their own tenant, and the answer is sent to their own id on the
    /// chat, never to the room, which hears nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_group_chat_answer_reaches_the_asker_alone() {
        let model = Arc::new(RecordingProvider::answering(ANSWER));
        let adapters = Arc::new(OfflineSendAdapters::default());
        let res =
            create_test_server_resources_with_chat_provider_on_adapters(model, adapters.clone())
                .await
                .unwrap();
        install_private_asker(&res);
        with_app_fallback(&res);
        let asker = person(
            &res,
            &format!("rider-{}@ask.example.com", Uuid::new_v4().simple()),
            "Riley Rider",
        )
        .await;
        let chat = GroupChat::bound(&res, &asker, "telegram", (ROOM_CHAT, ASKER_ON_CHAT)).await;

        let request = chat.asks(&res, &asker).await;
        assert_eq!(
            ask(&res, request).await,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "test setup bug: the group chat's question was not asked in Home"
        );
        let home = home_of(&res, &asker, asker.tenant)
            .await
            .expect("bug: the question did not land in the asker's Home under their own tenant");
        let question = private_question(&res, &asker, &home).await;
        assert_eq!(
            asked_privately(&question).map(|asked| asked.reach),
            Some(PrivateReach::Chat {
                channel: "telegram".to_owned(),
                channel_tenant_id: chat.bot_tenant.to_string(),
                room_chat_id: ROOM_CHAT.to_owned(),
                sender_channel_id: ASKER_ON_CHAT.to_owned(),
                thread_id: None,
            }),
            "bug: the question does not carry the chat it was asked from"
        );
        assert!(
            home_of(&res, &asker, chat.bot_tenant).await.is_none(),
            "bug: a Home was opened under the bot's tenant"
        );
        answer_to(&res, &asker, &home, &question.id).await;

        let egress = egress_until(&adapters, |egress| !egress.is_empty()).await;
        let sends = adapters.sends();
        assert_eq!(
            sends.len(),
            1,
            "bug: the answer was not sent once: {egress:?}"
        );
        assert_eq!(
            sends[0].recipient_id, ASKER_ON_CHAT,
            "bug: the answer was addressed to {} instead of the asker",
            sends[0].recipient_id
        );
        assert!(
            body(&sends[0]).contains(ANSWER),
            "bug: what was sent is not the answer: {}",
            body(&sends[0])
        );
        assert!(
            sends.iter().all(|send| send.recipient_id != ROOM_CHAT),
            "bug: something was sent to the room"
        );
    }

    /// A private reply the channel refuses is never queued for a retry, whose
    /// re-send is addressed to the room: the answer is in the app, and the
    /// room is told so.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_private_reply_is_never_queued() {
        let model = Arc::new(RecordingProvider::answering(ANSWER));
        let adapters = Arc::new(OfflineSendAdapters::refusing_sends());
        let res = create_test_server_resources_with_chat_provider_on_adapters(model, adapters)
            .await
            .unwrap();
        install_private_asker(&res);
        with_app_fallback(&res);
        let asker = person(
            &res,
            &format!("rider-{}@ask.example.com", Uuid::new_v4().simple()),
            "Riley Rider",
        )
        .await;
        let chat = GroupChat::bound(&res, &asker, "telegram", (ROOM_CHAT, ASKER_ON_CHAT)).await;

        let request = chat.asks(&res, &asker).await;
        assert_eq!(
            ask(&res, request).await,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "test setup bug: the group chat's question was not asked in Home"
        );
        let home = home_of(&res, &asker, asker.tenant).await.unwrap();
        let question = private_question(&res, &asker, &home).await;
        answer_to(&res, &asker, &home, &question.id).await;

        let deadline = Instant::now() + PATIENCE;
        let ledgered = loop {
            let ledgered = chat.ledgered(&res).await;
            if ledgered.iter().any(|body| body == APP_FALLBACK) || Instant::now() >= deadline {
                break ledgered;
            }
            sleep(Duration::from_millis(50)).await;
        };
        assert!(
            ledgered.iter().any(|body| body.contains(ANSWER)),
            "bug: the refused private reply left no ledger row: {ledgered:?}"
        );
        assert!(
            ledgered.iter().any(|body| body == APP_FALLBACK),
            "bug: the room was not told the answer is in the app: {ledgered:?}"
        );
        let queued = res
            .common
            .repos
            .messaging
            .claim_due_outbound(50, 60_000)
            .await
            .unwrap();
        assert_eq!(
            queued.len(),
            0,
            "bug: a refused private part was queued for a retry: {queued:?}"
        );
    }

    /// Reads the asker's activities once, then answers: the reply is drawn
    /// from what the read served.
    struct ReadsThenAnswers {
        read: Mutex<bool>,
    }

    #[async_trait]
    impl LlmProvider for ReadsThenAnswers {
        fn name(&self) -> &'static str {
            "reads_then_answers"
        }
        fn display_name(&self) -> &'static str {
            "Scripted mock (answer privately)"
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

        async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, AppError> {
            let first = !mem::replace(&mut *self.read.lock().unwrap(), true);
            let tool_calls = first.then(|| {
                vec![ToolCallRequest {
                    id: "call-1".to_owned(),
                    function_name: "get_activities".to_owned(),
                    arguments: json!({ "limit": 10, "mode": "summary" }),
                }]
            });
            Ok(ChatResponse {
                replay_blocks: None,
                content: if first {
                    String::new()
                } else {
                    ANSWER.to_owned()
                },
                model: "mock-model".to_owned(),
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

    /// `who`'s week: a long ride their Strava holds, recorded by Garmin, under
    /// their Garmin AI consent, so a turn reading it is drawn from data
    /// Garmin keeps to Dravr's members.
    async fn garmin_recorded_ride(res: &ServerContext, who: &Person) {
        let repos = &res.common.repos;
        give_garmin_ai_consent(repos, who.id, who.tenant).await;
        repos
            .provider_connections
            .register_connection(who.id, who.tenant, "strava", &ConnectionType::OAuth, None)
            .await
            .unwrap();
        let ride = ActivityBuilder::new(
            "strava-ride-ask".to_owned(),
            "Long ride".to_owned(),
            SportType::Ride,
            Timestamp::now() - Elapsed::days(2),
            7_200,
            "strava".to_owned(),
        )
        .distance_meters(80_000.0)
        .source_opt(Some("garmin".to_owned()))
        .build();
        repos
            .activity_cache
            .upsert_activities(who.id, &who.tenant, "strava", &[ride])
            .await
            .unwrap();
        // Elected last and with no session, so the live read falls back to
        // the Strava cache, as for an athlete whose other provider lapsed.
        repos
            .provider_connections
            .register_connection(who.id, who.tenant, "garmin", &ConnectionType::OAuth, None)
            .await
            .unwrap();
    }

    /// On Slack, whose private reply is an ephemeral read in the room's
    /// channel, an answer drawn from Garmin data stays in the app, and the
    /// room is told the answer is there.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_members_only_answer_never_becomes_a_slack_ephemeral() {
        let model = Arc::new(ReadsThenAnswers {
            read: Mutex::new(false),
        });
        let adapters = Arc::new(OfflineSendAdapters::default());
        let res =
            create_test_server_resources_with_chat_provider_on_adapters(model, adapters.clone())
                .await
                .unwrap();
        install_private_asker(&res);
        with_app_fallback(&res);
        let asker = person(
            &res,
            &format!("rider-{}@ask.example.com", Uuid::new_v4().simple()),
            "Riley Rider",
        )
        .await;
        garmin_recorded_ride(&res, &asker).await;
        let chat = GroupChat::bound(&res, &asker, "slack", (SLACK_ROOM, SLACK_ASKER)).await;

        let request = chat.asks(&res, &asker).await;
        assert_eq!(
            ask(&res, request).await,
            PrivateAskOutcome::Asked(PrivatePlace::Home),
            "test setup bug: the group chat's question was not asked in Home"
        );
        let home = home_of(&res, &asker, asker.tenant).await.unwrap();
        let question = private_question(&res, &asker, &home).await;
        let reply = answer_to(&res, &asker, &home, &question.id).await;
        assert!(
            reply
                .ai_consent_sources
                .iter()
                .any(|source| source == "garmin"),
            "test setup bug: the private turn's reply was drawn from no Garmin data: {:?}",
            reply.ai_consent_sources
        );

        let egress = egress_until(&adapters, |egress| {
            egress
                .iter()
                .any(|call| matches!(call, Egress::Send(message) if body(message) == APP_FALLBACK))
        })
        .await;
        assert_eq!(
            adapters.private_replies().len(),
            0,
            "bug: a members-only answer was sent as a Slack ephemeral: {egress:?}"
        );
        let sends = adapters.sends();
        assert_eq!(
            sends.len(),
            1,
            "bug: the room did not hear one line: {egress:?}"
        );
        assert_eq!(
            sends[0].recipient_id, SLACK_ROOM,
            "bug: the line did not go to the room"
        );
        assert_eq!(
            body(&sends[0]),
            APP_FALLBACK,
            "bug: the room heard more than where the answer is"
        );
    }
}
