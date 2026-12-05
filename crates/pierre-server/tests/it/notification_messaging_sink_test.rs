// ABOUTME: The notification dispatcher's chat sink — an athlete who lives in chat finally gets told
// ABOUTME: Asserts the relay fires only on accepted notifications, on the one open DM last written from

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#63: the notification dispatcher had no messaging sink.
//!
//! `dravr-commere` persists the notification row, and that is its only
//! outlet, so an athlete who talks to Dravr on Telegram or Slack and never
//! opens the app received nothing, whatever the category.
//!
//! Three things are asserted here:
//!
//! - the fan-out contract: [`NotificationService::dispatch`] runs a sink for a
//!   notification the pipeline accepted and does *not* run it for one the
//!   pipeline suppressed, so the sink can never route around a preference;
//! - the outbound resolution: every link the user has resolves once, in that
//!   link's own locale, which is what makes the sink's registry render
//!   locale-correct per channel — including a link made through the
//!   deployment bot, which is stored under the bot's tenant rather than the
//!   athlete's (carnet#439), and is sent by that bot;
//! - the relay's one chat (carnet#1948): the sink writes on the open DM the
//!   athlete last wrote from, and never on a `WhatsApp` or Messenger DM whose
//!   24-hour window closed, since Meta refuses the send.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

#[cfg(all(feature = "client-notifications", feature = "client-messaging"))]
mod sink_tests {
    use crate::common::{create_test_server_resources, create_test_tenant};
    use crate::helpers::offline_channel::OfflineSendAdapters;
    use crate::messaging_fixtures::{
        backdate_session, seed_channel_link, seed_conversation, seed_session,
    };
    use async_trait::async_trait;
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_contremaitre::messaging_strings::{
        DEFAULT_LOCALE, KEY_NOTIFICATION_CHANNEL_LINK_LABEL,
    };
    use pierre_core::models::messaging::{ChannelType, MessageContent};
    use pierre_core::models::TenantId;
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::factory::{Database, DatabaseBackend};
    use pierre_database::backends::{CreateChannelLinkParams, UpsertChannelConfigParams};
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_notifications::models::TransportPolicy as PushTransportPolicy;
    use pierre_notifications::models::{NotificationCategory, UpsertNotificationPreferenceParams};
    use pierre_notifications::{
        DispatchOutcome, DispatchRequest, EventDispatch, NotificationChannelSink,
        NotificationEvent, NotificationService, PushTier, SuppressionReason,
        TenantId as CommTenantId,
    };
    use pierre_services::channel_adapters::ChannelAdapterFactory;
    use pierre_services::messaging_broadcast::{
        linked_dm_windows, proactive_text, resolve_linked_targets, resolve_target_sender,
        LinkedChannelTarget,
    };
    use pierre_services::notification_channel_sink::MessagingChannelSink;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    /// A sink that records what it was handed, so "the sink ran" is asserted by
    /// the notification's own title and body rather than by a log line. It
    /// stands for one linked channel.
    #[derive(Default)]
    struct RecordingSink {
        seen: Mutex<Vec<(Uuid, String, String)>>,
    }

    #[async_trait]
    impl NotificationChannelSink for RecordingSink {
        async fn deliver(&self, request: &DispatchRequest) -> usize {
            self.seen.lock().unwrap().push((
                request.user_id,
                request.title.clone(),
                request.body.clone(),
            ));
            1
        }
    }

    fn request(
        user_id: Uuid,
        tenant: CommTenantId,
        category: NotificationCategory,
    ) -> DispatchRequest {
        DispatchRequest {
            user_id,
            tenant_id: tenant,
            category,
            notification_type: "agent_reply".to_owned(),
            title: "Your agent has a reply for you".to_owned(),
            body: "How did the tempo run go?".to_owned(),
            data: None,
            image_url: None,
            actions: None,
            bypass_frequency_cap: false,
            transport_policy: PushTransportPolicy::AnyTransport,
        }
    }

    /// The notification service on whichever backend the test database is —
    /// the same mapping the server performs at boot.
    fn notification_service(db: &Database) -> NotificationService {
        match db.backend() {
            DatabaseBackend::SQLite(sqlite) => {
                NotificationService::from_sqlite(sqlite.pool().clone())
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => {
                NotificationService::from_postgres(pg.pool().clone())
            }
        }
    }

    #[tokio::test]
    async fn accepted_notification_reaches_the_channel_sink() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "sink_accepted@example.com")
            .await
            .unwrap();
        let tenant = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()
            .first()
            .unwrap()
            .id;

