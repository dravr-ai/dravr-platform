// ABOUTME: Endurance Phase 1 unit tests for build_latest_snapshot — IF / EF / VI / decoupling / zones
// ABOUTME: Pure-function tests against synthetic Activity inputs to lock in the deterministic-output contract
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_cageux::config::intelligence::AlgorithmConfig;
use dravr_cageux::models::activity::{Activity, ActivityBuilder, TimeSeriesData};
use dravr_cageux::models::sport::SportType;
use dravr_cageux::zones::HrZones;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::zones::HrZonesUnavailable;
use pierre_fitness_compute::latest_snapshot::{build_latest_snapshot, MAX_WINDOW_DAYS};

/// What an athlete with no saved heart rates has instead of zones.
static NO_PROFILE: HrZonesUnavailable = HrZonesUnavailable::NoProfile;

fn no_zones() -> Result<&'static HrZones, &'static HrZonesUnavailable> {
    Err(&NO_PROFILE)
}

/// An intermediate athlete's zones (`VO2max` 45, resting 50, max 200): five
/// zones and no zone 6.
fn intermediate_zones() -> HrZones {
    HrZones::karvonen_tiered(45.0, 50, 200).unwrap()
}

/// A heart rate inside zone `zone` of `zones`, one beat above its floor.
fn bpm_in_zone(zones: &HrZones, zone: u8) -> u32 {
    let band = zones.zones().iter().find(|b| b.zone == zone).unwrap();
    u32::from(band.lower_bpm) + 1
}

struct SyntheticActivity<'a> {
    id: &'a str,
    days_ago: i64,
    duration_seconds: u64,
    distance_meters: f64,
    avg_hr: Option<u32>,
    avg_power: Option<u32>,
    normalized_power: Option<u32>,
    streams: Option<TimeSeriesData>,
}

fn synthetic_activity(spec: SyntheticActivity<'_>) -> Activity {
    let mut builder = ActivityBuilder::new(
        spec.id.to_owned(),
        format!("Test {}", spec.id),
        SportType::Ride,
        Timestamp::now() - Elapsed::days(spec.days_ago),
        spec.duration_seconds,
        "synthetic".to_owned(),
    );
    if spec.distance_meters > 0.0 {
        builder = builder.distance_meters(spec.distance_meters);
    }
    if let Some(v) = spec.avg_hr {
        builder = builder.average_heart_rate(v);
    }
    if let Some(v) = spec.avg_power {
        builder = builder.average_power(v);
    }
    if let Some(v) = spec.normalized_power {
        builder = builder.normalized_power(v);
    }
    if let Some(stream) = spec.streams {
        builder = builder.time_series_data(stream);
    }
    builder.build()
}

fn typical_run(id: &str, days_ago: i64, np: Option<u32>) -> Activity {
    synthetic_activity(SyntheticActivity {
        id,
        days_ago,
        duration_seconds: 3600,
        distance_meters: 10_000.0,
        avg_hr: Some(150),
        avg_power: Some(180),
        normalized_power: np,
        streams: None,
    })
}

