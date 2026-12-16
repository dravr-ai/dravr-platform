// ABOUTME: The resume sweep asks the walk a history an older capture read is owed, with nobody connecting or asking anything
// ABOUTME: One history of a provider at a time, a day after its last walk, through a live connection, and never once it is whole

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Who asks the walk a capture bump owes (carnet#2118, carnet#2105).
//
// This `//!` precedes the module-level `#![cfg]` so the docs survive a build
// without the features.
//
// Every stored history an older capture read is owed one walk more, and
// nothing an athlete does in an ordinary week asks it: their lists, their
// sync and their training history all find the depth they need. So the
// resume sweep, which runs every minute, asks one history at a time.
//
// The service and Strava are the loopback stand-ins of the hand-off suite
// (test doubles, per the repo's mock rule).
#![cfg(all(
    feature = "provider-strava",
    feature = "provider-garmin",
    feature = "health-sync"
))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::helpers::history_walk_ledger::{end_history_walk, owe_history_walk, walked_history};
use crate::history_walk_api_test::{open_window, strava_athlete, with_window};
use crate::history_walk_handoff_test::{fixture, Fixture, DAY, YEAR};
use crate::history_walk_recapture_test::{
    athlete_with_stale_grant_rows, coverage, served, stamp_capture, watts, Rides, WITHOUT_NP,
    WITH_NP,
};
use crate::history_walk_test::{age_job_rows, paused_retries_due};

use std::sync::Arc;
use std::time::{Duration, Instant};

use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::constants::provider_capture::{current_capture_version, BASELINE_CAPTURE_VERSION};
use pierre_core::models::TenantId;
use pierre_database::repositories::{
    BackfillCoverage, BackfillJobKind, BackfillJobState, RecaptureQuery,
};
use pierre_database::RepositoryRegistry;
use pierre_providers::core::ActivityQueryParams;
use pierre_services::training_history_read::{walk_across_pair, PairWalk};
use pierre_tool_runtime::activity_backfill::history_walk::start_history_walk;
use pierre_tool_runtime::activity_backfill_resume::resume_backfill_jobs;
use pierre_tool_runtime::activity_fetch::serve_covered_history;
use pierre_tool_runtime::runtime::{ToolRuntime, WalkTrigger};
use tokio::time::sleep;
use uuid::Uuid;

const SESSION: &str = oauth_providers::SCIOTTE;
const GRANT: &str = oauth_providers::STRAVA;

/// Minutes between two walks the sweep starts for one provider.
const INTERVAL_MINUTES: i64 = 12 * 60;

/// The worker-ledger row Strava's turn is claimed under, for both keys of its
/// history. A persisted value: renamed, a deploy would start a walk at once.
const STRAVA_TURN: &str = "history recapture strava";

/// Let `minutes` pass for every provider's turn.
async fn turns_age(fx: &Fixture, minutes: i64) {
    let ms = minutes * 60_000;
    fx.execute(&format!(
        "UPDATE worker_runs SET last_run_at_ms = last_run_at_ms - {ms}, \
         leased_until_ms = leased_until_ms - {ms} WHERE name LIKE 'history recapture %'"
    ))
    .await;
}

/// One pass of the resume sweep a day after whatever the athlete's rows last
/// did, in a fresh Strava window: no one asked anything.
async fn sweep_a_day_later(fx: &Fixture) {
    turns_age(fx, 24 * 60).await;
    open_window(&fx.resources).await;
    paused_retries_due(&fx.resources, fx.user_id).await;
    age_job_rows(&fx.resources, fx.user_id).await;
    resume_backfill_jobs(fx.runtime()).await.unwrap();
    sleep(Duration::from_millis(50)).await;
}

/// Whether a walk of `key` by its current capture reached the end.
async fn whole(fx: &Fixture, key: &str) -> bool {
    let held = coverage(fx, key).await;
    held.hit_feed_end && held.capture_version == current_capture_version(key)
}

