// ABOUTME: The engine's reconcile: every pending wake queued again, so a lost one costs at most the wait for the next run
// ABOUTME: Schedules a routine afresh when it has no slot still open, and reschedules a built-in whose preference changed

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Reconcile (ADR-036).
//!
//! A wake Cloud Tasks lost, or one never queued because the API refused it,
//! is queued again by [`RoutineEngine::reconcile`]: at every start and from
//! the 3-hourly capture cron. Wakes are named by what they fire and when, so
//! re-queuing a pending one queues nothing new. A routine an activity fires
//! has no schedule and is never queued.
//!
//! Before it queues anything the reconcile gives every human coach their brief,
//! keeps each coaching group's digest routine in step with the group's own
//! digest mode, so a group switched on since the last run has a wake for its
//! next Monday and one switched off costs none, and gives every athlete who
//! holds an unfinished commitment their verdict routine.

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{Routine, RoutineKind, TenantId};
use pierre_database::repositories::{NextFiring, CONSENT_SOURCE_RECONCILE};
use pierre_services::break_nudge_events;
use tracing::{info, warn};
use uuid::Uuid;

use super::{ReconcileOutcome, RoutineEngine};
use crate::mcp::resources::ServerContext;
use crate::services::commitment_verdict::ensure_commitment_routines;
#[cfg(feature = "client-groups")]
use crate::services::group_digest_routine::ensure_group_digests;
use crate::services::morning_brief::ensure_morning_briefs;
use crate::services::routine_waker::{SystemJob, Wake};

impl RoutineEngine {
    /// Queue every pending wake again: each active routine's next firing —
    /// scheduled afresh when it has none, or when its slot passed or belongs
    /// to a zone the recipient left — and each system job's next run.
    ///
    /// # Errors
    ///
    /// Returns a database error only when the tenant list cannot be read.
    pub async fn reconcile(&self, now: Timestamp) -> AppResult<ReconcileOutcome> {
        let Some(resources) = self.ctx.upgrade() else {
            return Ok(ReconcileOutcome::default());
        };
        let mut outcome = ReconcileOutcome::default();
        let tenants = resources.common.repos.tenants.get_all().await?;
        // Boxed for the same reason as the brief's firing: it reads every
        // coach's groups.
        Box::pin(ensure_morning_briefs(
            &resources,
            &tenants,
            now,
            &mut outcome,
        ))
        .await;
        #[cfg(feature = "client-groups")]
        Box::pin(ensure_group_digests(
            &resources,
            &tenants,
            now,
            &mut outcome,
        ))
        .await;
        ensure_commitment_routines(&resources, now, &mut outcome).await;
        for tenant in tenants {
            self.reconcile_tenant(&resources, tenant.id, now, &mut outcome)
                .await;
        }
        self.queue_system_jobs(now, &mut outcome).await;
        info!(
            routines = outcome.routines,
            queued = outcome.queued,
            errors = outcome.errors,
            "routines reconciled"
        );
        Ok(outcome)
    }

    /// Queue every active routine of `tenant_id` again, counting into `outcome`.
    async fn reconcile_tenant(
        &self,
        resources: &ServerContext,
        tenant_id: TenantId,
        now: Timestamp,
        outcome: &mut ReconcileOutcome,
    ) {
        let routines = match resources
            .common
            .repos
            .routines
            .active_routines(tenant_id)
            .await
        {
            Ok(routines) => routines,
            Err(e) => {
                warn!(error = %e, tenant_id = %tenant_id, "Routines: a tenant's routines are unreadable");
                outcome.errors += 1;
                return;
            }
        };
        close_orphan_grants(resources, tenant_id, now, outcome).await;
        for routine in routines {
            outcome.routines += 1;
            match self.reconcile_one(resources, &routine, now).await {
                Ok(true) => outcome.queued += 1,
                Ok(false) => {}
                Err(e) => {
                    warn!(error = %e, routine_id = %routine.id, "Routines: reconciling a routine failed");
                    outcome.errors += 1;
                }
            }
        }
    }

    /// Queue each system job's current or next run, counting into `outcome`.
    async fn queue_system_jobs(&self, now: Timestamp, outcome: &mut ReconcileOutcome) {
        for job in SystemJob::ALL {
            match self
                .waker
                .queue(Wake::system(job, job.current_or_next(now)))
                .await
            {
                Ok(()) => outcome.queued += 1,
                Err(e) => {
                    warn!(error = %e, job = job.as_str(), "Routines: a system job's wake was not queued");
                    outcome.errors += 1;
                }
            }
        }
    }

