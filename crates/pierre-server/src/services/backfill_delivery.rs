// ABOUTME: The two ways a proactive notice reaches an athlete — channel adapter, or in-app turn
// ABOUTME: Routing and body composition stay with the caller; this module only puts the notice where it goes
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Delivery for [`ServerBackfillNotifier`](super::backfill_notifier) and for
//! the messaging copy of the coach's first post
//! ([`FirstSyncPoster`](super::first_sync_post::FirstSyncPoster)).
//!
//! A messaging conversation is written to by handing an outgoing message to
//! that channel's adapter; a first-party (web/mobile) conversation is written
//! to by persisting a turn into the thread the client already reads. The
//! caller decides which applies and what the notice says — these two types
//! only carry it there, so the decision and the mechanics stay separable.
//!
//! The caller also checks the channel's window before it hands a notice to
//! [`ChannelDelivery`] ([`ResolvedRoute::window_open`]), the check the
//! check-in and the commitment verdict pass: a notice the channel may not
//! carry unprompted goes to the app instead (carnet#1672).

use pierre_core::transport::TransportPolicy;
use std::iter::once;
use std::str::FromStr;

use dravr_canot::channel::MessagingChannel;
use dravr_canot::turn::ConversationTurnId;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_BACKFILL_PUSH_BODY, KEY_BACKFILL_PUSH_TITLE,
};
use pierre_core::models::messaging::{
    ChannelConfig, ChannelType, DeliveryReceipt, MessageContent, OutgoingMessage,
};
use pierre_core::models::{AddMessageParams, AnsweringAgent, PostPurpose, TenantId};
use pierre_database::repositories::SessionChat;
use pierre_database::RepositoryRegistry;
use pierre_services::messaging_broadcast::resolve_linked_targets;
use pierre_services::messaging_window::{channel_allows_proactive, session_last_inbound};
use serde_json::Value;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::services::adapter_resolver::AdapterResolver;
use crate::services::channel_bot::config_tenant;
use crate::services::messaging_ingress::addressing::reply_recipient;
use crate::services::messaging_ingress::block_render::{channel_ceiling, fan_out, RenderedReply};
use crate::services::messaging_ingress::outbound_persist::{
    persist_outbound_row, OutboundRowParams,
};
use crate::services::messaging_ingress::outbound_retry::{
    enqueue_failed_outbound, FailedOutbound, TranscriptRecord,
};

#[cfg(feature = "client-notifications")]
use pierre_notifications::{
    events::push_policy, models::NotificationCategory as CommNotifCategory, DispatchRequest,
    NotificationService, PushTier, TenantId as CommTenantId,
};
#[cfg(feature = "client-notifications")]
use std::sync::Arc;

/// What `messaging.proactive_held` and a notice's ledger rows call a
/// backfill-completion notice: the answer to a question a background read
/// held up, or the one line saying its data landed.
pub(crate) const PURPOSE_BACKFILL_COMPLETE: &str = PostPurpose::BackfillComplete.as_str();

/// What `messaging.proactive_held` and a notice's ledger rows call a
/// provider-reconnect notice.
pub(crate) const PURPOSE_PROVIDER_REAUTH: &str = "provider_reauth";

/// Whether `channel` takes a free-form send outside its window and fails it
/// only afterwards: `WhatsApp` answers HTTP 200 and reports error 131047 in a
/// status webhook. A proactive notice sent there leaves a ledger row per
/// message ([`NoticeLedger`]) so that webhook can find it.
pub(crate) fn reports_window_failure_late(channel: ChannelType) -> bool {
    matches!(channel, ChannelType::WhatsApp)
}

