// ABOUTME: A routine post no linked chat could take follows the athlete to the DM they write on later that day, once
// ABOUTME: Drives the held verdict through the reporter and the DM through the real webhook, ingress and turn runner

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#1949. A routine post that landed in the app because no linked chat
//! could take it, a closed window or a link never written on, follows the
//! athlete to the DM they write on later the same local day, while it is
//! still unread in the app: after the agent's answer to what they wrote,
//! under the lead-in, once.
//!
//! The post here is a commitment verdict, held off a `WhatsApp` DM whose
//! 24-hour window closed, or off a Telegram link never written on. The
//! athlete then writes on Telegram.

#[cfg(feature = "client-messaging")]
mod held_post_follow {
    use std::sync::Arc;
    use std::time::Duration;

    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_contremaitre::messaging_strings::KEY_PLATFORM_POST_HELD_LEAD_IN;
    use pierre_core::models::groups::GroupRespondMode;
    use pierre_core::models::messaging::{ChannelType, MessageContent};
    use pierre_core::models::{CheckInCadence, NotificationDoor, NotificationRoom};
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::factory::DatabaseBackend;
    use pierre_mcp_server::services::commitment_reporter::ServerCommitmentReporter;
    use pierre_mcp_server::services::platform_post::PostSurface;
    use pierre_memory::commitments::{Commitment, CommitmentOutcome, CommitmentStatus};
    use pierre_services::commitment_sweep::CommitmentReporter;
    use pierre_services::locale::resolve_user_locale;
    use pierre_services::personal_thread::find_personal_thread;
    use serial_test::serial;
    use uuid::Uuid;

    use crate::check_in_post_test;
    use crate::common::create_test_server_resources_with_chat_provider;
    use crate::helpers::command_e2e::{CommandE2e, Member, RoomE2e, RouterLlm};
    use crate::helpers::drained_turn::wait_for_turns_to_finish;
    use crate::messaging_fixtures::{
        backdate_session, seed_channel_link, seed_conversation, seed_session, CapturingChannel,
        FakeResolver,
    };
    use crate::recording_post::RecordingPost;

    /// What the agent answers every turn with: one line the held post must
    /// come after.
    const REPLY: &str = "Bien reçu.";
    /// The Telegram supergroup the group test binds.
    const ROOM_CHAT_ID: i64 = -100_194_900;
    /// The claim purpose a held post is recorded under, as its rows store it.
    const HELD_POST: &str = "held_post";

    async fn start() -> Arc<CommandE2e> {
        let llm = RouterLlm::new();
        let resources =
            create_test_server_resources_with_chat_provider(Arc::<RouterLlm>::clone(&llm))
                .await
                .unwrap();
        let e2e = CommandE2e::start(resources, llm).await;
        e2e.llm.set_turn_replies(&[REPLY]);
        e2e
    }

    /// A member linked on Telegram, who has not written there yet, and on
    /// `WhatsApp`, where they last wrote 30 hours ago: Meta's window is
    /// closed and Telegram has no DM a post could be made on.
    async fn member_with_a_closed_whatsapp(e2e: &CommandE2e) -> Member {
        let member = e2e.linked_member(true).await;
        let db = &e2e.resources.agent.database;
        let user = member.user_id.to_string();
        let sender = format!("+1555{}", member.channel_user_id);
        seed_channel_link(db, &user, e2e.bot_tenant, "whatsapp", &sender).await;
        let conversation = seed_conversation(db, &user, member.home_tenant).await;
        let session = seed_session(
            db,
            &user,
            member.home_tenant,
            "whatsapp",
            &sender,
            None,
            &conversation,
        )
        .await;
        backdate_session(db, &session, Timestamp::now() - Elapsed::hours(30)).await;
        member
    }

