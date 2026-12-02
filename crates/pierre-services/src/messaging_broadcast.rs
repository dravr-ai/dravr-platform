// ABOUTME: The proactive outbound path — send a localized text on every channel a user has linked
// ABOUTME: One implementation for account notices, notification fan-out, and any other platform push

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Platform-initiated messaging.
//!
//! "Proactive" means the platform starts the turn — an account-approved
//! notice, a dispatched notification, a backfill-ready ping — rather than
//! replying to something the athlete said. Every such send resolves the same
//! three things: which channels the user has linked, what locale each link
//! speaks, and which adapter and channel config deliver to it.
//!
//! [`send_to_linked_channels`] is that resolution, written once. Callers supply
//! only the body, as a closure over the link's locale, so a user linked on two
//! channels with two locales gets each in their own language from one call.
//!
//! A message that should reach the person once — a notification — goes
//! instead to the one DM they last wrote from while its window is open
//! ([`dm_windows`], [`send_to_last_open_dm`]): the rule every platform post
//! and notice shares, with Meta's 24-hour window
//! ([`channel_allows_proactive`]).

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use dravr_canot::channel::MessagingChannel;
use dravr_canot::rich_text::{parse_markdown, render_rich_text};
use dravr_canot::turn::ConversationTurnId;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::DEFAULT_LOCALE;
use pierre_core::models::messaging::{ChannelConfig, ChannelType, MessageContent, OutgoingMessage};
use pierre_core::models::TenantId;
use pierre_database::backends::MessagingRepository;
use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;

use crate::channel_adapters::ChannelAdapterFactory;

/// Build a proactive text message: a fresh conversation turn with no reply or
/// thread linkage.
///
/// So `turn_id` is a fresh [`ConversationTurnId`] and both `reply_to` and
/// `thread_id` are `None`. Reply messages, which carry the inbound turn id, a
/// `reply_to`, or a `thread_id`, construct [`OutgoingMessage`] inline.
#[must_use]
pub fn proactive_text(
    channel_type: ChannelType,
    recipient_id: String,
    body: String,
) -> OutgoingMessage {
    OutgoingMessage {
        channel_type,
        recipient_id,
        content: MessageContent::Text { body },
        turn_id: ConversationTurnId::new(),
        reply_to: None,
        thread_id: None,
    }
}

/// Build a proactive message from a body authored in inline markdown.
///
/// The `**bold**`, `*italic*` and `` `code` `` runs are converted here into
/// the rich-text dialect each channel's renderer translates into its native
/// formatting.
///
/// Separate from [`proactive_text`] rather than replacing it, because the two
/// make opposite promises about the body. A `RichText` body is parsed, so
/// markup in it becomes formatting, and each channel's renderer then escapes
/// that channel's own metacharacters (Telegram's HTML, Slack's `& < >`,
/// Discord's markdown). A `Text` body is not parsed, and it is escaped on the
/// way out on Telegram only — its renderer runs `encode_text` over it, which
/// keeps agent prose like "HR <100 bpm" from mangling the parse. Slack and
/// Discord pass a `Text` body through as native markup, so a value
/// interpolated into one is inert on Telegram alone. Routing every proactive
/// push through this one would turn a stored value that happens to contain a
/// marker into live formatting.
///
/// Reach for it when the *string* owns the markup, as the intake questions do:
/// they ship `**1**` in all five locales, and in a `Text` envelope the athlete
/// reads the asterisks instead of a bold numeral. Reach for it too, over a body
/// passed through `escape_markdown` first, when text people typed — a member's
/// name, a chat's title — goes into a chat: the escape stops their `*` and `_`
/// being parsed as markup here, and each renderer escapes what its channel
/// would parse (Telegram's HTML, Slack's `& < >`, Discord's markdown), which is
/// how the group digest is posted into a group's chat. Slack's mrkdwn has no
/// escape for `*`, `_` or `~`, so there a name wrapped in them still renders as
/// formatting.
#[must_use]
pub fn proactive_rich_text(
    channel_type: ChannelType,
    recipient_id: String,
    body: &str,
) -> OutgoingMessage {
    OutgoingMessage {
        channel_type,
        recipient_id,
        content: MessageContent::RichText {
            body: render_rich_text(&parse_markdown(body)),
        },
        turn_id: ConversationTurnId::new(),
        reply_to: None,
        thread_id: None,
    }
}