fn flat_power_stream(seconds: usize, watts: u32) -> TimeSeriesData {
    let timestamps: Vec<u32> = (0..seconds)
        .map(|i| u32::try_from(i).unwrap_or(u32::MAX))
        .collect();
    let power: Vec<Option<u32>> = vec![Some(watts); seconds];
    TimeSeriesData {
        timestamps,
        heart_rate: None,
        power: Some(power),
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

fn flat_hr_stream(seconds: usize, bpm: u32) -> TimeSeriesData {
    let timestamps: Vec<u32> = (0..seconds)
        .map(|i| u32::try_from(i).unwrap_or(u32::MAX))
        .collect();
    let heart_rate: Vec<Option<u32>> = vec![Some(bpm); seconds];
    TimeSeriesData {
        timestamps,
        heart_rate: Some(heart_rate),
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

#[test]
fn empty_input_yields_empty_snapshot_with_clamped_window() {
    let snap = build_latest_snapshot(&[], 9999, None, &AlgorithmConfig::default(), no_zones());
    assert_eq!(snap.activity_count, 0);
    assert_eq!(snap.activities.len(), 0);
    assert!(snap.avg_intensity_factor.is_none());
    assert!(snap.aggregated_zone_distribution.is_none());
    assert!(snap.window_days <= MAX_WINDOW_DAYS);
    assert!(snap.window_days >= 1);
}

#[test]
fn intensity_factor_uses_normalized_power_over_ftp() {
    let activity = typical_run("a1", 1, Some(200));
    let snap = build_latest_snapshot(
        &[activity],
        7,
        Some(250),
        &AlgorithmConfig::default(),
        no_zones(),
    );
    assert_eq!(snap.activity_count, 1);
    let metrics = snap.activities[0].metrics;
    let intensity = metrics.intensity_factor.expect("intensity factor present");
    assert!(
        (intensity - 0.8).abs() < 1e-9,
        "expected IF = NP/FTP = 200/250 = 0.8, got {intensity}"
    );
}

#[test]
fn variability_index_is_normalized_over_average_power() {
    let activity = synthetic_activity(SyntheticActivity {
        id: "vi-1",
        days_ago: 1,
        duration_seconds: 3600,
        distance_meters: 10_000.0,
        avg_hr: None,
        avg_power: Some(180),
        normalized_power: Some(200),
        streams: None,
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        no_zones(),
    );
    let vi = snap.activities[0]
        .metrics
        .variability_index
        .expect("variability index present");
    assert!(
        (vi - (200.0 / 180.0)).abs() < 1e-9,
        "expected VI = NP/avg_power, got {vi}"
    );
}

#[test]
fn efficiency_factor_uses_avg_hr() {
    let activity = typical_run("ef-1", 1, Some(200));
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        no_zones(),
    );
    let ef = snap.activities[0]
        .metrics
        .efficiency_factor
        .expect("efficiency factor present");
    assert!(
        (ef - (200.0 / 150.0)).abs() < 1e-9,
        "expected EF = NP/avg_hr, got {ef}"
    );
}

#[test]
fn missing_ftp_skips_intensity_factor_and_does_not_substitute() {
    let activity = typical_run("no-ftp", 1, Some(200));
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        no_zones(),
    );
    assert!(
        snap.activities[0].metrics.intensity_factor.is_none(),
        "no FTP must not produce a virtual IF"
    );
    assert!(snap.avg_intensity_factor.is_none());
}

#[test]
fn missing_power_stream_skips_normalized_power_metrics() {
    let activity = synthetic_activity(SyntheticActivity {
        id: "no-power",
        days_ago: 1,
        duration_seconds: 3600,
        distance_meters: 10_000.0,
        avg_hr: Some(150),
        avg_power: None,
        normalized_power: None,
        streams: None,
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        Some(250),
        &AlgorithmConfig::default(),
        no_zones(),
    );
    let metrics = snap.activities[0].metrics;
    assert!(metrics.intensity_factor.is_none());
    assert!(metrics.efficiency_factor.is_none());
    assert!(metrics.variability_index.is_none());
}

#[test]
fn zone_distribution_buckets_against_user_zones() {
    let zones = intermediate_zones();
    let bpm = bpm_in_zone(&zones, 2);
    let activity = synthetic_activity(SyntheticActivity {
        id: "zone-test",
        days_ago: 0,
        duration_seconds: 300,
        distance_meters: 2_000.0,
        avg_hr: Some(bpm),
        avg_power: None,
        normalized_power: None,
        streams: Some(flat_hr_stream(300, bpm)),
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        Ok(&zones),
    );
    let zd = snap.activities[0]
        .zone_distribution
        .expect("zone distribution present");
    // 300 samples × 1s gap = 300 seconds, all of them in Z2.
    assert_eq!(zd.z2_seconds, 300);
    assert_eq!(zd.z1_seconds, 0);
    assert_eq!(zd.z3_seconds, 0);
    assert_eq!(zd.z6_seconds, 0);
    assert_eq!(zd.above_max_seconds, 0);
    assert_eq!(snap.aggregated_zone_distribution.unwrap().z2_seconds, 300);
    assert!(snap.zone_distribution_unavailable.is_none());
}

#[test]
fn zone_6_time_is_counted_for_an_athlete_whose_tier_has_one() {
    // An advanced athlete (VO2max 55, resting 50, max 200) has a zone 6 above
    // zone 5 that ends at their maximum; a reading past the maximum is kept
    // apart from it.
    let zones = HrZones::karvonen_tiered(55.0, 50, 200).unwrap();
    let z6 = zones.zones().iter().find(|b| b.zone == 6).expect("zone 6");
    assert_eq!(z6.upper_bpm, 200);
    let in_zone_6 = synthetic_activity(SyntheticActivity {
        id: "zone-6",
        days_ago: 0,
        duration_seconds: 120,
        distance_meters: 1_000.0,
        avg_hr: Some(u32::from(z6.upper_bpm)),
        avg_power: None,
        normalized_power: None,
        streams: Some(flat_hr_stream(120, u32::from(z6.upper_bpm))),
    });
    let past_max = synthetic_activity(SyntheticActivity {
        id: "past-max",
        days_ago: 0,
        duration_seconds: 60,
        distance_meters: 500.0,
        avg_hr: Some(205),
        avg_power: None,
        normalized_power: None,
        streams: Some(flat_hr_stream(60, 205)),
    });
    let snap = build_latest_snapshot(
        &[in_zone_6, past_max],
        7,
        None,
        &AlgorithmConfig::default(),
        Ok(&zones),
    );
    let aggregate = snap.aggregated_zone_distribution.expect("aggregate");
    assert_eq!(aggregate.z6_seconds, 120);
    assert_eq!(aggregate.z5_seconds, 0);
    assert_eq!(aggregate.above_max_seconds, 60);
    assert_eq!(aggregate.total_seconds(), 180);
}

#[test]
fn without_the_athletes_zones_there_is_no_distribution_and_the_reason_says_why() {
    let activity = synthetic_activity(SyntheticActivity {
        id: "no-zones",
        days_ago: 0,
        duration_seconds: 300,
        distance_meters: 2_000.0,
        avg_hr: Some(150),
        avg_power: None,
        normalized_power: None,
        streams: Some(flat_hr_stream(300, 150)),
    });
    let missing = HrZonesUnavailable::MissingHeartRates {
        resting_hr: true,
        max_hr: false,
    };
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        Err(&missing),
    );
    assert!(snap.activities[0].zone_distribution.is_none());
    assert!(snap.aggregated_zone_distribution.is_none());
    assert_eq!(
        snap.zone_distribution_unavailable.as_deref(),
        Some(missing.reason().as_str())
    );
}

/// `stream` with every `every`-th heart-rate and power sample turned into a gap.
fn with_gaps(mut stream: TimeSeriesData, every: usize) -> TimeSeriesData {
    for channel in [stream.heart_rate.as_mut(), stream.power.as_mut()]
        .into_iter()
        .flatten()
    {
        for (i, sample) in channel.iter_mut().enumerate() {
            if i % every == every - 1 {
                *sample = None;
            }
        }
    }
    stream
}

#[test]
fn zone_distribution_credits_no_zone_for_a_heart_rate_gap() {
    // 300 s in Z2 with every tenth sample lost: the 30 gaps are time with
    // no reading, so Z2 holds the 270 recorded seconds and Z1 — where a
    // dropout read as 0 bpm would land — holds nothing.
    let zones = intermediate_zones();
    let bpm = bpm_in_zone(&zones, 2);
    let activity = synthetic_activity(SyntheticActivity {
        id: "zone-gaps",
        days_ago: 0,
        duration_seconds: 300,
        distance_meters: 2_000.0,
        avg_hr: Some(bpm),
        avg_power: None,
        normalized_power: None,
        streams: Some(with_gaps(flat_hr_stream(300, bpm), 10)),
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        Ok(&zones),
    );
    let zd = snap.activities[0]
        .zone_distribution
        .expect("zone distribution present");
    assert_eq!(zd.z2_seconds, 270);
    assert_eq!(zd.z1_seconds, 0);
    assert_eq!(zd.above_max_seconds, 0);
    assert_eq!(zd.total_seconds(), 270);
}

/// A stream set served without a time axis (`timestamps` empty, as a session-read
/// route or a streams answer without its `time` stream) has no seconds to
/// credit: its sample indices are never read as one second each
/// (carnet#1220).
#[test]
fn a_stream_without_a_time_axis_has_no_zone_distribution() {
    let zones = intermediate_zones();
    let mut streams = flat_hr_stream(300, bpm_in_zone(&zones, 2));
    streams.timestamps.clear();
    let activity = synthetic_activity(SyntheticActivity {
        id: "zone-no-time-axis",
        days_ago: 0,
        duration_seconds: 300,
        distance_meters: 2_000.0,
        avg_hr: None,
        avg_power: None,
        normalized_power: None,
        streams: Some(streams),
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        Ok(&zones),
    );
    assert!(
        snap.activities[0].zone_distribution.is_none(),
        "sample indices must never be credited as seconds of zone time"
    );
}

#[test]
fn a_stream_of_only_gaps_has_no_zone_distribution() {
    let zones = intermediate_zones();
    let activity = synthetic_activity(SyntheticActivity {
        id: "zone-all-gaps",
        days_ago: 0,
        duration_seconds: 60,
        distance_meters: 0.0,
        avg_hr: None,
        avg_power: None,
        normalized_power: None,
        streams: Some(with_gaps(flat_hr_stream(60, 135), 1)),
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        Ok(&zones),
    );
    assert!(snap.activities[0].zone_distribution.is_none());
}

#[test]
fn stream_normalized_power_excludes_power_gaps() {
    // 1800 s at a steady 200 W with every fourth sample lost. NP over the
    // recorded samples is exactly 200 W, so IF is exactly 200/250 and VI
    // exactly 1; zero-filling the gaps would read NP ≈ 150 W.
    let activity = synthetic_activity(SyntheticActivity {
        id: "stream-np-gaps",
        days_ago: 0,
        duration_seconds: 1800,
        distance_meters: 5_000.0,
        avg_hr: Some(150),
        avg_power: Some(200),
        normalized_power: None,
        streams: Some(with_gaps(flat_power_stream(1800, 200), 4)),
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        Some(250),
        &AlgorithmConfig::default(),
        no_zones(),
    );
    let metrics = snap.activities[0].metrics;
    let intensity = metrics.intensity_factor.expect("intensity factor present");
    assert!((intensity - 0.8).abs() < 1e-9, "IF {intensity}");
    let vi = metrics
        .variability_index
        .expect("variability index present");
    assert!((vi - 1.0).abs() < 1e-9, "VI {vi}");
}

#[test]
fn decoupling_excludes_heart_rate_gaps() {
    // 600 s at a steady 150 bpm and 3 m/s, with every third heart-rate
    // sample of the second half lost. The recorded pairs are steady, so
    // decoupling is exactly 0; zero-filling the gaps would read the second
    // half's HR:speed ratio a third lower, a -33 % decoupling.
    let seconds = 600_usize;
    let heart_rate = (0..seconds)
        .map(|i| (i < seconds / 2 || i % 3 != 0).then_some(150))
        .collect();
    let streams = TimeSeriesData {
        timestamps: (0..seconds)
            .map(|i| u32::try_from(i).unwrap_or(u32::MAX))
            .collect(),
        heart_rate: Some(heart_rate),
        power: None,
        cadence: None,
        speed: Some(vec![Some(3.0); seconds]),
        altitude: None,
        temperature: None,
        gps_coordinates: None,
        distance: None,
        grade_smooth: None,
        moving: None,
    };
    let activity = synthetic_activity(SyntheticActivity {
        id: "decoupling-gaps",
        days_ago: 0,
        duration_seconds: 600,
        distance_meters: 1_800.0,
        avg_hr: Some(150),
        avg_power: None,
        normalized_power: None,
        streams: Some(streams),
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        no_zones(),
    );
    let decoupling = snap.activities[0]
        .metrics
        .decoupling_pct
        .expect("decoupling present");
    assert!(decoupling.abs() < 1e-9, "decoupling {decoupling}");
}

#[test]
fn normalized_power_falls_back_to_stream_when_field_absent() {
    // 1800s of constant 200W → NormalizedPowerCalculator yields ~200W
    let stream = flat_power_stream(1800, 200);
    let activity = synthetic_activity(SyntheticActivity {
        id: "stream-np",
        days_ago: 0,
        duration_seconds: 1800,
        distance_meters: 5_000.0,
        avg_hr: Some(150),
        avg_power: Some(200),
        normalized_power: None,
        streams: Some(stream),
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        Some(250),
        &AlgorithmConfig::default(),
        no_zones(),
    );
    let metrics = snap.activities[0].metrics;
    let intensity = metrics.intensity_factor.expect("intensity factor present");
    assert!(
        (intensity - 0.8).abs() < 0.05,
        "expected IF ~= 200/250 = 0.8, got {intensity}"
    );
}

#[test]
fn activities_outside_window_are_excluded() {
    let recent = typical_run("recent", 1, Some(200));
    let stale = typical_run("stale", 30, Some(200));
    let snap = build_latest_snapshot(
        &[recent, stale],
        7,
        Some(250),
        &AlgorithmConfig::default(),
        no_zones(),
    );
    assert_eq!(snap.activity_count, 1);
    assert_eq!(snap.activities[0].activity_id, "recent");
}

#[test]
fn aggregate_means_use_only_contributing_activities() {
    let with_ftp = synthetic_activity(SyntheticActivity {
        id: "with-power",
        days_ago: 1,
        duration_seconds: 3600,
        distance_meters: 10_000.0,
        avg_hr: Some(150),
        avg_power: Some(200),
        normalized_power: Some(220),
        streams: None,
    });
    let no_power = synthetic_activity(SyntheticActivity {
        id: "no-power",
        days_ago: 2,
        duration_seconds: 3600,
        distance_meters: 10_000.0,
        avg_hr: Some(150),
        avg_power: None,
        normalized_power: None,
        streams: None,
    });
    let snap = build_latest_snapshot(
        &[with_ftp, no_power],
        7,
        Some(250),
        &AlgorithmConfig::default(),
        no_zones(),
    );
    assert_eq!(snap.activity_count, 2);
    let avg_if = snap.avg_intensity_factor.expect("at least one contributor");
    assert!((avg_if - 0.88).abs() < 1e-9, "got {avg_if}");
}

#[test]
fn ftp_zero_does_not_produce_nan_intensity_factor() {
    // ftp=0 must be rejected, not divide normalized power by zero.
    let activity = typical_run("zero-ftp", 1, Some(200));
    let snap = build_latest_snapshot(
        &[activity],
        7,
        Some(0),
        &AlgorithmConfig::default(),
        no_zones(),
    );
    assert!(snap.activities[0].metrics.intensity_factor.is_none());
    assert!(snap.avg_intensity_factor.is_none());
}

#[test]
fn zero_avg_hr_does_not_produce_nan_efficiency_factor() {
    let activity = synthetic_activity(SyntheticActivity {
        id: "zero-hr",
        days_ago: 1,
        duration_seconds: 3600,
        distance_meters: 10_000.0,
        avg_hr: Some(0),
        avg_power: Some(180),
        normalized_power: Some(200),
        streams: None,
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        no_zones(),
    );
    assert!(snap.activities[0].metrics.efficiency_factor.is_none());
}

#[test]
fn zero_avg_power_does_not_produce_nan_variability_index() {
    let activity = synthetic_activity(SyntheticActivity {
        id: "zero-avg-power",
        days_ago: 1,
        duration_seconds: 3600,
        distance_meters: 10_000.0,
        avg_hr: Some(150),
        avg_power: Some(0),
        normalized_power: Some(200),
        streams: None,
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        None,
        &AlgorithmConfig::default(),
        no_zones(),
    );
    assert!(snap.activities[0].metrics.variability_index.is_none());
}

#[test]
fn nonfinite_distance_does_not_poison_window_total() {
    // ActivityBuilder.distance_meters accepts any f64 — including NaN —
    // because cageux is provider-agnostic. The snapshot must not
    // propagate that NaN into the aggregate or the per-row distance.
    let activity = ActivityBuilder::new(
        "nan-distance".to_owned(),
        "Test nan-distance".to_owned(),
        SportType::Run,
        Timestamp::now() - Elapsed::days(1),
        3600,
        "synthetic".to_owned(),
    )
    .distance_meters(f64::NAN)
    .average_heart_rate(150)
    .average_power(180)
    .normalized_power(200)
    .build();
    let snap = build_latest_snapshot(
        &[activity],
        7,
        Some(250),
        &AlgorithmConfig::default(),
        no_zones(),
    );
    assert!(
        snap.total_distance_meters.is_finite(),
        "NaN distance must be discarded, not propagated into the window total — got {}",
        snap.total_distance_meters
    );
    assert!(
        snap.activities[0].distance_meters.is_none(),
        "row distance_meters must drop NaN, not surface it as Some(NaN)"
    );
}

#[test]
fn snapshot_window_total_stays_finite_for_degenerate_activity() {
    // Smallest possible degenerate input: 0-watt average power, 1-bpm HR,
    // 2-second duration, no power stream. None of the four metrics should
    // be present and none of the aggregates should be NaN/Inf.
    let activity = synthetic_activity(SyntheticActivity {
        id: "degenerate",
        days_ago: 0,
        duration_seconds: 2,
        distance_meters: 0.0,
        avg_hr: Some(1),
        avg_power: Some(0),
        normalized_power: None,
        streams: None,
    });
    let snap = build_latest_snapshot(
        &[activity],
        7,
        Some(250),
        &AlgorithmConfig::default(),
        no_zones(),
    );
    let row = &snap.activities[0];
    assert!(row.metrics.intensity_factor.is_none());
    assert!(row.metrics.efficiency_factor.is_none());
    assert!(row.metrics.variability_index.is_none());

    assert!(snap.total_distance_meters.is_finite());
    assert!(snap.avg_intensity_factor.is_none());
    assert!(snap.avg_efficiency_factor.is_none());
    assert!(snap.avg_variability_index.is_none());
    assert!(snap.avg_decoupling_pct.is_none());

    // Round-trip through JSON to confirm the snapshot encodes cleanly even
    // for a degenerate input — serde_json refuses to encode bare NaN.
    let json = serde_json::to_string(&snap).expect("snapshot serializes for degenerate input");
    assert!(
        !json.contains("NaN"),
        "encoded snapshot must not contain NaN literal — got {json}"
    );
    assert!(
        !json.contains("Infinity"),
        "encoded snapshot must not contain Infinity literal — got {json}"
    );
}
