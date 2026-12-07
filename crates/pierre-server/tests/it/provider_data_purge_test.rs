// ABOUTME: carnet#539/#725 — a disconnect deletes every row the provider contributed for that user in that tenant
// ABOUTME: The termination purge spans tenants; every purge leaves an attestation row; the retention sweep expires old wellness

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! WHOOP's API Terms (effective 2026-10-06) owe an athlete who revokes
//! access the deletion of their WHOOP data, and owe WHOOP the deletion of
//! every copy on termination (§7). The disconnect chokepoint used to delete
//! only cached activities, best-effort; sleep, recovery, body metrics and
//! time-series points outlived it.
//!
//! Every test seeds the same world: one row in each provider-keyed table (two
//! time-series points) for the athlete's WHOOP under their own tenant, and the
//! same WHOOP rows for a teammate in that tenant, for a stranger in another
//! tenant, and for the athlete in a second tenant of theirs, plus the
//! athlete's Garmin rows beside their WHOOP ones. A purge must take exactly
//! its scope, so each count below moves if a statement loses its user, tenant
//! or provider filter.
//
// This `//!` must precede the crate-level `#![cfg]`: when a feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so
// without a surviving crate doc the command-line `-D warnings` trips
// `missing_docs`.
#![cfg(all(feature = "health-sync", feature = "provider-whoop"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_core::transport::TransportPolicy;
use secrecy::SecretString;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::body::to_bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Extension;
use dravr_enforme::traits::timeseries_store::TimeSeriesPointStore;
use dravr_equilibre_sync::ContinuousMetricBatch;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_contremaitre::cageux_config::CageuxConfigRegistry;
use pierre_contremaitre::harness_config_registry::HarnessConfigRegistry;
use pierre_contremaitre::persona_contracts::PersonaContractRegistry;
use pierre_contremaitre::{
    EvidenceRegistry, PromptRegistry, ToolDescriptionRegistry, TrainingCatalogueRegistry,
};
use pierre_core::admin::models::{
    AdminAction, AdminPermission, AdminPermissions, CreateAdminTokenRequest, ValidatedAdminToken,
};
use pierre_core::constants::provider_capture::BASELINE_CAPTURE_VERSION;
use pierre_core::errors::ErrorCode;
use pierre_core::models::{
    ActivityBuilder, CachedRowKey, ConnectionType, DataSource, DeviceType, SportType,
    StoredHealthMetrics, StoredRecoveryMetrics, StoredSleepSession, Tenant, TenantId,
    TimeSeriesData, User, UserOAuthToken, UserStatus,
};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::{
    ActivityBackfillJobRow, ActivityFetchFailure, ActivityFetchFailureRecord, ActivityStreamsWrite,
    AthletePlace, BackfillCoverage, BackfillJobClaim, BackfillJobKind, BackfillJobState,
    HistoryWalkRowState, JobLease, JobProgress, JobProgressStep, PersonalBest, PersonalBestSeed,
    PlaceNameSource, PlaceRun, ProviderDataPurge, PurgeReason, PurgedHistoryWalk, ReopenFrom,
    StoredRouteTrack, StreamOrigin, SyncCursorRow, WalkHandOff, STREAMS_FORMAT_VERSION,
};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::constants::system_config::STARTER_MONTHLY_LIMIT;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_admin::handlers::provider_data::{
    handle_list_provider_data_purges, handle_purge_provider_data,
};
use pierre_routes_admin::{AdminApiContext, AdminApiContextInit};
use pierre_routes_auth::OAuthService;
use pierre_services::health_sync::PierreSyncStorage;
use pierre_services::provider_revocation::DisconnectReason;
use pierre_test_support::db::create_test_db;
use pierre_tool_runtime::guardian::GuardianConfigRegistry;
use serde_json::Value;
use tokio::time::sleep;
use uuid::Uuid;

use crate::common::create_test_server_resources;
use pierre_database::repositories::WellnessWriteMode;

/// The time-series type the seeded points belong to.
const HEART_RATE_SERIES: u32 = 1;

/// Points one seeded scope holds in `data_point_series`.
const SEEDED_POINTS: u64 = 2;

/// Tables one seeded scope holds exactly one row in. `activity_backfill_jobs`
/// is apart: it is unique per `(user, provider)` across tenants, so an
/// athlete holds at most one WHOOP job wherever they are.
const ONE_ROW_TABLES: [&str; 17] = [
    "sleep_sessions",
    "recovery_metrics",
    "health_snapshots",
    "daily_activity",
    "data_sources",
    "route_summaries",
    "cached_activities",
    "activity_route_tracks",
    "activity_streams",
    "activity_conversations",
    "personal_best_efforts",
    "best_effort_scans",
    "personal_best_seeds",
    "sync_state",
    "activity_fetch_freshness",
    "activity_fetch_failures",
    "activity_backfill_coverage",
];

fn night_start() -> Timestamp {
    Timestamp::parse_from_rfc3339("2026-09-20T22:00:00Z").unwrap()
}

fn morning() -> CivilDate {
    CivilDate::from_ymd(2026, 9, 21).unwrap()
}

/// Every scope the tests seed, each a `(user, tenant)`.
struct World {
    resources: Arc<ServerContext>,
    /// The athlete who disconnects WHOOP, in their own tenant.
    athlete: (Uuid, TenantId),
    /// A teammate with WHOOP in the athlete's tenant.
    teammate: (Uuid, TenantId),
    /// A stranger with WHOOP in another tenant.
    stranger: (Uuid, TenantId),
    /// The athlete again, with WHOOP in a second tenant of theirs.
    athlete_elsewhere: (Uuid, TenantId),
    /// The athlete's WHOOP and Garmin data sources in their own tenant.
    whoop_ds: String,
    garmin_ds: String,
}

impl World {
    fn repos(&self) -> &Arc<RepositoryRegistry> {
        &self.resources.common.repos
    }
}

async fn world() -> World {
    let resources = create_test_server_resources().await.unwrap();
    let repos = resources.common.repos.clone();
    let db = resources.agent.database.clone();

    let athlete = seed_user(&repos, "athlete").await;
    let (teammate_id, _) = seed_user(&repos, "teammate").await;
    let teammate = (teammate_id, athlete.1);
    let stranger = seed_user(&repos, "stranger").await;
    let athlete_elsewhere = (athlete.0, seed_tenant(&repos, athlete.0, "second").await);

    let whoop_ds = seed_provider_rows(&repos, &db, athlete, "whoop", true).await;
    let garmin_ds = seed_provider_rows(&repos, &db, athlete, "garmin", true).await;
    seed_provider_rows(&repos, &db, teammate, "whoop", true).await;
    seed_provider_rows(&repos, &db, stranger, "whoop", true).await;
    seed_provider_rows(&repos, &db, athlete_elsewhere, "whoop", false).await;

    World {
        resources,
        athlete,
        teammate,
        stranger,
        athlete_elsewhere,
        whoop_ds,
        garmin_ds,
    }
}

/// Two heart-rate samples, the set every seeded activity carries.
fn two_samples() -> TimeSeriesData {
    TimeSeriesData {
        timestamps: vec![0, 1],
        heart_rate: Some(vec![Some(140), Some(141)]),
        power: None,
        cadence: None,
        speed: None,
        altitude: None,
        temperature: None,
        gps_coordinates: None,
        distance: None,
        grade_smooth: None,
        moving: None,
    }
}

/// One user and a tenant they own.
async fn seed_user(repos: &RepositoryRegistry, label: &str) -> (Uuid, TenantId) {
    let mut user = User::new(
        format!("{label}-{}@example.com", Uuid::new_v4()),
        "hash".to_owned(),
        Some(label.to_owned()),
    );
    user.user_status = UserStatus::Active;
    let user_id = user.id;
    repos.users.create(&user).await.unwrap();
    (user_id, seed_tenant(repos, user_id, label).await)
}