/// Sweep until the grant's history is whole, then a few passes more.
async fn sweep_until_the_grant_is_whole(fx: &Fixture) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !whole(fx, GRANT).await {
        assert!(
            Instant::now() < deadline,
            "bug: no sweep walks a history an older capture read (listings: {:?})",
            fx.strava.listings()
        );
        sweep_a_day_later(fx).await;
    }
}

/// An athlete on the API grant alone, whose history was walked by the older
/// capture, does nothing at all. The sweep walks it again, the metered rides
/// gain their NP, and no later sweep reads Strava again.
#[tokio::test]
async fn the_sweep_walks_a_grants_history_an_older_capture_read() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    fx.lapse_session().await;
    walked_history(&fx.resources.common.repos, fx.user_id, fx.tenant, GRANT).await;
    assert_eq!(
        watts(&served(&fx, rides.earlier).await),
        WITHOUT_NP,
        "the older capture's row"
    );

    sweep_until_the_grant_is_whole(&fx).await;
    for start in [rides.recent, rides.earlier] {
        assert_eq!(
            watts(&served(&fx, start).await),
            WITH_NP,
            "bug: the sweep's walk left a ride without its NP"
        );
    }
    assert_eq!(
        fx.session.read_count(),
        0,
        "bug: a lapsed session was read for the grant's history"
    );
    let listed = fx.strava.listing_count();
    for _ in 0..5 {
        sweep_a_day_later(&fx).await;
    }
    assert_eq!(
        fx.strava.listing_count(),
        listed,
        "bug: a history the current capture read whole is walked again by the sweep"
    );
}

/// The session's own record covers every window an athlete beside a stale
/// grant can ask about, so no question of theirs asks the grant's walk. The
/// sweep does, whether the session's walk went on through the grant or ended
/// alone, and the grant is read from its head.
#[tokio::test]
async fn the_sweep_walks_a_stale_grant_beside_a_current_session() {
    for went_on_through_the_grant in [true, false] {
        let rides = Rides::until(Timestamp::now().epoch_seconds());
        let fx = athlete_with_stale_grant_rows(&rides, true).await;
        let repos = Arc::clone(&fx.resources.common.repos);
        walked_history(&repos, fx.user_id, fx.tenant, SESSION).await;
        if went_on_through_the_grant {
            fx.execute("UPDATE activity_backfill_jobs SET walk_backend = 'strava'")
                .await;
        }
        stamp_capture(
            &fx,
            SESSION,
            current_capture_version(SESSION),
            rides.session_oldest,
        )
        .await;

        sweep_until_the_grant_is_whole(&fx).await;
        for start in [rides.recent, rides.earlier] {
            assert_eq!(
                watts(&served(&fx, start).await),
                WITH_NP,
                "bug: the sweep left a stale grant's ride beside its session \
                 (walked through the grant: {went_on_through_the_grant})"
            );
        }
        let (listed, read) = (fx.strava.listing_count(), fx.session.read_count());
        for _ in 0..5 {
            sweep_a_day_later(&fx).await;
        }
        assert_eq!(
            walk_across_pair(&repos, fx.user_id, fx.tenant, SESSION)
                .await
                .unwrap(),
            PairWalk::Walked,
            "bug: the pair's walk ended and still owes itself"
        );
        assert_eq!(
            (fx.strava.listing_count(), fx.session.read_count()),
            (listed, read),
            "bug: a pair the current captures read is walked again by the sweep"
        );
    }
}

/// The histories `key` owes a walk, of walks stopped by `stopped_by_ms`.
async fn owed(repos: &RepositoryRegistry, key: &str, stopped_by_ms: i64) -> Vec<Uuid> {
    repos
        .activity_backfill_jobs
        .recaptures_owed(RecaptureQuery {
            key,
            paired: if key == GRANT { SESSION } else { GRANT },
            capture_version: current_capture_version(key),
            stopped_by_ms,
            limit: 10,
        })
        .await
        .unwrap()
        .into_iter()
        .map(|owed| owed.user_id)
        .collect()
}