        let sink = Arc::new(RecordingSink::default());
        let service =
            notification_service(&resources.agent.database)
                .with_channel_sink(Arc::<RecordingSink>::clone(&sink));

        let outcome = service
            .dispatch_with_tier(
                &request(
                    user.id,
                    CommTenantId(tenant.as_uuid()),
                    NotificationCategory::Coach,
                ),
                PushTier::P1,
            )
            .await
            .unwrap();
        assert!(
            matches!(outcome, DispatchOutcome::PersistedNoDevices { .. }),
            "the row is persisted, and no device is pushed: {outcome:?}"
        );

        let seen = sink.seen.lock().unwrap().clone();
        assert_eq!(
            seen.len(),
            1,
            "an accepted notification runs the channel sink exactly once"
        );
        assert_eq!(seen[0].0, user.id);
        assert_eq!(seen[0].1, "Your agent has a reply for you");
        assert_eq!(seen[0].2, "How did the tempo run go?");
    }

    #[tokio::test]
    async fn suppressed_notification_never_reaches_the_channel_sink() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "sink_suppressed@example.com")
            .await
            .unwrap();
        let tenant = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()
            .first()
            .unwrap()
            .id;

        let sink = Arc::new(RecordingSink::default());
        let service =
            notification_service(&resources.agent.database)
                .with_channel_sink(Arc::<RecordingSink>::clone(&sink));

        // The athlete turned the category off. Messaging must respect that —
        // a sink that routed around it would be a second delivery ladder with
        // no preference of its own.
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id: CommTenantId(tenant.as_uuid()),
                category: NotificationCategory::Coach.as_str().to_owned(),
                enabled: false,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: None,
            })
            .await
            .unwrap();

        let outcome = service
            .dispatch_with_tier(
                &request(
                    user.id,
                    CommTenantId(tenant.as_uuid()),
                    NotificationCategory::Coach,
                ),
                PushTier::P1,
            )
            .await
            .unwrap();
        assert!(
            matches!(
                outcome,
                DispatchOutcome::Suppressed(SuppressionReason::CategoryDisabled)
            ),
            "the disabled category suppresses the notification: {outcome:?}"
        );
        assert_eq!(
            sink.seen.lock().unwrap().len(),
            0,
            "a suppressed notification must not reach any platform sink"
        );
    }

    /// The outbound half: every link the user holds is resolved once, with its
    /// own locale, which is what lets the sink render one registry key into two
    /// languages for one athlete.
    ///
    /// Stops at the resolution: the send itself, through the context's
    /// adapter factory, is driven by `startup_channel_egress_test`.
    #[tokio::test]
    async fn linked_channels_resolve_once_each_in_their_own_locale() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "sink_links@example.com")
            .await
            .unwrap();
        let tenant = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()
            .first()
            .unwrap()
            .id;
        let messaging = resources.common.repos.messaging.as_ref();

        for channel in ["telegram", "slack"] {
            let link_id = Uuid::new_v4().to_string();
            messaging
                .create_channel_link(&CreateChannelLinkParams {
                    id: &link_id,
                    tenant_id: tenant,
                    user_id: &user.id.to_string(),
                    channel_type: channel,
                    channel_user_id: &format!("{channel}-user"),
                    display_name: Some("Test Athlete"),
                })
                .await
                .unwrap();
        }
        // One link speaks English; the other keeps the default locale.
        messaging
            .set_channel_link_locale(tenant, &user.id.to_string(), "telegram", Some("en"))
            .await
            .unwrap();

        let mut targets = resolve_linked_targets(messaging, user.id).await;
        targets.sort_by(|a, b| a.recipient_id.cmp(&b.recipient_id));

        assert_eq!(
            targets,
            vec![
                LinkedChannelTarget {
                    channel_type: ChannelType::Slack,
                    recipient_id: "slack-user".to_owned(),
                    locale: DEFAULT_LOCALE.to_owned(),
                    tenant_id: tenant,
                },
                LinkedChannelTarget {
                    channel_type: ChannelType::Telegram,
                    recipient_id: "telegram-user".to_owned(),
                    locale: "en".to_owned(),
                    tenant_id: tenant,
                },
            ],
            "both linked channels resolve, each carrying its own locale"
        );
    }

    /// `dispatch_event` reports how many linked channels the sink reached: one
    /// here, and zero for the production messaging sink when the athlete links
    /// no channel, or when their settings suppress the notification — so a
    /// persisted row alone never reads as the athlete having been told.
    #[tokio::test]
    async fn dispatch_event_reports_the_channels_it_reached() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "sink_reach@example.com")
            .await
            .unwrap();
        let tenant = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()
            .first()
            .unwrap()
            .id;
        let event = EventDispatch {
            user_id: user.id,
            tenant_id: CommTenantId(tenant.as_uuid()),
            category: NotificationCategory::Coach,
            event: NotificationEvent::SeatReleaseWarning,
            params: json!({ "provider_name": "Strava", "idle_days": "12", "days_left": "3" }),
            route: json!({ "screen": "connections" }),
            actions: None,
            bypass_frequency_cap: false,
            transport_policy: TransportPolicy::AnyTransport,
        };

        let sink = Arc::new(RecordingSink::default());
        let linked =
            notification_service(&resources.agent.database)
                .with_channel_sink(Arc::<RecordingSink>::clone(&sink));
        let delivery = linked.dispatch_event(&event, PushTier::P1).await.unwrap();
        assert_eq!(delivery.channels, 1, "{delivery:?}");
        assert!(delivery.reached_outside_the_app());

        let production = notification_service(&resources.agent.database).with_channel_sink(
            Arc::new(MessagingChannelSink::new(
                Arc::clone(&resources.common.repos),
                Arc::clone(&resources.mcp.messaging_strings_registry),
                Arc::clone(&resources.mcp.channel_adapters),
                None,
            )),
        );
        let unlinked = production
            .dispatch_event(&event, PushTier::P1)
            .await
            .unwrap();
        assert!(
            matches!(unlinked.outcome, DispatchOutcome::PersistedNoDevices { .. }),
            "{unlinked:?}"
        );
        assert_eq!(unlinked.channels, 0, "no link, no channel reached");
        assert!(!unlinked.reached_outside_the_app());

        linked
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id: CommTenantId(tenant.as_uuid()),
                category: NotificationCategory::Coach.as_str().to_owned(),
                enabled: false,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: None,
            })
            .await
            .unwrap();
        let suppressed = linked.dispatch_event(&event, PushTier::P1).await.unwrap();
        assert!(
            matches!(
                suppressed.outcome,
                DispatchOutcome::Suppressed(SuppressionReason::CategoryDisabled)
            ),
            "{suppressed:?}"
        );
        assert_eq!(suppressed.channels, 0);
        assert!(!suppressed.reached_outside_the_app());
        assert_eq!(
            sink.seen.lock().unwrap().len(),
            1,
            "the sink ran once, unsuppressed"
        );
    }

    /// carnet#439: the deployment bot is configured under the admin's tenant,
    /// and ingress stores every link it makes under that bot tenant, while a
    /// self-registered athlete lives in a personal tenant. A notification
    /// raised in the athlete's tenant must still reach that chat, through the
    /// bot that holds it — and never reach another user's chat on the same bot.
    ///
    /// Stops at the resolution and the bot's config, like the test above: the
    /// send is driven by `startup_channel_egress_test`.
    #[tokio::test]
    async fn a_bot_made_link_under_another_tenant_is_reached_through_that_bot() {
        let resources = create_test_server_resources().await.unwrap();
        let messaging = resources.common.repos.messaging.as_ref();
        let tenants = &resources.common.repos.tenants;

        let (bot_admin, _) = create_test_tenant(&resources, "sink_bot_admin@example.com")
            .await
            .unwrap();
        let bot_tenant = tenants.list_for_user(bot_admin.id).await.unwrap()[0].id;
        let (athlete, _) = create_test_tenant(&resources, "sink_bot_athlete@example.com")
            .await
            .unwrap();
        let athlete_tenant = tenants.list_for_user(athlete.id).await.unwrap()[0].id;
        let (other, _) = create_test_tenant(&resources, "sink_bot_other@example.com")
            .await
            .unwrap();
        assert_ne!(
            athlete_tenant, bot_tenant,
            "the athlete lives apart from the bot"
        );

        // The deployment's Telegram bot, under the admin's tenant only.
        messaging
            .upsert_channel_config(&UpsertChannelConfigParams {
                id: &Uuid::new_v4().to_string(),
                tenant_id: bot_tenant,
                channel_type: "telegram",
                api_key: None,
                api_secret: None,
                webhook_secret: Some("sink_bot_secret"),
                verify_token: None,
                account_id: None,
                phone_number: None,
                bot_token: Some("439:sink-deployment-bot"),
                is_active: true,
            })
            .await
            .unwrap();
        assert!(messaging
            .mark_channel_config_platform_scope(bot_tenant, "telegram")
            .await
            .unwrap());

        // Both chats were opened with that bot, so both links live under it.
        for (user_id, chat) in [(athlete.id, "tg-athlete-439"), (other.id, "tg-other-439")] {
            messaging
                .create_channel_link(&CreateChannelLinkParams {
                    id: &Uuid::new_v4().to_string(),
                    tenant_id: bot_tenant,
                    user_id: &user_id.to_string(),
                    channel_type: "telegram",
                    channel_user_id: chat,
                    display_name: None,
                })
                .await
                .unwrap();
        }
        messaging
            .set_channel_link_locale(bot_tenant, &athlete.id.to_string(), "telegram", Some("fr"))
            .await
            .unwrap();

        let targets = resolve_linked_targets(messaging, athlete.id).await;
        assert_eq!(
            targets,
            vec![LinkedChannelTarget {
                channel_type: ChannelType::Telegram,
                recipient_id: "tg-athlete-439".to_owned(),
                locale: "fr".to_owned(),
                tenant_id: bot_tenant,
            }],
            "the athlete's bot-made link is their one target, carrying the bot's tenant"
        );

        // The sender is the bot that holds the chat, resolved by the same call
        // `send_to_linked_channels` makes: its config under the link's tenant.
        let adapters = resources.mcp.channel_adapters.as_ref();
        let (_, sender) = resolve_target_sender(messaging, adapters, &targets[0])
            .await
            .expect("the bot that holds the chat sends to it");
        assert_eq!(sender.tenant_id, bot_tenant.to_string());
        assert_eq!(sender.bot_token.as_deref(), Some("439:sink-deployment-bot"));
        assert_eq!(sender.channel_type, ChannelType::Telegram);

        // Scoped to the athlete's own tenant, the same chat has no bot to send
        // it: that is the read this path used to make, and it reached nothing.
        let athlete_scoped = LinkedChannelTarget {
            tenant_id: athlete_tenant,
            ..targets[0].clone()
        };
        assert!(resolve_target_sender(messaging, adapters, &athlete_scoped)
            .await
            .is_none());

        // The other user on the same bot resolves to their own chat only.
        let other_targets = resolve_linked_targets(messaging, other.id).await;
        let recipients: Vec<&str> = other_targets
            .iter()
            .map(|t| t.recipient_id.as_str())
            .collect();
        assert_eq!(recipients, vec!["tg-other-439"]);
    }

    /// An athlete with no linked channel resolves to nothing — that is an app-
    /// only user, not a failure.
    #[tokio::test]
    async fn an_unlinked_athlete_resolves_to_no_channels() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "sink_unlinked@example.com")
            .await
            .unwrap();

        let targets =
            resolve_linked_targets(resources.common.repos.messaging.as_ref(), user.id).await;
        assert!(
            targets.is_empty(),
            "an athlete with no channel link has nowhere to be messaged: {targets:?}"
        );
    }

    /// The athlete's first tenant: where their DM sessions and links live.
    async fn own_tenant(resources: &ServerContext, user_id: Uuid) -> TenantId {
        resources
            .common
            .repos
            .tenants
            .list_for_user(user_id)
            .await
            .unwrap()[0]
            .id
    }

    /// A DM the athlete wrote on at `last_inbound`, stored as ingress stores
    /// it: the session keyed on the chat id its channel reports and recorded
    /// as a direct message, and the link holding the athlete's id there.
    async fn seed_dm(
        resources: &ServerContext,
        user_id: Uuid,
        tenant: TenantId,
        (channel, sender, chat_id): (&str, &str, Option<&str>),
        last_inbound: Timestamp,
    ) {
        let db = &resources.agent.database;
        let user = user_id.to_string();
        let conversation = seed_conversation(db, &user, tenant).await;
        let session =
            seed_session(db, &user, tenant, channel, sender, chat_id, &conversation).await;
        resources
            .common
            .repos
            .messaging
            .record_session_chat(tenant, &session, true)
            .await
            .unwrap();
        seed_channel_link(db, &user, tenant, channel, sender).await;
        backdate_session(db, &session, last_inbound).await;
    }

    const TELEGRAM_DM: (&str, &str, Option<&str>) = ("telegram", "5550004", Some("5550004"));
    const SLACK_DM: (&str, &str, Option<&str>) = ("slack", "U1948SLACK", Some("D1948SLACK"));
    const WHATSAPP_DM: (&str, &str, Option<&str>) = ("whatsapp", "+15550002", None);

    /// The bot `channel` is sent through, configured under `tenant` with a
    /// fixture credential.
    async fn configure_bot(resources: &ServerContext, tenant: TenantId, channel: &str) {
        let (api_key, bot_token, phone_number) = match channel {
            "telegram" => (None, Some("1948:sink-telegram-bot"), None),
            "slack" => (Some("xoxb-sink-1948"), None, None),
            "whatsapp" => (Some("wa-sink-1948-token"), None, Some("1948000000000001")),
            other => panic!("no fixture bot for {other}"),
        };
        resources
            .common
            .repos
            .messaging
            .upsert_channel_config(&UpsertChannelConfigParams {
                id: &Uuid::new_v4().to_string(),
                tenant_id: tenant,
                channel_type: channel,
                api_key,
                api_secret: None,
                webhook_secret: Some("sink-1948-secret"),
                verify_token: None,
                account_id: None,
                phone_number,
                bot_token,
                is_active: true,
            })
            .await
            .unwrap();
    }

    /// The app's address the sink writes thread links under, in these tests.
    const APP_URL: &str = "https://app.dravr.test";

    /// The production sink, sending through `adapters`, with the app at
    /// [`APP_URL`].
    fn messaging_sink(
        resources: &ServerContext,
        adapters: Arc<dyn ChannelAdapterFactory>,
    ) -> MessagingChannelSink {
        MessagingChannelSink::new(
            Arc::clone(&resources.common.repos),
            Arc::clone(&resources.mcp.messaging_strings_registry),
            adapters,
            Some(APP_URL.to_owned()),
        )
    }

    /// carnet#1948: the linked DMs split by Meta's window, the one the athlete
    /// last wrote from first. A link never written on is open only where no
    /// window applies, after every DM with a message; on Messenger it is
    /// neither open nor held, only listed as never written on.
    #[tokio::test]
    async fn linked_dms_split_by_window_newest_inbound_first() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "sink_windows@example.com")
            .await
            .unwrap();
        let tenant = own_tenant(&resources, user.id).await;
        let now = Timestamp::now();
        seed_dm(
            &resources,
            user.id,
            tenant,
            TELEGRAM_DM,
            now - Elapsed::hours(5),
        )
        .await;
        seed_dm(
            &resources,
            user.id,
            tenant,
            SLACK_DM,
            now - Elapsed::hours(1),
        )
        .await;
        seed_dm(
            &resources,
            user.id,
            tenant,
            WHATSAPP_DM,
            now - Elapsed::hours(30),
        )
        .await;
        let db = &resources.agent.database;
        let user_str = user.id.to_string();
        seed_channel_link(db, &user_str, tenant, "discord", "1948discord").await;
        seed_channel_link(db, &user_str, tenant, "messenger", "7700112233445566").await;

        let windows = linked_dm_windows(
            resources.common.repos.messaging.as_ref(),
            user.id,
            tenant,
            now,
        )
        .await;

        let open: Vec<(ChannelType, bool)> = windows
            .open
            .iter()
            .map(|dm| (dm.target.channel_type, dm.session.is_some()))
            .collect();
        assert_eq!(
            open,
            vec![
                (ChannelType::Slack, true),
                (ChannelType::Telegram, true),
                (ChannelType::Discord, false),
            ],
            "open DMs come newest inbound first; Discord, never written on, comes last"
        );
        assert_eq!(
            windows.held,
            vec![ChannelType::WhatsApp],
            "the WhatsApp DM last written 30 hours ago is held; Messenger, never written on, is not a DM at all"
        );
        assert_eq!(
            windows.unwritten,
            vec![ChannelType::Messenger],
            "Messenger, linked and never written on, is listed apart"
        );
    }

    /// carnet#1948: a notification is relayed to one chat, the open DM the
    /// athlete last wrote from, and not to every linked one.
    #[tokio::test]
    async fn the_relay_goes_to_the_open_dm_last_written_from_only() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "sink_one_dm@example.com")
            .await
            .unwrap();
        let tenant = own_tenant(&resources, user.id).await;
        let now = Timestamp::now();
        for channel in ["telegram", "slack"] {
            configure_bot(&resources, tenant, channel).await;
        }
        seed_dm(
            &resources,
            user.id,
            tenant,
            TELEGRAM_DM,
            now - Elapsed::hours(5),
        )
        .await;
        seed_dm(
            &resources,
            user.id,
            tenant,
            SLACK_DM,
            now - Elapsed::hours(1),
        )
        .await;

        let offline = Arc::new(OfflineSendAdapters::default());
        let sink = messaging_sink(&resources, Arc::<OfflineSendAdapters>::clone(&offline));
        let delivered = sink
            .deliver(&request(
                user.id,
                CommTenantId(tenant.as_uuid()),
                NotificationCategory::Coach,
            ))
            .await;

        assert_eq!(delivered, 1, "one chat took the relay");
        let reached: Vec<(ChannelType, String)> = offline
            .sends()
            .into_iter()
            .map(|message| (message.channel_type, message.recipient_id))
            .collect();
        assert_eq!(
            reached,
            vec![(ChannelType::Slack, "U1948SLACK".to_owned())],
            "only the Slack DM, written an hour ago, gets the relay; the Telegram DM is left alone"
        );
    }

    /// The thread every link in these tests opens.
    const THREAD: &str = "conv-1948";

    /// The relay of a notification about [`THREAD`], as an insight or an
    /// agent message routes it.
    fn about_the_thread(user_id: Uuid, tenant: TenantId) -> DispatchRequest {
        DispatchRequest {
            data: Some(json!({ "screen": "coach", "action": "chat", "id": THREAD })),
            ..request(
                user_id,
                CommTenantId(tenant.as_uuid()),
                NotificationCategory::Coach,
            )
        }
    }

    /// An athlete with one DM on `dm`, written an hour ago, through a
    /// configured bot: the sink's one open chat.
    async fn athlete_on(
        resources: &ServerContext,
        email: &str,
        dm: (&str, &str, Option<&str>),
    ) -> (Uuid, TenantId) {
        let (user, _token) = create_test_tenant(resources, email).await.unwrap();
        let tenant = own_tenant(resources, user.id).await;
        configure_bot(resources, tenant, dm.0).await;
        seed_dm(
            resources,
            user.id,
            tenant,
            dm,
            Timestamp::now() - Elapsed::hours(1),
        )
        .await;
        (user.id, tenant)
    }

    /// carnet#1948: on Telegram a relay about a thread is a card whose
    /// button opens that thread in the app.
    #[tokio::test]
    async fn telegram_opens_the_thread_from_a_button() {
        let resources = create_test_server_resources().await.unwrap();
        let (user_id, tenant) =
            athlete_on(&resources, "sink_link_tg@example.com", TELEGRAM_DM).await;
        let offline = Arc::new(OfflineSendAdapters::default());
        let sink = messaging_sink(&resources, Arc::<OfflineSendAdapters>::clone(&offline));

        let request = about_the_thread(user_id, tenant);
        assert_eq!(
            sink.deliver(&request).await,
            1,
            "the Telegram DM took the relay"
        );

        let targets =
            resolve_linked_targets(resources.common.repos.messaging.as_ref(), user_id).await;
        let label = resources
            .mcp
            .messaging_strings_registry
            .get(KEY_NOTIFICATION_CHANNEL_LINK_LABEL, &targets[0].locale);
        let sends = offline.sends();
        assert_eq!(sends.len(), 1, "one message: {sends:?}");
        match &sends[0].content {
            MessageContent::Card {
                title,
                body,
                actions,
            } => {
                assert_eq!(
                    (title.as_str(), body.as_str()),
                    (request.title.as_str(), request.body.as_str()),
                    "the card reads the notification"
                );
                let opens: Vec<(&str, &str, &str)> = actions
                    .iter()
                    .map(|a| (a.label.as_str(), a.action_type.as_str(), a.value.as_str()))
                    .collect();
                assert_eq!(
                    opens,
                    vec![(
                        label.as_str(),
                        "url",
                        "https://app.dravr.test/#chat/conv-1948"
                    )],
                    "one button, opening the thread in the app"
                );
                assert!(
                    !label.trim().is_empty(),
                    "the button has words in the catalogue"
                );
            }
            other => panic!("bug: the Telegram relay is not a card with a button: {other:?}"),
        }
    }

    /// carnet#1948: a chat that draws no URL button reads the link under the
    /// notification's text; a notification about no thread carries none.
    #[tokio::test]
    async fn slack_reads_the_link_under_the_text() {
        let resources = create_test_server_resources().await.unwrap();
        let (user_id, tenant) =
            athlete_on(&resources, "sink_link_slack@example.com", SLACK_DM).await;
        let offline = Arc::new(OfflineSendAdapters::default());
        let sink = messaging_sink(&resources, Arc::<OfflineSendAdapters>::clone(&offline));

        let about = about_the_thread(user_id, tenant);
        sink.deliver(&about).await;
        sink.deliver(&request(
            user_id,
            CommTenantId(tenant.as_uuid()),
            NotificationCategory::Coach,
        ))
        .await;

        let texts: Vec<String> = offline
            .sends()
            .into_iter()
            .map(|message| match message.content {
                MessageContent::Text { body } => body,
                other => panic!("bug: a Slack relay is not text: {other:?}"),
            })
            .collect();
        assert_eq!(texts.len(), 2, "both relays reached Slack: {texts:?}");
        assert!(
            texts[0].contains(&about.body)
                && texts[0].contains("https://app.dravr.test/#chat/conv-1948"),
            "the relay about the thread links to it under its text: {}",
            texts[0]
        );
        assert!(
            texts[1].contains(&about.body) && !texts[1].contains(APP_URL),
            "a relay about no thread carries no link: {}",
            texts[1]
        );
    }

    /// carnet#1948: with every DM's window closed the relay writes nowhere,
    /// though the bot could send: Meta refuses a free-form message there.
    #[tokio::test]
    async fn a_closed_window_gets_no_relay() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "sink_closed@example.com")
            .await
            .unwrap();
        let tenant = own_tenant(&resources, user.id).await;
        configure_bot(&resources, tenant, "whatsapp").await;
        seed_dm(
            &resources,
            user.id,
            tenant,
            WHATSAPP_DM,
            Timestamp::now() - Elapsed::hours(30),
        )
        .await;

        let offline = Arc::new(OfflineSendAdapters::default());
        let sink = messaging_sink(&resources, Arc::<OfflineSendAdapters>::clone(&offline));
        let delivered = sink
            .deliver(&request(
                user.id,
                CommTenantId(tenant.as_uuid()),
                NotificationCategory::Coach,
            ))
            .await;
        assert_eq!(delivered, 0, "no open DM, no relay");
        assert!(
            offline.sends().is_empty(),
            "nothing is written into the closed window: {:?}",
            offline.sends()
        );

        // The bot itself sends: the silence above is the window's.
        let messaging = resources.common.repos.messaging.as_ref();
        let targets = resolve_linked_targets(messaging, user.id).await;
        assert_eq!(
            targets.len(),
            1,
            "the athlete links WhatsApp alone: {targets:?}"
        );
        let (adapter, config) = resolve_target_sender(messaging, offline.as_ref(), &targets[0])
            .await
            .expect("the WhatsApp bot that holds the chat is configured");
        let probe = proactive_text(
            ChannelType::WhatsApp,
            targets[0].recipient_id.clone(),
            "probe".to_owned(),
        );
        adapter
            .send(&probe, &config)
            .await
            .expect("the WhatsApp bot can send to the chat");
        assert_eq!(
            offline.sends().len(),
            1,
            "the probe is the one message the chat received"
        );
    }
}
