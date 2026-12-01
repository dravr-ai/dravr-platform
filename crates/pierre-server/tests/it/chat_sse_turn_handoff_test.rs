// ABOUTME: An in-app SSE turn whose athlete hangs up is handed to Cloud Tasks and answered once, inside a request
// ABOUTME: Drives the real chat and turn-run routes against a stub queue and a test signer that plays Google
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The in-app turn that outlives its stream (carnet#1352).
//!
//! Under Cloud Run's `cpu_idle`, a turn left running after its client hung up
//! runs on an instance with no request in flight: throttled, and lost if the
//! instance is reaped. On the Cloud Tasks runner the athlete's turn is
//! recorded and claimed inside the live request, a watch is queued while the
//! stream is live, and a hang-up before the reply is committed hands the turn
//! to `/internal/turns/{id}/run`. This suite pins that the hand-off answers the
//! athlete exactly once, from the question the first run stored; that a run
//! which already sent a write is never run again; that a turn which is not
//! recorded runs to its end whoever hangs up, as it always has; that the
//! drain hands a recorded turn back, and closes it at its attempt cap; and
//! that a turn left behind an older one ends its stream on `queued`, not on a
//! failure that invites a resend.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

#[cfg(feature = "client-messaging")]
mod handed_off {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::response::Response;
    use axum::Router;
    use dravr_tronc::dates::Timestamp;
    use futures_util::stream;
    use pierre_contremaitre::messaging_strings::{
        DEFAULT_LOCALE, KEY_TURN_INTERRUPTED, KEY_TURN_QUEUED,
    };
    use pierre_core::errors::AppError;
    use pierre_core::llm::{
        ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk,
    };
    use pierre_core::models::{AddMessageParams, TenantId, User, SUPPORTED_LOCALES};
    use pierre_core::transport::TransportPolicy;
    use pierre_database::database::MessageRecord;
    use pierre_database::repositories::{
        ResumableTurnClaim, ResumableTurnRepository, ResumableTurnRow, TurnLease,
    };
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::chat::ChatRoutes;
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use pierre_mcp_server::services::turn_lease::MAX_TURN_ATTEMPTS;
    use pierre_services::channel_adapters::ChannelAdapterFactory;
    use pierre_test_support::delegation::create_group_agent;
    use pierre_tool_runtime::guardian::TurnKey;
    use pierre_tool_runtime::runtime::ToolRuntime;
    use serde_json::{json, Value};
    use tokio::time::{sleep, timeout, Instant};
    use tower::ServiceExt;
    use uuid::Uuid;

    use crate::common::{
        create_test_server_resources_with_chat_provider_and_runner, create_test_tenant,
    };
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::helpers::cloud_tasks_stub::{
        cloud_tasks_turn_runner, QueueStub, ReceivedTask, SERVICE_ACCOUNT, TARGET,
    };
    use crate::helpers::google_token::{GoogleClaims, TestSigner};
    use crate::helpers::impersonation::impersonation_of;
    use crate::helpers::offline_channel::OfflineSendAdapters;

    const QUESTION: &str = "combien de watts sur ma dernière sortie ?";
    const ANSWER: &str = "Ta dernière sortie: 212 W de moyenne, une belle régularité.";

    /// A provider that holds every call until the test opens its gate, then
    /// answers: a turn whose athlete hung up can be cut while it waits, or
    /// carried to its end once the gate opens.
    struct GatedProvider {
        open: AtomicBool,
        calls: AtomicUsize,
    }

    impl GatedProvider {
        fn closed() -> Self {
            Self {
                open: AtomicBool::new(false),
                calls: AtomicUsize::new(0),
            }
        }

        fn release(&self) {
            self.open.store(true, Ordering::SeqCst);
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        async fn pass(&self) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            while !self.open.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(20)).await;
            }
        }
    }

    #[async_trait]
    impl LlmProvider for GatedProvider {
        fn name(&self) -> &'static str {
            "gated_mock"
        }
        fn display_name(&self) -> &'static str {
            "Gated Mock LLM (turn hand-off e2e)"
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

        async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, AppError> {
            self.pass().await;
            Ok(ChatResponse {
                replay_blocks: None,
                content: ANSWER.to_owned(),
                model: "mock-model".to_owned(),
                usage: None,
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls: None,
            })
        }

        async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
            self.pass().await;
            let chunk = StreamChunk {
                delta: ANSWER.to_owned(),
                is_final: true,
                finish_reason: Some("stop".to_owned()),
            };
            Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// One instance on the Cloud Tasks runner, one athlete, one thread.
    struct Instance {
        resources: Arc<ServerContext>,
        chat: Router,
        internal: Router,
        queue: Arc<QueueStub>,
        signer: TestSigner,
        provider: Arc<GatedProvider>,
        user: User,
        token: String,
        conversation_id: String,
    }

    impl Instance {
        async fn boot(email: &str) -> Self {
            Self::boot_bound(email, false).await
        }

        /// Boot, with the thread bound to an agent of the athlete's own when
        /// `agent` is set.
        async fn boot_bound(email: &str, agent: bool) -> Self {
            Self::boot_on(email, agent, QueueStub::accepting()).await
        }

        /// [`Self::boot_bound`] on the Cloud Tasks runner whose queue is
        /// `queue`.
        async fn boot_on(email: &str, agent: bool, queue: Arc<QueueStub>) -> Self {
            let signer = TestSigner::generate();
            let jwks = signer.serve_jwks().await;
            let runner =
                cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
            let provider = Arc::new(GatedProvider::closed());
            let resources = create_test_server_resources_with_chat_provider_and_runner(
                Arc::<GatedProvider>::clone(&provider),
                runner,
            )
            .await
            .unwrap();
            let (user, token) = create_test_tenant(&resources, email).await.unwrap();
            let chat = ChatRoutes::routes(Arc::clone(&resources));
            let adapters: Arc<dyn ChannelAdapterFactory> = Arc::new(OfflineSendAdapters::default());
            let internal = MessagingRoutes::routes_with_adapters(Arc::clone(&resources), adapters);
            let mut request = json!({"title": "hang-up", "model": "gemini-1.5-flash"});
            if agent {
                let tenant = first_tenant(&resources, &user).await;
                let agent_id = create_group_agent(&resources.common.repos, user.id, tenant)
                    .await
                    .unwrap();
                request["agent_id"] = Value::String(agent_id);
                // The thread is opened to ask into at once, as the mobile
                // composer opens one: the agent posts no welcome, so the
                // thread holds only the turn's own rows.
                request["athlete_speaks_first"] = Value::Bool(true);
            }
            let created = AxumTestRequest::post("/api/chat/conversations")
                .header("authorization", &format!("Bearer {token}"))
                .json(&request)
                .send(chat.clone())
                .await;
            assert_eq!(
                created.status_code(),
                StatusCode::CREATED,
                "the test conversation is created"
            );
            let conversation: Value = created.json();
            let conversation_id = conversation["id"].as_str().unwrap().to_owned();
            Self {
                resources,
                chat,
                internal,
                queue,
                signer,
                provider,
                user,
                token,
                conversation_id,
            }
        }

        fn bearer(&self) -> String {
            format!("Bearer {}", self.token)
        }

        /// Open the SSE turn with `authorization` and hold it until the turn
        /// reaches the model.
        async fn ask_and_hold(&self, authorization: &str) -> Response {
            let request = Request::post(format!(
                "/api/chat/conversations/{}/messages",
                self.conversation_id
            ))
            .header("authorization", authorization)
            .header("accept", "text/event-stream")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "content": QUESTION }).to_string()))
            .unwrap();
            let stream = self.chat.clone().oneshot(request).await.unwrap();
            assert_eq!(stream.status(), StatusCode::OK, "the stream opened");
            let deadline = Instant::now() + Duration::from_secs(20);
            while self.provider.calls() == 0 {
                assert!(
                    Instant::now() < deadline,
                    "the turn never reached the model"
                );
                sleep(Duration::from_millis(20)).await;
            }
            stream
        }

        /// Ask over SSE with `authorization`, hold the stream until the turn
        /// reaches the model, then hang up.
        async fn ask_and_hang_up(&self, authorization: &str) {
            let stream = self.ask_and_hold(authorization).await;
            // The athlete backgrounds the app: the body is dropped unread.
            drop(stream);
        }

        /// Ask over SSE and read the whole stream.
        async fn ask_to_the_end(&self) -> String {
            AxumTestRequest::post(&format!(
                "/api/chat/conversations/{}/messages",
                self.conversation_id
            ))
            .header("authorization", &self.bearer())
            .header("accept", "text/event-stream")
            .json(&json!({ "content": QUESTION }))
            .send(self.chat.clone())
            .await
            .body_text()
        }

        /// Every task queued so far, once at least `count` have landed.
        async fn tasks(&self, count: usize) -> Vec<ReceivedTask> {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let received = self.queue.received();
                if received.len() >= count || Instant::now() >= deadline {
                    return received;
                }
                sleep(Duration::from_millis(20)).await;
            }
        }

        /// The watch queued for the thread's turn.
        async fn watch(&self) -> ReceivedTask {
            let tasks = self.tasks(1).await;
            tasks
                .into_iter()
                .find(|t| t.name().ends_with("-w"))
                .expect("a watch task")
        }

        /// The hand-off queued under the next sequence.
        async fn hand_off(&self) -> ReceivedTask {
            let tasks = self.tasks(2).await;
            let names: Vec<String> = tasks.iter().map(|t| t.name().to_owned()).collect();
            tasks
                .into_iter()
                .find(|t| t.name().ends_with("-e1"))
                .unwrap_or_else(|| panic!("a hand-off under the next sequence: {names:?}"))
        }

        fn token_for_queue(&self) -> String {
            self.signer
                .mint(&GoogleClaims::cloud_tasks(TARGET, SERVICE_ACCOUNT))
        }

        async fn deliver(&self, task: &ReceivedTask) -> (StatusCode, Value) {
            let response =
                AxumTestRequest::post(&format!("/internal/turns/{}/run", task.turn_id()))
                    .header("content-type", "application/json")
                    .header(
                        "authorization",
                        &format!("Bearer {}", self.token_for_queue()),
                    )
                    .json(&task.delivery_body())
                    .send(self.internal.clone())
                    .await;
            let status = response.status_code();
            (status, response.json())
        }

        async fn messages(&self) -> Vec<MessageRecord> {
            self.resources
                .common
                .repos
                .chat
                .get_messages(
                    &self.conversation_id,
                    &self.user.id.to_string(),
                    self.tenant().await,
                )
                .await
                .unwrap()
        }

        async fn tenant(&self) -> TenantId {
            first_tenant(&self.resources, &self.user).await
        }

        /// The thread's recorded turn, read without taking it.
        async fn row(&self) -> ResumableTurnRow {
            let far = Timestamp::now().epoch_millis() + 3_600_000;
            let claim = ResumableTurnClaim {
                lease: TurnLease {
                    leased_by: "probe",
                    now_ms: far,
                    lease_until_ms: far,
                    max_attempts: MAX_TURN_ATTEMPTS,
                },
                queued_older_than_ms: far,
                limit: 50,
            };
            self.repo()
                .list_stale_resumable_turns(&claim)
                .await
                .unwrap()
                .into_iter()
                .find(|row| row.conversation == self.conversation_id)
                .expect("the thread's turn is on file")
        }

        fn repo(&self) -> &dyn ResumableTurnRepository {
            self.resources.common.repos.resumable_turns.as_ref()
        }

        async fn settled(&self) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !self.resources.common.turns.is_empty() {
                assert!(Instant::now() < deadline, "the turn never settled");
                sleep(Duration::from_millis(20)).await;
            }
        }

        fn notice(&self) -> String {
            self.resources
                .mcp
                .messaging_strings_registry
                .get(KEY_TURN_INTERRUPTED, DEFAULT_LOCALE)
        }

        /// Set the queued turn's sentence to `text` in every locale.
        fn queued_sentence(&self, text: &str) {
            for locale in SUPPORTED_LOCALES {
                self.resources.mcp.messaging_strings_registry.update(
                    KEY_TURN_QUEUED,
                    locale,
                    text.to_owned(),
                    format!("test-{}", text.len()),
                );
            }
        }

        /// SIGTERM, as the tracker sees it: a short grace, then the signal.
        async fn drain(&self) {
            self.resources
                .common
                .turns
                .drain(Duration::from_millis(200), Duration::from_secs(10))
                .await;
        }
    }

    async fn first_tenant(resources: &ServerContext, user: &User) -> TenantId {
        resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()[0]
            .id
    }

    fn turns(messages: &[MessageRecord]) -> Vec<(&str, &str)> {
        messages
            .iter()
            .map(|m| (m.role.as_str(), m.content.as_str()))
            .collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_whose_athlete_hung_up_is_answered_once_by_its_delivery() {
        let instance = Instance::boot("sse-hang-up@example.com").await;

        instance.ask_and_hang_up(&instance.bearer()).await;
        instance.settled().await;

        // The watch queued while the stream was live, and the hand-off queued
        // when it was cut: both name the turn's row.
        let tasks = instance.tasks(2).await;
        let names: Vec<&str> = tasks.iter().map(ReceivedTask::name).collect();
        assert_eq!(tasks.len(), 2, "a watch and a hand-off: {names:?}");
        let watch = instance.watch().await;
        let hand_off = instance.hand_off().await;
        assert_eq!(watch.turn_id(), hand_off.turn_id(), "one row");
        assert_eq!(
            watch.delivery_body()["watch"],
            true,
            "the watch delivery is marked as a watch"
        );
        assert!(
            watch.body["task"]["scheduleTime"].is_string(),
            "the watch is due once the lease could have lapsed"
        );
        assert_eq!(
            hand_off.delivery_body()["watch"],
            false,
            "the hand-off delivery is not a watch"
        );

        // The cut run left the question on file and no reply.
        assert_eq!(
            turns(&instance.messages().await),
            vec![("user", QUESTION)],
            "the cut run stored the question and no reply"
        );

        // The delivery runs the turn inside its request.
        instance.provider.release();
        let (status, body) = instance.deliver(&hand_off).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "finished",
            "the hand-off delivery runs the turn to its end"
        );
        assert_eq!(
            turns(&instance.messages().await),
            vec![("user", QUESTION), ("assistant", ANSWER)],
            "answered once, from the question the first run stored"
        );

        // The watch lands later and finds nothing left to do.
        let (status, body) = instance.deliver(&watch).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "finished",
            "the late watch finds the turn already finished"
        );
        assert_eq!(instance.messages().await.len(), 2, "no second answer");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_watch_while_the_stream_is_live_is_answered_at_once() {
        let instance = Instance::boot("sse-watch-live@example.com").await;
        let stream = instance.ask_and_hold(&instance.bearer()).await;
        let watch = instance.watch().await;

        let started = Instant::now();
        let (status, body) = instance.deliver(&watch).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(
            body["status"], "blocked",
            "a watch is refused while the live run holds the row"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a watch never waits in the request while the live run holds the row"
        );
        drop(stream);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_hang_up_after_a_write_was_sent_is_closed_and_never_run_again() {
        let instance = Instance::boot("sse-wrote@example.com").await;
        let stream = instance.ask_and_hold(&instance.bearer()).await;
        // The run sends a call that may change the athlete's data to the
        // dispatch gate, as a plan save does, before the athlete hangs up.
        let row = instance.row().await;
        instance
            .resources
            .guardian_turns()
            .record_write_attempt(&TurnKey::new(
                Some(instance.tenant().await.as_uuid()),
                row.turn_id.clone(),
            ));
        drop(stream);
        instance.settled().await;

        let names: Vec<String> = instance
            .queue
            .received()
            .iter()
            .map(|t| t.name().to_owned())
            .collect();
        assert!(
            names.iter().all(|name| !name.ends_with("-e1")),
            "bug: a run that sent a write is handed off, so its delivery makes the call twice: {names:?}"
        );
        let notice = instance.notice();
        assert_eq!(
            turns(&instance.messages().await),
            vec![("user", QUESTION), ("assistant", notice.as_str())],
            "the cut turn is closed with the interrupted notice"
        );

        // Its watch finds the row gone and runs nothing.
        instance.provider.release();
        let watch = instance.watch().await;
        let (status, body) = instance.deliver(&watch).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "finished",
            "the watch finds the closed row gone"
        );
        assert_eq!(instance.provider.calls(), 1, "the turn never ran again");
        assert_eq!(
            instance.messages().await.len(),
            2,
            "the cut turn holds only the question and its notice"
        );
    }

    /// The run that sent the write stalled or died on another instance, so
    /// this process never saw it: the mark the dispatch gate left on the row
    /// is all the delivery has, and it must be enough.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivery_never_reruns_a_turn_whose_row_says_it_wrote() {
        let instance = Instance::boot("sse-wrote-elsewhere@example.com").await;
        instance.ask_and_hang_up(&instance.bearer()).await;
        instance.settled().await;
        let hand_off = instance.hand_off().await;
        let row = instance.row().await;
        assert_eq!(
            row.write_dispatched_at_ms, None,
            "the cut run wrote nothing"
        );
        assert!(
            instance
                .repo()
                .mark_resumable_turn_wrote(
                    instance.tenant().await,
                    &row.turn_id,
                    Timestamp::now().epoch_millis()
                )
                .await
                .unwrap(),
            "the dispatch gate's write mark lands on the row"
        );

        instance.provider.release();
        let (status, body) = instance.deliver(&hand_off).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "finished",
            "the delivery closes the turn instead of running it"
        );
        assert_eq!(
            instance.provider.calls(),
            1,
            "bug: a turn whose row says it sent a write ran again, so the call is made twice"
        );
        let notice = instance.notice();
        assert_eq!(
            turns(&instance.messages().await),
            vec![("user", QUESTION), ("assistant", notice.as_str())],
            "the turn is closed with the interrupted notice"
        );
        let watch = instance.watch().await;
        let (status, body) = instance.deliver(&watch).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "finished", "the row went with the close");
        assert_eq!(
            instance.provider.calls(),
            1,
            "the watch never runs the turn again"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unrecorded_turn_runs_to_its_end_whoever_hangs_up() {
        let instance = Instance::boot("sse-unrecorded@example.com").await;
        // An admin's support session is never recorded, so its turn keeps the
        // behaviour every unrecorded turn has: the tracker carries it to its
        // end after the stream is gone.
        let impersonating = impersonation_of(&instance.resources, &instance.bearer()).await;

        instance.ask_and_hang_up(&impersonating).await;
        instance.provider.release();
        instance.settled().await;

        assert!(
            instance.queue.received().is_empty(),
            "nothing is recorded, watched or handed off"
        );
        assert_eq!(
            turns(&instance.messages().await),
            vec![("user", QUESTION), ("assistant", ANSWER)],
            "bug: a hang-up cut a turn that is not recorded, so nothing will ever answer it"
        );
    }

    /// A turn whose reply is on file when the athlete hangs up is never
    /// handed off, and its watch answers nothing more. The hang-up landing
    /// between the commit and the stored reply cannot be timed from here:
    /// the model's last answer precedes the commit, and nothing a test
    /// stands in runs after it. That window is pinned on the loop itself, by
    /// `send_message`'s `a_hang_up_after_the_commit_lets_the_reply_land`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hang_up_after_the_reply_is_committed_lets_it_land_once() {
        let instance = Instance::boot("sse-committed@example.com").await;
        instance.provider.release();
        let stream = instance.ask_and_hold(&instance.bearer()).await;
        let deadline = Instant::now() + Duration::from_secs(20);
        while instance.messages().await.len() < 2 {
            assert!(Instant::now() < deadline, "the reply never landed");
            sleep(Duration::from_millis(20)).await;
        }
        drop(stream);
        instance.settled().await;

        let watch = instance.watch().await;
        let (status, body) = instance.deliver(&watch).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "finished",
            "the watch finds the committed turn finished"
        );
        assert_eq!(
            turns(&instance.messages().await),
            vec![("user", QUESTION), ("assistant", ANSWER)],
            "the stored reply is the only one"
        );
        assert!(
            instance
                .queue
                .received()
                .iter()
                .all(|t| !t.name().ends_with("-e1")),
            "a committed turn is never handed off"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_drain_hands_a_live_recorded_turn_to_its_delivery() {
        let instance = Instance::boot("sse-drained@example.com").await;
        let stream = instance.ask_and_hold(&instance.bearer()).await;
        instance.drain().await;
        drop(stream);

        let hand_off = instance.hand_off().await;
        assert_eq!(
            hand_off.delivery_body()["watch"],
            false,
            "a drained turn is handed off, not watched"
        );
        assert_eq!(
            turns(&instance.messages().await),
            vec![("user", QUESTION)],
            "a turn with an attempt left is handed back, not closed"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivery_drained_at_its_attempt_cap_closes_the_turn() {
        let instance = Arc::new(Instance::boot("sse-drained-cap@example.com").await);
        instance.ask_and_hang_up(&instance.bearer()).await;
        instance.settled().await;
        let hand_off = instance.hand_off().await;

        // The delivery is the turn's last attempt; the drain cuts it too.
        let delivering = {
            let instance = Arc::clone(&instance);
            tokio::spawn(async move { instance.deliver(&hand_off).await })
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while instance.provider.calls() < 2 {
            assert!(
                Instant::now() < deadline,
                "the delivery never reached the model"
            );
            sleep(Duration::from_millis(20)).await;
        }
        instance.drain().await;
        let (status, body) = delivering.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "finished",
            "the drained last attempt finishes its row"
        );
        let notice = instance.notice();
        assert_eq!(
            turns(&instance.messages().await),
            vec![("user", QUESTION), ("assistant", notice.as_str())],
            "a turn out of attempts is closed with the interrupted notice"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivery_whose_conversation_is_gone_finishes_its_row() {
        let instance = Instance::boot("sse-gone@example.com").await;
        instance.ask_and_hang_up(&instance.bearer()).await;
        instance.settled().await;
        let hand_off = instance.hand_off().await;
        assert!(
            instance
                .resources
                .common
                .repos
                .chat
                .delete_conversation(
                    &instance.conversation_id,
                    &instance.user.id.to_string(),
                    instance.tenant().await,
                )
                .await
                .unwrap(),
            "the thread is deleted before its delivery runs"
        );

        instance.provider.release();
        let (status, body) = instance.deliver(&hand_off).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "unrunnable",
            "a delivery for a deleted thread marks its row unrunnable"
        );
        // The row went with it: the watch finds nothing left.
        let watch = instance.watch().await;
        let (status, body) = instance.deliver(&watch).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "finished",
            "the watch finds the unrunnable row already gone"
        );
        assert_eq!(
            instance.provider.calls(),
            1,
            "nothing ran for a thread that is gone"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivery_that_finds_the_answer_on_file_queues_its_unseen_check() {
        let instance = Instance::boot_bound("sse-answered@example.com", true).await;
        instance.ask_and_hang_up(&instance.bearer()).await;
        instance.settled().await;
        let hand_off = instance.hand_off().await;

        // The run that was handed off stored its answer after all, then died
        // before it queued the unseen-reply check.
        let tenant = instance.tenant().await;
        let user_id = instance.user.id.to_string();
        let stored = instance
            .resources
            .common
            .repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id: tenant,
                conversation_id: &instance.conversation_id,
                user_id: &user_id,
                role: "assistant",
                content: ANSWER,
                token_count: None,
                finish_reason: Some("stop"),
                prompt_tokens: None,
                model: Some("mock-model"),
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: Some("web"),
                about_user_id: None,
                turn_attempted_write: None,
                ai_consent_sources: &[],
            })
            .await
            .unwrap();

        instance.provider.release();
        let (status, body) = instance.deliver(&hand_off).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "finished",
            "the delivery finishes on the answer already on file"
        );
        assert_eq!(
            instance.provider.calls(),
            1,
            "the answered turn is not run again"
        );
        assert_eq!(instance.messages().await.len(), 2, "no second answer");
        let unseen = format!("unseen-{}", stored.id);
        assert!(
            instance
                .queue
                .received()
                .iter()
                .any(|t| t.name().ends_with(&unseen)),
            "bug: the athlete who hung up is never told the answer landed"
        );
    }

    /// An older turn of the thread, never leased, that the live turn has to
    /// wait behind.
    async fn older_turn(instance: &Instance) -> String {
        let tenant = instance.tenant().await.to_string();
        let user = instance.user.id.to_string();
        let row = ResumableTurnRow {
            id: Uuid::new_v4().to_string(),
            tenant_id: tenant.clone(),
            channel_tenant_id: tenant.clone(),
            user_tenant_id: tenant,
            session_id: instance.conversation_id.clone(),
            conversation: instance.conversation_id.clone(),
            user_id: user.clone(),
            channel: "telegram".to_owned(),
            sender_id: user,
            conversation_id: None,
            channel_message_id: Uuid::new_v4().to_string(),
            thread_id: None,
            text_content: "et ma récupération ?".to_owned(),
            is_group_chat: false,
            locale: "fr".to_owned(),
            turn_id: Uuid::new_v4().to_string(),
            placeholder_message_id: None,
            attempts: 0,
            enqueue_seq: 0,
            created_at_ms: Timestamp::now().epoch_millis() - 1_000,
            surface: None,
            input_source: None,
            question_message_id: None,
            quote_entry_id: None,
            write_dispatched_at_ms: None,
        };
        assert!(
            instance.repo().record_resumable_turn(&row).await.unwrap(),
            "the older turn row is recorded"
        );
        row.id
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_behind_an_older_one_ends_its_stream_on_queued() {
        let instance = Instance::boot("sse-queued@example.com").await;
        let saved = "Ta question est enregistrée, la réponse arrive ici.";
        instance.queued_sentence(saved);
        older_turn(&instance).await;

        let body = instance.ask_to_the_end().await;
        assert!(
            body.contains("event: queued"),
            "bug: a saved turn ends on a frame that invites a resend: {body}"
        );
        assert!(!body.contains("event: failed"), "{body}");
        assert!(
            body.contains(saved),
            "the frame carries the sentence: {body}"
        );
        assert!(
            body.contains(KEY_TURN_QUEUED),
            "and the key it was rendered from: {body}"
        );
        assert_eq!(instance.provider.calls(), 0, "nothing ran on the stream");
        // Its watch answers it once the older turn is gone.
        instance.watch().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_queued_turn_falls_back_to_failed_until_its_sentence_syncs() {
        let instance = Instance::boot("sse-queued-unsynced@example.com").await;
        // The catalogue this server reads does not carry the sentence yet.
        instance.queued_sentence("");
        older_turn(&instance).await;

        let body = instance.ask_to_the_end().await;
        assert!(body.contains("event: failed"), "{body}");
        assert!(
            !body.contains("event: queued"),
            "no frame without its sentence: {body}"
        );
    }

    /// The unseen-reply check is created after the terminal frame, while the
    /// body still holds the request open: a queue slow to answer never holds
    /// back the athlete's reply, and the request stays live until the check
    /// is queued (carnet#1352, decision 6).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_unseen_check_is_queued_after_the_done_frame() {
        use futures_util::StreamExt;

        let instance = Instance::boot_on(
            "sse-unseen-after-done@example.com",
            true,
            QueueStub::holding("unseen-"),
        )
        .await;
        instance.provider.release();
        let request = Request::post(format!(
            "/api/chat/conversations/{}/messages",
            instance.conversation_id
        ))
        .header("authorization", instance.bearer())
        .header("accept", "text/event-stream")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "content": QUESTION }).to_string()))
        .unwrap();
        let response = instance.chat.clone().oneshot(request).await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the streamed turn request is accepted"
        );
        let mut body = response.into_body().into_data_stream();
        let mut read = String::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !read.contains("event: done") {
            let left = deadline.saturating_duration_since(Instant::now());
            let chunk = timeout(left, body.next())
                .await
                .expect("bug: the done frame waited on the unseen-reply check's create")
                .expect("the body ended before its done frame")
                .unwrap();
            read.push_str(&String::from_utf8_lossy(&chunk));
        }

        // The create arrives once the frame is out, and the body waits on it.
        let unseen = |tasks: &[ReceivedTask]| tasks.iter().any(|t| t.name().contains("unseen-"));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !unseen(&instance.queue.received()) {
            assert!(
                Instant::now() < deadline,
                "no unseen-reply check was queued"
            );
            sleep(Duration::from_millis(20)).await;
        }
        assert!(
            timeout(Duration::from_millis(300), body.next())
                .await
                .is_err(),
            "bug: the body ended while the check's create was still in flight"
        );
        instance.queue.release_held();
        let ended = timeout(Duration::from_secs(20), async {
            while let Some(chunk) = body.next().await {
                chunk.unwrap();
            }
        })
        .await;
        assert!(ended.is_ok(), "the body ends once the check is queued");
    }

    /// A delivery the drain cuts after its run sent a write is closed with
    /// the interrupted notice even with an attempt left: handing it back
    /// would make the same call twice.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivery_drained_after_a_write_closes_the_turn_with_attempts_left() {
        let instance = Arc::new(Instance::boot("sse-delivery-wrote@example.com").await);
        // Queued behind an older turn, so the live request never claims it
        // and its watch delivery is the turn's first run.
        let older = older_turn(&instance).await;
        instance.queued_sentence("Ta question est enregistrée.");
        let streamed = instance.ask_to_the_end().await;
        assert!(streamed.contains("event: queued"), "{streamed}");
        assert!(
            instance
                .repo()
                .finish_resumable_turn(instance.tenant().await, &older)
                .await
                .unwrap(),
            "the older turn is finished so the queued one can run"
        );
        let row = instance.row().await;
        assert_eq!(row.attempts, 0, "nothing ran the turn yet");
        let watch = instance.watch().await;

        let delivering = {
            let instance = Arc::clone(&instance);
            tokio::spawn(async move { instance.deliver(&watch).await })
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while instance.provider.calls() == 0 {
            assert!(
                Instant::now() < deadline,
                "the delivery never reached the model"
            );
            sleep(Duration::from_millis(20)).await;
        }
        // The delivered run sends a write to the dispatch gate, then the
        // instance drains.
        instance
            .resources
            .guardian_turns()
            .record_write_attempt(&TurnKey::new(
                Some(instance.tenant().await.as_uuid()),
                row.turn_id.clone(),
            ));
        instance.drain().await;

        let (status, body) = delivering.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["status"], "finished",
            "bug: a delivery that sent a write was handed back to run again"
        );
        let notice = instance.notice();
        assert_eq!(
            turns(&instance.messages().await),
            vec![("user", QUESTION), ("assistant", notice.as_str())],
            "the turn is closed with the interrupted notice"
        );
    }
}
