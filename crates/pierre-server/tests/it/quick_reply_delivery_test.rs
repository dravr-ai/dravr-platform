// ABOUTME: A Slack DM reply ending on quick replies reaches the athlete: words first, then its card, then the rest
// ABOUTME: Drives the real Slack webhook with a scripted fenced reply and reads every send, edit and outbound row

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Quick replies on a channel that draws buttons.
//!
//! The model may close a reply on a ```` ```dravr-actions ```` fence; in a
//! direct message its items ride the reply as `qr:` buttons. The card that
//! carries them used to take the reply's last message as its body, so a reply
//! that fit one message left no words to send, and the delivery step returned
//! before it reached the card, the charts or the reconnect control. Nothing
//! was sent and no outbound row was written; on Slack the "thinking…"
//! placeholder stood forever (live incident corpus run 47800422648: 9 DM
//! turns, zero sends each).

#[cfg(feature = "client-messaging")]
mod quick_reply_delivery {
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use hmac::{Hmac, Mac};
    use pierre_core::llm::LlmProvider;
    use pierre_core::models::messaging::{MessageContent, OutgoingMessage};
    use pierre_core::models::{
        ConnectionType, CoverageTarget, GuidedFlow, OnboardingState, Pillar, TenantId,
        UserOAuthToken, WalkAudience, MAX_PROBE_ATTEMPTS,
    };
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::{
        CreateChannelLinkParams, MessagingRepository, UpsertChannelConfigParams,
    };
    use pierre_database::repositories::UpsertUserFactParams;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use pierre_memory::{FactKind, FactSource, MemoryScope, PredicateCode};
    use pierre_runtime_context::default_admin_config;
    use pierre_services::channel_adapters::ChannelAdapterFactory;
    use pierre_services::usage_counter::UsageCounterService;
    use serde_json::{json, Value};
    use sha2::Sha256;
    use tokio::net::TcpListener;
    use tokio::time::sleep;
    use uuid::Uuid;

    use crate::common::{
        create_test_server_resources_with_chat_provider_and_config,
        test_server_config_usr_pwd_garmin,
    };
    use crate::helpers::agent_fixtures::{publish_catalogue_agent, select_own_agent};
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::helpers::drained_turn::{create_active_user, ParkedProvider};
    use crate::helpers::offline_channel::{Egress, OfflineSendAdapters};

    const SIGNING_SECRET: &str = "quick_reply_delivery_secret";
    const SLACK_USER: &str = "U0QUICKREPLY";
    const DM_CHANNEL: &str = "D0QUICKREPLY";
    /// Distinctive enough that nothing else the turn sends can match it.
    const WORDS: &str = "Ta sortie longue de dimanche était bien dosée. On garde ce rythme demain?";
    /// The model's reply: the words, then the fence of replies it offers.
    const FENCED: &str = "Ta sortie longue de dimanche était bien dosée. On garde ce rythme demain?\n\n```dravr-actions\n[\"Oui, même rythme\", \"Plus facile\", \"Montre ma semaine\"]\n```";
    /// A reply that is nothing but the fence: no words, only the buttons.
    const FENCE_ONLY: &str = "```dravr-actions\n[\"Oui, même rythme\", \"Plus facile\"]\n```";
    /// The `ts` the stand-in Slack API gives the status placeholder.
    const PLACEHOLDER_TS: &str = "1794316793.000100";
    const TELEGRAM_SECRET: &str = "quick_reply_delivery_tg_secret";
    const TELEGRAM_BOT_TOKEN: &str = "424242:QUICK_REPLY_BOT";
    /// The athlete's Telegram id, which is also their private chat's id.
    const TELEGRAM_CHAT: i64 = 777_001;
    const TELEGRAM_USER: &str = "777001";
    /// The `message_id` the stand-in Telegram API gives the placeholder.
    const TELEGRAM_PLACEHOLDER_ID: i64 = 4242;

    /// What the turn sent, as the athlete reads each message.
    #[derive(Debug, PartialEq, Eq)]
    enum Seen {
        Words(String),
        /// A card: its title, its body and the values of its buttons.
        Card(String, String, Vec<String>),
        Other,
    }

    fn seen(message: &OutgoingMessage) -> Seen {
        match &message.content {
            MessageContent::Text { body } | MessageContent::RichText { body } => {
                Seen::Words(body.clone())
            }
            MessageContent::Card {
                title,
                body,
                actions,
            } => Seen::Card(
                title.clone(),
                body.clone(),
                actions.iter().map(|a| a.value.clone()).collect(),
            ),
            MessageContent::Media { .. } | MessageContent::Location { .. } => Seen::Other,
        }
    }

    fn is_quick_reply_card(seen: &Seen) -> bool {
        matches!(seen, Seen::Card(_, _, values) if values.iter().any(|v| v.starts_with("qr:")))
    }

    fn is_reconnect_card(seen: &Seen) -> bool {
        matches!(seen, Seen::Card(_, _, values) if values.iter().any(|v| v.contains("/r/")))
    }

    fn slack_signature(timestamp: &str, body: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(SIGNING_SECRET.as_bytes()).unwrap();
        mac.update(format!("v0:{timestamp}:{body}").as_bytes());
        format!("v0={}", hex::encode(mac.finalize().into_bytes()))
    }

    /// What the stand-in Slack API answers `chat.delete` with.
    #[derive(Clone, Copy)]
    enum ChatDelete {
        /// `ok: true`: the message is gone.
        Accepted,
        /// `ok: false` with `cant_delete_message`, as Slack answers a bot
        /// that may not delete the message.
        Refused,
    }

    /// A Slack Web API stand-in whose placeholder opens, recording the body
    /// of every `chat.update` the status adapter makes on it and every
    /// `chat.delete` the reply's adapter asks of it, accepted or not.
    struct SlackApi {
        base: String,
        edits: Arc<Mutex<Vec<String>>>,
        deletes: Arc<Mutex<Vec<Value>>>,
    }

