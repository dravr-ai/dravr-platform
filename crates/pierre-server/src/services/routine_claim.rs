// ABOUTME: The claim on one firing of a routine: one local day of its owner, or one landed activity
// ABOUTME: Taken before any model call, released when nothing could be attempted, marked posted when the reply landed

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Once per firing, across replicas (ADR-036).
//!
//! Cloud Tasks may deliver a wake twice, two replicas may run it at once, and
//! one activity may land more than once. Before a routine's turn runs, its
//! firing is claimed in `platform_post_claims` under
//! [`PostPurpose::Routine`], or, for a coach's routine an athlete's activity
//! fires, under [`PostPurpose::RoutineAboutAthlete`]:
//!
//! - a scheduled routine claims its day ([`RoutineClaim::day`]), keyed by
//!   the routine's id and retaken only once the last claim predates its
//!   owner's local midnight;
//! - a routine an activity fires claims that activity
//!   ([`RoutineClaim::activity`]), keyed by
//!   `<routine id>:<provider>:<activity id>`, owed once: a claim marked
//!   posted is never retaken, and one that never posted is retaken only by
//!   a landing of the same activity after [`POST_CLAIM_LEASE`], when the
//!   firing holding it is presumed gone;
//! - a routine a coach built about their athletes, which an athlete's
//!   activity fires, claims that activity ([`RoutineClaim::activity_about`])
//!   and then its day about that athlete ([`RoutineClaim::day_about`]), keyed by
//!   `<routine id>:about:<athlete>`: it runs once a day for each athlete.
//!   The day is claimed only once the gates let the firing through, so a
//!   firing they held does not use it up;
//! - the unusual-break routine claims the break it tells
//!   ([`RoutineClaim::once`]), keyed by
//!   `<routine id>:break:<last training day>`, owed once in the same way: a
//!   break is told once, and a new session starts a new one.
//!
//! A turn that ran keeps the claim even when its reply was withheld, so a
//! wake delivered twice, or an activity landing twice at once, costs one
//! model call; only a firing nothing could be attempted for releases it. A
//! claim marked posted is what the daily cap counts, except one under
//! [`PostPurpose::RoutineAboutAthlete`]: those posts are held to once a day
//! for each athlete and leave the coach's cap for their other routines.
//!
//! The morning brief and the routines people build with the agent claim their
//! day here. The check-in claims its own, under its own purpose, because an
//! athlete's reply that day is read as answering it.

use dravr_tronc::dates::{Timestamp, Zone};
use pierre_core::models::{PostPurpose, Routine, TenantId};
use pierre_services::live_activities::LandedSession;
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::post_delivery::POST_CLAIM_LEASE;

/// Why a routine's firing could not be claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimRefusal {
    /// The firing is already claimed: posted, withheld or running.
    AlreadyClaimed,
    /// The claim could not be taken (logged): the owner's local midnight is
    /// out of range, or the store failed.
    Failed,
}

/// The claim on one firing of a routine.
pub(crate) struct RoutineClaim<'a> {
    resources: &'a ServerContext,
    tenant: TenantId,
    owner: Uuid,
    /// The purpose the claim's row is filed under.
    purpose: PostPurpose,
    /// What is claimed: the routine's id for its day, or the routine and the
    /// activity for a landing.
    subject: String,
    lease: String,
}