/// Routing pieces resolved for a proactive notice: where to deliver it plus
/// which tenant owns the channel config/adapter.
pub(crate) struct ResolvedRoute {
    /// Messaging-session id (the `id` column of `messaging_sessions`). Carried so
    /// a send failure can persist the dropped notice as an outbound message row
    /// under this session before queuing it for retry — exactly as the
    /// synchronous reply path does.
    pub session_id: String,
    /// Channel slug (e.g. `"telegram"`) for config load + logging.
    pub channel_str: String,
    /// Parsed channel type for adapter selection + the outgoing message.
    pub channel_type: ChannelType,
    /// Channel-native conversation id the notice routes to (the exact chat).
    pub recipient: String,
    /// Channel-native user id, the key for the per-channel locale override.
    pub channel_user_id: String,
    /// Tenant that owns the channel config + outbound adapter — the
    /// BOT/channel-owner tenant. Differs from the session's own tenant for a
    /// cross-tenant bot (a user DMs an admin-owned bot); equals it for a
    /// single-tenant self-host. Used ONLY for the config load + send; the
    /// session lookup, warmed-cache read, and chat re-entry all stay on the
    /// user's own tenant.
    pub channel_tenant_id: TenantId,
    /// The athlete's last inbound message on the session, which opens the
    /// channel's window for a message they did not ask for.
    pub last_inbound: Option<Timestamp>,
}

impl ResolvedRoute {
    /// The route to the exact chat a messaging `session` row names, as
    /// `get_session_by_pierre_conversation_id` projects it, for the session's
    /// own tenant `tenant_id` and the athlete `user_id` the notice is for.
    /// `None` when the row lacks channel routing or names a channel this
    /// build does not know.
    ///
    /// `channel_conversation_id` keys the group/DM split: it holds a group's
    /// native chat id and is NULL for a DM (one DM per user; `reply_recipient`
    /// also reads an empty string as absent). A DM is addressed by the
    /// channel-native user id (the `WhatsApp` phone, say), as the synchronous
    /// reply addresses a private one. Requiring the chat id once dropped every
    /// DM notice silently.
    pub(crate) async fn of_session(
        repos: &RepositoryRegistry,
        session: &Value,
        tenant_id: TenantId,
        user_id: Uuid,
    ) -> Option<Self> {
        // `id` is the `messaging_sessions.id` column: the session a notice
        // queued for retry after a failed send is persisted under.
        let session_id = session.get("id").and_then(Value::as_str)?;
        let channel_str = session.get("channel_type").and_then(Value::as_str)?;
        let channel_user_id = session.get("channel_user_id").and_then(Value::as_str)?;
        let recipient = reply_recipient(
            session
                .get("channel_conversation_id")
                .and_then(Value::as_str),
            channel_user_id,
        );
        let Ok(channel_type) = ChannelType::from_str(channel_str) else {
            warn!(channel = %channel_str, "Proactive notice: the session names an unknown channel");
            return None;
        };
        let chat =
            SessionChat::from_column(session.get("is_direct_message").and_then(Value::as_bool));
        let channel_tenant_id = if chat == SessionChat::Room {
            // A room's session is filed under the bot that sits in it.
            tenant_id
        } else {
            channel_owner_tenant(repos, user_id, channel_type, channel_user_id, tenant_id).await
        };
        Some(Self {
            session_id: session_id.to_owned(),
            channel_str: channel_str.to_owned(),
            channel_type,
            recipient: recipient.to_owned(),
            channel_user_id: channel_user_id.to_owned(),
            channel_tenant_id,
            last_inbound: session_last_inbound(session),
        })
    }

    /// Whether the channel may be written to unprompted on this route at
    /// `now` — [`channel_allows_proactive`], the check the check-in and the
    /// commitment verdict pass: Meta's 24-hour window on `WhatsApp` and
    /// Messenger, always on the bot channels.
    pub(crate) fn window_open(&self, now: Timestamp) -> bool {
        channel_allows_proactive(self.channel_type, self.last_inbound, now)
    }
}

/// The tenant that owns the channel config and outbound adapter for the
/// direct chat `(channel, channel_user_id)` of the athlete `user_id`: the
/// bot's tenant when they write to an admin-owned bot, which differs from the
/// session's own tenant `session_tenant`.
///
/// Read off the athlete's own links, so a link another workspace holds for
/// the same chat under another account decides nothing. When they linked the
/// chat through several bots, the one that serves them
/// (`resolve_channel_config`: their workspace's own, else the deployment's)
/// sends, or the latest linked when none of them does. With no link (a
/// self-host where the user owns the bot) the session's tenant owns the
/// config.
async fn channel_owner_tenant(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    channel: ChannelType,
    channel_user_id: &str,
    session_tenant: TenantId,
) -> TenantId {
    let messaging = repos.messaging.as_ref();
    // Oldest link first, as the repository lists them.
    let linked: Vec<TenantId> = resolve_linked_targets(messaging, user_id)
        .await
        .into_iter()
        .filter(|link| link.channel_type == channel && link.recipient_id == channel_user_id)
        .map(|link| link.tenant_id)
        .collect();
    let latest = match linked.as_slice() {
        [] => return session_tenant,
        [only] => return *only,
        [.., latest] => *latest,
    };
    let serving = messaging
        .resolve_channel_config(session_tenant, &channel.to_string())
        .await
        .inspect_err(
            |e| warn!(error = %e, "Proactive notice: the config serving the athlete could not be read"),
        )
        .ok()
        .flatten()
        .as_ref()
        .and_then(config_tenant);
    serving
        .filter(|tenant| linked.contains(tenant))
        .unwrap_or(latest)
}

