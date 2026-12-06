// ABOUTME: The messaging sink for dispatched notifications — the third sink beside persist and push
// ABOUTME: Renders through the messaging-strings registry and sends on the one open DM the user last wrote from

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Notification delivery to a user's linked chat channels.
//!
//! `dravr-commere`'s dispatcher persists the notification row, and that is
//! its only sink, so an athlete who talks to Dravr on Telegram, Slack or
//! `WhatsApp` would see nothing until they next opened the app, whatever the
//! category.
//!
//! [`MessagingChannelSink`] is the second sink, plugged in through the
//! [`NotificationChannelSink`] SPI so the dispatch pipeline keeps deciding
//! *whether* a notification is allowed (category enabled, quiet hours,
//! frequency cap) and this only decides *where else* it goes. Because it hangs
//! off `dispatch` rather than off one caller, every category that raises a
//! notification reaches messaging at once.
//!
//! It writes on one chat, the first open DM [`linked_dm_windows`] lists: the
//! one the person last wrote from, the same choice a routine's post makes
//! (carnet#1948). When no DM they wrote on is open, that is a Telegram, Slack
//! or Discord link they never wrote on, which a routine's post passes over. A
//! `WhatsApp` or Messenger DM whose 24-hour window closed is never written to,
//! since Meta refuses the send. With no open DM the notification stays in the
//! app.
//!
//! A notification about a thread links to it in the app (carnet#1948): a URL
//! button on Telegram and Messenger, a line under the text on any other chat.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_NOTIFICATION_CHANNEL_BODY, KEY_NOTIFICATION_CHANNEL_LINK_LABEL,
    KEY_NOTIFICATION_CHANNEL_LINK_LINE,
};
use pierre_core::models::messaging::{CardAction, ChannelType, MessageContent};
use pierre_core::models::{NotificationScreen, TenantId};
use pierre_database::RepositoryRegistry;
use pierre_notifications::{DispatchRequest, NotificationChannelSink};
use serde::Deserialize;
use serde_json::Value;
use tracing::{debug, info};

use crate::channel_adapters::ChannelAdapterFactory;
use crate::messaging_broadcast::{linked_dm_windows, send_to_target};

/// Delivers accepted notifications on the open DM the target user last wrote
/// from, in that link's locale.
pub struct MessagingChannelSink {
    /// Repository registry — supplies the channel-link and channel-config rows.
    repos: Arc<RepositoryRegistry>,
    /// Localized string registry the notification body is rendered through.
    strings: Arc<MessagingStringsRegistry>,
    /// Builds the adapter each linked chat is reached through: the factory
    /// of the server context this sink is installed in.
    adapters: Arc<dyn ChannelAdapterFactory>,
    /// The app's public address, which a notification's thread link is
    /// written under; `None` where none is configured, and no link is sent.
    frontend_url: Option<String>,
}

impl fmt::Debug for MessagingChannelSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessagingChannelSink")
            .field("repos", &self.repos)
            .field("strings", &self.strings)
            .field("frontend_url", &self.frontend_url)
            .finish_non_exhaustive()
    }
}

impl MessagingChannelSink {
    /// Build the sink from the assembled repositories, string registry, the
    /// server context's adapter factory and the app's public address.
    #[must_use]
    pub fn new(
        repos: Arc<RepositoryRegistry>,
        strings: Arc<MessagingStringsRegistry>,
        adapters: Arc<dyn ChannelAdapterFactory>,
        frontend_url: Option<String>,
    ) -> Self {
        Self {
            repos,
            strings,
            adapters,
            frontend_url,
        }
    }

    /// What `channel` reads for `request` in `locale`: the title and body,
    /// and the link to the thread the notification is about when it names
    /// one.
    fn content(
        &self,
        request: &DispatchRequest,
        channel: ChannelType,
        locale: &str,
    ) -> MessageContent {
        let body = self.strings.render(
            KEY_NOTIFICATION_CHANNEL_BODY,
            locale,
            &[&request.title, &request.body],
        );
        let Some(link) = self
            .frontend_url
            .as_deref()
            .and_then(|base| thread_link(base, request.data.as_ref()))
        else {
            return MessageContent::Text { body };
        };
        if draws_url_button(channel, &link) {
            return MessageContent::Card {
                title: request.title.clone(),
                body: request.body.clone(),
                actions: vec![CardAction {
                    label: self
                        .strings
                        .get(KEY_NOTIFICATION_CHANNEL_LINK_LABEL, locale),
                    action_type: URL_ACTION.to_owned(),
                    value: link,
                }],
            };
        }
        let written = self
            .strings
            .render(KEY_NOTIFICATION_CHANNEL_LINK_LINE, locale, &[&link]);
        MessageContent::Text {
            body: format!("{body}\n\n{written}"),
        }
    }
}

/// The card action type a chat draws as a button opening a URL.
const URL_ACTION: &str = "url";

/// Whether `channel` draws `link` as a URL button under the notification:
/// Telegram's inline keyboard, and Messenger, whose renderer takes the
/// template the text fits (dravr-canot). Every other chat gets the link in
/// the text (carnet#1948).
///
/// Only an `https` address is a button: Telegram refuses a button opening a
/// local development address (`http://localhost`), and the whole message
/// with it, where the text keeps it.
fn draws_url_button(channel: ChannelType, link: &str) -> bool {
    link.starts_with("https://")
        && matches!(channel, ChannelType::Telegram | ChannelType::Messenger)
}

