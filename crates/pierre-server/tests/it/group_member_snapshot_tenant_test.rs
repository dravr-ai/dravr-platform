// ABOUTME: Regression tests for group snapshot tenant resolution (Fix A).
// ABOUTME: A member's snapshot must resolve under THEIR own connection tenant, not the requester's.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `fetch_member_snapshots` used to guess a single tenant per member relative to
//! the requester (prefer the requester's tenant, else the member's sole tenant,
//! else fall back to the requester's). A member whose Strava connection lives in
//! a tenant other than the group-host tenant then resolved to a tenant where
//! they had no `provider_connections` row, yielding an empty snapshot
//! ("0 activité, 0 km") AND an empty `needs_reauth` list — while the
//! cross-tenant connection-status check still reported "connected". These tests
//! pin the corrected behavior: snapshots resolve under the member's OWN
//! connection tenant (cross-tenant lookup), matching their 1-1 chat.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

#[cfg(feature = "tools-groups")]
mod snapshot_tenant_tests {
    use crate::common::create_test_server_resources;
    use dravr_cageux::training_load::TrainingLoadCalculator;
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_core::models::groups::MemberFitnessSnapshot;
    use pierre_core::models::{
        Activity, ActivityBuilder, ConnectionType, SportType, Tenant, TenantId, User,
        UserPhysiologicalProfile, UserStatus,
    };
    use pierre_fitness_compute::AthleteInputs;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_tool_runtime::activity_query::{
        query_activities, ActivityPredicate, ActivityQuery, QueryMetric, ReadGate,
    };
    use pierre_tool_runtime::group_fitness::fetch_member_snapshots;
    use pierre_tool_runtime::runtime::ToolRuntime;
    use std::sync::Arc;
    use tokio::task::spawn_blocking;
    use uuid::Uuid;

    /// A bare active user with a real `users` row (FK target for tenants).
    async fn seed_user(resources: &ServerContext, label: &str) -> Uuid {
        let password_hash =
            spawn_blocking(|| bcrypt::hash("Pass123!", bcrypt::DEFAULT_COST).unwrap())
                .await
                .unwrap();
        let mut user = User::new(
            format!("{label}-{}@test.com", Uuid::new_v4()),
            password_hash,
            Some(format!("{label} Member")),
        );
        user.user_status = UserStatus::Active;
        let user_id = user.id;
        resources.common.repos.users.create(&user).await.unwrap();
        user_id
    }

    /// Create a tenant OWNED by `owner_id`. `create` inserts the owner into
    /// `tenant_users`, so `tenants.list_for_user(owner_id)` then includes it —
    /// the mechanism that makes a member belong to multiple tenants.
    async fn create_tenant_owned_by(resources: &ServerContext, owner_id: Uuid) -> TenantId {
        let tenant_id = TenantId::generate();
        let now = Timestamp::now();
        let tenant = Tenant {
            id: tenant_id,
            name: "Snapshot Tenant".to_owned(),
            slug: format!("snap-{tenant_id}"),
            domain: None,
            plan: "professional".to_owned(),
            owner_user_id: owner_id,
            created_at: now,
            updated_at: now,
        };
        resources
            .common
            .repos
            .tenants
            .create(&tenant)
            .await
            .unwrap();
        tenant_id
    }

    /// The kilometres of the two Monday weeks a snapshot reads: a ride two
    /// days back is in this week or, early in the week, the one before.
    fn two_weeks_km(snap: &MemberFitnessSnapshot) -> f64 {
        snap.weekly_volume_km.unwrap_or(0.0) + snap.previous_week_volume_km.unwrap_or(0.0)
    }

    fn recent_ride(id: &str) -> Activity {
        ActivityBuilder::new(
            id.to_owned(),
            format!("ride {id}"),
            SportType::Ride,
            Timestamp::now() - Elapsed::days(2),
            7_200,
            "strava".to_owned(),
        )
        .distance_meters(60_000.0)
        .build()
    }