/// One channel a user can be reached on: which adapter, which recipient id
/// there, which locale that link speaks, and which tenant's bot holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedChannelTarget {
    /// Channel the link belongs to.
    pub channel_type: ChannelType,
    /// The user's identifier *on that channel* (chat id, Slack user id, …).
    pub recipient_id: String,
    /// BCP-47 locale recorded on the link, or [`DEFAULT_LOCALE`] when it
    /// records none.
    pub locale: String,
    /// The tenant that stores the link: the tenant of the bot that holds this
    /// chat, whose channel config is the one that can post into it. For a link
    /// made through the deployment bot this is the bot's tenant, not the
    /// athlete's own.
    pub tenant_id: TenantId,
}

/// Resolve every channel `user_id` can be reached on, whichever tenant's bot
/// holds each link.
///
/// Reads the user's links by `user_id` across tenants
/// (`MessagingRepository::list_channel_links_for_user`), not under one tenant:
/// ingress stores a link made through the deployment bot under the bot's
/// tenant, while the athlete lives in a personal tenant of their own, so a read
/// scoped to the athlete's tenant never reaches it. A user id is strictly
/// narrower than a tenant — each row names the person it belongs to — and the
/// platform is messaging that same person about themselves, so the result is
/// only ever the recipient's own chats. Callers pass the id of the user being
/// notified, never one taken from a request.
///
/// Split out from [`send_to_linked_channels`] because this half is the whole
/// decision — who gets told, where, in what language, and through which bot —
/// while the half after it is a network call to a channel host. Links with an
/// unreadable shape, an unknown channel type, or no valid tenant are skipped,
/// so a single malformed row cannot silence the athlete's other channels.
pub async fn resolve_linked_targets(
    messaging: &dyn MessagingRepository,
    user_id: Uuid,
) -> Vec<LinkedChannelTarget> {
    let links = match messaging
        .list_channel_links_for_user(&user_id.to_string())
        .await
    {
        Ok(links) => links,
        Err(e) => {
            warn!(error = %e, "Failed to list channel links for proactive send");
            return Vec::new();
        }
    };

    let mut targets = Vec::with_capacity(links.len());
    for link in &links {
        let Some(channel_str) = link.get("channel_type").and_then(Value::as_str) else {
            continue;
        };
        let Some(recipient) = link.get("channel_user_id").and_then(Value::as_str) else {
            continue;
        };
        let Ok(channel_type) = ChannelType::from_str(channel_str) else {
            warn!(channel = %channel_str, "Unknown channel type on link; skipping proactive send");
            continue;
        };
        let Some(tenant_id) = link
            .get("tenant_id")
            .and_then(Value::as_str)
            .and_then(|raw| TenantId::parse_str(raw).ok())
        else {
            warn!(channel = %channel_str, "Channel link carries no valid tenant; skipping proactive send");
            continue;
        };
        targets.push(LinkedChannelTarget {
            channel_type,
            recipient_id: recipient.to_owned(),
            locale: link
                .get("locale")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_LOCALE)
                .to_owned(),
            tenant_id,
        });
    }
    targets
}

/// Send a localized text on every messaging channel `user_id` has linked, and
/// report how many were delivered.
///
/// Each link is delivered by the bot that holds it: the channel config is read
/// under the link's own tenant ([`LinkedChannelTarget::tenant_id`]), because
/// that is the bot the chat was opened with and the only one that can post
/// into it.
///
/// `body_for_locale` is called once per link with that link's BCP-47 locale, so
/// the caller renders through the messaging-strings registry rather than
/// passing a pre-baked string in one language.
///
/// Best-effort by contract: a link whose channel is unconfigured, whose adapter
/// cannot be built, or whose send fails is logged and skipped. A user with no
/// links delivers to zero channels, which is not an error — it is an athlete
/// who only uses the app.
pub async fn send_to_linked_channels<F>(
    messaging: &dyn MessagingRepository,
    adapters: &dyn ChannelAdapterFactory,
    user_id: Uuid,
    body_for_locale: F,
) -> usize
where
    F: Fn(&str) -> String,
{
    let targets = resolve_linked_targets(messaging, user_id).await;

    // One config lookup per bot, not per link: a user linked twice through the
    // same bot would otherwise re-read and re-parse the same row.
    let mut senders: HashMap<(TenantId, ChannelType), (Arc<dyn MessagingChannel>, ChannelConfig)> =
        HashMap::new();
    let mut delivered = 0;

    for target in &targets {
        let channel_str = target.channel_type.to_string();
        let bot = (target.tenant_id, target.channel_type);
        if let Entry::Vacant(slot) = senders.entry(bot) {
            let Some(sender) = resolve_target_sender(messaging, adapters, target).await else {
                continue;
            };
            slot.insert(sender);
        }
        let Some((adapter, config)) = senders.get(&bot) else {
            continue;
        };

        let outgoing = proactive_text(
            target.channel_type,
            target.recipient_id.clone(),
            body_for_locale(&target.locale),
        );
        if let Err(e) = adapter.send(&outgoing, config).await {
            warn!(error = %e, channel = %channel_str, "Proactive channel send failed");
        } else {
            info!(channel = %channel_str, "Proactive message sent on linked channel");
            delivered += 1;
        }
    }

    delivered
}