/// A tenant owned by `owner`.
async fn seed_tenant(repos: &RepositoryRegistry, owner: Uuid, label: &str) -> TenantId {
    let tenant_id = TenantId::generate();
    repos
        .tenants
        .create(&Tenant {
            id: tenant_id,
            name: format!("{label} tenant"),
            slug: format!("{label}-{tenant_id}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: owner,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    tenant_id
}

/// The route the Home page read for one seeded activity, and the samples
/// its provider pushed for it.
async fn seed_run_reads(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: Uuid,
    provider: &str,
    activity_id: &str,
) {
    repos
        .activity_route_tracks
        .upsert_route_track(
            &tenant,
            user_id,
            provider,
            activity_id,
            &StoredRouteTrack::Unavailable {
                source: "streams".to_owned(),
                reason: "no_gps".to_owned(),
                expires_at: None,
            },
        )
        .await
        .unwrap();
    repos
        .activity_streams
        .upsert_activity_streams(&ActivityStreamsWrite {
            tenant_id: &tenant,
            user_id,
            provider,
            activity_id,
            origin: StreamOrigin::Push,
            source_ref: None,
            streams: &two_samples(),
            synced_at: Timestamp::now(),
        })
        .await
        .unwrap();
}

/// One row in every table `provider` writes to for the scope, two in
/// `data_point_series`, through the writers production uses; the backfill
/// job only when `with_job`. Returns the provider's data source id.
async fn seed_provider_rows(
    repos: &Arc<RepositoryRegistry>,
    db: &Database,
    (user_id, tenant): (Uuid, TenantId),
    provider: &str,
    with_job: bool,
) -> String {
    let now = Timestamp::now();
    let ds = repos
        .data_sources
        .upsert_data_source(
            &tenant,
            &DataSource {
                id: String::new(),
                user_id: user_id.to_string(),
                provider: provider.to_owned(),
                device_model: None,
                software_version: None,
                source: None,
                device_type: DeviceType::Band,
                original_source_name: None,
            },
        )
        .await
        .unwrap();

    let written = PierreSyncStorage::new(repos)
        .store_continuous_metrics(
            &ds,
            &[ContinuousMetricBatch {
                series_type_id: HEART_RATE_SERIES,
                points: vec![
                    (night_start() + Elapsed::hours(1), 52.0),
                    (night_start() + Elapsed::hours(2), 49.0),
                ],
            }],
        )
        .await
        .unwrap();
    assert_eq!(written, SEEDED_POINTS);
    seed_sql_only_rows(db, (user_id, tenant), provider, &ds).await;

    repos
        .sleep
        .upsert_sleep_session(
            &tenant,
            &StoredSleepSession {
                id: format!("{provider}-sleep-{}", Uuid::new_v4()),
                user_id: user_id.to_string(),
                data_source_id: ds.clone(),
                is_nap: false,
                start_datetime: night_start(),
                end_datetime: night_start() + Elapsed::hours(8),
                total_sleep_seconds: Some(25_200),
                deep_sleep_seconds: Some(5_400),
                light_sleep_seconds: None,
                rem_sleep_seconds: None,
                awake_seconds: Some(1_800),
                sleep_efficiency: Some(93.75),
                avg_heart_rate: None,
                min_heart_rate: Some(46),
                avg_hrv: Some(71.0),
                sleep_score: None,
                avg_spo2: None,
                stages: Vec::new(),
                source_name: provider.to_owned(),
            },
            Timestamp::now(),
        )
        .await
        .unwrap();
    repos
        .recovery
        .upsert_recovery_metrics(
            &tenant,
            &StoredRecoveryMetrics {
                id: format!("{provider}-day-{}", Uuid::new_v4()),
                user_id: user_id.to_string(),
                data_source_id: ds.clone(),
                date: morning(),
                recovery_score: None,
                readiness_score: None,
                hrv_ms: Some(61.5),
                hrv_rmssd: Some(61.5),
                resting_heart_rate: Some(52),
                stress_score: None,
                body_battery: None,
                spo2: None,
                respiratory_rate: None,
                skin_temp_deviation: None,
                daily_strain: None,
                athlete_note: None,
                source_name: provider.to_owned(),
                recorded_at: now,
            },
            WellnessWriteMode::FullDay,
            Timestamp::now(),
        )
        .await
        .unwrap();
    repos
        .health_snapshots
        .upsert_health_snapshot(
            &tenant,
            &StoredHealthMetrics {
                id: String::new(),
                user_id: user_id.to_string(),
                data_source_id: ds.clone(),
                date: morning(),
                weight_kg: Some(71.4),
                body_fat_pct: None,
                muscle_mass_kg: None,
                bmi: None,
                bone_mass_kg: None,
                water_pct: None,
                systolic_bp: None,
                diastolic_bp: None,
                blood_glucose: None,
                vo2_max: None,
                source_name: provider.to_owned(),
                recorded_at: now,
            },
            WellnessWriteMode::FullDay,
            Timestamp::now(),
        )
        .await
        .unwrap();

    seed_run_rows(repos, (user_id, tenant), provider, now).await;
    repos
        .sync_cursors
        .upsert_sync_cursor(&SyncCursorRow {
            id: format!("{user_id}:{tenant}:{provider}:sleep"),
            user_id: user_id.to_string(),
            tenant_id: tenant.to_string(),
            provider: provider.to_owned(),
            data_type: "sleep".to_owned(),
            cursor_value: Some("next-page".to_owned()),
            last_sync_at: Some(now),
            last_sync_status: "completed".to_owned(),
            records_synced: 1,
            error_message: None,
            retry_count: 0,
            next_retry_at: None,
        })
        .await
        .unwrap();
    repos
        .activity_cache
        .record_activity_fetch(user_id, &tenant, provider, now)
        .await
        .unwrap();
    repos
        .activity_cache
        .record_activity_fetch_failure(
            user_id,
            &tenant,
            provider,
            &ActivityFetchFailureRecord {
                failed_at: now,
                failure: ActivityFetchFailure::FetchError,
                consecutive: 1,
                streak: 1,
                streak_started_at: now,
            },
        )
        .await
        .unwrap();
    repos
        .activity_cache
        .upsert_backfill_coverage(
            user_id,
            &tenant,
            provider,
            BackfillCoverage {
                oldest_reached_ts: 1_700_000_000,
                hit_feed_end: false,
                capture_version: BASELINE_CAPTURE_VERSION,
            },
        )
        .await
        .unwrap();
    if with_job {
        let recorded = repos
            .activity_backfill_jobs
            .record_backfill_job(&ActivityBackfillJobRow {
                id: Uuid::new_v4().to_string(),
                tenant_id: tenant,
                user_id,
                provider: provider.to_owned(),
                after_ts: Some(1_700_000_000),
                before_ts: None,
                fetch_limit: Some(500),
                conversation_id: None,
                created_at_ms: now.epoch_millis(),
                leased_until_ms: 0,
                attempts: 0,
                lease_token: Some(Uuid::new_v4().to_string()),
                kind: BackfillJobKind::Backfill,
                progress: JobProgress::default(),
                turn_id: None,
                asked_message_id: None,
                walk_backend: None,
                walk_sport: None,
            })
            .await
            .unwrap();
        assert!(recorded, "the {provider} backfill job is recorded");
    }
    ds
}

/// The run `provider` recorded for the scope and every row kept beside it:
/// its cached row, the route and samples read for it, its route summary, the
/// thread its view opened, its best-effort scan and personal best, and the
/// walk of the provider's history for bests.
async fn seed_run_rows(
    repos: &Arc<RepositoryRegistry>,
    (user_id, tenant): (Uuid, TenantId),
    provider: &str,
    now: Timestamp,
) {
    let run_id = format!("{provider}-run-{user_id}-{tenant}");
    let run = ActivityBuilder::new(
        run_id.clone(),
        format!("{provider} run"),
        SportType::Run,
        night_start() + Elapsed::hours(13),
        3_600,
        provider.to_owned(),
    )
    .distance_meters(10_000.0)
    .build();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant, provider, &[run])
        .await
        .unwrap();
    // The route the Home page read for that run and the samples the provider
    // pushed for it, filed under the same key.
    seed_run_reads(repos, tenant, user_id, provider, &run_id).await;
    // The terrain the run's route was read into, which keeps no provider
    // column: the run's id alone names it.
    repos
        .route_summaries
        .upsert_route_summary(tenant, user_id, &run_id, "gpx-hash", "{}", "[]")
        .await
        .unwrap();
    // The thread the run's view opened, linked under the same key. The
    // conversation is the athlete's and outlives the purge; the link does not.
    let thread = repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant,
            &format!("{provider} run"),
            "gemini-2.0-flash",
            None,
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(repos
        .activity_conversations
        .link_activity_conversation(
            &tenant,
            user_id,
            provider,
            &run_id,
            &thread,
            TransportPolicy::AnyTransport
        )
        .await
        .unwrap());
    // The run was measured for best efforts and holds a personal best. Bests
    // are one per distance whichever provider set them, so each provider's
    // run holds its own distance and neither replaces the other's row.
    repos
        .personal_bests
        .record_activity_scan(user_id, tenant, provider, &run_id, now)
        .await
        .unwrap();
    let distance = if provider == "whoop" { "5k" } else { "10k" };
    let stored = repos
        .personal_bests
        .record_personal_best(
            user_id,
            tenant,
            &PersonalBest {
                distance: distance.to_owned(),
                elapsed_seconds: 1_500.0,
                provider: provider.to_owned(),
                activity_id: run_id.clone(),
                achieved_at: night_start() + Elapsed::hours(13),
            },
        )
        .await
        .unwrap();
    assert!(stored, "the {provider} run's best is stored");
    // The walk of the provider's history for those bests is under way.
    repos
        .personal_bests
        .save_personal_best_seed(
            user_id,
            tenant,
            provider,
            &PersonalBestSeed {
                cursor_before: Some((night_start() + Elapsed::hours(13)).epoch_seconds()),
                completed_at: None,
            },
        )
        .await
        .unwrap();
}

/// The rows the fixture writes in SQL: a day of steps and energy.
async fn seed_sql_only_rows(
    db: &Database,
    scope: (Uuid, TenantId),
    provider: &str,
    data_source_id: &str,
) {
    seed_daily_activity_row(db, scope, provider, data_source_id).await;
}

/// One day of steps and energy in `daily_activity`, which no repository
/// writes yet (its writer arrives with the export and push mapping), so the
/// fixture writes it in SQL, synced now like every other seeded copy.
async fn seed_daily_activity_row(
    db: &Database,
    (user_id, tenant): (Uuid, TenantId),
    provider: &str,
    data_source_id: &str,
) {
    const SQL: &str = "INSERT INTO daily_activity \
         (id, user_id, tenant_id, provider, data_source_id, synced_at, date, steps, \
          active_kcal, total_kcal, intensity_minutes) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, 9500, 640.0, 2410.0, 38)";
    let (id, user, tenant) = (
        Uuid::new_v4().to_string(),
        user_id.to_string(),
        tenant.to_string(),
    );
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query(SQL)
                .bind(id)
                .bind(user)
                .bind(tenant)
                .bind(provider)
                .bind(data_source_id)
                .bind(Timestamp::now())
                .bind(morning())
                .execute(sqlite.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(postgres) => {
            sqlx::query(SQL)
                .bind(id)
                .bind(user)
                .bind(tenant)
                .bind(provider)
                .bind(data_source_id)
                .bind(Timestamp::now())
                .bind(morning())
                .execute(postgres.pool())
                .await
                .unwrap();
        }
    }
}

/// One `activity_streams` row of an origin other than `push`, written in SQL
/// so that the fixture can file it under the provider being purged and
/// write `archive`, which no repository writes yet (the column admits it,
/// `StreamOrigin` does not name it). It is older than any cache cap, so a
/// cache expiry would reach it were it a pushed row.
async fn seed_unpushed_streams(
    db: &Database,
    tenant: &TenantId,
    user: Uuid,
    origin: &str,
    activity_id: &str,
) {
    let json = serde_json::to_string(&two_samples()).unwrap();
    let synced_at = Timestamp::now() - Elapsed::days(30);
    let sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query(
                "INSERT INTO activity_streams (tenant_id, user_id, provider, activity_id, \
                 origin, source_ref, format_version, streams_json, synced_at) \
                 VALUES ($1, $2, 'whoop', $3, $4, $5, $6, $7, $8)",
            )
            .bind(tenant.to_string())
            .bind(user.to_string())
            .bind(activity_id)
            .bind(origin)
            .bind(sha)
            .bind(STREAMS_FORMAT_VERSION)
            .bind(&json)
            .bind(synced_at)
            .execute(sqlite.pool())
            .await
            .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(postgres) => {
            sqlx::query(
                "INSERT INTO activity_streams (tenant_id, user_id, provider, activity_id, \
                 origin, source_ref, format_version, streams_json, synced_at) \
                 VALUES ($1, $2::uuid, 'whoop', $3, $4, $5, $6, $7, $8)",
            )
            .bind(tenant.to_string())
            .bind(user.to_string())
            .bind(activity_id)
            .bind(origin)
            .bind(sha)
            .bind(STREAMS_FORMAT_VERSION)
            .bind(&json)
            .bind(synced_at)
            .execute(postgres.pool())
            .await
            .unwrap();
        }
    }
}

/// Assert a purge removed `scopes` seeded scopes' worth of rows, `jobs` of
/// them holding a backfill job.
fn assert_removed(purge: &ProviderDataPurge, scopes: u64, jobs: u64) {
    for table in ONE_ROW_TABLES {
        assert_eq!(
            purge.removed_from(table),
            scopes,
            "{table}: {:?}",
            purge.rows_removed
        );
    }
    assert_eq!(
        purge.removed_from("data_point_series"),
        scopes * SEEDED_POINTS,
        "{:?}",
        purge.rows_removed
    );
    assert_eq!(
        purge.removed_from("activity_backfill_jobs"),
        jobs,
        "{:?}",
        purge.rows_removed
    );
    let one_row_tables = u64::try_from(ONE_ROW_TABLES.len()).unwrap();
    assert_eq!(
        purge.total(),
        scopes * (one_row_tables + SEEDED_POINTS) + jobs
    );
}

/// Sources of the sleep rows a scope reads back, sorted.
async fn sleep_sources(world: &World, (user_id, tenant): (Uuid, TenantId)) -> Vec<String> {
    let mut sources: Vec<String> = world
        .repos()
        .sleep
        .get_sleep_sessions(
            user_id,
            &tenant,
            night_start() - Elapsed::days(1),
            night_start() + Elapsed::days(1),
        )
        .await
        .unwrap()
        .into_iter()
        .map(|night| night.source_name)
        .collect();
    sources.sort();
    sources
}

#[tokio::test]
async fn a_users_provider_purge_takes_exactly_their_rows_in_that_tenant() {
    let world = world().await;
    let repos = world.repos();
    let (athlete, tenant) = world.athlete;

    let purge = repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "whoop", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    assert_removed(&purge, 1, 1);

    let again = repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "whoop", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    assert_eq!(again.total(), 0, "nothing of that scope is left to purge");

    // What survived is the teammate's, the stranger's and the athlete's other
    // tenant's WHOOP rows — the athlete's second tenant holds no job — and
    // every one of the athlete's Garmin rows.
    let whoop_left = repos
        .provider_data
        .purge_provider_data("whoop")
        .await
        .unwrap();
    assert_removed(&whoop_left, 3, 2);
    let garmin_left = repos
        .provider_data
        .purge_provider_data("garmin")
        .await
        .unwrap();
    assert_removed(&garmin_left, 1, 1);
}

/// A place the athlete's clustering keeps, at the start of their `provider` run.
fn seeded_place(id: &str, name: (&str, PlaceNameSource)) -> AthletePlace {
    AthletePlace {
        id: id.to_owned(),
        centroid_lat: 45.5,
        centroid_lon: -73.6,
        radius_m: 300.0,
        activity_count: 1,
        name: Some(name.0.to_owned()),
        name_source: Some(name.1),
        version: 1,
        computed_at: Timestamp::now(),
        created_at: Timestamp::now(),
    }
}

/// A provider purge deletes the provider's rows, never the athlete's places:
/// a place is an aggregate over every provider's starts, which the places
/// worker recomputes from what remains (carnet#1484, slice 6). The purged
/// rows' `place_id` goes with the rows.
#[tokio::test]
async fn a_provider_purge_keeps_the_athletes_places_for_their_recompute() {
    let world = world().await;
    let repos = world.repos();
    let (athlete, tenant) = world.athlete;
    let row = |provider: &str| CachedRowKey {
        provider: provider.to_owned(),
        activity_id: format!("{provider}-run-{athlete}-{tenant}"),
    };
    let places = &repos.athlete_places;
    let stamp = places.cached_rows_stamp(&tenant, athlete).await.unwrap();
    places
        .replace_clustering(
            &tenant,
            athlete,
            &[seeded_place("p-city", ("Montréal", PlaceNameSource::City))],
            &[(row("garmin"), Some("p-city".to_owned()))],
            &PlaceRun {
                rows_seen: stamp.rows,
                newest_synced_at: stamp.newest_synced_at,
                version: 1,
                computed_at: Timestamp::now(),
                home_declared_at_seen: None,
                newest_track_at_seen: stamp.newest_track_at,
            },
        )
        .await
        .unwrap();
    places
        .create_athlete_place(
            &tenant,
            athlete,
            &seeded_place("p-named", ("Gai-Luron", PlaceNameSource::Athlete)),
            &row("whoop"),
        )
        .await
        .unwrap();

    repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "whoop", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();

    let mut kept: Vec<String> = places
        .list(&tenant, athlete)
        .await
        .unwrap()
        .into_iter()
        .map(|place| place.id)
        .collect();
    kept.sort();
    assert_eq!(
        kept,
        ["p-city", "p-named"],
        "bug: a provider purge deleted the athlete's places instead of leaving them to a recompute"
    );
    let due = places
        .due_users(100, 1, Timestamp::now())
        .await
        .unwrap()
        .contains(&(tenant, athlete));
    assert!(
        due,
        "bug: after a purge took rows, the athlete's places are not due a recompute"
    );
}

/// The tables of [`ONE_ROW_TABLES`] the health sync writes for a scope; a
/// wellness purge takes these, with the scope's `data_point_series` points,
/// and nothing else.
const WELLNESS_TABLES: [&str; 6] = [
    "sleep_sessions",
    "recovery_metrics",
    "health_snapshots",
    "daily_activity",
    "data_sources",
    "sync_state",
];

/// A member who withdraws a coach link's wellness consent keeps the link and
/// the workouts it reads: the wellness purge deletes everything the health
/// sync wrote for the provider in that one scope (the points, the sleep, recovery and health rows, the data source they
/// reference and the sync's cursor) and records it; every activity row and
/// the sync state describing it, every other provider's rows and every other
/// scope's rows stay.
#[tokio::test]
async fn a_wellness_purge_takes_only_that_scopes_wellness() {
    let world = world().await;
    let repos = world.repos();
    let (athlete, tenant) = world.athlete;

    let purge = repos
        .provider_data
        .purge_user_provider_wellness(
            athlete,
            &tenant,
            "whoop",
            PurgeReason::WellnessConsentWithdrawn,
        )
        .await
        .unwrap();
    for table in WELLNESS_TABLES {
        assert_eq!(
            purge.removed_from(table),
            1,
            "{table}: {:?}",
            purge.rows_removed
        );
    }
    assert_eq!(
        purge.removed_from("data_point_series"),
        SEEDED_POINTS,
        "{:?}",
        purge.rows_removed
    );
    let wellness_rows = u64::try_from(WELLNESS_TABLES.len()).unwrap() + SEEDED_POINTS;
    assert_eq!(
        purge.total(),
        wellness_rows,
        "nothing else: {:?}",
        purge.rows_removed
    );
    assert_eq!(sleep_sources(&world, world.athlete).await, ["garmin"]);
    assert_eq!(sleep_sources(&world, world.teammate).await, ["whoop"]);
    assert_eq!(
        sleep_sources(&world, world.athlete_elsewhere).await,
        ["whoop"]
    );
    let window = (night_start(), night_start() + Elapsed::days(1));
    let cached = repos
        .activity_cache
        .get_cached_activities(athlete, &tenant, Some("whoop"), window.0, window.1, 10)
        .await
        .unwrap();
    assert_eq!(cached.len(), 1, "the provider's workouts stay");

    let recorded = repos
        .provider_data
        .list_provider_data_purges("whoop", 10)
        .await
        .unwrap();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].reason, "wellness_consent_withdrawn");
    assert_eq!(recorded[0].user_id, Some(athlete.to_string()));
    assert_eq!(recorded[0].tenant_id, Some(tenant.to_string()));
    assert_eq!(
        u64::try_from(recorded[0].rows_removed).unwrap(),
        wellness_rows
    );

    // What the scope still holds is its activity side, whole: the full purge
    // finds every activity row and the sync state describing it, and no
    // wellness.
    let rest = repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "whoop", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    for table in ONE_ROW_TABLES {
        let expected = u64::from(!WELLNESS_TABLES.contains(&table));
        assert_eq!(
            rest.removed_from(table),
            expected,
            "{table}: {:?}",
            rest.rows_removed
        );
    }
    assert_eq!(rest.removed_from("data_point_series"), 0);
    assert_eq!(rest.removed_from("activity_backfill_jobs"), 1);
    let activity_rows = u64::try_from(ONE_ROW_TABLES.len() - WELLNESS_TABLES.len()).unwrap() + 1;
    assert_eq!(rest.total(), activity_rows, "{:?}", rest.rows_removed);
}

