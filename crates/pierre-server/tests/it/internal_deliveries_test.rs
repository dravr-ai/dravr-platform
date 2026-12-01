// ABOUTME: Work a request used to leave running after its answer, queued on Cloud Tasks and delivered back (carnet#1352)
// ABOUTME: Drives the real queue calls and internal routes: the connect follow-up, the check-in proposal, the docs link
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! With CPU only while a request is in flight, work spawned past a response
//! stalls or dies with the instance. Each path here is queued through the
//! turn runner's `enqueue_internal` against a stub Cloud Tasks API, and the
//! task the stub received is delivered to its `/internal/*` route with Google
//! stood in for: a delivery without a token minted for this service is
//! refused, and a signed one runs the work inside the request.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

#[cfg(feature = "client-messaging")]
mod delivered {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::StatusCode;
    use axum::Router;
    use pierre_contremaitre::messaging_strings::{
        KEY_CHECK_IN_ANSWER_FATIGUE, KEY_PLATFORM_POST_CHECK_IN_ANSWER_PROMPT,
    };
    use pierre_core::models::{TenantId, User, SUPPORTED_LOCALES};
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::check_in_answers::CheckInAnswerRoutes;
    use pierre_mcp_server::services::platform_post::PlatformPost;
    use serde_json::{json, Value};
    use uuid::Uuid;

    use crate::common::{
        create_test_server_resources_with_chat_provider_and_runner, create_test_user_with_plan,
        generate_test_token,
    };
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::helpers::cloud_tasks_stub::{
        cloud_tasks_turn_runner, QueueStub, QUEUE, SERVICE_ACCOUNT, TARGET,
    };
    use crate::helpers::drained_turn::HangingProvider;
    use crate::helpers::google_token::{GoogleClaims, TestSigner};
    use crate::recording_post::RecordingPost;

    /// One instance on the Cloud Tasks runner and one athlete.
    struct Instance {
        resources: Arc<ServerContext>,
        queue: Arc<QueueStub>,
        signer: Arc<TestSigner>,
        user_id: Uuid,
        user: User,
        email: String,
        tenant: TenantId,
    }

    impl Instance {
        async fn boot(label: &str) -> Self {
            let signer = Arc::new(TestSigner::generate());
            let jwks = signer.serve_jwks().await;
            let queue = QueueStub::accepting();
            let runner =
                cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
            let resources = create_test_server_resources_with_chat_provider_and_runner(
                Arc::new(HangingProvider),
                runner,
            )
            .await
            .unwrap();
            let email = format!("{label}-{}@deliveries.example.com", Uuid::new_v4());
            let (user_id, user, tenant) =
                create_test_user_with_plan(&resources.agent.database, &email, "starter")
                    .await
                    .unwrap();
            Self {
                resources,
                queue,
                signer,
                user_id,
                user,
                email,
                tenant,
            }
        }

        /// Post `body` to `path` on `router` as Cloud Tasks would, with a
        /// token minted for this service when `signed`.
        async fn deliver(
            &self,
            router: Router,
            path: &str,
            body: &Value,
            signed: bool,
        ) -> (StatusCode, Value) {
            let mut request = AxumTestRequest::post(path)
                .header("content-type", "application/json")
                .json(body);
            if signed {
                let token = self
                    .signer
                    .mint(&GoogleClaims::cloud_tasks(TARGET, SERVICE_ACCOUNT));
                request = request.header("authorization", &format!("Bearer {token}"));
            }
            let response = request.send(router).await;
            let status = response.status_code();
            let answer = if status == StatusCode::OK {
                response.json()
            } else {
                Value::Null
            };
            (status, answer)
        }
    }

    /// A check-in proposal is delivered back to its own route; one whose
    /// answer is gone or changed since it was queued is superseded, and the
    /// queue stops retrying it.
    #[tokio::test]
    async fn a_check_in_proposal_delivery_is_verified_and_a_stale_one_is_superseded() {
        let instance = Instance::boot("proposal").await;
        let router = CheckInAnswerRoutes::routes(Arc::clone(&instance.resources));
        let body = json!({
            "tenant_id": instance.tenant.as_uuid(),
            "user_id": instance.user_id,
            "answer_id": Uuid::new_v4(),
            "updated_at_ms": 1_764_000_000_000_i64,
            "coached": false,
        });

        let (status, _) = instance
            .deliver(router.clone(), "/internal/check-in/proposal", &body, false)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "no token, no proposal");

