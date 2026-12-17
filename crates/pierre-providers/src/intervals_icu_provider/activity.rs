// ABOUTME: Intervals.icu activity payload and its mapping onto the domain Activity — sensor fields, self-report, sport labels, Dravr's records and imports
// ABOUTME: Also the one parser for the timestamps Intervals.icu answers with, shared by the calendar and self-report readers
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The Intervals.icu activity wire shape and how it becomes an [`Activity`].
//!
//! The provider deserializes [`IntervalsIcuActivity`] from the list and detail
//! endpoints and hands it to [`map_activity`]; [`parse_local_dt`] reads the
//! timestamps back in the same dialect the provider's queries send.

use dravr_tronc::dates::civil_clock;
use dravr_tronc::dates::{CivilDateTime, Timestamp};
use serde::Deserialize;

use super::QUERY_DATETIME_FORMAT;
use crate::intervals_icu_calendar::sport_of_type;
use crate::intervals_icu_self_report::{feel_from_icu, rpe_from_icu};
use crate::intervals_icu_source::upstream_source;
use crate::models::{Activity, ActivityBuilder, ActivityComment, CalendarKey, TimeSeriesData};

/// Intervals.icu activity payload shape (subset we map to `Activity`).
///
/// Carries the athlete's self-report alongside the sensor fields: `feel`,
/// `icu_rpe`, the free-text `description` and the `trainer` and `commute`
/// flags. `session_rpe` is not read — it
/// is `icu_rpe` × moving minutes, a load figure derived from two fields the
/// activity already carries, not a separate report.
#[derive(Debug, Deserialize)]
pub(super) struct IntervalsIcuActivity {
    /// The activity's id: what its streams and comment thread are read by,
    /// once [`IntervalsIcuProvider::fetch_activity`](super::IntervalsIcuProvider)
    /// has checked the activity belongs to the reader.
    pub(super) id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "type")]
    activity_type: Option<String>,
    /// The instant the activity started, in UTC: what [`start_instant`] reads
    /// first.
    #[serde(default)]
    start_date: Option<String>,
    /// The start on the athlete's wall clock, with no offset.
    start_date_local: String,
    /// The athlete's zone as intervals.icu names it (`America/Toronto`): what
    /// places [`start_date_local`](Self::start_date_local) on the timeline
    /// when the payload carries no `start_date`.
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    elapsed_time: Option<u64>,
    /// Seconds moving: `elapsed_time` less the stops intervals.icu removed.
    #[serde(default)]
    moving_time: Option<u64>,
    #[serde(default)]
    distance: Option<f64>,
    #[serde(default)]
    total_elevation_gain: Option<f64>,
    #[serde(default)]
    average_heartrate: Option<f64>,
    #[serde(default)]
    max_heartrate: Option<f64>,
    #[serde(default)]
    average_speed: Option<f64>,
    #[serde(default)]
    max_speed: Option<f64>,
    #[serde(default)]
    calories: Option<u32>,
    #[serde(default)]
    average_cadence: Option<f64>,
    /// Average power. A bare `average_watts` is a key of intervals.icu's
    /// interval schemas only, never of an `Activity`, which carries no
    /// maximum power either (carnet#2088).
    #[serde(default)]
    icu_average_watts: Option<f64>,
    /// Normalized power, which intervals.icu calls weighted average power.
    #[serde(default)]
    icu_weighted_avg_watts: Option<f64>,
    #[serde(default)]
    icu_ftp: Option<f64>,
    /// How the athlete felt, 1–5 with **1 as the best** — the reverse of most
    /// scales. Read only through [`feel_from_icu`].
    #[serde(default)]
    feel: Option<i32>,
    /// Rating of perceived exertion, 1–10.
    #[serde(default)]
    icu_rpe: Option<i32>,
    /// The athlete's free-text notes on the activity.
    #[serde(default)]
    description: Option<String>,
    /// Recorded on an indoor trainer or treadmill, as the athlete or the
    /// relaying service flagged it.
    #[serde(default)]
    trainer: Option<bool>,
    /// Flagged as a commute.
    #[serde(default)]
    commute: Option<bool>,
    /// Where intervals.icu got the activity: a connected service
    /// (`GARMIN_CONNECT`, `STRAVA`, …) or the athlete (`UPLOAD`, `MANUAL`).
    /// Read only through [`upstream_source`].
    #[serde(default)]
    source: Option<String>,
    /// The device that recorded the activity, as intervals.icu names it
    /// (`Garmin Forerunner 965`, …): its API terms identify Garmin-sourced
    /// data by this name containing "garmin". Read through
    /// [`upstream_source`] and carried on the activity.
    #[serde(default)]
    device_name: Option<String>,
    /// The key the client that wrote the activity gave it. Dravr's record of
    /// a planned session done carries one starting with
    /// [`CalendarKey::DONE_PREFIX`], read through [`dravr_statement`]; its
    /// import of another service's recording one naming that service, read
    /// through [`CalendarKey::imported_from`].
    #[serde(default)]
    external_id: Option<String>,
    /// The athlete the activity belongs to: what keeps a delegated detail
    /// read inside its athlete.
    #[serde(default)]
    pub(super) icu_athlete_id: Option<String>,
}

