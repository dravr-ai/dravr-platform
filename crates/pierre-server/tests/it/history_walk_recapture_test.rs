// ABOUTME: A Strava grant whose rows an older capture stored is paged from the head of its list once its session's walk ends
// ABOUTME: Those rows gain the normalized power they lacked, across an instance's death, once per capture, with a live grant only

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The rows an older capture stored, and the walk they are owed (carnet#2118).
//
// This `//!` precedes the module-level `#![cfg]` so the docs survive a build
// without the features.
//
// An athlete holds Strava rows the API grant stored before its mapper read
// normalized power, then signs in to Strava through the usr/pwd session. The
// session lists the same rides and no watts at all, so the grant's row stands
// for each ride every reader serves, without its NP. The session's walk never
// rewrites a row filed under the grant's key; the grant's own phase does,
// from the head of its list, while the grant's coverage record names an older
// capture. It stamps the current one, so it runs once.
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

use crate::helpers::strava_grant::hold_strava_grant;
use crate::history_walk_handoff_test::{
    fixture, walks_told, Fixture, BREAK_COVERAGE_READS, DAY, MEND_COVERAGE_READS, YEAR,
};

use std::time::{Duration, Instant};

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::constants::provider_capture::{current_capture_version, BASELINE_CAPTURE_VERSION};
use pierre_core::models::{Activity, ActivityBuilder, GearRef, SportType};
use pierre_database::repositories::{
    ActivityDetail, BackfillCoverage, BackfillJobKind, BackfillJobState,
};
use pierre_providers::core::ActivityQueryParams;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use pierre_services::live_activities::WriteOrigin;
use pierre_services::training_history_read::{walk_across_pair, PairWalk};
use pierre_tool_runtime::activity_backfill::history_walk::start_history_walk;
use pierre_tool_runtime::activity_backfill::{spawn_activity_backfill, ActivityBackfillJob};
use pierre_tool_runtime::activity_fetch::serve_covered_history;
use pierre_tool_runtime::runtime::WalkTrigger;
use serde_json::{json, Value};
use tokio::time::sleep;

const SESSION: &str = oauth_providers::SCIOTTE;
const GRANT: &str = oauth_providers::STRAVA;

/// Long past what a step whose read was answered takes to settle its row.
const STEP_SETTLE: Duration = Duration::from_secs(1);

/// A power meter's ride: its average, max and normalized watts.
const AVERAGE: u32 = 201;
const MAX: u32 = 612;
const NP: u32 = 226;

/// The starts of the athlete's rides, newest first.
pub(crate) struct Rides {
    /// The session's newest.
    newest: i64,
    /// A metered ride of the last year, held by both sources.
    pub(crate) recent: i64,
    /// A metered ride of the year before, held by both sources.
    pub(crate) earlier: i64,
    /// The session's oldest.
    pub(crate) session_oldest: i64,
    /// One only the API lists, older than the session reaches.
    older: i64,
}

impl Rides {
    pub(crate) fn until(now: i64) -> Self {
        let session_oldest = now - 2 * YEAR;
        Self {
            newest: now - 3 * DAY,
            recent: now - 150 * DAY,
            earlier: now - 500 * DAY,
            session_oldest,
            older: session_oldest - YEAR / 2,
        }
    }

    /// What the session lists.
    fn of_the_session(&self) -> Vec<i64> {
        vec![self.newest, self.recent, self.earlier, self.session_oldest]
    }
}

/// An athlete whose session and Strava account list `rides`, the two metered
/// ones already stored under the grant's key by a capture that read no NP,
/// the recent one with gear and a detail read beside its row. The grant is
/// live when `grant`.
pub(crate) async fn athlete_with_stale_grant_rows(rides: &Rides, grant: bool) -> Fixture {
    let fx = fixture(rides.of_the_session(), 400, grant).await;
    let mut listed = rides.of_the_session();
    listed.push(rides.older);
    fx.strava.serve(listed);
    fx.strava
        .created(Timestamp::now().epoch_seconds() - 4 * YEAR);
    for start in [rides.recent, rides.earlier] {
        fx.strava.carry(
            start,
            json!({
                "average_watts": f64::from(AVERAGE),
                "max_watts": MAX,
                "weighted_average_watts": NP,
                "device_watts": true
            }),
        );
    }
    let stored = [
        stored_without_np(rides.recent)
            .gear(GearRef {
                id: Some("b7".to_owned()),
                name: "Gravel".to_owned(),
            })
            .build(),
        stored_without_np(rides.earlier).build(),
    ];
    fx.resources
        .common
        .live_activities
        .ingest(
            fx.user_id,
            fx.tenant,
            GRANT,
            &stored,
            Timestamp::now(),
            WriteOrigin::Import,
        )
        .await
        .unwrap();
    let detail = ActivityDetail::from_activity(
        &stored_without_np(rides.recent)
            .description("Cols du matin".to_owned())
            .build(),
    );
    let cache = &fx.resources.common.repos.activity_cache;
    assert!(
        cache
            .store_activity_detail(
                fx.user_id,
                &fx.tenant,
                GRANT,
                &rides.recent.to_string(),
                &detail,
                None,
            )
            .await
            .unwrap(),
        "the stale row holds a detail read"
    );
    stamp_capture(&fx, GRANT, BASELINE_CAPTURE_VERSION, rides.earlier).await;
    fx
}

/// The ride starting at `start` as the grant's mapper stored it before it
/// read `weighted_average_watts`.
fn stored_without_np(start: i64) -> ActivityBuilder {
    ActivityBuilder::new(
        start.to_string(),
        "Morning ride".to_owned(),
        SportType::Ride,
        Timestamp::from_epoch_seconds(start).unwrap(),
        3_600,
        GRANT.to_owned(),
    )
    .distance_meters(20_000.0)
    .average_power(AVERAGE)
    .max_power(MAX)
}

/// Record `key`'s coverage as a walk by capture `version` left it.
pub(crate) async fn stamp_capture(fx: &Fixture, key: &str, version: u32, reached: i64) {
    fx.resources
        .common
        .repos
        .activity_cache
        .upsert_backfill_coverage(
            fx.user_id,
            &fx.tenant,
            key,
            BackfillCoverage {
                oldest_reached_ts: reached,
                hit_feed_end: true,
                capture_version: version,
            },
        )
        .await
        .unwrap();
}

/// Ask the walk as a read that found the depth missing does.
pub(crate) async fn ask(fx: &Fixture) -> bool {
    start_history_walk(
        &fx.runtime(),
        fx.user_id,
        fx.tenant,
        GRANT,
        WalkTrigger::DepthMissing,
    )
    .await
}

/// Run the walk to its end, the athlete's `nth` told, its coverage recorded:
/// a walk records it, then tells its end, once its row ended.
pub(crate) async fn walk_out(fx: &Fixture, nth: usize) {
    fx.walk_to_the_end().await;
    walks_told(fx, nth).await;
}

/// The ride starting at `start` as every reader of the stored history serves
/// it: the copies of both keys merged into one session.
pub(crate) async fn served(fx: &Fixture, start: i64) -> Activity {
    let at = Timestamp::from_epoch_seconds(start).unwrap();
    let copies = fx
        .resources
        .common
        .repos
        .activity_cache
        .get_cached_activities(
            fx.user_id,
            &fx.tenant,
            None,
            at - Elapsed::hours(1),
            at + Elapsed::hours(1),
            10,
        )
        .await
        .unwrap();
    let (mut sessions, _) = merge_duplicates(copies, &DedupConfig::default());
    assert_eq!(sessions.len(), 1, "one ride started at {start}");
    sessions.remove(0)
}

/// A session's average, max and normalized watts.
pub(crate) fn watts(activity: &Activity) -> [Option<u32>; 3] {
    [
        activity.average_power(),
        activity.max_power(),
        activity.normalized_power(),
    ]
}

pub(crate) const WITHOUT_NP: [Option<u32>; 3] = [Some(AVERAGE), Some(MAX), None];
pub(crate) const WITH_NP: [Option<u32>; 3] = [Some(AVERAGE), Some(MAX), Some(NP)];

/// How many of Strava's listings read the head of the athlete's list.
fn head_listings(fx: &Fixture) -> usize {
    let today = Timestamp::now().epoch_seconds() - DAY;
    fx.strava
        .listings()
        .iter()
        .filter(|(_, before)| before.is_none_or(|before| before > today))
        .count()
}

/// The walk's cursor and the grant its phase reads, as its row holds them.
async fn phase(fx: &Fixture) -> (Option<String>, Option<i64>) {
    let ledger = &fx.resources.common.repos.activity_backfill_jobs;
    let row = ledger
        .history_walk_row(fx.user_id, fx.tenant, SESSION)
        .await
        .unwrap()
        .expect("the walk's row is kept");
    let cursor = ledger
        .detail_walk_row(fx.user_id, fx.tenant, SESSION, BackfillJobKind::HistoryWalk)
        .await
        .unwrap()
        .and_then(|row| row.before_ts);
    (row.walk_backend, cursor)
}

/// The session's copies of the rides, as stored.
async fn session_copies(fx: &Fixture) -> Vec<Value> {
    fx.resources
        .common
        .repos
        .activity_cache
        .get_cached_activities(
            fx.user_id,
            &fx.tenant,
            Some(SESSION),
            Timestamp::UNIX_EPOCH,
            Timestamp::now(),
            50,
        )
        .await
        .unwrap()
        .iter()
        .map(|activity| serde_json::to_value(activity).unwrap())
        .collect()
}

/// The grant's phase reads its whole list, the years the session covered
/// included: each metered ride's served session gains its NP, the row keeps
/// the gear and the detail read it held, the session's own rows stay as the
/// session listed them, and the phase costs the profile and one list request
/// a year. No ask walks it again, and a later walk of the session, the
/// grant's rows being the current capture's now, hands off below the session.
#[tokio::test]
async fn a_stale_grant_is_paged_from_its_head_once() {
    let now = Timestamp::now().epoch_seconds();
    let rides = Rides::until(now);
    let fx = athlete_with_stale_grant_rows(&rides, true).await;

    assert!(ask(&fx).await, "the session is walked");
    fx.reach_the_api_phase().await;
    assert_eq!(
        watts(&served(&fx, rides.recent).await),
        WITHOUT_NP,
        "the session's copy of a metered ride carries no watts to fill the grant's row with"
    );
    let listed_by_the_session = session_copies(&fx).await;
    assert_eq!(
        listed_by_the_session.len(),
        4,
        "the session's phase stored every ride it lists"
    );

    walk_out(&fx, 1).await;
    assert_eq!(
        fx.state().await,
        Some(BackfillJobState::Walked),
        "bug: the grant's phase does not reach the end of the history"
    );
    for start in [rides.recent, rides.earlier] {
        assert_eq!(
            watts(&served(&fx, start).await),
            WITH_NP,
            "bug: a metered ride above the session's oldest row is still served without its NP"
        );
    }
    let recent = served(&fx, rides.recent).await;
    assert_eq!(
        (
            recent.gear().map(|gear| gear.name.as_str()),
            recent.description()
        ),
        (Some("Gravel"), Some("Cols du matin")),
        "bug: the grant's list read took the gear or the detail the row held"
    );
    assert_eq!(
        session_copies(&fx).await,
        listed_by_the_session,
        "bug: the grant's phase changed the session's own rows"
    );
    assert_eq!(
        fx.rows(GRANT).await,
        5,
        "the grant's phase stores what its list holds, the older ride included"
    );
    assert_eq!(
        (fx.strava.profile_count(), fx.strava.listing_count()),
        (1, 4),
        "bug: four years of history cost more than the profile and a list request a year: {:?}",
        fx.strava.listings()
    );
    assert_eq!(
        fx.strava.detail_count(),
        0,
        "bug: the phase read an activity on its own"
    );
    assert_eq!(head_listings(&fx), 1, "bug: the head is read once");

    assert!(
        !ask(&fx).await,
        "bug: a walk whose grant the current capture read is asked again"
    );
    stamp_capture(&fx, SESSION, BASELINE_CAPTURE_VERSION, rides.session_oldest).await;
    assert!(ask(&fx).await, "a stale session is walked once more");
    let listed = fx.strava.listing_count();
    walk_out(&fx, 2).await;
    let again = fx.strava.listings().split_off(listed);
    assert!(
        !again.is_empty()
            && again
                .iter()
                .all(|(_, before)| before.is_some_and(|before| before <= rides.session_oldest)),
        "bug: a grant the current capture read is paged again above its session: {again:?}"
    );
}

/// The instance running the phase dies twice: before its first page, then
/// between two pages. The row holds the hand-off to the head, then the
/// cursor the first page left, so the sweep reads the list once from its head
/// to its end, the session never again.
#[tokio::test]
async fn an_instance_dying_in_the_phase_leaves_it_to_the_sweep() {
    let now = Timestamp::now().epoch_seconds();
    let rides = Rides::until(now);
    let fx = athlete_with_stale_grant_rows(&rides, true).await;

    assert!(ask(&fx).await, "the session is walked");
    fx.reach_the_api_phase().await;
    let session_reads = fx.session.read_count();
    assert_eq!(
        phase(&fx).await,
        (Some(GRANT.to_owned()), None),
        "bug: the hand-off to the head of the grant's list is not on the row"
    );
    fx.claim_as_a_runner_that_dies().await;
    fx.lapse_leases().await;

    fx.step_until(true, "the phase's first page landed", || async {
        phase(&fx).await.1.is_some()
    })
    .await;
    assert_eq!(
        (head_listings(&fx), fx.strava.listing_count()),
        (1, 1),
        "bug: the phase a dead runner never started does not read the head"
    );
    assert_eq!(
        watts(&served(&fx, rides.earlier).await),
        WITHOUT_NP,
        "the second year is still to be read"
    );
    fx.claim_as_a_runner_that_dies().await;
    fx.lapse_leases().await;
    fx.walk_to_the_end().await;

    assert_eq!(
        fx.state().await,
        Some(BackfillJobState::Walked),
        "bug: a phase its runner died in does not reach its end"
    );
    for start in [rides.recent, rides.earlier] {
        assert_eq!(
            watts(&served(&fx, start).await),
            WITH_NP,
            "bug: a phase its runner died in leaves a ride without its NP"
        );
    }
    assert_eq!(
        (head_listings(&fx), fx.strava.listing_count()),
        (1, 4),
        "bug: a resumed phase reads its pages again: {:?}",
        fx.strava.listings()
    );
    assert_eq!(
        fx.session.read_count(),
        session_reads,
        "bug: a resumed phase reads the session again"
    );
}

/// With no grant, or one Strava refuses, nothing is asked of Strava and the
/// rows stay as they are, through every ask. Once the athlete grants again,
/// the walked session is reopened for the grant's phase from the head.
#[tokio::test]
async fn only_a_live_grant_rewrites_its_rows() {
    let now = Timestamp::now().epoch_seconds();
    let rides = Rides::until(now);
    let fx = athlete_with_stale_grant_rows(&rides, false).await;
    let connections = &fx.resources.common.repos.provider_connections;

    assert!(ask(&fx).await, "the session is walked");
    walk_out(&fx, 1).await;
    hold_strava_grant(&fx.resources, fx.user_id, fx.tenant).await;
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
        !ask(&fx).await,
        "bug: a refused grant beside a walked session starts a walk"
    );
    assert_eq!(
        (fx.strava.profile_count(), fx.strava.listing_count()),
        (0, 0),
        "bug: Strava was asked through no grant, or a refused one"
    );
    for start in [rides.recent, rides.earlier] {
        assert_eq!(
            watts(&served(&fx, start).await),
            WITHOUT_NP,
            "bug: a row changed with no live grant to read it"
        );
    }
    assert_eq!(fx.rows(GRANT).await, 2, "the grant's rows are left alone");

    connections
        .mark_active(fx.user_id, fx.tenant, GRANT)
        .await
        .unwrap();
    assert!(
        ask(&fx).await,
        "bug: a grant live again beside a walked session owes no phase"
    );
    let session_reads = fx.session.read_count();
    walk_out(&fx, 2).await;
    for start in [rides.recent, rides.earlier] {
        assert_eq!(
            watts(&served(&fx, start).await),
            WITH_NP,
            "bug: a grant live again leaves its stale rows above the session as they were"
        );
    }
    assert_eq!(
        (head_listings(&fx), fx.session.read_count()),
        (1, session_reads),
        "bug: the reopened phase reads the head more than once, or the session again"
    );
}

