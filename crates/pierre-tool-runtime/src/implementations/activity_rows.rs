// ABOUTME: The rows get_activities serves, as summaries or in full: each with its place and the training stress it counts for
// ABOUTME: One assembly for a live read and a cached one, so a session carries the same figures on both
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::{HashMap, HashSet};
use std::slice;

use dravr_tronc::dates::civil_clock::{parse_zone, zoned_rfc3339};
use pierre_core::models::Activity;
use pierre_fitness_compute::SessionStress;
use serde_json::{Map, Value};

use crate::activity_detail_store::{served_place, ServedRows};
use crate::implementations::activity_summary::{
    detail_json, summary_json, ActivitySummary, INTENSITY_FACTOR_KEY, STRESS_SCORE_KEY,
};

/// Prepare activity data for response based on mode (summary or detailed)
/// Returns the JSON value and mode string, or error message string if serialization fails
///
/// `backfill_temps` is consulted when the provider didn't surface ambient
/// temperature; values fill `ActivitySummary::temperature` so the JSON
/// payload mirrors the inline activity-list rendering. Every row of every
/// shape whose activity has a place in `served` carries it as `place`
/// ([`served_place`]), and the training stress it counts for
/// ([`insert_stress`]).
pub(crate) fn prepare_activity_data(
    activities: &[Activity],
    mode: &str,
    detailed_ids: &HashSet<String>,
    backfill_temps: &HashMap<String, f32>,
    served: &ServedRows,
    user_timezone: Option<&str>,
) -> Result<(Value, &'static str), String> {
    let (mut value, mode_used) = activity_rows(
        activities,
        mode,
        detailed_ids,
        backfill_temps,
        user_timezone,
    )?;
    if let Some(rows) = value.as_array_mut() {
        for (row, activity) in rows.iter_mut().zip(activities) {
            let key = (activity.provider().to_owned(), activity.id().to_owned());
            let Some(map) = row.as_object_mut() else {
                continue;
            };
            if let Some(place) = served.places.get(&key) {
                map.insert("place".to_owned(), served_place(place));
            }
            insert_stress(map, served.stress.get(&key));
        }
    }
    Ok((value, mode_used))
}

/// The rows [`prepare_activity_data`] serves, before their places and their
/// training stress.
fn activity_rows(
    activities: &[Activity],
    mode: &str,
    detailed_ids: &HashSet<String>,
    backfill_temps: &HashMap<String, f32>,
    user_timezone: Option<&str>,
) -> Result<(Value, &'static str), String> {
    let tz = parse_zone(user_timezone);
    if mode == "summary" {
        // Activities carry UTC start_date; localize for display without
        // touching the timezone-stable UTC. A detailed row renders in full,
        // every other row as its summary.
        let rows = activities
            .iter()
            .map(|a| {
                let mut row = if detailed_ids.contains(a.id()) {
                    detail_json(slice::from_ref(a))
                        .map_err(|e| format!("Failed to serialize activities: {e}"))?
                        .as_array_mut()
                        .and_then(Vec::pop)
                        .unwrap_or(Value::Null)
                } else {
                    let mut summary = ActivitySummary::from(a);
                    if summary.temperature.is_none() {
                        summary.temperature = backfill_temps.get(a.id()).copied();
                    }
                    summary_json(slice::from_ref(&summary))
                        .map_err(|e| format!("Failed to serialize activity summaries: {e}"))?
                        .as_array_mut()
                        .and_then(Vec::pop)
                        .unwrap_or(Value::Null)
                };
                if let (Some(tz), Some(map)) = (tz.as_ref(), row.as_object_mut()) {
                    map.insert(
                        "start_date_local".to_owned(),
                        Value::String(zoned_rfc3339(a.start_date(), tz)),
                    );
                }
                Ok(row)
            })
            .collect::<Result<Vec<Value>, String>>()?;
        Ok((Value::Array(rows), "summary"))
    } else {
        // Detail mode serializes the `Activity` (UTC `start_date`, athlete text
        // fenced by `detail_json`), with `start_date_local` per element when
        // the user has a timezone on file.
        let mut value =
            detail_json(activities).map_err(|e| format!("Failed to serialize activities: {e}"))?;
        if let (Some(tz), Some(arr)) = (tz, value.as_array_mut()) {
            for (obj, activity) in arr.iter_mut().zip(activities.iter()) {
                if let Some(map) = obj.as_object_mut() {
                    map.insert(
                        "start_date_local".to_owned(),
                        Value::String(zoned_rfc3339(activity.start_date(), &tz)),
                    );
                }
            }
        }
        Ok((value, "detailed"))
    }
}

