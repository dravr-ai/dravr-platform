// ABOUTME: The sweep on the Cloud Tasks runner — a turn no delivery ever ran goes back on the queue, under a new name
// ABOUTME: Drives sweep_resumable_turns against a stub queue and asserts which rows it re-enqueues, skips and reaps
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The safety net under the queue (registre#126).
//!
//! A Cloud Tasks delivery can be lost for reasons the queue's own retries do
//! not cover: the create call failed at ingress, the task was delivered to an
//! instance that died before it claimed anything, or a run took its lease and
//! then vanished. The sweep is what finds those rows. On this runner it does
//! not run them — it puts them back on the queue, under the next enqueue
//! sequence, because a task name that has already executed is unusable for a
//! day. What it must not touch is just as pinned: a row recorded a moment ago
//! whose delivery is still in flight, and a row a live run holds the lease on.
//! An in-app chat turn's row (carnet#1352) is swept like any other, and an
//! in-process sweep runs it through the chat surface's own runner.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

#[cfg(feature = "client-messaging")]
mod swept {
    use std::sync::Arc;
    use std::time::Duration;

    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::TenantId;
    use pierre_database::repositories::{
        ResumableTurnRepository, ResumableTurnRow, TurnClaim, TurnLease,
    };
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::services::messaging_ingress::resume::{
        sweep_resumable_turns, MAX_TURN_ENQUEUES,
    };
    use pierre_mcp_server::services::turn_lease::MAX_TURN_ATTEMPTS;
    use uuid::Uuid;

    use crate::common::create_test_server_resources_with_chat_provider_and_runner;
    use crate::helpers::cloud_tasks_stub::{cloud_tasks_turn_runner, QueueStub, ReceivedTask};
    use crate::helpers::drained_turn::ParkedProvider;
    use crate::helpers::google_token::TestSigner;
    use crate::helpers::offline_channel::OfflineSendAdapters;

    /// Comfortably older than the sweep's grace on never-leased rows.
    const LONG_AGO_MS: i64 = 10 * 60 * 1_000;

    /// One instance on the Cloud Tasks runner, with the queue stood in for.
    struct Swept {
        resources: Arc<ServerContext>,
        queue: Arc<QueueStub>,
        adapters: Arc<OfflineSendAdapters>,
    }

    impl Swept {
        async fn boot() -> Self {
            let signer = TestSigner::generate();
            let jwks = signer.serve_jwks().await;
            let queue = QueueStub::accepting();
            let runner =
                cloud_tasks_turn_runner(&queue.serve().await, &jwks.url, Duration::from_secs(1));
            let provider = Arc::new(ParkedProvider::answering("unused: the sweep only enqueues"));
            let resources =
                create_test_server_resources_with_chat_provider_and_runner(provider, runner)
                    .await
                    .unwrap();
            Self {
                resources,
                queue,
                adapters: Arc::new(OfflineSendAdapters::default()),
            }
        }

        fn repo(&self) -> &dyn ResumableTurnRepository {
            self.resources.common.repos.resumable_turns.as_ref()
        }

        /// Record one turn `age_ms` old and return its row.
        async fn record(&self, conversation: &str, age_ms: i64) -> ResumableTurnRow {
            let tenant = TenantId::generate();
            let row = ResumableTurnRow {
                id: Uuid::new_v4().to_string(),
                tenant_id: tenant.to_string(),
                channel_tenant_id: tenant.to_string(),
                user_tenant_id: tenant.to_string(),
                session_id: Uuid::new_v4().to_string(),
                conversation: conversation.to_owned(),
                user_id: Uuid::new_v4().to_string(),
                channel: "whatsapp".to_owned(),
                sender_id: "15550009900".to_owned(),
                conversation_id: Some("chat-7".to_owned()),
                channel_message_id: format!("wamid.{}", Uuid::new_v4().simple()),
                thread_id: None,
                text_content: "peux-tu sortir le NP de ma dernière course?".to_owned(),
                is_group_chat: false,
                locale: "fr".to_owned(),
                turn_id: Uuid::new_v4().to_string(),
                placeholder_message_id: None,
                attempts: 0,
                enqueue_seq: 0,
                created_at_ms: Timestamp::now().epoch_millis() - age_ms,
                surface: None,
                input_source: None,
                question_message_id: None,
                quote_entry_id: None,
                write_dispatched_at_ms: None,
            };
            assert!(self.repo().record_resumable_turn(&row).await.unwrap());
            row
        }

        async fn sweep(&self) -> usize {
            sweep_resumable_turns(&self.resources, self.adapters.as_ref()).await
        }

        /// Every task the queue holds for `row`, in order.
        fn tasks_for(&self, row: &ResumableTurnRow) -> Vec<ReceivedTask> {
            self.queue
                .received()
                .into_iter()
                .filter(|t| t.turn_id() == row.id)
                .collect()
        }

        /// NOT read-only: this CLAIMS the row, so it leases it and bumps its
        /// attempts. Safe as a final assertion, never inside a loop that
        /// sweeps again afterwards — a leased row no longer matches the stale
        /// predicate and the next sweep sees nothing, for the wrong reason.
        async fn still_on_file(&self, row: &ResumableTurnRow) -> bool {
            let tenant = TenantId::parse_str(&row.tenant_id).unwrap();
            // A claim that finds nothing reports the row missing.
            let lease = TurnLease {
                leased_by: "probe",
                now_ms: Timestamp::now().epoch_millis(),
                lease_until_ms: Timestamp::now().epoch_millis() + 1_000,
                max_attempts: MAX_TURN_ATTEMPTS,
            };
            !matches!(
                self.repo()
                    .claim_resumable_turn(tenant, &row.id, &lease)
                    .await
                    .unwrap(),
                TurnClaim::Missing
            )
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stale_turn_goes_back_on_the_queue_and_a_fresh_one_is_left_alone() {
        let swept = Swept::boot().await;
        let stale = swept.record("conv-stale", LONG_AGO_MS).await;
        let fresh = swept.record("conv-fresh", 0).await;

        let taken = swept.sweep().await;
        assert_eq!(taken, 1, "only the stale row is swept");

        let tasks = swept.tasks_for(&stale);
        assert_eq!(tasks.len(), 1, "the stale turn is enqueued once");
        assert!(
            tasks[0].name().ends_with("-e1"),
            "a re-enqueue carries the next sequence, because the first task name is spent: {}",
            tasks[0].name()
        );
        assert_eq!(
            tasks[0].delivery_body()["tenant_id"],
            stale.tenant_id,
            "the delivery carries the tenant the claim runs under"
        );
        assert!(
            swept.tasks_for(&fresh).is_empty(),
            "a turn recorded a moment ago still has a delivery in flight"
        );

        // The sweep enqueues; it does not run. The row waits for its
        // delivery, exactly as it did at ingress.
        assert!(swept.resources.common.turns.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn every_pass_enqueues_the_same_turn_under_a_new_name() {
        let swept = Swept::boot().await;
        let stale = swept.record("conv-repeat", LONG_AGO_MS).await;

        assert_eq!(swept.sweep().await, 1);
        assert_eq!(swept.sweep().await, 1);

        let names: Vec<String> = swept
            .tasks_for(&stale)
            .iter()
            .map(|t| t.name().to_owned())
            .collect();
        assert_eq!(names.len(), 2, "one task per pass: {names:?}");
        assert!(names[0].ends_with("-e1"), "{names:?}");
        assert!(names[1].ends_with("-e2"), "{names:?}");
        assert_ne!(
            names[0], names[1],
            "a name Cloud Tasks has already executed would be refused for a day"
        );
        assert!(
            swept.still_on_file(&stale).await,
            "the row is the delivery's to claim; the sweep never removes it"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_in_app_turn_whose_run_died_goes_back_on_the_queue() {
        let swept = Swept::boot().await;
        // The row a live SSE request records: the conversation stands in for
        // the session, the athlete for the sender, the turn id for the
        // inbound message id.
        let tenant = TenantId::generate();
        let athlete = Uuid::new_v4().to_string();
        let turn_id = Uuid::new_v4().to_string();
        let in_app = ResumableTurnRow {
            id: Uuid::new_v4().to_string(),
            tenant_id: tenant.to_string(),
            channel_tenant_id: tenant.to_string(),
            user_tenant_id: tenant.to_string(),
            session_id: "conv-in-app".to_owned(),
            conversation: "conv-in-app".to_owned(),
            user_id: athlete.clone(),
            channel: "web".to_owned(),
            sender_id: athlete,
            conversation_id: None,
            channel_message_id: turn_id.clone(),
            thread_id: None,
            text_content: "et ma récupération ?".to_owned(),
            is_group_chat: false,
            locale: "fr".to_owned(),
            turn_id,
            placeholder_message_id: None,
            attempts: 0,
            enqueue_seq: 0,
            created_at_ms: Timestamp::now().epoch_millis() - LONG_AGO_MS,
            surface: Some("web".to_owned()),
            input_source: None,
            question_message_id: None,
            quote_entry_id: None,
            write_dispatched_at_ms: None,
        };
        assert!(
            swept.repo().record_resumable_turn(&in_app).await.unwrap(),
            "the in-app turn row is recorded"
        );
        let now = Timestamp::now().epoch_millis();
        let lease = TurnLease {
            leased_by: "instance-a",
            now_ms: now,
            lease_until_ms: now + 90_000,
            max_attempts: MAX_TURN_ATTEMPTS,
        };
        assert!(
            matches!(
                swept
                    .repo()
                    .claim_resumable_turn(tenant, &in_app.id, &lease)
                    .await
                    .unwrap(),
                TurnClaim::Claimed(_)
            ),
            "the live request's instance claims the in-app turn"
        );
        // The live request's instance is reaped mid-turn: its lease ends.
        swept
            .repo()
            .release_resumable_turn(tenant, &in_app.id, now - 1_000)
            .await
            .unwrap();

        assert_eq!(
            swept.sweep().await,
            1,
            "the sweep re-enqueues the one orphaned turn"
        );
        let tasks = swept.tasks_for(&in_app);
        assert_eq!(tasks.len(), 1, "the in-app turn is enqueued once");
        assert!(tasks[0].name().ends_with("-e1"), "{}", tasks[0].name());
        assert_eq!(
            tasks[0].delivery_body()["watch"],
            false,
            "the swept turn is handed off, not watched"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_a_live_run_holds_is_not_enqueued_again() {
        let swept = Swept::boot().await;
        let running = swept.record("conv-running", LONG_AGO_MS).await;
        let tenant = TenantId::parse_str(&running.tenant_id).unwrap();
        let now = Timestamp::now().epoch_millis();
        let claimed = swept
            .repo()
            .claim_resumable_turn(
                tenant,
                &running.id,
                &TurnLease {
                    leased_by: "instance-a",
                    now_ms: now,
                    lease_until_ms: now + 90_000,
                    max_attempts: MAX_TURN_ATTEMPTS,
                },
            )
            .await
            .unwrap();
        assert!(matches!(claimed, TurnClaim::Claimed(_)));

        assert_eq!(swept.sweep().await, 0, "a leased turn is somebody's");
        assert!(swept.tasks_for(&running).is_empty());

        // The run dies without a word: its lease ends, and the next pass puts
        // the turn back on the queue.
        swept
            .repo()
            .release_resumable_turn(tenant, &running.id, now - 1_000)
            .await
            .unwrap();
        assert_eq!(swept.sweep().await, 1);
        assert_eq!(swept.tasks_for(&running).len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_past_its_attempt_cap_is_dropped_rather_than_enqueued() {
        let swept = Swept::boot().await;
        let doomed = swept.record("conv-doomed", LONG_AGO_MS).await;
        let tenant = TenantId::parse_str(&doomed.tenant_id).unwrap();
        let now = Timestamp::now().epoch_millis();

        // Spend every attempt, then let the last run die: nothing will claim
        // this row again, and the athlete was never told.
        for _ in 0..=MAX_TURN_ATTEMPTS {
            // The last claim, past the cap, finds nothing; its result is not the point.
            swept
                .repo()
                .claim_resumable_turn(
                    tenant,
                    &doomed.id,
                    &TurnLease {
                        leased_by: "instance-a",
                        now_ms: now,
                        lease_until_ms: now + 90_000,
                        max_attempts: MAX_TURN_ATTEMPTS,
                    },
                )
                .await
                .unwrap();
            swept
                .repo()
                .release_resumable_turn(tenant, &doomed.id, now - 1_000)
                .await
                .unwrap();
        }

        assert_eq!(swept.sweep().await, 0, "nothing left to enqueue");
        assert!(
            swept.tasks_for(&doomed).is_empty(),
            "a turn nobody can claim is not put back on the queue forever"
        );
        assert!(
            !swept.still_on_file(&doomed).await,
            "the reap drops it, so the queue and the table both stop carrying it"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_the_queue_can_never_get_claimed_is_dropped_rather_than_minted_forever() {
        // The row a delivery never reaches: a refused token, an unmounted
        // route, a 5xx on the way in. `attempts` is bumped by the CLAIM, so
        // none of those touch it — the row comes back to every sweep looking
        // exactly as it did, matching the stale predicate forever. Without a
        // ceiling this mints a fresh Cloud Tasks task every minute for the
        // life of the table and never reaches either terminal state.
        let swept = Swept::boot().await;
        let doomed = swept.record("conv-unclaimable", LONG_AGO_MS).await;

        // Every pass up to the ceiling puts it back, exactly as before.
        for pass in 1..=MAX_TURN_ENQUEUES {
            assert_eq!(swept.sweep().await, 1, "pass {pass} still re-queues");
            assert_eq!(
                swept.tasks_for(&doomed).len(),
                usize::try_from(pass).unwrap(),
                "one task per pass up to the ceiling"
            );
            // Deliberately no `still_on_file` here: it claims, and a claimed
            // row stops matching the stale predicate, so the probe would end
            // the loop it is meant to observe. That the next pass re-queues at
            // all is the proof the row survived.
        }

        // The pass that crosses it drops the row instead of minting again.
        swept.sweep().await;
        assert_eq!(
            swept.tasks_for(&doomed).len(),
            usize::try_from(MAX_TURN_ENQUEUES).unwrap(),
            "no task is minted once the ceiling is crossed"
        );
        assert!(
            !swept.still_on_file(&doomed).await,
            "the row is dropped, so it stops matching the stale predicate"
        );

        // And it stays dropped: the loop is closed, not merely paused.
        assert_eq!(swept.sweep().await, 0, "nothing left to sweep");
        assert_eq!(
            swept.tasks_for(&doomed).len(),
            usize::try_from(MAX_TURN_ENQUEUES).unwrap(),
            "still no further tasks"
        );
    }
}

/// The in-process runner's sweep (locally, in tests): an in-app turn's row
/// runs through the chat surface's runner, not the messaging dispatcher.
#[cfg(feature = "client-messaging")]
mod swept_in_process {
    use std::sync::Arc;
    use std::time::Duration;

    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::TenantId;
    use pierre_database::repositories::{ResumableTurnRow, TurnClaim, TurnLease};
    use pierre_mcp_server::services::messaging_ingress::resume::sweep_resumable_turns;
    use pierre_mcp_server::services::turn_lease::MAX_TURN_ATTEMPTS;
    use tokio::time::{sleep, Instant};
    use uuid::Uuid;

    use crate::common::{create_test_server_resources_with_chat_provider, create_test_tenant};
    use crate::helpers::drained_turn::ParkedProvider;
    use crate::helpers::offline_channel::OfflineSendAdapters;

    const QUESTION: &str = "combien de watts sur ma dernière sortie ?";
    const ANSWER: &str = "212 W de moyenne, une belle régularité.";

    #[tokio::test(flavor = "multi_thread")]
    async fn an_in_process_sweep_runs_an_in_app_turn_through_the_chat_runner() {
        let provider = Arc::new(ParkedProvider::answering(ANSWER));
        provider.release();
        let resources = create_test_server_resources_with_chat_provider(provider)
            .await
            .unwrap();
        let (user, _token) = create_test_tenant(&resources, "swept-in-app@example.com")
            .await
            .unwrap();
        let tenant: TenantId = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()[0]
            .id;
        let user_id = user.id.to_string();
        let conversation = resources
            .common
            .repos
            .chat
            .create_conversation(&user_id, tenant, "swept", "gemini-1.5-flash", None, None)
            .await
            .unwrap();
        let turn_id = Uuid::new_v4().to_string();
        let row = ResumableTurnRow {
            id: Uuid::new_v4().to_string(),
            tenant_id: tenant.to_string(),
            channel_tenant_id: tenant.to_string(),
            user_tenant_id: tenant.to_string(),
            session_id: conversation.id.clone(),
            conversation: conversation.id.clone(),
            user_id: user_id.clone(),
            channel: "web".to_owned(),
            sender_id: user_id.clone(),
            conversation_id: None,
            channel_message_id: turn_id.clone(),
            thread_id: None,
            text_content: QUESTION.to_owned(),
            is_group_chat: false,
            locale: "fr".to_owned(),
            turn_id,
            placeholder_message_id: None,
            attempts: 0,
            enqueue_seq: 0,
            created_at_ms: Timestamp::now().epoch_millis() - 10 * 60 * 1_000,
            surface: Some("web".to_owned()),
            input_source: None,
            question_message_id: None,
            quote_entry_id: None,
            write_dispatched_at_ms: None,
        };
        let turns = resources.common.repos.resumable_turns.as_ref();
        assert!(
            turns.record_resumable_turn(&row).await.unwrap(),
            "the web turn row is recorded"
        );

        let adapters = OfflineSendAdapters::default();
        assert_eq!(
            sweep_resumable_turns(&resources, &adapters).await,
            1,
            "the sweep runs the one stale web turn"
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        while !resources.common.turns.is_empty() {
            assert!(Instant::now() < deadline, "the swept turn never settled");
            sleep(Duration::from_millis(20)).await;
        }

        let messages = resources
            .common
            .repos
            .chat
            .get_messages(&conversation.id, &user_id, tenant)
            .await
            .unwrap();
        let roles: Vec<(&str, &str)> = messages
            .iter()
            .map(|m| (m.role.as_str(), m.content.as_str()))
            .collect();
        assert_eq!(
            roles,
            vec![("user", QUESTION), ("assistant", ANSWER)],
            "bug: an in-app row swept in-process is never answered"
        );
        let now = Timestamp::now().epoch_millis();
        let probe = TurnLease {
            leased_by: "probe",
            now_ms: now,
            lease_until_ms: now + 1_000,
            max_attempts: MAX_TURN_ATTEMPTS,
        };
        assert_eq!(
            turns
                .claim_resumable_turn(tenant, &row.id, &probe)
                .await
                .unwrap(),
            TurnClaim::Missing,
            "the answered turn's row is finished"
        );
    }
}