/// A coverage record that cannot be read as the session's phase ends settles
/// nothing: the step is tried again, and the hand-off is written once the
/// record says the grant's rows are an older capture's.
#[tokio::test]
async fn an_unreadable_record_holds_the_hand_off() {
    let now = Timestamp::now().epoch_seconds();
    let rides = Rides::until(now);
    let fx = athlete_with_stale_grant_rows(&rides, true).await;

    assert!(ask(&fx).await, "the session is walked");
    fx.step_until(true, "the session's first page landed", || async {
        phase(&fx).await.1.is_some()
    })
    .await;
    fx.execute(BREAK_COVERAGE_READS).await;
    let read = fx.session.read_count();
    while fx.session.read_count() == read {
        fx.sweep(true).await;
    }
    sleep(STEP_SETTLE).await;
    let held = phase(&fx).await.0;
    fx.execute(MEND_COVERAGE_READS).await;
    assert_eq!(
        held, None,
        "bug: the hand-off was written with the grant's record unread"
    );

    fx.lapse_leases().await;
    walk_out(&fx, 1).await;
    assert_eq!(
        watts(&served(&fx, rides.recent).await),
        WITH_NP,
        "bug: a record unread for a moment leaves the stale rows for good"
    );
    assert_eq!(
        current_capture_version(GRANT),
        fx.resources
            .common
            .repos
            .activity_cache
            .get_backfill_coverage(fx.user_id, &fx.tenant, GRANT)
            .await
            .unwrap()
            .expect("the phase records the grant's coverage")
            .capture_version,
        "bug: the phase does not stamp the grant's current capture"
    );
}