/// Write on one listed row the TSS its session counts for in the athlete's
/// training load, and the intensity factor that TSS stands on.
///
/// A session the load scores on no power carries a TSS alone, and one it
/// leaves out, or one whose reader may not read the athlete's thresholds,
/// carries neither key: the row never falls back on the figures
/// its provider recorded against its own threshold ([`detail_json`]).
fn insert_stress(row: &mut Map<String, Value>, stress: Option<&SessionStress>) {
    let Some(stress) = stress else {
        return;
    };
    let rounded = |value: f64, steps: f64| Value::from((value * steps).round() / steps);
    row.insert(
        STRESS_SCORE_KEY.to_owned(),
        rounded(stress.training_stress_score, 10.0),
    );
    if let Some(factor) = stress.intensity_factor {
        row.insert(INTENSITY_FACTOR_KEY.to_owned(), rounded(factor, 1_000.0));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::slice;

    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_core::models::{Activity, ActivityBuilder, PlaceRef, SportType};
    use pierre_fitness_compute::SessionStress;
    use serde_json::{json, Value};

    use super::prepare_activity_data;
    use crate::activity_detail_store::ServedRows;
    use crate::implementations::activity_list_render::format_activities_as_list;

    fn ride(id: &str) -> Activity {
        ActivityBuilder::new(
            id,
            "Ride",
            SportType::Ride,
            Timestamp::now(),
            3_600,
            "strava",
        )
        .build()
    }

    fn placed(activities: &[Activity]) -> ServedRows {
        let places = activities
            .iter()
            .map(|a| {
                (
                    (a.provider().to_owned(), a.id().to_owned()),
                    PlaceRef {
                        id: format!("place-of-{}", a.id()),
                        name: Some("Gai-Luron".to_owned()),
                        athlete_named: true,
                    },
                )
            })
            .collect();
        ServedRows {
            places,
            ..ServedRows::default()
        }
    }

    fn places_of(rows: &Value) -> Vec<Value> {
        rows.as_array()
            .expect("rows are a list")
            .iter()
            .map(|row| row["place"].clone())
            .collect()
    }

    /// Every row shape carries its place: a summary row and a detailed row
    /// in one summary list, and every row of a detail-mode list.
    #[test]
    fn every_row_shape_carries_its_place() {
        let activities = [ride("summary-row"), ride("detailed-row")];
        let places = placed(&activities);
        let detailed = HashSet::from(["detailed-row".to_owned()]);
        let expected = vec![
            json!({ "id": "place-of-summary-row", "name": "Gai-Luron" }),
            json!({ "id": "place-of-detailed-row", "name": "Gai-Luron" }),
        ];

        for mode in ["summary", "detailed"] {
            let (rows, _) =
                prepare_activity_data(&activities, mode, &detailed, &HashMap::new(), &places, None)
                    .expect("the rows serialize");
            assert_eq!(
                places_of(&rows),
                expected,
                "bug: a {mode} list lost a row's place: {rows}"
            );
        }
    }

    /// Every row shape carries the TSS and the intensity factor training load
    /// counts, and never the ones its provider recorded against its own FTP,
    /// not even for a session the load leaves out.
    #[test]
    fn every_row_shape_carries_the_stress_the_load_counts() {
        let scored = |id: &str| {
            ActivityBuilder::new(
                id,
                "Ride",
                SportType::Ride,
                Timestamp::now(),
                3_600,
                "strava",
            )
            .normalized_power(231)
            .ftp(330)
            .intensity_factor(0.70)
            .training_stress_score(49.0)
            .build()
        };
        let activities = [scored("summary-row"), scored("detailed-row"), scored("out")];
        let stress = SessionStress {
            training_stress_score: 85.377_6,
            intensity_factor: Some(0.924_04),
        };
        let served = ServedRows {
            stress: ["summary-row", "detailed-row"]
                .map(|id| (("strava".to_owned(), id.to_owned()), stress))
                .into(),
            ..ServedRows::default()
        };
        let detailed = HashSet::from(["detailed-row".to_owned()]);
        for mode in ["summary", "detailed"] {
            let (rows, _) =
                prepare_activity_data(&activities, mode, &detailed, &HashMap::new(), &served, None)
                    .expect("the rows serialize");
            for row in rows.as_array().expect("rows are a list") {
                let expected = if row["id"] == "out" {
                    (None, None)
                } else {
                    (Some(&json!(85.4)), Some(&json!(0.924)))
                };
                assert_eq!(
                    (
                        row.get("training_stress_score"),
                        row.get("intensity_factor")
                    ),
                    expected,
                    "bug: a {mode} list: {row}"
                );
                assert!(
                    row.get("ftp").is_none(),
                    "bug: a {mode} list names the provider's FTP: {row}"
                );
                assert_eq!(row["normalized_power"], json!(231), "bug: {mode}: {row}");
            }
        }
    }

    /// A ride a device recorded in pieces is listed with no piece's power,
    /// in its fields and in its line alike.
    #[test]
    fn a_ride_in_pieces_is_listed_without_one_pieces_power() {
        let start = Timestamp::now() - Elapsed::hours(5);
        let piece = |id: &str, at: Timestamp, watts: u32| {
            ActivityBuilder::new(id, "Ride", SportType::Ride, at, 3_600, "garmin")
                .average_power(watts - 10)
                .max_power(watts * 3)
                .normalized_power(watts)
                .build()
        };
        let mut ride = piece("a", start, 250);
        let shown = |ride: &Activity| {
            let rides = slice::from_ref(ride);
            let shapes = ["summary", "detailed"].map(|mode| {
                prepare_activity_data(
                    rides,
                    mode,
                    &HashSet::new(),
                    &HashMap::new(),
                    &ServedRows::default(),
                    None,
                )
                .expect("the rows serialize")
                .0
                .to_string()
            });
            let line = format_activities_as_list(rides, &HashMap::new(), None, "en", None, start);
            (shapes, line)
        };
        let (whole, line) = shown(&ride);
        assert!(
            whole.iter().all(|rows| rows.contains("_power\"")) && line.contains("NP 250 W"),
            "bug: one recording's power lost: {whole:?} {line}"
        );
        ride.extend_with_piece(&piece("b", start + Elapsed::minutes(61), 200));
        let (split, line) = shown(&ride);
        assert!(
            !split.iter().any(|rows| rows.contains("_power\""))
                && !line.contains(" W avg")
                && !line.contains("NP "),
            "bug: one piece's power passed for the ride's: {split:?} {line}"
        );
    }

    /// A row whose activity has no place carries no `place` key, never a
    /// null one.
    #[test]
    fn a_row_with_no_place_carries_none() {
        let activities = [ride("unplaced")];
        let (rows, _) = prepare_activity_data(
            &activities,
            "summary",
            &HashSet::new(),
            &HashMap::new(),
            &ServedRows::default(),
            None,
        )
        .expect("the rows serialize");
        assert!(
            rows[0].get("place").is_none(),
            "bug: a row with no place was given a place key: {rows}"
        );
    }
}