/// Register the athlete's WHOOP connection row: a disconnect clears only a
/// provider the athlete still holds (carnet#1838), and the connection row is
/// what a connect writes.
async fn connect_whoop(world: &World) {
    let (athlete, tenant) = world.athlete;
    world
        .repos()
        .provider_connections
        .register_connection(athlete, tenant, "whoop", &ConnectionType::OAuth, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn disconnecting_whoop_deletes_that_athletes_whoop_rows_through_the_chokepoint() {
    let world = world().await;
    let repos = world.repos();
    let (athlete, tenant) = world.athlete;
    let service = OAuthService::new(
        world.resources.data(),
        Arc::new((*world.resources.common.config).clone()),
    );

    // The athlete holds WHOOP by its connection row alone: no token is
    // stored, so the revocation step has no grant to spend and sends nothing
    // upstream; the purge is what is under test.
    connect_whoop(&world).await;
    service
        .disconnect_provider(
            athlete,
            "whoop",
            Some(tenant.as_uuid()),
            DisconnectReason::Athlete,
        )
        .await
        .unwrap();

    assert_eq!(sleep_sources(&world, world.athlete).await, ["garmin"]);
    let days: Vec<String> = repos
        .recovery
        .get_recovery_metrics(
            athlete,
            &tenant,
            night_start() - Elapsed::days(1),
            night_start() + Elapsed::days(2),
        )
        .await
        .unwrap()
        .into_iter()
        .map(|day| day.source_name)
        .collect();
    assert_eq!(days, ["garmin"]);
    let bodies: Vec<String> = repos
        .health_snapshots
        .get_health_snapshots(
            athlete,
            &tenant,
            night_start() - Elapsed::days(1),
            night_start() + Elapsed::days(2),
        )
        .await
        .unwrap()
        .into_iter()
        .map(|body| body.source_name)
        .collect();
    assert_eq!(bodies, ["garmin"]);
    assert!(repos
        .data_sources
        .list_data_sources(athlete, &tenant)
        .await
        .unwrap()
        .iter()
        .all(|source| source.provider != "whoop"));
    assert!(repos
        .time_series_points
        .latest(&world.whoop_ds, HEART_RATE_SERIES)
        .await
        .unwrap()
        .is_none());
    assert!(repos
        .time_series_points
        .latest(&world.garmin_ds, HEART_RATE_SERIES)
        .await
        .unwrap()
        .is_some());
    let window = (night_start(), night_start() + Elapsed::days(1));
    for (provider, held) in [("whoop", 0), ("garmin", 1)] {
        let cached = repos
            .activity_cache
            .get_cached_activities(athlete, &tenant, Some(provider), window.0, window.1, 10)
            .await
            .unwrap();
        assert_eq!(cached.len(), held, "{provider} cached activities");
        let route = repos
            .activity_route_tracks
            .get_route_track(
                &tenant,
                athlete,
                provider,
                &format!("{provider}-run-{athlete}-{tenant}"),
            )
            .await
            .unwrap();
        assert_eq!(route.is_some(), held == 1, "{provider} stored route");
        let samples = repos
            .activity_streams
            .get_activity_streams(
                &tenant,
                athlete,
                provider,
                &format!("{provider}-run-{athlete}-{tenant}"),
            )
            .await
            .unwrap();
        assert_eq!(samples.is_some(), held == 1, "{provider} stored samples");
        let thread = repos
            .activity_conversations
            .get_activity_conversation(
                &tenant,
                athlete,
                provider,
                &format!("{provider}-run-{athlete}-{tenant}"),
            )
            .await
            .unwrap();
        assert_eq!(thread.is_some(), held == 1, "{provider} activity thread");
        let cursor = repos
            .sync_cursors
            .get_sync_cursor(&athlete.to_string(), &tenant, provider, "sleep")
            .await
            .unwrap();
        assert_eq!(cursor.is_some(), held == 1, "{provider} sync cursor");
        let coverage = repos
            .activity_cache
            .get_backfill_coverage(athlete, &tenant, provider)
            .await
            .unwrap();
        assert_eq!(
            coverage.is_some(),
            held == 1,
            "{provider} backfill coverage"
        );
        let fetched = repos
            .activity_cache
            .latest_activity_sync(athlete, &tenant, provider)
            .await
            .unwrap();
        assert_eq!(fetched.is_some(), held == 1, "{provider} fetch mark");
    }

    for other in [world.teammate, world.stranger, world.athlete_elsewhere] {
        assert_eq!(sleep_sources(&world, other).await, ["whoop"]);
    }
    let whoop_left = repos
        .provider_data
        .purge_provider_data("whoop")
        .await
        .unwrap();
    assert_removed(&whoop_left, 3, 2);
}

/// The admin context the admin route runs under, purging through the
/// server's provider data purge as the composition root wires it.
fn admin_context(resources: &Arc<ServerContext>) -> Arc<AdminApiContext> {
    let mut context = AdminApiContext::new(AdminApiContextInit {
        database: resources.agent.database.clone(),
        repos: resources.common.repos.clone(),
        jwt_secret: "test_admin_jwt_secret_for_provider_purge".to_owned(),
        auth_manager: resources.auth.auth_manager.clone(),
        jwks_manager: resources.auth.jwks_manager.clone(),
        admin_api_key_monthly_limit: STARTER_MONTHLY_LIMIT,
        harness_config_registry: Arc::new(HarnessConfigRegistry::bootstrap()),
        guardian_config_registry: Arc::new(GuardianConfigRegistry::bootstrap()),
        prompt_registry: Arc::new(PromptRegistry::new()),
        tool_description_registry: Arc::new(ToolDescriptionRegistry::new()),
        evidence_registry: Arc::new(EvidenceRegistry::new()),
        messaging_strings_registry: Arc::clone(&resources.mcp.messaging_strings_registry),
        cageux_config_registry: Arc::new(CageuxConfigRegistry::from_env()),
        persona_contract_registry: Arc::new(PersonaContractRegistry::new()),
        training_catalogue_registry: Arc::new(TrainingCatalogueRegistry::new()),
        contremaitre_config: None,
        app_behavior: resources.common.config.app_behavior.clone(),
    });
    context.provider_purge = Some(Arc::clone(&resources.common.provider_purge));
    Arc::new(context)
}

/// A stored admin token, so the audit row its purge writes has a token to
/// reference.
async fn admin_token(world: &World, is_super_admin: bool) -> ValidatedAdminToken {
    let generated = world
        .repos()
        .admin
        .create_token(
            &CreateAdminTokenRequest {
                service_name: "provider-purge-test".to_owned(),
                service_description: None,
                permissions: None,
                expires_in_days: None,
                is_super_admin,
                tenant_id: None,
                operator_user_id: None,
            },
            "test_admin_jwt_secret_for_provider_purge",
            world.resources.auth.jwks_manager.as_ref(),
        )
        .await
        .unwrap();
    ValidatedAdminToken {
        token_id: generated.token_id,
        service_name: "provider-purge-test".to_owned(),
        permissions: if is_super_admin {
            AdminPermissions::super_admin()
        } else {
            AdminPermissions::new(vec![AdminPermission::ManageUsers])
        },
        is_super_admin,
        tenant_id: None,
        user_info: None,
        operator_user_id: None,
    }
}

async fn body_json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn the_admin_purge_refuses_a_token_that_is_not_super_admin() {
    let world = world().await;
    let token = admin_token(&world, false).await;

    let response = handle_purge_provider_data(
        State(admin_context(&world.resources)),
        Extension(token),
        Path("whoop".to_owned()),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = body_json(response).await;
    assert_eq!(body["success"], false, "{body}");
    for scope in [
        world.athlete,
        world.teammate,
        world.stranger,
        world.athlete_elsewhere,
    ] {
        assert!(
            sleep_sources(&world, scope)
                .await
                .contains(&"whoop".to_owned()),
            "a refused purge deletes nothing"
        );
    }
}

#[tokio::test]
async fn the_admin_purge_refuses_a_name_no_provider_column_can_hold() {
    let world = world().await;
    let token = admin_token(&world, true).await;

    let refused = handle_purge_provider_data(
        State(admin_context(&world.resources)),
        Extension(token.clone()),
        Path("WHOOP; --".to_owned()),
    )
    .await
    .unwrap_err();

    assert_eq!(refused.code, ErrorCode::InvalidInput);
    let audited = world
        .repos()
        .admin
        .get_token_usage_history(
            &token.token_id,
            Timestamp::now() - Elapsed::hours(1),
            Timestamp::now() + Elapsed::hours(1),
        )
        .await
        .unwrap();
    assert!(
        audited
            .iter()
            .all(|row| row.action != AdminAction::PurgeProviderData),
        "a refused name purges nothing and so records no purge"
    );
}

#[tokio::test]
async fn the_admin_purge_deletes_whoop_in_every_tenant_and_audits_it() {
    let world = world().await;
    let repos = world.repos();
    let (teammate, tenant) = world.teammate;
    repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id: teammate,
            tenant_id: tenant.to_string(),
            provider: "whoop".to_owned(),
            access_token: SecretString::from("whoop-access-do-not-log"),
            refresh_token: None,
            token_type: "Bearer".to_owned(),
            expires_at: Some(Timestamp::now() + Elapsed::hours(1)),
            scope: Some("read".to_owned()),
            provider_user_id: None,
            oauth_app_client_id: None,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    let token = admin_token(&world, true).await;

    let response = handle_purge_provider_data(
        State(admin_context(&world.resources)),
        Extension(token.clone()),
        Path("whoop".to_owned()),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    let data = &body["data"];
    assert_eq!(data["provider"], "whoop", "{body}");
    for table in ONE_ROW_TABLES {
        assert_eq!(data["rows_removed"][table], 4, "{table}: {body}");
    }
    assert_eq!(data["rows_removed"]["data_point_series"], 8, "{body}");
    assert_eq!(data["rows_removed"]["activity_backfill_jobs"], 3, "{body}");
    assert_eq!(
        data["total_removed"],
        4 * ONE_ROW_TABLES.len() + 8 + 3,
        "{body}"
    );
    assert_eq!(
        data["connections_remaining"], 1,
        "the teammate is still connected and will sync again: {body}"
    );

    for scope in [
        world.athlete,
        world.teammate,
        world.stranger,
        world.athlete_elsewhere,
    ] {
        assert!(
            !sleep_sources(&world, scope)
                .await
                .contains(&"whoop".to_owned()),
            "no WHOOP night survives in any tenant"
        );
    }
    assert_eq!(sleep_sources(&world, world.athlete).await, ["garmin"]);
    let garmin_left = repos
        .provider_data
        .purge_provider_data("garmin")
        .await
        .unwrap();
    assert_removed(&garmin_left, 1, 1);

    let audited: Vec<_> = repos
        .admin
        .get_token_usage_history(
            &token.token_id,
            Timestamp::now() - Elapsed::hours(1),
            Timestamp::now() + Elapsed::hours(1),
        )
        .await
        .unwrap()
        .into_iter()
        .filter(|row| row.action == AdminAction::PurgeProviderData)
        .collect();
    assert_eq!(audited.len(), 1, "one audit row per purge: {audited:?}");
    assert_eq!(
        audited[0].target_resource.as_deref(),
        Some("provider:whoop")
    );
    assert!(audited[0].success);
}

/// Tables a wellness expiry removes one row from per seeded scope, the
/// health sync's cursors included.
const ONE_ROW_EXPIRED_TABLES: [&str; 5] = [
    "sleep_sessions",
    "recovery_metrics",
    "health_snapshots",
    "daily_activity",
    "sync_state",
];

/// A seven-day retention's cutoff, `days_later` after the fixture was
/// written: what the retention sweep passes for a provider set to seven days.
fn seven_day_cutoff(days_later: i64) -> Timestamp {
    Timestamp::now() + Elapsed::days(days_later) - Elapsed::days(7)
}

#[tokio::test]
async fn a_seven_day_retention_keeps_a_six_day_old_wellness_copy() {
    let world = world().await;
    let repos = world.repos();

    let expiry = repos
        .provider_data
        .expire_provider_wellness("whoop", seven_day_cutoff(6))
        .await
        .unwrap();

    assert_eq!(expiry.scopes, 0, "{expiry:?}");
    assert_eq!(expiry.evicted.total(), 0, "{expiry:?}");
    assert_eq!(
        sleep_sources(&world, world.athlete).await,
        ["garmin", "whoop"]
    );
    assert_eq!(
        repos
            .provider_data
            .list_provider_data_purges("whoop", 10)
            .await
            .unwrap(),
        []
    );
}

#[tokio::test]
async fn a_seven_day_retention_expires_an_eight_day_old_wellness_copy_and_its_cursors() {
    let world = world().await;
    let repos = world.repos();
    let (athlete, tenant) = world.athlete;

    let expiry = repos
        .provider_data
        .expire_provider_wellness("whoop", seven_day_cutoff(8))
        .await
        .unwrap();

    assert_eq!(expiry.scopes, 4, "every WHOOP scope held an expired copy");
    for table in ONE_ROW_EXPIRED_TABLES {
        assert_eq!(expiry.evicted.removed_from(table), 4, "{table}: {expiry:?}");
    }
    assert_eq!(expiry.evicted.removed_from("data_point_series"), 8);
    assert_eq!(
        expiry.evicted.removed_from("cached_activities"),
        0,
        "activities expire in the activity store, never here: {expiry:?}"
    );

    // The athlete's Garmin copies are another provider's and stay.
    assert_eq!(sleep_sources(&world, world.athlete).await, ["garmin"]);
    for other in [world.teammate, world.stranger, world.athlete_elsewhere] {
        let got = sleep_sources(&world, other).await;
        assert!(got.is_empty(), "expected empty, got {got:?}");
    }
    assert!(repos
        .sync_cursors
        .get_sync_cursor(&athlete.to_string(), &tenant, "whoop", "sleep")
        .await
        .unwrap()
        .is_none());

    // The provider's activities, the sync state describing them and the
    // device row stay: a disconnect still takes them, and no wellness.
    let rest = repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "whoop", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    for kept in [
        "cached_activities",
        "activity_fetch_freshness",
        "data_sources",
    ] {
        assert!(rest.removed_from(kept) > 0, "{kept} was kept: {rest:?}");
    }
    for expired in ONE_ROW_EXPIRED_TABLES
        .iter()
        .copied()
        .chain(["data_point_series"])
    {
        assert_eq!(rest.removed_from(expired), 0, "{expired}: {rest:?}");
    }

    let recorded = repos
        .provider_data
        .list_provider_data_purges("whoop", 10)
        .await
        .unwrap();
    let expired = recorded
        .iter()
        .filter(|record| record.reason == "wellness_expired")
        .count();
    assert_eq!(
        expired, 4,
        "one wellness attestation row per expired scope: {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .all(|record| record.reason != "cache_expired"),
        "bug: a wellness expiry attests as an activity expiry: {recorded:?}"
    );
}

#[tokio::test]
async fn a_copy_re_synced_inside_the_window_stays() {
    let world = world().await;
    let repos = world.repos();
    let (athlete, tenant) = world.athlete;

    let between = Timestamp::now() + Elapsed::milliseconds(10);
    sleep(StdDuration::from_millis(25)).await;
    // The athlete's WHOOP night is written again, as a re-sync does.
    repos
        .sleep
        .upsert_sleep_session(
            &tenant,
            &StoredSleepSession {
                id: format!("whoop-sleep-{}", Uuid::new_v4()),
                user_id: athlete.to_string(),
                data_source_id: world.whoop_ds.clone(),
                is_nap: false,
                start_datetime: night_start(),
                end_datetime: night_start() + Elapsed::hours(8),
                total_sleep_seconds: Some(25_200),
                deep_sleep_seconds: Some(5_400),
                light_sleep_seconds: None,
                rem_sleep_seconds: None,
                awake_seconds: Some(1_800),
                sleep_efficiency: Some(93.75),
                avg_heart_rate: None,
                min_heart_rate: Some(46),
                avg_hrv: Some(71.0),
                sleep_score: None,
                avg_spo2: None,
                stages: Vec::new(),
                source_name: "whoop".to_owned(),
            },
            Timestamp::now(),
        )
        .await
        .unwrap();

    let expiry = repos
        .provider_data
        .expire_provider_wellness("whoop", between)
        .await
        .unwrap();

    assert_eq!(
        expiry.evicted.removed_from("sleep_sessions"),
        3,
        "{expiry:?}"
    );
    assert_eq!(
        sleep_sources(&world, world.athlete).await,
        ["garmin", "whoop"],
        "the re-synced night carries its new sync time"
    );
    let got = sleep_sources(&world, world.teammate).await;
    assert!(got.is_empty(), "expected empty, got {got:?}");
}

#[tokio::test]
async fn every_purge_leaves_an_attestation_row_the_admin_can_read() {
    let world = world().await;
    let repos = world.repos();
    let (athlete, tenant) = world.athlete;
    let service = OAuthService::new(
        world.resources.data(),
        Arc::new((*world.resources.common.config).clone()),
    );
    connect_whoop(&world).await;
    service
        .disconnect_provider(
            athlete,
            "whoop",
            Some(tenant.as_uuid()),
            DisconnectReason::Athlete,
        )
        .await
        .unwrap();
    repos
        .provider_data
        .purge_provider_data("whoop")
        .await
        .unwrap();

    let refused = handle_list_provider_data_purges(
        State(admin_context(&world.resources)),
        Extension(admin_token(&world, false).await),
        Path("whoop".to_owned()),
    )
    .await
    .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);

    let response = handle_list_provider_data_purges(
        State(admin_context(&world.resources)),
        Extension(admin_token(&world, true).await),
        Path("whoop".to_owned()),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    let purges = body["data"]["purges"].as_array().expect("purges");
    assert_eq!(purges.len(), 2, "{body}");

    // Newest first: the termination purge, across every tenant, names no one.
    assert_eq!(purges[0]["reason"], "termination", "{body}");
    assert!(purges[0]["user_id"].is_null(), "{body}");
    assert!(purges[0]["tenant_id"].is_null(), "{body}");
    let tables = u64::try_from(ONE_ROW_TABLES.len()).unwrap();
    assert_eq!(
        purges[0]["rows_removed"],
        3 * tables + 3 * SEEDED_POINTS + 2,
        "{body}"
    );

    assert_eq!(purges[1]["reason"], "athlete_disconnect", "{body}");
    assert_eq!(purges[1]["user_id"], athlete.to_string(), "{body}");
    assert_eq!(purges[1]["tenant_id"], tenant.to_string(), "{body}");
    assert_eq!(
        purges[1]["rows_removed"],
        tables + SEEDED_POINTS + 1,
        "{body}"
    );
    assert!(
        !body.to_string().contains("next-page"),
        "an attestation row carries no provider data: {body}"
    );
}

/// `activity_streams` is the one per-activity sample store: an upload or an
/// archive import is the athlete's own record, so a provider's purges —
/// disconnect, cache expiry, termination — take only the samples that
/// provider pushed, and leave every other origin under its key.
#[tokio::test]
async fn a_provider_purge_takes_only_the_samples_it_pushed() {
    let world = world().await;
    let repos = world.repos();
    let (athlete, tenant) = world.athlete;
    let db = world.resources.agent.database.clone();
    seed_unpushed_streams(&db, &tenant, athlete, "upload", "uploaded-1").await;
    seed_unpushed_streams(&db, &tenant, athlete, "archive", "archived-1").await;
    let still_held = || async move {
        let mut held = Vec::new();
        for id in ["uploaded-1", "archived-1"] {
            if repos
                .activity_streams
                .get_activity_streams(&tenant, athlete, "whoop", id)
                .await
                .unwrap()
                .is_some()
            {
                held.push(id);
            }
        }
        held
    };

    repos
        .provider_data
        .expire_provider_wellness("whoop", seven_day_cutoff(8))
        .await
        .unwrap();
    assert_eq!(
        still_held().await,
        ["uploaded-1", "archived-1"],
        "wellness expiry"
    );

    let purged = repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "whoop", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    assert_eq!(
        purged.removed_from("activity_streams"),
        1,
        "only the samples WHOOP pushed: {purged:?}"
    );
    assert_eq!(
        still_held().await,
        ["uploaded-1", "archived-1"],
        "disconnect"
    );

    repos
        .provider_data
        .purge_provider_data("whoop")
        .await
        .unwrap();
    assert_eq!(
        still_held().await,
        ["uploaded-1", "archived-1"],
        "termination"
    );
}

/// A session's history walk whose API phase reads `grant`, filed under the
/// session's key for `user` in `tenant`: recorded, then handed off.
async fn walk_reading_grant(repos: &RepositoryRegistry, user: Uuid, tenant: TenantId, grant: &str) {
    let now = Timestamp::now().epoch_millis();
    let token = Uuid::new_v4().to_string();
    let row = ActivityBackfillJobRow {
        id: Uuid::new_v4().to_string(),
        tenant_id: tenant,
        user_id: user,
        provider: "sciotte".to_owned(),
        kind: BackfillJobKind::HistoryWalk,
        after_ts: Some(946_684_800),
        before_ts: None,
        fetch_limit: Some(500),
        conversation_id: None,
        created_at_ms: now,
        leased_until_ms: now + 600_000,
        attempts: 1,
        lease_token: Some(token.clone()),
        progress: JobProgress::default(),
        turn_id: None,
        asked_message_id: None,
        walk_backend: None,
        walk_sport: None,
    };
    assert!(
        repos
            .activity_backfill_jobs
            .record_backfill_job(&row)
            .await
            .unwrap(),
        "the walk's row is recorded"
    );
    assert!(
        repos
            .activity_backfill_jobs
            .hand_off_history_walk(
                &JobLease {
                    id: row.id.clone(),
                    token,
                },
                &WalkHandOff {
                    backend: grant.to_owned(),
                    before_ts: Some(1_700_000_000),
                    units_done: 24,
                    rows_landed: 2,
                    fetch_limit: 200,
                },
            )
            .await
            .unwrap(),
        "the walk is handed off to the grant"
    );
}

/// What the ledger holds for `user`'s walk filed under the session's key.
async fn session_walk(
    repos: &RepositoryRegistry,
    user: Uuid,
    tenant: TenantId,
) -> Option<HistoryWalkRowState> {
    repos
        .activity_backfill_jobs
        .history_walk_row(user, tenant, "sciotte")
        .await
        .unwrap()
}

/// A grant's purge takes what a session walk's API phase brought in under
/// the grant's key, so that walk no longer claims the phase: it is owed the
/// reopen of the phase, below the session's own rows, once no step holds it.
/// Only the purged user's walk in the purged tenant is released, a walk
/// reading another grant stays, and the release is not counted as a removal.
#[tokio::test]
async fn a_grants_purge_releases_only_its_users_walk_through_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let (athlete, teammate, other_grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    walk_reading_grant(repos, athlete, tenant, "strava").await;
    walk_reading_grant(repos, teammate, tenant, "strava").await;
    walk_reading_grant(repos, other_grant, tenant, "wahoo").await;

    let elsewhere = repos
        .provider_data
        .purge_user_provider_data(
            athlete,
            &TenantId::from_uuid(Uuid::new_v4()),
            "strava",
            PurgeReason::AthleteDisconnect,
        )
        .await
        .unwrap();
    assert_eq!(
        elsewhere.total(),
        0,
        "bug: a purge under another tenant released the athlete's walk"
    );
    let api_phase = HistoryWalkRowState {
        state: BackfillJobState::Owed,
        walk_backend: Some("strava".to_owned()),
    };
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(api_phase.clone()),
        "bug: a purge in another tenant released the athlete's walk"
    );

    let purge = repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "strava", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    assert_eq!(
        purge.total(),
        0,
        "bug: releasing a walk is counted as a removal: {purge:?}"
    );
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(purged("strava")),
        "bug: a walk still claims the API phase of a purged grant"
    );
    assert_eq!(
        session_walk(repos, teammate, tenant).await,
        Some(api_phase),
        "bug: the purge released a teammate's walk"
    );
    assert_eq!(
        session_walk(repos, other_grant, tenant)
            .await
            .and_then(|row| row.walk_backend),
        Some("wahoo".to_owned()),
        "bug: the purge released a walk reading another grant"
    );
}

/// What a walk reading `grant` reads as before any purge: its API phase owed.
fn reading(grant: &str) -> HistoryWalkRowState {
    HistoryWalkRowState {
        state: BackfillJobState::Owed,
        walk_backend: Some(grant.to_owned()),
    }
}

/// What a walk whose owed API phase a purge took reads as: owed the reopen
/// of that phase, still the walk of the pair through `grant`, so no other
/// walk of the grant starts beside a step that may still page it.
fn purged(grant: &str) -> HistoryWalkRowState {
    HistoryWalkRowState {
        state: BackfillJobState::PhasePurged,
        walk_backend: Some(grant.to_owned()),
    }
}

/// What a walk released with no reopen owed reads as: a session walked
/// alone, which the next ask for the walk reopens while a grant is live.
fn walked_alone() -> HistoryWalkRowState {
    HistoryWalkRowState {
        state: BackfillJobState::Walked,
        walk_backend: None,
    }
}

/// The admin's whole-provider purge takes every athlete's rows of the
/// provider, in every tenant: every walk whose API phase read it is
/// released as a session walked alone — never owed a reopen through a
/// terminated provider, which would ask every athlete to reconnect it — and
/// a walk reading another provider stays as it was.
#[tokio::test]
async fn the_whole_provider_purge_releases_every_walk_through_it_and_no_other() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (tenant, other_tenant) = (
        TenantId::from_uuid(Uuid::new_v4()),
        TenantId::from_uuid(Uuid::new_v4()),
    );
    let (athlete, elsewhere, other_grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    walk_reading_grant(repos, athlete, tenant, "strava").await;
    walk_reading_grant(repos, elsewhere, other_tenant, "strava").await;
    walk_reading_grant(repos, other_grant, tenant, "wahoo").await;

    repos
        .provider_data
        .purge_provider_data("strava")
        .await
        .unwrap();
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(walked_alone()),
        "bug: the whole-provider purge left a walk claiming its API phase, or owed a reopen through a terminated provider"
    );
    assert_eq!(
        session_walk(repos, elsewhere, other_tenant).await,
        Some(walked_alone()),
        "bug: the whole-provider purge left another tenant's walk claiming its API phase"
    );
    assert_eq!(
        session_walk(repos, other_grant, tenant).await,
        Some(reading("wahoo")),
        "bug: the whole-provider purge released a walk reading another provider"
    );
}

/// A grant's purge left the walk owed a reopen, and the admin terminates
/// the provider before anything resolved it. The termination settles that
/// walk too, as a session walked alone: the resume sweep no longer lists it,
/// and the purged walk's resolution reopens nothing through the terminated
/// provider, even one that had listed it before the termination committed.
#[tokio::test]
async fn a_whole_provider_purge_settles_a_walk_a_grants_purge_left_owed() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ledger = &repos.activity_backfill_jobs;
    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let athlete = Uuid::new_v4();
    walk_reading_grant(repos, athlete, tenant, "strava").await;
    repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "strava", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(purged("strava")),
        "the grant's purge left the walk owed a reopen"
    );

    repos
        .provider_data
        .purge_provider_data("strava")
        .await
        .unwrap();
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(walked_alone()),
        "bug: a walk a grant's purge left owed a reopen survives the whole-provider purge still owed"
    );
    let lapsed = Timestamp::now().epoch_millis() + 700_000;
    assert!(
        ledger
            .purged_history_walks(lapsed, 10)
            .await
            .unwrap()
            .is_empty(),
        "bug: the sweep lists a walk the whole-provider purge settled"
    );
    assert!(
        !ledger
            .reopen_history_walk(
                athlete,
                tenant,
                "sciotte",
                ReopenFrom::PhasePurged,
                &reconnect_below_session(),
                lapsed,
            )
            .await
            .unwrap(),
        "bug: the purged walk's resolution reopened a walk the whole-provider purge settled"
    );
}

