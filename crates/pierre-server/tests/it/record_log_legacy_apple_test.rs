// ABOUTME: carnet#1550 — the record_log worker re-keys legacy apple- records each tick and projects them as an import would
// ABOUTME: Over the server's own projection sink: the keyed activity served with every row kept beside it, failures counted

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::slice;
use std::sync::Arc;

use dravr_barrage::blob::memory::MemoryBlobStore;
use dravr_barrage::blob::BlobStore;
use dravr_barrage::record::{StreamsState, SummaryWindow, TotalsFrom};
use dravr_barrage::store::memory::MemoryImportJobStore;
use dravr_barrage::store::{ActivityRecordStore, BarrageStores, PageReq, RecordQuery};
use dravr_barrage::{
    ActivityId, ActivityRecord, ProjectionSink, Provenance, RetractReason, Scope, SourceKey,
};
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{
    ActivityBuilder, ActivityGearKey, AttributionSource, CachedRowKey, GearAttribution, SportType,
    Tenant, TenantId, TimeSeriesData, User, UserStatus,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    ActivityDetail, ActivityStreamsWrite, AthletePlace, CachedActivityRow, CachedRowsQuery,
    PersonalBest, PersonalBestSeed, PlaceNameSource, PlaceRun, PurgeReason, ReplacedActivity,
    StoredRouteTrack, StreamOrigin, SubjectThreads,
};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::archive_import::ops::importer_over;
use pierre_mcp_server::services::archive_import::sink::CachedActivitiesSink;
use pierre_providers::originals::OriginalsStore;
use pierre_providers::precedence::same_service_keys;
use pierre_services::activity_cache_sink::{erase_activities, LiveCacheSink};
use pierre_services::barrage_keys::memory_records;
use pierre_services::barrage_live_store::BarrageLiveStore;
use pierre_services::live_activities::LiveActivityStore;
use pierre_services::record_log_worker::{
    GrantReceiptOutbox, KeyedNameStores, LegacyApplePage, RecordLogWorker,
};
use pierre_tool_runtime::derived_content::thread_policy;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::create_test_server_resources;

const APPLE: SourceKey = SourceKey::AppleHealthArchive;

async fn seed_athlete(repos: &RepositoryRegistry) -> (Uuid, TenantId) {
    let mut user = User::new(
        format!("legacy-apple-{}@example.com", Uuid::new_v4()),
        "hash".to_owned(),
        Some("Legacy Apple".to_owned()),
    );
    user.user_status = UserStatus::Active;
    let user_id = user.id;
    repos.users.create(&user).await.unwrap();
    let tenant_id = TenantId::generate();
    repos
        .tenants
        .create(&Tenant {
            id: tenant_id,
            name: "Legacy Apple tenant".to_owned(),
            slug: format!("legacy-apple-{tenant_id}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user_id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    (user_id, tenant_id)
}

/// An Apple workout as a v0.27 import stored it: under its legacy
/// `apple-<hex16>` id, no route kept.
fn legacy_workout(scope: Scope, id: &ActivityId) -> ActivityRecord {
    let start = Timestamp::now() - Elapsed::days(2);
    let activity = ActivityBuilder::new(
        id.as_str(),
        "Morning run",
        SportType::Run,
        start,
        1800,
        APPLE.as_str(),
    )
    .distance_meters(5_000.0)
    .build();
    let provenance = Provenance {
        source: APPLE,
        import_id: None,
        source_activity_id: id.as_str().to_owned(),
        source_athlete_id: None,
        ingested_at: start,
        original: None,
        original_sha256: None,
        session_index: None,
        streams_state: StreamsState::None,
        source_gear: None,
        importer_version: None,
        summary_window: SummaryWindow::default(),
        totals_from: TotalsFrom::default(),
        legacy_id: None,
        legacy_original: None,
    };
    ActivityRecord::try_new(scope, id.clone(), provenance, activity).unwrap()
}

/// A worker whose renames carry an importer over `records`, projecting
/// into `resources` as the server does.
fn rekeying_worker(
    resources: &Arc<ServerContext>,
    records: &Arc<dyn ActivityRecordStore>,
) -> RecordLogWorker {
    let repos = &resources.common.repos;
    let blobs: Arc<dyn BlobStore> = Arc::new(MemoryBlobStore::new());
    let originals = BarrageStores {
        blobs: Arc::clone(&blobs),
        records: Arc::clone(records),
        jobs: Arc::new(MemoryImportJobStore::new()),
    };
    RecordLogWorker::new(
        Arc::clone(records),
        Arc::clone(&repos.import_tombstones),
        Arc::clone(&repos.account_deletion),
        Arc::clone(&repos.users),
        GrantReceiptOutbox {
            events: Arc::clone(&repos.oauth_grant_events),
            issuer_url: "https://api.dravr.test".to_owned(),
        },
        None,
        Some(KeyedNameStores {
            apple_rekey: Some(importer_over(resources, originals.clone())),
            originals,
            uploads: Arc::new(OriginalsStore::new(
                Ok(blobs),
                Arc::clone(records),
                Arc::clone(&repos.uploaded_activity_files),
            )),
        }),
    )
}

/// One tick moves a workout stored under its legacy Apple id to its keyed
/// id: the record keeps the legacy id as its alias, the server serves the
/// keyed activity and no longer the legacy one, and the tick reports none
/// remaining. The next tick finds nothing to move.
#[tokio::test]
async fn a_tick_re_keys_a_legacy_apple_workout_and_serves_it_under_the_keyed_id() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let records: Arc<dyn ActivityRecordStore> = Arc::new(memory_records());
    let legacy = ActivityId::parse("apple-0123456789abcdef").unwrap();
    let workout = legacy_workout(scope, &legacy);
    records
        .upsert(&scope, slice::from_ref(&workout))
        .await
        .unwrap();
    // Served under its legacy id, as the import that stored it projected it.
    repos
        .activity_cache
        .upsert_activities(
            user_id,
            &tenant_id,
            APPLE.as_str(),
            slice::from_ref(&workout.activity),
        )
        .await
        .unwrap();
    let worker = rekeying_worker(&resources, &records);

    let tick = worker.run().await.unwrap();

    assert_eq!(
        tick.legacy_apple,
        Some(LegacyApplePage {
            rekeyed: 1,
            refused: 0,
            failed: 0,
            remaining: 0,
            sweep_done: true,
        }),
        "bug: the tick does not re-key the one legacy workout"
    );
    assert!(
        records.get(&scope, APPLE, &legacy).await.unwrap().is_none(),
        "bug: the legacy record outlives the tick"
    );
    let held = records
        .list(&scope, &RecordQuery::all(PageReq::first(10)))
        .await
        .unwrap()
        .items;
    assert_eq!(held.len(), 1, "premise: one workout, one record");
    let keyed = &held[0];
    assert!(
        keyed.activity_id.as_str().starts_with("apple-k"),
        "bug: the record is not under a keyed id: {}",
        keyed.activity_id
    );
    assert_eq!(
        keyed.provenance.legacy_id.as_ref(),
        Some(&legacy),
        "bug: the keyed record does not keep the legacy id as its alias"
    );
    let served = |id: String| async move {
        repos
            .activity_cache
            .get_cached_activity(user_id, &tenant_id, APPLE.as_str(), &id)
            .await
            .unwrap()
    };
    assert!(
        served(keyed.activity_id.to_string()).await.is_some(),
        "bug: the keyed workout is not served"
    );
    assert!(
        served(legacy.to_string()).await.is_none(),
        "bug: the legacy workout is still served"
    );

    let next = worker.run().await.unwrap();
    assert_eq!(
        next.legacy_apple,
        Some(LegacyApplePage {
            sweep_done: true,
            ..LegacyApplePage::default()
        }),
        "bug: a tick after the move does more than nothing"
    );
}

/// Without an importer, no tick re-keys.
#[tokio::test]
async fn a_worker_without_an_importer_re_keys_nothing() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let records: Arc<dyn ActivityRecordStore> = Arc::new(memory_records());
    let blobs: Arc<dyn BlobStore> = Arc::new(MemoryBlobStore::new());
    let renames = KeyedNameStores {
        originals: BarrageStores {
            blobs: Arc::clone(&blobs),
            records: Arc::clone(&records),
            jobs: Arc::new(MemoryImportJobStore::new()),
        },
        uploads: Arc::new(OriginalsStore::new(
            Ok(blobs),
            Arc::clone(&records),
            Arc::clone(&repos.uploaded_activity_files),
        )),
        apple_rekey: None,
    };
    let worker = RecordLogWorker::new(
        Arc::clone(&records),
        Arc::clone(&repos.import_tombstones),
        Arc::clone(&repos.account_deletion),
        Arc::clone(&repos.users),
        GrantReceiptOutbox {
            events: Arc::clone(&repos.oauth_grant_events),
            issuer_url: "https://api.dravr.test".to_owned(),
        },
        None,
        Some(renames),
    );
    assert_eq!(
        worker.run().await.unwrap().legacy_apple,
        None,
        "bug: a worker without an importer re-keys"
    );
}

/// A workout the athlete deleted under its legacy id stays where it is: the
/// tick counts it refused, and what remains is what was refused, tick after
/// tick.
#[tokio::test]
async fn a_tick_counts_an_erased_legacy_workout_refused() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let records: Arc<dyn ActivityRecordStore> = Arc::new(memory_records());
    let legacy = ActivityId::parse("apple-fedcba9876543210").unwrap();
    let workout = legacy_workout(scope, &legacy);
    records
        .upsert(&scope, slice::from_ref(&workout))
        .await
        .unwrap();
    records
        .remember_erased(&scope, &workout, &[])
        .await
        .unwrap();
    let worker = rekeying_worker(&resources, &records);

    for tick in ["first", "second"] {
        assert_eq!(
            worker.run().await.unwrap().legacy_apple,
            Some(LegacyApplePage {
                rekeyed: 0,
                refused: 1,
                failed: 0,
                remaining: 1,
                sweep_done: true,
            }),
            "bug: {tick} tick: an erased legacy workout is not refused, or remaining is not what was refused"
        );
    }
    assert!(
        records.get(&scope, APPLE, &legacy).await.unwrap().is_some(),
        "bug: the tick deleted the refused legacy record"
    );
}

