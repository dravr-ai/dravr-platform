// ABOUTME: The power and riding time of a pushed Garmin activity, read off its samples: its summary carries neither
// ABOUTME: Average, maximum and normalized power, and the moving time when the samples record a stop
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_cageux::riding_time;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Activity, SportType, TimeSeriesData};
use serde_json::Value;

use super::mapping::whole;

/// The power an activity's samples carry: their mean, their maximum and
/// their normalized power, each `None` when no sample carries power (or, for
/// normalized power, fewer than one 30-second window does).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PowerFigures {
    /// Mean of the samples' power, watts.
    pub(crate) average: Option<u32>,
    /// Highest sample, watts.
    pub(crate) max: Option<u32>,
    /// Normalized power, watts.
    pub(crate) normalized: Option<u32>,
}

/// The power figures of `streams`, an activity of `sport`, the normalized
/// power read over the `counted_seconds` its training stress is scored over.
#[must_use]
pub(crate) fn power_figures(
    streams: &TimeSeriesData,
    counted_seconds: u64,
    sport: &SportType,
) -> PowerFigures {
    let watts: Vec<u32> = streams
        .power
        .iter()
        .flatten()
        .filter_map(|sample| *sample)
        .collect();
    if watts.is_empty() {
        return PowerFigures::default();
    }
    let sum: u64 = watts.iter().map(|w| u64::from(*w)).sum();
    #[allow(clippy::cast_precision_loss)]
    let mean = sum as f64 / watts.len() as f64;
    PowerFigures {
        average: whole(Some(mean)),
        max: watts.iter().copied().max(),
        normalized: whole(riding_time::normalized_power(
            streams,
            counted_seconds,
            sport,
        )),
    }
}