        let (status, answer) = instance
            .deliver(router, "/internal/check-in/proposal", &body, true)
            .await;
        assert_eq!(status, StatusCode::OK, "Cloud Tasks must stop retrying it");
        assert_eq!(
            answer["status"], "superseded",
            "bug: a proposal for an unknown answer is not superseded"
        );
    }

    /// A check-in answer queues its proposal and runs none in the answering
    /// request; the delivery of what it queued runs the agent's turn inside
    /// its own request, and answers `proposed` once the turn posted.
    #[tokio::test]
    async fn a_check_in_answer_queues_its_proposal_and_the_delivery_proposes() {
        let instance = Instance::boot("proposed").await;
        let registry = &instance.resources.mcp.messaging_strings_registry;
        for locale in SUPPORTED_LOCALES {
            for (key, text) in [
                (KEY_CHECK_IN_ANSWER_FATIGUE, "Tired: ease off a little"),
                (
                    KEY_PLATFORM_POST_CHECK_IN_ANSWER_PROMPT,
                    "SELF answered: {0}",
                ),
            ] {
                registry.update(key, locale, text.to_owned(), String::new());
            }
        }
        let post = Arc::new(RecordingPost::posting(true));
        let installed: Arc<dyn PlatformPost> = Arc::<RecordingPost>::clone(&post);
        assert!(
            instance.resources.mcp.platform_post.set(installed).is_ok(),
            "bug: the recording post could not be installed"
        );
        let router = CheckInAnswerRoutes::routes(Arc::clone(&instance.resources));
        let token = generate_test_token(&instance.resources, &instance.user).await;

        let response = AxumTestRequest::post("/api/me/check-in/answers")
            .header("authorization", &format!("Bearer {token}"))
            .json(&json!({ "answer": "fatigue" }))
            .send(router.clone())
            .await;
        assert_eq!(
            response.status_code(),
            StatusCode::CREATED,
            "bug: the check-in answer is not accepted"
        );
        assert_eq!(
            post.asked().len(),
            0,
            "bug: the answering request ran the proposal instead of queuing it"
        );
        let received = instance.queue.received();
        assert_eq!(received.len(), 1, "one proposal per answer");
        assert_eq!(
            received[0].url(),
            format!("{TARGET}/internal/check-in/proposal"),
            "bug: the proposal is not queued to its internal route"
        );

        let (status, answer) = instance
            .deliver(
                router,
                "/internal/check-in/proposal",
                &received[0].delivery_body(),
                true,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "bug: a signed proposal delivery is refused"
        );
        assert_eq!(
            answer["status"], "proposed",
            "bug: the delivery does not report the proposal posted"
        );
        let asked = post.asked();
        assert_eq!(
            asked.len(),
            1,
            "bug: the delivery answered before its turn was asked"
        );
        assert_eq!(
            asked[0].user_id, instance.user_id,
            "bug: the turn is asked for another user"
        );
        assert_eq!(
            asked[0].tenant_id, instance.tenant,
            "bug: the turn is asked in another tenant"
        );
        assert_eq!(
            asked[0].prompt, "SELF answered: Tired: ease off a little",
            "bug: the turn prompt does not carry the localized answer"
        );
    }

    /// A connect's follow-up is one task on the turns queue, named for the
    /// athlete, the backend and the connect, and the delivery runs every step
    /// of it, in order, before it answers.
    #[cfg(feature = "protocol-rest")]
    #[tokio::test]
    async fn a_connect_follow_up_is_queued_on_the_turns_queue_and_runs_when_delivered() {
        use dravr_tronc::dates::{Elapsed, Timestamp};
        use pierre_core::models::UserOAuthToken;
        use pierre_mcp_server::routes::messaging::MessagingRoutes;
        use pierre_routes_auth::connect_follow_up::{
            ConnectFollowUp, ConnectedBy, CONNECT_FOLLOW_UP_PATH,
        };
        use pierre_routes_auth::FirstSyncHook;
        use std::sync::Mutex;
        use tokio::time::sleep;

        /// A first-sync hook that records what it was told, in order; its
        /// first read takes a while, so a delivery that did not await it
        /// answers first.
        #[derive(Default)]
        struct Told(Mutex<Vec<String>>);

        impl Told {
            fn push(&self, what: String) {
                self.0.lock().unwrap().push(what);
            }

            fn so_far(&self) -> Vec<String> {
                self.0.lock().unwrap().clone()
            }
        }

        #[async_trait::async_trait]
        impl FirstSyncHook for Told {
            async fn data_landed(&self, _: Uuid, _: TenantId, provider: &str) {
                self.push(format!("data_landed {provider}"));
            }

            async fn connected_on_demand(&self, _: Uuid, provider: &str) {
                sleep(Duration::from_millis(300)).await;
                self.push(format!("connected_on_demand {provider}"));
            }

            async fn connected(&self, _: Uuid, _: TenantId, backend: &str) {
                self.push(format!("connected {backend}"));
            }
        }

        let instance = Instance::boot("connect").await;
        let told = Arc::new(Told::default());
        let hook: Arc<dyn FirstSyncHook> = Arc::<Told>::clone(&told);
        assert!(
            instance.resources.mcp.first_sync.set(hook).is_ok(),
            "the test server installs no hook of its own"
        );
        // The grant the callback stored, whose tenant the report names.
        let grant = UserOAuthToken::new(
            instance.user_id,
            instance.tenant.to_string(),
            "strava".to_owned(),
            "strava-access-token".to_owned(),
            None,
            Some(Timestamp::now() + Elapsed::hours(6)),
            None,
        );
        instance
            .resources
            .common
            .repos
            .oauth_tokens
            .upsert_token(&grant)
            .await
            .unwrap();
        let follow_up = ConnectFollowUp::now(instance.user_id, "strava", ConnectedBy::OAuth);
        instance
            .resources
            .auth_routes_context()
            .connect_follow_ups
            .queue(follow_up.clone())
            .await
            .unwrap();

        let received = instance.queue.received();
        assert_eq!(received.len(), 1, "one task per connect");
        let task = &received[0];
        assert_eq!(
            task.queue_path, QUEUE,
            "the turns queue, no queue of its own"
        );
        assert_eq!(
            task.url(),
            format!("{TARGET}{CONNECT_FOLLOW_UP_PATH}"),
            "bug: the follow-up is not queued to its internal route"
        );
        assert_eq!(
            task.name(),
            format!("{QUEUE}/tasks/{}", follow_up.task_id()),
            "named for the connect, so a reconnect queues its own"
        );

        let router = MessagingRoutes::routes(Arc::clone(&instance.resources));
        let (status, _) = instance
            .deliver(
                router.clone(),
                CONNECT_FOLLOW_UP_PATH,
                &task.delivery_body(),
                false,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "bug: an unsigned follow-up delivery runs"
        );

        assert_eq!(
            told.so_far(),
            Vec::<String>::new(),
            "a refused delivery runs nothing"
        );

        let (status, answer) = instance
            .deliver(router, CONNECT_FOLLOW_UP_PATH, &task.delivery_body(), true)
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "bug: a signed follow-up delivery is refused"
        );
        assert_eq!(
            answer["status"], "done",
            "bug: the follow-up delivery does not report done"
        );
        // Strava is read on demand, then the connection is reported for its
        // walk; only a build with the health sync reports it.
        let mut expected = vec!["connected_on_demand strava".to_owned()];
        if cfg!(feature = "health-sync") {
            expected.push("connected strava".to_owned());
        }
        assert_eq!(
            told.so_far(),
            expected,
            "bug: the delivery answered before its steps ran, or ran them out of order"
        );
    }

    /// The docs sign-in link is queued under a random name that never carries
    /// the address, and the delivery mints a link for an active account and
    /// answers the same for an address with none.
    #[cfg(feature = "client-admin-api")]
    #[tokio::test]
    async fn a_website_sign_in_link_is_queued_without_the_address_and_minted_when_delivered() {
        use dravr_tronc::dates::{Elapsed, Timestamp};
        use pierre_mcp_server::routes::website_sign_in_link::internal_routes;
        use pierre_mcp_server::services::website_sign_in_link::{
            CloudTasksSignInLinks, SIGN_IN_LINK_PATH,
        };
        use pierre_routes_admin::handlers::website::{WebsiteSignInLink, WebsiteSignInLinks};

        let instance = Instance::boot("website").await;
        let runner = Arc::clone(
            instance
                .resources
                .common
                .turn_runner
                .cloud_tasks()
                .expect("the instance runs on Cloud Tasks"),
        );
        let link = |email: &str| WebsiteSignInLink {
            email: email.to_owned(),
            next: "/docs".to_owned(),
            lang: "en".to_owned(),
        };
        let links = CloudTasksSignInLinks::over(runner);
        links.queue(link(&instance.email)).await.unwrap();
        links.queue(link(&instance.email)).await.unwrap();

        let received = instance.queue.received();
        assert_eq!(received.len(), 2, "every request is a task of its own");
        assert_ne!(
            received[0].name(),
            received[1].name(),
            "bug: two sign-in link requests share one task name"
        );
        for task in &received {
            assert_eq!(
                task.url(),
                format!("{TARGET}{SIGN_IN_LINK_PATH}"),
                "bug: the sign-in link is not queued to its internal route"
            );
            assert!(
                !task.name().contains(&instance.email),
                "bug: the task name carries the address: {}",
                task.name()
            );
        }

        let router = internal_routes(&instance.resources);
        let (status, _) = instance
            .deliver(
                router.clone(),
                SIGN_IN_LINK_PATH,
                &received[0].delivery_body(),
                false,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "bug: an unsigned sign-in link delivery runs"
        );

        let tokens = &instance.resources.common.repos.website_sign_in_tokens;
        let since = Timestamp::now() - Elapsed::hours(1);
        assert_eq!(
            tokens
                .count_recent_tokens(instance.user_id, since)
                .await
                .unwrap(),
            0,
            "bug: a refused delivery mints a sign-in link"
        );
        let (status, answer) = instance
            .deliver(
                router.clone(),
                SIGN_IN_LINK_PATH,
                &received[0].delivery_body(),
                true,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "bug: a signed sign-in link delivery is refused"
        );
        assert_eq!(
            answer["status"], "done",
            "bug: the sign-in link delivery does not report done"
        );
        assert_eq!(
            tokens
                .count_recent_tokens(instance.user_id, since)
                .await
                .unwrap(),
            1,
            "the delivery minted the account's link"
        );

        // An address with no account answers the same, and mints nothing.
        let stranger = serde_json::to_value(link("nobody@deliveries.example.com")).unwrap();
        let (status, answer) = instance
            .deliver(router, SIGN_IN_LINK_PATH, &stranger, true)
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "bug: an unknown address is answered differently from a known one"
        );
        assert_eq!(
            answer["status"], "done",
            "bug: an unknown address reveals itself in the delivery status"
        );
    }

    /// A routine wake is refused without a token minted for this service on
    /// behalf of the runner's identity, through the one delivery check every
    /// `/internal/*` route passes.
    #[tokio::test]
    async fn a_routine_wake_without_the_runners_token_is_refused() {
        use dravr_tronc::dates::Timestamp;
        use pierre_mcp_server::routes::messaging::MessagingRoutes;
        use pierre_mcp_server::services::routine_waker::Wake;

        let instance = Instance::boot("wake").await;
        let router = MessagingRoutes::routes(Arc::clone(&instance.resources));
        let wake = Wake::routine(instance.tenant.as_uuid(), Uuid::new_v4(), Timestamp::now());
        let body = serde_json::to_value(wake).unwrap();

        let (status, _) = instance
            .deliver(router.clone(), "/internal/routines/wake", &body, false)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "no bearer token");

        let intruder = instance.signer.mint(&GoogleClaims::cloud_tasks(
            TARGET,
            "intruder@dravr-dev.iam.gserviceaccount.com",
        ));
        let status = AxumTestRequest::post("/internal/routines/wake")
            .header("content-type", "application/json")
            .header("authorization", &format!("Bearer {intruder}"))
            .json(&body)
            .send(router)
            .await
            .status_code();
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "a token for another identity"
        );
    }
}
