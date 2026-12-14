// ABOUTME: Whether Strava measured an activity's watts with a power meter or estimated them
// ABOUTME: An estimate is never mapped, since cageux's Activity cannot mark a figure as estimated
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Strava's estimated watts.
//!
//! On a ride recorded without a power meter Strava still sends
//! `average_watts`, and watts on its laps and segment efforts, estimated from
//! speed, grade and the athlete's weight, and says so with
//! `device_watts: false`. cageux's [`Activity`](crate::models::Activity) has
//! no field that marks a figure as estimated, so an estimate mapped onto
//! `average_power` reads as measured: the coach quotes it as the athlete's
//! power, and training load scores the ride on it. The mapper leaves it out
//! instead (carnet#2092), and the ride carries the power its recording holds:
//! none.

use super::f32_to_u32;

/// Where a Strava activity's watts came from, as its `device_watts` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WattsSource {
    /// A power meter measured them, or the payload does not say (a run, a
    /// manual entry): they map as sent.
    Measured,
    /// Strava estimated them (`device_watts: false`): they never map.
    Estimated,
}

impl WattsSource {
    /// The source Strava's `device_watts` flag names: an estimate only on an
    /// explicit `false`.
    pub(super) const fn from_device_watts(device_watts: Option<bool>) -> Self {
        match device_watts {
            Some(false) => Self::Estimated,
            Some(true) | None => Self::Measured,
        }
    }

    /// `watts` as whole watts when they were measured, and `None` when Strava
    /// estimated them.
    pub(super) fn whole(self, watts: Option<f32>) -> Option<u32> {
        match self {
            Self::Measured => watts.map(f32_to_u32),
            Self::Estimated => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::super::StravaProvider;
    use crate::models::Activity;
    use crate::strava_types::{DetailedActivityResponse, StravaActivityResponse};

    /// A ride as `GET /athlete/activities` sends it, with `device_watts` set
    /// as given (absent for `None`).
    fn ride(device_watts: Option<bool>) -> Value {
        let mut body = json!({
            "id": 2_002,
            "name": "Sortie",
            "type": "Ride",
            "sport_type": "Ride",
            "start_date": "2026-12-12T15:00:00Z",
            "elapsed_time": 3_600,
            "distance": 30_000.0,
            "average_watts": 180.4,
            "max_watts": 410.0,
            "weighted_average_watts": 196
        });
        if let Some(flag) = device_watts {
            body["device_watts"] = json!(flag);
        }
        body
    }

    fn listed(device_watts: Option<bool>) -> Activity {
        StravaProvider::convert_strava_activity(
            serde_json::from_value::<StravaActivityResponse>(ride(device_watts)).unwrap(),
        )
        .unwrap()
    }

    fn detailed(device_watts: Option<bool>) -> Activity {
        let mut body = ride(device_watts);
        body["laps"] = json!([{ "id": 1, "elapsed_time": 3_600, "distance": 30_000.0, "average_watts": 181.0 }]);
        body["segment_efforts"] = json!([{
            "id": 9_001,
            "name": "Camillien-Houde",
            "elapsed_time": 412,
            "start_date": "2026-12-12T15:10:00Z",
            "distance": 1_820.5,
            "average_watts": 240.0
        }]);
        StravaProvider::convert_detailed_strava_activity(
            serde_json::from_value::<DetailedActivityResponse>(body).unwrap(),
            None,
        )
        .unwrap()
    }

    #[test]
    fn estimated_watts_never_reach_the_activity() {
        for activity in [listed(Some(false)), detailed(Some(false))] {
            assert_eq!(
                (
                    activity.average_power(),
                    activity.max_power(),
                    activity.normalized_power()
                ),
                (None, None, None),
                "bug: Strava's estimated watts read as measured"
            );
        }
        let detail = detailed(Some(false));
        assert_eq!(
            detail.laps().map(|laps| laps[0].average_power),
            Some(None),
            "bug: an estimated ride's lap keeps estimated watts"
        );
        assert_eq!(
            detail
                .segment_efforts()
                .map(|efforts| efforts[0].average_watts),
            Some(None),
            "bug: an estimated ride's effort keeps estimated watts"
        );
    }

    #[test]
    fn measured_watts_and_an_absent_flag_map_as_sent() {
        for flag in [Some(true), None] {
            for activity in [listed(flag), detailed(flag)] {
                assert_eq!(
                    (
                        activity.average_power(),
                        activity.max_power(),
                        activity.normalized_power()
                    ),
                    (Some(180), Some(410), Some(196)),
                    "bug: measured watts were dropped ({flag:?})"
                );
            }
            let detail = detailed(flag);
            assert_eq!(
                detail.laps().map(|laps| laps[0].average_power),
                Some(Some(181)),
                "bug: a lap's measured watts were dropped ({flag:?})"
            );
            assert_eq!(
                detail
                    .segment_efforts()
                    .map(|efforts| efforts[0].average_watts),
                Some(Some(240)),
                "bug: an effort's measured watts were dropped ({flag:?})"
            );
        }
    }
}