    async fn slack_api(chat_delete: ChatDelete) -> SlackApi {
        let edits = Arc::new(Mutex::new(Vec::new()));
        let deletes = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&edits);
        let asked = Arc::clone(&deletes);
        let app = Router::new()
            .route(
                "/chat.postMessage",
                post(|Json(_body): Json<Value>| async move {
                    Json(json!({ "ok": true, "ts": PLACEHOLDER_TS, "channel": DM_CHANNEL }))
                }),
            )
            .route(
                "/chat.update",
                post(move |Json(body): Json<Value>| {
                    let recorded = Arc::clone(&recorded);
                    async move {
                        recorded.lock().unwrap().push(body.to_string());
                        Json(json!({ "ok": true, "ts": PLACEHOLDER_TS, "channel": DM_CHANNEL }))
                    }
                }),
            )
            .route(
                "/chat.delete",
                post(move |Json(body): Json<Value>| {
                    let asked = Arc::clone(&asked);
                    async move {
                        asked.lock().unwrap().push(body);
                        Json(match chat_delete {
                            ChatDelete::Accepted => json!({
                                "ok": true, "ts": PLACEHOLDER_TS, "channel": DM_CHANNEL
                            }),
                            ChatDelete::Refused => {
                                json!({ "ok": false, "error": "cant_delete_message" })
                            }
                        })
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        SlackApi {
            base: format!("http://{addr}"),
            edits,
            deletes,
        }
    }

    impl SlackApi {
        /// Every `chat.delete` asked of the stand-in, as `(channel, ts)`.
        fn deletes(&self) -> Vec<(String, String)> {
            self.deletes
                .lock()
                .unwrap()
                .iter()
                .map(|body| {
                    (
                        body["channel"].as_str().unwrap_or_default().to_owned(),
                        body["ts"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect()
        }

        /// The `chat.delete` calls once one was asked (~10 s), or none.
        async fn deletes_once_asked(&self) -> Vec<(String, String)> {
            for _ in 0..100 {
                if !self.deletes().is_empty() {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
            self.deletes()
        }

        /// The text of every `chat.update` the status adapter made, in order.
        fn edit_texts(&self) -> Vec<String> {
            self.edits
                .lock()
                .unwrap()
                .iter()
                .map(|edit| {
                    serde_json::from_str::<Value>(edit).unwrap()["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect()
        }

        /// The text of the last `chat.update` the status adapter made: what
        /// the placeholder finally reads.
        fn last_edit(&self) -> Option<String> {
            self.edit_texts().pop()
        }
    }

    /// The channel an athlete writes from.
    #[derive(Clone, Copy)]
    enum Channel {
        Slack,
        Telegram,
    }

    impl Channel {
        const fn slug(self) -> &'static str {
            match self {
                Self::Slack => "slack",
                Self::Telegram => "telegram",
            }
        }

        const fn sender(self) -> &'static str {
            match self {
                Self::Slack => SLACK_USER,
                Self::Telegram => TELEGRAM_USER,
            }
        }
    }

    /// An athlete linked to a channel whose model answers `reply`.
    struct Athlete {
        resources: Arc<ServerContext>,
        user_id: Uuid,
        tenant_id: TenantId,
        channel: Channel,
    }

    async fn athlete(reply: &str, email: &str) -> Athlete {
        athlete_on(Channel::Slack, reply, email).await
    }

    async fn athlete_on(channel: Channel, reply: &str, email: &str) -> Athlete {
        let provider = Arc::new(ParkedProvider::answering(reply));
        provider.release();
        let llm: Arc<dyn LlmProvider> = Arc::<ParkedProvider>::clone(&provider);
        let resources = create_test_server_resources_with_chat_provider_and_config(
            llm,
            test_server_config_usr_pwd_garmin(),
        )
        .await
        .unwrap();
        let (user_id, tenant_id) = create_active_user(&resources, email).await;
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
        let (api_key, webhook_secret, bot_token) = match channel {
            Channel::Slack => (Some("xoxb-quick-reply"), SIGNING_SECRET, None),
            Channel::Telegram => (None, TELEGRAM_SECRET, Some(TELEGRAM_BOT_TOKEN)),
        };
        db.upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            channel_type: channel.slug(),
            api_key,
            api_secret: None,
            webhook_secret: Some(webhook_secret),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token,
            is_active: true,
        })
        .await
        .unwrap();
        db.create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: &user_id.to_string(),
            channel_type: channel.slug(),
            channel_user_id: channel.sender(),
            display_name: Some("Quick Reply"),
        })
        .await
        .unwrap();
        Athlete {
            resources,
            user_id,
            tenant_id,
            channel,
        }
    }

    impl Athlete {
        /// A Garmin session connection flagged `needs_reauth`, so the turn
        /// carries a reconnect control after the reply.
        async fn lose_garmin(&self) {
            let repos = &self.resources.common.repos;
            repos
                .provider_connections
                .register_connection(
                    self.user_id,
                    self.tenant_id,
                    "sciotte_garmin",
                    &ConnectionType::OAuth,
                    None,
                )
                .await
                .unwrap();
            repos
                .oauth_tokens
                .upsert_token(&UserOAuthToken::new(
                    self.user_id,
                    self.tenant_id.to_string(),
                    "sciotte_garmin".to_owned(),
                    "access".to_owned(),
                    Some("refresh".to_owned()),
                    Some(Timestamp::now() + Elapsed::hours(6)),
                    None,
                ))
                .await
                .unwrap();
            repos
                .provider_connections
                .mark_needs_reauth(
                    self.user_id,
                    self.tenant_id,
                    "sciotte_garmin",
                    Some("test"),
                    Timestamp::now(),
                )
                .await
                .unwrap();
        }

        /// Post the athlete's first DM to the webhook route.
        async fn write(&self, adapters: Arc<dyn ChannelAdapterFactory>) {
            self.write_nth(adapters, 1).await;
        }

        /// Post the athlete's `nth` DM (each with its own channel id, so the
        /// ingress never takes one for a redelivery of another) to the
        /// webhook route of their channel.
        async fn write_nth(&self, adapters: Arc<dyn ChannelAdapterFactory>, nth: u32) {
            let router =
                MessagingRoutes::routes_with_adapters(Arc::clone(&self.resources), adapters);
            let text = "Comment était ma sortie longue de dimanche?";
            let request = match self.channel {
                Channel::Slack => {
                    let body = json!({
                        "type": "event_callback",
                        "event": {
                            "type": "message",
                            "channel_type": "im",
                            "user": SLACK_USER,
                            "text": text,
                            "channel": DM_CHANNEL,
                            "ts": format!("1794316790.00000{nth}")
                        }
                    })
                    .to_string();
                    let timestamp = Timestamp::now().epoch_seconds().to_string();
                    AxumTestRequest::post("/api/messaging/webhook/slack")
                        .header("content-type", "application/json")
                        .header("x-slack-request-timestamp", &timestamp)
                        .header("x-slack-signature", &slack_signature(&timestamp, &body))
                        .text(&body)
                }
                Channel::Telegram => {
                    let body = json!({
                        "update_id": 9000 + nth,
                        "message": {
                            "message_id": 100 + nth,
                            "from": { "id": TELEGRAM_CHAT, "first_name": "Quick" },
                            "chat": { "id": TELEGRAM_CHAT, "type": "private" },
                            "text": text,
                        }
                    })
                    .to_string();
                    AxumTestRequest::post("/api/messaging/webhook/telegram")
                        .header("content-type", "application/json")
                        .header("x-telegram-bot-api-secret-token", TELEGRAM_SECRET)
                        .text(&body)
                }
            };
            let response = request.send(router).await;
            assert_eq!(
                response.status_code(),
                StatusCode::OK,
                "the signed webhook must be accepted before the turn can run"
            );
        }

        /// The DM session and the id of the assistant row the turn stored,
        /// once it has stored one (~30 s at most).
        async fn answered(&self) -> (String, String) {
            self.answered_nth(1).await
        }

        /// The DM session and the id of the `nth` assistant row the thread
        /// holds, once it holds that many (~30 s at most).
        async fn answered_nth(&self, nth: usize) -> (String, String) {
            let db: &dyn MessagingRepository = &*self.resources.common.repos.messaging;
            for _ in 0..300 {
                if let Some(session) = db
                    .get_direct_message_session(
                        self.tenant_id,
                        self.channel.slug(),
                        self.channel.sender(),
                    )
                    .await
                    .unwrap()
                {
                    if let Some(conversation) = session["pierre_conversation_id"].as_str() {
                        let assistant = self
                            .resources
                            .common
                            .repos
                            .chat
                            .get_messages(conversation, &self.user_id.to_string(), self.tenant_id)
                            .await
                            .unwrap()
                            .into_iter()
                            .filter(|message| message.role == "assistant")
                            .nth(nth - 1);
                        if let Some(assistant) = assistant {
                            return (session["id"].as_str().unwrap().to_owned(), assistant.id);
                        }
                    }
                }
                sleep(Duration::from_millis(100)).await;
            }
            panic!("bug: the turn never stored assistant row {nth}");
        }

        /// The conversation the athlete's DM session is bound to.
        async fn dm_conversation(&self) -> String {
            let db: &dyn MessagingRepository = &*self.resources.common.repos.messaging;
            let session = db
                .get_direct_message_session(
                    self.tenant_id,
                    self.channel.slug(),
                    self.channel.sender(),
                )
                .await
                .unwrap()
                .expect("the DM session exists once a turn ran");
            session["pierre_conversation_id"]
                .as_str()
                .unwrap()
                .to_owned()
        }

        /// The content of the assistant row `id`.
        async fn assistant_content(&self, conversation: &str, id: &str) -> String {
            self.resources
                .common
                .repos
                .chat
                .get_messages(conversation, &self.user_id.to_string(), self.tenant_id)
                .await
                .unwrap()
                .into_iter()
                .find(|message| message.id == id)
                .expect("the assistant row is stored")
                .content
        }

        /// The session's outbound rows once at least `want` exist (~10 s),
        /// or whatever there is then.
        async fn outbound_rows(&self, session_id: &str, want: usize) -> Vec<Value> {
            let db: &dyn MessagingRepository = &*self.resources.common.repos.messaging;
            let mut rows = Vec::new();
            for _ in 0..100 {
                rows = db
                    .get_session_messages(session_id, self.tenant_id, 100, 0)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter(|row| row["direction"] == "outbound")
                    .collect();
                if rows.len() >= want {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
            rows
        }

        /// The assistant row an outbound row is stamped with, read the way an
        /// emoji reaction on that channel message resolves it.
        async fn stamped(&self, row: &Value) -> Option<String> {
            let db: &dyn MessagingRepository = &*self.resources.common.repos.messaging;
            db.find_reaction_feedback_target(
                self.channel.slug(),
                row["channel_message_id"].as_str()?,
                None,
            )
            .await
            .unwrap()
            .map(|target| target.chat_message_id)
        }
    }

    /// Every send `adapters` captured once one satisfies `done` (~10 s), or
    /// whatever there is then.
    async fn sends_until(
        adapters: &OfflineSendAdapters,
        done: impl Fn(&[Seen]) -> bool,
    ) -> Vec<Seen> {
        let mut sent = Vec::new();
        for _ in 0..100 {
            sent = adapters.sends().iter().map(seen).collect::<Vec<_>>();
            if done(&sent) {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        sent
    }

    /// The corpus turn: a one-message reply ending on quick replies, over a
    /// dead connection. The words arrive first, the quick-reply card right
    /// after them, the reconnect control last, and the delivery is recorded
    /// against the assistant row it carried.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_one_message_reply_with_quick_replies_is_delivered_before_the_reconnect_card() {
        let athlete = athlete(FENCED, "quick-reply-dm@example.com").await;
        athlete.lose_garmin().await;
        let adapters = Arc::new(OfflineSendAdapters::default());
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        let (session_id, assistant_id) = athlete.answered().await;

        let sent = sends_until(&adapters, |sent| sent.iter().any(is_reconnect_card)).await;
        let words_at = sent
            .iter()
            .position(|s| matches!(s, Seen::Words(body) if body.contains(WORDS)))
            .unwrap_or_else(|| panic!("bug: the reply's words were never sent: {sent:?}"));
        let card_at = sent
            .iter()
            .position(is_quick_reply_card)
            .unwrap_or_else(|| panic!("bug: the quick replies were never sent: {sent:?}"));
        let reconnect_at = sent
            .iter()
            .position(is_reconnect_card)
            .unwrap_or_else(|| panic!("bug: the reconnect control was dropped: {sent:?}"));
        assert_eq!(
            card_at,
            words_at + 1,
            "bug: the quick replies must follow the words they answer: {sent:?}"
        );
        assert!(
            card_at < reconnect_at,
            "bug: the quick replies must come before the reconnect control: {sent:?}"
        );

        let rows = athlete.outbound_rows(&session_id, 3).await;
        let words_row = rows
            .iter()
            .find(|row| {
                row["content_body"]
                    .as_str()
                    .is_some_and(|b| b.contains(WORDS))
            })
            .unwrap_or_else(|| panic!("bug: no outbound row records the words: {rows:?}"));
        assert_eq!(
            athlete.stamped(words_row).await.as_deref(),
            Some(assistant_id.as_str()),
            "bug: the words' outbound row is not stamped with the assistant row"
        );
    }

    /// An athlete whose thread is bound to an agent: the words are sent once,
    /// and the quick-reply card after them is headed by the agent's title
    /// instead of repeating them. A reply no agent wrote (the platform's own
    /// wrap-up) is headed by the product's name instead, below.
    #[tokio::test(flavor = "multi_thread")]
    async fn with_a_bound_agent_the_card_is_headed_by_it_and_the_words_go_out_once() {
        let athlete = athlete(FENCED, "quick-reply-agent@example.com").await;
        select_own_agent(
            &athlete.resources.common.repos,
            athlete.user_id,
            athlete.tenant_id,
        )
        .await;
        let adapters = Arc::new(OfflineSendAdapters::default());
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        athlete.answered().await;

        let sent = sends_until(&adapters, |sent| sent.iter().any(is_quick_reply_card)).await;
        let card = sent
            .iter()
            .find(|s| is_quick_reply_card(s))
            .unwrap_or_else(|| panic!("bug: the quick replies were never sent: {sent:?}"));
        let Seen::Card(title, body, _) = card else {
            unreachable!("bug: is_quick_reply_card matched something other than a card");
        };
        assert_eq!(
            (title.as_str(), body.as_str()),
            ("Own Agent", ""),
            "bug: the card must be headed by the answering agent and carry no copy of the words"
        );
        let words = sent
            .iter()
            .filter(|s| matches!(s, Seen::Words(body) if body.contains(WORDS)))
            .count();
        assert_eq!(
            words, 1,
            "bug: the words must be sent exactly once: {sent:?}"
        );
    }

    /// A reply with no words — only the model's buttons — still reaches the
    /// athlete: the attachments are sent even when there is no prose.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reply_with_no_words_still_sends_its_attachments() {
        let athlete = athlete(FENCE_ONLY, "quick-reply-no-words@example.com").await;
        let adapters = Arc::new(OfflineSendAdapters::default());
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        let (session_id, assistant_id) = athlete.answered().await;

        let sent = sends_until(&adapters, |sent| sent.iter().any(is_quick_reply_card)).await;
        assert!(
            sent.iter().any(is_quick_reply_card),
            "bug: a reply whose only content is its buttons sent nothing: {sent:?}"
        );
        let rows = athlete.outbound_rows(&session_id, 1).await;
        let card_row = rows
            .iter()
            .find(|row| row["content_type"] == "card")
            .unwrap_or_else(|| panic!("bug: the delivered card has no outbound row: {rows:?}"));
        assert_eq!(
            athlete.stamped(card_row).await.as_deref(),
            Some(assistant_id.as_str()),
            "bug: the delivered card is not stamped with the assistant row"
        );
    }

    /// Where the "thinking…" placeholder opens, it is settled with the words,
    /// recorded under its own `ts` against the assistant row, and the quick
    /// replies still follow as their own card.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_open_placeholder_is_settled_with_the_words() {
        let athlete = athlete(FENCED, "quick-reply-placeholder@example.com").await;
        let api = slack_api(ChatDelete::Accepted).await;
        let adapters = Arc::new(OfflineSendAdapters::on_api_base(&api.base));
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        let (session_id, assistant_id) = athlete.answered().await;

        let sent = sends_until(&adapters, |sent| sent.iter().any(is_quick_reply_card)).await;
        assert!(
            sent.iter().any(is_quick_reply_card),
            "bug: the quick replies were never sent: {sent:?}"
        );
        let rows = athlete.outbound_rows(&session_id, 2).await;
        let settled = rows
            .iter()
            .find(|row| row["channel_message_id"] == PLACEHOLDER_TS);
        let settled = settled.unwrap_or_else(|| {
            panic!(
                "bug: the placeholder was never settled; edits: {:?}; rows: {rows:?}",
                api.edit_texts()
            )
        });
        assert_eq!(
            athlete.stamped(settled).await.as_deref(),
            Some(assistant_id.as_str()),
            "bug: the settled placeholder is not stamped with the assistant row"
        );
        assert!(
            settled["content_body"]
                .as_str()
                .is_some_and(|body| body.contains(WORDS)),
            "bug: the placeholder was settled with something other than the words: {settled:?}"
        );
        assert!(
            api.edit_texts()
                .iter()
                .any(|edit| edit.contains("garde ce rythme")),
            "bug: no chat.update carried the words: {:?}",
            api.edit_texts()
        );
        assert!(
            api.deletes().is_empty(),
            "bug: a placeholder settled with the words was also deleted: {:?}",
            api.deletes()
        );
        assert!(
            !sent
                .iter()
                .any(|s| matches!(s, Seen::Words(body) if body.contains(WORDS))),
            "bug: the words went out twice, as the placeholder and as a send: {sent:?}"
        );
    }

    /// A Telegram Bot API stand-in whose placeholder opens as message
    /// [`TELEGRAM_PLACEHOLDER_ID`], recording the text of every edit made on
    /// it.
    async fn telegram_api() -> (String, Arc<Mutex<Vec<String>>>) {
        let edits = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&edits);
        let app = Router::new()
            .route(
                "/bot{token}/sendMessage",
                post(|Json(_body): Json<Value>| async move {
                    Json(json!({ "ok": true, "result": { "message_id": TELEGRAM_PLACEHOLDER_ID } }))
                }),
            )
            .route(
                "/bot{token}/editMessageText",
                post(move |Json(body): Json<Value>| {
                    let recorded = Arc::clone(&recorded);
                    async move {
                        recorded
                            .lock()
                            .unwrap()
                            .push(body["text"].as_str().unwrap_or_default().to_owned());
                        Json(json!({ "ok": true, "result": { "message_id": TELEGRAM_PLACEHOLDER_ID } }))
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), edits)
    }

    /// The messages of the reply turn that sent the quick-reply card, once
    /// it has (~10 s): every send under that card's turn id, in order. What
    /// the platform appends after a reply under a turn of its own — the
    /// intake's first question for an athlete who has not answered it — is
    /// not part of the reply.
    async fn reply_turn(
        adapters: &OfflineSendAdapters,
        settled: impl Fn(&[Seen]) -> bool,
    ) -> Vec<Seen> {
        let mut turn = Vec::new();
        for _ in 0..100 {
            let sends = adapters.sends();
            if let Some(turn_id) = sends
                .iter()
                .find(|message| is_quick_reply_card(&seen(message)))
                .map(|card| card.turn_id)
            {
                turn = sends
                    .iter()
                    .filter(|message| message.turn_id == turn_id)
                    .map(seen)
                    .collect::<Vec<_>>();
                if settled(&turn) {
                    break;
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
        turn
    }

    fn words_sent(sent: &[Seen]) -> Vec<&str> {
        sent.iter()
            .filter_map(|s| match s {
                Seen::Words(body) => Some(body.as_str()),
                Seen::Card(..) | Seen::Other => None,
            })
            .collect()
    }

    /// The title of the first quick-reply card sent.
    fn quick_reply_title(sent: &[Seen]) -> Option<&str> {
        sent.iter().find_map(|s| match s {
            Seen::Card(title, _, values) if values.iter().any(|v| v.starts_with("qr:")) => {
                Some(title.as_str())
            }
            Seen::Card(..) | Seen::Words(_) | Seen::Other => None,
        })
    }

    /// A Slack turn answered with the placeholder open on a stand-in.
    struct SlackTurn {
        athlete: Athlete,
        api: SlackApi,
        adapters: Arc<OfflineSendAdapters>,
        session_id: String,
        /// The reply turn's messages.
        sent: Vec<Seen>,
    }

    /// A Slack athlete whose reply is buttons alone, written by the athlete's
    /// own agent when `agent`, answered with the placeholder open on a
    /// stand-in that answers `chat.delete` as `chat_delete` says.
    async fn buttons_alone_on_slack(
        email: &str,
        agent: bool,
        chat_delete: ChatDelete,
    ) -> SlackTurn {
        let athlete = athlete(FENCE_ONLY, email).await;
        if agent {
            select_own_agent(
                &athlete.resources.common.repos,
                athlete.user_id,
                athlete.tenant_id,
            )
            .await;
        }
        let api = slack_api(chat_delete).await;
        let adapters = Arc::new(OfflineSendAdapters::on_api_base(&api.base));
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        let (session_id, _) = athlete.answered().await;
        let sent = reply_turn(&adapters, |sent| sent.iter().any(is_quick_reply_card)).await;
        assert!(
            words_sent(&sent).is_empty(),
            "bug: a reply with no words sent words: {sent:?}"
        );
        SlackTurn {
            athlete,
            api,
            adapters,
            session_id,
            sent,
        }
    }

    /// The placeholder of a reply with no words was deleted on Slack, once,
    /// after every message of the reply's turn went out, and never rewritten into
    /// The adapters' egress once it records a delete (~10 s), or as it stands.
    async fn egress_once_deleted(adapters: &OfflineSendAdapters) -> Vec<Egress> {
        for _ in 0..100 {
            let egress = adapters.egress();
            if egress
                .iter()
                .any(|call| matches!(call, Egress::Delete { .. }))
            {
                return egress;
            }
            sleep(Duration::from_millis(100)).await;
        }
        adapters.egress()
    }

    /// `title` or left recorded as a delivery.
    async fn assert_placeholder_deleted(turn: &SlackTurn, title: &str) {
        let SlackTurn {
            athlete,
            api,
            adapters,
            session_id,
            ..
        } = turn;
        assert_eq!(
            api.deletes_once_asked().await,
            [(DM_CHANNEL.to_owned(), PLACEHOLDER_TS.to_owned())],
            "bug: the placeholder of a reply with no words was not deleted; edits: {:?}",
            api.edit_texts()
        );
        // The reply's messages are those of the quick-reply card's turn: what
        // the platform appends under a turn of its own (the intake's first
        // question) is not part of the reply, as in `reply_turn`.
        // The stand-in answers `chat.delete` before the adapter records the
        // delete it accepted, so the log is read once that record is in.
        let egress = egress_once_deleted(adapters).await;
        let reply_turn_id = egress
            .iter()
            .find_map(|call| match call {
                Egress::Send(message) if is_quick_reply_card(&seen(message)) => {
                    Some(message.turn_id)
                }
                Egress::Send(_) | Egress::PrivateReply { .. } | Egress::Delete { .. } => None,
            })
            .unwrap_or_else(|| panic!("bug: the quick replies were never sent: {egress:?}"));
        let last_send_at = egress
            .iter()
            .rposition(
                |call| matches!(call, Egress::Send(message) if message.turn_id == reply_turn_id),
            )
            .unwrap();
        let delete_at = egress
            .iter()
            .position(|call| matches!(call, Egress::Delete { .. }))
            .unwrap_or_else(|| panic!("bug: the accepted delete was not recorded: {egress:?}"));
        assert!(
            last_send_at < delete_at,
            "bug: the placeholder must be deleted after the reply's messages are out: {egress:?}"
        );
        assert!(
            !api.edit_texts().iter().any(|edit| edit == title),
            "bug: a deleted placeholder was also rewritten into {title:?}: {:?}",
            api.edit_texts()
        );
        let rows = athlete.outbound_rows(session_id, 1).await;
        assert!(
            !rows
                .iter()
                .any(|row| row["channel_message_id"] == PLACEHOLDER_TS),
            "bug: a deleted placeholder is recorded as a delivery: {rows:?}"
        );
    }

    /// Slack refused to delete the placeholder of a reply with no words: it
    /// was asked to, then the placeholder was settled with `title` instead
    /// of standing on "thinking…".
    async fn assert_placeholder_settled_with(turn: &SlackTurn, title: &str) {
        let SlackTurn { api, adapters, .. } = turn;
        assert_eq!(
            api.deletes_once_asked().await,
            [(DM_CHANNEL.to_owned(), PLACEHOLDER_TS.to_owned())],
            "bug: the placeholder of a reply with no words was never asked to go"
        );
        for _ in 0..100 {
            if api.last_edit().as_deref() == Some(title) {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            api.last_edit().as_deref(),
            Some(title),
            "bug: a placeholder Slack would not delete must end on {title:?}, not on thinking…"
        );
        assert!(
            adapters.deletes().is_empty(),
            "bug: a refused delete was recorded as done: {:?}",
            adapters.deletes()
        );
    }

    /// Buttons alone, with no agent behind the reply, on Slack where the
    /// placeholder opens: the card goes out titled with the product's name,
    /// no words are sent, and the placeholder is deleted once it is out.
    #[tokio::test(flavor = "multi_thread")]
    async fn buttons_alone_delete_the_slack_placeholder() {
        let turn = buttons_alone_on_slack(
            "quick-reply-buttons-slack@example.com",
            false,
            ChatDelete::Accepted,
        )
        .await;
        assert_eq!(
            quick_reply_title(&turn.sent),
            Some("Dravr"),
            "bug: buttons with no agent behind them must be headed by the product: {:?}",
            turn.sent
        );
        assert_placeholder_deleted(&turn, "Dravr").await;
    }

    /// Buttons alone from a bound agent: the card is headed by the agent and
    /// the placeholder is deleted, never rewritten into the agent's title.
    #[tokio::test(flavor = "multi_thread")]
    async fn buttons_alone_from_an_agent_delete_the_slack_placeholder() {
        let turn = buttons_alone_on_slack(
            "quick-reply-buttons-agent@example.com",
            true,
            ChatDelete::Accepted,
        )
        .await;
        assert_eq!(
            quick_reply_title(&turn.sent),
            Some("Own Agent"),
            "bug: the agent's buttons must be headed by the agent: {:?}",
            turn.sent
        );
        assert_placeholder_deleted(&turn, "Own Agent").await;
    }

    /// Buttons alone when Slack refuses the delete: the placeholder is
    /// settled with the card's title, recorded as the delivery it now is.
    #[tokio::test(flavor = "multi_thread")]
    async fn buttons_alone_settle_an_undeletable_placeholder_with_the_card_title() {
        let turn = buttons_alone_on_slack(
            "quick-reply-buttons-slack-refused@example.com",
            false,
            ChatDelete::Refused,
        )
        .await;
        assert_eq!(
            quick_reply_title(&turn.sent),
            Some("Dravr"),
            "bug: buttons with no agent behind them must be headed by the product: {:?}",
            turn.sent
        );
        assert_placeholder_settled_with(&turn, "Dravr").await;
        let rows = turn.athlete.outbound_rows(&turn.session_id, 2).await;
        assert!(
            rows.iter()
                .any(|row| row["channel_message_id"] == PLACEHOLDER_TS),
            "bug: the placeholder was never settled: {rows:?}"
        );
    }

    /// Buttons alone from a bound agent when Slack refuses the delete: the
    /// placeholder ends on the agent's title, the same heading as the card.
    #[tokio::test(flavor = "multi_thread")]
    async fn buttons_alone_from_an_agent_settle_an_undeletable_placeholder_with_its_title() {
        let turn = buttons_alone_on_slack(
            "quick-reply-buttons-agent-refused@example.com",
            true,
            ChatDelete::Refused,
        )
        .await;
        assert_eq!(
            quick_reply_title(&turn.sent),
            Some("Own Agent"),
            "bug: the agent's buttons must be headed by the agent: {:?}",
            turn.sent
        );
        assert_placeholder_settled_with(&turn, "Own Agent").await;
    }

    /// Buttons alone on Telegram, which can delete: the card goes out, then
    /// the placeholder is deleted rather than left reading "thinking…" or
    /// rewritten into a heading.
    #[tokio::test(flavor = "multi_thread")]
    async fn buttons_alone_delete_the_placeholder_where_the_channel_can() {
        let athlete = athlete_on(
            Channel::Telegram,
            FENCE_ONLY,
            "quick-reply-buttons-telegram@example.com",
        )
        .await;
        let (api_base, edits) = telegram_api().await;
        let adapters = Arc::new(OfflineSendAdapters::on_api_base(&api_base));
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        athlete.answered().await;

        for _ in 0..100 {
            if !adapters.deletes().is_empty() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            adapters.deletes(),
            [(
                TELEGRAM_USER.to_owned(),
                TELEGRAM_PLACEHOLDER_ID.to_string()
            )],
            "bug: the placeholder of a reply with no words was not deleted; edits: {:?}",
            edits.lock().unwrap()
        );
        let egress = adapters.egress();
        let card_at = egress
            .iter()
            .position(|call| matches!(call, Egress::Send(m) if is_quick_reply_card(&seen(m))))
            .unwrap_or_else(|| panic!("bug: the quick replies were never sent: {egress:?}"));
        let delete_at = egress
            .iter()
            .position(|call| matches!(call, Egress::Delete { .. }))
            .unwrap();
        assert!(
            card_at < delete_at,
            "bug: the placeholder must be deleted after the reply's messages are out: {egress:?}"
        );
        assert!(
            !edits.lock().unwrap().iter().any(|edit| edit == "Dravr"),
            "bug: a deleted placeholder was also rewritten: {:?}",
            edits.lock().unwrap()
        );
    }

    /// A reply too long for one Telegram message, from a bound agent, ending
    /// on quick replies: every part goes out once, in order, and the card
    /// follows the last of them headed by the agent.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_split_reply_from_an_agent_sends_every_part_once_then_its_card() {
        let sentence =
            "Ta sortie longue de dimanche était bien dosée et ton allure est restée stable. ";
        let long = sentence.repeat(70);
        let reply = format!(
            "{}\n\n```dravr-actions\n[\"Oui, même rythme\", \"Plus facile\"]\n```",
            long.trim_end()
        );
        let athlete = athlete_on(
            Channel::Telegram,
            &reply,
            "quick-reply-split-agent@example.com",
        )
        .await;
        select_own_agent(
            &athlete.resources.common.repos,
            athlete.user_id,
            athlete.tenant_id,
        )
        .await;
        let adapters = Arc::new(OfflineSendAdapters::default());
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        athlete.answered().await;

        let sent = reply_turn(&adapters, |sent| sent.iter().any(is_quick_reply_card)).await;
        let words = words_sent(&sent);
        assert!(
            words.len() >= 2,
            "fixture precondition: the reply splits into several messages: {sent:?}"
        );
        assert_eq!(
            words.concat().matches(sentence.trim_end()).count(),
            70,
            "bug: every sentence must be sent exactly once across the parts"
        );
        let card_at = sent.iter().position(is_quick_reply_card).unwrap();
        let last_words_at = sent
            .iter()
            .rposition(|s| matches!(s, Seen::Words(_)))
            .unwrap();
        assert_eq!(
            (card_at, sent.len()),
            (last_words_at + 1, card_at + 1),
            "bug: the card must follow the last part of the words and close the reply: {sent:?}"
        );
        assert_eq!(
            quick_reply_title(&sent),
            Some("Own Agent"),
            "bug: the card of a split reply is headed by its agent"
        );
    }

    /// The pillars walk ends on the platform's own wrap-up, offering the
    /// agent of a newly covered pillar. The platform wrote it, so no agent
    /// heads its buttons even though the athlete's thread is bound to one:
    /// the card is titled with the product's name, and the wrap-up's words
    /// are sent exactly once.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_walk_wrap_up_sends_its_words_once_and_titles_its_offer_dravr() {
        let athlete = athlete("Bonjour, on commence.", "quick-reply-walk@example.com").await;
        select_own_agent(
            &athlete.resources.common.repos,
            athlete.user_id,
            athlete.tenant_id,
        )
        .await;
        let adapters = Arc::new(OfflineSendAdapters::default());
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        athlete.answered().await;
        let first_turn = sends_until(&adapters, |sent| !sent.is_empty()).await.len();
        athlete.end_the_walk_on_fuelling().await;

        athlete
            .write_nth(Arc::<OfflineSendAdapters>::clone(&adapters), 2)
            .await;
        let (_, wrap_up_id) = athlete.answered_nth(2).await;
        let conversation = athlete.dm_conversation().await;
        let wrap_up = athlete.assistant_content(&conversation, &wrap_up_id).await;

        let sent = sends_until(&adapters, |sent| {
            sent[first_turn.min(sent.len())..]
                .iter()
                .any(|s| matches!(s, Seen::Card(..)))
        })
        .await;
        let turn = &sent[first_turn..];
        let offer = turn
            .iter()
            .find_map(|s| match s {
                Seen::Card(title, body, values)
                    if values.iter().any(|v| v == "ta:add:fuelling") =>
                {
                    Some((title.as_str(), body.as_str()))
                }
                Seen::Card(..) | Seen::Words(_) | Seen::Other => None,
            })
            .unwrap_or_else(|| panic!("bug: the wrap-up's team offer was never sent: {turn:?}"));
        assert_eq!(
            offer,
            ("Dravr", ""),
            "bug: the platform's wrap-up is headed by the product, never repeating its words"
        );
        let first_line = wrap_up.lines().next().unwrap_or_default().trim();
        assert!(
            !first_line.is_empty(),
            "fixture precondition: the wrap-up has words"
        );
        let carrying = words_sent(turn)
            .iter()
            .filter(|body| body.contains(first_line))
            .count();
        assert_eq!(
            carrying, 1,
            "bug: the wrap-up's words must be sent exactly once: {turn:?}"
        );
    }

    /// Buttons alone while the athlete is near their daily cap, on a Slack
    /// stand-in answering `chat.delete` as `chat_delete` says: the card,
    /// then the usage line, as the reply turn sent them. Returns the turn
    /// and the usage line.
    async fn buttons_alone_near_the_cap(
        email: &str,
        chat_delete: ChatDelete,
    ) -> (SlackTurn, String) {
        let athlete = athlete(FENCE_ONLY, email).await;
        athlete.near_the_daily_cap().await;
        let api = slack_api(chat_delete).await;
        let adapters = Arc::new(OfflineSendAdapters::on_api_base(&api.base));
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        let (session_id, _) = athlete.answered().await;

        let sent = reply_turn(&adapters, |sent| !words_sent(sent).is_empty()).await;
        let card_at = sent
            .iter()
            .position(is_quick_reply_card)
            .unwrap_or_else(|| panic!("bug: the quick replies were never sent: {sent:?}"));
        let words = words_sent(&sent);
        assert_eq!(
            words.len(),
            1,
            "bug: the only words a buttons-only reply sends are the usage line: {sent:?}"
        );
        let notice = words[0].to_owned();
        let notice_at = sent
            .iter()
            .position(|s| matches!(s, Seen::Words(_)))
            .unwrap();
        assert!(
            card_at < notice_at,
            "bug: the usage line is sent after the reply: {sent:?}"
        );
        (
            SlackTurn {
                athlete,
                api,
                adapters,
                session_id,
                sent,
            },
            notice,
        )
    }

    /// Near the cap, buttons alone: the usage line goes out after the card,
    /// and the placeholder is deleted after it, never settled with it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_quota_line_never_settles_the_placeholder_of_a_reply_with_no_words() {
        let (turn, notice) =
            buttons_alone_near_the_cap("quick-reply-quota@example.com", ChatDelete::Accepted).await;
        assert_placeholder_deleted(&turn, "Dravr").await;
        assert!(
            !turn.api.edit_texts().iter().any(|edit| edit == &notice),
            "bug: the placeholder was settled with the usage line: {:?}",
            turn.api.edit_texts()
        );
    }

    /// Near the cap, buttons alone, and Slack refuses the delete: the
    /// placeholder ends on the card's title, never on the usage line.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_quota_line_never_settles_an_undeletable_placeholder() {
        let (turn, notice) = buttons_alone_near_the_cap(
            "quick-reply-quota-refused@example.com",
            ChatDelete::Refused,
        )
        .await;
        // The placeholder is closed after the last message goes out.
        assert_placeholder_settled_with(&turn, "Dravr").await;
        assert!(
            !turn.api.edit_texts().iter().any(|edit| edit == &notice),
            "bug: the placeholder was settled with the usage line: {:?}",
            turn.api.edit_texts()
        );
    }

    /// The words every send carried, in order, once `count` of them arrived.
    async fn words_once(adapters: &OfflineSendAdapters, count: usize) -> Vec<String> {
        let mut words = Vec::new();
        for _ in 0..100 {
            words = adapters
                .sends()
                .iter()
                .filter_map(|message| match seen(message) {
                    Seen::Words(body) => Some(body),
                    Seen::Card(..) | Seen::Other => None,
                })
                .collect();
            if words.len() >= count {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        words
    }

    /// A turn that answers nothing while the athlete is near their daily cap:
    /// the empty-reply fallback goes out, and the usage line follows it rather
    /// than vanishing with the turn.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_quota_line_follows_the_fallback_of_an_empty_reply() {
        let baseline = athlete("", "quick-reply-empty@example.com").await;
        let baseline_adapters = Arc::new(OfflineSendAdapters::default());
        baseline
            .write(Arc::<OfflineSendAdapters>::clone(&baseline_adapters))
            .await;
        baseline.answered().await;
        let fallback = words_once(&baseline_adapters, 1).await;
        assert_eq!(
            fallback.len(),
            1,
            "bug: an empty reply away from the cap sends the fallback alone: {fallback:?}"
        );

        let athlete = athlete("", "quick-reply-empty-quota@example.com").await;
        athlete.near_the_daily_cap().await;
        let adapters = Arc::new(OfflineSendAdapters::default());
        athlete
            .write(Arc::<OfflineSendAdapters>::clone(&adapters))
            .await;
        athlete.answered().await;
        let words = words_once(&adapters, 2).await;
        assert_eq!(
            words.len(),
            2,
            "bug: the fallback, then the usage line: {words:?}"
        );
        assert_eq!(
            words[0], fallback[0],
            "bug: the fallback comes first, as it does away from the cap: {words:?}"
        );
        assert_ne!(
            words[1], fallback[0],
            "bug: the second message is the usage line, not the fallback again: {words:?}"
        );
    }

    impl Athlete {
        /// Leave the athlete's DM thread on a pillars walk whose every topic
        /// burned its probe budget, with a fuelling answer landed and the
        /// Fuelling agent published by someone else, so their next turn ends
        /// the walk on a wrap-up offering that agent.
        async fn end_the_walk_on_fuelling(&self) {
            let repos = &self.resources.common.repos;
            let (author_id, author_tenant) =
                create_active_user(&self.resources, "quick-reply-walk-author@example.com").await;
            publish_catalogue_agent(repos, author_id, author_tenant, "Fuelling Agent", "Fuel.")
                .await;
            let user_id = self.user_id.to_string();
            repos
                .memory
                .upsert_user_fact(&UpsertUserFactParams {
                    tenant_id: self.tenant_id,
                    user_id: &user_id,
                    agent_id: None,
                    scope: MemoryScope::User,
                    kind: FactKind::Preference,
                    pillar: Some(Pillar::Fuelling),
                    predicate_code: PredicateCode::States,
                    object: "an answer about fuelling",
                    confidence: 0.9,
                    source: FactSource::Onboarding,
                    valid_until: None,
                    source_msg_id: None,
                    transport_policy: TransportPolicy::AnyTransport,
                    ai_consent_sources: &[],
                })
                .await
                .unwrap();
            let mut state = OnboardingState::start(
                (Timestamp::now() - Elapsed::hours(1)).to_rfc3339(),
                GuidedFlow::Pillars,
            )
            .with_audience(WalkAudience::Private);
            for _ in 0..MAX_PROBE_ATTEMPTS {
                state = state.with_delivered_probe(CoverageTarget::NorthStar.slug());
                for pillar in Pillar::ALL {
                    state = state.with_delivered_probe(CoverageTarget::Pillar(pillar).slug());
                }
            }
            let conversation = self.dm_conversation().await;
            repos
                .chat
                .set_conversation_onboarding_state(
                    &conversation,
                    Some(&state.to_column().unwrap()),
                    self.tenant_id,
                )
                .await
                .unwrap();
        }

        /// Spend 90% of the athlete's daily message cap, so their next turn
        /// carries the approaching-cap notice.
        async fn near_the_daily_cap(&self) {
            let repos = &self.resources.common.repos;
            let user = repos
                .users
                .get_global(self.user_id)
                .await
                .unwrap()
                .expect("the athlete exists");
            let config = default_admin_config();
            let counters = UsageCounterService::new(repos.usage_counters.as_ref(), config);
            let tenant = self.tenant_id.to_string();
            let user_id = self.user_id.to_string();
            let limit = counters
                .check_limit_for_tier(&tenant, &user_id, "daily_messages", &user.tier)
                .await
                .unwrap()
                .limit;
            counters
                .increment(&tenant, &user_id, "daily_messages", limit * 9 / 10)
                .await
                .unwrap();
        }
    }
}
