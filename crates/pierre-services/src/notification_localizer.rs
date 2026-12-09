// ABOUTME: The NotificationLocalizer SPI impl — renders a dispatched event in the recipient's locale and units
// ABOUTME: Sits beside the messaging sink and the persona gate as the third thing hanging off dispatch

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Notification localization at dispatch time.
//!
//! A message on a linked chat channel is read once and cannot be re-rendered
//! later, so the sentence it carries has to be right the first time. This gate
//! resolves the recipient's stored locale and unit system and renders the
//! event through [`NotificationTextRenderer`] before the pipeline persists the
//! row and the channel sink sends it.
//!
//! It hangs off the [`NotificationLocalizer`] SPI — like
//! [`crate::notification_channel_sink::MessagingChannelSink`] hangs off the
//! channel-sink SPI — because the user repository and the string registry both
//! live above `pierre-notifications`.

use std::sync::Arc;

use async_trait::async_trait;
use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
use pierre_core::models::default_locale;
use pierre_database::RepositoryRegistry;
use pierre_notifications::{EventDispatch, NotificationLocalizer, NotificationText};
use serde_json::Map;
use tracing::debug;
use uuid::Uuid;

use crate::notification_text::NotificationTextRenderer;
use crate::units::resolve_user_units;

/// Renders a dispatched event in the recipient's stored locale.
#[derive(Debug)]
pub struct UserLocaleNotificationLocalizer {
    /// Repository registry — supplies the user row carrying the locale.
    repos: Arc<RepositoryRegistry>,
    /// Localized string registry every notification sentence comes from.
    strings: Arc<MessagingStringsRegistry>,
}

impl UserLocaleNotificationLocalizer {
    /// Build the localizer from the assembled repositories and string registry.
    #[must_use]
    pub const fn new(
        repos: Arc<RepositoryRegistry>,
        strings: Arc<MessagingStringsRegistry>,
    ) -> Self {
        Self { repos, strings }
    }
}

impl UserLocaleNotificationLocalizer {
    /// `user_id`'s stored locale.
    ///
    /// A user row that cannot be read (deleted mid-dispatch, database error)
    /// falls back to the default locale rather than to English text baked into
    /// the code — the sentence still comes from the catalogue, so a locale
    /// override pushed through contremaitre still reaches it.
    async fn locale_of(&self, user_id: Uuid) -> String {
        match self.repos.users.get_global(user_id).await {
            Ok(Some(user)) => user.locale,
            Ok(None) => default_locale(),
            Err(e) => {
                debug!(
                    %user_id,
                    error = %e,
                    "notification localizer: user lookup failed; default locale"
                );
                default_locale()
            }
        }
    }
}

#[async_trait]
impl NotificationLocalizer for UserLocaleNotificationLocalizer {
    /// Render the event in the recipient's language, with every distance in
    /// the recipient's units.
    async fn localize(&self, dispatch: &EventDispatch) -> NotificationText {
        let locale = self.locale_of(dispatch.user_id).await;
        let units =
            resolve_user_units(self.repos.unit_preferences.as_ref(), dispatch.user_id).await;
        let renderer = NotificationTextRenderer::new(&self.strings, &locale).with_units(units);
        let empty = Map::new();
        let params = dispatch.params.as_object().unwrap_or(&empty);
        NotificationText {
            title: renderer.title(dispatch.event, params),
            body: renderer.body(dispatch.event, params),
            action_titles: dispatch.actions.as_ref().map_or_else(Vec::new, |specs| {
                specs
                    .iter()
                    .map(|spec| {
                        renderer
                            .action_title(spec.id, params)
                            .unwrap_or_else(|| spec.id.to_owned())
                    })
                    .collect()
            }),
        }
    }

    /// The event's generic lock-screen words in the recipient's language.
    async fn localize_for_lock_screen(&self, dispatch: &EventDispatch) -> Option<NotificationText> {
        dispatch.event.lock_screen_keys()?;
        let locale = self.locale_of(dispatch.user_id).await;
        let (title, body) =
            NotificationTextRenderer::new(&self.strings, &locale).lock_screen(dispatch.event)?;
        Some(NotificationText {
            title,
            body,
            action_titles: Vec::new(),
        })
    }
}
