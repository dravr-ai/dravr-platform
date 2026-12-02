// ABOUTME: Commitment sweep end to end — counts real cached activities, labels met/partial/missed, reports once
// ABOUTME: Pins the two guards that decide when NOT to speak: data freshness and one verdict per athlete per day
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Drives `commitment_sweep::athlete_pass`, what the routine engine runs for
//! an athlete each morning, against a real database and a real activity
//! cache. When the pass runs is the engine's (`routine_commitment_test`). Every assertion is on content — a sweep that silently returned
//! nothing would fail each of these, which an `is_ok()` check would not.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_core::transport::TransportPolicy;
use std::future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::timeout;

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::AppResult;
use pierre_core::models::{Activity, ActivityBuilder, SportType, TenantId};
use pierre_database::backends::factory::Database;
use pierre_database::RepositoryRegistry;
use pierre_memory::commitments::{Commitment, CommitmentOutcome, CommitmentStatus};
use pierre_services::commitment_sweep::{
    athlete_pass, ActivityRefresher, CommitmentReporter, Next, SweepOutcome, VerdictDay,
};
use uuid::Uuid;

use crate::db_fixtures;
use db_fixtures::{create_test_db, seed_user};

/// Captures what the sweep asked to deliver, and can refuse a route.
struct RecordingReporter {
    delivered: Mutex<Vec<Commitment>>,
    route: Option<String>,
}

impl RecordingReporter {
    fn open() -> Self {
        Self {
            delivered: Mutex::new(Vec::new()),
            route: Some("telegram".to_owned()),
        }
    }

    /// A reporter with no open delivery route — every channel window shut.
    fn closed() -> Self {
        Self {
            delivered: Mutex::new(Vec::new()),
            route: None,
        }
    }

    fn delivered(&self) -> Vec<Commitment> {
        self.delivered.lock().unwrap().clone()
    }
}

#[async_trait]
impl CommitmentReporter for RecordingReporter {
    async fn report(&self, commitment: &Commitment) -> Option<String> {
        if self.route.is_some() {
            self.delivered.lock().unwrap().push(commitment.clone());
        }
        self.route.clone()
    }
}

/// Stands in for the server-side refresher: records what the sweep asked for
/// and warms the cache the way a real provider fetch's write-through would —
/// upserting whatever "the provider" returned and stamping the fetch-freshness
/// mark either way. An empty `activities` models an athlete who genuinely did
/// nothing: the mark still advances, the rows do not.
struct WarmingRefresher {
    repos: Arc<RepositoryRegistry>,
    activities: Vec<Activity>,
    requests: Mutex<Vec<(Uuid, TenantId, Timestamp)>>,
}