/// The thread a notification's routing payload `data` names, as its address
/// in the app at `frontend_url`: `#chat/<id>`, with `/info` for a group's
/// info drawn over its chat, as the web app routes them (`chatRoute.ts`).
///
/// `None` for a payload that names no thread: another screen, or an id that
/// is not a plain conversation id.
fn thread_link(frontend_url: &str, data: Option<&Value>) -> Option<String> {
    let data = data?;
    let id = data.get("id").and_then(Value::as_str)?;
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return None;
    }
    let subview = match NotificationScreen::deserialize(data.get("screen")?).ok()? {
        NotificationScreen::Coach => "",
        // `WEB_THREAD_INFO_SUBVIEW` in `@pierre/shared-constants`.
        NotificationScreen::GroupInfo => "/info",
        NotificationScreen::Activity
        | NotificationScreen::Activities
        | NotificationScreen::Connections
        | NotificationScreen::Privacy
        | NotificationScreen::WhatsNew => return None,
    };
    Some(format!(
        "{}/#chat/{id}{subview}",
        frontend_url.trim_end_matches('/')
    ))
}

#[async_trait]
impl NotificationChannelSink for MessagingChannelSink {
    async fn deliver(&self, request: &DispatchRequest) -> usize {
        // The DM sessions live under the person's own tenant, which is the
        // notification's: the door reads the same pair. The send itself goes
        // through the bot that holds the link, whichever tenant stores it.
        let messaging = self.repos.messaging.as_ref();
        let tenant_id = TenantId::from_uuid(request.tenant_id.as_uuid());
        let windows =
            linked_dm_windows(messaging, request.user_id, tenant_id, Timestamp::now()).await;
        let Some(dm) = windows.open.into_iter().next() else {
            if !windows.held.is_empty() {
                info!(
                    user_id = %request.user_id,
                    notification_type = %request.notification_type,
                    held = ?windows.held,
                    "Notification kept off every DM: each window is closed"
                );
            }
            return 0;
        };

        let content = self.content(request, dm.target.channel_type, &dm.target.locale);
        let delivered = usize::from(
            send_to_target(messaging, self.adapters.as_ref(), &dm.target, content).await,
        );

        debug!(
            user_id = %request.user_id,
            category = %request.category,
            notification_type = %request.notification_type,
            channel = %dm.target.channel_type,
            delivered,
            "Notification relayed to the open DM last written from"
        );
        delivered
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::messaging::ChannelType;
    use serde_json::json;

    use super::{draws_url_button, thread_link};

    /// A thread's address in a deployed app.
    const LINK: &str = "https://app.dravr.test/#chat/c-1948";

    const APP: &str = "https://app.dravr.test/";

    #[test]
    fn a_thread_payload_links_to_the_thread_in_the_app() {
        let chat = json!({ "screen": "coach", "action": "chat", "id": "c-1948" });
        let info = json!({ "screen": "group_info", "id": "room_7" });
        assert_eq!(
            thread_link(APP, Some(&chat)).as_deref(),
            Some("https://app.dravr.test/#chat/c-1948"),
            "bug: an agent message's relay does not open its thread"
        );
        assert_eq!(
            thread_link(APP, Some(&info)).as_deref(),
            Some("https://app.dravr.test/#chat/room_7/info"),
            "bug: a group's info does not open over its chat"
        );
    }

    #[test]
    fn a_payload_naming_no_thread_links_nowhere() {
        for data in [
            json!({ "screen": "activity", "id": "1948" }),
            json!({ "screen": "connections" }),
            json!({ "screen": "retired_token", "id": "c-1948" }),
            json!({ "screen": "coach" }),
            json!({ "screen": "coach", "id": "" }),
            json!({ "screen": "coach", "id": "c/../admin" }),
            json!({ "screen": "coach", "id": "c#x" }),
        ] {
            assert_eq!(
                thread_link(APP, Some(&data)),
                None,
                "bug: a payload naming no thread links somewhere: {data}"
            );
        }
        assert_eq!(
            thread_link(APP, None),
            None,
            "bug: a notification with no payload links somewhere"
        );
    }

    #[test]
    fn only_telegram_and_messenger_draw_the_button() {
        for channel in [ChannelType::Telegram, ChannelType::Messenger] {
            assert!(
                draws_url_button(channel, LINK),
                "bug: {channel} writes the link into the text"
            );
        }
        for channel in [
            ChannelType::WhatsApp,
            ChannelType::Slack,
            ChannelType::Discord,
        ] {
            assert!(
                !draws_url_button(channel, LINK),
                "bug: {channel} draws a URL button"
            );
        }
    }

    #[test]
    fn a_local_address_stays_in_the_text() {
        assert!(
            !draws_url_button(ChannelType::Telegram, "http://localhost:5173/#chat/c-1948"),
            "bug: a dev stack's local address is drawn as a Telegram button, which Telegram refuses"
        );
    }
}
