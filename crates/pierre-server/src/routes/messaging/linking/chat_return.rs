// ABOUTME: Resolves the link a hosted success page opens back to a tenant's bot in the chat's app
// ABOUTME: Reads the tenant's channel config and asks the channel's API for the bot, as linking does
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::TenantId;
use pierre_database::RepositoryRegistry;
use pierre_routes_auth::chat_return::ChatReturn;
use pierre_services::channel_adapters::ChannelAdapterFactory;
use tracing::warn;

use super::channel_config_is_active;
use super::destination::chat_open_url;

/// How long a bot lookup that failed is not asked again. The success pages
/// that ask are public, and a lookup that succeeds is cached by the lookup
/// itself; without this, every load of a page naming a tenant whose bot the
/// channel's API refuses would call that API again.
const FAILED_LOOKUP_TTL: Duration = Duration::from_secs(300);

/// The server's [`ChatReturn`]: the tenant's bot for a channel, from the
/// same config and the same API lookups a linking URL is built from.
pub(crate) struct ServerChatReturn {
    /// The server's repositories, shared with every route: the tenant's
    /// channel config is read through them.
    repos: Arc<RepositoryRegistry>,
    /// The server's channel adapters, shared with the linking routes: they
    /// name the API origin each channel's bot lookup goes to.
    adapters: Arc<dyn ChannelAdapterFactory>,
    /// The Graph API origin a `WhatsApp` number is asked of, when configured.
    graph_api_base: Option<String>,
    /// When each tenant's channel last failed its bot lookup. Only a tenant
    /// holding a config for the channel is entered, so the map is bounded by
    /// the configured bots, never by the tenants a URL can name.
    failed_lookups: Mutex<HashMap<(TenantId, String), Instant>>,
}

impl ServerChatReturn {
    /// A resolver over the server's repositories and channel adapters.
    pub(crate) fn new(
        repos: Arc<RepositoryRegistry>,
        adapters: Arc<dyn ChannelAdapterFactory>,
        graph_api_base: Option<String>,
    ) -> Self {
        Self {
            repos,
            adapters,
            graph_api_base,
            failed_lookups: Mutex::new(HashMap::new()),
        }
    }

    /// Whether `tenant_id`'s `channel` lookup failed within [`FAILED_LOOKUP_TTL`].
    fn failed_recently(&self, tenant_id: TenantId, channel: &str) -> bool {
        let mut failed = self
            .failed_lookups
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        failed.retain(|_, at| at.elapsed() < FAILED_LOOKUP_TTL);
        failed.contains_key(&(tenant_id, channel.to_owned()))
    }

    /// Remember that `tenant_id`'s `channel` lookup failed just now.
    fn record_failure(&self, tenant_id: TenantId, channel: &str) {
        self.failed_lookups
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((tenant_id, channel.to_owned()), Instant::now());
    }
}

impl fmt::Debug for ServerChatReturn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerChatReturn").finish_non_exhaustive()
    }
}

#[async_trait]
impl ChatReturn for ServerChatReturn {
    async fn chat_url(&self, tenant_id: TenantId, channel: &str) -> Option<String> {
        let channel_type = ChannelType::from_str(channel).ok()?;
        if self.failed_recently(tenant_id, channel) {
            return None;
        }
        // A disabled config is no bot to go back to: its webhook takes nothing.
        let config = match self
            .repos
            .messaging
            .resolve_channel_config(tenant_id, channel)
            .await
        {
            Ok(config) => config.filter(channel_config_is_active)?,
            Err(e) => {
                warn!(tenant_id = %tenant_id, channel, error = %e, "Could not read the channel config for the way back to the chat");
                return None;
            }
        };
        match chat_open_url(
            channel_type,
            &config,
            self.graph_api_base.as_deref(),
            self.adapters.as_ref(),
        )
        .await
        {
            Ok(url) => url,
            Err(e) => {
                warn!(tenant_id = %tenant_id, channel, error = %e, "Could not name the bot for the way back to the chat");
                self.record_failure(tenant_id, channel);
                None
            }
        }
    }
}