    /// The core regression: a member belongs to two tenants (A, C), their Strava
    /// connection + cached activities live in A, and the snapshot is requested
    /// with a fallback tenant B they are NOT in. The old code resolved to B
    /// (multiple memberships, none shared → fallback) and read nothing; the fix
    /// finds the connection in A and the snapshot is populated.
    #[tokio::test]
    async fn snapshot_resolves_under_members_own_connection_tenant() {
        let resources = create_test_server_resources().await.unwrap();
        let member = seed_user(&resources, "raphsnap").await;

        // Member is in two tenants, neither of which is the fallback below.
        let tenant_a = create_tenant_owned_by(&resources, member).await;
        let _tenant_c = create_tenant_owned_by(&resources, member).await;

        // Connection + cached activities live in tenant A only.
        resources
            .common
            .repos
            .provider_connections
            .register_connection(member, tenant_a, "strava", &ConnectionType::OAuth, None)
            .await
            .unwrap();
        resources
            .common
            .repos
            .activity_cache
            .upsert_activities(member, &tenant_a, "strava", &[recent_ride("ride-a-1")])
            .await
            .unwrap();

        // Fallback = the group-host/requester tenant the member is NOT in.
        let fallback_tenant = TenantId::generate();
        let runtime: Arc<dyn ToolRuntime> = resources.clone();

        let snapshots = fetch_member_snapshots(&runtime, &[member], fallback_tenant).await;

        assert_eq!(snapshots.len(), 1, "one member requested → one snapshot");
        let snap = &snapshots[0];
        assert!(
            (two_weeks_km(snap) - 60.0).abs() < 1e-9,
            "member's ride must surface from THEIR connection tenant (regression: empty snapshot under the wrong tenant)"
        );
    }

    /// The weekly figure is the one the member's Home volume card shows: the
    /// count of the one tenant their Home opens in. A member connected in two
    /// tenants holds the same ride under both, and a ride of its own under
    /// the second; the group's figure neither doubles the first nor adds the
    /// second.
    #[tokio::test]
    async fn weekly_volume_is_what_the_members_home_counts_never_a_sum_over_tenants() {
        let resources = create_test_server_resources().await.unwrap();
        let member = seed_user(&resources, "homeweek").await;
        let owned = [
            create_tenant_owned_by(&resources, member).await,
            create_tenant_owned_by(&resources, member).await,
        ];
        let repos = &resources.common.repos;
        // The tenant every sign-in opens the member's Home in.
        let home = repos.tenants.first_for_user(member).await.unwrap().unwrap();
        let second = owned.into_iter().find(|tenant| *tenant != home).unwrap();

        let second_only = ActivityBuilder::new(
            "ride-second-only".to_owned(),
            "ride second only".to_owned(),
            SportType::Ride,
            Timestamp::now() - Elapsed::days(3),
            3_600,
            "strava".to_owned(),
        )
        .distance_meters(25_000.0)
        .build();
        for (tenant, rides) in [
            (home, vec![recent_ride("ride-both")]),
            (second, vec![recent_ride("ride-both"), second_only]),
        ] {
            repos
                .provider_connections
                .register_connection(member, tenant, "strava", &ConnectionType::OAuth, None)
                .await
                .unwrap();
            repos
                .activity_cache
                .upsert_activities(member, &tenant, "strava", &rides)
                .await
                .unwrap();
        }

        let runtime: Arc<dyn ToolRuntime> = resources.clone();
        // Home's own read: the stored workouts of its one tenant, as the
        // volume card counts them.
        let query = ActivityQuery {
            from: None,
            to: Timestamp::now().utc_date(),
            filter: ActivityPredicate::default(),
            group_by: Vec::new(),
            metrics: vec![QueryMetric::DistanceKm],
            provider: None,
        };
        let home_km = query_activities(&runtime, member, home, &query, ReadGate::Display)
            .await
            .unwrap()
            .totals
            .distance_km
            .unwrap();
        assert!(
            (home_km - 60.0).abs() < 1e-9,
            "test setup bug: Home counts its tenant's one ride, got {home_km}"
        );

        let snapshots = fetch_member_snapshots(&runtime, &[member], TenantId::generate()).await;
        assert_eq!(snapshots.len(), 1, "one member requested, one snapshot");
        let group_km = two_weeks_km(&snapshots[0]);
        assert!(
            (group_km - home_km).abs() < 1e-9,
            "the group's figure is not the member's Home figure: {group_km} against {home_km} \
             (120 doubles the ride held under both tenants, 85 adds the second tenant's ride)"
        );
    }