/// The activity carries intervals.icu's `device_name`, which names the
/// Garmin device model its attribution shows, whichever service relayed it
/// (carnet#521).
///
/// Its sport is read through the table a planned event's is
/// ([`sport_of_type`], carnet#2070): intervals.icu names both from one
/// vocabulary, so a `Crossfit` activity is the sport of a `Crossfit` session
/// planned beside it, and a Dravr record reads back as the sport it was
/// written as.
///
/// An activity Dravr wrote to record a planned session as done
/// ([`dravr_statement`]) is a statement, not a recording: it starts at UTC
/// midnight of the day its wall clock names, the start every row read
/// date-only carries, so the day it was stated for holds wherever the athlete
/// lives; and its key stands as its `source`. `merge_duplicates` then reads it
/// as a copy of the same day's recording of that sport, which stays the
/// session.
///
/// An activity Dravr imported from another of the athlete's services
/// ([`CalendarKey::imported_from`], carnet#2104) is that service's
/// recording: the service its key names stands as its `source`, so the copy
/// answers to that service's terms (Strava's first-party transport and AI
/// consent) as the original does.
pub(super) fn map_activity(
    raw: IntervalsIcuActivity,
    streams: Option<TimeSeriesData>,
    comments: Option<Vec<ActivityComment>>,
) -> Option<Activity> {
    let statement = dravr_statement(raw.external_id.as_deref());
    let start_date = if statement.is_some() {
        stated_day(&raw.start_date_local)?
    } else {
        start_instant(&raw)?
    };
    let sport = sport_of_type(raw.activity_type.as_deref());
    let name = raw
        .name
        .unwrap_or_else(|| format!("Intervals.icu {}", raw.id));
    let source = statement
        .map(str::to_owned)
        .or_else(|| {
            raw.external_id
                .as_deref()
                .and_then(CalendarKey::imported_from)
                .map(str::to_owned)
        })
        .or_else(|| upstream_source(raw.source.as_deref(), raw.device_name.as_deref()));
    let mut builder = ActivityBuilder::new(
        raw.id,
        name,
        sport,
        start_date,
        raw.elapsed_time.unwrap_or(0),
        "intervals_icu".to_owned(),
    )
    .source_opt(source)
    .moving_time_seconds_opt(raw.moving_time.filter(|seconds| *seconds > 0))
    .device_name_opt(
        raw.device_name
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty()),
    );
    if let Some(d) = raw.distance {
        builder = builder.distance_meters(d);
    }
    if let Some(g) = raw.total_elevation_gain {
        builder = builder.elevation_gain(g);
    }
    if let Some(hr) = raw.average_heartrate {
        builder = builder.average_heart_rate(hr as u32);
    }
    if let Some(hr) = raw.max_heartrate {
        builder = builder.max_heart_rate(hr as u32);
    }
    if let Some(s) = raw.average_speed {
        builder = builder.average_speed(s);
    }
    if let Some(s) = raw.max_speed {
        builder = builder.max_speed(s);
    }
    if let Some(c) = raw.calories {
        builder = builder.calories(c);
    }
    if let Some(c) = raw.average_cadence {
        builder = builder.average_cadence(c as u32);
    }
    if let Some(p) = raw.icu_average_watts {
        builder = builder.average_power(p as u32);
    }
    if let Some(p) = raw.icu_weighted_avg_watts {
        builder = builder.normalized_power(p as u32);
    }
    if let Some(ftp) = raw.icu_ftp {
        builder = builder.ftp(ftp as u32);
    }
    builder = builder
        .feel_opt(raw.feel.and_then(feel_from_icu))
        .perceived_exertion_opt(raw.icu_rpe.and_then(rpe_from_icu))
        .description_opt(raw.description.filter(|d| !d.trim().is_empty()))
        .trainer_opt(raw.trainer)
        .commute_opt(raw.commute)
        // An empty thread is a thread with nothing to say; `None` keeps it
        // off the wire rather than serializing an empty list.
        .comments_opt(comments.filter(|c| !c.is_empty()))
        .time_series_data_opt(streams);
    Some(builder.build())
}