/// The grant's record of `athlete`, at capture `version`, its end reached or
/// not.
async fn record(
    repos: &RepositoryRegistry,
    (user_id, tenant): (Uuid, TenantId),
    version: u32,
    hit_feed_end: bool,
) {
    repos
        .activity_cache
        .upsert_backfill_coverage(
            user_id,
            &tenant,
            GRANT,
            BackfillCoverage {
                oldest_reached_ts: Timestamp::now().epoch_seconds() - 900 * DAY,
                hit_feed_end,
                capture_version: version,
            },
        )
        .await
        .unwrap();
}

/// Which histories the ledger lists: an older capture's, whose walk stopped
/// long enough ago, for an athlete who holds the key live; and none while any
/// walk of the provider is owed.
#[tokio::test]
async fn the_ledger_lists_only_a_history_a_walk_can_make_whole() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    let repos = Arc::clone(&fx.resources.common.repos);
    let athlete = (fx.user_id, fx.tenant);
    let current = current_capture_version(GRANT);
    let now_ms = || Timestamp::now().epoch_millis() + 1_000;

    assert!(
        owed(&repos, GRANT, now_ms()).await.is_empty(),
        "bug: a history no walk was ever asked for is the seed's to ask"
    );
    walked_history(&repos, fx.user_id, fx.tenant, GRANT).await;
    for (version, ended, expected, what) in [
        (BASELINE_CAPTURE_VERSION, true, true, "an older capture's"),
        (current, false, false, "the current capture's"),
        (current, true, false, "read whole by the current capture"),
        (BASELINE_CAPTURE_VERSION, true, true, "an older capture's"),
    ] {
        record(&repos, athlete, version, ended).await;
        assert_eq!(
            owed(&repos, GRANT, now_ms()).await,
            if expected { vec![fx.user_id] } else { vec![] },
            "bug: {what} history"
        );
    }

    assert!(
        owed(&repos, GRANT, now_ms() - DAY * 1_000).await.is_empty(),
        "bug: a walk asked today is asked again today"
    );

    let connections = &repos.provider_connections;
    connections
        .mark_needs_reauth(
            fx.user_id,
            fx.tenant,
            GRANT,
            Some("refresh_token_rejected"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    assert!(
        owed(&repos, GRANT, now_ms()).await.is_empty(),
        "bug: a history only a dead grant could read takes the sweep's turn"
    );
    connections
        .mark_active(fx.user_id, fx.tenant, GRANT)
        .await
        .unwrap();

    // A second athlete owed the same, the first asked longest ago.
    let (other, other_tenant) = strava_athlete(&fx.resources).await;
    walked_history(&repos, other, other_tenant, GRANT).await;
    record(
        &repos,
        (other, other_tenant),
        BASELINE_CAPTURE_VERSION,
        true,
    )
    .await;
    age_job_rows(&fx.resources, fx.user_id).await;
    assert_eq!(
        owed(&repos, GRANT, now_ms()).await,
        [fx.user_id, other],
        "bug: both are owed, the longest asked first"
    );
    let (third, third_tenant) = strava_athlete(&fx.resources).await;
    owe_history_walk(&repos, third, third_tenant, SESSION).await;
    assert!(
        owed(&repos, GRANT, now_ms()).await.is_empty(),
        "bug: a walk of the provider running for anyone does not hold the others back"
    );
}

/// Two athletes are owed a walk. One sweep asks one of them, so the second
/// reads Strava only once the first is done.
#[tokio::test]
async fn a_sweep_asks_one_history_at_a_time() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    fx.lapse_session().await;
    let repos = Arc::clone(&fx.resources.common.repos);
    let (other, other_tenant) = strava_athlete(&fx.resources).await;
    walked_history(&repos, fx.user_id, fx.tenant, GRANT).await;
    walked_history(&repos, other, other_tenant, GRANT).await;
    record(
        &repos,
        (other, other_tenant),
        BASELINE_CAPTURE_VERSION,
        true,
    )
    .await;
    age_job_rows(&fx.resources, fx.user_id).await;
    age_job_rows(&fx.resources, other).await;
    let gate = fx.strava.hold_next_listing();
    open_window(&fx.resources).await;

    for _ in 0..3 {
        turns_age(&fx, 24 * 60).await;
        resume_backfill_jobs(fx.runtime()).await.unwrap();
    }
    fx.strava.listing_held().await;
    let mut running = 0;
    for (user_id, tenant) in [(fx.user_id, fx.tenant), (other, other_tenant)] {
        let state = repos
            .activity_backfill_jobs
            .backfill_job_lease_state(
                user_id,
                tenant,
                GRANT,
                BackfillJobKind::HistoryWalk,
                Timestamp::now().epoch_millis(),
            )
            .await
            .unwrap();
        running += usize::from(state.is_some());
    }
    gate.notify_one();
    assert_eq!(
        running, 1,
        "bug: the sweep walks every stale history at once, out of one shared budget"
    );
}

