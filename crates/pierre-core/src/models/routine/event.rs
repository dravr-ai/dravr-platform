// ABOUTME: Which landed activities fire an event routine: an optional sport family and a shortest length
// ABOUTME: Validated on the way in and on the way back from a row, so a stored filter is always one a person could ask for

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The activity filter of a routine that fires when an activity lands
//! (carnet#1793, carnet#1795).
//!
//! A filter is deliberately small: the sport family and how long the activity
//! counts for, the time its training load is scored on. An empty one lets
//! every activity through. It is stored inside the routine's settings as
//! `{"sport":"cycling","min_minutes":90}`, each key left out when unset.

use std::ops::RangeInclusive;

use dravr_tronc::dates::Elapsed;
use serde::{Deserialize, Serialize};

use super::custom::DraftRefusal;
use crate::models::{SportFamily, SportType};

/// The shortest activity a filter may ask for, in whole minutes: from a
/// warm-up to a ten-hour day.
pub const EVENT_MIN_MINUTES: RangeInclusive<u32> = 10..=600;

/// Which landed activities fire an event routine. Empty: every one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(try_from = "StoredFilter", into = "StoredFilter")]
pub struct ActivityFilter {
    sport: Option<SportFamily>,
    min_minutes: Option<u32>,
}

/// A filter as its row spells it, before it is checked.
#[derive(Serialize, Deserialize)]
struct StoredFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sport: Option<SportFamily>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min_minutes: Option<u32>,
}

impl TryFrom<StoredFilter> for ActivityFilter {
    type Error = &'static str;

    fn try_from(stored: StoredFilter) -> Result<Self, Self::Error> {
        Self::try_new(stored.sport, stored.min_minutes)
            .map_err(|_| "an activity filter outside what a routine may ask for")
    }
}

impl From<ActivityFilter> for StoredFilter {
    fn from(filter: ActivityFilter) -> Self {
        Self {
            sport: filter.sport,
            min_minutes: filter.min_minutes,
        }
    }
}

impl ActivityFilter {
    /// The filter letting through activities of `sport`'s family that count
    /// for at least `min_minutes`; `None` leaves that side open.
    ///
    /// # Errors
    ///
    /// [`DraftRefusal::FilterOutOfRange`] for [`SportFamily::Other`], which
    /// names no sport a person would ask for, or minutes outside
    /// [`EVENT_MIN_MINUTES`].
    pub fn try_new(
        sport: Option<SportFamily>,
        min_minutes: Option<u32>,
    ) -> Result<Self, DraftRefusal> {
        let sport_named = sport != Some(SportFamily::Other);
        let minutes_in_range = min_minutes.is_none_or(|min| EVENT_MIN_MINUTES.contains(&min));
        if sport_named && minutes_in_range {
            Ok(Self { sport, min_minutes })
        } else {
            Err(DraftRefusal::FilterOutOfRange)
        }
    }

    /// The sport family it lets through; `None` for any.
    #[must_use]
    pub const fn sport(self) -> Option<SportFamily> {
        self.sport
    }

    /// The shortest activity it lets through, in minutes; `None` for any.
    #[must_use]
    pub const fn min_minutes(self) -> Option<u32> {
        self.min_minutes
    }

    /// Whether an activity of `sport` that `lasted` so long fires the routine:
    /// the moving time of a ride or a road run, the whole time of any other,
    /// as its training load counts it. The sport is read by its family, so a
    /// trail run is a run and a trainer ride a ride.
    #[must_use]
    pub fn matches(self, sport: &SportType, lasted: Elapsed) -> bool {
        let sport_passes = self
            .sport
            .is_none_or(|family| SportFamily::of(sport) == family);
        let long_enough = self
            .min_minutes
            .is_none_or(|min| lasted >= Elapsed::minutes(i64::from(min)));
        sport_passes && long_enough
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(sport: Option<SportFamily>, min_minutes: Option<u32>) -> ActivityFilter {
        ActivityFilter::try_new(sport, min_minutes).expect("bug: a filter in range was refused")
    }

    #[test]
    fn a_ninety_minute_ride_passes_a_ride_filter_and_an_eighty_nine_minute_one_does_not() {
        let long_rides = filter(Some(SportFamily::Cycling), Some(90));
        assert!(
            long_rides.matches(&SportType::Ride, Elapsed::minutes(90)),
            "bug: a ride of exactly the shortest time asked for was left out"
        );
        assert!(
            !long_rides.matches(&SportType::Ride, Elapsed::minutes(89)),
            "bug: a ride one minute short fired the routine"
        );
        assert!(
            !long_rides.matches(&SportType::Run, Elapsed::minutes(120)),
            "bug: a run fired a routine about rides"
        );
        assert!(
            ActivityFilter::default().matches(&SportType::Walk, Elapsed::minutes(5)),
            "bug: an empty filter left an activity out"
        );
    }

    #[test]
    fn a_trail_run_is_a_run_for_the_filter() {
        let runs = filter(Some(SportFamily::Running), None);
        assert!(
            runs.matches(&SportType::TrailRunning, Elapsed::minutes(40)),
            "bug: the filter read the provider's sport, not its family"
        );
        assert!(
            filter(Some(SportFamily::Cycling), None)
                .matches(&SportType::VirtualRide, Elapsed::minutes(40)),
            "bug: a trainer ride is not a ride for the filter"
        );
    }

    #[test]
    fn a_filter_on_other_sports_or_past_ten_hours_is_refused() {
        assert_eq!(
            ActivityFilter::try_new(Some(SportFamily::Other), None),
            Err(DraftRefusal::FilterOutOfRange),
            "bug: a filter on sports with no family of their own was accepted"
        );
        for minutes in [9, 601] {
            assert_eq!(
                ActivityFilter::try_new(None, Some(minutes)),
                Err(DraftRefusal::FilterOutOfRange),
                "bug: a shortest activity of {minutes} minutes was accepted"
            );
        }
        for minutes in [10, 600] {
            assert_eq!(
                ActivityFilter::try_new(None, Some(minutes)).map(ActivityFilter::min_minutes),
                Ok(Some(minutes)),
                "bug: a shortest activity of {minutes} minutes was refused"
            );
        }
    }

    #[test]
    fn a_stored_filter_reads_back_and_one_out_of_range_does_not() {
        let stored = serde_json::to_string(&filter(Some(SportFamily::Cycling), Some(90)))
            .expect("bug: a filter does not serialise");
        assert_eq!(
            stored, r#"{"sport":"cycling","min_minutes":90}"#,
            "bug: the stored spelling of a filter moved under rows that carry it"
        );
        assert_eq!(
            serde_json::to_string(&ActivityFilter::default()).ok(),
            Some("{}".to_owned()),
            "bug: an empty filter writes a key"
        );
        assert_eq!(
            serde_json::from_str::<ActivityFilter>(&stored).ok(),
            Some(filter(Some(SportFamily::Cycling), Some(90))),
            "bug: a stored filter does not read back"
        );
        assert!(
            serde_json::from_str::<ActivityFilter>(r#"{"min_minutes":5}"#).is_err(),
            "bug: a stored filter no person could ask for was read as one"
        );
    }
}