/// A legacy record beside `good` whose activity carries samples, as no
/// record may: it does not round-trip to a keyed record, so the re-key
/// cannot move it (barrage counts it failed and passes it).
fn poisoned_workout(good: &ActivityRecord, id: &ActivityId) -> ActivityRecord {
    let mut poisoned = good.clone();
    let mut activity = serde_json::to_value(&poisoned.activity).unwrap();
    activity["id"] = Value::String(id.to_string());
    activity["time_series_data"] = json!({ "timestamps": [0] });
    poisoned.activity = serde_json::from_value(activity).unwrap();
    assert!(
        poisoned.activity.time_series_data().is_some(),
        "premise: the poisoned activity carries samples"
    );
    poisoned.activity_id = id.clone();
    poisoned.provenance.source_activity_id = id.to_string();
    poisoned
}

/// A legacy workout that cannot move is counted failed and passed: the tick
/// moves the good one beside it, and what remains is what the sweep failed,
/// so the pass completes (remaining == refused + failed), tick after tick.
#[tokio::test]
async fn a_tick_counts_a_legacy_workout_that_cannot_move_failed_and_completes() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let records: Arc<dyn ActivityRecordStore> = Arc::new(memory_records());
    let good = legacy_workout(scope, &ActivityId::parse("apple-1111111111111111").unwrap());
    let bad_id = ActivityId::parse("apple-00000000deadbeef").unwrap();
    let bad = poisoned_workout(&good, &bad_id);
    records.upsert(&scope, &[good, bad]).await.unwrap();
    let worker = rekeying_worker(&resources, &records);

    assert_eq!(
        worker.run().await.unwrap().legacy_apple,
        Some(LegacyApplePage {
            rekeyed: 1,
            refused: 0,
            failed: 1,
            remaining: 1,
            sweep_done: true,
        }),
        "bug: one page of a good and an unmovable legacy workout does not move the one and \
         count the other failed"
    );
    for tick in ["second", "third"] {
        let page = worker.run().await.unwrap().legacy_apple.unwrap();
        assert_eq!(
            page,
            LegacyApplePage {
                rekeyed: 0,
                refused: 0,
                failed: 1,
                remaining: 1,
                sweep_done: true,
            },
            "bug: {tick} tick: the unmovable workout is not counted failed again"
        );
        assert_eq!(
            page.remaining,
            page.refused + page.failed,
            "bug: {tick} tick: a completed sweep's remaining is not refused + failed"
        );
    }
    assert!(
        records.get(&scope, APPLE, &bad_id).await.unwrap().is_some(),
        "bug: the unmovable record left its legacy id"
    );
}

/// Two heart-rate samples.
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

const ROUTE_HASH: &str = "gpx-hash-legacy";
const PLACE_ID: &str = "p-trailhead";
const LEGACY_TRACK: &str = "[[45.5,-73.6],[45.51,-73.61]]";
const LEGACY_FILE: &[u8] = b"legacy-fit";
const BEST_SECONDS: f64 = 1_500.0;

/// Everything the platform keeps beside the legacy workout `id`, filed under
/// that id: its cached row's place and stored detail, its samples, route
/// read (a drawn track), pushed file, conversation link, best-effort scan,
/// personal best, route summary and the athlete's gear choice. Answers the
/// linked conversation's id.
async fn seed_rows_beside(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
) -> String {
    let key = APPLE.as_str();
    let now = Timestamp::now();
    let stamp = repos
        .athlete_places
        .cached_rows_stamp(&tenant, user_id)
        .await
        .unwrap();
    repos
        .athlete_places
        .replace_clustering(
            &tenant,
            user_id,
            &[AthletePlace {
                id: PLACE_ID.to_owned(),
                centroid_lat: 45.5,
                centroid_lon: -73.6,
                radius_m: 300.0,
                activity_count: 1,
                name: Some("Trailhead".to_owned()),
                name_source: Some(PlaceNameSource::City),
                version: 1,
                computed_at: now,
                created_at: now,
            }],
            &[(
                CachedRowKey {
                    provider: key.to_owned(),
                    activity_id: id.to_owned(),
                },
                Some(PLACE_ID.to_owned()),
            )],
            &PlaceRun {
                rows_seen: stamp.rows,
                newest_synced_at: stamp.newest_synced_at,
                version: 1,
                computed_at: now,
                home_declared_at_seen: None,
                newest_track_at_seen: stamp.newest_track_at,
            },
        )
        .await
        .unwrap();
    assert!(
        repos
            .activity_cache
            .store_activity_detail(
                user_id,
                &tenant,
                key,
                id,
                &ActivityDetail {
                    description: Some("Hill repeats".to_owned()),
                    ..ActivityDetail::default()
                },
                None,
            )
            .await
            .unwrap(),
        "premise: the legacy row stores its detail"
    );
    repos
        .activity_streams
        .upsert_activity_streams(&ActivityStreamsWrite {
            tenant_id: &tenant,
            user_id,
            provider: key,
            activity_id: id,
            origin: StreamOrigin::Archive,
            source_ref: None,
            streams: &two_samples(),
            synced_at: now,
        })
        .await
        .unwrap();
    repos
        .activity_route_tracks
        .upsert_route_track(
            &tenant,
            user_id,
            key,
            id,
            &StoredRouteTrack::Drawn {
                source: "streams".to_owned(),
                track_json: LEGACY_TRACK.to_owned(),
            },
        )
        .await
        .unwrap();
    repos
        .pushed_data
        .keep_file(&tenant, user_id, key, id, LEGACY_FILE, now)
        .await
        .unwrap();
    let thread = repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant,
            "Morning run",
            "gemini-2.0-flash",
            None,
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(
        repos
            .activity_conversations
            .link_activity_conversation(
                &tenant,
                user_id,
                key,
                id,
                &thread,
                TransportPolicy::AnyTransport
            )
            .await
            .unwrap(),
        "premise: the legacy workout's thread is linked"
    );
    repos
        .personal_bests
        .record_activity_scan(user_id, tenant, key, id, now)
        .await
        .unwrap();
    assert!(
        repos
            .personal_bests
            .record_personal_best(
                user_id,
                tenant,
                &PersonalBest {
                    distance: "5k".to_owned(),
                    elapsed_seconds: BEST_SECONDS,
                    provider: key.to_owned(),
                    activity_id: id.to_owned(),
                    achieved_at: now - Elapsed::days(2),
                },
            )
            .await
            .unwrap(),
        "premise: the legacy workout holds a personal best"
    );
    repos
        .route_summaries
        .upsert_route_summary(tenant, user_id, id, ROUTE_HASH, "{}", "[]")
        .await
        .unwrap();
    // The athlete said the run was in no pair of theirs.
    repos
        .athlete_gear
        .declare_gear_attribution(
            user_id,
            &GearAttribution {
                key: ActivityGearKey {
                    provider: key.to_owned(),
                    activity_id: id.to_owned(),
                },
                gear_id: None,
                source: AttributionSource::Declared,
                start_date: now - Elapsed::days(2),
                distance_meters: 5_000.0,
            },
            &[],
        )
        .await
        .unwrap();
    thread
}

/// The athlete's cached row of `id`, read as every list reads it.
async fn cached_row(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
) -> Option<CachedActivityRow> {
    let now = Timestamp::now();
    repos
        .activity_cache
        .get_cached_activity_rows(
            user_id,
            &tenant,
            &CachedRowsQuery::window(now - Elapsed::days(30), now + Elapsed::days(1), 100),
        )
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.provider == APPLE.as_str() && row.activity.id() == id)
}