/// A grant's walk that ended incomplete leaves the years below its cursor
/// unread, and nothing an athlete does resumes it. The sweep does, a day
/// after it failed and no sooner.
#[tokio::test]
async fn the_sweep_resumes_a_grants_incomplete_walk_a_day_later() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    fx.lapse_session().await;
    let repos = Arc::clone(&fx.resources.common.repos);
    let lease = owe_history_walk(&repos, fx.user_id, fx.tenant, GRANT).await;
    let now_ms = Timestamp::now().epoch_millis();
    assert!(
        repos
            .activity_backfill_jobs
            .fail_history_walk(&lease, now_ms)
            .await
            .unwrap(),
        "the walk ended incomplete"
    );
    for _ in 0..3 {
        sweep_a_day_later(&fx).await;
    }
    assert_eq!(
        fx.strava.listing_count(),
        0,
        "bug: a walk that failed just now is asked again at once"
    );

    fx.execute("UPDATE activity_backfill_jobs SET ended_at_ms = 1")
        .await;
    sweep_until_the_grant_is_whole(&fx).await;
    assert_eq!(
        watts(&served(&fx, rides.earlier).await),
        WITH_NP,
        "bug: an incomplete walk the sweep resumed leaves the older capture's rows"
    );
}

/// A history the session's current capture read whole was complete before its
/// grant's walk was asked, and stays so while that walk runs: a deep window is
/// served as covered, never as one still being loaded.
#[tokio::test]
async fn a_whole_history_stays_whole_while_its_grant_is_walked_again() {
    let now = Timestamp::now().epoch_seconds();
    let rides = Rides::until(now);
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    walked_history(&fx.resources.common.repos, fx.user_id, fx.tenant, SESSION).await;
    stamp_capture(
        &fx,
        SESSION,
        current_capture_version(SESSION),
        rides.session_oldest,
    )
    .await;
    fx.execute("UPDATE activity_backfill_jobs SET walk_backend = 'strava'")
        .await;

    sweep_a_day_later(&fx).await;
    fx.reach_the_api_phase().await;
    let deep = ActivityQueryParams {
        after: Some(now - 8 * YEAR),
        before: Some(rides.earlier + DAY),
        limit: Some(2_000),
        offset: None,
    };
    let answered = serve_covered_history(
        &fx.runtime(),
        GRANT,
        fx.user_id,
        fx.tenant,
        &deep,
        deep.before,
    )
    .await
    .expect("bug: a window of a whole history is read live");
    assert!(
        !answered.walk_running,
        "bug: an athlete whose history was complete is told it is still loading"
    );
    assert!(
        whole(&fx, SESSION).await,
        "bug: a walk from the head takes back what the current capture already read whole"
    );
}

