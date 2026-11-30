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