impl WarmingRefresher {
    fn returning(repos: Arc<RepositoryRegistry>, activities: Vec<Activity>) -> Self {
        Self {
            repos,
            activities,
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<(Uuid, TenantId, Timestamp)> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl ActivityRefresher for WarmingRefresher {
    async fn refresh_window(
        &self,
        user_id: Uuid,
        tenant_id: &TenantId,
        window_start: Timestamp,
    ) -> bool {
        self.requests
            .lock()
            .unwrap()
            .push((user_id, *tenant_id, window_start));
        self.repos
            .activity_cache
            .upsert_activities(user_id, tenant_id, "strava", &self.activities)
            .await
            .unwrap();
        self.repos
            .activity_cache
            .record_activity_fetch(user_id, tenant_id, "strava", Timestamp::now())
            .await
            .unwrap();
        true
    }
}

/// A refresher whose fetch for one athlete never returns — a session read
/// hung at its provider — and warms everyone else's cache, with a short
/// timeout so the sweep cuts the stuck one inside the test.
struct StuckForOne {
    warming: WarmingRefresher,
    stuck: Uuid,
}

#[async_trait]
impl ActivityRefresher for StuckForOne {
    async fn refresh_window(
        &self,
        user_id: Uuid,
        tenant_id: &TenantId,
        window_start: Timestamp,
    ) -> bool {
        if user_id == self.stuck {
            future::pending::<()>().await;
        }
        self.warming
            .refresh_window(user_id, tenant_id, window_start)
            .await
    }

    fn refresh_timeout(&self) -> Duration {
        Duration::from_millis(200)
    }
}

/// The day's claim every pass here runs under: the UTC day of `now`, filed
/// under one routine.
const ROUTINE: &str = "the-athletes-verdict-routine";

/// One pass for `user` at `now`: what their verdict routine runs each
/// morning. What it counted, labeled, delivered and held.
async fn tick(
    repos: &RepositoryRegistry,
    reporter: Option<&dyn CommitmentReporter>,
    refresher: Option<&dyn ActivityRefresher>,
    tenant: TenantId,
    user: Uuid,
    now: Timestamp,
) -> AppResult<SweepOutcome> {
    Ok(pass(repos, reporter, refresher, tenant, user, now).await?.0)
}

/// One pass for `user` at `now`, and what it leaves the engine to do next.
async fn pass(
    repos: &RepositoryRegistry,
    reporter: Option<&dyn CommitmentReporter>,
    refresher: Option<&dyn ActivityRefresher>,
    tenant: TenantId,
    user: Uuid,
    now: Timestamp,
) -> AppResult<(SweepOutcome, Next)> {
    let since = now.utc_date().and_hms(0, 0, 0).unwrap().and_utc().unwrap();
    let day = VerdictDay {
        since,
        subject: ROUTINE,
    };
    let ran = athlete_pass(repos, reporter, refresher, tenant, user, day, now).await?;
    Ok((ran.outcome, ran.next))
}

/// A commitment whose window ran from `days_ago` to one hour ago.
fn closed_window_commitment(
    tenant: TenantId,
    user: Uuid,
    sport: Option<&str>,
    target: u32,
    days_ago: i64,
) -> Commitment {
    let now = Timestamp::now();
    Commitment {
        id: Uuid::new_v4().to_string(),
        tenant_id: tenant.to_string(),
        user_id: user.to_string(),
        agent_id: Some("marathon-coach".to_owned()),
        conversation_id: None,
        statement: "three easy runs this week".to_owned(),
        sport: sport.map(str::to_owned),
        target_sessions: target,
        window_start: now - Elapsed::days(days_ago),
        window_end: now - Elapsed::hours(1),
        status: CommitmentStatus::Open,
        outcome: None,
        completed_sessions: None,
        swept_at: None,
        reported_at: None,
        created_at: now - Elapsed::days(days_ago),
        updated_at: now - Elapsed::days(days_ago),
        transport_policy: TransportPolicy::AnyTransport,
        ai_consent_sources: Vec::new(),
    }
}

fn activity_at(id: &str, sport: SportType, start: Timestamp) -> Activity {
    ActivityBuilder::new(
        id.to_owned(),
        format!("session {id}"),
        sport,
        start,
        3_600,
        "strava".to_owned(),
    )
    .distance_meters(10_000.0)
    .build()
}

/// Seed activities into the durable cache, which also stamps a fresh
/// `synced_at` — the signal the freshness guard reads.
async fn seed_activities(db: &Database, user: Uuid, tenant: TenantId, activities: &[Activity]) {
    db.repositories()
        .activity_cache
        .upsert_activities(user, &tenant, "strava", activities)
        .await
        .unwrap();
}

async fn fixture() -> (Database, Uuid, TenantId) {
    let db = create_test_db().await;
    let (user, tenant) = seed_user(&db).await;
    (db, user, tenant)
}

#[tokio::test]
async fn three_of_three_is_met_and_reaches_the_athlete() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("run"), 3, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();

    let now = Timestamp::now();
    seed_activities(
        &db,
        user,
        tenant,
        &[
            activity_at("r1", SportType::Run, now - Elapsed::days(5)),
            activity_at("r2", SportType::Run, now - Elapsed::days(3)),
            activity_at("r3", SportType::Run, now - Elapsed::days(2)),
        ],
    )
    .await;

    let reporter = RecordingReporter::open();
    let outcome = tick(&repos, Some(&reporter), None, tenant, user, now)
        .await
        .unwrap();

    assert_eq!(outcome.scanned, 1);
    assert_eq!(outcome.labeled, 1, "the due commitment was counted");
    assert_eq!(outcome.reported, 1, "and the verdict went out");
    assert_eq!(outcome.errors, 0);

    let delivered = reporter.delivered();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].outcome, Some(CommitmentOutcome::Met));
    assert_eq!(delivered[0].completed_sessions, Some(3));
    assert_eq!(delivered[0].target_sessions, 3);
}