/// The state of the fixture's athlete's walk filed under the grant's own key.
async fn grant_walk(fx: &Fixture) -> Option<BackfillJobState> {
    grant_walk_of(fx, (fx.user_id, fx.tenant)).await
}

/// Strava refuses a grant that has no connection row to flag, so nothing but
/// time tells the sweep to leave it alone: it is asked once a day, not once a
/// pass.
#[tokio::test]
async fn a_refused_grant_with_no_connection_is_not_asked_every_pass() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    fx.lapse_session().await;
    walked_history(&fx.resources.common.repos, fx.user_id, fx.tenant, GRANT).await;
    fx.execute("DELETE FROM provider_connections WHERE provider = 'strava'")
        .await;
    fx.strava.withdraw();

    let deadline = Instant::now() + Duration::from_secs(20);
    while grant_walk(&fx).await != Some(BackfillJobState::Incomplete) {
        assert!(
            Instant::now() < deadline,
            "the refused walk never ended: {:?}",
            grant_walk(&fx).await
        );
        sweep_a_day_later(&fx).await;
    }
    let listed = fx.strava.listing_count();
    assert!(listed > 0, "the sweep asked the grant once");
    for _ in 0..6 {
        sweep_a_day_later(&fx).await;
    }
    assert_eq!(
        fx.strava.listing_count(),
        listed,
        "bug: a grant Strava refuses is asked again on every pass of the sweep"
    );
}

/// An athlete whose Strava account lists nothing is walked once: the empty
/// walk stamps the current capture, and no later sweep asks again.
#[tokio::test]
async fn an_athlete_with_no_activity_is_walked_once() {
    let now = Timestamp::now().epoch_seconds();
    let fx = fixture(vec![], 400, true).await;
    fx.strava.created(now - 4 * YEAR);
    fx.lapse_session().await;
    walked_history(&fx.resources.common.repos, fx.user_id, fx.tenant, GRANT).await;
    stamp_capture(&fx, GRANT, BASELINE_CAPTURE_VERSION, now).await;

    sweep_until_the_grant_is_whole(&fx).await;
    let asked = (fx.strava.profile_count(), fx.strava.listing_count());
    assert_eq!(asked, (1, 2), "the profile, then two empty years end it");
    for _ in 0..5 {
        sweep_a_day_later(&fx).await;
    }
    assert_eq!(
        (fx.strava.profile_count(), fx.strava.listing_count()),
        asked,
        "bug: an empty history is walked again by the sweep"
    );
}

/// The session died before its walk reached the grant. The grant is live and
/// its rows are an older capture's, so the sweep reads them through it: they
/// do not wait for the athlete to sign in again.
#[tokio::test]
async fn the_sweep_walks_a_stale_grant_whose_session_walk_died() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    let repos = Arc::clone(&fx.resources.common.repos);
    let lease = owe_history_walk(&repos, fx.user_id, fx.tenant, SESSION).await;
    assert!(
        repos
            .activity_backfill_jobs
            .end_backfill_job_incomplete(&lease)
            .await
            .unwrap(),
        "the session's walk ended on its dead credential"
    );
    fx.lapse_session().await;

    sweep_until_the_grant_is_whole(&fx).await;
    assert_eq!(
        watts(&served(&fx, rides.earlier).await),
        WITH_NP,
        "bug: a live grant's stale rows wait for a session that is gone"
    );
}