/// Where the messages of one proactive notice a channel took are recorded:
/// one outbound `messaging_messages` row each, keyed by the channel's own id
/// for it and stamped with the notice's purpose. A delivery failure the
/// channel reports afterwards names only that id; the row leads it back to
/// the notice, its athlete and its thread.
pub(crate) struct NoticeLedger<'send> {
    /// Repository registry — the message log the rows land in.
    pub repos: &'send RepositoryRegistry,
    /// The session's own tenant, which the rows are filed under.
    pub session_tenant_id: TenantId,
    /// The messaging session the notice was sent on.
    pub session_id: &'send str,
    /// Channel slug for the rows.
    pub channel: &'send str,
    /// What the notice says.
    pub purpose: &'send str,
    /// The assistant chat row the notice is stored as in the conversation,
    /// when it is: a re-delivery then has nothing to write.
    pub chat_message_id: Option<&'send str>,
}

impl NoticeLedger<'_> {
    /// Record one message of the notice the channel took, under the id its
    /// receipt carries. Best-effort, logged by the shared insert.
    pub(crate) async fn record(&self, outgoing: &OutgoingMessage, receipt: &DeliveryReceipt) {
        persist_outbound_row(
            self.repos.messaging.as_ref(),
            &OutboundRowParams {
                session_tenant_id: self.session_tenant_id,
                session_id: self.session_id,
                channel: self.channel,
                receipt_id: receipt.channel_message_id.as_deref(),
                delivered: true,
                chat_message_id: self.chat_message_id,
                proactive_purpose: Some(self.purpose),
            },
            outgoing,
        )
        .await;
    }
}

/// Sends a proactive notice out through a messaging channel's adapter.
pub(crate) struct ChannelDelivery<'a> {
    /// Repository registry — the retry queue for a dropped notice, and the
    /// ledger for one a channel fails afterwards.
    pub repos: &'a RepositoryRegistry,
    /// Resolves `(tenant, channel)` to an adapter plus its config.
    pub resolver: &'a dyn AdapterResolver,
    /// What the notice says, as `messaging.proactive_held` and its ledger
    /// rows name it.
    pub purpose: &'a str,
}