/// A purge of one athlete's activities alone (a consent withdrawn, an
/// account's activities dropped) takes what the walk's API phase brought
/// in, so it releases that athlete's walk in that tenant, and nobody else's.
#[tokio::test]
async fn an_activity_purge_releases_only_its_users_walk_through_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let (athlete, teammate, other_grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    walk_reading_grant(repos, athlete, tenant, "strava").await;
    walk_reading_grant(repos, teammate, tenant, "strava").await;
    walk_reading_grant(repos, other_grant, tenant, "wahoo").await;

    repos
        .provider_data
        .purge_user_provider_activities(
            athlete,
            &TenantId::from_uuid(Uuid::new_v4()),
            "strava",
            PurgeReason::AthleteDisconnect,
        )
        .await
        .unwrap();
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(reading("strava")),
        "bug: an activity purge in another tenant released the athlete's walk"
    );

    repos
        .provider_data
        .purge_user_provider_activities(athlete, &tenant, "strava", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(purged("strava")),
        "bug: an activity purge left the walk claiming the purged API phase"
    );
    assert_eq!(
        session_walk(repos, teammate, tenant).await,
        Some(reading("strava")),
        "bug: an activity purge released a teammate's walk"
    );
    assert_eq!(
        session_walk(repos, other_grant, tenant).await,
        Some(reading("wahoo")),
        "bug: an activity purge released a walk reading another provider"
    );
}

