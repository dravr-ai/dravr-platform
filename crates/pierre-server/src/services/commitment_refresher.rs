// ABOUTME: ServerActivityRefresher — turns a sweep refresh into awaited provider fetches
// ABOUTME: Thin seam holding the ToolRuntime handle the tool-runtime refresh machinery needs
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Binary-side implementation of [`ActivityRefresher`].
//!
//! The sweep in `pierre_services::commitment_sweep` can read the activity
//! cache but cannot reach a provider; the authenticate-and-fetch machinery
//! lives in `pierre-tool-runtime` behind [`ToolRuntime`]. This seam owns the
//! composition-root runtime handle and forwards the sweep's refresh to
//! `commitment_refresh::refresh_commitment_activities`, which fetches the
//! commitment window from every provider the athlete has connected and writes
//! it through to the cache before it returns: the sweep tick awaits it, so no
//! fetch outlives the tick that asked for it (carnet#1920).

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::TenantId;
use pierre_services::commitment_sweep::ActivityRefresher;
use pierre_tool_runtime::commitment_refresh::refresh_commitment_activities;
use pierre_tool_runtime::ToolRuntime;
use uuid::Uuid;

/// [`ActivityRefresher`] backed by the shared tool runtime.
pub struct ServerActivityRefresher {
    /// Composition-root runtime the provider fetches authenticate through.
    /// `Arc` because the composition root shares this one runtime with every
    /// worker and route.
    runtime: Arc<dyn ToolRuntime>,
}

impl fmt::Debug for ServerActivityRefresher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerActivityRefresher")
            .finish_non_exhaustive()
    }
}

impl ServerActivityRefresher {
    /// Build the refresher over the composition-root runtime handle.
    #[must_use]
    pub fn new(runtime: Arc<dyn ToolRuntime>) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl ActivityRefresher for ServerActivityRefresher {
    async fn refresh_window(
        &self,
        user_id: Uuid,
        tenant_id: &TenantId,
        window_start: Timestamp,
    ) -> bool {
        refresh_commitment_activities(
            &self.runtime,
            user_id,
            *tenant_id,
            window_start.epoch_seconds(),
        )
        .await
    }
}