impl ChannelDelivery<'_> {
    /// Hand the notice to the channel's adapter. Returns whether every part
    /// went out; a part that failed is queued for the retry worker, and one
    /// with nowhere to go is logged.
    ///
    /// A notice can be long — an agent answer over a deep window, or a
    /// templated list. The channel accepts a bounded message and rejects
    /// anything past it, so the notice goes out as ordered parts, each inside
    /// the ceiling, rather than being dropped whole. The parts go out in the
    /// order the live reply path sends them ([`RenderedReply::into_messages`]):
    /// the words, the card of buttons that answers them, the charts the agent
    /// drew, the reconnect control, then any usage notice. Every part
    /// carries one fresh proactive turn id, not the originating turn's, so a
    /// split notice still reads as one turn in the transcript.
    ///
    /// `chat_message_id` is the assistant row the notice is already stored as
    /// in the conversation (an agent answer the platform post wrote), `None`
    /// for a templated notice the conversation does not hold.
    pub(crate) async fn send(
        &self,
        route: ResolvedRoute,
        user_id: Uuid,
        tenant_id: TenantId,
        reply: RenderedReply,
        chat_message_id: Option<&str>,
    ) -> bool {
        let ResolvedRoute {
            session_id,
            channel_str,
            channel_type,
            recipient,
            channel_user_id: _,
            channel_tenant_id,
            last_inbound: _,
        } = route;

        let turn_id = ConversationTurnId::new();
        let ceiling = channel_ceiling(channel_type);
        let outgoing = |content: MessageContent| OutgoingMessage {
            channel_type,
            recipient_id: recipient.clone(),
            content,
            turn_id,
            reply_to: None,
            thread_id: None,
        };
        let parts: Vec<OutgoingMessage> = reply
            .into_messages()
            .into_iter()
            .flat_map(|content| fan_out(outgoing(content), ceiling))
            .collect();
        if parts.is_empty() {
            warn!(
                channel = %channel_str,
                "Proactive push: the reply rendered to nothing for this channel; nothing sent"
            );
            return false;
        }

        // Load the channel config + adapter from the BOT/channel-owner tenant
        // (resolved via the channel link), NOT the user's own tenant — the
        // Telegram bot config lives under the bot tenant for a cross-tenant bot.
        let Some((adapter, channel_config)) = self
            .resolver
            .resolve(channel_tenant_id, &channel_str, channel_type)
            .await
        else {
            return false;
        };

        let push_user_id = user_id.to_string();
        let failed = FailedOutbound {
            transcript: Some(TranscriptRecord {
                tenant_id,
                session_id: &session_id,
            }),
            queue_tenant_id: channel_tenant_id,
            user_id: Some(&push_user_id),
            channel: &channel_str,
            expires_at: None,
            reauth: None,
        };
        let ledger = reports_window_failure_late(channel_type).then(|| NoticeLedger {
            repos: self.repos,
            session_tenant_id: tenant_id,
            session_id: &session_id,
            channel: &channel_str,
            purpose: self.purpose,
            chat_message_id,
        });
        self.send_parts(
            parts,
            adapter.as_ref(),
            &channel_config,
            &failed,
            ledger.as_ref(),
        )
        .await
    }

    /// Send the parts in order. Returns whether every part went out.
    ///
    /// A part the channel refuses outright — an error that is not retryable,
    /// such as a 4xx or Slack's `ok: false` naming a malformed block — does not
    /// hold back the rest, which still go out now. Queuing everything behind
    /// it would keep the words, charts and controls the channel accepts
    /// waiting on a re-send that is refused the same way. The refused part
    /// itself is still recorded and queued like any failure, so it is never
    /// silently dropped: the worker dead-letters it after its attempts.
    ///
    /// The window is checked before a notice gets here: the caller sends a
    /// proactive notice only on a route whose window is open
    /// ([`ResolvedRoute::window_open`]) and delivers it in the app otherwise.
    /// What fails here retryably fails synchronously — a network error, a
    /// rate limit, a 5xx — and is persisted and queued for the background
    /// retry worker, never silently dropped, exactly as the synchronous reply
    /// does. The message row lands on the user/session tenant, the queue row
    /// on the bot/channel-owner tenant so the worker resolves the right
    /// channel config on re-send. The parts after a retryable failure are
    /// queued too: sending them now would put a continuation in front of its
    /// own opening.
    ///
    /// `WhatsApp`'s out-of-window refusal (error 131047) never arrives here:
    /// Meta accepts the send with HTTP 200 and fails it afterwards in a status
    /// webhook, and a free-form re-send outside the window would fail the same
    /// way, so the retry queue is no answer to it. On such a channel each part
    /// the channel took is recorded in `ledger` instead, which is how that
    /// webhook finds the notice and re-delivers it in the app
    /// ([`crate::services::messaging_ingress::window_failure`]).
    async fn send_parts(
        &self,
        parts: Vec<OutgoingMessage>,
        adapter: &dyn MessagingChannel,
        channel_config: &ChannelConfig,
        failed: &FailedOutbound<'_>,
        ledger: Option<&NoticeLedger<'_>>,
    ) -> bool {
        let mut every_part_sent = true;
        let mut remaining = parts.into_iter();
        while let Some(outgoing) = remaining.next() {
            let e = match adapter.send(&outgoing, channel_config).await {
                Ok(receipt) => {
                    if let Some(ledger) = ledger {
                        ledger.record(&outgoing, &receipt).await;
                    }
                    continue;
                }
                Err(e) => e,
            };
            every_part_sent = false;
            if !e.is_retryable() {
                warn!(
                    error = %e,
                    channel = %failed.channel,
                    "The channel refused a part of a proactive notice; the rest still go out"
                );
                self.enqueue_dropped(adapter, &outgoing, failed).await;
                continue;
            }
            warn!(error = %e, channel = %failed.channel, "Failed to send a proactive notice on channel");
            for dropped in once(outgoing).chain(remaining.by_ref()) {
                self.enqueue_dropped(adapter, &dropped, failed).await;
            }
            return false;
        }
        every_part_sent
    }

    /// Record `dropped` and queue it for the retry worker, logging a failure
    /// to do either.
    async fn enqueue_dropped(
        &self,
        adapter: &dyn MessagingChannel,
        dropped: &OutgoingMessage,
        failed: &FailedOutbound<'_>,
    ) {
        if let Err(enqueue_err) =
            enqueue_failed_outbound(self.repos.messaging.as_ref(), adapter, dropped, failed).await
        {
            error!(error = %enqueue_err, "Proactive push: failed to enqueue dropped notice for retry");
        }
    }
}