/// Garmin's disconnect purges only what its API delivered
/// (`purge_user_provider_source_data`), activities included: it releases
/// the athlete's walk through Garmin in that tenant, and nobody else's.
#[tokio::test]
async fn a_source_purge_releases_only_its_users_walk_through_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let (athlete, teammate, other_grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    walk_reading_grant(repos, athlete, tenant, "garmin").await;
    walk_reading_grant(repos, teammate, tenant, "garmin").await;
    walk_reading_grant(repos, other_grant, tenant, "strava").await;

    repos
        .provider_data
        .purge_user_provider_source_data(
            athlete,
            &TenantId::from_uuid(Uuid::new_v4()),
            "garmin",
            "garmin_api",
            PurgeReason::AthleteDisconnect,
        )
        .await
        .unwrap();
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(reading("garmin")),
        "bug: a source purge in another tenant released the athlete's walk"
    );

    repos
        .provider_data
        .purge_user_provider_source_data(
            athlete,
            &tenant,
            "garmin",
            "garmin_api",
            PurgeReason::AthleteDisconnect,
        )
        .await
        .unwrap();
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(purged("garmin")),
        "bug: a source purge left the walk claiming the purged API phase"
    );
    assert_eq!(
        session_walk(repos, teammate, tenant).await,
        Some(reading("garmin")),
        "bug: a source purge released a teammate's walk"
    );
    assert_eq!(
        session_walk(repos, other_grant, tenant).await,
        Some(reading("strava")),
        "bug: a source purge released a walk reading another provider"
    );
}

