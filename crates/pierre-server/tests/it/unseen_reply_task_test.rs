// ABOUTME: The unseen-reply check as a Cloud Tasks task — queued after the grace, delivered, notifying inside the request
// ABOUTME: Drives the real delivery route against a stub queue and a test signer that plays Google
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The unseen-reply notification under Cloud Run's `cpu_idle` (carnet#1352).
//!
//! A reply the athlete may not see is checked once a short grace has passed.
//! On GCP that wait cannot live in the process — the request that produced
//! the reply has answered, and an instance with no request in flight gets no
//! CPU — so it is a Cloud Tasks task named after the reply, scheduled for the
//! end of the grace, and delivered to `/internal/chat/unseen-reply`. This
//! suite pins that the task is queued once per reply and on time, that the
//! delivery refuses a caller that is not the queue, and that the notification
//! has left by the time the delivery answers.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

#[cfg(all(feature = "client-messaging", feature = "client-notifications"))]
mod queued {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::StatusCode;
    use axum::Router;
    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::{AddMessageParams, NotificationRoom, TenantId};
    use pierre_core::transport::TransportPolicy;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use pierre_mcp_server::services::unseen_reply::{
        queue_unseen_reply, unseen_reply_grace, UnseenReply, UNSEEN_REPLY_PATH,
    };
    use pierre_notifications::models::Notification;
    use pierre_notifications::TenantId as CommereTenantId;
    use pierre_services::channel_adapters::ChannelAdapterFactory;
    use serde_json::Value;
    use uuid::Uuid;

    use crate::common::create_test_server_resources_with_chat_provider_and_runner;
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::helpers::cloud_tasks_stub::{
        cloud_tasks_turn_runner, QueueStub, ReceivedTask, SERVICE_ACCOUNT, TARGET,
    };
    use crate::helpers::drained_turn::{create_active_user, ParkedProvider};
    use crate::helpers::google_token::{GoogleClaims, TestSigner};
    use crate::helpers::offline_channel::OfflineSendAdapters;

    const AGENT: &str = "Marathon Agent";

    /// One instance on the Cloud Tasks runner with one athlete, one thread,
    /// and one agent reply in it.
    struct Instance {
        resources: Arc<ServerContext>,
        router: Router,
        queue: Arc<QueueStub>,
        signer: TestSigner,
        reply: UnseenReply,
    }

    impl Instance {
        async fn boot(email: &str) -> Self {
            Self::boot_on(email, QueueStub::accepting()).await
        }

        /// Boot on the Cloud Tasks runner whose queue is `queue`.
        async fn boot_on(email: &str, queue: Arc<QueueStub>) -> Self {
            let signer = TestSigner::generate();
            let jwks = signer.serve_jwks().await;
            let runner =
                cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
            let resources = create_test_server_resources_with_chat_provider_and_runner(
                Arc::new(ParkedProvider::answering("unused")),
                runner,
            )
            .await
            .unwrap();
            let (user_id, tenant_id) = create_active_user(&resources, email).await;
            let message_id = agent_reply(&resources, user_id, tenant_id).await;
            let adapters: Arc<dyn ChannelAdapterFactory> = Arc::new(OfflineSendAdapters::default());
            let router = MessagingRoutes::routes_with_adapters(Arc::clone(&resources), adapters);
            let reply = UnseenReply {
                tenant_id: tenant_id.to_string(),
                user_id,
                conversation_id: message_id.0,
                message_id: message_id.1,
                agent_name: AGENT.to_owned(),
                room: NotificationRoom::Personal.key(),
            };
            Self {
                resources,
                router,
                queue,
                signer,
                reply,
            }
        }

        fn token(&self) -> String {
            self.signer
                .mint(&GoogleClaims::cloud_tasks(TARGET, SERVICE_ACCOUNT))
        }

        /// Deliver `body` the way Cloud Tasks would.
        async fn deliver(&self, body: &Value, token: Option<&str>) -> (StatusCode, Value) {
            let mut request = AxumTestRequest::post(UNSEEN_REPLY_PATH)
                .header("content-type", "application/json")
                .json(body);
            if let Some(token) = token {
                request = request.header("authorization", &format!("Bearer {token}"));
            }
            let response = request.send(self.router.clone()).await;
            let status = response.status_code();
            let body = if status == StatusCode::OK {
                response.json()
            } else {
                Value::Null
            };
            (status, body)
        }

        /// The athlete's `coach` notifications right now.
        async fn notifications(&self) -> Vec<Notification> {
            self.resources
                .common
                .notification_service
                .as_ref()
                .expect("the server boots with its notification service")
                .list_notifications(
                    self.reply.user_id,
                    CommereTenantId(
                        TenantId::parse_str(&self.reply.tenant_id)
                            .unwrap()
                            .as_uuid(),
                    ),
                    10,
                    0,
                    Some("coach"),
                    false,
                )
                .await
                .unwrap()
                .0
        }

