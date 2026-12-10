// ABOUTME: A shared room whose member was answered privately must be told where the answer went
// ABOUTME: Pins the slash echo's two branches and the free-text settle's line per channel and outcome

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs, clippy::similar_names)]

//! `/plan` typed in a Telegram group produced nothing visible, twice on
//! 2026-08-29. Both turns were answered — into the caller's DM, deliberately,
//! because a room can hold several athletes and one member's plan is not the
//! room's business. What was missing was any word about that, because the echo
//! delete is best-effort and the bot is not an admin in most rooms.
//!
//! The settlement decides what the room is left seeing, and it was covered only
//! by locale-string tests: nothing asserted that a room which keeps the echo
//! gets the notice. That gap is why a production turn could not be told apart
//! from a silent one.
//!
//! A group chat's free-text reply the room may not read is answered privately
//! too (carnet#2048 P4), and its settle is pinned here line by line. It deletes
//! nothing: the question is the member's own words, so the settle takes no
//! adapter at all, and `group_transcript_test` drives the chat end to end to
//! show the question still standing after the answer went out.

#[cfg(feature = "client-messaging")]
mod room_echo_tests {
    use crate::common::create_test_server_resources;
    use crate::messaging_fixtures::CapturingChannel;
    use async_trait::async_trait;
    use dravr_canot::channel::MessagingChannel;
    use dravr_canot::error::MessagingResult;
    use dravr_canot::turn::ConversationTurnId;
    use dravr_tronc::dates::Timestamp;
    use http::HeaderMap;
    use pierre_contremaitre::messaging_strings::{
        KEY_PRIVATELY_APP_FALLBACK, KEY_PRIVATELY_SLACK_ONLY_YOU, KEY_SLASH_ANSWERED_PRIVATELY,
    };
    use pierre_core::models::messaging::{
        ChannelConfig, ChannelType, DeliveryReceipt, DeliveryStatus, IncomingMessage,
        MessageContent, OutgoingMessage,
    };
    use pierre_core::models::{TenantId, SUPPORTED_LOCALES};
    use pierre_database::backends::{MessagingRepository, UpsertChannelConfigParams};
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::services::messaging_ingress::room_echo::{
        settle_free_text, settle_room_echo, FreeTextSettlement, PrivateAnswer, RoomEchoSettlement,
    };
    use serde_json::Value;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    const ROOM: &str = "-5284201188";
    const ECHO_ID: &str = "4471";

    /// A channel that really removes the message, as Telegram does when the bot
    /// is an admin with `can_delete_messages`. Records each deletion so the test
    /// can prove one was attempted rather than skipped.
    struct DeletingChannel {
        deleted: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl MessagingChannel for DeletingChannel {
        fn channel_type(&self) -> ChannelType {
            ChannelType::Telegram
        }

        fn verify_signature(&self, _headers: &HeaderMap, _body: &[u8]) -> MessagingResult<()> {
            Ok(())
        }

        async fn receive(
            &self,
            _headers: &HeaderMap,
            _body: &[u8],
        ) -> MessagingResult<Vec<IncomingMessage>> {
            Ok(Vec::new())
        }

        fn render(&self, _msg: &OutgoingMessage) -> MessagingResult<Value> {
            Ok(Value::Null)
        }

        async fn send(
            &self,
            msg: &OutgoingMessage,
            _config: &ChannelConfig,
        ) -> MessagingResult<DeliveryReceipt> {
            Ok(DeliveryReceipt {
                message_id: "deleting-channel".to_owned(),
                channel_message_id: None,
                status: DeliveryStatus::Sent,
                timestamp: Timestamp::now(),
                turn_id: msg.turn_id,
            })
        }

        async fn send_raw(
            &self,
            _payload: &Value,
            turn_id: ConversationTurnId,
            _config: &ChannelConfig,
        ) -> MessagingResult<DeliveryReceipt> {
            Ok(DeliveryReceipt {
                message_id: "deleting-channel".to_owned(),
                channel_message_id: None,
                status: DeliveryStatus::Sent,
                timestamp: Timestamp::now(),
                turn_id,
            })
        }

        async fn delete_message(
            &self,
            conversation_id: &str,
            channel_message_id: &str,
            _config: &ChannelConfig,
        ) -> MessagingResult<()> {
            self.deleted
                .lock()
                .unwrap()
                .push((conversation_id.to_owned(), channel_message_id.to_owned()));
            Ok(())
        }
    }

