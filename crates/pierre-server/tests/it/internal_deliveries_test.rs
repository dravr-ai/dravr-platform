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
            Self::boot_on(label, QueueStub::accepting()).await
        }

        /// The same instance, on `queue`.
        async fn boot_on(label: &str, queue: Arc<QueueStub>) -> Self {
            let signer = Arc::new(TestSigner::generate());
            let jwks = signer.serve_jwks().await;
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
            "intruder@example-project.iam.gserviceaccount.com",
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

    /// Await every task this instance spawned on its in-flight tracker.
    #[cfg(feature = "protocol-rest")]
    async fn drained(resources: &ServerContext) {
        use tokio::time::{sleep, timeout};

        timeout(Duration::from_secs(10), async {
            while !resources.common.turns.is_empty() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the in-process work did not finish");
    }

    /// An Intervals.icu key link's roster probe is one task on the turns
    /// queue, named for the athlete, the tenant and the account, so a double
    /// submit is one task; nothing runs in the linking process, and the
    /// delivery runs the probe inside its own request.
    #[cfg(feature = "protocol-rest")]
    #[tokio::test]
    async fn a_coach_access_probe_is_queued_once_per_link_and_runs_when_delivered() {
        use pierre_mcp_server::routes::messaging::MessagingRoutes;
        use pierre_routes_auth::coach_access_probe::{CoachAccessProbe, COACH_ACCESS_PROBE_PATH};

        let instance = Instance::boot("probe").await;
        let probe = CoachAccessProbe::new(instance.user_id, instance.tenant, "i4242");
        let probes = instance.resources.auth_routes_context().coach_access_probes;
        probes.queue(probe.clone()).await;
        probes.queue(probe.clone()).await;

        let received = instance.queue.received();
        assert_eq!(received.len(), 2, "each submit asks the queue");
        for task in &received {
            assert_eq!(
                task.name(),
                format!("{QUEUE}/tasks/{}", probe.task_id()),
                "bug: a double submit of one link names two tasks"
            );
            assert_eq!(
                task.url(),
                format!("{TARGET}{COACH_ACCESS_PROBE_PATH}"),
                "bug: the probe is not queued to its internal route"
            );
        }
        assert!(
            instance.resources.common.turns.is_empty(),
            "bug: a queued probe also ran in the linking process"
        );
        let body = received[0].delivery_body();
        let delivered: CoachAccessProbe = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(delivered, probe, "bug: the delivery carries another probe");

        let router = MessagingRoutes::routes(Arc::clone(&instance.resources));
        let (status, _) = instance
            .deliver(router.clone(), COACH_ACCESS_PROBE_PATH, &body, false)
            .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "bug: an unsigned probe delivery runs"
        );
        let (status, answer) = instance
            .deliver(router, COACH_ACCESS_PROBE_PATH, &body, true)
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "bug: a signed probe delivery is refused"
        );
        assert_eq!(
            answer["status"], "done",
            "bug: the probe delivery does not report done"
        );
    }

    /// A probe the queue refuses is not lost: it runs in this process, on the
    /// in-flight tracker the shutdown drain awaits.
    #[cfg(feature = "protocol-rest")]
    #[tokio::test]
    async fn a_coach_access_probe_the_queue_refuses_runs_in_this_process() {
        use pierre_routes_auth::coach_access_probe::CoachAccessProbe;

        let instance = Instance::boot_on("probe-refused", QueueStub::refusing()).await;
        instance
            .resources
            .auth_routes_context()
            .coach_access_probes
            .queue(CoachAccessProbe::new(
                instance.user_id,
                instance.tenant,
                "i4242",
            ))
            .await;

        assert_eq!(
            instance.queue.received().len(),
            1,
            "the queue was asked first"
        );
        assert_eq!(
            instance.resources.common.turns.len(),
            1,
            "bug: a probe the queue refused is dropped, or runs off the in-flight tracker"
        );
        drained(&instance.resources).await;
    }

    /// A contremaitre push is answered with its sync queued as one task per
    /// push, named for its head commit so a GitHub redelivery is the same
    /// task; nothing syncs in the answering request, and the delivery is
    /// verified like every internal one.
    #[tokio::test]
    async fn a_contremaitre_push_queues_its_sync_once_per_head_commit() {
        use pierre_contremaitre::config::ContremaitreConfig;
        use pierre_mcp_server::mcp::resources::ServerContext as Context;
        use pierre_mcp_server::routes::contremaitre_webhook::routes;
        use ring::hmac;

        const SECRET: &str = "contremaitre-webhook-secret";
        const HEAD: &str = "6113728f27ae82c7b1a177c8d03f9e96e0adf246";
        const SYNC_PATH: &str = "/internal/contremaitre/sync";

        let instance = Instance::boot("contremaitre").await;
        let mut configured: Context = (*instance.resources).clone();
        configured.mcp.contremaitre_config = Some(ContremaitreConfig {
            repo: "dravr-ai/dravr-contremaitre".to_owned(),
            branch: "main".to_owned(),
            github_pat: "unused-by-a-queued-sync".to_owned(),
            webhook_secret: SECRET.to_owned(),
        });
        let router = routes(Arc::new(configured));

        let push = serde_json::to_string(&json!({
            "ref": "refs/heads/main",
            "after": HEAD,
            "commits": [
                { "added": ["prompts/system/a.md"], "modified": ["README.md"], "removed": [] },
            ],
        }))
        .unwrap();
        let key = hmac::Key::new(hmac::HMAC_SHA256, SECRET.as_bytes());
        let signature = format!(
            "sha256={}",
            hex::encode(hmac::sign(&key, push.as_bytes()).as_ref())
        );
        // GitHub's first delivery and a redelivery of the same push.
        for _ in 0..2 {
            let status = AxumTestRequest::post("/webhooks/contremaitre")
                .header("x-hub-signature-256", &signature)
                .text(&push)
                .send(router.clone())
                .await
                .status_code();
            assert_eq!(status, StatusCode::OK, "bug: a signed push is refused");
        }

        let received = instance.queue.received();
        assert_eq!(received.len(), 2, "each delivery asks the queue");
        for task in &received {
            assert_eq!(
                task.name(),
                format!("{QUEUE}/tasks/contremaitre-sync-{HEAD}"),
                "bug: a redelivery of one push names another task"
            );
            assert_eq!(
                task.url(),
                format!("{TARGET}{SYNC_PATH}"),
                "bug: the sync is not queued to its internal route"
            );
            assert_eq!(
                task.delivery_body(),
                json!({ "paths": ["prompts/system/a.md"] }),
                "bug: the sync carries a path outside the catalogue, or loses one"
            );
        }
        assert!(
            instance.resources.common.turns.is_empty(),
            "bug: a queued sync also ran in the answering process"
        );

        let body = received[0].delivery_body();
        let (status, _) = instance.deliver(router, SYNC_PATH, &body, false).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "bug: an unsigned sync delivery runs"
        );
        // An instance with contremaitre off closes the task: nothing to sync.
        let (status, answer) = instance
            .deliver(
                routes(Arc::clone(&instance.resources)),
                SYNC_PATH,
                &body,
                true,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "bug: a signed sync delivery is refused"
        );
        assert_eq!(
            answer["status"], "unconfigured",
            "bug: a delivery to an instance without contremaitre reports a sync"
        );
    }
}

/// Where work runs in-process (locally), a key link's roster probe runs on
/// the in-flight tracker the shutdown drain awaits.
#[cfg(feature = "protocol-rest")]
#[tokio::test]
async fn a_coach_access_probe_runs_in_process_where_turns_do() {
    use pierre_core::models::TenantId;
    use pierre_routes_auth::coach_access_probe::CoachAccessProbe;
    use std::time::Duration;
    use tokio::time::{sleep, timeout};
    use uuid::Uuid;

    use crate::common::create_test_server_resources;

    let resources = create_test_server_resources().await.unwrap();
    assert!(
        resources.common.turn_runner.cloud_tasks().is_none(),
        "the test server runs turns in-process"
    );
    resources
        .auth_routes_context()
        .coach_access_probes
        .queue(CoachAccessProbe::new(
            Uuid::new_v4(),
            TenantId::from_uuid(Uuid::new_v4()),
            "i4242",
        ))
        .await;
    assert_eq!(
        resources.common.turns.len(),
        1,
        "bug: the in-process probe did not start, or runs off the in-flight tracker"
    );
    timeout(Duration::from_secs(10), async {
        while !resources.common.turns.is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the in-process probe did not finish");
}
