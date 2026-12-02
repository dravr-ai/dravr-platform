// ABOUTME: A coaching group's weekly digest on the routine engine: its clock, its firing, and the row kept in step with the group
// ABOUTME: The engine decides when; the digest itself is written by the platform from the members' week, with no model turn

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The group weekly digest as a routine (ADR-036, carnet#1795).
//!
//! Each group whose digest is on has one routine, kind `group_digest`, owned
//! by the group's owner and filed under the group's tenant. It fires on
//! Monday at 08:00 on the group's own clock ([`group_clock`]) and is open
//! until 20:00; a Monday missed past it is not made up that week.
//!
//! - **When** is the engine's: the wake, the window, the reconcile that
//!   queues a lost wake again.
//! - **What** is [`pierre_routes_groups::group_digest`]'s, unchanged: the
//!   digest is written from the members' week and sent into the group's chat
//!   and to its managers. No model turn runs.
//! - **Once a week** is the delivery ledger's: a wake delivered twice claims
//!   the week once. A week claimed and never closed (its instance died
//!   before it posted) is fired again once its lease lapses, the same Monday.
//!
//! The group's own digest mode stays the truth. The row's state mirrors it
//! only to save wakes ([`ensure_group_digests`], run by every reconcile), and
//! the firing reads the mode again before it sends.

use std::collections::HashMap;
use std::sync::Arc;

use dravr_tronc::dates::{Timestamp, Weekday};
use pierre_core::errors::AppResult;
use pierre_core::models::groups::{CoachingGroup, GroupDigestMode};
use pierre_core::models::{
    Routine, RoutineKind, RoutineState, Schedule, Tenant, Weekdays, GROUP_DIGEST_HOUR,
};
use pierre_database::repositories::NewGroupRoutine;
use pierre_groups::strategies::tier::tier_enables_digest;
use pierre_routes_groups::group_digest::{
    group_digest_clock, send_group_digest, DigestOutcome, DigestRun,
};
use pierre_routes_groups::group_digest_slot::DigestClock;
use pierre_tool_runtime::runtime::ToolRuntime;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::group_chat_poster::ServerGroupChatPoster;
use crate::services::platform_post::PostSurface;
use crate::services::routine_engine::ReconcileOutcome;

/// What one firing of a group's digest did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupDigestRun {
    /// The digest went out: into the group's chat, or to its managers alone
    /// ([`PostSurface::InApp`]).
    Sent(PostSurface),
    /// Nothing went out: the digest is off, the week is not owed or already
    /// sent, the tenant's plan sends none, or nobody could be reached.
    Quiet,
    /// Nothing went out: another delivery holds the week and has not closed
    /// it. It may be sent once that lease lapses, then.
    Leased(Timestamp),
    /// The group is gone or no longer active; its routine was paused.
    Gone,
}

/// The group `routine` belongs to, when it still exists in the routine's
/// tenant and is active.
async fn live_group(
    resources: &ServerContext,
    routine: &Routine,
) -> AppResult<Option<CoachingGroup>> {
    let Some(group_id) = routine.group else {
        return Ok(None);
    };
    let group = resources
        .common
        .repos
        .groups
        .get_group(&group_id.to_string(), routine.tenant_id)
        .await?;
    Ok(group.filter(|group| group.is_active && group.tenant_id == routine.tenant_id.to_string()))
}

/// The clock `routine`'s group reads its digest on; `None` when the group is
/// gone or no longer active.
///
/// # Errors
///
/// A database error when the group, its members or their profiles cannot be
/// read.
pub(crate) async fn group_clock(
    resources: &ServerContext,
    routine: &Routine,
) -> AppResult<Option<DigestClock>> {
    let Some(group) = live_group(resources, routine).await? else {
        return Ok(None);
    };
    group_digest_clock(&resources.common.repos, &group)
        .await
        .map(Some)
}