impl<'a> RoutineClaim<'a> {
    /// Claim `routine`'s day on its owner's clock `zone`.
    ///
    /// # Errors
    ///
    /// [`ClaimRefusal::AlreadyClaimed`] when the day is taken, and
    /// [`ClaimRefusal::Failed`] when the claim could not be attempted.
    pub(crate) async fn day(
        resources: &'a ServerContext,
        routine: &Routine,
        zone: &Zone,
        now: Timestamp,
    ) -> Result<RoutineClaim<'a>, ClaimRefusal> {
        let subject = routine.id.to_string();
        Self::since_midnight(resources, routine, PostPurpose::Routine, subject, zone, now).await
    }

    /// Claim `routine`'s day about `athlete`, on its owner's clock `zone`.
    ///
    /// A routine a coach built that an athlete's activity fires runs once a
    /// day for each athlete it is about.
    ///
    /// The claim is filed under `<routine id>:about:<athlete>`, which no
    /// activity's claim can spell: no provider is named `about`.
    ///
    /// # Errors
    ///
    /// As [`Self::day`].
    pub(crate) async fn day_about(
        resources: &'a ServerContext,
        routine: &Routine,
        athlete: Uuid,
        zone: &Zone,
        now: Timestamp,
    ) -> Result<RoutineClaim<'a>, ClaimRefusal> {
        let subject = format!("{}:about:{athlete}", routine.id);
        let purpose = PostPurpose::RoutineAboutAthlete;
        Self::since_midnight(resources, routine, purpose, subject, zone, now).await
    }

    /// Claim `subject` for `routine`'s owner, retaken only once the last
    /// claim on it predates their local midnight on `zone`.
    async fn since_midnight(
        resources: &'a ServerContext,
        routine: &Routine,
        purpose: PostPurpose,
        subject: String,
        zone: &Zone,
        now: Timestamp,
    ) -> Result<RoutineClaim<'a>, ClaimRefusal> {
        // The owner's local midnight: a claim taken before it was an earlier day's.
        let Ok(since) = zone.start_of_day(zone.date_at(now)) else {
            warn!(routine_id = %routine.id, "Routine: its owner's local midnight is out of range");
            return Err(ClaimRefusal::Failed);
        };
        let claimed = resources
            .common
            .repos
            .platform_post_claims
            .claim_platform_post_since(
                routine.tenant_id,
                routine.owner_user_id,
                purpose.as_str(),
                &subject,
                since,
                now,
            )
            .await;
        match claimed {
            Ok(Some(lease)) => Ok(RoutineClaim {
                resources,
                tenant: routine.tenant_id,
                owner: routine.owner_user_id,
                purpose,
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

    /// Claim `routine`'s one firing for the activity `session` landed.
    ///
    /// # Errors
    ///
    /// [`ClaimRefusal::AlreadyClaimed`] when the routine already ran for that
    /// activity or is running for it, and [`ClaimRefusal::Failed`] when the
    /// claim could not be attempted.
    pub(crate) async fn activity(
        resources: &'a ServerContext,
        routine: &Routine,
        session: &LandedSession,
        now: Timestamp,
    ) -> Result<RoutineClaim<'a>, ClaimRefusal> {
        // A provider key never contains ':', so the pair is unambiguous even
        // when the activity's id carries one.
        let key = format!("{}:{}", session.provider, session.activity_id);
        Self::owed_once(resources, routine, PostPurpose::Routine, &key, now).await
    }

    /// Claim the one firing of `routine`, which a coach built about their
    /// athletes, for the activity `session` an athlete of theirs landed.
    ///
    /// As [`Self::activity`], filed under
    /// [`PostPurpose::RoutineAboutAthlete`]: once posted, the coach's daily
    /// cap leaves it out of its count.
    ///
    /// # Errors
    ///
    /// As [`Self::activity`].
    pub(crate) async fn activity_about(
        resources: &'a ServerContext,
        routine: &Routine,
        session: &LandedSession,
        now: Timestamp,
    ) -> Result<RoutineClaim<'a>, ClaimRefusal> {
        let key = format!("{}:{}", session.provider, session.activity_id);
        Self::owed_once(
            resources,
            routine,
            PostPurpose::RoutineAboutAthlete,
            &key,
            now,
        )
        .await
    }

    /// Claim `routine`'s one firing for `key`, whatever it names: owed once,
    /// as [`Self::activity`] is.
    ///
    /// The claim is filed under `<routine id>:<key>`. A routine's id never
    /// contains ':', so its claims cannot be mistaken for another routine's.
    ///
    /// # Errors
    ///
    /// [`ClaimRefusal::AlreadyClaimed`] when the routine already ran for
    /// `key` or is running for it, and [`ClaimRefusal::Failed`] when the
    /// claim could not be attempted.
    pub(crate) async fn once(
        resources: &'a ServerContext,
        routine: &Routine,
        key: &str,
        now: Timestamp,
    ) -> Result<RoutineClaim<'a>, ClaimRefusal> {
        Self::owed_once(resources, routine, PostPurpose::Routine, key, now).await
    }

    /// Claim `routine`'s one firing for `key` under `purpose`.
    async fn owed_once(
        resources: &'a ServerContext,
        routine: &Routine,
        purpose: PostPurpose,
        key: &str,
        now: Timestamp,
    ) -> Result<RoutineClaim<'a>, ClaimRefusal> {
        let subject = format!("{}:{key}", routine.id);
        let claimed = resources
            .common
            .repos
            .platform_post_claims
            .claim_platform_post_once(
                routine.tenant_id,
                routine.owner_user_id,
                purpose.as_str(),
                &subject,
                now - POST_CLAIM_LEASE,
                now,
            )
            .await;
        match claimed {
            Ok(Some(lease)) => Ok(RoutineClaim {
                resources,
                tenant: routine.tenant_id,
                owner: routine.owner_user_id,
                purpose,
                subject,
                lease,
            }),
            Ok(None) => Err(ClaimRefusal::AlreadyClaimed),
            Err(e) => {
                warn!(error = %e, routine_id = %routine.id, "Routine: the firing's claim failed");
                Err(ClaimRefusal::Failed)
            }
        }
    }

    /// Release the claim: nothing could be attempted, so a later firing may try.
    pub(crate) async fn release(self) {
        let released = self
            .resources
            .common
            .repos
            .platform_post_claims
            .release_platform_post(
                self.tenant,
                self.owner,
                self.purpose.as_str(),
                &self.subject,
                &self.lease,
            )
            .await;
        if let Err(e) = released {
            warn!(error = %e, "Routine: releasing the claim of a firing nothing was attempted for failed");
        }
    }

    /// Mark the firing posted: the reply landed, and the daily cap counts it
    /// unless it is filed under [`PostPurpose::RoutineAboutAthlete`].
    pub(crate) async fn mark_posted(self, now: Timestamp) {
        let marked = self
            .resources
            .common
            .repos
            .platform_post_claims
            .mark_platform_post_posted(
                self.tenant,
                self.owner,
                self.purpose.as_str(),
                &self.subject,
                &self.lease,
                now,
            )
            .await;
        match marked {
            Ok(true) => {}
            Ok(false) => warn!("Routine: the claim no longer held its row"),
            Err(e) => warn!(error = %e, "Routine: marking the firing posted failed"),
        }
    }
}
