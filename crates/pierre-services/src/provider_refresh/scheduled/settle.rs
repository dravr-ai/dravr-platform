// ABOUTME: What the scheduled cycle does once an athlete's pass ended: stamp a landed pass, count the rest
// ABOUTME: A held or failed pass stamps nothing, so freshness shows the gap and the cursors stay put

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Settling one athlete's scheduled pass (carnet#2112).
//!
//! [`super::budget_hold::pass_outcome`] decides what a pass amounted to;
//! [`Pass`] acts on it. Only a pass that synced every data type stamps
//! `last_sync` and re-arms the athlete's sync-failure notice: a held or failed
//! pass leaves the stamp where the last landed pass put it, so freshness reads
//! stale, and enforme's cursors stay where they were for the next pass.

use std::sync::atomic::Ordering;
use std::time::Duration;

use dravr_enforme::models::connection::ConnectedUser;
use pierre_core::models::TenantId;
use pierre_database::AuthRepos;
use pierre_providers::backend_resolver::is_mirror_backend;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::super::{record_sync_latency, SYNC_FAILURES, SYNC_SUCCESSES};
use super::{record_landed_sync, stamp_last_sync};
use crate::sync_failure_notice::SyncFailureNotices;

/// One athlete's ended pass: who it was for and where its stamp goes.
pub(super) struct Pass<'a> {
    pub(super) repos: &'a AuthRepos,
    pub(super) notices: &'a SyncFailureNotices,
    pub(super) user: &'a ConnectedUser,
    pub(super) provider_name: &'a str,
    pub(super) backend: &'a str,
    pub(super) user_uuid: Option<Uuid>,
    pub(super) tenant: Option<TenantId>,
}

impl Pass<'_> {
    /// Every data type synced: count it, stamp `last_sync` and re-arm the
    /// athlete's sync-failure notice.
    pub(super) async fn landed(&self, records_created: u32, elapsed: Duration) {
        SYNC_SUCCESSES.fetch_add(1, Ordering::Relaxed);
        record_sync_latency(elapsed);
        info!(
            user_id = self.user.user_id,
            provider = self.provider_name,
            records_created,
            elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            "Scheduled sync completed"
        );
        if let (Some(user_uuid), Some(tenant)) = (self.user_uuid, self.tenant) {
            record_landed_sync(self.repos, self.notices, user_uuid, tenant, self.backend).await;
        }
    }

    /// A rate limit stopped the pass. Nothing landed and nothing is the
    /// athlete's to act on: our own budget's refusal is reported by the cycle,
    /// hold by hold, so it logs at debug; a provider's 429 logs one warn.
    pub(super) fn held(&self, budget_held: bool, records_errored: u32) {
        SYNC_FAILURES.fetch_add(1, Ordering::Relaxed);
        if budget_held {
            debug!(
                user_id = self.user.user_id,
                provider = self.provider_name,
                records_errored,
                "Scheduled sync refused by the background share of its request budget; nothing stamped"
            );
        } else {
            warn!(
                user_id = self.user.user_id,
                provider = self.provider_name,
                backend = %self.backend,
                records_errored,
                "Scheduled sync rate limited by the provider; nothing stamped"
            );
        }
    }

    /// A data type failed for another reason. A session-read pass is still
    /// stamped, which paces its six-hourly visit (`session_sync_not_due`);
    /// any other pass is not, so its freshness shows the gap.
    pub(super) async fn failed(&self, records_errored: u32) {
        SYNC_FAILURES.fetch_add(1, Ordering::Relaxed);
        warn!(
            user_id = self.user.user_id,
            provider = self.provider_name,
            backend = %self.backend,
            records_errored,
            "Scheduled sync did not land: a data type failed"
        );
        if let (true, Some(user_uuid), Some(tenant)) =
            (is_mirror_backend(self.backend), self.user_uuid, self.tenant)
        {
            stamp_last_sync(self.repos, user_uuid, tenant, self.backend).await;
        }
    }
}
