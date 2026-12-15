// ABOUTME: Unit tests for the historical-gate pure decisions — depth-coverage, feed-end, response-cache eligibility, list ordering
// ABOUTME: The decisions behind the self-healing gate (serve vs re-backfill), what bypasses the response cache, and sort_by ordering
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(missing_docs)]
#![allow(clippy::unwrap_used)]

use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth_providers::{INTERVALS_ICU, SCIOTTE, SCIOTTE_GARMIN, STRAVA};
use pierre_core::constants::provider_capture::{
    current_capture_version, BASELINE_CAPTURE_VERSION, INTERVALS_ICU_CAPTURE_VERSION,
    SCIOTTE_STRAVA_CAPTURE_VERSION, STRAVA_CAPTURE_VERSION,
};
use pierre_core::models::{Activity, ActivityBuilder, SportType};
use pierre_database::repositories::{historical_depth_covered, BackfillCoverage};
use pierre_tool_runtime::activity_backfill::backfill_covered_floor_ts;
use pierre_tool_runtime::activity_fetch::{historical_head_slice, sort_activities};
use pierre_tool_runtime::implementations::data_helpers::response_cache_eligible;

// Jan 1 2022 and a few reference points (unix seconds).
const JAN_2022: i64 = 1_640_995_200;
const JUL_2022: i64 = 1_657_000_000; // mid-2022, newer than JAN_2022
const DEC_2021: i64 = 1_640_000_000; // older than JAN_2022
const JAN_2024: i64 = 1_704_067_200; // Jan 1 2024 00:00:00

#[test]
fn no_coverage_record_is_not_covered() {
    // Never backfilled — the cached rows (if any) are an unverified slice.
    assert!(!historical_depth_covered(
        None,
        JAN_2022,
        BASELINE_CAPTURE_VERSION
    ));
}

#[test]
fn open_before_with_clip_below_now_appends_the_head_slice() {
    // "Everything since Jan 2022" asked in Jan 2024: the coverage read is
    // clipped at Jan 2023, so the head slice (Jan 2023, now] must be read too
    // — the 2026-07-20 regression served a list topping out a year above
    // `after` and the agent reported "nothing newer" against fresh cache rows.
    let clip = JAN_2022 + 365 * 24 * 60 * 60;
    assert_eq!(
        historical_head_slice(None, Some(clip), JAN_2024),
        Some(clip)
    );
}

#[test]
fn bounded_before_needs_no_head_slice() {
    // The caller bounded the window ("my 2022 races") — nothing was clipped.
    let clip = JAN_2022 + 365 * 24 * 60 * 60;
    assert_eq!(
        historical_head_slice(Some(clip), Some(clip), JAN_2024),
        None
    );
}

#[test]
fn clip_at_or_past_now_needs_no_head_slice() {
    // `after` is less than a year old: the clip already reaches past `now`,
    // the coverage read IS the full window.
    assert_eq!(historical_head_slice(None, Some(JAN_2024), JAN_2024), None);
    assert_eq!(
        historical_head_slice(None, Some(JAN_2024 + 1), JAN_2024),
        None
    );
}

#[test]
fn backfill_reached_the_requested_floor_is_covered() {
    // Reached exactly the requested floor: oldest_reached <= after.
    let c = BackfillCoverage {
        oldest_reached_ts: JAN_2022,
        hit_feed_end: false,
        capture_version: BASELINE_CAPTURE_VERSION,
    };
    assert!(historical_depth_covered(
        Some(c),
        JAN_2022,
        BASELINE_CAPTURE_VERSION
    ));
}

#[test]
fn backfill_reached_deeper_than_requested_is_covered() {
    let c = BackfillCoverage {
        oldest_reached_ts: DEC_2021,
        hit_feed_end: false,
        capture_version: BASELINE_CAPTURE_VERSION,
    };
    assert!(historical_depth_covered(
        Some(c),
        JAN_2022,
        BASELINE_CAPTURE_VERSION
    ));
}