    async fn tenant_with_telegram_config(resources: &ServerContext) -> TenantId {
        let tenant_id = TenantId::generate();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
        db.upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            channel_type: "telegram",
            api_key: None,
            api_secret: None,
            webhook_secret: Some("room_echo_secret"),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: Some("12345:ROOM_ECHO_BOT"),
            is_active: true,
        })
        .await
        .unwrap();
        tenant_id
    }

    fn settlement<'a>(
        resources: &'a ServerContext,
        tenant_id: TenantId,
        adapter: &'a Arc<dyn MessagingChannel>,
        user_id: &'a str,
    ) -> RoomEchoSettlement<'a> {
        RoomEchoSettlement {
            resources,
            db: &*resources.common.repos.messaging,
            tenant_id,
            channel: "telegram",
            channel_type: ChannelType::Telegram,
            adapter,
            room_id: ROOM,
            channel_message_id: ECHO_ID,
            user_id,
            sender_id: "6606309489",
        }
    }

    /// A channel that cannot delete leaves the command on screen, so the room is
    /// owed one line saying where the answer went.
    ///
    /// `CapturingChannel` overrides no deletion, exactly like the `WhatsApp` and
    /// Messenger adapters. Until dravr-canot v0.4.26 the trait default returned
    /// `Ok(())` for those, which the settlement read as "the echo is gone" — so
    /// it stayed silent over a command still sitting in the room. This test
    /// fails on that default.
    #[tokio::test]
    async fn a_room_that_keeps_the_echo_is_told_where_the_answer_went() {
        let resources = create_test_server_resources().await.unwrap();
        let tenant_id = tenant_with_telegram_config(&resources).await;
        let adapter: Arc<dyn MessagingChannel> = Arc::new(CapturingChannel::default());
        let user_id = Uuid::new_v4().to_string();

        let notice = settle_room_echo(settlement(&resources, tenant_id, &adapter, &user_id))
            .await
            .expect("a room still showing the command must be told where the answer went");

        assert_eq!(
            notice.recipient_id, ROOM,
            "the notice belongs in the room, not in the caller's DM"
        );

        let MessageContent::Text { body } = &notice.content else {
            panic!("expected a plain-text notice, got {:?}", notice.content);
        };
        assert!(!body.is_empty(), "the notice must carry real text");

        // The exact string the registry serves, so a locale that silently
        // resolved to nothing cannot pass as a delivered notice.
        let expected = resources
            .mcp
            .messaging_strings_registry
            .get(KEY_SLASH_ANSWERED_PRIVATELY, "fr");
        assert_eq!(body, &expected);

        // It says where to look, never any part of what was said.
        assert!(
            !body.contains("/plan"),
            "the notice must not echo the command it is standing in for: {body}"
        );
    }

    /// With the echo gone the room shows nothing and is owed nothing — a notice
    /// there would be noise about a message no member can see.
    #[tokio::test]
    async fn a_room_whose_echo_was_deleted_stays_silent() {
        let resources = create_test_server_resources().await.unwrap();
        let tenant_id = tenant_with_telegram_config(&resources).await;
        let deleting = Arc::new(DeletingChannel {
            deleted: Mutex::new(Vec::new()),
        });
        let adapter: Arc<dyn MessagingChannel> = deleting.clone();
        let user_id = Uuid::new_v4().to_string();

        let notice = settle_room_echo(settlement(&resources, tenant_id, &adapter, &user_id)).await;

        assert!(
            notice.is_none(),
            "nothing is owed to a room whose command echo is gone"
        );

        let deleted = deleting.deleted.lock().unwrap();
        assert_eq!(
            deleted.len(),
            1,
            "the settlement must actually attempt the deletion"
        );
        assert_eq!(deleted[0], (ROOM.to_owned(), ECHO_ID.to_owned()));
    }

    /// Every channel a group chat can be on, and whether its private reply
    /// is Slack's in-channel ephemeral rather than a direct chat.
    const CHANNELS: [(ChannelType, bool); 5] = [
        (ChannelType::Telegram, false),
        (ChannelType::Discord, false),
        (ChannelType::WhatsApp, false),
        (ChannelType::Messenger, false),
        (ChannelType::Slack, true),
    ];

    /// The free-text settle's line for `answer` on `channel_type`, in `locale`.
    fn free_text_line(
        resources: &ServerContext,
        channel_type: ChannelType,
        locale: &str,
        answer: PrivateAnswer,
    ) -> String {
        settle_free_text(FreeTextSettlement {
            resources,
            channel_type,
            locale,
            answer,
        })
    }

    /// carnet#2048 P4: a free-text question whose answer reached its asker
    /// privately leaves the room one line, in the asker's language, saying
    /// so. On Slack, whose private reply is an ephemeral in the room's own
    /// channel, the line says only they can see it: "our direct chat" would
    /// send them looking for a chat that holds nothing.
    #[tokio::test]
    async fn a_free_text_answer_sent_privately_tells_the_room_where_it_went() {
        let resources = create_test_server_resources().await.unwrap();
        let registry = &resources.mcp.messaging_strings_registry;
        for locale in SUPPORTED_LOCALES {
            let direct_chat = registry.get(KEY_SLASH_ANSWERED_PRIVATELY, locale);
            let only_you = registry.get(KEY_PRIVATELY_SLACK_ONLY_YOU, locale);
            assert!(
                !direct_chat.is_empty() && !only_you.is_empty(),
                "test setup bug: the catalogue lacks an answered-privately line in {locale}"
            );
            assert_ne!(
                direct_chat, only_you,
                "test setup bug: Slack's line and the direct chat's are the same in {locale}"
            );
            for (channel_type, ephemeral) in CHANNELS {
                let expected = if ephemeral { &only_you } else { &direct_chat };
                assert_eq!(
                    &free_text_line(&resources, channel_type, locale, PrivateAnswer::Delivered),
                    expected,
                    "bug: {channel_type:?} in {locale} was not told where the answer went"
                );
            }
        }
    }

    /// carnet#2048 P4: a free-text question whose answer stayed in the app —
    /// not sent privately, or not every part arrived — leaves the room one
    /// line saying the answer is in the Dravr app, on every channel, and
    /// never that it was sent privately.
    #[tokio::test]
    async fn a_free_text_answer_kept_in_the_app_tells_the_room_it_is_there() {
        let resources = create_test_server_resources().await.unwrap();
        let registry = &resources.mcp.messaging_strings_registry;
        for locale in SUPPORTED_LOCALES {
            let in_the_app = registry.get(KEY_PRIVATELY_APP_FALLBACK, locale);
            assert!(
                !in_the_app.is_empty(),
                "test setup bug: the catalogue lacks the app-fallback line in {locale}"
            );
            for (channel_type, _) in CHANNELS {
                let line =
                    free_text_line(&resources, channel_type, locale, PrivateAnswer::InTheApp);
                assert_eq!(
                    line, in_the_app,
                    "bug: {channel_type:?} in {locale} was not told the answer is in the app"
                );
                assert_ne!(
                    line,
                    free_text_line(&resources, channel_type, locale, PrivateAnswer::Delivered),
                    "bug: {channel_type:?} in {locale} hears the same line whether or not the \
                     answer was delivered"
                );
            }
        }
    }
}