/// What is filed under `id`, one flag per table: samples, route read,
/// pushed file, conversation link, best-effort scan, personal best, route
/// summary, gear attribution.
async fn rows_under(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
) -> [(&'static str, bool); 8] {
    let key = APPLE.as_str();
    let now = Timestamp::now();
    [
        (
            "activity_streams",
            repos
                .activity_streams
                .get_activity_streams(&tenant, user_id, key, id)
                .await
                .unwrap()
                .is_some(),
        ),
        (
            "activity_route_tracks",
            repos
                .activity_route_tracks
                .get_route_track(&tenant, user_id, key, id)
                .await
                .unwrap()
                .is_some(),
        ),
        (
            "pushed_activity_files",
            repos
                .pushed_data
                .kept_file(&tenant, user_id, key, id)
                .await
                .unwrap()
                .is_some(),
        ),
        (
            "activity_conversations",
            repos
                .activity_conversations
                .get_activity_conversation(&tenant, user_id, key, id)
                .await
                .unwrap()
                .is_some(),
        ),
        (
            "best_effort_scans",
            repos
                .personal_bests
                .is_activity_scanned(user_id, tenant, key, id)
                .await
                .unwrap(),
        ),
        (
            "personal_best_efforts",
            repos
                .personal_bests
                .personal_bests(user_id, tenant)
                .await
                .unwrap()
                .iter()
                .any(|best| best.provider == key && best.activity_id == id),
        ),
        (
            "route_summaries",
            repos
                .route_summaries
                .get_route_summary(tenant, user_id, id, ROUTE_HASH)
                .await
                .unwrap()
                .is_some(),
        ),
        (
            "activity_gear",
            repos
                .athlete_gear
                .list_gear_attributions(user_id, now - Elapsed::days(30), now + Elapsed::days(1))
                .await
                .unwrap()
                .iter()
                .any(|held| held.key.provider == key && held.key.activity_id == id),
        ),
    ]
}

/// Assert the keyed workout's cached `row` carries the legacy row's place
/// and stored detail.
fn assert_carried(row: Option<CachedActivityRow>, when: &str) {
    let row = row.unwrap_or_else(|| panic!("bug: {when}: the keyed workout is not served"));
    assert_eq!(
        row.place.as_ref().map(|place| place.id.as_str()),
        Some(PLACE_ID),
        "bug: {when}: the keyed row lost the legacy row's place"
    );
    assert!(
        row.detail_read,
        "bug: {when}: the keyed row lost the legacy row's stored detail"
    );
    assert_eq!(
        row.activity.description(),
        Some("Hill repeats"),
        "bug: {when}: the keyed row serves another detail than the legacy row stored"
    );
}

/// Assert what [`seed_rows_beside`] filed is served under `id` as it was
/// seeded: the thread `thread` linked, the drawn track, the pushed file, the
/// two samples and the 5 km best of [`BEST_SECONDS`] naming `id`.
async fn assert_seeded_values_under(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
    thread: &str,
    when: &str,
) {
    let key = APPLE.as_str();
    assert_eq!(
        repos
            .activity_conversations
            .get_activity_conversation(&tenant, user_id, key, id)
            .await
            .unwrap()
            .as_deref(),
        Some(thread),
        "bug: {when}: the activity opens another thread than the athlete's"
    );
    assert!(
        matches!(
            repos.activity_route_tracks.get_route_track(&tenant, user_id, key, id).await.unwrap(),
            Some(StoredRouteTrack::Drawn { track_json, .. }) if track_json == LEGACY_TRACK
        ),
        "bug: {when}: the drawn track is not the one stored"
    );
    assert_eq!(
        repos
            .pushed_data
            .kept_file(&tenant, user_id, key, id)
            .await
            .unwrap()
            .as_deref(),
        Some(LEGACY_FILE),
        "bug: {when}: the pushed file is not the one kept"
    );
    assert_eq!(
        repos
            .activity_streams
            .get_activity_streams(&tenant, user_id, key, id)
            .await
            .unwrap()
            .map(|samples| samples.timestamps.len()),
        Some(2),
        "bug: {when}: the samples are not the ones stored"
    );
    let bests = repos
        .personal_bests
        .personal_bests(user_id, tenant)
        .await
        .unwrap();
    assert!(
        bests.iter().any(|best| best.distance == "5k"
            && (best.elapsed_seconds - BEST_SECONDS).abs() < f64::EPSILON
            && best.activity_id == id),
        "bug: {when}: the 5 km best is not the one set, naming {id}: {bests:?}"
    );
}

/// The re-key moves everything kept beside a legacy workout to its keyed
/// id, in the step that projects the keyed record: the keyed cached row
/// carries the legacy row's place and stored detail, and its samples, route
/// read, conversation link, best-effort scan, personal best and route
/// summary are reachable under the keyed id, none left on the legacy one.
/// The athlete's gear choice follows too, handed to the keyed copy when the
/// legacy one is retracted.
/// Projecting the keyed record again, long after the legacy one went,
/// changes none of it.
#[tokio::test]
async fn a_re_key_moves_the_rows_kept_beside_a_legacy_workout_to_its_keyed_id() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let records: Arc<dyn ActivityRecordStore> = Arc::new(memory_records());
    let legacy = ActivityId::parse("apple-2222222222222222").unwrap();
    let workout = legacy_workout(scope, &legacy);
    records
        .upsert(&scope, slice::from_ref(&workout))
        .await
        .unwrap();
    repos
        .activity_cache
        .upsert_activities(
            user_id,
            &tenant_id,
            APPLE.as_str(),
            slice::from_ref(&workout.activity),
        )
        .await
        .unwrap();
    let thread = seed_rows_beside(repos, tenant_id, user_id, legacy.as_str()).await;
    for (table, held) in rows_under(repos, tenant_id, user_id, legacy.as_str()).await {
        assert!(held, "premise: the legacy workout holds a row in {table}");
    }
    let worker = rekeying_worker(&resources, &records);

    let tick = worker.run().await.unwrap();

    assert_eq!(
        tick.legacy_apple.map(|page| page.rekeyed),
        Some(1),
        "premise: the tick re-keys the legacy workout"
    );
    let keyed = records
        .list(&scope, &RecordQuery::all(PageReq::first(10)))
        .await
        .unwrap()
        .items
        .into_iter()
        .next()
        .unwrap();
    let keyed_id = keyed.activity_id.to_string();
    assert_ne!(keyed_id, legacy.as_str(), "premise: the record moved");
    assert_carried(
        cached_row(repos, tenant_id, user_id, &keyed_id).await,
        "after the re-key",
    );
    assert!(
        cached_row(repos, tenant_id, user_id, legacy.as_str())
            .await
            .is_none(),
        "bug: the legacy row is still served"
    );
    for (table, held) in rows_under(repos, tenant_id, user_id, &keyed_id).await {
        assert!(held, "bug: {table} holds nothing under the keyed id");
    }
    assert_seeded_values_under(
        repos,
        tenant_id,
        user_id,
        &keyed_id,
        &thread,
        "after the re-key",
    )
    .await;
    for (table, held) in rows_under(repos, tenant_id, user_id, legacy.as_str()).await {
        assert!(!held, "bug: {table} still holds a row under the legacy id");
    }

    // A later import projects the keyed record again; its legacy id stays on
    // it as the alias, and nothing is left under it to move.
    assert_eq!(
        repos
            .provider_data
            .move_replaced_activities(
                user_id,
                &tenant_id,
                APPLE.as_str(),
                &[ReplacedActivity {
                    replaced_id: legacy.as_str(),
                    replacing_id: &keyed_id,
                }],
            )
            .await
            .unwrap(),
        0,
        "bug: a move after the legacy workout went still writes rows"
    );
    CachedActivitiesSink::new(Arc::clone(&resources))
        .project(&scope, APPLE, slice::from_ref(&keyed), &[None])
        .await
        .unwrap();
    assert_carried(
        cached_row(repos, tenant_id, user_id, &keyed_id).await,
        "after projecting the keyed record again",
    );
    for (table, held) in rows_under(repos, tenant_id, user_id, &keyed_id).await {
        assert!(
            held,
            "bug: projecting the keyed record again lost its row in {table}"
        );
    }
    assert_seeded_values_under(
        repos,
        tenant_id,
        user_id,
        &keyed_id,
        &thread,
        "after projecting the keyed record again",
    )
    .await;
}

/// Cache the workout `id` as a v0.27 Apple import stored it, and file
/// everything [`seed_rows_beside`] keeps beside it. Answers its thread.
async fn seed_workout_with_rows(
    repos: &RepositoryRegistry,
    scope: Scope,
    tenant_id: TenantId,
    user_id: Uuid,
    id: &ActivityId,
) -> String {
    repos
        .activity_cache
        .upsert_activities(
            user_id,
            &tenant_id,
            APPLE.as_str(),
            slice::from_ref(&legacy_workout(scope, id).activity),
        )
        .await
        .unwrap();
    let thread = seed_rows_beside(repos, tenant_id, user_id, id.as_str()).await;
    for (table, held) in rows_under(repos, tenant_id, user_id, id.as_str()).await {
        assert!(held, "premise: the workout holds a row in {table}");
    }
    thread
}

