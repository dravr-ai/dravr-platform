// ABOUTME: Strava's estimated watts in rows cached before carnet#2092, withheld whenever such a row is read back
// ABOUTME: A Strava ride's watts stand only beside a figure Strava sends for power-meter rides alone: NP or max power
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Strava's estimated watts in stored rows (carnet#2105).
//!
//! On a ride recorded without a power meter Strava still sends
//! `average_watts`, and watts on its laps and segment efforts, estimated from
//! speed, grade and the athlete's weight. Since carnet#2092 the Strava mapper
//! leaves them out on `device_watts: false` (`strava_provider::power_source`
//! in `pierre-providers`), but a row cached before then keeps them, and a row
//! keeps the mapped activity, not Strava's payload: no stored copy says what
//! `device_watts` was. Read as stored, the estimate is measured power to the
//! coach's activity line and scores the ride's training stress.
//!
//! So every read of a row withholds what its stored copy shows to be an
//! estimate. Strava sends `weighted_average_watts` (NP) and `max_watts` for
//! rides with power meter data only, and an estimated ride carries
//! `average_watts` alone: so says Strava's API reference, and on 2026-08-25
//! exactly the 6 of one athlete's 15 latest activities with
//! `device_watts: true` carried the weighted field. A cached Strava ride's
//! watts therefore stand only when its summary carries NP or max power.
//! Otherwise its average and its laps' and efforts' watts are withheld:
//!
//! - an average alone is the estimate, mapped before carnet#2092;
//! - laps or efforts with watts under a summary without any are a list copy
//!   read since carnet#2092 beside a detail read stored before it: a metered
//!   ride's summary always carries its average, so the laps' and efforts'
//!   watts are the estimate the older detail read kept.
//!
//! NP alone proves nothing: the mapper read `weighted_average_watts` only
//! from 2026-08-25 (c7144a266), so a metered ride cached before then carries
//! an average and a max power and no NP. The max power has been mapped since
//! the cache existed. Were Strava to send `max_watts` on an estimated ride,
//! against its reference, that ride's estimate would stand.
//!
//! Only rides are judged: Strava estimates no other sport's watts, and its
//! reference documents watts for rides alone, so a run's power is left as
//! stored. Nothing stored changes here; the next read of the activity from
//! Strava rewrites its row through the mapper, without the estimate.

use pierre_core::constants::oauth_providers::STRAVA;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Activity, SportType};
use serde_json::{Map, Value};

/// The summary's average power, as `Activity` serializes it.
const AVERAGE_POWER_KEY: &str = "average_power";
/// The laps, and each lap's watts, as `Activity` serializes them.
const LAPS_KEY: &str = "laps";
const LAP_WATTS_KEY: &str = "average_power";
/// The segment efforts, and each effort's watts, as `Activity` serializes them.
const EFFORTS_KEY: &str = "segment_efforts";
const EFFORT_WATTS_KEY: &str = "average_watts";

/// `activity` as a read serves it: a Strava ride's watts withheld unless its
/// summary carries NP or max power (see the module doc). Any other activity,
/// and a ride holding no watts to withhold, is returned as stored.
///
/// # Errors
/// Returns a database error when the activity does not serialize, or its copy
/// without the watts does not read back.
pub(super) fn without_estimated_watts(activity: Activity) -> AppResult<Activity> {
    if !holds_estimate(&activity) {
        return Ok(activity);
    }
    let mut value = serde_json::to_value(&activity)
        .map_err(|e| AppError::database(format!("Failed to serialize cached activity: {e}")))?;
    if let Value::Object(object) = &mut value {
        object.remove(AVERAGE_POWER_KEY);
        remove_from_each(object, LAPS_KEY, LAP_WATTS_KEY);
        remove_from_each(object, EFFORTS_KEY, EFFORT_WATTS_KEY);
    }
    serde_json::from_value(value).map_err(|e| {
        AppError::database(format!(
            "Failed to read a cached activity without its estimated watts: {e}"
        ))
    })
}

/// Whether `activity` is a Strava ride carrying watts that its summary does
/// not show a power meter measured.
fn holds_estimate(activity: &Activity) -> bool {
    if activity.provider() != STRAVA || !is_ride(activity.sport_type()) {
        return false;
    }
    if activity.normalized_power().is_some() || activity.max_power().is_some() {
        return false;
    }
    activity.average_power().is_some()
        || activity
            .laps()
            .is_some_and(|laps| laps.iter().any(|lap| lap.average_power.is_some()))
        || activity
            .segment_efforts()
            .is_some_and(|efforts| efforts.iter().any(|effort| effort.average_watts.is_some()))
}

/// The sports whose watts Strava estimates: every ride, outdoors, indoors,
/// on a mountain bike, gravel or an e-bike (cageux's ride family).
const fn is_ride(sport: &SportType) -> bool {
    matches!(
        sport,
        SportType::Ride
            | SportType::VirtualRide
            | SportType::MountainBike
            | SportType::GravelRide
            | SportType::EbikeRide
    )
}

