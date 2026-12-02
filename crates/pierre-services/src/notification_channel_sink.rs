// ABOUTME: The messaging sink for dispatched notifications — the third sink beside persist and push
// ABOUTME: Renders through the messaging-strings registry and sends into the one DM the user last wrote from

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
//! It tells the person once, in the DM they last wrote from while its window
//! is open ([`send_to_last_open_dm`]) — never on every app they linked, which
//! put one copy in each (`WhatsApp` and Messenger both pinged for one missed
//! reply) and bounced every Messenger copy past Meta's 24-hour window.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_NOTIFICATION_CHANNEL_BODY,
};
use pierre_core::models::TenantId;
use pierre_database::RepositoryRegistry;
use pierre_notifications::{DispatchRequest, NotificationChannelSink};
use tracing::debug;

use crate::channel_adapters::ChannelAdapterFactory;
use crate::messaging_broadcast::send_to_last_open_dm;

/// Delivers accepted notifications into the one DM the target user last wrote
/// from while its window is open, in that link's locale.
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
        // The links are read by user, whichever bot's tenant stores them; the
        // DM sessions live under the person's own tenant, the notification's.
        let title = request.title.clone();
        let body = request.body.clone();

        let delivered = send_to_last_open_dm(
            self.repos.messaging.as_ref(),
            self.adapters.as_ref(),
            request.user_id,
            TenantId::from_uuid(request.tenant_id.as_uuid()),
            |locale| {
                self.strings
                    .render(KEY_NOTIFICATION_CHANNEL_BODY, locale, &[&title, &body])
            },
        )
        .await;

        debug!(
            user_id = %request.user_id,
            category = %request.category,
            notification_type = %request.notification_type,
            delivered,
            "Notification sent to the last open DM"
        );
        usize::from(delivered)
    }
}