/// A notice the platform wrote from the athlete's data, ready to store.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DerivedNotice<'a> {
    /// Its words.
    pub body: &'a str,
    /// How many activities it lists or counts.
    pub count: usize,
    /// The AI-consent keys of what it was derived from, so a consent
    /// withdrawn later keeps the row from the history a model reads, as it
    /// does a reply derived from the same data.
    pub ai_consent_sources: &'a [String],
    /// The stored form of the buttons it ends on
    /// ([`pierre_chat_pipeline::stages::command_persistence::actions_content_blocks`]);
    /// `None` for words alone.
    pub content_blocks: Option<&'a str>,
}

/// Writes a completion notice into a first-party conversation.
pub(crate) struct InAppDelivery<'a> {
    /// Repository registry — the conversation the notice is persisted into.
    pub repos: &'a RepositoryRegistry,
    /// Localized strings for the app-notification title and body.
    pub strings: &'a MessagingStringsRegistry,
    /// Notification service, or `None` when notifications are not configured.
    /// The persisted turn is the delivery either way.
    #[cfg(feature = "client-notifications")]
    pub notifications: Option<&'a Arc<NotificationService>>,
    /// The stamp of the backfilled data the notice lists or counts
    /// (carnet#769), carried by the persisted turn and the notification alike.
    pub transport_policy: TransportPolicy,
}