    /// A dead connection must surface in `needs_reauth_providers` even when it
    /// lives in a tenant other than the fallback. The old tenant-scoped re-query
    /// against the fallback tenant returned nothing, so the agent never learned
    /// the member needed to reconnect.
    #[tokio::test]
    async fn needs_reauth_surfaces_across_tenants() {
        let resources = create_test_server_resources().await.unwrap();
        let member = seed_user(&resources, "reauthsnap").await;

        let tenant_a = create_tenant_owned_by(&resources, member).await;
        let _tenant_c = create_tenant_owned_by(&resources, member).await;

        resources
            .common
            .repos
            .provider_connections
            .register_connection(member, tenant_a, "strava", &ConnectionType::OAuth, None)
            .await
            .unwrap();
        resources
            .common
            .repos
            .provider_connections
            .mark_needs_reauth(
                member,
                tenant_a,
                "strava",
                Some("invalid_grant"),
                Timestamp::now(),
            )
            .await
            .unwrap();

        let fallback_tenant = TenantId::generate();
        let runtime: Arc<dyn ToolRuntime> = resources.clone();

        let snapshots = fetch_member_snapshots(&runtime, &[member], fallback_tenant).await;

        assert_eq!(snapshots.len(), 1);
        assert!(
            snapshots[0]
                .needs_reauth_providers
                .iter()
                .any(|p| p == "strava"),
            "a dead connection in a non-fallback tenant must still be reported, got {:?}",
            snapshots[0].needs_reauth_providers
        );
    }