/// The athlete erasing a workout deletes everything kept beside it, the
/// conversation itself excepted: its samples, route read, pushed file,
/// conversation link, best-effort scan, route summary, gear choice and the
/// personal best its run set, which stops being served. The athlete's other
/// runs are measured again for that best: their scans and the walk of their
/// history go.
#[tokio::test]
async fn erasing_a_workout_deletes_every_row_kept_beside_it() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let key = APPLE.as_str();
    let erased = ActivityId::parse("apple-3333333333333333").unwrap();
    let thread = seed_workout_with_rows(repos, scope, tenant_id, user_id, &erased).await;
    let other_run = "apple-4444444444444444";
    repos
        .personal_bests
        .record_activity_scan(user_id, tenant_id, key, other_run, Timestamp::now())
        .await
        .unwrap();
    repos
        .personal_bests
        .save_personal_best_seed(
            user_id,
            tenant_id,
            "strava",
            &PersonalBestSeed {
                cursor_before: None,
                completed_at: Some(Timestamp::now()),
            },
        )
        .await
        .unwrap();

    CachedActivitiesSink::new(Arc::clone(&resources))
        .retract(
            &scope,
            APPLE,
            Some(slice::from_ref(&erased)),
            RetractReason::Erased,
        )
        .await
        .unwrap();

    assert!(
        cached_row(repos, tenant_id, user_id, erased.as_str())
            .await
            .is_none(),
        "bug: the erased workout is still served"
    );
    for (table, held) in rows_under(repos, tenant_id, user_id, erased.as_str()).await {
        assert!(
            !held,
            "bug: {table} still holds a row of the erased workout"
        );
    }
    assert!(
        repos
            .chat
            .get_conversation(&thread, &user_id.to_string(), tenant_id)
            .await
            .unwrap()
            .is_some(),
        "bug: erasing the workout deleted the athlete's conversation"
    );
    assert!(
        !repos
            .personal_bests
            .is_activity_scanned(user_id, tenant_id, key, other_run)
            .await
            .unwrap(),
        "bug: another run stays scanned, so nothing sets the erased best again"
    );
    assert_eq!(
        repos
            .personal_bests
            .personal_best_seed(user_id, tenant_id, "strava")
            .await
            .unwrap(),
        None,
        "bug: the history walk stays complete, so it never measures the runs again"
    );
}

/// A move onto an id that already holds rows (a projection that stopped
/// between caching the keyed row and moving, retried after something wrote
/// under the keyed id) keeps the athlete's: the drawn track over a read that
/// drew none, and the older conversation link. Elsewhere the keyed id keeps
/// its own row. Nothing stays under the legacy id.
#[tokio::test]
async fn a_move_onto_an_id_holding_rows_keeps_the_athletes_and_leaves_nothing_behind() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let key = APPLE.as_str();
    let legacy = ActivityId::parse("apple-5555555555555555").unwrap();
    let keyed = "apple-keyed-5555";
    let thread = seed_workout_with_rows(repos, scope, tenant_id, user_id, &legacy).await;
    let now = Timestamp::now();
    let mut three = two_samples();
    three.timestamps.push(2);
    three.heart_rate = Some(vec![Some(140), Some(141), Some(142)]);
    repos
        .activity_streams
        .upsert_activity_streams(&ActivityStreamsWrite {
            tenant_id: &tenant_id,
            user_id,
            provider: key,
            activity_id: keyed,
            origin: StreamOrigin::Archive,
            source_ref: None,
            streams: &three,
            synced_at: now,
        })
        .await
        .unwrap();
    repos
        .activity_route_tracks
        .upsert_route_track(
            &tenant_id,
            user_id,
            key,
            keyed,
            &StoredRouteTrack::Unavailable {
                source: "streams".to_owned(),
                reason: "no_gps".to_owned(),
                expires_at: None,
            },
        )
        .await
        .unwrap();
    repos
        .pushed_data
        .keep_file(&tenant_id, user_id, key, keyed, b"keyed-fit", now)
        .await
        .unwrap();
    let keyed_thread = repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant_id,
            "Morning run",
            "gemini-2.0-flash",
            None,
            None,
        )
        .await
        .unwrap()
        .id;
    repos
        .activity_conversations
        .link_activity_conversation(
            &tenant_id,
            user_id,
            key,
            keyed,
            &keyed_thread,
            TransportPolicy::AnyTransport,
        )
        .await
        .unwrap();
    repos
        .personal_bests
        .record_activity_scan(user_id, tenant_id, key, keyed, now)
        .await
        .unwrap();
    repos
        .route_summaries
        .upsert_route_summary(
            tenant_id,
            user_id,
            keyed,
            ROUTE_HASH,
            r#"{"keyed":true}"#,
            "[]",
        )
        .await
        .unwrap();

    repos
        .provider_data
        .move_replaced_activities(
            user_id,
            &tenant_id,
            key,
            &[ReplacedActivity {
                replaced_id: legacy.as_str(),
                replacing_id: keyed,
            }],
        )
        .await
        .unwrap();

    assert!(
        matches!(
            repos.activity_route_tracks.get_route_track(&tenant_id, user_id, key, keyed).await.unwrap(),
            Some(StoredRouteTrack::Drawn { track_json, .. }) if track_json == LEGACY_TRACK
        ),
        "bug: a read that drew no line beat the drawn track"
    );
    assert_eq!(
        repos
            .activity_conversations
            .get_activity_conversation(&tenant_id, user_id, key, keyed)
            .await
            .unwrap(),
        Some(thread),
        "bug: a newer link beat the thread the athlete opened first"
    );
    assert!(
        repos
            .chat
            .get_conversation(&keyed_thread, &user_id.to_string(), tenant_id)
            .await
            .unwrap()
            .is_some(),
        "bug: the yielding link took its conversation with it"
    );
    assert_eq!(
        repos
            .activity_streams
            .get_activity_streams(&tenant_id, user_id, key, keyed)
            .await
            .unwrap()
            .map(|samples| samples.timestamps.len()),
        Some(3),
        "bug: the keyed id lost its own samples"
    );
    assert_eq!(
        repos
            .pushed_data
            .kept_file(&tenant_id, user_id, key, keyed)
            .await
            .unwrap()
            .as_deref(),
        Some(&b"keyed-fit"[..]),
        "bug: the keyed id lost its own pushed file"
    );
    let (terrain, _) = repos
        .route_summaries
        .get_route_summary(tenant_id, user_id, keyed, ROUTE_HASH)
        .await
        .unwrap()
        .expect("bug: the keyed id lost its route summary");
    assert_eq!(
        serde_json::from_str::<Value>(&terrain).unwrap(),
        json!({"keyed": true}),
        "bug: the keyed id's route summary was replaced"
    );
    for (table, held) in rows_under(repos, tenant_id, user_id, legacy.as_str()).await {
        // The gear choice is handed over by the legacy record's retraction.
        if table != "activity_gear" {
            assert!(!held, "bug: {table} still holds a row under the legacy id");
        }
    }
}

/// A route summary keeps no provider column, so one under an id another
/// provider's activity also holds may be that activity's: an Apple move or
/// erasure of the same id string leaves it alone.
#[tokio::test]
async fn a_route_summary_another_providers_activity_may_own_is_neither_moved_nor_erased() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let shared = "upload-7777";
    let keyed = "apple-keyed-7777";
    let ride = ActivityBuilder::new(
        shared,
        "Lunch ride",
        SportType::Ride,
        Timestamp::now() - Elapsed::days(1),
        3600,
        "strava",
    )
    .distance_meters(20_000.0)
    .build();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant_id, "strava", slice::from_ref(&ride))
        .await
        .unwrap();
    repos
        .route_summaries
        .upsert_route_summary(tenant_id, user_id, shared, ROUTE_HASH, "{}", "[]")
        .await
        .unwrap();
    let summary_under = move |id: &'static str| async move {
        repos
            .route_summaries
            .get_route_summary(tenant_id, user_id, id, ROUTE_HASH)
            .await
            .unwrap()
            .is_some()
    };

    repos
        .provider_data
        .move_replaced_activities(
            user_id,
            &tenant_id,
            APPLE.as_str(),
            &[ReplacedActivity {
                replaced_id: shared,
                replacing_id: keyed,
            }],
        )
        .await
        .unwrap();
    assert!(
        summary_under(shared).await && !summary_under(keyed).await,
        "bug: an Apple move took the summary another provider's activity may own"
    );
    repos
        .provider_data
        .erase_provider_activities(
            user_id,
            &tenant_id,
            APPLE.as_str(),
            &[shared],
            &[APPLE.as_str()],
        )
        .await
        .unwrap();
    assert!(
        summary_under(shared).await,
        "bug: an Apple erasure deleted the summary another provider's activity may own"
    );
}