    /// Report a met three-run verdict for `member`: no linked chat takes
    /// it, so it lands in their thread in the app.
    async fn hold_a_verdict(e2e: &CommandE2e, member: &Member) {
        let now = Timestamp::now();
        let verdict = Commitment {
            id: Uuid::new_v4().to_string(),
            tenant_id: member.home_tenant.to_string(),
            user_id: member.user_id.to_string(),
            agent_id: None,
            conversation_id: None,
            statement: "three easy runs this week".to_owned(),
            sport: Some("run".to_owned()),
            target_sessions: 3,
            window_start: now - Elapsed::days(7),
            window_end: now - Elapsed::hours(1),
            status: CommitmentStatus::Labeled,
            outcome: Some(CommitmentOutcome::Met),
            completed_sessions: Some(3),
            swept_at: Some(now),
            reported_at: None,
            created_at: now - Elapsed::days(7),
            updated_at: now,
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: Vec::new(),
        };
        let channel = Arc::new(CapturingChannel::for_channel(ChannelType::WhatsApp));
        let reporter = ServerCommitmentReporter::new(
            Arc::clone(&e2e.resources),
            Arc::new(FakeResolver::new(channel)),
        );
        assert_eq!(
            reporter.report(&verdict).await.as_deref(),
            Some("push"),
            "the verdict lands in the app: no linked chat takes it"
        );
    }

    /// The verdict as it sits in the athlete's thread in the app, and the
    /// thread.
    async fn held_verdict(e2e: &CommandE2e, member: &Member) -> (String, String) {
        let repos = &e2e.resources.common.repos;
        let user = member.user_id.to_string();
        let thread = find_personal_thread(repos, &user, member.home_tenant)
            .await
            .unwrap()
            .expect("the verdict made the athlete a thread");
        let verdict = repos
            .chat
            .get_messages(&thread.id, &user, member.home_tenant)
            .await
            .unwrap()
            .into_iter()
            .next_back()
            .expect("the verdict is in the thread")
            .content;
        (thread.id, verdict)
    }

    /// The lead-in a held post opens with, in the athlete's language.
    async fn lead_in(e2e: &CommandE2e, member: &Member) -> String {
        let locale =
            resolve_user_locale(e2e.resources.common.repos.users.as_ref(), member.user_id).await;
        e2e.resources
            .mcp
            .messaging_strings_registry
            .get(KEY_PLATFORM_POST_HELD_LEAD_IN, &locale)
    }

    /// Wait (≤30 s) until every turn the webhooks spawned has finished.
    async fn settle(e2e: &CommandE2e) {
        assert!(
            wait_for_turns_to_finish(&e2e.resources, Duration::from_secs(30)).await,
            "{} spawned turns still running after 30 s",
            e2e.resources.common.turns.len()
        );
    }

    /// The text of every message the bot was asked to send, in order.
    fn sent_bodies(e2e: &CommandE2e) -> Vec<String> {
        e2e.adapters
            .sends()
            .into_iter()
            .filter_map(|message| match message.content {
                MessageContent::Text { body }
                | MessageContent::RichText { body }
                | MessageContent::Card { body, .. } => Some(body),
                MessageContent::Media { .. } | MessageContent::Location { .. } => None,
            })
            .collect()
    }

