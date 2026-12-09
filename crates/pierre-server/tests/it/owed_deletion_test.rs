// ABOUTME: carnet#2034 — an activity's deletion is recorded before it starts and re-run by the resume sweep until both stores agree
// ABOUTME: A failed or interrupted erase is finished by the sweep; a mirror copy only when Strava's; an upload's discard is never owed

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::slice;
use std::sync::Arc;

use dravr_barrage::{ActivityId, SourceKey};

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{ActivityBuilder, SportType, TenantId};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::ActivityWriteIntent;
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::activity_cache_sink::erase_activities;
use pierre_services::live_activities::WriteOrigin;
use pierre_services::owed_deletion;
use pierre_test_support::garmin::create_athlete;
use pierre_tool_runtime::activity_backfill_resume::resume_backfill_jobs;
use pierre_tool_runtime::runtime::ToolRuntime;
use uuid::Uuid;

use crate::common::create_test_server_resources;

/// The key the deleted runs are read under.
const STRAVA: &str = "strava";

/// The bare session-mirror key, whose rows name the service they were read
/// from as their source.
const MIRROR: &str = "sciotte";

/// A table the erasure's transaction reaches, renamed away so that its
/// statement fails part-way, as a store failure would, and named back.
const HIDE_ROUTE_SUMMARIES: &str = "ALTER TABLE route_summaries RENAME TO route_summaries_held";
const RESTORE_ROUTE_SUMMARIES: &str = "ALTER TABLE route_summaries_held RENAME TO route_summaries";

/// Store a Strava run `run_id` through the server's own activity store, so
/// both barrage and the cache hold it.
async fn store_run(resources: &ServerContext, user_id: Uuid, tenant_id: TenantId, run_id: &str) {
    store_run_under(resources, (user_id, tenant_id), STRAVA, None, run_id).await;
}

/// Store run `run_id` under `key`, read from the service `source` when the
/// key is a mirror's, through the server's own activity store.
async fn store_run_under(
    resources: &ServerContext,
    (user_id, tenant_id): (Uuid, TenantId),
    key: &str,
    source: Option<&str>,
    run_id: &str,
) {
    let mut run = ActivityBuilder::new(
        run_id,
        "Morning run",
        SportType::Run,
        Timestamp::now() - Elapsed::days(2),
        3_000,
        key,
    );
    if let Some(source) = source {
        run = run.source(source);
    }
    resources
        .common
        .live_activities
        .ingest(
            user_id,
            tenant_id,
            key,
            &[run.build()],
            Timestamp::now(),
            WriteOrigin::Import,
        )
        .await
        .unwrap();
    assert!(
        cached_under(resources, user_id, tenant_id, key, run_id).await,
        "premise: the stored run is served from the cache"
    );
}

/// Whether the cache serves the Strava run `run_id`.
async fn cached(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    run_id: &str,
) -> bool {
    cached_under(resources, user_id, tenant_id, STRAVA, run_id).await
}

/// Whether the cache serves `run_id` under `key`.
async fn cached_under(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    key: &str,
    run_id: &str,
) -> bool {
    resources
        .common
        .repos
        .activity_cache
        .get_cached_activity(user_id, &tenant_id, key, run_id)
        .await
        .unwrap()
        .is_some()
}

/// Make every recorded intent due and run one pass of the resume sweep.
async fn sweep_now(resources: &Arc<ServerContext>, tenant_id: TenantId) {
    let repos = &resources.common.repos;
    for intent in intents(repos).await {
        repos
            .activity_write_intents
            .postpone_write_intent(tenant_id, &intent.id, 0)
            .await
            .unwrap();
    }
    let runtime: Arc<dyn ToolRuntime> = resources.clone();
    resume_backfill_jobs(runtime).await.unwrap();
}