impl InAppDelivery<'_> {
    /// Deliver the notice into a first-party (web/mobile) conversation.
    ///
    /// There is no adapter to hand it to: those clients read a thread by
    /// fetching its messages, so persisting an assistant turn IS the delivery,
    /// and the participant read marker turns it into an unread badge on the
    /// conversation list. The notification dispatched after it is the ping — a
    /// feed row, and the linked chat when the athlete has one (no device is
    /// pushed until carnet#1857) — so a suppressed or unconfigured notification
    /// costs the ping, never the data.
    ///
    /// Written through `add_message` rather than the pipeline's
    /// `persist_assistant_response`, which does two extra things a proactive
    /// notice must not inherit. It advances the participant's read marker past
    /// the message — right for a reply the athlete is sitting in front of,
    /// wrong here, since it would mark the notice read before anyone saw it and
    /// take the unread badge with it. And it fans the reply out to a bound
    /// group's shared transcript, where one athlete's own activity history is
    /// not what the room asked for.
    pub(crate) async fn deliver(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        conversation_id: &str,
        locale: &str,
        body: String,
        count: usize,
    ) {
        if self
            .persist(user_id, tenant_id, conversation_id, body, count)
            .await
            .is_some()
        {
            self.push_app_notification(user_id, tenant_id, locale, count, self.transport_policy)
                .await;
        }
    }

    /// Persist the notice into a first-party conversation without the app
    /// push [`Self::deliver`] raises after it: for a notice that loaded no
    /// activities, which the push's "N activities loaded" would misstate.
    /// The stored turn and its unread badge are the delivery. Answers the
    /// stored turn's id; `None` (logged) when it could not be stored.
    pub(crate) async fn persist(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        conversation_id: &str,
        body: String,
        count: usize,
    ) -> Option<String> {
        let notice = DerivedNotice {
            body: &body,
            count,
            ai_consent_sources: &[],
            content_blocks: None,
        };
        self.persist_derived(user_id, tenant_id, conversation_id, notice)
            .await
    }

    /// [`Self::persist`] for a notice the platform wrote from the athlete's
    /// provider data ([`DerivedNotice`]).
    pub(crate) async fn persist_derived(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        conversation_id: &str,
        notice: DerivedNotice<'_>,
    ) -> Option<String> {
        let DerivedNotice {
            body,
            count,
            ai_consent_sources,
            content_blocks,
        } = notice;
        let transport_policy = self.transport_policy;
        let owner = user_id.to_string();
        let answered_by = self.thread_agent(conversation_id, &owner, tenant_id).await;
        let params = AddMessageParams {
            tenant_id,
            conversation_id,
            user_id: &owner,
            role: "assistant",
            content: body,
            // Platform-authored, like a command reply: no model answered and no
            // tokens were spent, so no model is attributed.
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks,
            transport_policy,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: answered_by.as_deref().map(|agent_id| AnsweringAgent {
                agent_id,
                tenant_id,
            }),
            ai_consent_sources,
        };
        match self.repos.chat.add_message(&params).await {
            Ok(stored) => {
                info!(
                    count,
                    "Delivered a proactive notice into the in-app conversation"
                );
                Some(stored.id)
            }
            Err(e) => {
                warn!(error = %e, "Proactive notice: failed to persist the in-app turn");
                None
            }
        }
    }

    /// The agent `conversation_id` is bound to, which the notice records as
    /// having written it, as a turn's reply does (carnet#1836). `None` for a
    /// thread bound to no agent or not found, and when the read fails (logged).
    async fn thread_agent(
        &self,
        conversation_id: &str,
        owner: &str,
        tenant_id: TenantId,
    ) -> Option<String> {
        match self
            .repos
            .chat
            .get_conversation(conversation_id, owner, tenant_id)
            .await
        {
            Ok(conversation) => conversation.and_then(|c| c.agent_id),
            Err(e) => {
                warn!(error = %e, "Proactive notice: the thread's agent is unreadable, storing it unattributed");
                None
            }
        }
    }

    /// Raise only the app notification, for a notice the chat pipeline has
    /// already stored in the conversation as the agent's own answer.
    pub(crate) async fn ping(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        locale: &str,
        count: usize,
    ) {
        self.push_app_notification(user_id, tenant_id, locale, count, self.transport_policy)
            .await;
    }

    /// Raise the app notification that points at the turn just persisted.
    ///
    /// The body is a short count line, not the activity list: the list is in
    /// the thread, and a fifteen-line notification is unreadable on a lock
    /// screen. The frequency cap is deliberately NOT bypassed — the data is
    /// already delivered, so a capped or quiet-hours push loses only the ping.
    #[cfg(feature = "client-notifications")]
    async fn push_app_notification(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        locale: &str,
        count: usize,
        transport_policy: TransportPolicy,
    ) {
        let Some(service) = self.notifications else {
            return;
        };
        let rendered_count = count.to_string();
        let request = DispatchRequest {
            user_id,
            tenant_id: CommTenantId(tenant_id.as_uuid()),
            category: CommNotifCategory::Training,
            notification_type: "backfill_complete".to_owned(),
            title: self.strings.get(KEY_BACKFILL_PUSH_TITLE, locale),
            body: self
                .strings
                .render(KEY_BACKFILL_PUSH_BODY, locale, &[&rendered_count]),
            // The count is an aggregate of the backfilled provider's data.
            data: None,
            transport_policy: push_policy(transport_policy),
            image_url: None,
            actions: None,
            bypass_frequency_cap: false,
        };
        // P2: the athlete asked a question and is waiting on the answer, which
        // is more than the ambient sync confirmation P3 describes, and less
        // than the break-glass tiers above.
        match service.dispatch_with_tier(&request, PushTier::P2).await {
            Ok(outcome) => {
                info!(?outcome, "Backfill push: in-app notification dispatched");
            }
            Err(e) => {
                warn!(error = %e, "Backfill push: in-app notification failed");
            }
        }
    }

    /// App push is compiled out of this build. The completion turn is already
    /// in the conversation, so the athlete finds it on their next visit.
    #[cfg(not(feature = "client-notifications"))]
    async fn push_app_notification(
        &self,
        _user_id: Uuid,
        _tenant_id: TenantId,
        _locale: &str,
        _count: usize,
        _transport_policy: TransportPolicy,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::{AgentCategory, AnsweredBy, CreateAgentRequest, Tenant};
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::server::create_test_user;
    use std::sync::{Mutex, PoisonError};

    use async_trait::async_trait;
    use dravr_canot::error::{MessagingError, MessagingResult};
    use http::HeaderMap;
    use pierre_core::models::messaging::{DeliveryStatus, IncomingMessage};
    use pierre_database::backends::CreateSessionParams;

    /// An athlete in their own tenant owning a thread bound to an agent of
    /// theirs (or to none), and the agent's id.
    async fn thread(
        repos: &RepositoryRegistry,
        bound: bool,
    ) -> (Uuid, TenantId, String, Option<String>) {
        let user = create_test_user(&format!("{}@notice.test", Uuid::new_v4()), None);
        let user_id = repos.users.create(&user).await.unwrap();
        let tenant_id = TenantId::generate();
        let tenant = Tenant {
            id: tenant_id,
            name: "Notice tenant".to_owned(),
            slug: format!("tenant-{tenant_id}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user_id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        };
        repos.tenants.create(&tenant).await.unwrap();
        let agent_id = if bound {
            let request = CreateAgentRequest {
                title: "Notice agent".to_owned(),
                description: Some("writes the notice".to_owned()),
                system_prompt: "Answer briefly.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                sample_prompts: vec![],
                startup_query: None,
                data_requirements: None,
                purpose: None,
                when_to_use: None,
                instructions: None,
                example_inputs: None,
                example_outputs: None,
                success_criteria: None,
                max_tool_iterations: None,
            };
            Some(
                repos
                    .agents
                    .create(user_id, tenant_id, &request)
                    .await
                    .unwrap()
                    .id
                    .to_string(),
            )
        } else {
            None
        };
        let conversation = repos
            .chat
            .create_conversation(
                &user_id.to_string(),
                tenant_id,
                "Notice thread",
                "test-model",
                agent_id.as_deref(),
                None,
            )
            .await
            .unwrap();
        (user_id, tenant_id, conversation.id, agent_id)
    }

    /// The `answered_by` of the one assistant row the thread holds.
    async fn stored_answerer(
        repos: &RepositoryRegistry,
        user_id: Uuid,
        tenant_id: TenantId,
        conversation_id: &str,
        stored_id: &str,
    ) -> Option<AnsweredBy> {
        repos
            .chat
            .get_recent_messages(
                conversation_id,
                &user_id.to_string(),
                tenant_id,
                10,
                TransportPolicy::AnyTransport,
            )
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.id == stored_id)
            .expect("the notice is stored")
            .answered_by
    }

    #[tokio::test]
    async fn a_notice_in_an_agents_thread_records_the_agent_that_wrote_it() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let strings = MessagingStringsRegistry::new();
        let delivery = InAppDelivery {
            repos: &repos,
            strings: &strings,
            #[cfg(feature = "client-notifications")]
            notifications: None,
            transport_policy: TransportPolicy::AnyTransport,
        };

        let (user_id, tenant_id, conversation_id, agent_id) = thread(&repos, true).await;
        let stored = delivery
            .persist(user_id, tenant_id, &conversation_id, "Done".to_owned(), 3)
            .await
            .expect("the notice is stored");
        assert_eq!(
            stored_answerer(&repos, user_id, tenant_id, &conversation_id, &stored).await,
            agent_id.map(|agent_id| AnsweredBy {
                agent_id,
                tenant_id: Some(tenant_id.to_string()),
            }),
            "bug: the notice's row forgets which agent wrote it, or the tenant it was read in",
        );

        let (user_id, tenant_id, conversation_id, _) = thread(&repos, false).await;
        let stored = delivery
            .persist(user_id, tenant_id, &conversation_id, "Done".to_owned(), 3)
            .await
            .expect("the notice is stored");
        assert_eq!(
            stored_answerer(&repos, user_id, tenant_id, &conversation_id, &stored).await,
            None,
            "bug: a thread bound to no agent attributes its notice to one",
        );
    }

    /// A Slack stand-in that refuses every card the way Slack answers a block
    /// it will not draw (HTTP 200, `ok: false`, which canot maps to a
    /// `ChannelApiError` that is not retryable) and takes everything else.
    struct RefusesCards {
        sent: Mutex<Vec<MessageContent>>,
    }

    #[async_trait]
    impl MessagingChannel for RefusesCards {
        fn channel_type(&self) -> ChannelType {
            ChannelType::Slack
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
            if matches!(msg.content, MessageContent::Card { .. }) {
                return Err(MessagingError::ChannelApiError {
                    channel: "slack".to_owned(),
                    status_code: 200,
                    message: "invalid_blocks".to_owned(),
                });
            }
            self.sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(msg.content.clone());
            Ok(DeliveryReceipt {
                message_id: "sent".to_owned(),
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
                message_id: "sent".to_owned(),
                channel_message_id: None,
                status: DeliveryStatus::Sent,
                timestamp: Timestamp::now(),
                turn_id,
            })
        }
    }

    /// Hands back the one adapter for every channel.
    struct OneAdapter(Arc<dyn MessagingChannel>);

    #[async_trait]
    impl AdapterResolver for OneAdapter {
        async fn resolve(
            &self,
            tenant_id: TenantId,
            _channel_str: &str,
            channel_type: ChannelType,
        ) -> Option<(Arc<dyn MessagingChannel>, ChannelConfig)> {
            let config = ChannelConfig {
                id: "test-config".to_owned(),
                tenant_id: tenant_id.to_string(),
                channel_type,
                api_key: None,
                api_secret: None,
                webhook_secret: None,
                verify_token: None,
                account_id: None,
                phone_number: None,
                bot_token: None,
                is_active: true,
            };
            Some((Arc::clone(&self.0), config))
        }
    }

    #[tokio::test]
    async fn a_refused_card_is_queued_and_the_rest_of_the_notice_still_goes_out() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (user_id, tenant_id, conversation_id, _) = thread(&repos, false).await;
        let session_id = Uuid::new_v4().to_string();
        repos
            .messaging
            .create_session(&CreateSessionParams {
                id: &session_id,
                user_id: &user_id.to_string(),
                tenant_id,
                channel_type: "slack",
                channel_user_id: "U0REFUSED",
                channel_conversation_id: Some("D0REFUSED"),
                pierre_conversation_id: Some(&conversation_id),
            })
            .await
            .unwrap();
        let channel = Arc::new(RefusesCards {
            sent: Mutex::default(),
        });
        let resolver = OneAdapter(Arc::<RefusesCards>::clone(&channel));
        let delivery = ChannelDelivery {
            repos: &repos,
            resolver: &resolver,
            purpose: "routine",
        };
        let reply = RenderedReply {
            prose: vec!["Ta semaine est prête.".to_owned()],
            attachments: vec![
                MessageContent::Card {
                    title: "Dravr".to_owned(),
                    body: String::new(),
                    actions: Vec::new(),
                },
                MessageContent::Media {
                    url: "https://dravr.ai/viz/token".to_owned(),
                    mime_type: "image/png".to_owned(),
                    caption: Some("Charge".to_owned()),
                },
            ],
            notice: None,
        };

        let all_sent = delivery
            .send(
                ResolvedRoute {
                    session_id,
                    channel_str: "slack".to_owned(),
                    channel_type: ChannelType::Slack,
                    recipient: "D0REFUSED".to_owned(),
                    channel_user_id: "U0REFUSED".to_owned(),
                    channel_tenant_id: tenant_id,
                    last_inbound: Some(Timestamp::now()),
                },
                user_id,
                tenant_id,
                reply,
                None,
            )
            .await;

        assert!(
            !all_sent,
            "bug: a refused part must not report the notice sent whole"
        );
        let sent: Vec<&'static str> = channel
            .sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|content| match content {
                MessageContent::Text { .. } | MessageContent::RichText { .. } => "words",
                MessageContent::Media { .. } => "chart",
                MessageContent::Card { .. } => "card",
                MessageContent::Location { .. } => "location",
            })
            .collect();
        assert_eq!(
            sent,
            ["words", "chart"],
            "bug: the chart after a refused card must still go out, in order"
        );
        let queued = repos
            .messaging
            .claim_due_outbound(100, 60_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|entry| entry["tenant_id"].as_str() == Some(tenant_id.to_string().as_str()))
            .count();
        assert_eq!(
            queued, 1,
            "bug: only the refused card is queued, never the parts that went out"
        );
    }
}