/// A mirror's copy of a run and the grant's share its id and its best-effort
/// key: erasing one copy leaves the best and scan the run set while the other
/// copy is served, and erasing the last copy takes them.
#[tokio::test]
async fn erasing_one_copy_of_a_run_keeps_its_best_while_another_copy_is_served() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let run_id = "88880001";
    let cache = move |key: &'static str| async move {
        let run = ActivityBuilder::new(
            run_id,
            "Tempo",
            SportType::Run,
            Timestamp::now() - Elapsed::days(1),
            1800,
            key,
        )
        .distance_meters(5_000.0)
        .build();
        repos
            .activity_cache
            .upsert_activities(user_id, &tenant_id, key, slice::from_ref(&run))
            .await
            .unwrap();
    };
    cache("strava").await;
    cache("sciotte").await;
    repos
        .personal_bests
        .record_activity_scan(user_id, tenant_id, "strava", run_id, Timestamp::now())
        .await
        .unwrap();
    repos
        .personal_bests
        .record_personal_best(
            user_id,
            tenant_id,
            &PersonalBest {
                distance: "5k".to_owned(),
                elapsed_seconds: BEST_SECONDS,
                provider: "strava".to_owned(),
                activity_id: run_id.to_owned(),
                achieved_at: Timestamp::now() - Elapsed::days(1),
            },
        )
        .await
        .unwrap();
    let erase = move |key: &'static str| async move {
        repos
            .provider_data
            .erase_provider_activities(user_id, &tenant_id, key, &[run_id], &same_service_keys(key))
            .await
            .unwrap();
        assert!(
            repos
                .activity_cache
                .get_cached_activity(user_id, &tenant_id, key, run_id)
                .await
                .unwrap()
                .is_none(),
            "bug: the erasure left the erased copy's cached row under {key}"
        );
        let best = repos
            .personal_bests
            .personal_bests(user_id, tenant_id)
            .await
            .unwrap()
            .iter()
            .any(|best| best.activity_id == run_id);
        let scanned = repos
            .personal_bests
            .is_activity_scanned(user_id, tenant_id, "strava", run_id)
            .await
            .unwrap();
        (best, scanned)
    };

    assert_eq!(
        erase("strava").await,
        (true, true),
        "bug: erasing the grant's copy took the best or scan the session's copy still serves"
    );
    // The grant's copy read again, so the session's copy is not the last.
    cache("strava").await;
    assert_eq!(
        erase("sciotte").await,
        (true, true),
        "bug: erasing the session's copy took the best or scan the grant's copy still serves"
    );
    assert_eq!(
        erase("strava").await,
        (false, false),
        "bug: erasing the last copy of the run left its best or scan behind"
    );
}

/// Cache the 5k run `run_id` under each of `keys`, as the grant's read and
/// the athlete's imported export both hold it, and record its scan and its
/// personal best under `best_key`.
async fn seed_run_held_under(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    run_id: &str,
    keys: &[&str],
    best_key: &str,
) {
    for &key in keys {
        let run = ActivityBuilder::new(
            run_id,
            "Tempo",
            SportType::Run,
            Timestamp::now() - Elapsed::days(1),
            1800,
            key,
        )
        .distance_meters(5_000.0)
        .build();
        repos
            .activity_cache
            .upsert_activities(user_id, &tenant_id, key, slice::from_ref(&run))
            .await
            .unwrap();
    }
    repos
        .personal_bests
        .record_activity_scan(user_id, tenant_id, best_key, run_id, Timestamp::now())
        .await
        .unwrap();
    repos
        .personal_bests
        .record_personal_best(
            user_id,
            tenant_id,
            &PersonalBest {
                distance: "5k".to_owned(),
                elapsed_seconds: BEST_SECONDS,
                provider: best_key.to_owned(),
                activity_id: run_id.to_owned(),
                achieved_at: Timestamp::now() - Elapsed::days(1),
            },
        )
        .await
        .unwrap();
}

/// Whether the best naming `run_id` is still served, and whether its scan
/// under `best_key` still stands.
async fn best_and_scan(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    run_id: &str,
    best_key: &str,
) -> (bool, bool) {
    let best = repos
        .personal_bests
        .personal_bests(user_id, tenant_id)
        .await
        .unwrap()
        .iter()
        .any(|best| best.activity_id == run_id);
    let scanned = repos
        .personal_bests
        .is_activity_scanned(user_id, tenant_id, best_key, run_id)
        .await
        .unwrap();
    (best, scanned)
}

/// A run held under the grant's key and the imported export's shares one id
/// but not one best-effort key: the best and scan are recorded under one of
/// them, and the copy erased last may be the other. Erasing the last copy
/// takes them whichever key they name; erasing the first keeps them while
/// the other copy is served.
#[tokio::test]
async fn erasing_the_last_copy_of_a_run_takes_its_best_whichever_key_recorded_it() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    // (the best's key, the copy erased first, the copy erased last)
    let cases = [
        ("strava", "strava", "strava_archive", "88880101"),
        ("strava_archive", "strava_archive", "strava", "88880102"),
    ];
    for (best_key, first, last, run_id) in cases {
        seed_run_held_under(repos, tenant_id, user_id, run_id, &[first, last], best_key).await;
        let id = ActivityId::parse(run_id).unwrap();
        let erase = |key: &'static str| {
            let id = id.clone();
            async move {
                erase_activities(
                    repos,
                    tenant_id,
                    user_id,
                    SourceKey::parse(key).unwrap(),
                    slice::from_ref(&id),
                )
                .await
                .unwrap();
            }
        };

        erase(first).await;
        assert_eq!(
            best_and_scan(repos, tenant_id, user_id, run_id, best_key).await,
            (true, true),
            "bug: erasing the {first} copy took the best or scan the {last} copy still serves"
        );
        assert!(
            repos
                .activity_cache
                .get_cached_activity(user_id, &tenant_id, first, run_id)
                .await
                .unwrap()
                .is_none(),
            "bug: erasing the {first} copy left it served"
        );
        erase(last).await;
        assert_eq!(
            best_and_scan(repos, tenant_id, user_id, run_id, best_key).await,
            (false, false),
            "bug: erasing the last copy ({last}) left the best or scan recorded under {best_key}"
        );
    }
}

/// The table an erasure's transaction reaches after the cached row's delete
/// and the route read's, renamed away so that statement fails mid-way, as a
/// store failure would, and named back.
const HIDE_ROUTE_SUMMARIES: &str = "ALTER TABLE route_summaries RENAME TO route_summaries_held";
const RESTORE_ROUTE_SUMMARIES: &str = "ALTER TABLE route_summaries_held RENAME TO route_summaries";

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

/// A provider's deletion takes the cached row and what is kept beside it in
/// one transaction: when the erasure fails after the row's delete ran, the
/// activity is still served whole, with its route read, personal best and
/// scan, and erasing it again, as Strava's redelivery of a refused event
/// does, finishes all of it. Retracting the row on its own first would leave
/// the row gone and the best served with nothing to erase it again.
#[tokio::test]
async fn a_failed_erasure_leaves_the_served_activity_whole_and_the_next_erase_finishes() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let run_id = "88880201";
    let key = "strava";
    seed_run_held_under(repos, tenant_id, user_id, run_id, &[key], key).await;
    repos
        .activity_route_tracks
        .upsert_route_track(
            &tenant_id,
            user_id,
            key,
            run_id,
            &StoredRouteTrack::Drawn {
                source: "streams".to_owned(),
                track_json: LEGACY_TRACK.to_owned(),
            },
        )
        .await
        .unwrap();
    let records: Arc<dyn ActivityRecordStore> = Arc::new(memory_records());
    let store = BarrageLiveStore::new(
        Arc::clone(&records),
        None,
        Arc::new(LiveCacheSink::new(Arc::clone(repos))),
        Arc::clone(repos),
    );
    let route_read = move || async move {
        repos
            .activity_route_tracks
            .get_route_track(&tenant_id, user_id, key, run_id)
            .await
            .unwrap()
            .is_some()
    };

    on_database(&resources, HIDE_ROUTE_SUMMARIES).await;
    let failed = store.erase(user_id, tenant_id, key, run_id).await;
    on_database(&resources, RESTORE_ROUTE_SUMMARIES).await;
    assert!(
        failed.is_err(),
        "premise: the erasure fails, and the erase says so"
    );
    assert!(
        repos
            .activity_cache
            .get_cached_activity(user_id, &tenant_id, key, run_id)
            .await
            .unwrap()
            .is_some(),
        "bug: a failed erasure left the deleted activity's row gone, its best served"
    );
    assert_eq!(
        best_and_scan(repos, tenant_id, user_id, run_id, key).await,
        (true, true),
        "bug: a failed erasure left the served activity stripped of its best and scan"
    );
    assert!(
        route_read().await,
        "bug: a failed erasure left the served activity stripped of its route read"
    );

    store.erase(user_id, tenant_id, key, run_id).await.unwrap();
    assert!(
        repos
            .activity_cache
            .get_cached_activity(user_id, &tenant_id, key, run_id)
            .await
            .unwrap()
            .is_none(),
        "bug: the repeated erase left the deleted activity served"
    );
    assert_eq!(
        best_and_scan(repos, tenant_id, user_id, run_id, key).await,
        (false, false),
        "bug: the repeated erase left the deleted run's best or scan"
    );
    assert!(
        !route_read().await,
        "bug: the repeated erase left the deleted run's route read"
    );
}