        async fn mark_read(&self) {
            let tenant = TenantId::parse_str(&self.reply.tenant_id).unwrap();
            assert!(
                self.resources
                    .common
                    .repos
                    .chat
                    .mark_conversation_read(
                        &self.reply.conversation_id,
                        &self.reply.user_id.to_string(),
                        tenant,
                        Some(&self.reply.message_id),
                    )
                    .await
                    .unwrap(),
                "the athlete's read marker lands on the reply"
            );
        }
    }

    /// A thread with one agent reply in it: (conversation id, message id).
    async fn agent_reply(
        resources: &ServerContext,
        user_id: Uuid,
        tenant_id: TenantId,
    ) -> (String, String) {
        let chat = &resources.common.repos.chat;
        let user = user_id.to_string();
        let conversation = chat
            .create_conversation(&user, tenant_id, "Chat", "mock-model", None, None)
            .await
            .unwrap();
        let message = chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: &conversation.id,
                user_id: &user,
                role: "assistant",
                content: "Ton NP sur la dernière course: 245 W.",
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: Some("mobile"),
                about_user_id: None,
                turn_attempted_write: None,
                ai_consent_sources: &[],
            })
            .await
            .unwrap();
        (conversation.id, message.id)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_reply_is_checked_by_one_task_due_once_the_grace_has_passed() {
        let instance = Instance::boot("unseen-queued@example.com").await;
        let before = Timestamp::now().epoch_millis();

        queue_unseen_reply(&instance.resources, instance.reply.clone()).await;

        let received = instance.queue.received();
        assert_eq!(received.len(), 1, "one reply, one task");
        let task: &ReceivedTask = &received[0];
        assert!(
            task.name()
                .ends_with(&format!("/tasks/unseen-{}", instance.reply.message_id)),
            "the task is named after the reply, so a retried queueing checks it once: {}",
            task.name()
        );
        assert_eq!(
            task.url(),
            format!("{TARGET}{UNSEEN_REPLY_PATH}"),
            "the task targets the unseen-reply delivery path"
        );
        let due = Timestamp::parse_from_rfc3339(
            task.body["task"]["scheduleTime"]
                .as_str()
                .expect("the task is scheduled"),
        )
        .unwrap()
        .epoch_millis();
        let grace = i64::try_from(
            unseen_reply_grace(&instance.resources.common.config.timeouts).as_millis(),
        )
        .unwrap();
        assert!(
            due - before >= grace - 1_000 && due - before <= grace + 5_000,
            "the check is due once the grace has passed, {} ms out",
            due - before
        );
        assert_eq!(
            task.delivery_body(),
            serde_json::to_value(&instance.reply).unwrap(),
            "the delivery carries the reply it checks"
        );
        assert!(
            instance.resources.common.turns.is_empty(),
            "nothing waits in the process on the Cloud Tasks runner"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unread_reply_is_notified_before_the_delivery_answers() {
        let instance = Instance::boot("unseen-notified@example.com").await;
        let body = serde_json::to_value(&instance.reply).unwrap();

        let (status, _) = instance.deliver(&body, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "no bearer token");
        let intruder = instance.signer.mint(&GoogleClaims::cloud_tasks(
            TARGET,
            "intruder@dravr-dev.iam.gserviceaccount.com",
        ));
        let (status, _) = instance.deliver(&body, Some(&intruder)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "a token for another identity"
        );
        assert!(
            instance.notifications().await.is_empty(),
            "a refused delivery notifies nobody"
        );

        let (status, answer) = instance.deliver(&body, Some(&instance.token())).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(
            answer["status"], "notified",
            "an unread reply is answered as notified"
        );
        assert_eq!(
            instance.notifications().await.len(),
            1,
            "the notification has left by the time the delivery answers"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_reply_read_within_the_grace_is_notified_to_nobody() {
        let instance = Instance::boot("unseen-seen@example.com").await;
        instance.mark_read().await;

        let body = serde_json::to_value(&instance.reply).unwrap();
        let (status, answer) = instance.deliver(&body, Some(&instance.token())).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(
            answer["status"], "seen",
            "a reply read within the grace is answered as seen"
        );
        assert!(
            instance.notifications().await.is_empty(),
            "a reply read within the grace notifies nobody"
        );
    }

    /// A check Cloud Tasks will not take is run once, at once, inside the
    /// request that produced the reply — never held as a timer in the
    /// process, which under `cpu_idle` would wait on an instance with no
    /// request in flight, the loss the task exists to end (carnet#1352).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_check_the_queue_refuses_runs_at_once_and_nothing_waits_in_the_process() {
        let instance = Instance::boot_on("unseen-refused@example.com", QueueStub::refusing()).await;

        queue_unseen_reply(&instance.resources, instance.reply.clone()).await;

        assert!(
            !instance.queue.received().is_empty(),
            "the task was asked of the queue first"
        );
        assert!(
            instance.resources.common.turns.is_empty(),
            "bug: the Cloud Tasks runner held the grace as a timer in the process"
        );
        assert_eq!(
            instance.notifications().await.len(),
            1,
            "bug: the refused check was not run before queueing returned"
        );
    }
}