/// `activity` with the power its samples carry, and the time it was ridden or
/// run in when they record a stop: a summary has neither, and the samples are
/// stored apart from the activity, so what its training stress reads of them
/// is set here. A session without a power meter has its heart rate or its
/// pace scored over that time too. Only a ride and a road run are scored
/// without their stops (`riding_time::ridden_in_samples`): no other activity
/// is given a moving time its samples cannot vouch for.
///
/// A built [`Activity`] takes no new figures, so they are set through its
/// serialized form, under the fields the model serializes them as, as
/// `cached_activity_reads::with_streams` attaches samples. A figure the
/// samples do not carry leaves the activity's own standing.
///
/// # Errors
///
/// Returns an internal error when the activity does not round-trip through
/// its serialized form.
pub(crate) fn with_sample_figures(
    activity: Activity,
    streams: &TimeSeriesData,
) -> AppResult<Activity> {
    let duration = activity.duration_seconds();
    let ridden = riding_time::ridden_in_samples(duration, streams, activity.sport_type());
    let figures = power_figures(streams, ridden, activity.sport_type());
    if figures == PowerFigures::default() && ridden == duration {
        return Ok(activity);
    }
    let mut value = serde_json::to_value(&activity)
        .map_err(|e| AppError::internal(format!("serialize Garmin activity: {e}")))?;
    let Value::Object(fields) = &mut value else {
        return Err(AppError::internal(
            "a Garmin activity does not serialize as an object",
        ));
    };
    for (field, figure) in [
        ("average_power", figures.average),
        ("max_power", figures.max),
        ("normalized_power", figures.normalized),
    ] {
        if let Some(watts) = figure {
            fields.insert(field.to_owned(), Value::from(watts));
        }
    }
    if ridden < duration {
        fields.insert("moving_time_seconds".to_owned(), Value::from(ridden));
    }
    serde_json::from_value(value).map_err(|e| {
        AppError::internal(format!(
            "set the figures of a Garmin activity's samples: {e}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use dravr_cageux::visitor::NormalizedPowerCalculator;

    use super::super::mapping::{activity_from_summary, streams_from_samples};
    use super::super::wire::{ActivitySample, ActivitySummary};
    use super::*;

    const START: i64 = 1_760_000_000;

    fn summary(overrides: impl FnOnce(&mut ActivitySummary)) -> ActivitySummary {
        let mut summary = ActivitySummary {
            activity_id: Some("900001".to_owned()),
            activity_type: Some("ROAD_BIKING".to_owned()),
            start_time_in_seconds: Some(START),
            duration_in_seconds: Some(3_600),
            average_heart_rate_in_beats_per_minute: Some(141.0),
            ..ActivitySummary::default()
        };
        overrides(&mut summary);
        summary
    }

    fn sample(offset: i64, hr: f64, distance: Option<f64>) -> ActivitySample {
        ActivitySample {
            start_time_in_seconds: Some(START + offset),
            heart_rate: Some(hr),
            total_distance_in_meters: distance,
            ..ActivitySample::default()
        }
    }

    /// Samples a second apart for `seconds`, 150 W and 250 W in 30 s blocks.
    fn powered(seconds: i64) -> Vec<ActivitySample> {
        (0..seconds)
            .map(|offset| ActivitySample {
                power_in_watts: Some(if (offset / 30) % 2 == 0 { 150.0 } else { 250.0 }),
                ..sample(offset, 140.0, None)
            })
            .collect()
    }

    #[test]
    fn a_rides_power_is_derived_from_its_samples_with_cageuxs_normalized_power() {
        let streams = streams_from_samples(START, &powered(120)).unwrap();
        let figures = power_figures(&streams, 120, &SportType::Ride);
        assert_eq!(
            figures.average,
            Some(200),
            "bug: the mean of 150 W and 250 W blocks"
        );
        assert_eq!(figures.max, Some(250), "bug: the highest sample");
        let expected =
            NormalizedPowerCalculator::from_power_stream(streams.power.as_deref().unwrap())
                .unwrap();
        assert_eq!(
            figures.normalized,
            whole(Some(expected)),
            "bug: normalized power is cageux's, not one re-derived here"
        );
        assert!(
            figures.normalized > figures.average,
            "bug: a ride alternating 150 W and 250 W has an NP above its average"
        );
    }

    #[test]
    fn the_samples_power_is_set_on_the_activity_and_samples_without_it_leave_it_alone() {
        let activity = activity_from_summary(None, &summary(|_| {})).unwrap();
        assert_eq!(
            activity.normalized_power(),
            None,
            "a summary carries no power"
        );

        let streams = streams_from_samples(START, &powered(120)).unwrap();
        let figures = power_figures(&streams, 120, &SportType::Ride);
        let ride = with_sample_figures(activity.clone(), &streams).unwrap();
        assert_eq!(
            ride.average_power(),
            figures.average,
            "bug: the samples' mean power is set on the activity"
        );
        assert_eq!(
            ride.max_power(),
            figures.max,
            "bug: the samples' highest power is set on the activity"
        );
        assert_eq!(
            ride.normalized_power(),
            figures.normalized,
            "bug: the samples' normalized power is set on the activity"
        );
        assert_eq!(
            ride.id(),
            activity.id(),
            "bug: the rest of the activity stands"
        );
        assert_eq!(
            ride.average_heart_rate(),
            activity.average_heart_rate(),
            "bug: setting power leaves the heart rate standing"
        );

        let unpowered =
            streams_from_samples(START, &[sample(0, 140.0, None), sample(1, 141.0, None)]).unwrap();
        assert_eq!(
            power_figures(&unpowered, 120, &SportType::Ride),
            PowerFigures::default(),
            "bug: samples without power give no power figures"
        );
        let unchanged = with_sample_figures(activity, &unpowered).unwrap();
        assert_eq!(
            unchanged.average_power(),
            None,
            "bug: samples without power set none"
        );
    }

    /// A session of `garmin_type`, 25 min by its timer: ten minutes moving,
    /// five standing still with the recording running, ten moving.
    fn with_a_wait(garmin_type: &str) -> Activity {
        let samples: Vec<ActivitySample> = (0..1_500)
            .map(|offset| ActivitySample {
                speed_meters_per_second: Some(if (600..900).contains(&offset) {
                    0.0
                } else {
                    3.0
                }),
                ..sample(offset, 140.0, None)
            })
            .collect();
        let session = activity_from_summary(
            None,
            &summary(|summary| {
                summary.activity_type = Some(garmin_type.to_owned());
                summary.duration_in_seconds = Some(1_500);
            }),
        )
        .unwrap();
        with_sample_figures(session, &streams_from_samples(START, &samples).unwrap()).unwrap()
    }

    #[test]
    fn a_stop_is_left_out_of_a_run_without_a_power_meter() {
        for road in ["RUNNING", "STREET_RUNNING", "TRACK_RUNNING"] {
            let run = with_a_wait(road);
            assert_eq!(
                run.duration_seconds(),
                1_500,
                "bug: the elapsed time changed"
            );
            assert_eq!(
                run.moving_time_seconds(),
                Some(1_200),
                "bug: the wait counted as run: {road}"
            );
            assert_eq!(run.average_power(), None, "bug: power from nowhere");
        }
    }

    #[test]
    fn a_wait_stays_in_a_session_scored_over_its_total_time() {
        for total in ["TRAIL_RUNNING", "ULTRA_RUNNING", "HIKING", "WALKING"] {
            assert_eq!(
                with_a_wait(total).moving_time_seconds(),
                None,
                "bug: a slow stretch off the road read as a stop: {total}"
            );
        }
    }

    #[test]
    fn a_stop_recorded_at_0_w_leaves_the_ride_and_its_normalized_power() {
        // Half an hour ridden, ten minutes stood still with the recording
        // running, half an hour ridden: 60 of the 70 minutes, at the power of
        // the riding alone.
        let ridden = powered(1_800);
        let standing = (1_800..2_400).map(|offset| ActivitySample {
            power_in_watts: Some(0.0),
            speed_meters_per_second: Some(0.0),
            ..sample(offset, 90.0, None)
        });
        let resumed = ridden.iter().map(|before| ActivitySample {
            start_time_in_seconds: before.start_time_in_seconds.map(|at| at + 2_400),
            ..before.clone()
        });
        let samples: Vec<ActivitySample> = ridden
            .iter()
            .cloned()
            .chain(standing)
            .chain(resumed)
            .collect();
        let streams = streams_from_samples(START, &samples).unwrap();
        let stopped = activity_from_summary(
            None,
            &summary(|summary| summary.duration_in_seconds = Some(4_200)),
        )
        .unwrap();

        let ride = with_sample_figures(stopped, &streams).unwrap();
        assert_eq!(
            ride.duration_seconds(),
            4_200,
            "bug: the elapsed time changed"
        );
        assert_eq!(
            ride.moving_time_seconds(),
            Some(3_600),
            "bug: the stop counted as ridden"
        );
        let non_stop = activity_from_summary(
            None,
            &summary(|summary| summary.duration_in_seconds = Some(1_800)),
        )
        .unwrap();
        let non_stop =
            with_sample_figures(non_stop, &streams_from_samples(START, &ridden).unwrap()).unwrap();
        assert_eq!(
            non_stop.moving_time_seconds(),
            None,
            "bug: a ride without a stop claims a moving time"
        );
        let normalized = |ride: &Activity| i64::from(ride.normalized_power().unwrap());
        assert!(
            (normalized(&ride) - normalized(&non_stop)).abs() <= 1,
            "bug: the stop diluted the normalized power: {} against {}",
            normalized(&ride),
            normalized(&non_stop)
        );
    }

    #[test]
    fn a_pause_is_time_at_0_w_only_in_a_session_scored_over_its_total_time() {
        // Two half-hours with ten minutes between them the watch did not
        // record, in a summary of the whole 70 minutes. A road run is the
        // hour it was run; a trail run is all 70, the pause at 0 W:
        // (3,571 / 4,171)^¼ = 0.962 of the hour's power, 30-second windows.
        let half = powered(1_800);
        let resumed = half.iter().map(|before| ActivitySample {
            start_time_in_seconds: before.start_time_in_seconds.map(|at| at + 2_400),
            ..before.clone()
        });
        let samples: Vec<ActivitySample> = half.iter().cloned().chain(resumed).collect();
        let streams = streams_from_samples(START, &samples).unwrap();
        let hour = NormalizedPowerCalculator::from_power_stream(streams.power.as_deref().unwrap())
            .unwrap();
        for (garmin_type, moving, share) in [
            ("RUNNING", Some(3_600), 1.0),
            ("TRAIL_RUNNING", None, 0.962),
        ] {
            let session = activity_from_summary(
                None,
                &summary(|summary| {
                    summary.activity_type = Some(garmin_type.to_owned());
                    summary.duration_in_seconds = Some(4_200);
                }),
            )
            .unwrap();
            let session = with_sample_figures(session, &streams).unwrap();
            assert_eq!(
                session.moving_time_seconds(),
                moving,
                "bug: the time moving of a {garmin_type}"
            );
            let normalized = f64::from(session.normalized_power().unwrap());
            let expected = hour * share;
            assert!(
                (normalized - expected).abs() <= 1.0,
                "bug: the normalized power of a {garmin_type}: {normalized} against {expected}"
            );
        }
    }

    #[test]
    fn a_ride_shorter_than_one_window_has_an_average_but_no_normalized_power() {
        let streams = streams_from_samples(START, &powered(20)).unwrap();
        let figures = power_figures(&streams, 120, &SportType::Ride);
        assert_eq!(
            figures.average,
            Some(150),
            "bug: 20 s at 150 W average 150 W"
        );
        assert_eq!(
            figures.normalized, None,
            "bug: NP needs one 30-second window"
        );
    }
}
