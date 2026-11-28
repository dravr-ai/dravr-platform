// ABOUTME: The claim on one routine for one local day of its owner: a slot never posts twice, however many wakes deliver it
// ABOUTME: Taken before any model call, released when nothing could be attempted, marked posted when the reply landed

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Once a day per routine, across replicas (ADR-036).
//!
//! Cloud Tasks may deliver a wake twice, and two replicas may run it at once.
//! Before a routine's turn runs, its day is claimed in `platform_post_claims`
//! under [`PostPurpose::Routine`], keyed by the routine's id, and retaken only
//! once the last claim predates its owner's local midnight. A turn that ran
//! keeps the claim even when its reply was withheld, so a routine costs at
//! most one model call a day; only a firing nothing could be attempted for
//! releases it. A claim marked posted is what the daily cap counts.
//!
//! The morning brief and the routines people build with the agent claim their
//! day here. The check-in claims its own, under its own purpose, because an
//! athlete's reply that day is read as answering it.

use dravr_tronc::dates::{Timestamp, Zone};
use pierre_core::models::{PostPurpose, Routine, TenantId};
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;

/// Why a routine's day could not be claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimRefusal {
    /// The day is already claimed: posted, withheld or running.
    AlreadyClaimed,
    /// The claim could not be taken (logged): the owner's local midnight is
    /// out of range, or the store failed.
    Failed,
}

/// The claim on one routine for one local day of its owner.
pub(crate) struct DayClaim<'a> {
    resources: &'a ServerContext,
    tenant: TenantId,
    owner: Uuid,
    /// The routine's id: one claim per routine per day.
    subject: String,
    lease: String,
}

impl<'a> DayClaim<'a> {
    /// Claim `routine`'s day on its owner's clock `zone`.
    ///
    /// # Errors
    ///
    /// [`ClaimRefusal::AlreadyClaimed`] when the day is taken, and
    /// [`ClaimRefusal::Failed`] when the claim could not be attempted.
    pub(crate) async fn take(
        resources: &'a ServerContext,
        routine: &Routine,
        zone: &Zone,
        now: Timestamp,
    ) -> Result<DayClaim<'a>, ClaimRefusal> {
        // The owner's local midnight: a claim taken before it was an earlier day's.
        let Ok(since) = zone.start_of_day(zone.date_at(now)) else {
            warn!(routine_id = %routine.id, "Routine: its owner's local midnight is out of range");
            return Err(ClaimRefusal::Failed);
        };
        let subject = routine.id.to_string();
        let claimed = resources
            .common
            .repos
            .platform_post_claims
            .claim_platform_post_since(
                routine.tenant_id,
                routine.owner_user_id,
                PostPurpose::Routine.as_str(),
                &subject,
                since,
                now,
            )
            .await;
        match claimed {
            Ok(Some(lease)) => Ok(DayClaim {
                resources,
                tenant: routine.tenant_id,
                owner: routine.owner_user_id,
                subject,
                lease,
            }),
            Ok(None) => Err(ClaimRefusal::AlreadyClaimed),
            Err(e) => {
                warn!(error = %e, routine_id = %routine.id, "Routine: the day's claim failed");
                Err(ClaimRefusal::Failed)
            }
        }
    }

    /// Release the day: nothing could be attempted, so a later wake may try.
    pub(crate) async fn release(self) {
        let released = self
            .resources
            .common
            .repos
            .platform_post_claims
            .release_platform_post(
                self.tenant,
                self.owner,
                PostPurpose::Routine.as_str(),
                &self.subject,
                &self.lease,
            )
            .await;
        if let Err(e) = released {
            warn!(error = %e, "Routine: releasing the claim of a firing nothing was attempted for failed");
        }
    }

    /// Mark the day posted: the reply landed, and the daily cap counts it.
    pub(crate) async fn mark_posted(self, now: Timestamp) {
        let marked = self
            .resources
            .common
            .repos
            .platform_post_claims
            .mark_platform_post_posted(
                self.tenant,
                self.owner,
                PostPurpose::Routine.as_str(),
                &self.subject,
                &self.lease,
                now,
            )
            .await;
        match marked {
            Ok(true) => {}
            Ok(false) => warn!("Routine: the claim no longer held the day's row"),
            Err(e) => warn!(error = %e, "Routine: marking the day posted failed"),
        }
    }
}