/// The walk below the session a reconnect owes, as `reopen_for_grant` asks.
fn reconnect_below_session() -> WalkHandOff {
    WalkHandOff {
        backend: "strava".to_owned(),
        before_ts: Some(1_700_000_000),
        units_done: 24,
        rows_landed: 0,
        fetch_limit: 200,
    }
}

/// A purge lands while a step of the walk's API phase is running. The purge
/// releases the phase but never the step's lease: the step keeps renewing
/// it, and its next write finds the phase reset. While it holds the lease a
/// reconnect cannot reopen the walk, the sweep neither claims it nor lists
/// it to resolve, so no second step pages the grant beside the running one;
/// once the step gives the lease up, the sweep lists it and a reconnect
/// reopens the walk, its retry due at once.
#[tokio::test]
async fn a_purge_mid_step_leaves_the_step_its_lease_and_reopens_only_after_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ledger = &repos.activity_backfill_jobs;
    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let athlete = Uuid::new_v4();
    walk_reading_grant(repos, athlete, tenant, "strava").await;
    let now = Timestamp::now().epoch_millis();
    let claim = |now_ms: i64| BackfillJobClaim {
        now_ms,
        queued_older_than_ms: 0,
        lease_ms: 600_000,
        max_attempts: 3,
        limit: 10,
    };
    let running = ledger
        .claim_stale_backfill_jobs(claim(now + 1))
        .await
        .unwrap();
    assert_eq!(running.len(), 1, "a sweep runs the API phase's step");
    let lease = JobLease {
        id: running[0].id.clone(),
        token: running[0].lease_token.clone().unwrap(),
    };

    repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "strava", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(purged("strava")),
        "bug: the purge mid-step did not leave the walk owed a reopen"
    );
    assert!(
        ledger
            .purged_history_walks(Timestamp::now().epoch_millis(), 10)
            .await
            .unwrap()
            .is_empty(),
        "bug: the sweep resolves a purged walk whose step still holds the lease"
    );
    assert!(
        !ledger
            .reopen_history_walk(
                athlete,
                tenant,
                "sciotte",
                ReopenFrom::PhasePurged,
                &reconnect_below_session(),
                Timestamp::now().epoch_millis(),
            )
            .await
            .unwrap(),
        "bug: a reconnect reopened the walk while a step of its purged phase still runs"
    );
    assert!(
        ledger
            .claim_stale_backfill_jobs(claim(now + 2))
            .await
            .unwrap()
            .is_empty(),
        "bug: a second step can page the grant beside the running one"
    );
    assert!(
        ledger
            .renew_backfill_job_lease(&lease, now + 600_000)
            .await
            .unwrap(),
        "bug: the purge took the lease off a running step"
    );
    let step = JobProgressStep {
        before_ts: 1_600_000_000,
        units_done: 12,
        rows_landed: 1,
        secs_per_unit: None,
        floor: None,
    };
    assert!(
        !ledger.record_job_progress(&lease, step).await.unwrap(),
        "bug: the running step records progress on a phase the purge reset"
    );

    assert!(
        !ledger.end_backfill_job_incomplete(&lease).await.unwrap(),
        "bug: a step that failed through the purge ended the released walk incomplete"
    );
    assert!(
        !ledger
            .release_backfill_job_lease(&lease, now + 600_000)
            .await
            .unwrap(),
        "bug: a step that failed through the purge gave a retry to the released walk"
    );
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(purged("strava")),
        "bug: the purged walk no longer reads as owed a reopen, so nothing reopens it"
    );

    assert!(
        ledger.renew_backfill_job_lease(&lease, 0).await.unwrap(),
        "the step still holds its lease"
    );
    assert_eq!(
        ledger
            .purged_history_walks(Timestamp::now().epoch_millis(), 10)
            .await
            .unwrap(),
        vec![PurgedHistoryWalk {
            user_id: athlete,
            tenant_id: tenant,
            provider: "sciotte".to_owned(),
        }],
        "bug: once its step stopped, the sweep does not list the purged walk to resolve"
    );
    assert!(
        ledger
            .reopen_history_walk(
                athlete,
                tenant,
                "sciotte",
                ReopenFrom::PhasePurged,
                &reconnect_below_session(),
                Timestamp::now().epoch_millis(),
            )
            .await
            .unwrap(),
        "bug: once the step gave its lease up, a reconnect cannot reopen the walk"
    );
    assert_eq!(
        ledger
            .claim_stale_backfill_jobs(claim(Timestamp::now().epoch_millis() + 1))
            .await
            .unwrap()
            .len(),
        1,
        "bug: the reopened walk is not claimable at once"
    );
}