/// An athlete's walks under the two keys of one provider are judged together.
/// A failure an hour ago under one key holds the other's older row back, and a
/// stray row that ended incomplete owes nothing once the current capture read
/// the history whole: neither takes the sweep's turn from an athlete it can
/// start.
#[tokio::test]
async fn the_ledger_judges_a_pairs_walks_together() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    let repos = Arc::clone(&fx.resources.common.repos);
    let ledger = &repos.activity_backfill_jobs;
    let day_ago = || Timestamp::now().epoch_millis() - DAY * 1_000;

    // The grant's walk is old and stale; the session's failed just now.
    walked_history(&repos, fx.user_id, fx.tenant, GRANT).await;
    age_job_rows(&fx.resources, fx.user_id).await;
    assert_eq!(
        owed(&repos, GRANT, day_ago()).await,
        [fx.user_id],
        "a stale history nobody asked since is owed"
    );
    let lease = owe_history_walk(&repos, fx.user_id, fx.tenant, SESSION).await;
    let failed_at = Timestamp::now().epoch_millis();
    assert!(
        ledger.fail_history_walk(&lease, failed_at).await.unwrap(),
        "the session's walk ended on a failure"
    );
    assert!(
        owed(&repos, GRANT, day_ago()).await.is_empty(),
        "bug: an athlete whose walk failed just now is tried on every pass"
    );

    // Read whole by the current capture, beside a walk that stopped short.
    let (read, tenant) = strava_athlete(&fx.resources).await;
    let lease = owe_history_walk(&repos, read, tenant, SESSION).await;
    fx.execute("UPDATE activity_backfill_jobs SET walk_backend = 'strava' WHERE outcome IS NULL")
        .await;
    assert!(
        ledger.fail_history_walk(&lease, 1).await.unwrap(),
        "the session's walk stopped short in its API phase"
    );
    walked_history(&repos, read, tenant, GRANT).await;
    age_job_rows(&fx.resources, read).await;
    record(
        &repos,
        (read, tenant),
        current_capture_version(GRANT),
        false,
    )
    .await;
    assert_eq!(
        owed(&repos, GRANT, day_ago()).await,
        [read],
        "a history the incomplete walk never read whole is owed"
    );
    record(&repos, (read, tenant), current_capture_version(GRANT), true).await;
    assert!(
        owed(&repos, GRANT, day_ago()).await.is_empty(),
        "bug: a history the current capture read whole is tried on every pass, for good"
    );
}

/// A session's walk that stopped while it paged the grant resumes through
/// that grant alone. With the grant dead it cannot start, so the session's
/// own older capture does not list it; with the grant live again the grant
/// does.
#[tokio::test]
async fn a_walk_stopped_in_its_grants_phase_waits_for_the_grant() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    let repos = Arc::clone(&fx.resources.common.repos);
    let lease = owe_history_walk(&repos, fx.user_id, fx.tenant, SESSION).await;
    fx.execute("UPDATE activity_backfill_jobs SET walk_backend = 'strava'")
        .await;
    assert!(
        repos
            .activity_backfill_jobs
            .end_backfill_job_incomplete(&lease)
            .await
            .unwrap(),
        "the walk ended on the grant's dead credential"
    );
    stamp_capture(&fx, SESSION, BASELINE_CAPTURE_VERSION, rides.session_oldest).await;
    let connections = &repos.provider_connections;
    connections
        .mark_needs_reauth(
            fx.user_id,
            fx.tenant,
            GRANT,
            Some("refresh_token_rejected"),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let now_ms = || Timestamp::now().epoch_millis() + 1_000;
    assert_eq!(
        (
            owed(&repos, SESSION, now_ms()).await,
            owed(&repos, GRANT, now_ms()).await
        ),
        (vec![], vec![]),
        "bug: a walk only a dead grant could resume takes the sweep's turn"
    );
    connections
        .mark_active(fx.user_id, fx.tenant, GRANT)
        .await
        .unwrap();
    assert_eq!(
        owed(&repos, GRANT, now_ms()).await,
        [fx.user_id],
        "bug: a walk whose grant is live again is not owed"
    );
}

/// Owe `athlete`'s grant history a walk by the current capture, its last walk
/// asked long ago.
async fn owe_a_recapture(fx: &Fixture, (user_id, tenant): (Uuid, TenantId)) {
    let repos = &fx.resources.common.repos;
    walked_history(repos, user_id, tenant, GRANT).await;
    record(repos, (user_id, tenant), BASELINE_CAPTURE_VERSION, true).await;
    age_job_rows(&fx.resources, user_id).await;
}