#[test]
fn shallow_backfill_short_of_floor_is_not_covered() {
    // Oldest reached is July 2022 but the request asks back to January and the
    // feed did NOT end — exactly the "2022 starts in July" partial. Re-backfill.
    let c = BackfillCoverage {
        oldest_reached_ts: JUL_2022,
        hit_feed_end: false,
        capture_version: BASELINE_CAPTURE_VERSION,
    };
    assert!(!historical_depth_covered(
        Some(c),
        JAN_2022,
        BASELINE_CAPTURE_VERSION
    ));
}

#[test]
fn feed_end_short_of_floor_is_covered() {
    // Oldest reached is July 2022, short of the January request, BUT the feed
    // ended there — the athlete genuinely has no older data, so it is covered
    // and must NOT loop re-reading.
    let c = BackfillCoverage {
        oldest_reached_ts: JUL_2022,
        hit_feed_end: true,
        capture_version: BASELINE_CAPTURE_VERSION,
    };
    assert!(historical_depth_covered(
        Some(c),
        JAN_2022,
        BASELINE_CAPTURE_VERSION
    ));
}

#[test]
fn covered_floor_is_the_requested_after_when_not_count_capped() {
    // A year query asks back to Jan 1 00:00 but the oldest activity sits in
    // mid-year; the read was not count-capped, so it returned the WHOLE
    // window. The covered floor is the requested `after` (Jan 2022), NOT the
    // oldest activity (Jul 2022) — otherwise the same year is re-read forever
    // because oldest > after.
    assert_eq!(
        backfill_covered_floor_ts(JAN_2022, JUL_2022, 46, 2_000),
        JAN_2022
    );
}

#[test]
fn covered_floor_is_the_oldest_activity_when_count_capped() {
    // Filled the fetch limit: the read stopped early, so it can only claim
    // down to the oldest activity it actually fetched, not the requested floor.
    assert_eq!(
        backfill_covered_floor_ts(JAN_2022, JUL_2022, 2_000, 2_000),
        JUL_2022
    );
}

#[test]
fn covered_floor_clamps_to_oldest_when_the_session_read_overshoots_the_floor() {
    // Defensive: if a session read returns an activity older than the requested
    // `after`, the deeper of the two is covered.
    assert_eq!(
        backfill_covered_floor_ts(JAN_2022, DEC_2021, 200, 2_000),
        DEC_2021
    );
}

#[test]
fn coverage_written_by_an_older_capture_is_not_covered() {
    // 2026-09-18: the Strava session capture lost elevation for two weeks, the
    // athlete's whole history was backfilled in that period, and the coverage
    // row went on vouching for it. Deep enough, and written by a capture that
    // could not read the field — it has to re-capture, not serve.
    let c = BackfillCoverage {
        oldest_reached_ts: DEC_2021,
        hit_feed_end: false,
        capture_version: BASELINE_CAPTURE_VERSION,
    };
    assert!(!historical_depth_covered(
        Some(c),
        JAN_2022,
        SCIOTTE_STRAVA_CAPTURE_VERSION
    ));
}

#[test]
fn feed_end_does_not_excuse_an_older_capture() {
    // "The feed is exhausted" says no older data exists. It says nothing about
    // whether the rows above that floor were read by the current capture.
    let c = BackfillCoverage {
        oldest_reached_ts: JUL_2022,
        hit_feed_end: true,
        capture_version: BASELINE_CAPTURE_VERSION,
    };
    assert!(!historical_depth_covered(
        Some(c),
        JAN_2022,
        SCIOTTE_STRAVA_CAPTURE_VERSION
    ));
}

