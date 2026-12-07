// ABOUTME: Pins that a Strava activity webhook fetches the owner's activities into the cache through the OAuth path
// ABOUTME: and scans new runs for records; a deauthorization disconnects and purges; drives /webhooks/strava against a mock
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Strava webhook route suite (carnet#457).
//
// This `//!` must precede the crate-level `#![cfg]`: when a feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so
// without a surviving crate doc the command-line `-D warnings` trips
// `missing_docs`.
//
// The route used to call enforme's `sync_user`, which is the session-read TSB
// session reader — an OAuth-connected athlete's activity never reached the cache.
// It now goes through `fetch_provider_head`, the platform's real OAuth
// activity path, so these tests point the Strava provider at a local mock
// (`PIERRE_STRAVA_API_BASE_URL`, the registry seam) and read the
// `cached_activities` table back.
#![cfg(all(feature = "health-sync", feature = "provider-strava"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use secrecy::SecretString;

use std::slice;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{to_bytes, Body};
use axum::extract::Query;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::Timestamp;
use pierre_config::environment::ServerConfig;
use pierre_core::models::{
    ActivityBuilder, ActivityGearKey, AttributionSource, DelegatedConnection, GearAttribution,
    GearDeclaration, GearKind, RosterAthlete, SportType, TenantId, UserOAuthToken,
    DEFAULT_SHOE_WARN_DISTANCE_METERS,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{GearDeletion, PersonalBest, PersonalBestSeed};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::strava_webhook_gate::{FetchTiming, OwnerFetchGate};
use pierre_mcp_server::routes::webhooks::WebhookRoutes;
#[cfg(feature = "client-notifications")]
use pierre_notifications::events::event_params;
#[cfg(feature = "client-notifications")]
use pierre_notifications::TenantId as CommereTenantId;
use pierre_services::live_activities::WriteOrigin;
use pierre_test_support::delegation::{add_group_member, create_coached_group, create_group_agent};
use serde_json::{json, Value};
use serial_test::serial;
use std::collections::HashMap;
use tokio::net::TcpListener;
use tokio::time::sleep;
use tower::ServiceExt;
use uuid::Uuid;

/// The Strava athlete id the seeded token carries and the events name.
const OWNER_ID: u64 = 4_242_424;

/// The subscription id the test deployment registered with Strava.
const REGISTERED_SUBSCRIPTION_ID: u64 = 77;

/// One week, mirroring the route's lookback: the fetch window must open
/// this far before the event, not at it.
const LOOKBACK_SECS: i64 = 7 * 86_400;

/// What the Strava-shaped mock saw: every `/athlete/activities` query string.
#[derive(Default)]
struct MockStrava {
    hits: AtomicUsize,
    queries: Mutex<Vec<HashMap<String, String>>>,
}

/// Stand up a mock `/athlete/activities` answering one activity and return
/// its base URL plus the recorder.
async fn mock_strava() -> (String, Arc<MockStrava>) {
    let recorder = Arc::new(MockStrava::default());
    let route_recorder = Arc::clone(&recorder);
    let app = Router::new().route(
        "/athlete/activities",
        get(move |Query(query): Query<HashMap<String, String>>| {
            let recorder = Arc::clone(&route_recorder);
            async move {
                recorder.hits.fetch_add(1, Ordering::SeqCst);
                recorder.queries.lock().unwrap().push(query);
                Json(json!([
                    {
                        "id": 9_001,
                        "name": "Lunch Ride",
                        "type": "Ride",
                        "sport_type": "Ride",
                        "start_date": Timestamp::now().to_rfc3339(),
                        "distance": 32_000.0,
                        "elapsed_time": 4_200,
                        "total_elevation_gain": 310.0
                    }
                ]))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (format!("http://{addr}"), recorder)
}

/// What the run-serving mock saw: activity list reads and streams reads.
#[derive(Default)]
struct MockRuns {
    list_hits: AtomicUsize,
    streams_hits: AtomicUsize,
}

/// The id of the run the run-serving mock lists.
const RUN_ID: u64 = 9_101;

/// Stand up a mock Strava listing one 6 km run at `seconds_per_km` and
/// serving its streams: one sample a second with the cumulative distance, as
/// Strava sends a run recorded by a watch.
async fn mock_strava_run(seconds_per_km: u32) -> (String, Arc<MockRuns>) {
    let recorder = Arc::new(MockRuns::default());
    let list_recorder = Arc::clone(&recorder);
    let streams_recorder = Arc::clone(&recorder);
    let duration = seconds_per_km * 6;
    let time: Vec<u32> = (0..=duration).collect();
    let distance: Vec<f64> = time
        .iter()
        .map(|t| f64::from(*t) * 1000.0 / f64::from(seconds_per_km))
        .collect();
    let streams = json!({
        "time": { "data": time },
        "distance": { "data": distance }
    });
    let app = Router::new()
        .route(
            "/athlete/activities",
            get(move || {
                let recorder = Arc::clone(&list_recorder);
                async move {
                    recorder.list_hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!([
                        {
                            "id": RUN_ID,
                            "name": "Tempo Run",
                            "type": "Run",
                            "sport_type": "Run",
                            "start_date": Timestamp::now().to_rfc3339(),
                            "distance": 6_000.0,
                            "elapsed_time": duration,
                            "total_elevation_gain": 20.0
                        }
                    ]))
                }
            }),
        )
        .route(
            "/activities/{id}/streams",
            get(move || {
                let recorder = Arc::clone(&streams_recorder);
                let streams = streams.clone();
                async move {
                    recorder.streams_hits.fetch_add(1, Ordering::SeqCst);
                    Json(streams)
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (format!("http://{addr}"), recorder)
}

/// The `personal_record` notices the athlete holds, as `(distance, time)`.
#[cfg(feature = "client-notifications")]
async fn record_notices(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Vec<(Value, Value)> {
    sleep(Duration::from_millis(400)).await;
    let service = resources
        .common
        .notification_service
        .as_ref()
        .expect("the server boots a notification service");
    let (rows, _, _) = service
        .list_notifications(
            user_id,
            CommereTenantId(tenant_id.as_uuid()),
            50,
            0,
            None,
            false,
        )
        .await
        .unwrap();
    rows.into_iter()
        .filter(|row| row.notification_type == "personal_record")
        .map(|row| {
            let params = event_params(row.data.as_ref())
                .expect("a record stores its parameters")
                .clone();
            (params["distance"].clone(), params["time_display"].clone())
        })
        .collect()
}

/// The config of a server whose Strava provider talks to `api_base`, under the
/// server's own Strava app, which registered [`REGISTERED_SUBSCRIPTION_ID`].
fn config_pointed_at(api_base: &str) -> ServerConfig {
    let mut config = common::test_server_config_with_api_base("strava", api_base);
    common::set_server_app(&mut config, "strava", "test_client", "test_secret");
    config.webhooks.strava_subscription_ids = vec![REGISTERED_SUBSCRIPTION_ID];
    config
}

/// A server context built over [`config_pointed_at`].
async fn context_pointed_at(api_base: &str) -> Arc<ServerContext> {
    context_over(config_pointed_at(api_base)).await
}

/// A server context built over `config`.
async fn context_over(config: ServerConfig) -> Arc<ServerContext> {
    common::create_test_server_resources_with_config(config)
        .await
        .unwrap()
}

/// Seed an OAuth-connected Strava athlete whose token carries `OWNER_ID`.
async fn seed_linked_athlete(resources: &ServerContext) -> (Uuid, TenantId) {
    let (user_id, _user, tenant_id) = common::create_test_user_with_plan(
        &resources.agent.database,
        "strava-webhook@example.com",
        "starter",
    )
    .await
    .unwrap();
    let now = Timestamp::now();
    let token = UserOAuthToken {
        id: Uuid::new_v4().to_string(),
        user_id,
        tenant_id: tenant_id.to_string(),
        provider: "strava".to_owned(),
        // >= 40 chars and not "at_"-prefixed: the provider's token validation.
        access_token: SecretString::from("strava_access_token_0123456789abcdef0123456789"),
        refresh_token: Some(SecretString::from("strava_refresh")),
        token_type: "Bearer".to_owned(),
        expires_at: Some(now + Elapsed::hours(6)),
        scope: Some("activity:read_all".to_owned()),
        provider_user_id: Some(OWNER_ID.to_string()),
        oauth_app_client_id: None,
        created_at: now,
        updated_at: now,
    };
    resources
        .common
        .repos
        .oauth_tokens
        .upsert_token(&token)
        .await
        .unwrap();
    (user_id, tenant_id)
}

fn strava_event(aspect_type: &str, owner_id: u64, event_time: i64) -> Value {
    json!({
        "object_type": "activity",
        "object_id": 9_001,
        "aspect_type": aspect_type,
        "owner_id": owner_id,
        "subscription_id": REGISTERED_SUBSCRIPTION_ID,
        "event_time": event_time
    })
}

async fn post_event(resources: &Arc<ServerContext>, event: &Value) -> StatusCode {
    let response = WebhookRoutes::routes(Arc::clone(resources))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/webhooks/strava")
                .header("content-type", "application/json")
                .body(Body::from(event.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    response.status()
}

/// Wait for every turn the webhook spawned on the drain tracker to finish.
async fn await_spawned_turns(resources: &ServerContext) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !resources.common.turns.is_empty() {
        assert!(
            Instant::now() < deadline,
            "webhook-spawned turn did not finish within 15s"
        );
        sleep(Duration::from_millis(25)).await;
    }
}

async fn cached_strava_rows(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: &TenantId,
) -> usize {
    resources
        .common
        .repos
        .activity_cache
        .get_cached_activities(
            user_id,
            tenant_id,
            Some("strava"),
            Timestamp::now() - Elapsed::days(30),
            Timestamp::now() + Elapsed::days(1),
            100,
        )
        .await
        .unwrap()
        .len()
}

/// An activity-create event for a linked athlete fetches through the OAuth
/// provider into `cached_activities` and stamps `last_sync`. A handler that
/// only logs leaves zero rows and no stamp.
#[tokio::test]
#[serial]
async fn activity_create_fetches_the_owners_activities_into_the_cache() {
    let (api_base, mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    assert_eq!(
        cached_strava_rows(&resources, user_id, &tenant_id).await,
        0,
        "premise: nothing cached before the webhook"
    );

    let event_time = Timestamp::now().epoch_seconds();
    let status = post_event(&resources, &strava_event("create", OWNER_ID, event_time)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "Strava must be acknowledged at once"
    );

    await_spawned_turns(&resources).await;

    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        1,
        "exactly one activities fetch"
    );
    let after: i64 = {
        let queries = mock.queries.lock().unwrap();
        queries[0]["after"]
            .parse()
            .expect("after bound is a unix timestamp")
    };
    assert_eq!(
        after,
        event_time - LOOKBACK_SECS,
        "the window opens one week before the event, so a late upload is inside it"
    );

    assert_eq!(
        cached_strava_rows(&resources, user_id, &tenant_id).await,
        1,
        "the fetched activity is written through to the cache"
    );
    let cached = resources
        .common
        .repos
        .activity_cache
        .get_cached_activities(
            user_id,
            &tenant_id,
            Some("strava"),
            Timestamp::now() - Elapsed::days(30),
            Timestamp::now() + Elapsed::days(1),
            100,
        )
        .await
        .unwrap();
    assert_eq!(cached[0].id(), "9001");
    assert_eq!(cached[0].name(), "Lunch Ride");

    let last_sync = resources
        .common
        .repos
        .oauth_tokens
        .get_provider_last_sync(user_id, tenant_id, "strava")
        .await
        .unwrap()
        .expect("last_sync is stamped after the fetch");
    assert!(
        Timestamp::now() - last_sync < Elapsed::minutes(1),
        "last_sync is the fetch time"
    );

    let freshness = resources
        .common
        .repos
        .activity_cache
        .latest_activity_sync(user_id, &tenant_id, "strava")
        .await
        .unwrap();
    assert!(
        freshness.is_some(),
        "the fetch mark is written with the rows"
    );
}

/// An owner id no token carries is acknowledged and nothing is fetched or
/// cached — a push event is never broadcast to every connected user.
#[tokio::test]
#[serial]
async fn unknown_owner_is_acknowledged_and_nothing_is_fetched() {
    let (api_base, mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;

    let status = post_event(
        &resources,
        &strava_event("create", OWNER_ID + 1, Timestamp::now().epoch_seconds()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    await_spawned_turns(&resources).await;

    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        0,
        "no fetch for an unknown owner"
    );
    assert_eq!(cached_strava_rows(&resources, user_id, &tenant_id).await, 0);
    assert!(
        resources
            .common
            .repos
            .oauth_tokens
            .get_provider_last_sync(user_id, tenant_id, "strava")
            .await
            .unwrap()
            .is_none(),
        "the linked athlete is untouched by someone else's event"
    );
}

/// Seed a member whose Strava athlete `OWNER_ID` a coach's confirmed,
/// email-bound delegated link names, while no token carries that id: the
/// member is reachable only through the coach's connection.
async fn seed_member_linked_through_a_coach(resources: &ServerContext) -> (Uuid, TenantId) {
    let database = &resources.agent.database;
    let repos = &resources.common.repos;
    let (owner, _, owner_tenant) =
        common::create_test_user_with_plan(database, "owner@strava-webhook.test", "professional")
            .await
            .unwrap();
    let (coach, _, coach_tenant) =
        common::create_test_user_with_plan(database, "coach@strava-webhook.test", "starter")
            .await
            .unwrap();
    let member_email = "member@strava-webhook.test";
    let (member, _, member_tenant) =
        common::create_test_user_with_plan(database, member_email, "starter")
            .await
            .unwrap();
    let agent_id = create_group_agent(repos, owner, owner_tenant)
        .await
        .unwrap();
    let group = create_coached_group(repos, owner, owner_tenant, &agent_id, "Squad", coach)
        .await
        .unwrap();
    add_group_member(repos, group, member, member_tenant)
        .await
        .unwrap();
    repos
        .email_verification
        .mark_verified(member)
        .await
        .unwrap();
    let link = repos
        .delegated_connections
        .propose(&DelegatedConnection::propose(
            "strava".to_owned(),
            group,
            coach,
            coach_tenant,
            member,
            RosterAthlete::new(OWNER_ID.to_string(), None, Some(member_email.to_owned())),
        ))
        .await
        .unwrap()
        .expect("no live link holds this member or athlete yet");
    repos
        .delegated_connections
        .confirm(link.id, member, member_tenant, Timestamp::now())
        .await
        .unwrap()
        .expect("the member confirms their own proposal");
    (member, member_tenant)
}

/// carnet#722: the Strava handler syncs with the owner's own token, so a
/// member reached only through a coach's confirmed link is skipped exactly
/// as an unknown owner was before links existed — nothing is fetched, no
/// `last_sync` is stamped, and a delete event leaves the member's cache
/// alone.
#[tokio::test]
#[serial]
async fn member_reached_through_a_coach_link_is_skipped() {
    let (api_base, mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (member, member_tenant) = seed_member_linked_through_a_coach(&resources).await;
    let ride = ActivityBuilder::new(
        "9001",
        "Morning ride",
        SportType::Ride,
        Timestamp::now() - Elapsed::hours(5),
        3_600,
        "strava",
    )
    .build();
    resources
        .common
        .repos
        .activity_cache
        .upsert_activities(member, &member_tenant, "strava", &[ride])
        .await
        .unwrap();

    let create = strava_event("create", OWNER_ID, Timestamp::now().epoch_seconds());
    assert_eq!(post_event(&resources, &create).await, StatusCode::OK);
    let delete = strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds());
    assert_eq!(post_event(&resources, &delete).await, StatusCode::OK);
    await_spawned_turns(&resources).await;

    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        0,
        "no fetch for a member who holds no Strava token"
    );
    assert!(
        resources
            .common
            .repos
            .oauth_tokens
            .get_provider_last_sync(member, member_tenant, "strava")
            .await
            .unwrap()
            .is_none(),
        "no sync is recorded for the member"
    );
    assert_eq!(
        cached_strava_rows(&resources, member, &member_tenant).await,
        1,
        "the delete event does not reach the member's cache"
    );
}

/// A delete aspect has nothing to fetch: it evicts the deleted activity's
/// cached row, and only that one, without a single provider call. A row kept
/// past its deletion stays on Home and in the coach's answers, and an empty
/// refresh of its window reads as a failed sync for as long as it is cached.
#[tokio::test]
#[serial]
async fn delete_aspect_evicts_the_cached_activity_without_a_fetch() {
    let (api_base, mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    let ride = |id: &str, hours_ago: i64| {
        ActivityBuilder::new(
            id,
            "Morning ride",
            SportType::Ride,
            Timestamp::now() - Elapsed::hours(hours_ago),
            3_600,
            "strava",
        )
        .build()
    };
    resources
        .common
        .repos
        .activity_cache
        .upsert_activities(
            user_id,
            &tenant_id,
            "strava",
            &[ride("9001", 5), ride("9002", 30)],
        )
        .await
        .unwrap();
    assert_eq!(cached_strava_rows(&resources, user_id, &tenant_id).await, 2);

    let status = post_event(
        &resources,
        &strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The eviction runs inside the request: nothing is left spawned behind
    // the 200 for an instance with no CPU between requests to drop.
    assert!(
        resources.common.turns.is_empty(),
        "bug: the eviction was spawned behind the 200 instead of awaited in the request"
    );

    assert_eq!(mock.hits.load(Ordering::SeqCst), 0, "nothing is fetched");
    let cache = &resources.common.repos.activity_cache;
    assert!(
        cache
            .get_cached_activity(user_id, &tenant_id, "strava", "9001")
            .await
            .unwrap()
            .is_none(),
        "the deleted activity is evicted"
    );
    assert!(
        cache
            .get_cached_activity(user_id, &tenant_id, "strava", "9002")
            .await
            .unwrap()
            .is_some(),
        "the other rides stay"
    );
    assert_eq!(cached_strava_rows(&resources, user_id, &tenant_id).await, 1);
}

/// An activity deleted on Strava is erased from the activity store, not only
/// evicted from the cache: a later read of Strava that still lists it — a
/// list page cached upstream, a backfill racing the delete — is refused, so
/// the deleted ride never comes back. The athlete's other rides are read in
/// as before.
#[tokio::test]
#[serial]
async fn delete_aspect_erases_the_activity_so_no_later_read_brings_it_back() {
    let (api_base, mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    let ride = |id: &str, hours_ago: i64| {
        ActivityBuilder::new(
            id,
            "Morning ride",
            SportType::Ride,
            Timestamp::now() - Elapsed::hours(hours_ago),
            3_600,
            "strava",
        )
        .build()
    };
    let live = &resources.common.live_activities;
    let read = [ride("9001", 5), ride("9002", 30)];
    let first = live
        .ingest(
            user_id,
            tenant_id,
            "strava",
            &read,
            Timestamp::now(),
            WriteOrigin::Live,
        )
        .await
        .unwrap();
    assert_eq!(first.stored, 2, "bug: both rides kept, got {first:?}");
    assert_eq!(
        cached_strava_rows(&resources, user_id, &tenant_id).await,
        2,
        "test setup: both rides are cached"
    );

    let status = post_event(
        &resources,
        &strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bug: the delete event was refused");
    await_spawned_turns(&resources).await;
    assert_eq!(mock.hits.load(Ordering::SeqCst), 0, "nothing is fetched");

    let again = live
        .ingest(
            user_id,
            tenant_id,
            "strava",
            &read,
            Timestamp::now(),
            WriteOrigin::Live,
        )
        .await
        .unwrap();
    assert_eq!(
        again.stored, 1,
        "bug: the deleted ride was kept again, got {again:?}"
    );
    let cache = &resources.common.repos.activity_cache;
    assert!(
        cache
            .get_cached_activity(user_id, &tenant_id, "strava", "9001")
            .await
            .unwrap()
            .is_none(),
        "bug: a read after the delete served the deleted ride again"
    );
    assert!(
        cache
            .get_cached_activity(user_id, &tenant_id, "strava", "9002")
            .await
            .unwrap()
            .is_some(),
        "bug: the other ride was not read in"
    );
}

/// A ride the cache served before the activity store held Strava's reads is
/// erased all the same: a later read of it is refused.
#[tokio::test]
#[serial]
async fn delete_aspect_erases_a_ride_only_the_cache_held() {
    let (api_base, _mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    let ride = ActivityBuilder::new(
        "9001",
        "Morning ride",
        SportType::Ride,
        Timestamp::now() - Elapsed::hours(5),
        3_600,
        "strava",
    )
    .build();
    resources
        .common
        .repos
        .activity_cache
        .upsert_activities(user_id, &tenant_id, "strava", slice::from_ref(&ride))
        .await
        .unwrap();

    let status = post_event(
        &resources,
        &strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bug: the delete event was refused");
    await_spawned_turns(&resources).await;

    let again = resources
        .common
        .live_activities
        .ingest(
            user_id,
            tenant_id,
            "strava",
            &[ride],
            Timestamp::now(),
            WriteOrigin::Live,
        )
        .await
        .unwrap();
    assert_eq!(again.stored, 0, "bug: the deleted ride was kept again");
    assert_eq!(
        cached_strava_rows(&resources, user_id, &tenant_id).await,
        0,
        "bug: a read after the delete served the deleted ride again"
    );
}

/// A delete that arrives before any read of the ride — the webhook outran
/// the sync that would have stored it — is remembered all the same: the read
/// that follows, still listing the ride, is refused, so it never appears.
#[tokio::test]
#[serial]
async fn delete_aspect_before_any_read_still_refuses_the_ride_later() {
    let (api_base, mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    assert_eq!(
        cached_strava_rows(&resources, user_id, &tenant_id).await,
        0,
        "test setup: nothing of the ride is held"
    );

    let status = post_event(
        &resources,
        &strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bug: the delete event was refused");
    await_spawned_turns(&resources).await;
    assert_eq!(mock.hits.load(Ordering::SeqCst), 0, "nothing is fetched");

    let ride = ActivityBuilder::new(
        "9001",
        "Morning ride",
        SportType::Ride,
        Timestamp::now() - Elapsed::hours(5),
        3_600,
        "strava",
    )
    .build();
    let later = resources
        .common
        .live_activities
        .ingest(
            user_id,
            tenant_id,
            "strava",
            &[ride],
            Timestamp::now(),
            WriteOrigin::Live,
        )
        .await
        .unwrap();
    assert_eq!(
        later.stored, 0,
        "bug: a ride deleted before it was ever read was kept by the read after"
    );
    assert_eq!(
        cached_strava_rows(&resources, user_id, &tenant_id).await,
        0,
        "bug: a ride deleted before it was ever read is served"
    );
}

/// A run deleted on Strava takes its distance off the pair of shoes it was
/// attributed to, and a pair nothing else is attributed to can be deleted.
/// Kept, the attribution would count a run that is gone, could not be
/// reassigned, and would hold the pair against deletion for good.
#[tokio::test]
#[serial]
async fn delete_aspect_lets_the_deleted_runs_pair_go() {
    let (api_base, _mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    let start = Timestamp::now() - Elapsed::hours(5);
    let repos = &resources.common.repos;
    let pair = repos
        .athlete_gear
        .create_gear(
            user_id,
            &GearDeclaration {
                kind: GearKind::Shoe,
                name: "Daily".to_owned(),
                sport: SportType::Run,
                initial_distance_meters: 0.0,
                warn_distance_meters: DEFAULT_SHOE_WARN_DISTANCE_METERS,
                pinned: false,
            },
            start - Elapsed::days(10),
        )
        .await
        .unwrap();
    repos
        .activity_cache
        .upsert_activities(
            user_id,
            &tenant_id,
            "strava",
            &[ActivityBuilder::new(
                "9001",
                "Morning run",
                SportType::Run,
                start,
                2_400,
                "strava",
            )
            .distance_meters(8_000.0)
            .build()],
        )
        .await
        .unwrap();
    repos
        .athlete_gear
        .record_default_attributions(
            user_id,
            &[GearAttribution {
                key: ActivityGearKey {
                    provider: "strava".to_owned(),
                    activity_id: "9001".to_owned(),
                },
                gear_id: Some(pair),
                source: AttributionSource::Default,
                start_date: start,
                distance_meters: 8_000.0,
            }],
        )
        .await
        .unwrap();

    let status = post_event(
        &resources,
        &strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    await_spawned_turns(&resources).await;

    let freed = repos
        .athlete_gear
        .get_gear(user_id, pair)
        .await
        .unwrap()
        .expect("the pair stays declared");
    assert_eq!(freed.activity_count, 0, "{freed:?}");
    assert!(freed.attributed_distance_meters.abs() < 1e-6, "{freed:?}");
    assert_eq!(
        repos.athlete_gear.delete_gear(user_id, pair).await.unwrap(),
        GearDeletion::Deleted
    );
}

/// A run older than the cache's retention has no cached row left, yet its
/// pair keeps counting it; deleting it on Strava still takes it off the pair,
/// and leaves the athlete's other runs where they are.
#[tokio::test]
#[serial]
async fn delete_aspect_takes_a_run_past_the_caches_retention_off_its_pair() {
    let (api_base, _mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, _) = seed_linked_athlete(&resources).await;
    let long_ago = Timestamp::now() - Elapsed::days(400);
    let repos = &resources.common.repos;
    let pair = repos
        .athlete_gear
        .create_gear(
            user_id,
            &GearDeclaration {
                kind: GearKind::Shoe,
                name: "Old faithful".to_owned(),
                sport: SportType::Run,
                initial_distance_meters: 0.0,
                warn_distance_meters: DEFAULT_SHOE_WARN_DISTANCE_METERS,
                pinned: false,
            },
            long_ago - Elapsed::days(10),
        )
        .await
        .unwrap();
    let attribution = |activity_id: &str, meters: f64| GearAttribution {
        key: ActivityGearKey {
            provider: "strava".to_owned(),
            activity_id: activity_id.to_owned(),
        },
        gear_id: Some(pair),
        source: AttributionSource::Declared,
        start_date: long_ago,
        distance_meters: meters,
    };
    repos
        .athlete_gear
        .record_default_attributions(
            user_id,
            &[attribution("9001", 21_100.0), attribution("8000", 10_000.0)],
        )
        .await
        .unwrap();

    let status = post_event(
        &resources,
        &strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    await_spawned_turns(&resources).await;

    let kept = repos
        .athlete_gear
        .get_gear(user_id, pair)
        .await
        .unwrap()
        .expect("the pair stays declared");
    assert_eq!(kept.activity_count, 1, "{kept:?}");
    assert!(
        (kept.attributed_distance_meters - 10_000.0).abs() < 1e-6,
        "{kept:?}"
    );
}

/// The athlete event Strava sends when the athlete revokes the app on its
/// side, or any other athlete update when `updates` says otherwise.
fn athlete_update(updates: &Value) -> Value {
    json!({
        "object_type": "athlete",
        "object_id": OWNER_ID,
        "aspect_type": "update",
        "updates": updates,
        "owner_id": OWNER_ID,
        "subscription_id": REGISTERED_SUBSCRIPTION_ID,
        "event_time": Timestamp::now().epoch_seconds()
    })
}

/// A deauthorization is Strava telling us the athlete withdrew consent
/// (carnet#725): the athlete is disconnected, everything Strava contributed
/// is deleted with its attestation row, and nothing is sent to Strava — the
/// grant is already gone there.
#[tokio::test]
#[serial]
async fn deauthorization_disconnects_the_athlete_and_deletes_their_strava_data() {
    let (api_base, mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    let repos = &resources.common.repos;
    let ride = ActivityBuilder::new(
        "9001",
        "Morning ride",
        SportType::Ride,
        Timestamp::now() - Elapsed::hours(5),
        3_600,
        "strava",
    )
    .build();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant_id, "strava", &[ride])
        .await
        .unwrap();

    let status = post_event(
        &resources,
        &athlete_update(&json!({ "authorized": "false" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The disconnect and the purge run inside the request: nothing is left
    // spawned behind the 200 for an instance with no CPU to drop.
    assert!(
        resources.common.turns.is_empty(),
        "bug: the deauthorization was spawned behind the 200 instead of awaited in the request"
    );

    assert_eq!(mock.hits.load(Ordering::SeqCst), 0, "nothing is fetched");
    assert!(repos
        .oauth_tokens
        .get_token(user_id, tenant_id, "strava")
        .await
        .unwrap()
        .is_none());
    assert_eq!(cached_strava_rows(&resources, user_id, &tenant_id).await, 0);
    let recorded = repos
        .provider_data
        .list_provider_data_purges("strava", 10)
        .await
        .unwrap();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].reason, "provider_revoked");
    assert_eq!(recorded[0].user_id, Some(user_id.to_string()));
    assert_eq!(recorded[0].tenant_id, Some(tenant_id.to_string()));
}

/// Any other athlete update leaves the athlete connected.
#[tokio::test]
#[serial]
async fn another_athlete_update_leaves_the_athlete_connected() {
    let (api_base, _mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;

    let status = post_event(&resources, &athlete_update(&json!({ "title": "Tempo" }))).await;
    assert_eq!(status, StatusCode::OK);
    await_spawned_turns(&resources).await;

    assert!(resources
        .common
        .repos
        .oauth_tokens
        .get_token(user_id, tenant_id, "strava")
        .await
        .unwrap()
        .is_some());
}

/// A body Strava would never send is refused rather than acknowledged.
#[tokio::test]
#[serial]
async fn malformed_body_is_a_bad_request() {
    let (api_base, _mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let status = post_event(&resources, &json!({"hello": "world"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// The subscription verification GET answers Strava's challenge when the
/// verify token matches and refuses it otherwise.
#[tokio::test]
#[serial]
async fn verification_echoes_the_challenge_only_for_the_configured_token() {
    let (api_base, _mock) = mock_strava().await;
    let mut config = config_pointed_at(&api_base);
    config.webhooks.strava_verify_token = Some(SecretString::from("verify-me"));
    let resources = context_over(config).await;

    let ok = WebhookRoutes::routes(Arc::clone(&resources))
        .oneshot(
            Request::builder()
                .uri("/webhooks/strava?hub.mode=subscribe&hub.challenge=abc123&hub.verify_token=verify-me")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let body = to_bytes(ok.into_body(), 4096).await.unwrap();
    let payload: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload["hub.challenge"], "abc123");

    let refused = WebhookRoutes::routes(Arc::clone(&resources))
        .oneshot(
            Request::builder()
                .uri("/webhooks/strava?hub.mode=subscribe&hub.challenge=abc123&hub.verify_token=forged")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}

/// carnet#557: an event for a subscription this deployment did not register
/// is refused, and nothing is fetched or spawned. Strava does not sign
/// events, so before this check any parseable body spent the owner's token.
#[tokio::test]
#[serial]
async fn event_for_another_subscription_is_refused() {
    let (api_base, mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;

    let mut forged = strava_event("create", OWNER_ID, Timestamp::now().epoch_seconds());
    forged["subscription_id"] = json!(REGISTERED_SUBSCRIPTION_ID + 1);
    assert_eq!(post_event(&resources, &forged).await, StatusCode::FORBIDDEN);
    assert_eq!(
        resources.common.turns.len(),
        0,
        "a refused event spawns no fetch"
    );
    assert_eq!(mock.hits.load(Ordering::SeqCst), 0);
    assert_eq!(cached_strava_rows(&resources, user_id, &tenant_id).await, 0);
}

/// carnet#557: with no registered subscription id, no event can be told from
/// a forgery, so every one is refused rather than accepted.
#[tokio::test]
#[serial]
async fn events_are_refused_while_no_subscription_is_registered() {
    let (api_base, mock) = mock_strava().await;
    let mut config = config_pointed_at(&api_base);
    config.webhooks.strava_subscription_ids.clear();
    let resources = context_over(config).await;
    seed_linked_athlete(&resources).await;

    let status = post_event(
        &resources,
        &strava_event("create", OWNER_ID, Timestamp::now().epoch_seconds()),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resources.common.turns.len(), 0);
    assert_eq!(mock.hits.load(Ordering::SeqCst), 0);
}

/// carnet#557: a second event for the same owner inside the debounce window
/// does not fetch at once; it waits as one trailing fetch.
#[tokio::test]
#[serial]
async fn second_event_inside_the_window_is_deferred_not_fetched() {
    let (api_base, mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    seed_linked_athlete(&resources).await;

    let event = strava_event("create", OWNER_ID, Timestamp::now().epoch_seconds());
    assert_eq!(post_event(&resources, &event).await, StatusCode::OK);
    await_spawned_turns(&resources).await;
    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        1,
        "the first event fetches"
    );

    assert_eq!(post_event(&resources, &event).await, StatusCode::OK);
    assert_eq!(post_event(&resources, &event).await, StatusCode::OK);
    sleep(Duration::from_millis(500)).await;
    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        1,
        "events inside the window do not fetch again"
    );
    assert_eq!(
        resources.common.turns.len(),
        1,
        "one trailing fetch waits for the window's end; the third event folded into it"
    );
}

/// The gate's schedule: one fetch now, one trailing fetch at the window's
/// end, everything between folded in, and a fresh window after it.
#[test]
fn owner_fetch_gate_allows_one_fetch_per_window_plus_one_trailing() {
    let window = Duration::from_secs(60);
    let gate = OwnerFetchGate::new(window);
    let owner = Uuid::new_v4();
    let start = Instant::now();

    assert_eq!(gate.claim(owner, start), FetchTiming::Now);
    assert_eq!(
        gate.claim(owner, start + Duration::from_secs(20)),
        FetchTiming::After(Duration::from_secs(40))
    );
    assert_eq!(
        gate.claim(owner, start + Duration::from_secs(30)),
        FetchTiming::Coalesced
    );
    assert_eq!(
        gate.claim(Uuid::new_v4(), start + Duration::from_secs(30)),
        FetchTiming::Now,
        "owners are debounced independently"
    );

    gate.trailing_started(owner);
    assert_eq!(
        gate.claim(owner, start + Duration::from_secs(70)),
        FetchTiming::After(Duration::from_secs(50)),
        "the window reopens from the trailing fetch, not the first one"
    );
    gate.trailing_started(owner);
    assert_eq!(
        gate.claim(owner, start + Duration::from_secs(200)),
        FetchTiming::Now
    );
}

/// carnet#557: the handshake used to succeed for any token while
/// `STRAVA_WEBHOOK_VERIFY_TOKEN` was unset.
#[tokio::test]
#[serial]
async fn verification_is_refused_while_no_verify_token_is_configured() {
    let (api_base, _mock) = mock_strava().await;
    // The server's config holds no verify token.
    let resources = context_pointed_at(&api_base).await;

    let refused = WebhookRoutes::routes(Arc::clone(&resources))
        .oneshot(
            Request::builder()
                .uri("/webhooks/strava?hub.mode=subscribe&hub.challenge=abc123&hub.verify_token=")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}

/// An athlete's first synced run is measured and stored, and nothing is told:
/// the walk of their history has not completed, so there is nothing to beat.
#[cfg(feature = "client-notifications")]
#[tokio::test]
#[serial]
async fn the_first_synced_run_seeds_the_bests_silently() {
    let (api_base, mock) = mock_strava_run(270).await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;

    let event = strava_event("create", OWNER_ID, Timestamp::now().epoch_seconds());
    assert_eq!(post_event(&resources, &event).await, StatusCode::OK);
    await_spawned_turns(&resources).await;

    assert_eq!(mock.list_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        mock.streams_hits.load(Ordering::SeqCst),
        1,
        "one streams request for the one new run"
    );
    let bests = resources
        .common
        .repos
        .personal_bests
        .personal_bests(user_id, tenant_id)
        .await
        .unwrap();
    assert_eq!(bests.len(), 1, "a 6 km run covers the 5 km only");
    assert_eq!(bests[0].distance, "5k");
    assert!((bests[0].elapsed_seconds - 1350.0).abs() < f64::EPSILON);
    assert_eq!(bests[0].activity_id, RUN_ID.to_string());
    assert!(
        record_notices(&resources, user_id, tenant_id)
            .await
            .is_empty(),
        "nothing is told before the walk of the history completes"
    );
}

/// Store what an earlier sync measured: a slower 5 km on another run.
async fn store_slower_5k(resources: &ServerContext, user_id: Uuid, tenant_id: TenantId) {
    let repo = &resources.common.repos.personal_bests;
    repo.record_activity_scan(user_id, tenant_id, "strava", "8001", Timestamp::now())
        .await
        .unwrap();
    repo.record_personal_best(
        user_id,
        tenant_id,
        &PersonalBest {
            distance: "5k".to_owned(),
            elapsed_seconds: 1500.0,
            provider: "strava".to_owned(),
            activity_id: "8001".to_owned(),
            achieved_at: Timestamp::now() - Elapsed::days(20),
        },
    )
    .await
    .unwrap();
}

/// A new run faster than the stored 5 km, while the walk of the athlete's
/// history has not completed, replaces the best and tells nothing: the walk
/// may still reach a faster one, and no record is told against part of a
/// history.
#[cfg(feature = "client-notifications")]
#[tokio::test]
#[serial]
async fn a_faster_run_is_not_told_while_the_history_walk_is_incomplete() {
    let (api_base, mock) = mock_strava_run(270).await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    store_slower_5k(&resources, user_id, tenant_id).await;

    let event = strava_event("create", OWNER_ID, Timestamp::now().epoch_seconds());
    assert_eq!(post_event(&resources, &event).await, StatusCode::OK);
    await_spawned_turns(&resources).await;

    assert_eq!(mock.streams_hits.load(Ordering::SeqCst), 1);
    let best = resources
        .common
        .repos
        .personal_bests
        .personal_bests(user_id, tenant_id)
        .await
        .unwrap();
    assert!(
        (best[0].elapsed_seconds - 1350.0).abs() < f64::EPSILON,
        "the faster 5 km is stored"
    );
    assert!(
        record_notices(&resources, user_id, tenant_id)
            .await
            .is_empty(),
        "no record is told before the walk completes"
    );
}

/// Once the walk of the athlete's history is complete, a new run faster than
/// the stored 5 km is told exactly once, with its time and the distance's
/// code, holds the best from then on, and is recorded as scanned so a later
/// sync listing it never fetches its streams again.
#[cfg(feature = "client-notifications")]
#[tokio::test]
#[serial]
async fn a_new_run_beating_the_stored_5k_is_told_once() {
    let (api_base, mock) = mock_strava_run(270).await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    store_slower_5k(&resources, user_id, tenant_id).await;
    let repo = &resources.common.repos.personal_bests;
    repo.save_personal_best_seed(
        user_id,
        tenant_id,
        "strava",
        &PersonalBestSeed {
            cursor_before: Some((Timestamp::now() - Elapsed::days(900)).epoch_seconds()),
            completed_at: Some(Timestamp::now()),
        },
    )
    .await
    .unwrap();

    let event = strava_event("create", OWNER_ID, Timestamp::now().epoch_seconds());
    assert_eq!(post_event(&resources, &event).await, StatusCode::OK);
    await_spawned_turns(&resources).await;

    assert_eq!(mock.streams_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        record_notices(&resources, user_id, tenant_id).await,
        vec![(json!("5k"), json!("22:30"))],
        "one notice: the 5 km in 22:30"
    );

    // A later sync listing the same run finds it scanned: no second fetch.
    assert!(repo
        .is_activity_scanned(user_id, tenant_id, "strava", &RUN_ID.to_string())
        .await
        .unwrap());
    let best = repo.personal_bests(user_id, tenant_id).await.unwrap();
    assert_eq!(
        best[0].activity_id,
        RUN_ID.to_string(),
        "the new run holds the 5 km"
    );
}

/// A run deleted on Strava goes from every key Strava's runs are read under:
/// the session's copy of it, read under the same id, stops being served too,
/// and with the run's last copy gone its personal best goes. A session row
/// another service recorded under that id is not Strava's run and stays.
#[tokio::test]
#[serial]
async fn delete_aspect_erases_the_sessions_copy_of_the_run_and_its_best() {
    let (api_base, _mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    let repos = &resources.common.repos;
    let run = |id: &str, key: &str, source: &str| {
        ActivityBuilder::new(
            id,
            "Tempo",
            SportType::Run,
            Timestamp::now() - Elapsed::hours(5),
            1_500,
            key,
        )
        .distance_meters(5_000.0)
        .source(source)
        .build()
    };
    for key in ["strava", "sciotte"] {
        repos
            .activity_cache
            .upsert_activities(user_id, &tenant_id, key, &[run("9001", key, "strava")])
            .await
            .unwrap();
    }
    // Another service's run the bare session stamp carries, under an id of
    // its own that a Strava delete must not reach.
    repos
        .activity_cache
        .upsert_activities(
            user_id,
            &tenant_id,
            "sciotte",
            &[run("9002", "sciotte", "garmin")],
        )
        .await
        .unwrap();
    repos
        .personal_bests
        .record_personal_best(
            user_id,
            tenant_id,
            &PersonalBest {
                distance: "5k".to_owned(),
                elapsed_seconds: 1_500.0,
                provider: "strava".to_owned(),
                activity_id: "9001".to_owned(),
                achieved_at: Timestamp::now() - Elapsed::hours(5),
            },
        )
        .await
        .unwrap();

    let status = post_event(
        &resources,
        &strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bug: the delete event was refused");

    for key in ["strava", "sciotte"] {
        assert!(
            repos
                .activity_cache
                .get_cached_activity(user_id, &tenant_id, key, "9001")
                .await
                .unwrap()
                .is_none(),
            "bug: the deleted run is still served under {key}"
        );
    }
    assert!(
        !repos
            .personal_bests
            .personal_bests(user_id, tenant_id)
            .await
            .unwrap()
            .iter()
            .any(|best| best.activity_id == "9001"),
        "bug: the deleted run's personal best is still served"
    );
    assert!(
        repos
            .activity_cache
            .get_cached_activity(user_id, &tenant_id, "sciotte", "9002")
            .await
            .unwrap()
            .is_some(),
        "bug: a Strava delete erased another service's session row"
    );
}

/// Run `statement` on the test database itself.
async fn on_database(resources: &ServerContext, statement: &'static str) {
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(statement).execute(db.pool()).await.unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(statement).execute(db.pool()).await.unwrap();
        }
    }
}

/// A delete whose erasure fails is answered 503, never 200: Strava pushes an
/// event again only when it is not answered 200, and the erasure takes the
/// cached row with its best in one transaction, so the run is still served
/// whole for the redelivery, which erases it.
#[tokio::test]
#[serial]
async fn a_delete_that_cannot_be_erased_is_refused_so_strava_pushes_it_again() {
    let (api_base, _mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    let repos = &resources.common.repos;
    let run = ActivityBuilder::new(
        "9001",
        "Tempo",
        SportType::Run,
        Timestamp::now() - Elapsed::hours(5),
        1_500,
        "strava",
    )
    .distance_meters(5_000.0)
    .build();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant_id, "strava", slice::from_ref(&run))
        .await
        .unwrap();
    repos
        .personal_bests
        .record_personal_best(
            user_id,
            tenant_id,
            &PersonalBest {
                distance: "5k".to_owned(),
                elapsed_seconds: 1_500.0,
                provider: "strava".to_owned(),
                activity_id: "9001".to_owned(),
                achieved_at: Timestamp::now() - Elapsed::hours(5),
            },
        )
        .await
        .unwrap();
    let served = move || async move {
        let cached = repos
            .activity_cache
            .get_cached_activity(user_id, &tenant_id, "strava", "9001")
            .await
            .unwrap()
            .is_some();
        let best = repos
            .personal_bests
            .personal_bests(user_id, tenant_id)
            .await
            .unwrap()
            .iter()
            .any(|best| best.activity_id == "9001");
        (cached, best)
    };
    let delete = strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds());

    // The erasure's transaction reaches route_summaries after the cached
    // row's delete: renamed away, that statement fails, as a store failure
    // would.
    on_database(
        &resources,
        "ALTER TABLE route_summaries RENAME TO route_summaries_held",
    )
    .await;
    let refused = post_event(&resources, &delete).await;
    on_database(
        &resources,
        "ALTER TABLE route_summaries_held RENAME TO route_summaries",
    )
    .await;
    assert_eq!(
        refused,
        StatusCode::SERVICE_UNAVAILABLE,
        "bug: a delete that could not be erased was answered as done, so Strava never pushes it again"
    );
    assert_eq!(
        served().await,
        (true, true),
        "bug: the failed erasure left the run's row gone or its best stripped"
    );

    let redelivered = post_event(&resources, &delete).await;
    assert_eq!(
        redelivered,
        StatusCode::OK,
        "bug: the redelivered delete was refused"
    );
    assert_eq!(
        served().await,
        (false, false),
        "bug: the redelivered delete left the run or its best served"
    );
}

/// Cache a Strava run as `9001` under the grant's key, with the 5 km best it
/// set.
async fn seed_run_with_best(resources: &Arc<ServerContext>, user_id: Uuid, tenant_id: TenantId) {
    let repos = &resources.common.repos;
    let run = ActivityBuilder::new(
        "9001",
        "Tempo",
        SportType::Run,
        Timestamp::now() - Elapsed::hours(5),
        1_500,
        "strava",
    )
    .distance_meters(5_000.0)
    .build();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant_id, "strava", slice::from_ref(&run))
        .await
        .unwrap();
    repos
        .personal_bests
        .record_personal_best(
            user_id,
            tenant_id,
            &PersonalBest {
                distance: "5k".to_owned(),
                elapsed_seconds: 1_500.0,
                provider: "strava".to_owned(),
                activity_id: "9001".to_owned(),
                achieved_at: Timestamp::now() - Elapsed::hours(5),
            },
        )
        .await
        .unwrap();
}

/// Whether the run `9001` is still cached under the grant's key, counted
/// without decoding the row, and whether its best is still served.
async fn run_served(resources: &ServerContext, user_id: Uuid, tenant_id: TenantId) -> (bool, bool) {
    const ROWS: &str = "SELECT COUNT(*) FROM cached_activities \
         WHERE user_id = $1 AND tenant_id = $2 AND provider = 'strava' AND activity_id = '9001'";
    let rows: i64 = match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query_scalar(ROWS)
            .bind(user_id.to_string())
            .bind(tenant_id.to_string())
            .fetch_one(db.pool())
            .await
            .unwrap(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(ROWS)
            .bind(user_id.to_string())
            .bind(tenant_id.to_string())
            .fetch_one(db.pool())
            .await
            .unwrap(),
    };
    let best = resources
        .common
        .repos
        .personal_bests
        .personal_bests(user_id, tenant_id)
        .await
        .unwrap()
        .iter()
        .any(|best| best.activity_id == "9001");
    (rows > 0, best)
}

/// A provider's deletion never needs the row it deletes to decode: a cached
/// row whose stored JSON no longer reads as an activity is erased with its
/// best, and the delete answered 200, never refused until Strava gives up
/// with the row still served.
#[tokio::test]
#[serial]
async fn a_delete_whose_cached_row_no_longer_decodes_is_erased_all_the_same() {
    let (api_base, _mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    seed_run_with_best(&resources, user_id, tenant_id).await;
    on_database(
        &resources,
        "UPDATE cached_activities SET data_json = '[]', detail_json = NULL \
         WHERE provider = 'strava' AND activity_id = '9001'",
    )
    .await;
    assert!(
        resources
            .common
            .repos
            .activity_cache
            .get_cached_activity(user_id, &tenant_id, "strava", "9001")
            .await
            .is_err(),
        "premise: the cached row no longer decodes"
    );
    assert_eq!(
        run_served(&resources, user_id, tenant_id).await,
        (true, true),
        "premise: the run and its best are served"
    );

    let status = post_event(
        &resources,
        &strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds()),
    )
    .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a delete whose cached row no longer decodes was refused"
    );
    assert_eq!(
        run_served(&resources, user_id, tenant_id).await,
        (false, false),
        "bug: the deleted run's undecodable row or its best is still served"
    );
}

/// A delete whose owner cannot be looked up (the store failed) is answered
/// 503, so Strava pushes it again, never 200 as though it named nobody; the
/// redelivery finds the owner and erases the run. A delete that genuinely
/// names no owner here is answered 200.
#[tokio::test]
#[serial]
async fn a_delete_whose_owner_cannot_be_looked_up_is_refused_so_strava_pushes_it_again() {
    let (api_base, _mock) = mock_strava().await;
    let resources = context_pointed_at(&api_base).await;
    let (user_id, tenant_id) = seed_linked_athlete(&resources).await;
    seed_run_with_best(&resources, user_id, tenant_id).await;
    let delete = strava_event("delete", OWNER_ID, Timestamp::now().epoch_seconds());

    // The owner lookup reads the provider-account tombstones first: renamed
    // away, that read fails, as a store failure would.
    on_database(
        &resources,
        "ALTER TABLE import_tombstones RENAME TO import_tombstones_held",
    )
    .await;
    let refused = post_event(&resources, &delete).await;
    on_database(
        &resources,
        "ALTER TABLE import_tombstones_held RENAME TO import_tombstones",
    )
    .await;
    assert_eq!(
        refused,
        StatusCode::SERVICE_UNAVAILABLE,
        "bug: a delete whose owner could not be looked up was answered as done, so Strava never pushes it again"
    );
    assert_eq!(
        run_served(&resources, user_id, tenant_id).await,
        (true, true),
        "premise: nothing was erased while the owner could not be found"
    );

    assert_eq!(
        post_event(&resources, &delete).await,
        StatusCode::OK,
        "bug: the redelivered delete was refused"
    );
    assert_eq!(
        run_served(&resources, user_id, tenant_id).await,
        (false, false),
        "bug: the redelivered delete left the run or its best served"
    );

    assert_eq!(
        post_event(
            &resources,
            &strava_event("delete", OWNER_ID + 1, Timestamp::now().epoch_seconds()),
        )
        .await,
        StatusCode::OK,
        "bug: a delete naming no owner here was refused"
    );
}