/// Remove `field` from every object of the list `object` holds under `list`.
fn remove_from_each(object: &mut Map<String, Value>, list: &str, field: &str) {
    if let Some(Value::Array(items)) = object.get_mut(list) {
        for item in items {
            if let Value::Object(item) = item {
                item.remove(field);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::{ActivityBuilder, Lap, SegmentEffort};

    /// A ride as `provider` cached it, with `(average, max, NP)` summary
    /// watts and one lap and one effort carrying `part_watts`.
    fn ride(
        provider: &str,
        sport: SportType,
        (average, max, np): (Option<u32>, Option<u32>, Option<u32>),
        part_watts: Option<u32>,
    ) -> Activity {
        ActivityBuilder::new(
            "2002",
            "Sortie",
            sport,
            Timestamp::parse_from_rfc3339("2026-12-12T15:00:00Z").expect("a valid instant"),
            3_600,
            provider,
        )
        .distance_meters(30_000.0)
        .average_heart_rate(142)
        .average_power_opt(average)
        .max_power_opt(max)
        .normalized_power_opt(np)
        .laps(vec![Lap {
            id: Some("1".to_owned()),
            index: 1,
            distance_meters: 30_000.0,
            elapsed_time_seconds: 3_600,
            moving_time_seconds: None,
            elevation_gain_meters: None,
            average_speed_mps: None,
            max_speed_mps: None,
            average_heart_rate: Some(142),
            max_heart_rate: None,
            average_cadence: None,
            average_power: part_watts,
        }])
        .segment_efforts(vec![SegmentEffort {
            id: "9001".to_owned(),
            segment_id: Some("229781".to_owned()),
            name: "Camillien-Houde".to_owned(),
            elapsed_time: 412,
            moving_time: Some(412),
            start_date: Timestamp::parse_from_rfc3339("2026-12-12T15:10:00Z")
                .expect("a valid instant"),
            distance: 1_820.5,
            average_heart_rate: Some(161),
            max_heart_rate: None,
            average_cadence: None,
            average_watts: part_watts,
            kom_rank: None,
            pr_rank: None,
            climb_category: None,
            average_grade: None,
            elevation_gain: None,
        }])
        .build()
    }

    /// The watts `activity` serves: average, max, NP, the lap's and the effort's.
    fn watts(activity: &Activity) -> [Option<u32>; 5] {
        [
            activity.average_power(),
            activity.max_power(),
            activity.normalized_power(),
            activity.laps().and_then(|laps| laps[0].average_power),
            activity
                .segment_efforts()
                .and_then(|efforts| efforts[0].average_watts),
        ]
    }

    fn read(activity: Activity) -> Activity {
        without_estimated_watts(activity).expect("the activity reads back")
    }

    #[test]
    fn an_average_alone_is_withheld_with_the_laps_and_efforts_watts() {
        let served = read(ride(
            STRAVA,
            SportType::Ride,
            (Some(180), None, None),
            Some(181),
        ));
        assert_eq!(
            watts(&served),
            [None; 5],
            "bug: Strava's estimate cached before carnet#2092 reads as measured"
        );
        assert_eq!(
            (
                served.id(),
                served.name(),
                served.distance_meters(),
                served.average_heart_rate()
            ),
            ("2002", "Sortie", Some(30_000.0), Some(142)),
            "bug: withholding the estimate took other fields with it"
        );
        assert_eq!(
            served.laps().map(|laps| laps[0].average_heart_rate),
            Some(Some(142)),
            "bug: the lap lost more than its watts"
        );
        assert_eq!(
            served
                .segment_efforts()
                .map(|efforts| efforts[0].name.clone()),
            Some("Camillien-Houde".to_owned()),
            "bug: the effort lost more than its watts"
        );
    }

    #[test]
    fn every_ride_of_the_family_is_judged() {
        for sport in [
            SportType::VirtualRide,
            SportType::MountainBike,
            SportType::GravelRide,
            SportType::EbikeRide,
        ] {
            let served = read(ride(STRAVA, sport.clone(), (Some(180), None, None), None));
            assert_eq!(
                served.average_power(),
                None,
                "bug: a {sport:?} keeps Strava's estimate"
            );
        }
    }

    #[test]
    fn a_ride_with_np_or_max_power_stands() {
        // NP and max: a metered ride mapped since 2026-08-25. Max alone: a
        // metered ride cached before the mapper read NP. NP alone: no ride
        // Strava sends, kept rather than guessed at.
        for summary in [
            (Some(180), Some(410), Some(196)),
            (Some(180), Some(410), None),
            (Some(180), None, Some(196)),
        ] {
            let stored = ride(STRAVA, SportType::Ride, summary, Some(181));
            let expected = watts(&stored);
            assert_eq!(
                watts(&read(stored)),
                expected,
                "bug: a metered ride's watts were withheld ({summary:?})"
            );
        }
    }

    #[test]
    fn parts_under_a_summary_without_watts_are_withheld() {
        // The list copy read since carnet#2092 dropped the estimate; the
        // detail read stored before it still holds it on the lap and effort.
        let served = read(ride(STRAVA, SportType::Ride, (None, None, None), Some(181)));
        assert_eq!(
            watts(&served),
            [None; 5],
            "bug: a lap or effort keeps the estimate its summary no longer has"
        );
    }

    #[test]
    fn another_provider_or_sport_is_served_as_stored() {
        let others = [
            ride(
                "garmin",
                SportType::Ride,
                (Some(180), None, None),
                Some(181),
            ),
            ride(
                "sciotte",
                SportType::Ride,
                (Some(180), None, None),
                Some(181),
            ),
            ride(STRAVA, SportType::Run, (Some(250), None, None), Some(251)),
        ];
        for stored in others {
            let expected = watts(&stored);
            let what = format!("{} {:?}", stored.provider(), stored.sport_type());
            assert_eq!(
                watts(&read(stored)),
                expected,
                "bug: {what} lost watts the rule does not judge"
            );
        }
    }

    #[test]
    fn a_ride_without_watts_is_returned_unchanged() {
        let stored = ride(STRAVA, SportType::Ride, (None, None, None), None);
        let before = serde_json::to_value(&stored).expect("serializes");
        assert_eq!(
            serde_json::to_value(read(stored)).expect("serializes"),
            before,
            "bug: a ride holding no watts was rewritten"
        );
    }
}
