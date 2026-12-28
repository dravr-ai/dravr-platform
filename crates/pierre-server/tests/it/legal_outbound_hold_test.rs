// ABOUTME: An account refused for the Terms it owes is held from proactive posts, notification doors and coach reads
// ABOUTME: An account created before the gate that owes them, and a new one that accepted, are still served (carnet#1081, phase C1)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The outbound hold
//!
//! An account created since the gate that never accepted the Terms of
//! Service and the Privacy Policy is `blocking`: what Dravr sends it on its
//! own initiative and what a coach reads of it are held until it accepts.
//! Each stop is checked three ways: the blocking account is held, an account
//! created before the gate that owes the acceptance is still served (it is
//! asked, never refused), and a new account that accepted is served.
//!
//! The What's New contact, the fourth stop, is checked in `whats_new_email`,
//! beside the Resend stand-in it is read back from.

use crate::common;
use crate::legal_gate::{accepting_athlete, existing_owing_athlete, owing_athlete, Athlete};

use std::sync::Arc;

use pierre_auth::user_status::LegalGate;
use pierre_mcp_server::mcp::resources::ServerContext;

/// The three accounts every stop is checked against: `(label, account,
/// held)`.
async fn the_three_accounts(
    resources: &ServerContext,
    stop: &str,
) -> [(&'static str, Athlete, bool); 3] {
    [
        (
            "a new account that never accepted",
            owing_athlete(resources, &format!("{stop}-new")).await,
            true,
        ),
        (
            "an account created before the gate that owes the acceptance",
            existing_owing_athlete(resources, &format!("{stop}-existing")).await,
            false,
        ),
        (
            "a new account that accepted",
            accepting_athlete(resources, &format!("{stop}-accepted")).await,
            false,
        ),
    ]
}

/// The gate's answer over the server's own acceptance store: only the new
/// account that never accepted is held.
#[tokio::test]
async fn only_a_blocking_account_is_held() {
    let resources = common::create_test_server_resources().await.unwrap();
    let gate = LegalGate::new(Arc::clone(&resources.common.repos.legal_acceptances));
    for (label, athlete, held) in the_three_accounts(&resources, "holds").await {
        assert_eq!(
            gate.holds(athlete.user.id).await.unwrap(),
            held,
            "bug: {label} is held: {}",
            !held
        );
    }
}

/// The notification door: a blocking account's linked chat is not told; the
/// others are reached as their door says. Its phone is not pushed either, by
/// the push's own account check (`push` below).
#[cfg(all(feature = "client-notifications", feature = "client-messaging"))]
mod door {
    use super::the_three_accounts;
    use crate::common;
    use crate::legal_gate::Athlete;
    use crate::messaging_fixtures::seed_channel_link;

    use std::sync::Arc;

    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::{DoorReach, DoorTopic, NotificationDoor, NotificationRoom};
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_notifications::{DoorGate, TenantId as CommTenantId};
    use pierre_services::notification_door::DoorResolver;

    /// Where a message in `athlete`'s own room reaches them, once they link
    /// a Telegram identity and choose `door` for it: with no door chosen,
    /// both are open.
    async fn reach(
        resources: &ServerContext,
        athlete: &Athlete,
        door: Option<NotificationDoor>,
    ) -> DoorReach {
        seed_channel_link(
            &resources.agent.database,
            &athlete.user.id.to_string(),
            athlete.tenant_id,
            "telegram",
            &format!("tg-{}", athlete.user.id),
        )
        .await;
        let resolver = DoorResolver::new(Arc::clone(&resources.common.repos));
        if let Some(door) = door {
            resolver
                .choose(
                    athlete.user.id,
                    athlete.tenant_id,
                    NotificationRoom::Personal,
                    door,
                    Timestamp::now(),
                )
                .await
                .unwrap();
        }
        resolver
            .reach(
                athlete.user.id,
                CommTenantId(athlete.tenant_id.as_uuid()),
                NotificationRoom::Personal,
                DoorTopic::Message,
            )
            .await
    }

    #[tokio::test]
    async fn a_blocking_account_is_not_told_in_its_chat() {
        let resources = common::create_test_server_resources().await.unwrap();
        for (label, athlete, held) in the_three_accounts(&resources, "door").await {
            assert_eq!(
                reach(&resources, &athlete, None).await,
                DoorReach {
                    app: true,
                    chat: !held
                },
                "bug: {label}'s doors"
            );
        }
    }

    #[tokio::test]
    async fn a_blocking_account_whose_door_is_its_chat_is_told_nowhere() {
        let resources = common::create_test_server_resources().await.unwrap();
        for (label, athlete, held) in the_three_accounts(&resources, "chat-door").await {
            assert_eq!(
                reach(&resources, &athlete, Some(NotificationDoor::Chat)).await,
                DoorReach {
                    app: false,
                    chat: !held
                },
                "bug: {label}'s doors when its door is its chat"
            );
        }
    }
}

/// The phone push: every APNs push asks the account check before any device
/// is read, and a blocking account is not open to it (carnet#1081).
#[cfg(feature = "client-notifications")]
mod push {
    use super::the_three_accounts;
    use crate::common;

    use std::sync::Arc;

    use pierre_notifications::DeviceSignIns;
    use pierre_services::device_sign_ins::SessionFamilies;

    #[tokio::test]
    async fn a_blocking_account_is_not_pushed() {
        let resources = common::create_test_server_resources().await.unwrap();
        let sign_ins = SessionFamilies::new(Arc::clone(&resources.common.repos));
        for (label, athlete, held) in the_three_accounts(&resources, "push").await {
            assert_eq!(
                sign_ins.account_open(athlete.user.id).await.unwrap(),
                !held,
                "bug: whether {label}'s phone is pushed"
            );
        }
    }
}

/// The coach's and the room's reads: a blocking athlete is refused to the
/// coach with its own reason, the roster names them `terms_pending` with
/// nothing shared, and no fellow member reads their data either.
#[cfg(feature = "tools-groups")]
mod coach_reads {
    use super::the_three_accounts;
    use crate::common;
    use crate::helpers::coach_roster_fixtures::{
        coach, coached_group, get, group_agent, join, router, row,
    };

    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::{CarriedRead, UpdateGroupRequest};
    use pierre_database::repositories::CoachReadSurface;
    use pierre_services::coach_sharing::sharing_coaches;
    use pierre_services::coached_athlete::coached_athlete_access;
    use pierre_services::member_reads::{readable_keys, readable_members, Reader};
    use pierre_tool_runtime::coach_group_view::record_peer_view;

    /// The room's peer view: with the group's peer switch on and every member
    /// sharing with it, no one reads the peer-shared training of a blocking
    /// member, neither the group's coach, as the coaching gates refuse them,
    /// nor a live member of the room (carnet#1081).
    #[tokio::test]
    async fn no_one_reads_a_blocking_member_through_the_rooms_peer_view() {
        let res = common::create_test_server_resources().await.unwrap();
        let repos = &res.common.repos;
        let casey = coach(&res, "casey@legal-room.test", "Casey Coach").await;
        let agent = group_agent(&res, &casey).await;
        let group = coached_group(&res, casey.tenant, casey.id, &agent, "Squad").await;
        let peer_switch_on = UpdateGroupRequest {
            name: None,
            description: None,
            agent_id: None,
            peer_data_sharing: Some(true),
            respond_mode: None,
            digest_mode: None,
            is_active: None,
        };
        let updated = repos
            .groups
            .update_group(&group.to_string(), casey.tenant, &peer_switch_on, None)
            .await
            .unwrap();
        assert!(
            updated.is_some_and(|stored| stored.peer_data_sharing),
            "bug: the group's peer switch did not turn on"
        );
        let athletes = the_three_accounts(&res, "room").await;
        for (label, athlete, _) in &athletes {
            join(&res, group, athlete.user.id, athlete.tenant_id, true).await;
            let shares = repos
                .groups
                .update_peer_sharing_consent(&group.to_string(), athlete.user.id, true)
                .await
                .unwrap();
            assert!(shares, "bug: {label} does not share with the room");
        }

        for (label, athlete, held) in &athletes {
            let key = CarriedRead::peer(athlete.user.id, Some(group)).key();
            let read = readable_keys(repos, Reader::Person(casey.id), &[key])
                .await
                .unwrap();
            assert_eq!(
                read.is_empty(),
                *held,
                "bug: the coach's read of {label}'s training through the room: {read:?}"
            );
        }

        // A live member who accepted reads the others: the stored rows, the
        // per-member rule of a row from before carried reads, and the room's
        // member cards and analytics (the peer view).
        let (_, reader, _) = &athletes[2];
        for (label, athlete, held) in &athletes[..2] {
            let key = CarriedRead::peer(athlete.user.id, Some(group)).key();
            let read = readable_keys(repos, Reader::Person(reader.user.id), &[key])
                .await
                .unwrap();
            assert_eq!(
                read.is_empty(),
                *held,
                "bug: a live member's read of {label}'s training through the room: {read:?}"
            );
            let legacy = readable_members(repos, reader.user.id, Some(group), &[athlete.user.id])
                .await
                .unwrap();
            assert_eq!(
                legacy.is_empty(),
                *held,
                "bug: a live member's read of {label} by the per-member rule"
            );
        }
        let stored = repos
            .groups
            .get_group(&group.to_string(), casey.tenant)
            .await
            .unwrap()
            .unwrap();
        let members = repos.groups.list_members(&group.to_string()).await.unwrap();
        let shown = record_peer_view(
            repos,
            &stored,
            &members,
            reader.user.id,
            CoachReadSurface::GroupRoom,
        )
        .await
        .unwrap();
        for (label, athlete, held) in &athletes {
            assert_eq!(
                shown.iter().any(|member| member.user_id == athlete.user.id),
                !*held,
                "bug: whether the room's peer view shows {label}"
            );
        }

        // A member who owes the Terms is still one, and a manager among them
        // is sent the weekly digest: their read is on the others' record too.
        let (_, owing, _) = &athletes[0];
        record_peer_view(
            repos,
            &stored,
            &members,
            owing.user.id,
            CoachReadSurface::WeeklyDigest,
        )
        .await
        .unwrap();
        let recorded = repos
            .peer_data_reads
            .list_peer_reads_since(
                reader.tenant_id,
                reader.user.id,
                Timestamp::from_epoch_millis(0).unwrap(),
                10,
            )
            .await
            .unwrap();
        assert!(
            recorded.iter().any(|read| read.peer == Some(owing.user.id)),
            "bug: the read of a member who owes the Terms is on no record: {recorded:?}"
        );
    }

    /// The coaches an athlete shares with, who are told of their check-ins
    /// and failed watch pushes and whose routines fire on their activities:
    /// none for a blocking athlete (carnet#1081).
    #[tokio::test]
    async fn a_blocking_athlete_shares_with_no_coach() {
        let res = common::create_test_server_resources().await.unwrap();
        let casey = coach(&res, "casey@legal-sharing.test", "Casey Coach").await;
        let agent = group_agent(&res, &casey).await;
        let group = coached_group(&res, casey.tenant, casey.id, &agent, "Squad").await;
        for (label, athlete, held) in the_three_accounts(&res, "sharing").await {
            join(&res, group, athlete.user.id, athlete.tenant_id, true).await;
            let coaches = sharing_coaches(&res.common.repos, athlete.user.id).await;
            assert_eq!(
                coaches.is_empty(),
                held,
                "bug: the coaches {label} shares with: {}",
                coaches.len()
            );
        }
    }

    #[tokio::test]
    async fn a_blocking_athlete_is_refused_to_the_coach_and_listed_terms_pending() {
        let res = common::create_test_server_resources().await.unwrap();
        let casey = coach(&res, "casey@legal-outbound.test", "Casey Coach").await;
        let agent = group_agent(&res, &casey).await;
        let group = coached_group(&res, casey.tenant, casey.id, &agent, "Squad").await;
        let athletes = the_three_accounts(&res, "coach").await;
        for (_, athlete, _) in &athletes {
            join(&res, group, athlete.user.id, athlete.tenant_id, true).await;
        }

        for (label, athlete, held) in &athletes {
            let access =
                coached_athlete_access(&res.common.repos, casey.id, athlete.user.id, group)
                    .await
                    .unwrap()
                    .map(|_| ())
                    .map_err(|refusal| refusal.reason());
            let expected = if *held {
                Err("athlete_owes_terms")
            } else {
                Ok(())
            };
            assert_eq!(access, expected, "bug: the coach's read of {label}");
        }

        let (status, page) = get(&router(&res), "/api/coach/roster", &casey.auth).await;
        assert_eq!(status, 200, "{page:#}");
        for (label, athlete, held) in &athletes {
            let listed = row(&page, athlete.user.id)
                .unwrap_or_else(|| panic!("bug: {label} is missing from the roster: {page:#}"));
            let status = listed["status"].as_str().unwrap_or_default();
            if *held {
                assert_eq!(status, "terms_pending", "bug: {label}'s row: {listed:#}");
                for key in ["training", "plan", "plan_thread", "agent_replies"] {
                    assert!(
                        listed.get(key).is_none(),
                        "bug: {key} leaked for {label}: {listed:#}"
                    );
                }
            } else {
                assert!(
                    ["shared", "no_source"].contains(&status),
                    "bug: {label} shares with the coach: {listed:#}"
                );
            }
        }
    }
}

/// A proactive post, end to end through the coach's first post once data
/// lands: a blocking account gets no turn and keeps the post owed, so the
/// landing after its acceptance posts.
#[cfg(all(feature = "client-messaging", feature = "health-sync"))]
mod posts {
    use super::the_three_accounts;
    use crate::common;
    use crate::messaging_fixtures::{CapturingChannel, FakeResolver};
    use crate::recording_post::RecordingPost;

    use std::sync::Arc;

    use pierre_contremaitre::messaging_strings::KEY_PLATFORM_POST_FIRST_SYNC_PROMPT;
    use pierre_core::models::messaging::ChannelType;
    use pierre_core::models::SUPPORTED_LOCALES;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::services::first_sync_post::FirstSyncPoster;
    use pierre_routes_auth::FirstSyncHook;
    use pierre_test_support::account::accept_current_terms;

    /// A server whose catalogue carries the first-sync instruction, so a
    /// served account's post has words to run on.
    async fn server() -> Arc<ServerContext> {
        let resources = common::create_test_server_resources().await.unwrap();
        for locale in SUPPORTED_LOCALES {
            resources.mcp.messaging_strings_registry.update(
                KEY_PLATFORM_POST_FIRST_SYNC_PROMPT,
                locale,
                "{0} just synced: tell the athlete what you see in their data.".to_owned(),
                String::new(),
            );
        }
        resources
    }

    /// A first-post poster over `resources` posting through `post`.
    fn poster(resources: &Arc<ServerContext>, post: &Arc<RecordingPost>) -> FirstSyncPoster {
        let channel = Arc::new(CapturingChannel::for_channel(ChannelType::WhatsApp));
        FirstSyncPoster::new(
            Arc::downgrade(resources),
            Arc::<RecordingPost>::clone(post),
            Arc::new(FakeResolver::new(channel)),
        )
    }

    #[tokio::test]
    async fn a_blocking_account_gets_no_post_until_it_accepts() {
        let resources = server().await;
        for (label, athlete, held) in the_three_accounts(&resources, "post").await {
            let post = Arc::new(RecordingPost::posting(true));
            let poster = poster(&resources, &post);
            poster
                .data_landed(athlete.user.id, athlete.tenant_id, "whoop")
                .await;
            assert_eq!(
                post.asked().len(),
                usize::from(!held),
                "bug: the first post to {label}"
            );
            if !held {
                continue;
            }

            accept_current_terms(&resources.common.repos, athlete.user.id)
                .await
                .unwrap();
            poster
                .data_landed(athlete.user.id, athlete.tenant_id, "whoop")
                .await;
            let asked = post.asked();
            assert_eq!(
                asked.len(),
                1,
                "bug: the post withheld from {label} stays owed and goes once they accept"
            );
            assert_eq!(
                asked[0].user_id, athlete.user.id,
                "bug: the post owed to {label} went to another account"
            );
        }
    }
}

/// The backfill notifier's own writers, which reach the chat with no platform
/// post in between: a blocking account gets neither the completion push nor
/// the reconnect notice, and the others get both.
#[cfg(feature = "client-messaging")]
mod notifier {
    use super::the_three_accounts;
    use crate::common;
    use crate::messaging_fixtures::{
        seed_channel_link, seed_conversation, seed_session, strings, CapturingChannel, FakeResolver,
    };

    use std::sync::Arc;

    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::services::backfill_notifier::ServerBackfillNotifier;
    use pierre_tool_runtime::runtime::{BackfillCompletion, BackfillNotifier, ReauthRetry};

    /// The secret the notifier under test signs reconnect-link tokens with.
    const LINK_SECRET: &str = "legal-outbound-link-secret";
    /// The server root the notifier under test builds its links on.
    const BASE_URL: &str = "https://legal-outbound.example";

    /// A notifier over `resources` whose channel adapter is `channel`.
    fn notifier(
        resources: &ServerContext,
        channel: &Arc<CapturingChannel>,
    ) -> ServerBackfillNotifier {
        ServerBackfillNotifier::with_resolver(
            Arc::clone(&resources.common.repos),
            strings(),
            Arc::new(FakeResolver::new(Arc::<CapturingChannel>::clone(channel))),
            Arc::from(LINK_SECRET),
            BASE_URL.to_owned(),
        )
    }

    #[tokio::test]
    async fn a_blocking_account_gets_no_backfill_completion_push() {
        let resources = common::create_test_server_resources().await.unwrap();
        let db = &resources.agent.database;
        for (label, athlete, held) in the_three_accounts(&resources, "backfill").await {
            let owner = athlete.user.id.to_string();
            let conversation = seed_conversation(db, &owner, athlete.tenant_id).await;
            let chat = format!("tg-chat-{owner}");
            seed_session(
                db,
                &owner,
                athlete.tenant_id,
                "telegram",
                &format!("tg-user-{owner}"),
                Some(chat.as_str()),
                &conversation,
            )
            .await;
            let channel = Arc::new(CapturingChannel::default());

            notifier(&resources, &channel)
                .push_backfill_complete(BackfillCompletion::backfill(
                    athlete.user.id,
                    athlete.tenant_id,
                    &conversation,
                    "strava",
                    1_700_000_000,
                    42,
                ))
                .await;

            let sent = channel.sent.lock().unwrap().len();
            assert_eq!(
                sent,
                usize::from(!held),
                "bug: the backfill completion pushes sent to {label}"
            );
        }
    }

    #[tokio::test]
    async fn a_blocking_account_gets_no_reconnect_notice_in_its_chat() {
        let resources = common::create_test_server_resources().await.unwrap();
        for (label, athlete, held) in the_three_accounts(&resources, "reauth").await {
            // A Telegram chat it never wrote on is open: no window closes it.
            seed_channel_link(
                &resources.agent.database,
                &athlete.user.id.to_string(),
                athlete.tenant_id,
                "telegram",
                &format!("tg-reauth-{}", athlete.user.id),
            )
            .await;
            let channel = Arc::new(CapturingChannel::default());

            let reached = notifier(&resources, &channel)
                .push_reauth_to_chat(
                    athlete.user.id,
                    athlete.tenant_id,
                    "sciotte_garmin",
                    ReauthRetry::WhileFlagged,
                )
                .await;

            assert_eq!(
                reached,
                usize::from(!held),
                "bug: the chats the reconnect notice to {label} reached"
            );
            let sent = channel.sent.lock().unwrap().len();
            assert_eq!(
                sent,
                usize::from(!held),
                "bug: the reconnect notices sent to {label}"
            );
        }
    }
}