/// What an erasure reaches is bounded to the erased run of the erased
/// service: another run's best at another distance, another service's best
/// whose run carries the same id string (its cached row gone, as retention
/// or an eviction leaves it), and another athlete's best under the same id
/// all stand.
#[tokio::test]
async fn erasing_a_run_leaves_every_neighbours_best() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let (other_user, other_tenant) = seed_athlete(repos).await;
    let run_id = "88880301";
    let neighbour_run = "88880302";
    seed_run_held_under(repos, tenant_id, user_id, run_id, &["strava"], "strava").await;
    let best = |distance: &str, provider: &str, activity_id: &str| PersonalBest {
        distance: distance.to_owned(),
        elapsed_seconds: BEST_SECONDS,
        provider: provider.to_owned(),
        activity_id: activity_id.to_owned(),
        achieved_at: Timestamp::now() - Elapsed::days(3),
    };
    for neighbour in [
        best("10k", "strava", neighbour_run),
        best("half_marathon", "garmin", run_id),
    ] {
        repos
            .personal_bests
            .record_personal_best(user_id, tenant_id, &neighbour)
            .await
            .unwrap();
    }
    repos
        .personal_bests
        .record_personal_best(other_user, other_tenant, &best("5k", "strava", run_id))
        .await
        .unwrap();

    erase_activities(
        repos,
        tenant_id,
        user_id,
        SourceKey::parse("strava").unwrap(),
        &[ActivityId::parse(run_id).unwrap()],
    )
    .await
    .unwrap();

    let standing: Vec<(String, String, String)> = repos
        .personal_bests
        .personal_bests(user_id, tenant_id)
        .await
        .unwrap()
        .into_iter()
        .map(|best| (best.distance, best.provider, best.activity_id))
        .collect();
    let stands = |distance: &str, provider: &str, activity_id: &str| {
        standing
            .iter()
            .any(|(d, p, a)| d == distance && p == provider && a == activity_id)
    };
    assert!(
        !stands("5k", "strava", run_id),
        "premise: the erased run's own best goes"
    );
    assert!(
        stands("10k", "strava", neighbour_run),
        "bug: erasing a run took another run's best at another distance"
    );
    assert!(
        stands("half_marathon", "garmin", run_id),
        "bug: erasing a Strava run took a Garmin run's best that shares its id string"
    );
    assert!(
        repos
            .personal_bests
            .personal_bests(other_user, other_tenant)
            .await
            .unwrap()
            .iter()
            .any(|best| best.activity_id == run_id),
        "bug: erasing a run took another athlete's best under the same id"
    );
}

/// A conversation of the athlete's in `tenant`, titled like an activity's.
async fn new_thread(repos: &RepositoryRegistry, tenant: TenantId, user_id: Uuid) -> String {
    repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant,
            "Morning run",
            "gemini-2.0-flash",
            None,
            None,
        )
        .await
        .unwrap()
        .id
}

/// Link `thread` to the Apple activity `id` under `policy`.
async fn link_thread(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
    thread: &str,
    policy: TransportPolicy,
) {
    assert!(
        repos
            .activity_conversations
            .link_activity_conversation(&tenant, user_id, APPLE.as_str(), id, thread, policy)
            .await
            .unwrap(),
        "premise: the thread is linked to {id}"
    );
}

/// The terms every reader holds `thread` to, read as the chat routes read
/// them.
async fn policy_of(
    resources: &Arc<ServerContext>,
    tenant: TenantId,
    thread: &str,
) -> TransportPolicy {
    thread_policy(&**resources, &tenant, thread).await.unwrap()
}

/// A thread opened from a first-party-only activity stays first-party once
/// the athlete erases the activity: the link to the erased id goes, the
/// conversation's mark stays. Two activities linked to the one thread, both
/// erased, complete the erase.
#[tokio::test]
async fn a_first_party_only_thread_stays_first_party_once_its_activity_is_erased() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let erased = ActivityId::parse("apple-6666666666666666").unwrap();
    let twin = ActivityId::parse("apple-7777777777777777").unwrap();
    let thread = seed_workout_with_rows(repos, scope, tenant_id, user_id, &erased).await;
    repos
        .activity_cache
        .upsert_activities(
            user_id,
            &tenant_id,
            APPLE.as_str(),
            slice::from_ref(&legacy_workout(scope, &twin).activity),
        )
        .await
        .unwrap();
    for id in [&erased, &twin] {
        link_thread(
            repos,
            tenant_id,
            user_id,
            id.as_str(),
            &thread,
            TransportPolicy::FirstPartyOnly,
        )
        .await;
    }
    assert_eq!(
        policy_of(&resources, tenant_id, &thread).await,
        TransportPolicy::FirstPartyOnly,
        "premise: the thread is held to its activity's terms"
    );

    CachedActivitiesSink::new(Arc::clone(&resources))
        .retract(
            &scope,
            APPLE,
            Some(&[erased.clone(), twin.clone()][..]),
            RetractReason::Erased,
        )
        .await
        .unwrap();

    for id in [&erased, &twin] {
        assert_eq!(
            repos
                .activity_conversations
                .get_activity_conversation(&tenant_id, user_id, APPLE.as_str(), id.as_str())
                .await
                .unwrap(),
            None,
            "bug: the erased activity {} still opens the thread",
            id.as_str()
        );
    }
    assert!(
        repos
            .chat
            .get_conversation(&thread, &user_id.to_string(), tenant_id)
            .await
            .unwrap()
            .is_some(),
        "bug: erasing the activity deleted the athlete's conversation"
    );
    assert_eq!(
        policy_of(&resources, tenant_id, &thread).await,
        TransportPolicy::FirstPartyOnly,
        "bug: erasing a first-party-only activity opened its thread to external readers"
    );
}

/// A move whose replacing activity holds a newer first-party-only link
/// yields that link to the replaced activity's older thread; the yielding
/// thread stays first-party, and the thread that moves keeps its own terms.
#[tokio::test]
async fn a_first_party_only_thread_whose_link_yields_on_a_move_stays_first_party() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let key = APPLE.as_str();
    let legacy = ActivityId::parse("apple-8888888888888888").unwrap();
    let keyed = "apple-keyed-8888";
    let thread = seed_workout_with_rows(repos, scope, tenant_id, user_id, &legacy).await;
    let keyed_thread = new_thread(repos, tenant_id, user_id).await;
    link_thread(
        repos,
        tenant_id,
        user_id,
        keyed,
        &keyed_thread,
        TransportPolicy::FirstPartyOnly,
    )
    .await;

    repos
        .provider_data
        .move_replaced_activities(
            user_id,
            &tenant_id,
            key,
            &[ReplacedActivity {
                replaced_id: legacy.as_str(),
                replacing_id: keyed,
            }],
        )
        .await
        .unwrap();

    assert_eq!(
        repos
            .activity_conversations
            .get_activity_conversation(&tenant_id, user_id, key, keyed)
            .await
            .unwrap(),
        Some(thread.clone()),
        "premise: the newer link yielded to the thread the athlete opened first"
    );
    assert_eq!(
        policy_of(&resources, tenant_id, &keyed_thread).await,
        TransportPolicy::FirstPartyOnly,
        "bug: the yielding link opened its first-party-only thread to external readers"
    );
    assert_eq!(
        policy_of(&resources, tenant_id, &thread).await,
        TransportPolicy::AnyTransport,
        "bug: the moved thread took the yielding thread's terms"
    );
}

/// A move onto an activity that keeps its own older link deletes the
/// replaced activity's newer first-party-only link; that thread stays
/// first-party.
#[tokio::test]
async fn a_first_party_only_thread_left_behind_by_a_move_stays_first_party() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let key = APPLE.as_str();
    let legacy = ActivityId::parse("apple-9999999999999999").unwrap();
    let keyed = "apple-keyed-9999";
    let keyed_thread = new_thread(repos, tenant_id, user_id).await;
    link_thread(
        repos,
        tenant_id,
        user_id,
        keyed,
        &keyed_thread,
        TransportPolicy::AnyTransport,
    )
    .await;
    let thread = seed_workout_with_rows(repos, scope, tenant_id, user_id, &legacy).await;
    link_thread(
        repos,
        tenant_id,
        user_id,
        legacy.as_str(),
        &thread,
        TransportPolicy::FirstPartyOnly,
    )
    .await;

    repos
        .provider_data
        .move_replaced_activities(
            user_id,
            &tenant_id,
            key,
            &[ReplacedActivity {
                replaced_id: legacy.as_str(),
                replacing_id: keyed,
            }],
        )
        .await
        .unwrap();

    assert_eq!(
        repos
            .activity_conversations
            .get_activity_conversation(&tenant_id, user_id, key, keyed)
            .await
            .unwrap(),
        Some(keyed_thread),
        "premise: the replacing activity keeps its own older thread"
    );
    assert_eq!(
        repos
            .activity_conversations
            .get_activity_conversation(&tenant_id, user_id, key, legacy.as_str())
            .await
            .unwrap(),
        None,
        "bug: the replaced activity still opens its thread"
    );
    assert_eq!(
        policy_of(&resources, tenant_id, &thread).await,
        TransportPolicy::FirstPartyOnly,
        "bug: the replaced activity's link opened its first-party-only thread to external readers"
    );
}

