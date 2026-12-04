// ABOUTME: The messaging sink for dispatched notifications — the third sink beside persist and push
// ABOUTME: Renders through the messaging-strings registry and sends on the one open DM the user last wrote from

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Notification delivery to a user's linked chat channels.
//!
//! `dravr-commere`'s dispatcher persists the notification row and pushes to
//! Expo devices. Those are its only two sinks, so an athlete who talks to Dravr
//! on Telegram, Slack or `WhatsApp` and never installed the mobile app got
//! nothing, whatever the category.
//!
//! [`MessagingChannelSink`] is the third sink, plugged in through the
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

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_NOTIFICATION_CHANNEL_BODY,
};
use pierre_core::models::TenantId;
use pierre_database::RepositoryRegistry;
use pierre_notifications::{DispatchRequest, NotificationChannelSink};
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
}

impl fmt::Debug for MessagingChannelSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessagingChannelSink")
            .field("repos", &self.repos)
            .field("strings", &self.strings)
            .finish_non_exhaustive()
    }
}

impl MessagingChannelSink {
    /// Build the sink from the assembled repositories, string registry and
    /// the server context's adapter factory.
    #[must_use]
    pub fn new(
        repos: Arc<RepositoryRegistry>,
        strings: Arc<MessagingStringsRegistry>,
        adapters: Arc<dyn ChannelAdapterFactory>,
    ) -> Self {
        Self {
            repos,
            strings,
            adapters,
        }
    }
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

        let body = self.strings.render(
            KEY_NOTIFICATION_CHANNEL_BODY,
            &dm.target.locale,
            &[&request.title, &request.body],
        );
        let delivered =
            usize::from(send_to_target(messaging, self.adapters.as_ref(), &dm.target, body).await);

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