#[test]
fn strava_history_backfilled_before_carnet_2105_is_captured_again() {
    // A Strava history backfilled at the baseline holds the watts Strava
    // estimated as measured power, and metered rides cached before NP was
    // read without it: however deep, it is re-captured rather than served.
    let before = BackfillCoverage {
        oldest_reached_ts: DEC_2021,
        hit_feed_end: true,
        capture_version: BASELINE_CAPTURE_VERSION,
    };
    assert!(
        !historical_depth_covered(Some(before), JAN_2022, current_capture_version(STRAVA)),
        "bug: a baseline Strava backfill still vouches for its rows"
    );
    let recaptured = BackfillCoverage {
        capture_version: current_capture_version(STRAVA),
        ..before
    };
    assert!(
        historical_depth_covered(Some(recaptured), JAN_2022, current_capture_version(STRAVA)),
        "bug: a Strava re-capture at the current version is not judged on its depth"
    );
}

#[test]
fn coverage_at_the_current_capture_is_judged_on_depth_alone() {
    let reached = BackfillCoverage {
        oldest_reached_ts: DEC_2021,
        hit_feed_end: false,
        capture_version: SCIOTTE_STRAVA_CAPTURE_VERSION,
    };
    assert!(historical_depth_covered(
        Some(reached),
        JAN_2022,
        SCIOTTE_STRAVA_CAPTURE_VERSION
    ));
    // A re-capture that only went sixteen weeks deep replaces the old record,
    // and must not be read as covering the depth the old one claimed.
    let shallow = BackfillCoverage {
        oldest_reached_ts: JAN_2024,
        hit_feed_end: false,
        capture_version: SCIOTTE_STRAVA_CAPTURE_VERSION,
    };
    assert!(!historical_depth_covered(
        Some(shallow),
        JAN_2022,
        SCIOTTE_STRAVA_CAPTURE_VERSION
    ));
}

#[test]
fn only_corrected_captures_sit_above_the_baseline() {
    // The version is per provider: bumping one capture must not send every
    // athlete of another back through a backfill their rows never needed.
    assert_eq!(
        current_capture_version(SCIOTTE),
        SCIOTTE_STRAVA_CAPTURE_VERSION
    );
    assert!(
        current_capture_version(SCIOTTE) > BASELINE_CAPTURE_VERSION,
        "bug: the session's corrected capture has to compare above the rows it supersedes"
    );
    assert_eq!(
        current_capture_version(SCIOTTE_GARMIN),
        BASELINE_CAPTURE_VERSION
    );
    // Strava's API capture 1 leaves out the watts Strava estimated and keeps a
    // metered ride's NP (carnet#2105): its rows replace every row a baseline
    // capture backfilled.
    assert_eq!(
        current_capture_version(STRAVA),
        STRAVA_CAPTURE_VERSION,
        "bug: a Strava backfill must stamp the Strava capture version"
    );
    assert!(
        current_capture_version(STRAVA) > BASELINE_CAPTURE_VERSION,
        "bug: Strava's corrected capture has to compare above the rows it supersedes"
    );
    // Intervals.icu's capture 1 starts an activity at its UTC instant, not at
    // its wall clock read as UTC: its rows replace every row a baseline
    // capture backfilled.
    assert_eq!(
        current_capture_version(INTERVALS_ICU),
        INTERVALS_ICU_CAPTURE_VERSION,
        "bug: an intervals.icu backfill must stamp the intervals.icu capture version"
    );
    assert!(
        current_capture_version(INTERVALS_ICU) > BASELINE_CAPTURE_VERSION,
        "bug: intervals.icu's corrected capture has to compare above the rows it supersedes"
    );
}

#[test]
fn shallow_year_coverage_does_not_cover_a_deeper_year() {
    // Regression for the "No push / 2022 served empty" outage: a 2024-bounded
    // backfill records covered floor = Jan 2024. A later 2022 ask must NOT read
    // as covered (oldest_reached_ts > after, hit_feed_end false) — it has to
    // re-backfill and push, not serve an empty slice from the 2024-only cache.
    let c = BackfillCoverage {
        oldest_reached_ts: JAN_2024,
        hit_feed_end: false,
        capture_version: BASELINE_CAPTURE_VERSION,
    };
    assert!(!historical_depth_covered(
        Some(c),
        JAN_2022,
        BASELINE_CAPTURE_VERSION
    ));
}