/// The state of `athlete`'s walk filed under the grant's key.
async fn grant_walk_of(
    fx: &Fixture,
    (user_id, tenant): (Uuid, TenantId),
) -> Option<BackfillJobState> {
    fx.resources
        .common
        .repos
        .activity_backfill_jobs
        .backfill_job_state(user_id, tenant, GRANT, BackfillJobKind::HistoryWalk)
        .await
        .unwrap()
}

/// The sweep starts a walk for one athlete, over the session key or resumed
/// after it ended incomplete, and it runs to its end. A second athlete of the
/// provider, owed one over the grant key, waits out the interval on every
/// instance, and is started by the first sweep after it.
#[tokio::test]
async fn a_second_start_waits_for_the_providers_turn_on_every_instance() {
    for resumed in [false, true] {
        let rides = Rides::until(Timestamp::now().epoch_seconds());
        let fx = fixture(vec![rides.recent, rides.session_oldest], 400, false).await;
        let repos = Arc::clone(&fx.resources.common.repos);
        let lease = owe_history_walk(&repos, fx.user_id, fx.tenant, SESSION).await;
        if resumed {
            assert!(
                repos
                    .activity_backfill_jobs
                    .fail_history_walk(&lease, 1)
                    .await
                    .unwrap(),
                "the first athlete's walk ended incomplete"
            );
        } else {
            end_history_walk(&repos, fx.user_id, fx.tenant, SESSION, &lease).await;
        }
        stamp_capture(&fx, SESSION, BASELINE_CAPTURE_VERSION, rides.session_oldest).await;
        age_job_rows(&fx.resources, fx.user_id).await;

        resume_backfill_jobs(fx.runtime()).await.unwrap();
        assert_eq!(
            fx.state().await,
            Some(BackfillJobState::Owed),
            "the first athlete's walk starts (resumed: {resumed})"
        );
        let second = strava_athlete(&fx.resources).await;
        owe_a_recapture(&fx, second).await;
        fx.walk_to_the_end().await;

        // A second server over the same database.
        let elsewhere: Arc<dyn ToolRuntime> = with_window(&fx.resources, 400);
        for minutes in [0, INTERVAL_MINUTES - 10] {
            turns_age(&fx, minutes).await;
            for instance in [fx.runtime(), Arc::clone(&elsewhere)] {
                resume_backfill_jobs(instance).await.unwrap();
            }
            assert_eq!(
                (grant_walk_of(&fx, second).await, fx.strava.listing_count()),
                (Some(BackfillJobState::Walked), 0),
                "bug: a second walk starts {minutes} minutes after the first (resumed: {resumed})"
            );
        }
        turns_age(&fx, 10).await;
        resume_backfill_jobs(elsewhere).await.unwrap();
        assert_eq!(
            grant_walk_of(&fx, second).await,
            Some(BackfillJobState::Owed),
            "bug: the interval passed and no walk starts (resumed: {resumed})"
        );
    }
}