    /// Schedule the built-in routine of `kind` that `owner` has, at `now`,
    /// once its preference changed. Logged when it fails: the next reconcile
    /// schedules it.
    pub async fn reschedule(
        &self,
        tenant_id: TenantId,
        owner: Uuid,
        kind: RoutineKind,
        now: Timestamp,
    ) {
        let Some(resources) = self.ctx.upgrade() else {
            return;
        };
        match resources
            .common
            .repos
            .routines
            .builtin_routine(tenant_id, owner, kind)
            .await
        {
            Ok(Some(routine)) if routine.schedule().is_some() => {
                if let Err(e) = self.reconcile_one(&resources, &routine, now).await {
                    warn!(error = %e, kind = kind.as_str(), "Routines: rescheduling failed; the next reconcile retries");
                }
            }
            Ok(_) => {}
            Err(e) => {
                warn!(error = %e, kind = kind.as_str(), "Routines: the routine to reschedule is unreadable");
            }
        }
    }

    /// Queue `routine`'s next firing, scheduling it afresh when it has none
    /// still open. `true` when a wake was queued.
    pub(super) async fn reconcile_one(
        &self,
        resources: &ServerContext,
        routine: &Routine,
        now: Timestamp,
    ) -> AppResult<bool> {
        let Some(clock) = Self::clock_of(resources, routine).await? else {
            return Ok(false);
        };
        let (zone, schedule, window) = (clock.zone, clock.schedule, clock.window);
        let pending = match (routine.next_slot, routine.next_fire) {
            (Some(slot), Some(fire)) if schedule.holds_slot(&zone, slot) && now < slot + window => {
                Some(fire)
            }
            _ => None,
        };
        let fire = if let Some(fire) = pending {
            fire
        } else {
            let Some(slot) = schedule.current_or_next(&zone, now, window) else {
                return Ok(false);
            };
            let next = NextFiring {
                slot: Some(slot),
                fire: Some(slot),
                deferrals: 0,
            };
            let moved = resources
                .common
                .repos
                .routines
                .schedule_routine(routine.tenant_id, routine.id, routine.next_fire, next, now)
                .await?;
            if !moved {
                // A delivery or a preference change moved it first.
                return Ok(false);
            }
            slot
        };
        self.waker
            .queue(Wake::routine(routine.tenant_id.as_uuid(), routine.id, fire))
            .await?;
        Ok(true)
    }

    /// Schedule `routine` from its current slot, ignoring the one it holds.
    pub(super) async fn reconcile_with_fresh_slot(
        &self,
        resources: &ServerContext,
        routine: &Routine,
        now: Timestamp,
    ) -> AppResult<bool> {
        let unscheduled = Routine {
            next_slot: None,
            ..routine.clone()
        };
        self.reconcile_one(resources, &unscheduled, now).await
    }
}

/// Close every consent history of `tenant_id` that ends on a grant of the
/// unusual-break routine whose row is gone, counting a failure into
/// `outcome`.
///
/// A binary that knew nothing of the receipts wipes the row on an account
/// reset without recording the withdrawal; this ends such a history on what
/// stands.
async fn close_orphan_grants(
    resources: &ServerContext,
    tenant_id: TenantId,
    now: Timestamp,
    outcome: &mut ReconcileOutcome,
) {
    match resources
        .common
        .repos
        .routine_consents
        .close_orphan_grants(tenant_id, now)
        .await
    {
        Ok(0) => {}
        Ok(closed) => {
            info!(closed, tenant_id = %tenant_id, "Routines: consent histories ending on a grant with no routine were closed");
            // Each is a withdrawal, counted like any other: no person, no
            // tenant.
            for _ in 0..closed {
                break_nudge_events::turned_off(true, CONSENT_SOURCE_RECONCILE);
            }
        }
        Err(e) => {
            warn!(error = %e, tenant_id = %tenant_id, "Routines: orphaned grants could not be closed");
            outcome.errors += 1;
        }
    }
}

/// Schedule `owner`'s check-in afresh now that their cadence changed.
///
/// The cadence write unscheduled the routine, so a wake queued for the old
/// cadence finds nothing to fire. Before the engine is installed this does
/// nothing, and the start-up reconcile schedules it.
pub async fn reschedule_check_in(resources: &ServerContext, tenant_id: TenantId, owner: Uuid) {
    if let Some(engine) = resources.mcp.routines.get() {
        engine
            .reschedule(tenant_id, owner, RoutineKind::CheckIn, Timestamp::now())
            .await;
    }
}