#[test]
fn recent_query_uses_the_response_cache() {
    // Not historical, default sort: the ordinary recent path — the response
    // cache is its only read-cache between a turn and a live fetch. It holds
    // summaries; a hit details the recent window from the stored details.
    assert!(
        response_cache_eligible(false, false, false),
        "bug: an ordinary recent read must use the response cache"
    );
}

#[test]
fn historical_query_bypasses_the_response_cache() {
    // Regression for 9bff5a72a: a deep historical `after` must NOT consult the
    // response cache — a TTL'd hit short-circuited the coverage-aware gate and
    // kept serving the stale slice after the coverage purge ("2022 stuck at
    // Jul–Dec"). Excluding it from the WRITE too stops dead never-read entries.
    assert!(
        !response_cache_eligible(false, true, false),
        "bug: a historical window must bypass the response cache"
    );
}

#[test]
fn explicit_detail_query_bypasses_the_response_cache() {
    // The cache key omits `mode`, and a hit reads no provider: an explicit
    // `mode=detailed` served from a summary call's entry would carry no
    // detail for its older rows.
    assert!(
        !response_cache_eligible(true, false, false),
        "bug: an explicit mode=detailed must bypass the response cache"
    );
}

#[test]
fn custom_sort_query_bypasses_the_response_cache() {
    // The cache key omits sort_by and the cached-serve path re-orders by date,
    // so a "longest to shortest" (non-default sort) ask must bypass the cache —
    // otherwise it could serve a date-ordered cached slice for a distance sort.
    assert!(
        !response_cache_eligible(false, false, true),
        "bug: a custom sort must bypass the response cache"
    );
}

/// Build a Run activity with an explicit id, start date, distance (km) and
/// duration (s) so an ordering test can place it deterministically.
fn act(id: &str, start_ts: i64, km: f64, duration_s: u64) -> Activity {
    ActivityBuilder::new(
        id.to_owned(),
        id.to_owned(),
        SportType::Run,
        Timestamp::from_epoch_seconds(start_ts).unwrap(),
        duration_s,
        "strava".to_owned(),
    )
    .distance_meters(km * 1000.0)
    .build()
}

fn ids(activities: &[Activity]) -> Vec<String> {
    activities.iter().map(|a| a.id().to_owned()).collect()
}

#[test]
fn sort_activities_honors_distance_date_and_duration() {
    // a: newest, mid distance, mid duration | b: oldest, longest, longest time
    // | c: middle date, shortest, shortest time.
    let base = vec![
        act("a", JAN_2024, 10.0, 3_600),
        act("b", DEC_2021, 42.0, 14_400),
        act("c", JUL_2022, 5.0, 1_800),
    ];

    let sorted = |key: &str| {
        let mut v = base.clone();
        sort_activities(&mut v, key);
        ids(&v)
    };

    // Distance: longest→shortest and the reverse.
    assert_eq!(sorted("distance_desc"), ["b", "a", "c"]);
    assert_eq!(sorted("distance_asc"), ["c", "a", "b"]);
    // Date: newest→oldest (default) and oldest→newest.
    assert_eq!(sorted("date_desc"), ["a", "c", "b"]);
    assert_eq!(sorted("date_asc"), ["b", "c", "a"]);
    // Duration: longest→shortest and the reverse.
    assert_eq!(sorted("duration_desc"), ["b", "a", "c"]);
    assert_eq!(sorted("duration_asc"), ["c", "a", "b"]);
    // Unknown key falls back to newest-first (date_desc).
    assert_eq!(sorted("bogus"), ["a", "c", "b"]);
}