/// The key of an activity Dravr wrote to record a planned session as done:
/// `external_id` when it starts with [`CalendarKey::DONE_PREFIX`], `None` for
/// any other activity.
fn dravr_statement(external_id: Option<&str>) -> Option<&str> {
    external_id.filter(|key| key.starts_with(CalendarKey::DONE_PREFIX))
}

/// UTC midnight of the civil day the wall clock `start_date_local` names:
/// the day a person stated, read as intervals.icu holds it. The UTC start of
/// local midnight sits on the previous day for an athlete east of UTC.
fn stated_day(start_date_local: &str) -> Option<Timestamp> {
    CivilDateTime::parse_from_str(start_date_local, QUERY_DATETIME_FORMAT)
        .ok()?
        .date()
        .at_midnight()
        .and_utc()
        .ok()
}

/// When the activity started, as a UTC instant.
///
/// Intervals.icu answers with both `start_date`, the instant, and
/// `start_date_local`, the athlete's wall clock with no offset. Read as UTC,
/// the wall clock files an activity the athlete's UTC offset away from its
/// Strava, Garmin or WHOOP copy (four or five hours in Québec), far outside
/// the start window `merge_duplicates` ties copies by, and one ride stands as
/// two sessions in training load. The wall clock is read only for a payload
/// without `start_date`: in the athlete's `timezone` when it names one, as
/// UTC when it names none.
fn start_instant(raw: &IntervalsIcuActivity) -> Option<Timestamp> {
    raw.start_date
        .as_deref()
        .and_then(parse_local_dt)
        .or_else(|| wall_clock_in_zone(&raw.start_date_local, raw.timezone.as_deref()))
        .or_else(|| parse_local_dt(&raw.start_date_local))
}

/// An offset-less wall clock placed in a named IANA zone; `None` when the
/// zone is absent or unknown, the clock does not parse, or the clock falls in
/// the zone's spring-forward gap.
fn wall_clock_in_zone(wall_clock: &str, zone: Option<&str>) -> Option<Timestamp> {
    let zone = civil_clock::parse_zone(zone)?;
    let naive = CivilDateTime::parse_from_str(wall_clock, QUERY_DATETIME_FORMAT).ok()?;
    zone.resolve(naive).earliest()
}