/// What `key`'s coverage record says, once a read under it left one.
pub(crate) async fn coverage(fx: &Fixture, key: &str) -> BackfillCoverage {
    fx.resources
        .common
        .repos
        .activity_cache
        .get_backfill_coverage(fx.user_id, &fx.tenant, key)
        .await
        .unwrap()
        .expect("a read under the key records its coverage")
}

/// What the ledger says of the walk of the session's history.
async fn session_walk(fx: &Fixture) -> PairWalk {
    walk_across_pair(&fx.resources.common.repos, fx.user_id, fx.tenant, SESSION)
        .await
        .unwrap()
}

/// The session's copy of the ride starting at `start` as a capture that read
/// no distance stored it.
async fn hold_session_ride_without_distance(fx: &Fixture, start: i64) {
    let ride = ActivityBuilder::new(
        format!("9{start}"),
        "Sortie".to_owned(),
        SportType::Ride,
        Timestamp::from_epoch_seconds(start).unwrap(),
        3_600,
        SESSION.to_owned(),
    )
    .source(GRANT)
    .build();
    fx.resources
        .common
        .live_activities
        .ingest(
            fx.user_id,
            fx.tenant,
            SESSION,
            &[ride],
            Timestamp::now(),
            WriteOrigin::Import,
        )
        .await
        .unwrap();
}