/// Meta's re-engagement window for `WhatsApp` and Messenger: outside it a text
/// the platform starts is refused.
const REENGAGEMENT_WINDOW: Elapsed = Elapsed::hours(24);

/// Whether a message the platform starts may be sent on `channel` at `now`,
/// the person having last written there at `last_inbound`.
///
/// `last_inbound` is the person's last message on the exact session the send
/// would go to — per session and not per user, because one person can hold a
/// DM plus a group chat on the same channel and only one of them may be open.
///
/// A missing `last_inbound` reads as closed on the windowed channels: a send
/// that bounces is worse than one that waits.
#[must_use]
pub fn channel_allows_proactive(
    channel: ChannelType,
    last_inbound: Option<Timestamp>,
    now: Timestamp,
) -> bool {
    match channel {
        // Bot-initiated messages are unrestricted for a user who started the bot.
        ChannelType::Telegram | ChannelType::Slack | ChannelType::Discord => true,
        // Meta's 24-hour customer-service window.
        // LIMITATION(registre#832): `ChannelType::WhatsApp` has no template send.
        ChannelType::WhatsApp | ChannelType::Messenger => {
            last_inbound.is_some_and(|at| now - at < REENGAGEMENT_WINDOW)
        }
    }
}

/// The person's last inbound message on a messaging session row.
///
/// That is the `last_inbound` [`channel_allows_proactive`] reads. Only an
/// inbound message touches the session, so its `last_message_at` is that
/// instant; `None` when the row carries none that parses, which the window
/// reads as closed.
#[must_use]
pub fn session_last_inbound(session: &Value) -> Option<Timestamp> {
    session
        .get("last_message_at")
        .and_then(Value::as_str)
        .and_then(|raw| Timestamp::parse_from_rfc3339(raw).ok())
}

/// A linked DM the platform may write into now: the link, the DM's session
/// row, and when the person last wrote there.
#[derive(Debug, Clone)]
pub struct OpenDmSession {
    /// The link that addresses the DM.
    pub target: LinkedChannelTarget,
    /// The DM's messaging session row; it carries an `id` and a
    /// `pierre_conversation_id`.
    pub session: Value,
    /// When the person last wrote on the DM.
    pub last_inbound: Option<Timestamp>,
}

/// A person's linked DMs as a platform message sees them at one instant.
#[derive(Debug, Clone, Default)]
pub struct DmWindows {
    /// The DM they last wrote from, among those the platform may write into
    /// unprompted: the one place a platform message goes.
    pub open: Option<OpenDmSession>,
    /// The channels whose DM may not be written into unprompted now: the
    /// window closed.
    pub held: Vec<ChannelType>,
}

