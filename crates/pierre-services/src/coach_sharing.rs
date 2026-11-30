// ABOUTME: The human coaches an athlete shares their training with — the coach of each of their groups whose membership consents
// ABOUTME: One read both the check-in alert and the watch-push notice use, so neither re-derives who the coach is

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Who an athlete's human coach is, for a notice about the athlete.
//!
//! The coach of each of the athlete's active groups in their tenant whose
//! membership shares with the coach. Unreadable groups or coaches are logged
//! and leave that coach out: a notice to a coach is best-effort and never
//! fails what it reports.
//!
//! ## Who is self-coached
//!
//! An athlete is self-coached when no human coach receives their training:
//! in none of their tenants are they a live member of an active group whose
//! coach is someone else and whose membership shares with that coach
//! ([`self_coached`]). An athlete in a coached group who does not share is
//! self-coached; so is a coach, for their own training. Unlike a notice, this
//! answer gates a read, so it fails closed: a group or a membership that
//! cannot be read is an error, never "nobody".

use pierre_core::errors::AppResult;
use pierre_core::models::groups::CoachingGroup;
use pierre_core::models::{TenantId, User};
use pierre_database::RepositoryRegistry;
use tracing::warn;
use uuid::Uuid;

/// A human coach an athlete shares their training with, in one of the
/// athlete's groups.
#[derive(Debug, Clone)]
pub struct SharingCoach {
    /// The coach.
    pub coach: User,
    /// The group they coach the athlete in.
    pub group: CoachingGroup,
}

/// The human coaches `athlete` shares their training with: the coach of each
/// of their active groups in `tenant` whose membership shares with the coach.
pub async fn sharing_coaches(
    repos: &RepositoryRegistry,
    athlete: Uuid,
    tenant: TenantId,
) -> Vec<SharingCoach> {
    let groups = match repos.groups.list_member_groups(athlete, tenant).await {
        Ok(groups) => groups,
        Err(e) => {
            warn!(error = %e, "Coach sharing: the athlete's groups are unreadable");
            return Vec::new();
        }
    };
    let mut coaches = Vec::new();
    for membership in groups {
        coaches.extend(sharing_coach(repos, athlete, membership.group).await);
    }
    coaches
}

/// The human coach of `group`, when `athlete` shares their training with
/// them there.
async fn sharing_coach(
    repos: &RepositoryRegistry,
    athlete: Uuid,
    group: CoachingGroup,
) -> Option<SharingCoach> {
    let coach_id = group.coach_user_id.filter(|coach| *coach != athlete)?;
    let member = repos
        .groups
        .get_member(&group.id.to_string(), athlete)
        .await
        .inspect_err(
            |e| warn!(error = %e, group_id = %group.id, "Coach sharing: the membership is unreadable"),
        )
        .ok()
        .flatten()?;
    if !member.coach_sharing_consent {
        return None;
    }
    let coach = repos
        .users
        .get_global(coach_id)
        .await
        .inspect_err(|e| warn!(error = %e, "Coach sharing: the group's coach is unreadable"))
        .ok()
        .flatten()?;
    Some(SharingCoach { coach, group })
}

/// Proof that, when it was read, no human coach received `athlete`'s
/// training in any of their tenants.
///
/// Built only by [`self_coached`]. What Dravr does on its own for an athlete
/// who trains without a human coach (the unusual-break routine) takes one,
/// so it cannot be run for an athlete who shares with a coach. It is not
/// `Clone`: a firing reads it and drops it, so it never outlives the read
/// that proved it.
#[derive(Debug, PartialEq, Eq)]
pub struct SelfCoached {
    athlete: Uuid,
}

impl SelfCoached {
    /// The athlete it was read for.
    #[must_use]
    pub const fn athlete(&self) -> Uuid {
        self.athlete
    }
}

/// Whether `athlete` shares their training with a human coach in any of
/// their tenants, read now: `None` when they do, the proof when they do not.
///
/// # Errors
///
/// A database error when a tenant, a group or a membership cannot be read:
/// an unreadable membership is never read as no coach.
pub async fn self_coached(
    repos: &RepositoryRegistry,
    athlete: Uuid,
) -> AppResult<Option<SelfCoached>> {
    for tenant in repos.tenants.list_for_user(athlete).await? {
        for membership in repos.groups.list_member_groups(athlete, tenant.id).await? {
            let group = membership.group;
            if group.coach_user_id.is_none_or(|coach| coach == athlete) {
                continue;
            }
            let member = repos
                .groups
                .get_member(&group.id.to_string(), athlete)
                .await?;
            if member.is_some_and(|member| member.coach_sharing_consent) {
                return Ok(None);
            }
        }
    }
    Ok(Some(SelfCoached { athlete }))
}
