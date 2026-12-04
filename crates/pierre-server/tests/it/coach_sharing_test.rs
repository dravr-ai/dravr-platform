// ABOUTME: Who an athlete's human coach is, whichever tenant the athlete's membership row is filed under
// ABOUTME: Each join path that files the row under the group's tenant must still be found from the athlete's side

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! An athlete with a tenant of their own who joins a coach's group shares
//! their training with that coach. The membership row is filed under the
//! group's tenant, which the athlete holds no seat in, so a read scoped to
//! the athlete's own tenants misses it: they would read as self-coached and
//! their coach would be told nothing.

use crate::common;
use crate::held_group_invite_test::{athlete, Coach};

use std::sync::Arc;

use common::create_test_server_resources;
use pierre_core::models::groups::{CoachingGroup, UpdateGroupRequest};
use pierre_core::models::User;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::coach_sharing::{self_coached, sharing_coaches};
use uuid::Uuid;

/// How an athlete came into the coach's group.
#[derive(Debug, Clone, Copy)]
enum Door {
    /// `/group join <code>`, which files the row under the group's tenant.
    Code,
    /// A coach's signup code, redeemed at sign-up.
    SignupCode,
    /// A `/groups/join/<code>` link held until the account was active.
    HeldInvite,
    /// Writing in the messaging chat the group is bound to.
    Channel,
}

const DOORS: [Door; 4] = [
    Door::Code,
    Door::SignupCode,
    Door::HeldInvite,
    Door::Channel,
];

/// A coach seated as the human coach of their one group.
async fn seated_coach(resources: &Arc<ServerContext>) -> (Coach, CoachingGroup) {
    let coach = Coach::new(resources, 10).await;
    let groups = &resources.common.repos.groups;
    assert!(
        groups
            .set_group_coach_user(&coach.group_id.to_string(), Some(coach.id), coach.tenant)
            .await
            .unwrap(),
        "test setup bug: the owner was not seated as the group's coach"
    );
    let group = groups
        .get_group(&coach.group_id.to_string(), coach.tenant)
        .await
        .unwrap()
        .expect("test setup bug: the coach's group is gone");
    (coach, group)
}

/// Bring `user` into `coach`'s group through `door`, as production does.
async fn join(
    resources: &Arc<ServerContext>,
    coach: &Coach,
    group: &CoachingGroup,
    user: &User,
    door: Door,
) {
    let service = resources.group_service();
    match door {
        Door::Code => {
            let invite = coach.invite(resources, None).await;
            service
                .join_group(&invite.code, user.id, coach.tenant)
                .await
                .unwrap();
        }
        Door::SignupCode => {
            let invite = service
                .create_signup_invite(coach.group_id, coach.id, coach.tenant, Some(7), Some(5))
                .await
                .unwrap();
            service
                .join_group_from_signup_code(&invite.id.to_string(), user.id)
                .await
                .unwrap();
        }
        Door::HeldInvite => {
            let invite = coach.invite(resources, None).await;
            service
                .join_group_from_held_invite(&invite.id.to_string(), user.id)
                .await
                .unwrap();
        }
        Door::Channel => {
            assert!(
                service.enroll_channel_member(group, user.id).await.unwrap(),
                "test setup bug: the chat's sender was not enrolled"
            );
        }
    }
}

/// The ids of the coaches `athlete` shares with.
async fn coaches_of(resources: &ServerContext, athlete: Uuid) -> Vec<Uuid> {
    sharing_coaches(&resources.common.repos, athlete)
        .await
        .into_iter()
        .map(|sharing| sharing.coach.id)
        .collect()
}

#[tokio::test]
async fn an_athlete_with_their_own_tenant_shares_with_the_coach_whatever_door_they_came_in_by() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    for door in DOORS {
        let (coach, group) = seated_coach(&resources).await;
        let (user, tenant) = athlete(&resources, "own-tenant").await;
        assert_ne!(
            tenant, coach.tenant,
            "test setup bug: the athlete lives in the coach's tenant"
        );
        assert!(
            self_coached(repos, user.id).await.unwrap().is_some(),
            "test setup bug: an athlete in no group already has a coach ({door:?})"
        );

        join(&resources, &coach, &group, &user, door).await;

        // The shape this suite is about: the row is filed under the group's
        // tenant, and the athlete holds no seat there.
        let member = repos
            .groups
            .get_member(&coach.group_id.to_string(), user.id)
            .await
            .unwrap()
            .expect("test setup bug: the door did not admit the athlete");
        assert_eq!(
            member.tenant_id,
            coach.tenant.to_string(),
            "test setup bug: the membership is not filed under the group's tenant ({door:?})"
        );
        assert!(
            repos
                .tenants
                .list_for_user(user.id)
                .await
                .unwrap()
                .iter()
                .all(|seat| seat.id != coach.tenant),
            "test setup bug: the athlete holds a seat in the group's tenant ({door:?})"
        );

        assert!(
            self_coached(repos, user.id).await.unwrap().is_none(),
            "bug: an athlete who shares with a coach in another tenant reads as self-coached \
             ({door:?})"
        );
        assert_eq!(
            coaches_of(&resources, user.id).await,
            [coach.id],
            "bug: the coach of an athlete from another tenant is not listed ({door:?})"
        );
    }
}