/// Fire `routine`, a group's digest, for the Monday slot `slot`, at `now`.
///
/// The group, its tenant's plan and its digest mode are read now, not when
/// the wake was queued: a digest switched off since sends nothing and claims
/// no week.
///
/// # Errors
///
/// A database error when the group, its tenant or its members cannot be
/// read, or the week's claim fails: nothing was sent, and the wake's retry
/// tries again.
pub(crate) async fn run_group_digest(
    resources: &Arc<ServerContext>,
    resolver: &Arc<dyn AdapterResolver>,
    routine: &Routine,
    slot: Timestamp,
    now: Timestamp,
) -> AppResult<GroupDigestRun> {
    let repos = &resources.common.repos;
    let Some(group) = live_group(resources, routine).await? else {
        repos
            .routines
            .set_group_routine_state(routine.tenant_id, routine.id, RoutineState::Paused, now)
            .await?;
        return Ok(GroupDigestRun::Gone);
    };
    let tenant = repos.tenants.get_by_id(routine.tenant_id).await?;
    if !tier_enables_digest(&tenant.plan) {
        return Ok(GroupDigestRun::Quiet);
    }
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(resources);
    // Posts go out through the adapters the engine's other senders use.
    let poster = ServerGroupChatPoster::with_resolver(Arc::clone(resolver));
    let run = send_group_digest(
        resources,
        &runtime,
        resources.common.notification_service.as_deref(),
        Some(&poster),
        &group,
        slot,
        now,
    )
    .await?;
    Ok(match run {
        DigestRun::Sent(DigestOutcome {
            room_post: Some(channel),
            ..
        }) => GroupDigestRun::Sent(PostSurface::Channel(channel)),
        DigestRun::Sent(DigestOutcome { dispatched, .. }) if dispatched > 0 => {
            GroupDigestRun::Sent(PostSurface::InApp)
        }
        DigestRun::Leased(until) => GroupDigestRun::Leased(until),
        DigestRun::Sent(_)
        | DigestRun::Off
        | DigestRun::NotOwed
        | DigestRun::AlreadySent
        | DigestRun::NoMembers => GroupDigestRun::Quiet,
    })
}

/// Keep each group's digest routine in step with the group, for every tenant
/// in `tenants`, counting a failure into `outcome`.
///
/// An active group whose digest is on, in a tenant whose plan sends one, gets
/// its routine, or has it resumed. A routine whose group's digest is off,
/// whose group is inactive or gone, or whose tenant's plan no longer sends
/// one, is paused: it then costs no wake. A group switched on mid-week waits
/// for its next Monday.
pub(crate) async fn ensure_group_digests(
    resources: &ServerContext,
    tenants: &[Tenant],
    now: Timestamp,
    outcome: &mut ReconcileOutcome,
) {
    let Some(schedule) = Schedule::try_new(Weekdays::of(&[Weekday::Mon]), GROUP_DIGEST_HOUR) else {
        return;
    };
    for tenant in tenants {
        if let Err(e) = ensure_for_tenant(resources, tenant, schedule, now).await {
            warn!(error = %e, tenant_id = %tenant.id, "Routines: a tenant's group digests could not be kept in step");
            outcome.errors += 1;
        }
    }
}

/// Create, resume or pause the digest routines of `tenant`'s groups.
async fn ensure_for_tenant(
    resources: &ServerContext,
    tenant: &Tenant,
    schedule: Schedule,
    now: Timestamp,
) -> AppResult<()> {
    let repos = &resources.common.repos;
    let rows = repos
        .routines
        .group_routines(tenant.id, RoutineKind::GroupDigest)
        .await?;
    let eligible = tier_enables_digest(&tenant.plan);
    if rows.is_empty() && !eligible {
        return Ok(());
    }
    // The groups whose digest is on, by id. A tenant whose plan sends no
    // digest has none.
    let mut wanted: HashMap<Uuid, Uuid> = HashMap::new();
    if eligible {
        let groups = repos
            .groups
            .list_active_groups_for_tenant(tenant.id)
            .await?;
        wanted.extend(
            groups
                .iter()
                .filter(|group| group.digest_mode != GroupDigestMode::Off)
                .map(|group| (group.id, group.owner_id)),
        );
    }
    for row in &rows {
        let on = row.group.is_some_and(|group| wanted.contains_key(&group));
        let state = if on {
            RoutineState::Active
        } else {
            RoutineState::Paused
        };
        let changed = repos
            .routines
            .set_group_routine_state(tenant.id, row.id, state, now)
            .await?;
        if changed {
            info!(routine_id = %row.id, state = state.as_str(), "Routines: a group's digest routine follows its group");
        }
        if let Some(group) = row.group {
            wanted.remove(&group);
        }
    }
    for (group, owner) in wanted {
        repos
            .routines
            .ensure_group_routine(&NewGroupRoutine {
                tenant_id: tenant.id,
                owner,
                kind: RoutineKind::GroupDigest,
                group,
                schedule,
                at: now,
            })
            .await?;
    }
    Ok(())
}