/// A walk ask recorded straight into the ledger — the path a walk takes when
/// the pair's walks could not be read first — never replaces a walk a purge
/// left owed a reopen: its step may still hold the lease and be paging the
/// grant, and a fresh walk beside it would page the pair twice.
#[tokio::test]
async fn a_new_walk_ask_never_replaces_a_purged_walk() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let athlete = Uuid::new_v4();
    walk_reading_grant(repos, athlete, tenant, "strava").await;
    repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "strava", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    let now = Timestamp::now().epoch_millis();
    let ask = ActivityBackfillJobRow {
        id: Uuid::new_v4().to_string(),
        tenant_id: tenant,
        user_id: athlete,
        provider: "sciotte".to_owned(),
        kind: BackfillJobKind::HistoryWalk,
        after_ts: Some(946_684_800),
        before_ts: None,
        fetch_limit: Some(500),
        conversation_id: None,
        created_at_ms: now,
        leased_until_ms: now + 600_000,
        attempts: 1,
        lease_token: Some(Uuid::new_v4().to_string()),
        progress: JobProgress::default(),
        turn_id: None,
        asked_message_id: None,
        walk_backend: None,
        walk_sport: None,
    };
    assert!(
        !repos
            .activity_backfill_jobs
            .record_backfill_job(&ask)
            .await
            .unwrap(),
        "bug: a new walk ask replaced a walk a purge left owed a reopen"
    );
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(purged("strava")),
        "bug: the purged walk no longer stands in the way of a second walk of the pair"
    );
}