#[tokio::test]
async fn an_athlete_who_stops_sharing_or_leaves_is_self_coached_again() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (coach, group) = seated_coach(&resources).await;
    let (quiet, _) = athlete(&resources, "stops-sharing").await;
    let (gone, _) = athlete(&resources, "leaves").await;
    join(&resources, &coach, &group, &quiet, Door::HeldInvite).await;
    join(&resources, &coach, &group, &gone, Door::HeldInvite).await;

    assert!(
        repos
            .groups
            .update_coach_sharing_consent(&coach.group_id.to_string(), quiet.id, false)
            .await
            .unwrap(),
        "test setup bug: the athlete's coach sharing was not turned off"
    );
    resources
        .group_service()
        .leave_group(&coach.group_id.to_string(), gone.id)
        .await
        .unwrap();

    for (who, what) in [(&quiet, "stopped sharing"), (&gone, "left the group")] {
        assert!(
            self_coached(repos, who.id).await.unwrap().is_some(),
            "bug: an athlete who {what} still reads as sharing with a coach"
        );
        assert!(
            coaches_of(&resources, who.id).await.is_empty(),
            "bug: the coach of an athlete who {what} is still listed"
        );
    }
}

#[tokio::test]
async fn a_coach_is_not_their_own_athlete_and_an_archived_group_shares_nothing() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (coach, group) = seated_coach(&resources).await;
    assert!(
        self_coached(repos, coach.id).await.unwrap().is_some(),
        "bug: a coach reads as sharing their own training with themselves"
    );
    assert!(
        coaches_of(&resources, coach.id).await.is_empty(),
        "bug: a coach is listed as their own coach"
    );

    let (user, _) = athlete(&resources, "archived").await;
    join(&resources, &coach, &group, &user, Door::HeldInvite).await;
    // Switched off by its flag alone, as an owner does: the archive that
    // keeps its coach and its members, so only the group's own state can
    // stop it counting. Deleting would also release the member, and the
    // membership check alone would pass this.
    let switched_off = resources
        .group_service()
        .update_group(
            &coach.group_id.to_string(),
            coach.tenant,
            &UpdateGroupRequest {
                name: None,
                description: None,
                agent_id: None,
                peer_data_sharing: None,
                respond_mode: None,
                digest_mode: None,
                is_active: Some(false),
            },
            Some(coach.id),
        )
        .await
        .unwrap()
        .expect("test setup bug: the coach's tenant does not hold the group");
    assert!(
        !switched_off.is_active,
        "test setup bug: the group is still active"
    );
    assert!(
        repos
            .groups
            .get_member(&coach.group_id.to_string(), user.id)
            .await
            .unwrap()
            .is_some(),
        "test setup bug: switching the group off released its member"
    );
    assert!(
        self_coached(repos, user.id).await.unwrap().is_some(),
        "bug: an archived group's coach still counts as the athlete's coach"
    );
    assert!(
        coaches_of(&resources, user.id).await.is_empty(),
        "bug: an archived group's coach is still listed"
    );
}

/// A coach whose coach access was withdrawn reads nothing of their athletes
/// (`roster_access`), so they are nobody's coach here either: an athlete
/// whose only coach lost their access is self-coached, until it is given
/// back.
#[tokio::test]
async fn a_coach_whose_access_was_withdrawn_is_nobodys_coach() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (coach, group) = seated_coach(&resources).await;
    let (user, _) = athlete(&resources, "coach-lost-access").await;
    join(&resources, &coach, &group, &user, Door::HeldInvite).await;
    assert_eq!(
        coaches_of(&resources, user.id).await,
        [coach.id],
        "test setup bug: the athlete does not share with the coach"
    );

    repos
        .users
        .set_manages_roster(coach.id, false)
        .await
        .unwrap();
    assert!(
        self_coached(repos, user.id).await.unwrap().is_some(),
        "bug: an athlete whose only coach lost their coach access still reads as coached"
    );
    assert!(
        coaches_of(&resources, user.id).await.is_empty(),
        "bug: a coach without coach access is still listed as the athlete's coach"
    );

    repos
        .users
        .set_manages_roster(coach.id, true)
        .await
        .unwrap();
    assert!(
        self_coached(repos, user.id).await.unwrap().is_none(),
        "bug: a coach given their access back is not the athlete's coach again"
    );
}
