// ABOUTME: The seam a provider connect reports to: the connection landing, and the athlete's first data landing
// ABOUTME: Installed post-Arc by the composition root, whose implementation walks the history and has the coach speak first

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What a provider connect reports once the athlete's data lands (carnet#831).
//!
//! A connect lands the athlete's first data one of two ways. A provider the
//! health sync manages is backfilled right after the connect, and a sign-in
//! connect pre-fetches its activity list; either lands data this crate sees
//! arrive. A provider read on demand — Strava and Wahoo over OAuth — has
//! neither, and its first data is the first read of its activity list.
//!
//! The routes only report which of the two happened. What the athlete is told
//! is the hook's business, and telling them runs a chat-pipeline turn this
//! crate cannot reach, so the hook is a trait the composition root installs
//! once its own `Arc` exists.
//!
//! A connection landing is reported too, whatever it lands: a usr/pwd sign-in
//! that stored a session, or an OAuth grant. The hook starts the provider's
//! history walk on it (carnet#1482), once what the connect started on the
//! session let go of it.
//!
//! The reports run in the connect's follow-up
//! ([`crate::connect_follow_up`]), queued so it runs inside a request of its
//! own (carnet#1352).

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use pierre_core::models::TenantId;
#[cfg(feature = "health-sync")]
use pierre_services::sync_failure_notice::health_sync_failure_is_told;
use uuid::Uuid;

/// Days of recent history a connect reads at once, for every provider: the
/// window the health backfill is asked for, and the reach of an on-demand
/// provider's first activity read.
///
/// Recent only, on purpose: it is what the coach's first post reads, and a
/// connect answers quickly. It is not the depth Home's training status needs —
/// one chronic window plus its CTL warm-up, 114 days at the default 42-day
/// window. The [`FirstSyncHook`] implementation asks the capture rail for that
/// depth from the status's own window once the recent data is in
/// (carnet#1043), so the two cannot drift apart.
///
/// The connect's health backfill does not read this depth: it runs the
/// incremental `SyncOrchestrator::sync_user`, whose reach is the provider's
/// own. The health sync lands sleep, recovery and daily health records, never
/// the activities the status is computed from.
pub const CONNECT_RECENT_DAYS: u32 = 30;

/// Told when a provider connect has landed, or can land, the athlete's data.
#[async_trait]
pub trait FirstSyncHook: Send + Sync {
    /// The backfill or pre-fetch a connect started landed `provider`'s data
    /// for the athlete, whose token lives in `tenant_id`. The implementation
    /// also asks for the history depth the athlete's training status needs,
    /// and starts the provider's history walk.
    async fn data_landed(&self, user_id: Uuid, tenant_id: TenantId, provider: &str);

    /// The athlete connected `provider` over OAuth, which the platform reads
    /// on demand rather than backfilling, so nothing has landed yet: the
    /// implementation reads the provider's activity list now and treats what
    /// it lands as the first data.
    async fn connected_on_demand(&self, user_id: Uuid, provider: &str);

    /// The athlete connected `backend` in `tenant_id`: a usr/pwd sign-in
    /// stored its session, or an OAuth grant landed. The implementation
    /// starts the provider's history walk, which is idempotent with a walk
    /// already owed, running or done (carnet#1482).
    async fn connected(&self, user_id: Uuid, tenant_id: TenantId, backend: &str);
}

/// The slot the composition root installs the hook into once its `Arc`
/// exists. Empty until then, and in a build or test that installs none, where
/// a connect reports to nobody.
pub type FirstSyncSlot = Arc<OnceLock<Arc<dyn FirstSyncHook>>>;

/// What a connect's finished backfill tells the athlete, from the records it
/// landed or the error it ended on.
#[cfg(feature = "health-sync")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackfillVerdict {
    /// It landed records: the failure notices re-arm, and the athlete's data
    /// is in.
    Landed,
    /// It succeeded with nothing to land: the failure notices re-arm, and
    /// there is nothing for the coach to speak about.
    LandedNothing,
    /// It failed in a way the athlete is told about.
    Failed,
    /// It failed in a way the athlete is not told about — a dead credential
    /// is the reconnect notice's, a rate limit the shared quota's, and a pull a
    /// push grant overtook nothing the athlete could change.
    FailedUntold,
}

/// Classify a finished connect backfill by the records it landed (created or
/// updated) or the error it ended on.
#[cfg(feature = "health-sync")]
pub(crate) fn backfill_verdict(
    landed: Result<u32, &dravr_enforme::EnformeError>,
) -> BackfillVerdict {
    match landed {
        Ok(0) => BackfillVerdict::LandedNothing,
        Ok(_) => BackfillVerdict::Landed,
        Err(e) if health_sync_failure_is_told(e) => BackfillVerdict::Failed,
        Err(_) => BackfillVerdict::FailedUntold,
    }
}

#[cfg(all(test, feature = "health-sync"))]
mod tests {
    use super::*;
    use dravr_enforme::EnformeError;

    /// Only a backfill that landed records reports the athlete's data landing,
    /// and with it the coach's first post (carnet#831).
    #[test]
    fn a_backfill_that_landed_records_reports_a_landing() {
        assert_eq!(backfill_verdict(Ok(1)), BackfillVerdict::Landed);
        assert_eq!(backfill_verdict(Ok(214)), BackfillVerdict::Landed);
    }

    /// A backfill that succeeded with nothing to land re-arms the failure
    /// notices, but leaves the coach nothing to speak about.
    #[test]
    fn a_backfill_that_landed_nothing_reports_no_landing() {
        assert_eq!(backfill_verdict(Ok(0)), BackfillVerdict::LandedNothing);
    }

    /// A failed backfill is never a landing: a failure the athlete can act on
    /// is told, and one they cannot is neither told nor re-armed.
    #[test]
    fn a_failed_backfill_never_reports_a_landing() {
        let outage = EnformeError::ProviderError {
            provider: "whoop".to_owned(),
            message: "HTTP 503".to_owned(),
        };
        assert_eq!(backfill_verdict(Err(&outage)), BackfillVerdict::Failed);

        let expired = EnformeError::CredentialsExpired {
            user_id: Uuid::new_v4().to_string(),
            provider: "whoop".to_owned(),
        };
        assert_eq!(
            backfill_verdict(Err(&expired)),
            BackfillVerdict::FailedUntold
        );

        let throttled = EnformeError::RateLimited {
            provider: "whoop".to_owned(),
            retry_after_secs: 60,
        };
        assert_eq!(
            backfill_verdict(Err(&throttled)),
            BackfillVerdict::FailedUntold
        );
    }
}