/// Store the Strava run `run_id` again, as a later read of it would.
async fn read_again(resources: &ServerContext, user_id: Uuid, tenant_id: TenantId, run_id: &str) {
    let again = ActivityBuilder::new(
        run_id,
        "Morning run",
        SportType::Run,
        Timestamp::now() - Elapsed::days(2),
        3_000,
        STRAVA,
    )
    .build();
    resources
        .common
        .live_activities
        .ingest(
            user_id,
            tenant_id,
            STRAVA,
            &[again],
            Timestamp::now(),
            WriteOrigin::Import,
        )
        .await
        .unwrap();
}

/// Every recorded intent, due or not.
async fn intents(repos: &RepositoryRegistry) -> Vec<ActivityWriteIntent> {
    repos
        .activity_write_intents
        .due_write_intents(i64::MAX, 100)
        .await
        .unwrap()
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

/// A provider's deletion that fails part-way leaves its record behind, and
/// the resume sweep, once the store answers again, finishes it: the run is
/// no longer served, its record goes, and a later read of it is refused.
/// Before carnet#2034 only Strava's redelivery could re-run it, and a
/// delete whose every redelivery failed was lost.
#[tokio::test]
async fn a_deletion_failing_part_way_is_finished_by_the_sweep() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = Arc::clone(&resources.common.repos);
    let (user_id, tenant_id) = create_athlete(&repos).await.unwrap();
    let run_id = "77770101";
    store_run(&resources, user_id, tenant_id, run_id).await;
    let live = &resources.common.live_activities;

    on_database(&resources, HIDE_ROUTE_SUMMARIES).await;
    let failed = live.erase(user_id, tenant_id, STRAVA, run_id).await;
    on_database(&resources, RESTORE_ROUTE_SUMMARIES).await;
    assert!(failed.is_err(), "premise: the erasure fails part-way");
    assert!(
        cached(&resources, user_id, tenant_id, run_id).await,
        "premise: a failed erasure leaves the run served"
    );
    let owed = intents(&repos).await;
    assert_eq!(
        owed.len(),
        1,
        "bug: a failed deletion left no record for the sweep to re-run: {owed:?}"
    );
    let intent = &owed[0];
    assert_eq!(
        (
            intent.kind.as_str(),
            intent.provider.as_str(),
            intent.page_ids.as_slice(),
            intent.attempts
        ),
        (
            owed_deletion::ERASE,
            STRAVA,
            [run_id.to_owned()].as_slice(),
            0
        ),
        "the record names the deletion and its target"
    );
    assert_eq!(
        (intent.user_id, intent.tenant_id),
        (user_id, tenant_id),
        "bug: the deletion was recorded for another athlete or tenant"
    );

    // Past its grace: the sweep's next pass re-runs it.
    sweep_now(&resources, tenant_id).await;

    assert!(
        !cached(&resources, user_id, tenant_id, run_id).await,
        "bug: the sweep left the deleted run served"
    );
    assert!(
        intents(&repos).await.is_empty(),
        "bug: a finished deletion's record was left for the sweep"
    );
    // The provider deleted it: a later read of the same run stays refused.
    read_again(&resources, user_id, tenant_id, run_id).await;
    assert!(
        !cached(&resources, user_id, tenant_id, run_id).await,
        "bug: a read after the sweep's erasure brought the deleted run back"
    );
}

