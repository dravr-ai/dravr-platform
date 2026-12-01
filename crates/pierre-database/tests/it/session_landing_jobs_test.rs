// ABOUTME: The landing ledger: a landing recorded once, claimed under its tenant only, finished by its own lease
// ABOUTME: Pins the overdue listing's grace, the enqueue count, and what a refused claim says about the row

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pierre_core::admin::scope::AdminScope;
use pierre_core::models::{TenantId, User};
use pierre_database::repositories::{JobLease, LandingClaim, SessionLandingJobRow};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

const NOW_MS: i64 = 1_764_000_000_000;
const LEASE_MS: i64 = 60_000;
const MAX_ATTEMPTS: i64 = 3;

async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("landing-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Landing Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

/// A landing of `activity_id` for `user_id` in `tenant_id`, recorded at
/// `created_at_ms` and due then.
fn landing(
    tenant_id: TenantId,
    user_id: Uuid,
    activity_id: &str,
    created_at_ms: i64,
) -> SessionLandingJobRow {
    SessionLandingJobRow {
        id: Uuid::new_v4().to_string(),
        tenant_id,
        user_id,
        provider: "garmin".to_owned(),
        activity_id: activity_id.to_owned(),
        payload: r#"{"provider":"garmin"}"#.to_owned(),
        created_at_ms,
        leased_until_ms: created_at_ms,
        lease_token: None,
        attempts: 0,
        enqueue_seq: 0,
    }
}

#[tokio::test]
async fn a_landing_is_recorded_once_and_claimed_under_its_own_tenant_only() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let jobs = &repos.session_landing_jobs;
    let user = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let row = landing(tenant, user, "920002", NOW_MS);

    assert!(
        jobs.record_landing(&row).await.unwrap(),
        "bug: a new landing is not recorded"
    );
    let again = landing(tenant, user, "920002", NOW_MS + 1);
    assert!(
        !jobs.record_landing(&again).await.unwrap(),
        "bug: the same landing recorded twice runs twice"
    );

    assert_eq!(
        jobs.claim_landing(
            TenantId::generate(),
            &row.id,
            NOW_MS,
            LEASE_MS,
            MAX_ATTEMPTS
        )
        .await
        .unwrap(),
        LandingClaim::Missing,
        "bug: another tenant claims the landing"
    );
    let LandingClaim::Claimed(claimed) = jobs
        .claim_landing(tenant, &row.id, NOW_MS, LEASE_MS, MAX_ATTEMPTS)
        .await
        .unwrap()
    else {
        panic!("bug: a due landing is not claimed");
    };
    assert_eq!(
        claimed.user_id, user,
        "bug: the claim names another athlete"
    );
    assert_eq!(claimed.attempts, 1, "bug: the claim does not count its run");
    assert_eq!(
        claimed.leased_until_ms,
        NOW_MS + LEASE_MS,
        "bug: the claim does not hold the row for its lease"
    );
    assert_eq!(claimed.payload, row.payload, "bug: the payload is not kept");
    assert_eq!(
        jobs.claim_landing(tenant, &row.id, NOW_MS + 1, LEASE_MS, MAX_ATTEMPTS)
            .await
            .unwrap(),
        LandingClaim::Held,
        "bug: a landing a live run holds is claimed again"
    );

    let stale = JobLease {
        id: row.id.clone(),
        token: "not-the-token".to_owned(),
    };
    assert!(
        !jobs.finish_landing(tenant, &stale).await.unwrap(),
        "bug: a run whose lease is gone deletes the row"
    );
    let lease = JobLease {
        id: row.id.clone(),
        token: claimed.lease_token.clone().unwrap(),
    };
    assert!(
        !jobs
            .finish_landing(TenantId::generate(), &lease)
            .await
            .unwrap(),
        "bug: another tenant finishes the landing"
    );
    assert!(
        jobs.finish_landing(tenant, &lease).await.unwrap(),
        "bug: the run that holds the landing cannot finish it"
    );
    assert_eq!(
        jobs.claim_landing(tenant, &row.id, NOW_MS + LEASE_MS, LEASE_MS, MAX_ATTEMPTS)
            .await
            .unwrap(),
        LandingClaim::Missing,
        "bug: a finished landing is still on file"
    );
}

#[tokio::test]
async fn a_landing_whose_runs_are_spent_is_never_claimed_again() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let jobs = &repos.session_landing_jobs;
    let user = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let row = landing(tenant, user, "1", NOW_MS);
    jobs.record_landing(&row).await.unwrap();

    let mut at = NOW_MS;
    for _ in 0..MAX_ATTEMPTS {
        assert!(
            matches!(
                jobs.claim_landing(tenant, &row.id, at, LEASE_MS, MAX_ATTEMPTS)
                    .await
                    .unwrap(),
                LandingClaim::Claimed(_)
            ),
            "bug: a lapsed landing below its attempts is not claimed"
        );
        at += LEASE_MS;
    }
    assert_eq!(
        jobs.claim_landing(tenant, &row.id, at, LEASE_MS, MAX_ATTEMPTS)
            .await
            .unwrap(),
        LandingClaim::Exhausted,
        "bug: a landing past its attempts reads as anything but spent"
    );
    assert!(
        jobs.drop_landing(tenant, &row.id).await.unwrap(),
        "bug: a spent landing cannot be dropped"
    );
    assert!(
        !jobs.drop_landing(tenant, &row.id).await.unwrap(),
        "bug: a dropped landing is still on file"
    );
}

#[tokio::test]
async fn the_sweep_lists_only_landings_past_the_grace_and_counts_each_enqueue() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let jobs = &repos.session_landing_jobs;
    let user = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let other_tenant = TenantId::generate();
    let late = landing(tenant, user, "late", NOW_MS - 600_000);
    let fresh = landing(tenant, user, "fresh", NOW_MS - 1_000);
    let elsewhere = landing(other_tenant, user, "elsewhere", NOW_MS - 600_000);
    for row in [&late, &fresh, &elsewhere] {
        jobs.record_landing(row).await.unwrap();
    }
    let due_by = NOW_MS - 300_000;

    let mut listed: Vec<String> = jobs
        .list_overdue_landings(AdminScope::AllTenants, due_by, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    listed.sort();
    let mut expected = vec![late.id.clone(), elsewhere.id.clone()];
    expected.sort();
    assert_eq!(
        listed, expected,
        "bug: the sweep takes a landing inside the grace, or misses a late one"
    );
    let scoped = jobs
        .list_overdue_landings(AdminScope::Tenant { tenant_id: tenant }, due_by, 10)
        .await
        .unwrap();
    assert_eq!(
        scoped.iter().map(|row| row.id.clone()).collect::<Vec<_>>(),
        vec![late.id.clone()],
        "bug: a tenant-scoped listing reads another tenant's landings"
    );
    assert_eq!(
        scoped[0].tenant_id, tenant,
        "bug: the listing names another tenant"
    );

    assert_eq!(
        jobs.bump_landing_enqueue(tenant, &late.id).await.unwrap(),
        Some(1),
        "bug: the first landing enqueue is not counted as one"
    );
    assert_eq!(
        jobs.bump_landing_enqueue(tenant, &late.id).await.unwrap(),
        Some(2),
        "bug: each enqueue is not counted"
    );
    assert_eq!(
        jobs.bump_landing_enqueue(other_tenant, &late.id)
            .await
            .unwrap(),
        None,
        "bug: another tenant counts the landing's enqueues"
    );
}