/// A question about one deep window reads that window alone, over a history
/// an older capture stored. The store answers it from then on, and the rows
/// outside it are not taken for the current capture's: the walk the history
/// is owed is asked there and then, rewrites them, and is the last.
#[tokio::test]
async fn a_window_read_over_an_older_capture_asks_the_walk_it_is_owed() {
    let now = Timestamp::now().epoch_seconds();
    let rides = Rides::until(now);
    let fx = fixture(rides.of_the_session(), 400, false).await;
    assert!(ask(&fx).await, "the session is walked");
    walk_out(&fx, 1).await;
    assert_eq!(
        session_walk(&fx).await,
        PairWalk::Walked,
        "a walk that ended"
    );

    // The history as an older capture left it, one ride short of a field.
    stamp_capture(&fx, SESSION, BASELINE_CAPTURE_VERSION, rides.session_oldest).await;
    hold_session_ride_without_distance(&fx, rides.earlier).await;
    let window = ActivityQueryParams {
        after: Some(now - 200 * DAY),
        before: Some(now - 100 * DAY),
        limit: Some(2_000),
        offset: None,
    };
    let read = fx.session.read_count();
    assert!(
        spawn_activity_backfill(ActivityBackfillJob {
            resources: fx.runtime(),
            user_id: fx.user_id,
            tenant_id: fx.tenant,
            tenant_id_str: Some(fx.tenant.to_string()),
            provider_name: SESSION.to_owned(),
            query_params: window.clone(),
            pierre_conversation_id: None,
            kind: BackfillJobKind::Backfill,
            turn_id: None,
            asked_message_id: None,
            walk_sport: None,
        })
        .await,
        "the window is read"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while session_walk(&fx).await == PairWalk::Open || fx.session.read_count() == read {
        assert!(Instant::now() < deadline, "the window's read asked no walk");
        sleep(Duration::from_millis(50)).await;
    }
    assert_ne!(
        session_walk(&fx).await,
        PairWalk::Walked,
        "bug: one window read by the current capture hides every older row outside it"
    );
    let answered = serve_covered_history(
        &fx.runtime(),
        SESSION,
        fx.user_id,
        fx.tenant,
        &window,
        window.before,
    )
    .await
    .expect("bug: the window just read is read again by the next ask");
    assert_eq!(
        answered.activities.len(),
        1,
        "the window holds the recent ride"
    );

    walk_out(&fx, 2).await;
    assert_eq!(
        served(&fx, rides.earlier).await.distance_meters(),
        Some(20_000.0),
        "bug: the walk leaves a row the older capture stored"
    );
    assert_eq!(
        session_walk(&fx).await,
        PairWalk::Walked,
        "bug: a walk that ended still owes itself"
    );
    assert!(!ask(&fx).await, "bug: a walk that ended is walked again");
}

/// A walk an older capture started and the current one finished stored its
/// first years under the older one: its end is no end of the current
/// capture's, so the history is walked once more, from the head.
#[tokio::test]
async fn a_walk_two_captures_shared_is_walked_once_more() {
    let now = Timestamp::now().epoch_seconds();
    let rides = Rides::until(now);
    let fx = fixture(rides.of_the_session(), 400, false).await;
    assert!(ask(&fx).await, "the session is walked");
    fx.step_until(true, "the session's first page landed", || async {
        phase(&fx).await.1.is_some()
    })
    .await;
    // What the older build's step recorded.
    let reached = phase(&fx).await.1.expect("the first page moved the cursor");
    fx.resources
        .common
        .repos
        .activity_cache
        .upsert_backfill_coverage(
            fx.user_id,
            &fx.tenant,
            SESSION,
            BackfillCoverage {
                oldest_reached_ts: reached,
                hit_feed_end: false,
                capture_version: BASELINE_CAPTURE_VERSION,
            },
        )
        .await
        .unwrap();
    walk_out(&fx, 1).await;
    assert_eq!(
        session_walk(&fx).await,
        PairWalk::Open,
        "bug: the end of a walk an older capture started hides the rows it stored"
    );

    let read = fx.session.read_count();
    assert!(ask(&fx).await, "bug: the history is not walked once more");
    walk_out(&fx, 2).await;
    assert_eq!(
        fx.session.read_count(),
        read + 2,
        "the walk reads the session from its head to its end"
    );
    assert_eq!(
        session_walk(&fx).await,
        PairWalk::Walked,
        "bug: a walk of one capture leaves its history owed another"
    );
}