/// The provider's turn is spent. What an athlete's question or a connection
/// asks is walked at once all the same, its steps run on every sweep, and it
/// leaves the turn as it found it.
#[tokio::test]
async fn an_ask_of_the_athletes_own_waits_for_no_turn() {
    for trigger in [WalkTrigger::DepthMissing, WalkTrigger::Connected] {
        let rides = Rides::until(Timestamp::now().epoch_seconds());
        let fx = athlete_with_stale_grant_rows(&rides, true).await;
        fx.lapse_session().await;
        owe_a_recapture(&fx, (fx.user_id, fx.tenant)).await;
        let turns = &fx.resources.common.repos.worker_runs;
        turns
            .finish_worker_run(STRAVA_TURN, Timestamp::now().epoch_millis(), None)
            .await
            .unwrap();
        let spent = turns.get_worker_run(STRAVA_TURN).await.unwrap();
        resume_backfill_jobs(fx.runtime()).await.unwrap();
        assert_eq!(
            (grant_walk(&fx).await, fx.strava.listing_count()),
            (Some(BackfillJobState::Walked), 0),
            "the sweep waits for the turn"
        );

        assert!(
            start_history_walk(&fx.runtime(), fx.user_id, fx.tenant, GRANT, trigger).await,
            "bug: a {trigger:?} ask waits for the sweep's turn"
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while !whole(&fx, GRANT).await {
            assert!(
                Instant::now() < deadline,
                "bug: the steps of a walk under way wait for the turn (listings: {:?})",
                fx.strava.listings()
            );
            open_window(&fx.resources).await;
            age_job_rows(&fx.resources, fx.user_id).await;
            resume_backfill_jobs(fx.runtime()).await.unwrap();
            sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            turns.get_worker_run(STRAVA_TURN).await.unwrap(),
            spent,
            "bug: an ask of the athlete's own spends the sweep's turn"
        );
    }
}

/// The one athlete owed a walk cannot be started: their row for the grant is
/// another tenant's. The turn nobody used is free for the next sweep.
#[tokio::test]
async fn a_turn_no_walk_could_use_is_given_back() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    fx.lapse_session().await;
    let repos = Arc::clone(&fx.resources.common.repos);
    walked_history(&repos, fx.user_id, fx.tenant, SESSION).await;
    let (_, another_tenant) = strava_athlete(&fx.resources).await;
    walked_history(&repos, fx.user_id, another_tenant, GRANT).await;
    age_job_rows(&fx.resources, fx.user_id).await;
    let day_ago = Timestamp::now().epoch_millis() - DAY * 1_000;
    assert_eq!(
        owed(&repos, GRANT, day_ago).await,
        [fx.user_id],
        "the athlete is listed"
    );
    resume_backfill_jobs(fx.runtime()).await.unwrap();
    assert_eq!(fx.strava.listing_count(), 0, "their walk cannot start");

    let startable = strava_athlete(&fx.resources).await;
    owe_a_recapture(&fx, startable).await;
    resume_backfill_jobs(fx.runtime()).await.unwrap();
    assert_eq!(
        grant_walk_of(&fx, startable).await,
        Some(BackfillJobState::Owed),
        "bug: a turn no walk used is held from an athlete who could"
    );
}

/// With few turns a day, an athlete whose walk fails every day is tried after
/// one who has waited longer, though their walk was first asked before.
#[tokio::test]
async fn a_walk_that_keeps_failing_waits_behind_the_others() {
    let rides = Rides::until(Timestamp::now().epoch_seconds());
    let fx = athlete_with_stale_grant_rows(&rides, true).await;
    let repos = Arc::clone(&fx.resources.common.repos);
    let now_ms = Timestamp::now().epoch_millis();
    let days_ago = |days: i64| now_ms - days * DAY * 1_000;
    let lease = owe_history_walk(&repos, fx.user_id, fx.tenant, GRANT).await;
    assert!(
        repos
            .activity_backfill_jobs
            .fail_history_walk(&lease, days_ago(2))
            .await
            .unwrap(),
        "the walk failed again two days ago"
    );
    age_job_rows(&fx.resources, fx.user_id).await;
    let waiting = strava_athlete(&fx.resources).await;
    owe_a_recapture(&fx, waiting).await;
    fx.execute(&format!(
        "UPDATE activity_backfill_jobs SET created_at_ms = {} WHERE user_id = '{}'",
        days_ago(3),
        waiting.0
    ))
    .await;
    assert_eq!(
        owed(&repos, GRANT, days_ago(1)).await,
        [waiting.0, fx.user_id],
        "bug: a walk that fails every day takes the turn of one that waited longer"
    );
}