/// `user_id`'s linked DMs at `now`: the one they last wrote from among those
/// whose channel may be written to unprompted, and the channels a closed
/// window holds.
///
/// A DM's session is stored under the person's own tenant (`person_tenant`),
/// never the bot's. A link with no DM session, or whose session carries no id
/// or conversation, is neither open nor held: no DM was ever opened there.
pub async fn dm_windows(
    messaging: &dyn MessagingRepository,
    user_id: Uuid,
    person_tenant: TenantId,
    now: Timestamp,
) -> DmWindows {
    let mut open: Vec<OpenDmSession> = Vec::new();
    let mut held: Vec<ChannelType> = Vec::new();
    for target in resolve_linked_targets(messaging, user_id).await {
        let channel_str = target.channel_type.to_string();
        // `None` is the DM's empty chat id.
        let session = match messaging
            .get_session_by_channel_identity(
                person_tenant,
                &channel_str,
                &target.recipient_id,
                None,
            )
            .await
        {
            Ok(Some(session)) => session,
            Ok(None) => continue,
            Err(e) => {
                warn!(error = %e, channel = %channel_str, "DM session lookup failed");
                continue;
            }
        };
        let last_inbound = session_last_inbound(&session);
        if !channel_allows_proactive(target.channel_type, last_inbound, now) {
            info!(channel = %channel_str, "the DM's window is closed");
            held.push(target.channel_type);
            continue;
        }
        let addressable = session.get("id").and_then(Value::as_str).is_some()
            && session
                .get("pierre_conversation_id")
                .and_then(Value::as_str)
                .is_some();
        if addressable {
            open.push(OpenDmSession {
                target,
                session,
                last_inbound,
            });
        }
    }
    DmWindows {
        open: open.into_iter().max_by_key(|dm| dm.last_inbound),
        held,
    }
}

/// Send a localized text into the one DM `user_id` last wrote from among those
/// open now ([`dm_windows`]), and report whether it was delivered.
///
/// A platform message reaches a person once, in the chat they are using — not
/// on every app they ever linked, where one copy lands per app and a
/// Messenger or `WhatsApp` copy past its window bounces. `false` when no DM is
/// open or the send failed, both logged.
pub async fn send_to_last_open_dm<F>(
    messaging: &dyn MessagingRepository,
    adapters: &dyn ChannelAdapterFactory,
    user_id: Uuid,
    person_tenant: TenantId,
    body_for_locale: F,
) -> bool
where
    F: Fn(&str) -> String,
{
    let windows = dm_windows(messaging, user_id, person_tenant, Timestamp::now()).await;
    let Some(dm) = windows.open else {
        info!(held = ?windows.held, "no open DM for a proactive send");
        return false;
    };
    let target = &dm.target;
    let channel_str = target.channel_type.to_string();
    let Some((adapter, config)) = resolve_target_sender(messaging, adapters, target).await else {
        return false;
    };
    let outgoing = proactive_text(
        target.channel_type,
        target.recipient_id.clone(),
        body_for_locale(&target.locale),
    );
    match adapter.send(&outgoing, &config).await {
        Ok(_) => {
            info!(channel = %channel_str, "Proactive message sent on the last open DM");
            true
        }
        Err(e) => {
            warn!(error = %e, channel = %channel_str, "Proactive channel send failed");
            false
        }
    }
}

/// Resolve the adapter and config of the bot that posts into `target`'s chat.
///
/// That is the bot the link's own tenant ([`LinkedChannelTarget::tenant_id`])
/// holds on the link's channel, built by `adapters`: the factory of the
/// server context the send belongs to, so a proactive message leaves through
/// what a webhook reply leaves through. `None` (logged) when that bot is
/// unconfigured or its config cannot be read.
///
/// The half of [`send_to_linked_channels`] that picks the sending bot, so the
/// choice can be checked without posting to a channel host.
pub async fn resolve_target_sender(
    messaging: &dyn MessagingRepository,
    adapters: &dyn ChannelAdapterFactory,
    target: &LinkedChannelTarget,
) -> Option<(Arc<dyn MessagingChannel>, ChannelConfig)> {
    let channel_type = target.channel_type;
    let channel_str = channel_type.to_string();
    let raw_config = match messaging
        .get_channel_config(target.tenant_id, &channel_str)
        .await
    {
        Ok(Some(cfg)) => cfg,
        Ok(None) => {
            warn!(channel = %channel_str, "No channel config for proactive send");
            return None;
        }
        Err(e) => {
            warn!(error = %e, "Failed to load channel config for proactive send");
            return None;
        }
    };
    let adapter = adapters
        .build(channel_type, &raw_config)
        .inspect_err(|e| {
            warn!(
                error = %e,
                channel = %channel_str,
                tenant_id = %target.tenant_id,
                "Failed to build adapter for proactive send"
            );
        })
        .ok()?;
    let config: ChannelConfig = serde_json::from_value(raw_config)
        .inspect_err(|e| {
            warn!(error = %e, "Failed to deserialize channel config for proactive send");
        })
        .ok()?;
    Some((adapter, config))
}