pub(crate) fn parse_local_dt(value: &str) -> Option<Timestamp> {
    Timestamp::parse_from_rfc3339(value).ok().or_else(|| {
        CivilDateTime::parse_from_str(value, QUERY_DATETIME_FORMAT)
            .ok()
            .and_then(|naive| naive.and_utc().ok())
    })
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;
    use serde_json::{json, Value};

    use super::{map_activity, IntervalsIcuActivity};
    use crate::deduplication::{self, DedupConfig};
    use crate::intervals_icu_calendar::sport_of_type;
    use crate::models::{Activity, ActivityBuilder, SportType};

    /// A 17:00 ride in Québec on 2026-09-20 (EDT, UTC−4) is 21:00 UTC.
    fn ride_at_21_utc() -> Timestamp {
        Timestamp::parse_from_rfc3339("2026-09-20T21:00:00Z").unwrap()
    }

    fn mapped(payload: Value) -> Activity {
        let raw: IntervalsIcuActivity = serde_json::from_value(payload).unwrap();
        map_activity(raw, None, None).unwrap()
    }

    /// A recording of intervals.icu type `kind` (`None` leaves it unstated).
    fn recorded_as(kind: Option<&str>) -> SportType {
        mapped(json!({
            "id": "i7",
            "type": kind,
            "start_date": "2026-09-20T21:00:00Z",
            "start_date_local": "2026-09-20T17:00:00",
        }))
        .sport_type()
        .clone()
    }

    /// intervals.icu names an activity's sport and a planned event's from
    /// one vocabulary: a `Crossfit` recording is the sport of the `Crossfit`
    /// session planned beside it, an indoor ride a virtual ride (carnet#2070).
    #[test]
    fn an_activity_reads_its_type_as_a_planned_event_does() {
        for (kind, sport) in [
            ("Ride", SportType::Ride),
            ("VirtualRide", SportType::VirtualRide),
            ("EBikeRide", SportType::EbikeRide),
            ("EMountainBikeRide", SportType::EbikeRide),
            ("TrackRide", SportType::Ride),
            ("Cyclocross", SportType::GravelRide),
            ("Handcycle", SportType::Ride),
            ("Velomobile", SportType::Ride),
            ("TrailRun", SportType::TrailRunning),
            ("VirtualRun", SportType::VirtualRun),
            ("Hike", SportType::Hike),
            ("WeightTraining", SportType::StrengthTraining),
            ("Crossfit", SportType::Crossfit),
            ("Pilates", SportType::Pilates),
            ("NordicSki", SportType::CrossCountrySkiing),
        ] {
            assert_eq!(
                (recorded_as(Some(kind)), sport_of_type(Some(kind))),
                (sport.clone(), sport),
                "bug: an intervals.icu {kind} activity is not the sport of a {kind} event"
            );
        }
    }

    #[test]
    fn a_label_outside_the_table_resolves_through_the_aliases_or_stays_itself() {
        assert_eq!(
            (
                recorded_as(Some("cycling")),
                recorded_as(Some("Badminton")),
                recorded_as(None),
            ),
            (
                SportType::Ride,
                SportType::Other("Badminton".to_owned()),
                SportType::Workout,
            ),
            "bug: an aliased label, an unknown one or no type read as the wrong sport"
        );
    }

    #[test]
    fn start_date_is_the_instant_and_wins_over_the_wall_clock() {
        let activity = mapped(json!({
            "id": "i1",
            "type": "Ride",
            "start_date": "2026-09-20T21:00:00Z",
            "start_date_local": "2026-09-20T17:00:00",
            "timezone": "America/Toronto",
        }));
        assert_eq!(
            activity.start_date(),
            ride_at_21_utc(),
            "bug: the payload's UTC `start_date` must be the start, not the wall clock"
        );
    }

    #[test]
    fn moving_time_sits_beside_the_elapsed_duration() {
        let activity = mapped(json!({
            "id": "i9",
            "type": "Ride",
            "start_date": "2026-09-20T21:00:00Z",
            "start_date_local": "2026-09-20T17:00:00",
            "elapsed_time": 5_400,
            "moving_time": 4_800,
        }));
        assert_eq!(
            activity.duration_seconds(),
            5_400,
            "bug: duration is elapsed time"
        );
        assert_eq!(
            activity.moving_time_seconds(),
            Some(4_800),
            "bug: moving time is carried beside it"
        );
    }

    #[test]
    fn wall_clock_without_start_date_is_read_in_the_athletes_zone() {
        let activity = mapped(json!({
            "id": "i2",
            "type": "Ride",
            "start_date_local": "2026-09-20T17:00:00",
            "timezone": "America/Toronto",
        }));
        assert_eq!(
            activity.start_date(),
            ride_at_21_utc(),
            "bug: without `start_date`, the wall clock must be read in the payload's `timezone`"
        );
    }

    #[test]
    fn wall_clock_in_an_unknown_zone_reads_as_utc() {
        let activity = mapped(json!({
            "id": "i3",
            "type": "Ride",
            "start_date_local": "2026-09-20T17:00:00",
            "timezone": "Not/AZone",
        }));
        assert_eq!(
            activity.start_date(),
            Timestamp::parse_from_rfc3339("2026-09-20T17:00:00Z").unwrap(),
            "bug: a wall clock in a zone that does not parse must still map, read as UTC"
        );
    }

    /// Intervals.icu's copy of a ride Strava also holds merges into one
    /// session, so the ride's training load counts once.
    #[test]
    fn intervals_copy_of_a_strava_ride_merges_into_one_session() {
        let intervals = mapped(json!({
            "id": "i4",
            "type": "Ride",
            "start_date": "2026-09-20T21:00:00Z",
            "start_date_local": "2026-09-20T17:00:00",
            "timezone": "America/Toronto",
            "elapsed_time": 5_400,
            "distance": 45_000.0,
            "source": "GARMIN_CONNECT",
            "device_name": "Garmin Edge 840",
        }));
        let strava = ActivityBuilder::new(
            "s4".to_owned(),
            "Afternoon Ride".to_owned(),
            SportType::Ride,
            ride_at_21_utc(),
            5_400,
            "strava".to_owned(),
        )
        .distance_meters(45_100.0)
        .build();

        let (merged, _) =
            deduplication::merge_duplicates(vec![intervals, strava], &DedupConfig::default());

        assert_eq!(
            merged.len(),
            1,
            "bug: intervals.icu's copy must merge with Strava's, one ride, one session: {merged:?}"
        );
    }

    /// The power keys an intervals.icu `Activity` carries, as its API schema
    /// names them. The bare `average_watts` / `weighted_average_watts`
    /// are keys of its interval schemas only, so a row carrying just those
    /// has no power (carnet#2088).
    #[test]
    fn an_intervals_icu_activity_reads_its_power_from_the_icu_keys() {
        let base = json!({
            "id": "i44",
            "type": "Ride",
            "start_date": "2026-12-12T17:00:00Z",
            "start_date_local": "2026-12-12T12:00:00",
            "elapsed_time": 3_600,
        });

        let mut ride = base.clone();
        ride["icu_average_watts"] = json!(201);
        ride["icu_weighted_avg_watts"] = json!(226);
        let ride = mapped(ride);
        assert_eq!(
            ride.average_power(),
            Some(201),
            "bug: `icu_average_watts` is the activity's average power: {ride:?}"
        );
        assert_eq!(
            ride.normalized_power(),
            Some(226),
            "bug: `icu_weighted_avg_watts` is the activity's normalized power: {ride:?}"
        );

        let mut interval_keys = base;
        interval_keys["average_watts"] = json!(201);
        interval_keys["weighted_average_watts"] = json!(226);
        let interval_keys = mapped(interval_keys);
        assert_eq!(
            interval_keys.average_power(),
            None,
            "bug: an interval schema's `average_watts` read as activity power: {interval_keys:?}"
        );
        assert_eq!(
            interval_keys.normalized_power(),
            None,
            "bug: an interval schema's `weighted_average_watts` read as NP: {interval_keys:?}"
        );
    }

    #[test]
    fn the_intervals_icu_mapper_fills_what_its_descriptor_declares() {
        use crate::field_support::tests::assert_mapper_fills;
        use crate::intervals_icu_streams::{streams_to_time_series, IntervalsIcuStream};
        use crate::models::ActivityComment;
        use crate::spi::{IntervalsIcuDescriptor, ProviderDescriptor};

        let row = json!({
            "id": "i42",
            "type": "Ride",
            "start_date": "2026-09-20T21:00:00Z",
            "start_date_local": "2026-09-20T17:00:00",
            "elapsed_time": 5_400,
            "moving_time": 5_100,
            "distance": 45_000.0,
            "average_heartrate": 141.0,
            "max_heartrate": 176.0,
            "icu_average_watts": 196,
            "icu_weighted_avg_watts": 214,
            "calories": 980,
            "average_cadence": 84.0,
            "icu_rpe": 6,
            "description": "Mal aux bras !",
            "trainer": true,
            "commute": false,
            "device_name": "Garmin Edge 840"
        });
        let list_row = mapped(row.clone());
        let streams: Vec<IntervalsIcuStream> = serde_json::from_value(json!([
            { "type": "time", "data": [0.0, 1.0] },
            { "type": "heartrate", "data": [120.0, 121.0] },
            { "type": "watts", "data": [180.0, 190.0] },
            { "type": "cadence", "data": [80.0, 82.0] },
            { "type": "velocity_smooth", "data": [7.1, 7.2] },
            { "type": "altitude", "data": [44.0, 44.2] },
            { "type": "latlng", "data": [45.5, 45.5001], "data2": [-73.6, -73.6001] }
        ]))
        .unwrap();
        let detailed = map_activity(
            serde_json::from_value::<IntervalsIcuActivity>(row).unwrap(),
            Some(streams_to_time_series(&streams)),
            Some(vec![ActivityComment {
                author: Some("Coach".to_owned()),
                text: "Bien géré".to_owned(),
                created_at: None,
            }]),
        )
        .unwrap();

        assert_mapper_fills(
            "intervals_icu",
            IntervalsIcuDescriptor.activity_fields(),
            &list_row,
            &detailed,
        );
    }

    /// The manual activity Dravr writes to record a planned `CrossFit` class
    /// done on 2026-12-05, as intervals.icu answers it for an athlete in
    /// `timezone`, whose local midnight is the UTC instant `start_date`.
    fn dravr_record(timezone: &str, start_date: &str) -> Value {
        json!({
            "id": "i900",
            "name": "CrossFit class",
            "type": "Crossfit",
            "start_date": start_date,
            "start_date_local": "2026-12-05T00:00:00",
            "timezone": timezone,
            "elapsed_time": 3_600,
            "moving_time": 3_600,
            "icu_rpe": 7,
            "description": "Heavy squats",
            "source": "OAUTH_CLIENT",
            "external_id": "dravr:done:123",
        })
    }

    fn midnight_utc_of_the_class_day() -> Timestamp {
        Timestamp::parse_from_rfc3339("2026-12-05T00:00:00Z").unwrap()
    }

    /// Dravr's record of a session done names a day, never a time: it maps
    /// to UTC midnight of the day the athlete's wall clock names, west of UTC
    /// and east of it alike, keyed as Dravr's statement.
    #[test]
    fn dravrs_record_of_a_session_done_is_its_day_without_a_time() {
        for (timezone, start_date) in [
            ("America/Toronto", "2026-12-05T05:00:00Z"),
            ("Europe/Paris", "2026-12-04T23:00:00Z"),
        ] {
            let activity = mapped(dravr_record(timezone, start_date));
            assert_eq!(
                activity.start_date(),
                midnight_utc_of_the_class_day(),
                "bug: in {timezone}, Dravr's record must start at UTC midnight of its local day"
            );
            assert_eq!(
                activity.source(),
                Some("dravr:done:123"),
                "bug: in {timezone}, Dravr's record must carry its key as its source"
            );
            assert_eq!(
                activity.sport_type(),
                &SportType::Crossfit,
                "bug: Dravr's record must read back as the sport Dravr wrote it as"
            );
            assert_eq!(
                activity.perceived_exertion(),
                Some(7.0),
                "bug: the RPE the athlete stated was dropped"
            );
        }
    }

    /// Another client's key says nothing of Dravr: the activity maps as the
    /// recording intervals.icu holds, at its instant.
    #[test]
    fn an_activity_another_client_keyed_maps_as_a_recording() {
        let mut payload = dravr_record("America/Toronto", "2026-12-05T05:00:00Z");
        payload["external_id"] = json!("trainerroad:42");
        let activity = mapped(payload);
        assert_eq!(
            activity.start_date(),
            Timestamp::parse_from_rfc3339("2026-12-05T05:00:00Z").unwrap(),
            "bug: an activity Dravr did not write must start at its UTC instant"
        );
        assert_eq!(
            activity.source(),
            None,
            "bug: an activity the athlete's client wrote has no upstream source"
        );
    }

    /// A recording Dravr imported from Strava reads back as Strava's: its
    /// source is the service its key names, at the instant it started, so
    /// Strava's terms still hold over the copy (carnet#2104).
    #[test]
    fn a_recording_dravr_imported_reads_back_as_its_sources() {
        let mut payload = dravr_record("America/Toronto", "2026-12-05T15:00:00Z");
        payload["start_date_local"] = json!("2026-12-05T10:00:00");
        payload["external_id"] = json!("dravr:import:strava:16273849");
        let activity = mapped(payload);
        assert_eq!(
            activity.source(),
            Some("strava"),
            "bug: a Strava recording Dravr imported lost Strava's terms on the way back"
        );
        assert_eq!(
            activity.start_date(),
            Timestamp::parse_from_rfc3339("2026-12-05T15:00:00Z").unwrap(),
            "bug: an import is a recording, at its instant, never a date-only statement"
        );
    }

    /// Dravr's record, read back from intervals.icu, of a class Strava
    /// recorded at 10:00 is one session with Strava's recording: the class
    /// counts once, at Strava's time, with the RPE the athlete stated.
    #[test]
    fn dravrs_record_of_a_strava_class_merges_into_stravas_recording() {
        let record = mapped(dravr_record("America/Toronto", "2026-12-05T05:00:00Z"));
        let strava_start = Timestamp::parse_from_rfc3339("2026-12-05T15:00:00Z").unwrap();
        let strava = ActivityBuilder::new(
            "s-cf".to_owned(),
            "Morning Crossfit".to_owned(),
            SportType::Crossfit,
            strava_start,
            3_500,
            "strava".to_owned(),
        )
        .build();

        let (merged, _) =
            deduplication::merge_duplicates(vec![record, strava], &DedupConfig::default());

        assert_eq!(
            merged.len(),
            1,
            "bug: Dravr's record counted Strava's class a second time: {merged:?}"
        );
        assert_eq!(
            (merged[0].id(), merged[0].start_date()),
            ("s-cf", strava_start),
            "bug: Strava's recording must stand for the class, at its time"
        );
        assert_eq!(
            merged[0].perceived_exertion(),
            Some(7.0),
            "bug: the RPE the athlete stated never reached the session"
        );
    }

    #[test]
    fn trainer_and_commute_flags_are_carried_and_absent_ones_stay_absent() {
        let base = json!({
            "id": "i43",
            "type": "Ride",
            "start_date": "2026-09-20T21:00:00Z",
            "start_date_local": "2026-09-20T17:00:00",
        });
        let mut flagged = base.clone();
        flagged["trainer"] = json!(true);
        flagged["commute"] = json!(true);
        let flagged = mapped(flagged);
        assert_eq!(flagged.trainer(), Some(true), "bug: trainer flag dropped");
        assert_eq!(flagged.commute(), Some(true), "bug: commute flag dropped");
        let unflagged = mapped(base);
        assert_eq!(unflagged.trainer(), None, "bug: trainer flag invented");
        assert_eq!(unflagged.commute(), None, "bug: commute flag invented");
    }
}