#[tokio::test]
async fn two_of_three_is_partial_and_carries_both_numbers() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("run"), 3, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();

    let now = Timestamp::now();
    seed_activities(
        &db,
        user,
        tenant,
        &[
            activity_at("r1", SportType::Run, now - Elapsed::days(5)),
            activity_at("r2", SportType::Run, now - Elapsed::days(2)),
        ],
    )
    .await;

    let reporter = RecordingReporter::open();
    let outcome = tick(&repos, Some(&reporter), None, tenant, user, now)
        .await
        .unwrap();
    assert_eq!(outcome.labeled, 1);
    assert_eq!(outcome.reported, 1);

    let delivered = reporter.delivered();
    assert_eq!(
        delivered[0].outcome,
        Some(CommitmentOutcome::Partial),
        "two of three is neither a success nor a failure"
    );
    assert_eq!(delivered[0].completed_sessions, Some(2));
    assert_eq!(delivered[0].target_sessions, 3);
}

#[tokio::test]
async fn the_wrong_sport_does_not_count() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("run"), 3, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();

    // A ride inside the window warms the cache — so the data IS fresh and a
    // shortfall is believable — but it is not a run.
    let now = Timestamp::now();
    seed_activities(
        &db,
        user,
        tenant,
        &[activity_at("b1", SportType::Ride, now - Elapsed::days(2))],
    )
    .await;

    let reporter = RecordingReporter::open();
    let outcome = tick(&repos, Some(&reporter), None, tenant, user, now)
        .await
        .unwrap();
    assert_eq!(outcome.labeled, 1);
    assert_eq!(
        reporter.delivered()[0].outcome,
        Some(CommitmentOutcome::Missed)
    );
    assert_eq!(reporter.delivered()[0].completed_sessions, Some(0));
}

#[tokio::test]
async fn a_sport_agnostic_commitment_counts_anything() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, None, 2, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();

    let now = Timestamp::now();
    seed_activities(
        &db,
        user,
        tenant,
        &[
            activity_at("r1", SportType::Run, now - Elapsed::days(4)),
            activity_at("b1", SportType::Ride, now - Elapsed::days(2)),
        ],
    )
    .await;

    let reporter = RecordingReporter::open();
    tick(&repos, Some(&reporter), None, tenant, user, now)
        .await
        .unwrap();
    assert_eq!(
        reporter.delivered()[0].outcome,
        Some(CommitmentOutcome::Met)
    );
    assert_eq!(reporter.delivered()[0].completed_sessions, Some(2));
}

#[tokio::test]
async fn a_cold_cache_defers_instead_of_accusing() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("run"), 3, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();

    // No activities seeded at all: the athlete may well have run three times
    // and simply not opened the app since. Nothing has proven a miss.
    let reporter = RecordingReporter::open();
    let outcome = tick(
        &repos,
        Some(&reporter),
        None,
        tenant,
        user,
        Timestamp::now(),
    )
    .await
    .unwrap();

    assert_eq!(outcome.scanned, 1);
    assert_eq!(outcome.deferred, 1, "held for the data to catch up");
    assert_eq!(outcome.labeled, 0, "no verdict was invented");
    assert_eq!(outcome.reported, 0);
    assert!(
        reporter.delivered().is_empty(),
        "the athlete was told nothing"
    );

    // Still open, so a later sweep will try again.
    let due = repos
        .commitments
        .due_commitments_of(
            &tenant.to_string(),
            &user.to_string(),
            Timestamp::now().epoch_seconds(),
            50,
        )
        .await
        .unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].status, CommitmentStatus::Open);
}