    /// Where in `bodies` the held post went, every time it did.
    fn held_sends(bodies: &[String], lead_in: &str) -> Vec<usize> {
        bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| body.starts_with(lead_in))
            .map(|(at, _)| at)
            .collect()
    }

    /// Move the record of every post held for `member` back a day, as if it
    /// had been held yesterday.
    async fn held_yesterday(e2e: &CommandE2e, member: &Member) {
        held_back(e2e, member, Elapsed::days(1)).await;
    }

    /// Move the record of the one post held for `member` back by `by`.
    async fn held_back(e2e: &CommandE2e, member: &Member, by: Elapsed) {
        const SQL: &str = "UPDATE platform_post_claims SET claimed_at_ms = claimed_at_ms - $1 \
             WHERE user_id = $2 AND purpose = $3";
        let day_ms = by.num_milliseconds();
        let moved = match e2e.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => sqlx::query(SQL)
                .bind(day_ms)
                .bind(member.user_id.to_string())
                .bind(HELD_POST)
                .execute(db.pool())
                .await
                .unwrap()
                .rows_affected(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => sqlx::query(SQL)
                .bind(day_ms)
                .bind(member.user_id)
                .bind(HELD_POST)
                .execute(db.pool())
                .await
                .unwrap()
                .rows_affected(),
        };
        assert_eq!(
            moved, 1,
            "the verdict was recorded as held, so one record moves back"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_held_post_follows_after_the_reply_once() {
        let e2e = start().await;
        let member = member_with_a_closed_whatsapp(&e2e).await;
        hold_a_verdict(&e2e, &member).await;
        let (_, verdict) = held_verdict(&e2e, &member).await;
        let lead_in = lead_in(&e2e, &member).await;

        e2e.send_dm(&member, "Salut, petite question sur ma sortie")
            .await;
        settle(&e2e).await;

        let bodies = sent_bodies(&e2e);
        let held = held_sends(&bodies, &lead_in);
        assert_eq!(
            held.len(),
            1,
            "bug: the held post did not follow the athlete once: {bodies:?}"
        );
        let reply = bodies
            .iter()
            .position(|body| body.contains(REPLY))
            .expect("the agent answered");
        assert!(
            reply < held[0],
            "bug: the held post went out in front of the answer: {bodies:?}"
        );
        assert!(
            bodies[held[0]].contains(verdict.trim()),
            "bug: what followed is not the post held in the app: {:?} vs {verdict:?}",
            bodies[held[0]]
        );
    }

    /// A link never written on takes no post either, so a post held for
    /// want of any chat follows the athlete to it once they write there:
    /// the first DM after linking (carnet#1949).
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_post_follows_to_a_chat_first_written_on_after_it() {
        let e2e = start().await;
        let member = e2e.linked_member(true).await;
        hold_a_verdict(&e2e, &member).await;
        let lead_in = lead_in(&e2e, &member).await;

        e2e.send_dm(&member, "Salut, je viens de lier Telegram")
            .await;
        settle(&e2e).await;

        let bodies = sent_bodies(&e2e);
        assert_eq!(
            held_sends(&bodies, &lead_in).len(),
            1,
            "bug: a post held for want of any chat did not follow to the first one written on: {bodies:?}"
        );
    }

    /// A post the athlete's door keeps in the app is not held for want of a
    /// chat: with a link never written on, it still does not follow them
    /// there once they write (carnet#1949).
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_post_the_door_keeps_in_the_app_does_not_follow() {
        let e2e = start().await;
        let member = e2e.linked_member(true).await;
        e2e.resources
            .common
            .repos
            .notification_doors
            .set_door(
                member.home_tenant,
                member.user_id,
                NotificationRoom::Personal,
                NotificationDoor::App,
                Timestamp::now() - Elapsed::days(1),
            )
            .await
            .unwrap();
        hold_a_verdict(&e2e, &member).await;
        let lead_in = lead_in(&e2e, &member).await;

        e2e.send_dm(&member, "Salut, je viens de lier Telegram")
            .await;
        settle(&e2e).await;

        let bodies = sent_bodies(&e2e);
        assert!(
            bodies.iter().any(|body| body.contains(REPLY)),
            "the DM's turn was served: {bodies:?}"
        );
        assert!(
            held_sends(&bodies, &lead_in).is_empty(),
            "bug: a post the athlete's door kept in the app followed them to a chat: {bodies:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_second_message_does_not_send_it_again() {
        let e2e = start().await;
        let member = member_with_a_closed_whatsapp(&e2e).await;
        hold_a_verdict(&e2e, &member).await;
        let lead_in = lead_in(&e2e, &member).await;

        e2e.send_dm(&member, "Salut").await;
        settle(&e2e).await;
        e2e.send_dm(&member, "Et pour demain ?").await;
        settle(&e2e).await;

        let bodies = sent_bodies(&e2e);
        assert_eq!(
            held_sends(&bodies, &lead_in).len(),
            1,
            "bug: two messages sent the held post twice: {bodies:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_post_read_in_the_app_does_not_follow() {
        let e2e = start().await;
        let member = member_with_a_closed_whatsapp(&e2e).await;
        hold_a_verdict(&e2e, &member).await;
        let (thread, _) = held_verdict(&e2e, &member).await;
        e2e.resources
            .common
            .repos
            .chat
            .mark_conversation_read(
                &thread,
                &member.user_id.to_string(),
                member.home_tenant,
                None,
            )
            .await
            .unwrap();
        let lead_in = lead_in(&e2e, &member).await;

        e2e.send_dm(&member, "Salut").await;
        settle(&e2e).await;

        let bodies = sent_bodies(&e2e);
        assert!(
            held_sends(&bodies, &lead_in).is_empty(),
            "bug: a post the athlete read in the app followed them: {bodies:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_post_held_yesterday_does_not_follow() {
        let e2e = start().await;
        let member = member_with_a_closed_whatsapp(&e2e).await;
        hold_a_verdict(&e2e, &member).await;
        held_yesterday(&e2e, &member).await;
        let lead_in = lead_in(&e2e, &member).await;

        e2e.send_dm(&member, "Salut").await;
        settle(&e2e).await;

        let bodies = sent_bodies(&e2e);
        assert!(
            held_sends(&bodies, &lead_in).is_empty(),
            "bug: a post held on an earlier day followed the athlete: {bodies:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_group_chat_gets_none_and_the_dm_still_does() {
        let e2e = start().await;
        let member = member_with_a_closed_whatsapp(&e2e).await;
        hold_a_verdict(&e2e, &member).await;
        let lead_in = lead_in(&e2e, &member).await;
        let room = RoomE2e::bind_room(
            Arc::clone(&e2e),
            ROOM_CHAT_ID,
            GroupRespondMode::All,
            &member,
        )
        .await;

        room.send_room_addressed(&member, "Salut le groupe").await;
        settle(&e2e).await;
        let bodies = sent_bodies(&e2e);
        assert!(
            bodies.iter().any(|body| body.contains(REPLY)),
            "the room's turn was served: {bodies:?}"
        );
        assert!(
            held_sends(&bodies, &lead_in).is_empty(),
            "bug: a post held for one athlete followed them into a group's chat: {bodies:?}"
        );

        e2e.send_dm(&member, "Salut").await;
        settle(&e2e).await;
        let bodies = sent_bodies(&e2e);
        assert_eq!(
            held_sends(&bodies, &lead_in).len(),
            1,
            "bug: the group's turn spent the post the athlete's DM was owed: {bodies:?}"
        );
    }

    /// A record two days old can follow no one in any zone: the next post
    /// held for the athlete clears it, so an athlete who never writes on a
    /// DM again does not keep one per post.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn holding_a_post_clears_records_older_than_two_days() {
        let e2e = start().await;
        let member = member_with_a_closed_whatsapp(&e2e).await;
        hold_a_verdict(&e2e, &member).await;
        held_back(&e2e, &member, Elapsed::hours(49)).await;

        hold_a_verdict(&e2e, &member).await;

        let recorded = e2e
            .resources
            .common
            .repos
            .platform_post_claims
            .unposted_platform_posts(member.home_tenant, member.user_id, HELD_POST)
            .await
            .unwrap();
        assert_eq!(
            recorded.len(),
            1,
            "bug: the record held two days ago was not cleared by the next one: {recorded:?}"
        );
        assert!(
            recorded[0].claimed_at > Timestamp::now() - Elapsed::hours(1),
            "the record left is the one just held: {recorded:?}"
        );
    }

    /// A check-in held off a closed chat lands in the app and is not recorded
    /// to follow: a DM written the same day is its answer already.
    #[tokio::test]
    async fn a_held_check_in_is_not_recorded_to_follow() {
        let fx = check_in_post_test::fixture(RecordingPost::posting(true)).await;
        let (user_id, tenant_id) =
            check_in_post_test::athlete(&fx, Some(CheckInCadence::Weekly), None).await;
        check_in_post_test::whatsapp_dm(
            &fx,
            user_id,
            tenant_id,
            check_in_post_test::at(0, 8, 0) - Elapsed::hours(30),
        )
        .await;

        fx.run(
            check_in_post_test::at(0, 0, 0),
            check_in_post_test::at(0, 9, 0),
        )
        .await;

        let asked = check_in_post_test::asked_for(&fx, user_id);
        assert_eq!(asked.len(), 1, "the check-in posted once: {asked:?}");
        assert_eq!(
            asked[0].surface,
            PostSurface::InApp,
            "the closed window held the check-in into the app"
        );
        let recorded = fx
            .resources
            .common
            .repos
            .platform_post_claims
            .unposted_platform_posts(tenant_id, user_id, HELD_POST)
            .await
            .unwrap();
        assert!(
            recorded.is_empty(),
            "bug: a check-in was recorded to follow the athlete to a chat: {recorded:?}"
        );
    }
}
