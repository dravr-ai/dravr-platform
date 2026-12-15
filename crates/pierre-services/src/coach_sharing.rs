// ABOUTME: The human coaches an athlete shares their training with — the coach of each of their groups whose membership consents
// ABOUTME: One read both the check-in alert and the watch-push notice use, so neither re-derives who the coach is

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Who an athlete's human coach is.
//!
//! One lookup answers it, keyed by the athlete
//! ([`CoachingGroupRepository::list_groups_shared_with_coach`](pierre_database::repositories::CoachingGroupRepository::list_groups_shared_with_coach)):
//! the active groups they are a live member of, whose coach is someone else
//! and whose membership shares with that coach. It names no tenant. A
//! membership is filed under its group's tenant, and an athlete who joined
//! from a tenant of their own holds no seat there, so a read scoped to the
//! athlete's tenants misses those memberships.
//!
//! A group counts only while its coach coaches it by the one coach rule
//! ([`coaches_group`]): a coach whose coach access was withdrawn reads
//! nothing of their athletes, so they are nobody's coach here either. An
//! athlete whose only coach lost their access is self-coached.
//!
//! ## For a notice about the athlete
//!
//! [`sharing_coaches`] names the coach of each of those groups. Unreadable
//! groups or coaches are logged and leave that coach out: a notice to a
//! coach is best-effort and never fails what it reports. Whatever is then
//! written for a coach goes under the tenant their group carries.
//!
//! ## Who is self-coached
//!
//! An athlete is self-coached when no human coach receives their training:
//! that lookup finds no group ([`self_coached`]). An athlete in a coached
//! group who does not share is self-coached; so is a coach, for their own
//! training. Unlike a notice, this answer gates a read, so it fails closed:
//! a lookup that cannot be read is an error, never "nobody".

use pierre_auth::user_status::LegalGate;
use pierre_core::errors::AppResult;
use pierre_core::models::groups::CoachingGroup;
use pierre_core::models::User;
use pierre_database::RepositoryRegistry;
use tracing::warn;
use uuid::Uuid;

use crate::coach_roster::coaches_group;

/// A human coach an athlete shares their training with, in one of the
/// athlete's groups.
#[derive(Debug, Clone)]
pub struct SharingCoach {
    /// The coach.
    pub coach: User,
    /// The group they coach the athlete in.
    pub group: CoachingGroup,
}

/// Whether `group`, one the athlete shares their training in, counts: its
/// coach coaches it by the one coach rule.
///
/// # Errors
///
/// The repository error when the coach's access cannot be read.
async fn coached_by_rule(repos: &RepositoryRegistry, group: &CoachingGroup) -> AppResult<bool> {
    // The lookup lists only groups that have a coach.
    match group.coach_user_id {
        Some(coach) => coaches_group(repos, coach, &group.id.to_string()).await,
        None => Ok(false),
    }
}

/// The active groups in which `athlete` shares their training with a human
/// coach who coaches the group by the one coach rule.
async fn shared_groups(repos: &RepositoryRegistry, athlete: Uuid) -> AppResult<Vec<CoachingGroup>> {
    let mut shared = Vec::new();
    for group in repos.groups.list_groups_shared_with_coach(athlete).await? {
        if coached_by_rule(repos, &group).await? {
            shared.push(group);
        }
    }
    Ok(shared)
}

/// The human coaches `athlete` shares their training with.
///
/// That is the coach of each active group they are a live, sharing member
/// of, in whichever tenant the group lives, who coaches it by the one coach
/// rule. A coach of two such groups is listed once for each. An athlete who
/// owes the Terms shares with no coach, as the coaching gates refuse every
/// read of them (carnet#1081); an unreadable acceptance lists no coach.
pub async fn sharing_coaches(repos: &RepositoryRegistry, athlete: Uuid) -> Vec<SharingCoach> {
    if owes_terms(repos, athlete).await {
        return Vec::new();
    }
    let groups = match repos.groups.list_groups_shared_with_coach(athlete).await {
        Ok(groups) => groups,
        Err(e) => {
            warn!(error = %e, "Coach sharing: the athlete's groups are unreadable");
            return Vec::new();
        }
    };
    let mut coaches = Vec::new();
    for group in groups {
        coaches.extend(sharing_coach(repos, group).await);
    }
    coaches
}

/// Whether `athlete` owes the Terms, or their acceptance cannot be read
/// (logged): either way no coach is told of them.
async fn owes_terms(repos: &RepositoryRegistry, athlete: Uuid) -> bool {
    LegalGate::new(repos.legal_acceptances.clone())
        .holds(athlete)
        .await
        .inspect_err(|e| warn!(error = %e, "Coach sharing: the athlete's acceptance of the Terms is unreadable"))
        .unwrap_or(true)
}

/// The human coach of `group`, a group the athlete shares their training
/// in. `None` when the coach does not coach it by the one coach rule, and
/// (logged) when their access or their account cannot be read: that coach
/// alone is left out.
async fn sharing_coach(repos: &RepositoryRegistry, group: CoachingGroup) -> Option<SharingCoach> {
    let counts = coached_by_rule(repos, &group)
        .await
        .inspect_err(
            |e| warn!(error = %e, group_id = %group.id, "Coach sharing: the coach's access is unreadable"),
        )
        .ok()?;
    if !counts {
        return None;
    }
    let coach = repos
        .users
        .get_global(group.coach_user_id?)
        .await
        .inspect_err(|e| warn!(error = %e, "Coach sharing: the group's coach is unreadable"))
        .ok()
        .flatten()?;
    Some(SharingCoach { coach, group })
}

/// Proof that, when it was read, no human coach received `athlete`'s
/// training in any group.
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

/// Whether `athlete` shares their training with a human coach in any group,
/// read now: `None` when they do, the proof when they do not.
///
/// # Errors
///
/// A database error when the athlete's memberships or a coach's access
/// cannot be read: neither is ever read as no coach.
pub async fn self_coached(
    repos: &RepositoryRegistry,
    athlete: Uuid,
) -> AppResult<Option<SelfCoached>> {
    let shared = shared_groups(repos, athlete).await?;
    Ok(shared.is_empty().then_some(SelfCoached { athlete }))
}