#[tokio::test]
async fn a_deferral_that_never_resolves_expires_rather_than_blocking() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let mut c = closed_window_commitment(tenant, user, Some("run"), 3, 30);
    // Eight days past its window with the data still cold — beyond the sweep's
    // staleness horizon, so it must stop head-of-line blocking newer rows.
    c.window_end = Timestamp::now() - Elapsed::days(8);
    repos.commitments.insert_commitment(&c).await.unwrap();

    let reporter = RecordingReporter::open();
    let outcome = tick(
        &repos,
        Some(&reporter),
        None,
        tenant,
        user,
        Timestamp::now(),
    )
    .await
    .unwrap();

    assert_eq!(outcome.expired, 1);
    assert_eq!(outcome.labeled, 0);
    assert_eq!(reporter.delivered(), []);
    assert_eq!(
        repos
            .commitments
            .due_commitments_of(
                &tenant.to_string(),
                &user.to_string(),
                Timestamp::now().epoch_seconds(),
                50,
            )
            .await
            .unwrap(),
        []
    );
}

#[tokio::test]
async fn a_closed_route_holds_the_verdict_for_the_next_pass() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("run"), 3, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();
    let now = Timestamp::now();
    seed_activities(
        &db,
        user,
        tenant,
        &[activity_at("r1", SportType::Run, now - Elapsed::days(2))],
    )
    .await;

    // Every window shut — WhatsApp outside its 24h re-engagement window, say.
    let shut = RecordingReporter::closed();
    let first = tick(&repos, Some(&shut), None, tenant, user, now)
        .await
        .unwrap();
    assert_eq!(first.labeled, 1, "the verdict was still computed");
    assert_eq!(first.reported, 0);
    assert_eq!(first.held, 1, "and held rather than burned");

    // The athlete says something; the window reopens; the next tick delivers.
    let open = RecordingReporter::open();
    let second = tick(&repos, Some(&open), None, tenant, user, Timestamp::now())
        .await
        .unwrap();
    assert_eq!(second.scanned, 0, "nothing new was due");
    assert_eq!(second.reported, 1);
    assert_eq!(
        open.delivered()[0].outcome,
        Some(CommitmentOutcome::Partial)
    );
}