    /// A dead connection stored under a mirror backend is named as the
    /// provider the athlete signed in to, once per provider: the group agent
    /// reads this list and names it to the members.
    #[tokio::test]
    async fn needs_reauth_names_the_provider_never_the_backend() {
        let resources = create_test_server_resources().await.unwrap();
        let member = seed_user(&resources, "mirrorsnap").await;
        let tenant_a = create_tenant_owned_by(&resources, member).await;

        let connections = &resources.common.repos.provider_connections;
        for provider in ["sciotte_garmin", "garmin", "sciotte", "strava"] {
            connections
                .register_connection(member, tenant_a, provider, &ConnectionType::OAuth, None)
                .await
                .unwrap();
            connections
                .mark_needs_reauth(
                    member,
                    tenant_a,
                    provider,
                    Some("invalid_grant"),
                    Timestamp::now(),
                )
                .await
                .unwrap();
        }

        let runtime: Arc<dyn ToolRuntime> = resources.clone();
        let snapshots = fetch_member_snapshots(&runtime, &[member], TenantId::generate()).await;

        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].needs_reauth_providers, ["garmin", "strava"]);
    }

    /// A warm-but-stale cache whose bounded refresh cannot freshen anything
    /// (here: a second connected provider with no rows and no credentials)
    /// must serve the cached rows AND mark the snapshot `served_stale` — the
    /// signal the context renderer turns into a fetch-fresh-data directive.
    /// The rows themselves must survive: a refresh whose providers all fail
    /// must never replace real cached activities with emptiness.
    #[tokio::test]
    async fn stale_unrefreshable_cache_is_served_but_marked() {
        let resources = create_test_server_resources().await.unwrap();
        let member = seed_user(&resources, "stalesnap").await;
        let tenant_a = create_tenant_owned_by(&resources, member).await;

        // Strava: cached rows (warm). WHOOP: connected but rowless, which
        // makes the member's cache stale as a whole; with no stored token the
        // refresh attempt completes immediately without freshening it.
        for provider in ["strava", "whoop"] {
            resources
                .common
                .repos
                .provider_connections
                .register_connection(member, tenant_a, provider, &ConnectionType::OAuth, None)
                .await
                .unwrap();
        }
        resources
            .common
            .repos
            .activity_cache
            .upsert_activities(member, &tenant_a, "strava", &[recent_ride("ride-stale-1")])
            .await
            .unwrap();

        let fallback_tenant = TenantId::generate();
        let runtime: Arc<dyn ToolRuntime> = resources.clone();

        let snapshots = fetch_member_snapshots(&runtime, &[member], fallback_tenant).await;

        assert_eq!(snapshots.len(), 1);
        let snap = &snapshots[0];
        assert!(
            snap.served_stale,
            "an unrefreshable stale cache must mark the snapshot served_stale"
        );
        assert!(
            (two_weeks_km(snap) - 60.0).abs() < 1e-9,
            "the cached ride must still be served — a failed refresh must not \
             replace real rows with emptiness"
        );
    }

    /// The control: a member whose every connected provider has fresh cached
    /// rows is NOT marked stale — the directive must never fire for members
    /// whose snapshot the turn can trust.
    #[tokio::test]
    async fn fresh_cache_is_not_marked_stale() {
        let resources = create_test_server_resources().await.unwrap();
        let member = seed_user(&resources, "freshsnap").await;
        let tenant_a = create_tenant_owned_by(&resources, member).await;

        resources
            .common
            .repos
            .provider_connections
            .register_connection(member, tenant_a, "strava", &ConnectionType::OAuth, None)
            .await
            .unwrap();
        resources
            .common
            .repos
            .activity_cache
            .upsert_activities(member, &tenant_a, "strava", &[recent_ride("ride-fresh-1")])
            .await
            .unwrap();

        let fallback_tenant = TenantId::generate();
        let runtime: Arc<dyn ToolRuntime> = resources.clone();

        let snapshots = fetch_member_snapshots(&runtime, &[member], fallback_tenant).await;

        assert_eq!(snapshots.len(), 1);
        assert!(
            !snapshots[0].served_stale,
            "a fully fresh cache must not carry the stale marker"
        );
        assert!(
            (two_weeks_km(&snapshots[0]) - 60.0).abs() < 1e-9,
            "the fresh ride must be served"
        );
    }

    /// Hour-long power-only rides over the last two weeks, scored against the
    /// FTP when there is one. Each carries the max power Strava sends only for
    /// a power meter's ride: a cached Strava ride without it reads as Strava's
    /// estimate (carnet#2105).
    fn power_rides() -> Vec<Activity> {
        (1..=14)
            .map(|day| {
                ActivityBuilder::new(
                    format!("power-snap-{day}"),
                    format!("ride {day}"),
                    SportType::Ride,
                    Timestamp::now() - Elapsed::days(day),
                    3_600,
                    "strava".to_owned(),
                )
                .distance_meters(32_000.0)
                .average_power(230)
                .max_power(610)
                .build()
            })
            .collect()
    }

    /// A member's load is scored against the FTP they saved with
    /// `set_physiology`, found in the tenant their sessions come from — the
    /// load their own `analyze_training_load` reports, not a pace estimate.
    #[tokio::test]
    async fn member_load_is_scored_against_their_saved_thresholds() {
        let resources = create_test_server_resources().await.unwrap();
        let member = seed_user(&resources, "ftpsnap").await;
        let tenant_a = create_tenant_owned_by(&resources, member).await;
        resources
            .common
            .repos
            .provider_connections
            .register_connection(member, tenant_a, "strava", &ConnectionType::OAuth, None)
            .await
            .unwrap();
        let rides = power_rides();
        resources
            .common
            .repos
            .activity_cache
            .upsert_activities(member, &tenant_a, "strava", &rides)
            .await
            .unwrap();
        let fallback_tenant = TenantId::generate();
        let runtime: Arc<dyn ToolRuntime> = resources.clone();

        let before = fetch_member_snapshots(&runtime, &[member], fallback_tenant).await[0]
            .ctl
            .expect("fourteen rides carry a load");

        let mut profile = UserPhysiologicalProfile::new(member, SportType::Ride);
        profile.ftp_watts = Some(250);
        resources
            .common
            .repos
            .user_physiological_profile
            .upsert_user_physiological_profile(tenant_a, member, &profile)
            .await
            .unwrap();
        let after = fetch_member_snapshots(&runtime, &[member], fallback_tenant).await[0]
            .ctl
            .expect("fourteen rides carry a load");

        let calculator = TrainingLoadCalculator::from_config(
            runtime.cageux_config().algorithms.clone(),
            Timestamp::now().utc_date(),
        );
        let expected = AthleteInputs::from_profile(Some(&profile))
            .training_load(calculator, &rides)
            .unwrap()
            .ctl;
        assert!(
            (after - expected).abs() < 1e-9,
            "the snapshot scores the rides against the saved FTP: {after} vs {expected}"
        );
        assert!(
            (after - before).abs() >= 1.0,
            "saving an FTP changes a power-only member's load: {before} both ways"
        );
    }
}