/// The thread the Apple activity `id` opens, if any.
async fn opens(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
) -> Option<String> {
    repos
        .activity_conversations
        .get_activity_conversation(&tenant, user_id, APPLE.as_str(), id)
        .await
        .unwrap()
}

/// A thread opened from a first-party-only activity stays first-party
/// whichever way its link goes: unlinked by the view, re-targeted to another
/// thread, or purged with the provider's data; a later any-transport link
/// never lowers it. The mark is the conversation's, so no link delete
/// reaches it.
#[tokio::test]
async fn a_first_party_only_thread_stays_first_party_once_its_link_is_unlinked_retargeted_or_purged(
) {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let key = APPLE.as_str();
    let strict = TransportPolicy::FirstPartyOnly;

    let unlinked = new_thread(repos, tenant_id, user_id).await;
    link_thread(
        repos,
        tenant_id,
        user_id,
        "apple-unlinked",
        &unlinked,
        strict,
    )
    .await;
    repos
        .activity_conversations
        .unlink_activity_conversation(&tenant_id, user_id, key, "apple-unlinked")
        .await
        .unwrap();
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-unlinked").await,
        None,
        "premise: the view forgot the link"
    );
    assert_eq!(
        policy_of(&resources, tenant_id, &unlinked).await,
        strict,
        "bug: an unlinked first-party-only thread opened to external readers"
    );

    let retargeted = new_thread(repos, tenant_id, user_id).await;
    link_thread(
        repos,
        tenant_id,
        user_id,
        "apple-moved",
        &retargeted,
        strict,
    )
    .await;
    let successor = new_thread(repos, tenant_id, user_id).await;
    link_thread(repos, tenant_id, user_id, "apple-moved", &successor, strict).await;
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-moved").await,
        Some(successor),
        "premise: the activity's link moved to the successor thread"
    );
    assert_eq!(
        policy_of(&resources, tenant_id, &retargeted).await,
        strict,
        "bug: a re-targeted first-party-only thread opened to external readers"
    );

    let relinked = new_thread(repos, tenant_id, user_id).await;
    link_thread(repos, tenant_id, user_id, "apple-strict", &relinked, strict).await;
    link_thread(
        repos,
        tenant_id,
        user_id,
        "apple-open",
        &relinked,
        TransportPolicy::AnyTransport,
    )
    .await;
    assert_eq!(
        policy_of(&resources, tenant_id, &relinked).await,
        strict,
        "bug: an any-transport link lowered a first-party-only thread"
    );

    let purged = new_thread(repos, tenant_id, user_id).await;
    link_thread(repos, tenant_id, user_id, "apple-purged", &purged, strict).await;
    repos
        .provider_data
        .purge_user_provider_data(user_id, &tenant_id, key, PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-purged").await,
        None,
        "premise: the purge took the provider's links"
    );
    for (how, thread) in [
        ("unlinked", &unlinked),
        ("re-targeted", &retargeted),
        ("relinked", &relinked),
        ("purged", &purged),
    ] {
        assert!(
            repos
                .chat
                .get_conversation(thread, &user_id.to_string(), tenant_id)
                .await
                .unwrap()
                .is_some(),
            "bug: the {how} thread's conversation went with its link"
        );
        assert_eq!(
            policy_of(&resources, tenant_id, thread).await,
            strict,
            "bug: after the purge, the {how} first-party-only thread opened to external readers"
        );
    }
}

/// A thread an activity's view opened is about that activity, so it is never
/// adopted as the athlete's personal thread: not while linked, and not once
/// the activity is erased and its link gone, though the activity's terms let
/// it be read anywhere.
#[tokio::test]
async fn an_any_transport_activity_thread_is_not_adopted_as_the_personal_thread_once_its_activity_is_erased(
) {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let scope = Scope::new(Uuid::from(tenant_id), user_id);
    let owner = user_id.to_string();
    let erased = ActivityId::parse("apple-5555555555555555").unwrap();
    // Linked under the any-transport terms the seed writes.
    let thread = seed_workout_with_rows(repos, scope, tenant_id, user_id, &erased).await;
    assert_eq!(
        policy_of(&resources, tenant_id, &thread).await,
        TransportPolicy::AnyTransport,
        "premise: the thread is any-transport"
    );
    assert_eq!(
        repos
            .chat
            .latest_personal_conversation(&owner, tenant_id)
            .await
            .unwrap()
            .map(|conversation| conversation.id),
        None,
        "premise: a thread linked to its activity is not adopted"
    );

    erase_activities(repos, tenant_id, user_id, APPLE, slice::from_ref(&erased))
        .await
        .unwrap();

    assert_eq!(
        opens(repos, tenant_id, user_id, erased.as_str()).await,
        None,
        "premise: the erase took the activity's link"
    );
    assert!(
        repos
            .chat
            .get_conversation(&thread, &owner, tenant_id)
            .await
            .unwrap()
            .is_some(),
        "premise: the erase kept the athlete's conversation"
    );
    assert_eq!(
        repos
            .chat
            .latest_personal_conversation(&owner, tenant_id)
            .await
            .unwrap()
            .map(|conversation| conversation.id),
        None,
        "bug: an erased activity's thread became adoptable as the personal thread"
    );
    // The same kind of thread, opened from no activity, is the one adopted.
    let plain = new_thread(repos, tenant_id, user_id).await;
    assert_eq!(
        repos
            .chat
            .latest_personal_conversation(&owner, tenant_id)
            .await
            .unwrap()
            .map(|conversation| conversation.id),
        Some(plain),
        "premise: a thread opened from no activity is adopted"
    );
}

/// Link `thread` to the first-party-only Apple activity `id` the way a writer
/// that predates the conversation's marks does: the `activity_conversations`
/// row alone, `chat_conversations` untouched. A revision still serving while
/// a rollout migrates the schema writes exactly this.
async fn link_without_marks(
    resources: &ServerContext,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
    thread: &str,
) {
    link_without_marks_at(resources, tenant, user_id, id, thread, Timestamp::now()).await;
}

/// [`link_without_marks`], the link written at `at`: a move ranks two links
/// by when each was written.
async fn link_without_marks_at(
    resources: &ServerContext,
    tenant: TenantId,
    user_id: Uuid,
    id: &str,
    thread: &str,
    at: Timestamp,
) {
    const LINK: &str = "INSERT INTO activity_conversations \
         (tenant_id, user_id, provider, activity_id, conversation_id, created_at, first_party_only) \
         VALUES ($1, $2, $3, $4, $5, $6, TRUE)";
    let written = match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query(LINK)
            .bind(tenant.to_string())
            .bind(user_id.to_string())
            .bind(APPLE.as_str())
            .bind(id)
            .bind(thread)
            .bind(at)
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query(LINK)
            .bind(tenant.to_string())
            .bind(user_id.to_string())
            .bind(APPLE.as_str())
            .bind(id)
            .bind(thread)
            .bind(at)
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
    };
    assert_eq!(written, 1, "premise: the unmarked link to {id} is written");
}

/// The conversation's own marks: (`first_party_only`, `opened_from_activity`).
async fn marks_of(resources: &ServerContext, tenant: TenantId, thread: &str) -> (bool, bool) {
    const MARKS: &str = "SELECT first_party_only, opened_from_activity \
         FROM chat_conversations WHERE tenant_id = $1 AND id = $2";
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query_as(MARKS)
            .bind(tenant.to_string())
            .bind(thread)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query_as(MARKS)
            .bind(tenant.to_string())
            .bind(thread)
            .fetch_one(db.pool())
            .await
            .unwrap(),
    }
}