/// One verdict per athlete per local day (Phil, 2026-11-28): two promises
/// closing together reach the athlete on two mornings, and a second pass the
/// same day says nothing more.
#[tokio::test]
async fn one_verdict_a_day_stops_two_verdicts_landing_at_once() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    // Two promises closing the same hour.
    let runs = closed_window_commitment(tenant, user, Some("run"), 2, 7);
    let swims = closed_window_commitment(tenant, user, Some("swim"), 2, 7);
    repos.commitments.insert_commitment(&runs).await.unwrap();
    repos.commitments.insert_commitment(&swims).await.unwrap();

    let now = Timestamp::now();
    seed_activities(
        &db,
        user,
        tenant,
        &[activity_at("r1", SportType::Run, now - Elapsed::days(2))],
    )
    .await;

    let reporter = RecordingReporter::open();
    let (outcome, next) = pass(&repos, Some(&reporter), None, tenant, user, now)
        .await
        .unwrap();

    assert_eq!(outcome.labeled, 2, "both were counted");
    assert_eq!(
        outcome.reported, 1,
        "but the athlete hears about one of them today"
    );
    assert_eq!(outcome.held, 1);
    assert_eq!(reporter.delivered().len(), 1);
    assert!(
        matches!(next, Next::Reported { ref route } if route == "telegram"),
        "bug: a pass that delivered a verdict does not say so: {next:?}"
    );

    // The held one is still labeled and waiting, not lost.
    let pending = repos
        .commitments
        .unreported_commitments_of(&tenant.to_string(), &user.to_string(), 50)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].status, CommitmentStatus::Labeled);

    // A second pass the same day: the day already had its verdict.
    let (again, next) = pass(&repos, Some(&reporter), None, tenant, user, now)
        .await
        .unwrap();
    assert_eq!(
        (again.reported, again.held, reporter.delivered().len()),
        (0, 1, 1),
        "bug: a second verdict reached the athlete the same day: {again:?}"
    );
    assert_eq!(
        next,
        Next::NothingDue { next_due: None },
        "bug: a verdict waiting for another day is not left for the next morning"
    );

    // The next day it goes out, and nothing is left.
    let tomorrow = now + Elapsed::days(1);
    let (second, next) = pass(&repos, Some(&reporter), None, tenant, user, tomorrow)
        .await
        .unwrap();
    assert_eq!(
        (second.reported, reporter.delivered().len()),
        (1, 2),
        "bug: the second verdict did not go out the next day: {second:?}"
    );
    assert!(matches!(next, Next::Reported { .. }), "{next:?}");
    let (rest, next) = pass(&repos, Some(&reporter), None, tenant, user, tomorrow)
        .await
        .unwrap();
    assert_eq!(
        (rest.scanned, rest.reported, next),
        (0, 0, Next::Done),
        "bug: an athlete with nothing left open or labeled is not done"
    );
}

#[tokio::test]
async fn a_sweep_with_no_reporter_still_counts_and_ages_out() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("run"), 2, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();
    let now = Timestamp::now();
    seed_activities(
        &db,
        user,
        tenant,
        &[activity_at("r1", SportType::Run, now - Elapsed::days(2))],
    )
    .await;

    // A build with no messaging rail compiled in.
    let outcome = tick(&repos, None, None, tenant, user, now).await.unwrap();
    assert_eq!(outcome.labeled, 1);
    assert_eq!(outcome.reported, 0);
    assert_eq!(outcome.held, 1);

    // Much later, with still nothing able to deliver, the verdict ages out
    // instead of queueing forever.
    let stale = tick(&repos, None, None, tenant, user, now + Elapsed::days(8))
        .await
        .unwrap();
    assert_eq!(stale.expired, 1);
    assert_eq!(
        repos
            .commitments
            .unreported_commitments_of(&tenant.to_string(), &user.to_string(), 50)
            .await
            .unwrap(),
        []
    );
}

#[tokio::test]
async fn a_cold_cache_is_warmed_by_the_refresh_and_the_verdict_lands() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("run"), 3, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();

    // The athlete ran three times but never opened a chat, so nothing warmed
    // the cache. The refresher stands in for the provider fetch the sweep
    // requests.
    let now = Timestamp::now();
    let refresher = WarmingRefresher::returning(
        Arc::clone(&repos),
        vec![
            activity_at("r1", SportType::Run, now - Elapsed::days(5)),
            activity_at("r2", SportType::Run, now - Elapsed::days(3)),
            activity_at("r3", SportType::Run, now - Elapsed::days(2)),
        ],
    );

    let reporter = RecordingReporter::open();
    let first = tick(&repos, Some(&reporter), Some(&refresher), tenant, user, now)
        .await
        .unwrap();
    assert_eq!(first.deferred, 1, "the cold window was not read as a miss");
    assert_eq!(first.refreshes, 1, "and a refresh ran for it");
    assert_eq!(first.labeled, 0);
    assert_eq!(reporter.delivered(), []);

    let requests = refresher.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, user);
    assert_eq!(requests[0].1, tenant);
    // `window_start` is stored as unix seconds, so compare at that granularity.
    assert_eq!(
        requests[0].2.epoch_seconds(),
        c.window_start.epoch_seconds(),
        "asked for the promise's window"
    );

    // The refresh warmed the cache; the next tick counts and delivers.
    let second = tick(
        &repos,
        Some(&reporter),
        Some(&refresher),
        tenant,
        user,
        Timestamp::now(),
    )
    .await
    .unwrap();
    assert_eq!(second.labeled, 1);
    assert_eq!(second.reported, 1);
    assert_eq!(second.refreshes, 0, "fresh data needs no second refresh");

    let delivered = reporter.delivered();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].outcome, Some(CommitmentOutcome::Met));
    assert_eq!(delivered[0].completed_sessions, Some(3));
}