/// A purged phase with no grant live to reopen it through is kept as a
/// session walked alone, once no step holds it — never while one does — and
/// a grant connected later reopens it as any walked session.
#[tokio::test]
async fn a_purged_walk_with_no_grant_settles_as_walked_once_no_step_holds_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ledger = &repos.activity_backfill_jobs;
    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let athlete = Uuid::new_v4();
    walk_reading_grant(repos, athlete, tenant, "strava").await;
    let now = Timestamp::now().epoch_millis();
    let running = ledger
        .claim_stale_backfill_jobs(BackfillJobClaim {
            now_ms: now + 1,
            queued_older_than_ms: 0,
            lease_ms: 600_000,
            max_attempts: 3,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(
        running.len(),
        1,
        "the sweep claims the walk through the grant"
    );
    repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "strava", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();

    assert!(
        !ledger
            .settle_purged_history_walk(athlete, tenant, "sciotte", now + 2)
            .await
            .unwrap(),
        "bug: a purged walk was settled under a step still holding it"
    );
    assert!(
        !ledger
            .settle_purged_history_walk(
                athlete,
                TenantId::from_uuid(Uuid::new_v4()),
                "sciotte",
                now + 700_000
            )
            .await
            .unwrap(),
        "bug: another tenant settled the athlete's purged walk"
    );
    assert!(
        ledger
            .settle_purged_history_walk(athlete, tenant, "sciotte", now + 700_000)
            .await
            .unwrap(),
        "bug: a purged walk no step holds cannot be settled"
    );
    assert_eq!(
        session_walk(repos, athlete, tenant).await,
        Some(HistoryWalkRowState {
            state: BackfillJobState::Walked,
            walk_backend: None,
        }),
        "bug: a settled purged walk does not read as a session walked alone"
    );
    assert!(
        ledger
            .reopen_history_walk(
                athlete,
                tenant,
                "sciotte",
                ReopenFrom::WalkedAlone,
                &reconnect_below_session(),
                now + 700_000,
            )
            .await
            .unwrap(),
        "bug: a grant connected later cannot reopen the settled walk"
    );
}

/// The reasons of the purges of `provider` the repository reads as having
/// reached `who` since `since`, sorted.
async fn reasons_since(
    world: &World,
    who: (Uuid, TenantId),
    provider: &str,
    since: Timestamp,
) -> Vec<String> {
    let mut reasons = world
        .repos()
        .provider_data
        .purge_reasons_since(who.0, &who.1, provider, since)
        .await
        .unwrap();
    reasons.sort_unstable();
    reasons
}

/// The purges that reached an athlete since a moment are theirs, in that
/// tenant, of that provider, and the admin's whole-provider purge, which
/// names no athlete: never a teammate's, the athlete's own in another
/// tenant, another provider's, or one that committed before the moment.
#[tokio::test]
async fn the_purges_since_a_moment_are_the_athletes_own_and_the_admins() {
    let world = world().await;
    let repos = world.repos();
    let (athlete, tenant) = world.athlete;
    let (teammate, team) = world.teammate;
    let (_, elsewhere) = world.athlete_elsewhere;

    repos
        .provider_data
        .expire_provider_activities(athlete, &tenant, "whoop", &["before"])
        .await
        .unwrap();
    sleep(StdDuration::from_millis(25)).await;
    let since = Timestamp::now();
    sleep(StdDuration::from_millis(25)).await;
    assert_eq!(
        reasons_since(&world, world.athlete, "whoop", since).await,
        Vec::<String>::new(),
        "bug: a purge committed before the moment is read as one since"
    );

    repos
        .provider_data
        .purge_user_provider_data(teammate, &team, "whoop", PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    repos
        .provider_data
        .purge_user_provider_data(athlete, &elsewhere, "whoop", PurgeReason::AdminDisconnect)
        .await
        .unwrap();
    repos
        .provider_data
        .purge_user_provider_data(athlete, &tenant, "garmin", PurgeReason::ProviderRevoked)
        .await
        .unwrap();
    assert_eq!(
        reasons_since(&world, world.athlete, "whoop", since).await,
        Vec::<String>::new(),
        "bug: a teammate's purge, the athlete's in another tenant, or another provider's reached the athlete"
    );

    repos
        .provider_data
        .expire_provider_activities(athlete, &tenant, "whoop", &["since"])
        .await
        .unwrap();
    repos
        .provider_data
        .purge_provider_data("whoop")
        .await
        .unwrap();
    assert_eq!(
        reasons_since(&world, world.athlete, "whoop", since).await,
        ["cache_expired", "termination"],
        "bug: the athlete's own purge or the admin's termination is not read"
    );
    assert_eq!(
        reasons_since(&world, world.teammate, "whoop", since).await,
        ["athlete_disconnect", "termination"],
        "the teammate reads their own purge and the termination"
    );
    assert_eq!(
        reasons_since(&world, world.athlete_elsewhere, "whoop", since).await,
        ["operator_disconnect", "termination"],
        "the athlete's other tenant reads its own purge and the termination"
    );
}
