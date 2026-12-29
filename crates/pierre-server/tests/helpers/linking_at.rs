// ABOUTME: The offline adapter factory with its linking origin at a stand-in the test serves
// ABOUTME: For suites that build a bot's link or exchange a provider's code without reaching either
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Each suite uses its own part of it.
#![allow(dead_code)]

use std::sync::Arc;

use axum::routing::get;
use axum::{Json, Router};
use dravr_canot::channel::MessagingChannel;
use dravr_canot::error::MessagingResult;
use pierre_core::models::messaging::ChannelType;
use pierre_services::channel_adapters::ChannelAdapterFactory;
use serde_json::{json, Value};
use tokio::net::TcpListener;

use crate::common::offline_channel::OfflineSendAdapters;

/// The offline factory, with the linking origin of every channel at a
/// stand-in the test reads back.
pub(crate) struct LinkingAt {
    origin: String,
    offline: OfflineSendAdapters,
}

impl LinkingAt {
    /// The factory whose links are asked for at `origin`.
    pub(crate) fn origin(origin: &str) -> Arc<dyn ChannelAdapterFactory> {
        Arc::new(Self {
            origin: origin.to_owned(),
            offline: OfflineSendAdapters::default(),
        })
    }

    /// The factory whose links are asked of a stand-in for Telegram and Meta,
    /// which states one bot name and one business number.
    pub(crate) async fn stand_in_bots() -> Arc<dyn ChannelAdapterFactory> {
        let app = Router::new()
            .route(
                "/{id}/getMe",
                get(|| async {
                    Json(json!({ "ok": true, "result": { "username": "standin_bot" } }))
                }),
            )
            .route(
                "/{id}",
                get(|| async { Json(json!({ "display_phone_number": "+1 555-010-0199" })) }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self::origin(&origin)
    }
}

impl ChannelAdapterFactory for LinkingAt {
    fn build(
        &self,
        channel_type: ChannelType,
        config: &Value,
    ) -> MessagingResult<Arc<dyn MessagingChannel>> {
        self.offline.build(channel_type, config)
    }

    fn status_api_base(&self) -> Option<String> {
        self.offline.status_api_base()
    }

    fn destination_api_base(&self, _channel_type: ChannelType) -> Option<String> {
        Some(self.origin.clone())
    }

    fn discord_gateway_url(&self) -> Option<String> {
        self.offline.discord_gateway_url()
    }
}