#[tokio::test]
async fn a_refresh_that_finds_nothing_lets_missed_land_instead_of_expiring() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("run"), 3, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();

    // The provider answers honestly: no activities at all. The fetch-freshness
    // mark still advances, which is exactly what lets the sweep believe the
    // zero instead of deferring this row into unlabeled expiry.
    let refresher = WarmingRefresher::returning(Arc::clone(&repos), Vec::new());
    let reporter = RecordingReporter::open();

    let first = tick(
        &repos,
        Some(&reporter),
        Some(&refresher),
        tenant,
        user,
        Timestamp::now(),
    )
    .await
    .unwrap();
    assert_eq!(first.deferred, 1);
    assert_eq!(first.refreshes, 1);

    let second = tick(
        &repos,
        Some(&reporter),
        Some(&refresher),
        tenant,
        user,
        Timestamp::now(),
    )
    .await
    .unwrap();
    assert_eq!(second.labeled, 1, "an honest zero is a believable verdict");
    assert_eq!(second.reported, 1);

    let delivered = reporter.delivered();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].outcome, Some(CommitmentOutcome::Missed));
    assert_eq!(delivered[0].completed_sessions, Some(0));
}

#[tokio::test]
async fn a_fresh_met_count_requests_no_refresh() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("run"), 2, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();

    let now = Timestamp::now();
    seed_activities(
        &db,
        user,
        tenant,
        &[
            activity_at("r1", SportType::Run, now - Elapsed::days(4)),
            activity_at("r2", SportType::Run, now - Elapsed::days(2)),
        ],
    )
    .await;

    let refresher = WarmingRefresher::returning(Arc::clone(&repos), Vec::new());
    let reporter = RecordingReporter::open();
    let outcome = tick(&repos, Some(&reporter), Some(&refresher), tenant, user, now)
        .await
        .unwrap();

    assert_eq!(outcome.labeled, 1);
    assert_eq!(outcome.refreshes, 0, "the sessions were already here");
    assert_eq!(refresher.requests(), []);
    assert_eq!(
        reporter.delivered()[0].outcome,
        Some(CommitmentOutcome::Met)
    );
}

#[tokio::test]
async fn a_future_window_is_left_alone() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let mut c = closed_window_commitment(tenant, user, Some("run"), 3, 7);
    c.window_end = Timestamp::now() + Elapsed::days(3);
    repos.commitments.insert_commitment(&c).await.unwrap();

    let reporter = RecordingReporter::open();
    let outcome = tick(
        &repos,
        Some(&reporter),
        None,
        tenant,
        user,
        Timestamp::now(),
    )
    .await
    .unwrap();

    assert_eq!(outcome.scanned, 0, "the week is not over yet");
    assert_eq!(outcome.labeled, 0);
    assert_eq!(reporter.delivered(), []);
}