/// The platform's rows gone and barrage's record still held, as a crash
/// between the two leaves it: the sweep finishes the barrage side, so the
/// deleted run is not read back. Before carnet#2034 nothing re-ran it once
/// the cached row was gone.
#[tokio::test]
async fn a_deletion_interrupted_after_the_platform_commit_is_finished_by_the_sweep() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = Arc::clone(&resources.common.repos);
    let (user_id, tenant_id) = create_athlete(&repos).await.unwrap();
    let run_id = "77770501";
    store_run(&resources, user_id, tenant_id, run_id).await;

    // The deletion owed and its platform half committed, then the process
    // gone before barrage's record went.
    owed_deletion::record(
        &repos,
        owed_deletion::ERASE,
        tenant_id,
        user_id,
        STRAVA,
        run_id,
    )
    .await
    .unwrap();
    let id = ActivityId::try_from(run_id.to_owned()).unwrap();
    erase_activities(
        &repos,
        tenant_id,
        user_id,
        SourceKey::parse(STRAVA).unwrap(),
        slice::from_ref(&id),
    )
    .await
    .unwrap();
    assert!(
        !cached(&resources, user_id, tenant_id, run_id).await,
        "premise: the platform half went"
    );
    read_again(&resources, user_id, tenant_id, run_id).await;
    assert!(
        cached(&resources, user_id, tenant_id, run_id).await,
        "premise: with only the platform half gone, a later read brings the run back"
    );

    sweep_now(&resources, tenant_id).await;

    assert!(
        !cached(&resources, user_id, tenant_id, run_id).await,
        "bug: the sweep left the interrupted deletion's run served"
    );
    read_again(&resources, user_id, tenant_id, run_id).await;
    assert!(
        !cached(&resources, user_id, tenant_id, run_id).await,
        "bug: after the sweep a later read brought the deleted run back"
    );
    assert!(
        intents(&repos).await.is_empty(),
        "bug: the finished deletion's record was left"
    );
}

/// A Strava delete whose session copy could not be read is owed as an erase
/// of that copy, done once it reads as Strava's: the mirror's Strava copy
/// goes, while another service's row the mirror holds under the same id
/// stays served.
#[tokio::test]
async fn an_owed_mirror_erase_takes_only_a_strava_copy() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = Arc::clone(&resources.common.repos);
    let (user_id, tenant_id) = create_athlete(&repos).await.unwrap();
    let scope = (user_id, tenant_id);
    let strava_copy = "77770601";
    let garmin_row = "77770602";
    store_run_under(&resources, scope, MIRROR, Some(STRAVA), strava_copy).await;
    store_run_under(&resources, scope, MIRROR, Some("garmin"), garmin_row).await;
    for run_id in [strava_copy, garmin_row] {
        owed_deletion::record(
            &repos,
            owed_deletion::ERASE_STRAVA_COPY,
            tenant_id,
            user_id,
            MIRROR,
            run_id,
        )
        .await
        .unwrap();
    }

    sweep_now(&resources, tenant_id).await;

    assert!(
        !cached_under(&resources, user_id, tenant_id, MIRROR, strava_copy).await,
        "bug: the owed erase left the mirror's copy of the deleted Strava run served"
    );
    assert!(
        cached_under(&resources, user_id, tenant_id, MIRROR, garmin_row).await,
        "bug: a Strava delete's owed erase took another service's row of the mirror"
    );
    assert!(
        intents(&repos).await.is_empty(),
        "bug: an owed mirror erase was left after the sweep settled it"
    );
}

/// A deletion that finishes clears its own record, and an athlete's delete
/// of an upload is never owed, even when it fails part-way: they may upload
/// the same file again, under the same id, which a re-run would take.
#[tokio::test]
async fn a_finished_deletion_and_a_failed_discard_leave_no_record() {
    let resources = create_test_server_resources().await.unwrap();
    let repos = Arc::clone(&resources.common.repos);
    let (user_id, tenant_id) = create_athlete(&repos).await.unwrap();
    let live = &resources.common.live_activities;

    store_run(&resources, user_id, tenant_id, "77770201").await;
    live.erase(user_id, tenant_id, STRAVA, "77770201")
        .await
        .unwrap();
    assert!(
        !cached(&resources, user_id, tenant_id, "77770201").await,
        "premise: the erasure finished"
    );
    store_run(&resources, user_id, tenant_id, "77770202").await;
    on_database(&resources, HIDE_ROUTE_SUMMARIES).await;
    let failed = live.discard(user_id, tenant_id, STRAVA, "77770202").await;
    on_database(&resources, RESTORE_ROUTE_SUMMARIES).await;
    assert!(failed.is_err(), "premise: the discard fails part-way");

    assert!(
        intents(&repos).await.is_empty(),
        "bug: a finished erasure or an upload's discard left a record for the sweep"
    );
}
