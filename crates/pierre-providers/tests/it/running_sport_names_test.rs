// ABOUTME: Pins which of each provider's running types is a road, track or treadmill run and which a trail run, and its rarer rides
// ABOUTME: A ride and the first three runs are scored over their moving time and a trail run over its total time, so the names must not blur

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(missing_docs)]

//! A run on the road, a track or a treadmill is scored over the time spent
//! moving, and a trail run over its total time (carnet#2117,
//! `SportType::trains_only_moving`). Which of the two a run is comes from the
//! name its provider files it under.

use std::fmt::Debug;

use pierre_core::models::SportType;

/// Assert `provider` reads every name of `runs` as its sport, and that only
/// the trail runs among them count their total time.
fn assert_read<N: Debug + Copy>(
    provider: &str,
    read: impl Fn(N) -> SportType,
    runs: &[(N, SportType)],
) {
    for (name, sport) in runs {
        assert_eq!(read(*name), *sport, "bug: {provider}: {name:?}");
        assert_eq!(
            sport.trains_only_moving(),
            *sport != SportType::TrailRunning,
            "bug: {provider}: {name:?} counts the wrong time"
        );
    }
}

/// What a signed-in session and Garmin's push read: Strava's, TrainingPeaks'
/// and COROS' labels, and Garmin's type keys.
#[cfg(feature = "provider-sciotte")]
#[test]
fn a_session_read_tells_a_trail_run_from_a_road_run() {
    use dravr_sciotte::models::SportType as SessionSport;
    use pierre_providers::sciotte_provider::convert_sport_type;

    assert_read(
        "Strava, TrainingPeaks and COROS",
        |label: &str| convert_sport_type(&SessionSport::from_strava(label)),
        &[
            ("Run", SportType::Run),
            ("Road Run", SportType::Run),
            ("Track Run", SportType::Run),
            ("Indoor Run", SportType::VirtualRun),
            ("VirtualRun", SportType::VirtualRun),
            ("TrailRun", SportType::TrailRunning),
            ("Trail Run", SportType::TrailRunning),
        ],
    );
    assert_read(
        "Garmin",
        |key: &str| convert_sport_type(&SessionSport::from_garmin(key)),
        &[
            ("running", SportType::Run),
            ("street_running", SportType::Run),
            ("track_running", SportType::Run),
            ("treadmill_running", SportType::VirtualRun),
            ("indoor_running", SportType::VirtualRun),
            ("virtual_run", SportType::VirtualRun),
            ("trail_running", SportType::TrailRunning),
            ("ultra_running", SportType::TrailRunning),
        ],
    );
}

/// The cycling types Strava and Garmin name that the session read's own table
/// does not: each is the ride it is when an API gives it, scored over its
/// moving time. A name nobody knows stays itself.
#[cfg(feature = "provider-sciotte")]
#[test]
fn a_session_read_knows_the_cycling_types_the_api_paths_know() {
    use dravr_sciotte::models::SportType as SessionSport;
    use pierre_providers::sciotte_provider::convert_sport_type;

    let strava = |label: &str| convert_sport_type(&SessionSport::from_strava(label));
    let garmin = |key: &str| convert_sport_type(&SessionSport::from_garmin(key));
    for (name, read, sport) in [
        ("Strava's Handcycle", strava("Handcycle"), SportType::Ride),
        ("Strava's Velomobile", strava("Velomobile"), SportType::Ride),
        (
            "Strava's EMountainBikeRide",
            strava("EMountainBikeRide"),
            SportType::EbikeRide,
        ),
        (
            "Strava's E-Mountain Bike Ride",
            strava("E-Mountain Bike Ride"),
            SportType::EbikeRide,
        ),
        (
            "Garmin's hand_cycling",
            garmin("hand_cycling"),
            SportType::Ride,
        ),
    ] {
        assert_eq!(read, sport, "bug: {name} read as another sport");
        assert!(
            read.trains_only_moving(),
            "bug: {name} counts its total time"
        );
    }
    for (read, name) in [
        (strava("Badminton"), "Badminton"),
        (garmin("stair_climbing"), "stair_climbing"),
    ] {
        assert_eq!(
            read,
            SportType::Other(name.to_owned()),
            "bug: a name no table knows did not stay itself"
        );
    }
}

/// Wahoo's `workout_type_id`s.
#[cfg(feature = "provider-wahoo")]
#[test]
fn wahoo_tells_a_trail_run_from_a_road_run() {
    use pierre_providers::wahoo_plan::sport_for_workout_type;

    assert_read(
        "Wahoo",
        sport_for_workout_type,
        &[
            (1, SportType::Run),
            (3, SportType::Run),
            (4, SportType::TrailRunning),
            (5, SportType::VirtualRun),
            (19, SportType::VirtualRun),
        ],
    );
}

/// Terra's activity types.
#[cfg(feature = "provider-terra")]
#[test]
fn terra_tells_a_trail_run_from_a_road_run() {
    use pierre_providers::terra::TerraConverters;

    assert_read(
        "Terra",
        TerraConverters::map_terra_activity_type,
        &[
            (1, SportType::Run),
            (2, SportType::Run),
            (3, SportType::TrailRunning),
            (4, SportType::VirtualRun),
        ],
    );
}