/// carnet#1243: a ride the usr/pwd capture read date-only (midnight UTC of
/// the athlete's day) and the same ride in the athlete's imported export, at
/// its real start past midnight UTC, are one workout: the sweep counts it once.
#[tokio::test]
async fn a_ride_held_live_and_in_the_export_counts_once() {
    let (db, user, tenant) = fixture().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    let c = closed_window_commitment(tenant, user, Some("bike_ride"), 2, 7);
    repos.commitments.insert_commitment(&c).await.unwrap();

    let day = (Timestamp::now() - Elapsed::days(3)).utc_date();
    let midnight = day.at_midnight().and_utc().unwrap();
    let capture = ActivityBuilder::new(
        "16012345678".to_owned(),
        "Evening Ride".to_owned(),
        SportType::Ride,
        midnight,
        2_700,
        "sciotte".to_owned(),
    )
    .source("strava")
    .distance_meters(30_000.0)
    .build();
    let export = ActivityBuilder::new(
        "16012345678".to_owned(),
        "Evening Ride".to_owned(),
        SportType::Ride,
        midnight + Elapsed::hours(25) + Elapsed::minutes(30),
        2_700,
        "strava_archive".to_owned(),
    )
    .distance_meters(30_000.0)
    .build();
    for (key, copy) in [("sciotte", capture), ("strava_archive", export)] {
        repos
            .activity_cache
            .upsert_activities(user, &tenant, key, &[copy])
            .await
            .unwrap();
    }

    let reporter = RecordingReporter::open();
    let outcome = tick(
        &repos,
        Some(&reporter),
        None,
        tenant,
        user,
        Timestamp::now(),
    )
    .await
    .unwrap();

    assert_eq!(outcome.labeled, 1, "{outcome:?}");
    let delivered = reporter.delivered();
    assert_eq!(delivered.len(), 1, "one commitment reported");
    assert_eq!(
        delivered[0].completed_sessions,
        Some(1),
        "two copies of one ride are one session"
    );
    assert_eq!(
        delivered[0].outcome,
        Some(CommitmentOutcome::Partial),
        "one workout of two committed is partial"
    );
}

/// One athlete whose refresh hangs must not stall the others: their pass
/// cuts that refresh at its timeout and keeps the row deferred, and the next
/// athlete's pass still refreshes.
#[tokio::test]
async fn a_stuck_refresh_is_cut_and_the_next_athlete_is_still_refreshed() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (stuck_user, stuck_tenant) = seed_user(&db).await;
    let (user, tenant) = seed_user(&db).await;

    for (t, u) in [(stuck_tenant, stuck_user), (tenant, user)] {
        repos
            .commitments
            .insert_commitment(&closed_window_commitment(t, u, Some("run"), 3, 7))
            .await
            .unwrap();
    }

    let refresher = StuckForOne {
        warming: WarmingRefresher::returning(Arc::clone(&repos), Vec::new()),
        stuck: stuck_user,
    };
    let reporter = RecordingReporter::open();
    let mut outcomes = Vec::new();
    for (t, u) in [(stuck_tenant, stuck_user), (tenant, user)] {
        let swept = tick(
            &repos,
            Some(&reporter),
            Some(&refresher),
            t,
            u,
            Timestamp::now(),
        );
        let outcome = timeout(Duration::from_secs(30), swept)
            .await
            .expect("bug: a stuck refresh stalled the athlete's pass")
            .unwrap();
        outcomes.push(outcome);
    }
    let (stuck, healthy) = (outcomes[0], outcomes[1]);

    assert_eq!(
        (stuck.deferred, healthy.deferred),
        (1, 1),
        "both cold windows deferred: {outcomes:?}"
    );
    assert_eq!(
        (stuck.refreshes_cut, stuck.refreshes),
        (1, 0),
        "bug: the stuck refresh was not cut: {stuck:?}"
    );
    assert_eq!(
        (healthy.refreshes_cut, healthy.refreshes),
        (0, 1),
        "bug: the stuck athlete kept the next one from being refreshed: {healthy:?}"
    );
    let requests = refresher.warming.requests();
    assert_eq!(
        requests.len(),
        1,
        "only the healthy athlete's fetch finished"
    );
    assert_eq!(requests[0].0, user, "bug: the wrong athlete was refreshed");
}