/// A first-party-only link whose writer left the conversation unmarked — a
/// revision that predates the marks, still serving while a rollout migrates
/// the schema — holds its thread all the same: first-party in the thread's
/// terms, out of an external caller's chat list and its total, and never
/// adopted as the athlete's personal thread. Every reader takes the stricter
/// of the conversation's marks and its live links.
#[tokio::test]
async fn a_first_party_only_link_written_without_marks_still_holds_its_thread() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let owner = user_id.to_string();
    let thread = new_thread(repos, tenant_id, user_id).await;
    link_without_marks(&resources, tenant_id, user_id, "apple-unmarked", &thread).await;
    assert_eq!(
        marks_of(&resources, tenant_id, &thread).await,
        (false, false),
        "premise: the old writer left the conversation unmarked"
    );
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-unmarked").await,
        Some(thread.clone()),
        "premise: the activity opens the thread"
    );

    assert_eq!(
        policy_of(&resources, tenant_id, &thread).await,
        TransportPolicy::FirstPartyOnly,
        "bug: an unmarked first-party-only link left its thread readable over any transport"
    );

    let reader = owner.as_str();
    let list = move |readable: TransportPolicy| async move {
        let page = repos
            .chat
            .list_conversations(reader, tenant_id, 50, 0, readable, SubjectThreads::All)
            .await
            .unwrap();
        let ids: Vec<String> = page.items.into_iter().map(|c| c.id).collect();
        (ids, page.total)
    };
    let (own_ids, own_total) = list(TransportPolicy::FirstPartyOnly).await;
    assert!(
        own_ids.contains(&thread) && own_total == 1,
        "premise: the athlete's own app lists the thread: {own_ids:?} / {own_total}"
    );
    let (external_ids, external_total) = list(TransportPolicy::AnyTransport).await;
    assert!(
        !external_ids.contains(&thread),
        "bug: an unmarked first-party-only link's thread was listed to an external caller"
    );
    assert_eq!(
        external_total, 0,
        "bug: an unmarked first-party-only link's thread was counted for an external caller"
    );

    assert_eq!(
        repos
            .chat
            .latest_personal_conversation(&owner, tenant_id)
            .await
            .unwrap()
            .map(|conversation| conversation.id),
        None,
        "bug: an unmarked activity link's thread was adoptable as the personal thread"
    );

    // The new revision erases the activity: the unmarked link goes, and the
    // conversation's marks are raised from it first.
    repos
        .provider_data
        .erase_provider_activities(
            user_id,
            &tenant_id,
            APPLE.as_str(),
            &["apple-unmarked"],
            &[APPLE.as_str()],
        )
        .await
        .unwrap();
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-unmarked").await,
        None,
        "premise: the erase took the unmarked link"
    );
    assert_eq!(
        marks_of(&resources, tenant_id, &thread).await,
        (true, true),
        "bug: erasing an unmarked link left its conversation unmarked"
    );
    assert_eq!(
        policy_of(&resources, tenant_id, &thread).await,
        TransportPolicy::FirstPartyOnly,
        "bug: erasing an unmarked first-party-only link opened its thread to external readers"
    );
    let (external_ids, external_total) = list(TransportPolicy::AnyTransport).await;
    assert!(
        !external_ids.contains(&thread) && external_total == 0,
        "bug: once its unmarked link was erased, the thread was listed to an external caller: \
         {external_ids:?} / {external_total}"
    );
    assert_eq!(
        repos
            .chat
            .latest_personal_conversation(&owner, tenant_id)
            .await
            .unwrap()
            .map(|conversation| conversation.id),
        None,
        "bug: once its unmarked link was erased, the thread became adoptable as the personal thread"
    );

    // The new revision re-targets an unmarked link to another thread: the
    // thread it held keeps what the link held it to.
    let first = new_thread(repos, tenant_id, user_id).await;
    link_without_marks(&resources, tenant_id, user_id, "apple-retarget", &first).await;
    let successor = new_thread(repos, tenant_id, user_id).await;
    link_thread(
        repos,
        tenant_id,
        user_id,
        "apple-retarget",
        &successor,
        TransportPolicy::AnyTransport,
    )
    .await;
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-retarget").await,
        Some(successor.clone()),
        "premise: the link moved to the successor thread"
    );
    assert_eq!(
        marks_of(&resources, tenant_id, &first).await,
        (true, true),
        "bug: re-targeting an unmarked link left the thread it held unmarked"
    );
    assert_eq!(
        policy_of(&resources, tenant_id, &first).await,
        TransportPolicy::FirstPartyOnly,
        "bug: re-targeting an unmarked first-party-only link opened its old thread to external readers"
    );
    assert_eq!(
        policy_of(&resources, tenant_id, &successor).await,
        TransportPolicy::AnyTransport,
        "bug: the re-targeted link's old terms reached the successor thread"
    );
    assert_eq!(
        repos
            .chat
            .latest_personal_conversation(&owner, tenant_id)
            .await
            .unwrap()
            .map(|conversation| conversation.id),
        None,
        "bug: a thread an activity opened became adoptable as the personal thread"
    );

    let plain = new_thread(repos, tenant_id, user_id).await;
    assert_eq!(
        repos
            .chat
            .latest_personal_conversation(&owner, tenant_id)
            .await
            .unwrap()
            .map(|conversation| conversation.id),
        Some(plain),
        "premise: a thread opened from no activity is adopted"
    );
}

/// Assert `thread`, whose unmarked first-party-only link just went `how`,
/// still holds: its own marks raised from the link, first-party in its terms.
async fn assert_held_once_unlinked(
    resources: &Arc<ServerContext>,
    tenant: TenantId,
    thread: &str,
    how: &str,
) {
    assert_eq!(
        marks_of(resources, tenant, thread).await,
        (true, true),
        "bug: an unmarked link that went {how} left its conversation unmarked"
    );
    assert_eq!(
        policy_of(resources, tenant, thread).await,
        TransportPolicy::FirstPartyOnly,
        "bug: an unmarked first-party-only link that went {how} opened its thread to external readers"
    );
}

/// Every other way the new revision removes a link an old writer left
/// unmarked raises the conversation's marks from it first: unlinked by the
/// view, yielded or left behind by a move, purged with the athlete's
/// provider data, or with the whole provider's.
#[tokio::test]
async fn every_removal_of_an_unmarked_link_raises_its_threads_marks_first() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = &resources.common.repos;
    let (user_id, tenant_id) = seed_athlete(repos).await;
    let key = APPLE.as_str();

    let unlinked = new_thread(repos, tenant_id, user_id).await;
    link_without_marks(&resources, tenant_id, user_id, "apple-u-unlink", &unlinked).await;
    repos
        .activity_conversations
        .unlink_activity_conversation(&tenant_id, user_id, key, "apple-u-unlink")
        .await
        .unwrap();
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-u-unlink").await,
        None,
        "premise: the view forgot the link"
    );
    assert_held_once_unlinked(&resources, tenant_id, &unlinked, "unlinked").await;

    // The replaced activity's older link wins: the replacing activity's
    // unmarked link, written an hour later, yields.
    let kept = new_thread(repos, tenant_id, user_id).await;
    link_thread(
        repos,
        tenant_id,
        user_id,
        "apple-u-old",
        &kept,
        TransportPolicy::AnyTransport,
    )
    .await;
    let yielded = new_thread(repos, tenant_id, user_id).await;
    link_without_marks_at(
        &resources,
        tenant_id,
        user_id,
        "apple-u-new",
        &yielded,
        Timestamp::now() + Elapsed::hours(1),
    )
    .await;
    repos
        .provider_data
        .move_replaced_activities(
            user_id,
            &tenant_id,
            key,
            &[ReplacedActivity {
                replaced_id: "apple-u-old",
                replacing_id: "apple-u-new",
            }],
        )
        .await
        .unwrap();
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-u-new").await,
        Some(kept),
        "premise: the newer unmarked link yielded to the older one"
    );
    assert_held_once_unlinked(&resources, tenant_id, &yielded, "yielded on a move").await;

    // The replacing activity keeps its own older link: the replaced
    // activity's unmarked link, written an hour later, is left behind and
    // deleted.
    let own = new_thread(repos, tenant_id, user_id).await;
    link_thread(
        repos,
        tenant_id,
        user_id,
        "apple-u-keyed",
        &own,
        TransportPolicy::AnyTransport,
    )
    .await;
    let left = new_thread(repos, tenant_id, user_id).await;
    link_without_marks_at(
        &resources,
        tenant_id,
        user_id,
        "apple-u-legacy",
        &left,
        Timestamp::now() + Elapsed::hours(1),
    )
    .await;
    repos
        .provider_data
        .move_replaced_activities(
            user_id,
            &tenant_id,
            key,
            &[ReplacedActivity {
                replaced_id: "apple-u-legacy",
                replacing_id: "apple-u-keyed",
            }],
        )
        .await
        .unwrap();
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-u-legacy").await,
        None,
        "premise: the replaced activity's link was left behind and deleted"
    );
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-u-keyed").await,
        Some(own),
        "premise: the replacing activity kept its own link"
    );
    assert_held_once_unlinked(&resources, tenant_id, &left, "left behind by a move").await;

    let purged = new_thread(repos, tenant_id, user_id).await;
    link_without_marks(&resources, tenant_id, user_id, "apple-u-purged", &purged).await;
    repos
        .provider_data
        .purge_user_provider_data(user_id, &tenant_id, key, PurgeReason::AthleteDisconnect)
        .await
        .unwrap();
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-u-purged").await,
        None,
        "premise: the purge took the athlete's provider links"
    );
    assert_held_once_unlinked(&resources, tenant_id, &purged, "with the athlete's purge").await;

    let terminated = new_thread(repos, tenant_id, user_id).await;
    link_without_marks(
        &resources,
        tenant_id,
        user_id,
        "apple-u-provider",
        &terminated,
    )
    .await;
    repos.provider_data.purge_provider_data(key).await.unwrap();
    assert_eq!(
        opens(repos, tenant_id, user_id, "apple-u-provider").await,
        None,
        "premise: the provider's purge took its links"
    );
    assert_held_once_unlinked(
        &resources,
        tenant_id,
        &terminated,
        "with the whole provider's purge",
    )
    .await;
}
