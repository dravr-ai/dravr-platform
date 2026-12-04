// ABOUTME: GET /api/groups/mine — the groups the caller is an active member of, with their role and their coach
// ABOUTME: Pins membership gating: another user's and a left membership never appear; the row's tenant does not decide (carnet#1890)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Member-groups read suite. The rows are seeded through the repositories the
//! join paths write, and the route's JSON is read back: a read that listed by
//! owner, ignored `left_at` or scoped by the membership row's tenant fails on
//! content.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::sync::Arc;

use axum::http::StatusCode;
use helpers::axum_test::AxumTestRequest;
use pierre_core::models::groups::UpdateGroupRequest;
use pierre_core::models::TenantId;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_groups::GroupRoutes;
use pierre_services::delegated_connections::person_name;
use pierre_test_support::delegation::{
    add_group_member, create_coached_group, create_coachless_group, create_group_agent,
};
use serde_json::Value;
use uuid::Uuid;

struct Person {
    id: Uuid,
    tenant: TenantId,
    auth: String,
}

async fn person(res: &Arc<ServerContext>, label: &str) -> Person {
    let email = format!("{label}-{}@groups-mine.test", Uuid::new_v4());
    let (id, user, tenant) =
        common::create_test_user_with_plan(&res.agent.database, &email, "professional")
            .await
            .unwrap();
    let token = common::generate_test_token(res, &user).await;
    Person {
        id,
        tenant,
        auth: format!("Bearer {token}"),
    }
}

async fn mine(res: &Arc<ServerContext>, auth: &str) -> Vec<Value> {
    let response = AxumTestRequest::get("/api/groups/mine")
        .header("authorization", auth)
        .send(GroupRoutes::routes(Arc::clone(res)))
        .await;
    assert_eq!(response.status_code(), StatusCode::OK);
    let body: Value = response.json();
    body["groups"].as_array().unwrap().clone()
}

fn ids(groups: &[Value]) -> Vec<String> {
    let mut ids: Vec<String> = groups
        .iter()
        .map(|g| g["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn a_member_reads_each_of_their_groups_with_role_and_coach() {
    let res = common::create_test_server_resources().await.unwrap();
    let repos = &res.common.repos;
    let coach = person(&res, "coach").await;
    let alice = person(&res, "alice").await;
    let agent = create_group_agent(repos, coach.id, coach.tenant)
        .await
        .unwrap();
    let coached = create_coached_group(repos, coach.id, coach.tenant, &agent, "Coached", coach.id)
        .await
        .unwrap();
    let coachless = create_coachless_group(repos, coach.id, coach.tenant, &agent, "Coachless")
        .await
        .unwrap();
    add_group_member(repos, coached, alice.id, alice.tenant)
        .await
        .unwrap();
    add_group_member(repos, coachless, alice.id, alice.tenant)
        .await
        .unwrap();

    let groups = mine(&res, &alice.auth).await;

    assert_eq!(ids(&groups), {
        let mut want = vec![coached.to_string(), coachless.to_string()];
        want.sort();
        want
    });
    let coach_name = person_name(&repos.users.get_global(coach.id).await.unwrap().unwrap());
    let with_coach = groups
        .iter()
        .find(|g| g["id"] == coached.to_string())
        .unwrap();
    assert_eq!(with_coach["name"], "Coached");
    assert_eq!(with_coach["role"], "member");
    assert_eq!(with_coach["coach_user_id"], coach.id.to_string());
    assert_eq!(with_coach["coach_display_name"], coach_name);
    let without = groups
        .iter()
        .find(|g| g["id"] == coachless.to_string())
        .unwrap();
    assert!(without["coach_user_id"].is_null(), "{without}");
    assert!(without["coach_display_name"].is_null(), "{without}");
}

#[tokio::test]
async fn another_users_groups_never_appear() {
    let res = common::create_test_server_resources().await.unwrap();
    let repos = &res.common.repos;
    let owner = person(&res, "owner").await;
    let alice = person(&res, "alice").await;
    let bob = person(&res, "bob").await;
    let agent = create_group_agent(repos, owner.id, owner.tenant)
        .await
        .unwrap();
    let alices = create_coachless_group(repos, owner.id, owner.tenant, &agent, "Alice's")
        .await
        .unwrap();
    let bobs = create_coachless_group(repos, owner.id, owner.tenant, &agent, "Bob's")
        .await
        .unwrap();
    add_group_member(repos, alices, alice.id, alice.tenant)
        .await
        .unwrap();
    add_group_member(repos, bobs, bob.id, bob.tenant)
        .await
        .unwrap();

    assert_eq!(ids(&mine(&res, &alice.auth).await), [alices.to_string()]);
    assert_eq!(ids(&mine(&res, &bob.auth).await), [bobs.to_string()]);
    // Owning a group without a membership row is not belonging to it.
    assert_eq!(ids(&mine(&res, &owner.auth).await), Vec::<String>::new());
}

/// Every join path files the membership under the group's tenant, so a
/// member whose own tenant is another one still reads the group: the caller's
/// own membership is the key, whichever tenant its row names.
#[tokio::test]
async fn a_membership_filed_under_the_groups_tenant_appears() {
    let res = common::create_test_server_resources().await.unwrap();
    let repos = &res.common.repos;
    let owner = person(&res, "owner").await;
    let alice = person(&res, "alice").await;
    assert_ne!(alice.tenant, owner.tenant);
    let agent = create_group_agent(repos, owner.id, owner.tenant)
        .await
        .unwrap();
    let own = create_coachless_group(repos, owner.id, owner.tenant, &agent, "Own tenant")
        .await
        .unwrap();
    let coached = create_coached_group(repos, owner.id, owner.tenant, &agent, "Theirs", owner.id)
        .await
        .unwrap();
    add_group_member(repos, own, alice.id, alice.tenant)
        .await
        .unwrap();
    // As `/group join`, a signup code, a held invite and a bound chat file it.
    add_group_member(repos, coached, alice.id, owner.tenant)
        .await
        .unwrap();

    let groups = mine(&res, &alice.auth).await;

    assert_eq!(
        ids(&groups),
        {
            let mut want = vec![own.to_string(), coached.to_string()];
            want.sort();
            want
        },
        "bug: a member from another tenant does not read the group they joined"
    );
    let theirs = groups
        .iter()
        .find(|g| g["id"] == coached.to_string())
        .unwrap();
    assert_eq!(
        theirs["coach_user_id"],
        owner.id.to_string(),
        "bug: the group's coach is not named to a member from another tenant"
    );
}

#[tokio::test]
async fn a_removed_member_sees_nothing() {
    let res = common::create_test_server_resources().await.unwrap();
    let repos = &res.common.repos;
    let owner = person(&res, "owner").await;
    let alice = person(&res, "alice").await;
    let agent = create_group_agent(repos, owner.id, owner.tenant)
        .await
        .unwrap();
    let group = create_coachless_group(repos, owner.id, owner.tenant, &agent, "Leaving")
        .await
        .unwrap();
    add_group_member(repos, group, alice.id, alice.tenant)
        .await
        .unwrap();
    assert_eq!(ids(&mine(&res, &alice.auth).await), [group.to_string()]);

    assert!(repos
        .groups
        .remove_member(&group.to_string(), alice.id)
        .await
        .unwrap());

    assert_eq!(ids(&mine(&res, &alice.auth).await), Vec::<String>::new());
}

/// With no tenant scoping the read, the group's own state is what keeps an
/// archived group out: switched off by its flag alone, the membership stays
/// live and the group still never appears.
#[tokio::test]
async fn an_archived_group_never_appears() {
    let res = common::create_test_server_resources().await.unwrap();
    let repos = &res.common.repos;
    let owner = person(&res, "owner").await;
    let alice = person(&res, "alice").await;
    let agent = create_group_agent(repos, owner.id, owner.tenant)
        .await
        .unwrap();
    let group = create_coachless_group(repos, owner.id, owner.tenant, &agent, "Archived")
        .await
        .unwrap();
    add_group_member(repos, group, alice.id, owner.tenant)
        .await
        .unwrap();
    assert_eq!(ids(&mine(&res, &alice.auth).await), [group.to_string()]);

    let switched_off = repos
        .groups
        .update_group(
            &group.to_string(),
            owner.tenant,
            &UpdateGroupRequest {
                name: None,
                description: None,
                agent_id: None,
                peer_data_sharing: None,
                respond_mode: None,
                digest_mode: None,
                is_active: Some(false),
            },
            Some(owner.id),
        )
        .await
        .unwrap()
        .expect("test setup bug: the owner's tenant does not hold the group");
    assert!(
        !switched_off.is_active,
        "test setup bug: the group is still active"
    );
    assert!(
        repos
            .groups
            .get_member(&group.to_string(), alice.id)
            .await
            .unwrap()
            .is_some(),
        "test setup bug: switching the group off released its member"
    );

    assert_eq!(
        ids(&mine(&res, &alice.auth).await),
        Vec::<String>::new(),
        "bug: an archived group is listed to its member"
    );
}

#[tokio::test]
async fn the_read_needs_a_signed_in_caller() {
    let res = common::create_test_server_resources().await.unwrap();
    let response = AxumTestRequest::get("/api/groups/mine")
        .send(GroupRoutes::routes(Arc::clone(&res)))
        .await;
    assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);
}
