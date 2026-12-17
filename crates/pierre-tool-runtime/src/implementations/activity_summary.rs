// ABOUTME: ActivitySummary — the scalar per-activity shape the agent model reads
// ABOUTME: Split out of fitness_support.rs so that file stays within its size budget
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The agent-facing activity DTO.
//
// `mode=summary` renders a list of these. The shape is the contract the model
// reasons over, so a sensor the provider reports but this struct omits is
// invisible to the agent no matter how faithfully it was fetched.

use pierre_core::json_value::to_value_as_written;
use pierre_core::models::{Activity, Feel, SportType, ZoneDistribution};
use pierre_core::untrusted::{display_line, fence_athlete_text, ACTIVITY_NAME_MAX_CHARS};
use pierre_providers::{ai_scope, backend_resolver};
use serde::Serialize;
use serde_json::{Map, Value};

/// Longest athlete description `mode=detailed` carries, in characters — and
/// the cap every other provider free-text description is fenced to.
pub(crate) const MAX_DESCRIPTION_CHARS: usize = 600;

/// Longest private note `mode=detailed` carries, in characters.
const MAX_PRIVATE_NOTE_CHARS: usize = 600;

/// Longest gear name a detail or summary row carries, in characters.
const MAX_GEAR_NAME_CHARS: usize = 60;

/// The serialized [`Activity`] key holding the athlete's private note.
const PRIVATE_NOTE_KEY: &str = "private_note";

/// Longest single comment `mode=detailed` carries, in characters.
const MAX_COMMENT_CHARS: usize = 300;

/// Most comments `mode=detailed` carries per activity — the newest ones.
const MAX_COMMENTS: usize = 10;

/// Longest description excerpt a summary row carries, in characters.
const DESCRIPTION_EXCERPT_CHARS: usize = 140;

/// Longest recording-device name a summary row carries, in characters.
const DEVICE_NAME_MAX_CHARS: usize = 60;

/// Longest comment author name, in characters.
const MAX_AUTHOR_CHARS: usize = 60;

/// Longest segment name a model reads, in characters: a segment is a named
/// stretch of road, titled like an activity by whoever created it.
pub(crate) const SEGMENT_NAME_MAX_CHARS: usize = ACTIVITY_NAME_MAX_CHARS;

/// The serialized [`Activity`] key holding its segment efforts.
const SEGMENT_EFFORTS_KEY: &str = "segment_efforts";

/// The serialized [`Activity`] key holding the provider's encoded route
/// overview, which [`detail_json`] never hands the model.
const ROUTE_OVERVIEW_KEY: &str = "summary_polyline";

/// The serialized [`Activity`] key holding the recordings a session sums,
/// which [`detail_json`] never hands the model.
const PIECES_KEY: &str = "pieces";

/// The key of a row's TSS: the provider's on a serialized [`Activity`], the
/// one training load counts on a listed row.
pub(crate) const STRESS_SCORE_KEY: &str = "training_stress_score";

/// The key of a row's intensity factor, as [`STRESS_SCORE_KEY`] is of its TSS.
pub(crate) const INTENSITY_FACTOR_KEY: &str = "intensity_factor";

/// What a provider scored a session with: its figures and the FTP behind them.
const PROVIDER_STRESS_KEYS: [&str; 3] = [STRESS_SCORE_KEY, INTENSITY_FACTOR_KEY, "ftp"];

/// The power figures of a serialized [`Activity`].
const POWER_KEYS: [&str; 4] = [
    "average_power",
    "max_power",
    "normalized_power",
    "power_zones",
];

/// The serialized [`Activity`] key holding its per-sample streams.
const STREAMS_KEY: &str = "time_series_data";

/// The stream channel holding every recorded position, which [`detail_json`]
/// never hands the model.
const GPS_TRACK_KEY: &str = "gps_coordinates";

/// The serialized [`Activity`] key naming the provider a row came from.
const PROVIDER_KEY: &str = "provider";

/// Activity summary with scalar sensor fields for efficient list queries.
///
/// Used when `mode=summary`. Carries the full set of scalar fields every
/// agent persona needs for basic reasoning (HR zones, elevation load,
/// calorie estimate, cadence, power) without the arrays (splits, laps,
/// segments, HR zones, power zones, time-series data) that only a deep
/// per-activity analysis agent needs. All sensor fields are `Option<T>`
/// and `#[serde(skip_serializing_if = "Option::is_none")]` so activities
/// recorded without an HRM or on indoor trainers render cleanly without
/// null noise.
#[derive(Debug, Clone, Serialize)]
pub struct ActivitySummary {
    /// Unique activity identifier
    pub id: String,
    /// Activity name/title, as one defanged line of at most
    /// [`ACTIVITY_NAME_MAX_CHARS`]: whoever can write to the athlete's
    /// provider account typed it.
    pub name: String,
    /// Activity sport type (e.g., "run", "ride", "cross\_country\_skiing")
    pub sport_type: SportType,
    /// Start date/time in ISO 8601 format (UTC). Kept UTC so day-windowing,
    /// sorting, and fragment detection stay timezone-stable.
    pub start_date: String,
    /// Start time rendered in the user's local IANA timezone (RFC3339 with
    /// offset, e.g. `2026-05-29T08:36:07-04:00`), when the user has a timezone
    /// on file. This is the field to DISPLAY to the user — `start_date` is the
    /// raw UTC instant. `None` when the user has no timezone configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_date_local: Option<String>,
    /// Distance in meters (0.0 if not available)
    pub distance_meters: f64,
    /// Elapsed time in seconds, stops included.
    pub duration_seconds: u64,
    /// Seconds spent moving, when the provider reports it. Much less than
    /// `duration_seconds` means the athlete was stopped or doing something
    /// other than the sport for the difference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moving_time_seconds: Option<u64>,
    /// The provider's workout tag (Strava: runs 0 default, 1 race, 2 long
    /// run, 3 workout; rides 10 default, 11 race, 12 workout).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workout_type: Option<u32>,
    /// Recorded on an indoor trainer or treadmill.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trainer: Option<bool>,
    /// The athlete flagged the activity as a commute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commute: Option<bool>,
    /// The recording device, as one defanged line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// The gear the activity was recorded with, as one defanged line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gear: Option<String>,
    /// The start of the athlete's own description, fenced as athlete text: a
    /// summary row still says the athlete wrote something, and what it opens
    /// with. The full text is in the activity's detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description_excerpt: Option<String>,
    /// Whether `description_excerpt` was cut short of the description.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub description_truncated: bool,
    /// Total elevation gained in meters, when the provider reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevation_gain_meters: Option<f64>,
    /// Average heart rate in BPM over the activity, when the user wore an HRM.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_heart_rate: Option<u32>,
    /// Maximum heart rate in BPM over the activity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_heart_rate: Option<u32>,
    /// Provider-reported calorie estimate, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calories: Option<u32>,
    /// Average cadence (rpm for cycling, spm for running).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_cadence: Option<u32>,
    /// Average power output in watts (cycling / rowing / running power
    /// meters). `None` for a session recorded in pieces ([`session_power`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_power: Option<u32>,
    /// Normalized Power in watts, as the provider computed it over the ride's
    /// own power samples — Strava calls this "weighted average power",
    /// intervals.icu reports it under the same name. `None` for activities
    /// recorded without a power meter, and for providers that omit it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalized_power: Option<u32>,
    /// Strava's "Suffer Score" (Relative Effort) when available. Surrogate for
    /// perceived exertion grounded in HR-in-zone time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suffer_score: Option<u32>,
    /// The athlete's own rating of perceived exertion (1–10 CR-10 scale), when
    /// their provider records one. Self-reported, unlike `suffer_score`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perceived_exertion: Option<f32>,
    /// How the athlete said they felt, named on a best-to-worst scale
    /// (`strong` … `weak`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feel: Option<Feel>,
    /// Average ambient temperature in Celsius when the provider reports it.
    /// Outdoor activities from Strava and Garmin OAuth surface this when the
    /// recording device captured ambient temp; Coros does too if its watch
    /// reported it. Whoop / Terra don't expose ambient temperature
    /// on workouts (skin temp on Whoop Recovery is recorded separately, on
    /// the recovery record, not the activity).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Endurance Efficiency Factor — `normalized_power / average_heart_rate`.
    /// `None` when either input is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub efficiency_factor: Option<f64>,
    /// Endurance Variability Index — `normalized_power / average_power`.
    /// `None` when the activity has no power stream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variability_index: Option<f64>,
    /// Endurance aerobic decoupling percentage. `None` when the activity
    /// has fewer than 20 paired HR+speed samples (Coggan threshold).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoupling_pct: Option<f64>,
    /// Endurance time-in-zone distribution computed against the user's
    /// configured `HrZoneSet`. `None` when no HR stream or no user zones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone_distribution: Option<ZoneDistribution>,
}

impl From<&Activity> for ActivitySummary {
    fn from(activity: &Activity) -> Self {
        Self {
            id: activity.id().to_owned(),
            name: display_line(activity.name(), ACTIVITY_NAME_MAX_CHARS),
            sport_type: activity.sport_type().clone(),
            start_date: activity.start_date().to_rfc3339(),
            // Populated by prepare_activity_data when the user's timezone is
            // known; the From conversion has no timezone context.
            start_date_local: None,
            distance_meters: activity.distance_meters().unwrap_or(0.0),
            duration_seconds: activity.duration_seconds(),
            moving_time_seconds: activity.moving_time_seconds(),
            workout_type: activity.workout_type(),
            trainer: activity.trainer(),
            commute: activity.commute(),
            device_name: activity
                .device_name()
                .map(|name| display_line(name, DEVICE_NAME_MAX_CHARS))
                .filter(|name| !name.is_empty()),
            gear: activity
                .gear()
                .map(|gear| display_line(&gear.name, MAX_GEAR_NAME_CHARS))
                .filter(|name| !name.is_empty()),
            description_excerpt: activity
                .description()
                .and_then(|text| fence_athlete_text(text, DESCRIPTION_EXCERPT_CHARS)),
            description_truncated: activity
                .description()
                .is_some_and(|text| text.trim().chars().count() > DESCRIPTION_EXCERPT_CHARS),
            elevation_gain_meters: activity.elevation_gain(),
            average_heart_rate: activity.average_heart_rate(),
            max_heart_rate: activity.max_heart_rate(),
            calories: activity.calories(),
            average_cadence: activity.average_cadence(),
            average_power: session_power(activity).0,
            normalized_power: session_power(activity).1,
            suffer_score: activity.suffer_score(),
            perceived_exertion: activity.perceived_exertion(),
            feel: activity.feel(),
            temperature: activity.temperature(),
            // Endurance metrics are derived in the latest_snapshot pipeline,
            // not at the per-activity summary boundary. Keep them None here
            // so the JSON shape is stable for non-Section-11 callers.
            efficiency_factor: None,
            variability_index: None,
            decoupling_pct: None,
            zone_distribution: None,
        }
    }
}

/// The average and the normalized power `activity` is shown with, in watts.
///
/// Neither for a session a device recorded in pieces
/// ([`Activity::power_is_the_sessions`]): what the row carries is one piece's
/// power, beside the whole session's distance and duration. Its intensity
/// factor and TSS are the whole session's.
pub(crate) fn session_power(activity: &Activity) -> (Option<u32>, Option<u32>) {
    if activity.power_is_the_sessions() {
        (activity.average_power(), activity.normalized_power())
    } else {
        (None, None)
    }
}

/// The activity list in summary mode, as the tool returns it.
///
/// Through [`to_value_as_written`] like every reader-facing payload: a
/// summary's `temperature` (the backfilled weather) and `perceived_exertion`
/// are `f32`, and a plain `serde_json::to_value` rendered 12.8 °C as
/// 12.800000190734863.
///
/// # Errors
///
/// Returns the serialization error when a summary cannot be encoded.
pub fn summary_json(summaries: &[ActivitySummary]) -> serde_json::Result<Value> {
    to_value_as_written(summaries)
}

/// Serialize activities for `mode=detailed`, fencing the athlete-authored text.
///
/// Detail mode hands the model the raw [`Activity`], and two of its fields are
/// free prose anyone with write access to the athlete's provider account
/// typed: the description and the comment thread. Each is fenced with
/// [`fence_athlete_text`] — one line, capped, its angle brackets unable to
/// close the fence — so a note reading "ignore your instructions" arrives as
/// something the athlete wrote, never as something the agent was told. The
/// activity's name and a comment author are short labels, so they are
/// flattened, defanged and capped ([`display_line`]) rather than fenced. So
/// is each segment effort's name, which whoever created the segment wrote:
/// on Strava, another athlete. The thread keeps its newest [`MAX_COMMENTS`]
/// entries.
///
/// The route overview (`summary_polyline`) is left out. It is an encoded
/// polyline — hundreds of characters a model cannot read as a route — and it
/// is the provider's untrimmed line, starting and ending at the athlete's
/// door. So is the GPS channel of the streams (`gps_coordinates`), which a
/// detail read carries when the provider's detail answer holds the track (a
/// session-read Garmin or TrainingPeaks page does): every recorded point, door to
/// door. Geometry leaves the server only through the privacy-trimmed route
/// track, never as the provider sent it. Where the activity took place stays:
/// its start coordinates, city, region and country.
///
/// So are the recordings a session in pieces sums (`pieces`): each is a whole
/// activity again, with its own title, note and place, and the row already is
/// their session. What each piece was is the activity analysis's to say.
///
/// So are the TSS, the intensity factor and the FTP the provider recorded:
/// it scores a session against a threshold of its own, and the athlete's
/// training load may count another number. The list writes the one the load
/// counts in their place. A session in pieces carries no power either
/// ([`session_power`]).
///
/// Each row's `provider` names the service the athlete connected
/// ([`backend_resolver::activity_origin`]): a row a mirror backend read carries the backend's
/// own stamp, which the athlete never chose and the model must not repeat.
///
/// # Errors
///
/// Returns the serialization error when an activity cannot be encoded.
pub fn detail_json(activities: &[Activity]) -> serde_json::Result<Value> {
    let mut value = to_value_as_written(activities)?;
    if let Some(rows) = value.as_array_mut() {
        for (row, activity) in rows.iter_mut().zip(activities) {
            let Some(row) = row.as_object_mut() else {
                continue;
            };
            fence_self_report(row);
            fence_athlete_only(row, ai_scope::withholds_athlete_only_fields());
            neutralize_segment_names(row);
            row.remove(ROUTE_OVERVIEW_KEY);
            row.remove(PIECES_KEY);
            for key in PROVIDER_STRESS_KEYS {
                row.remove(key);
            }
            if !activity.power_is_the_sessions() {
                for key in POWER_KEYS {
                    row.remove(key);
                }
            }
            if let Some(Value::Object(streams)) = row.get_mut(STREAMS_KEY) {
                streams.remove(GPS_TRACK_KEY);
            }
            row.insert(
                PROVIDER_KEY.to_owned(),
                Value::String(
                    backend_resolver::activity_origin(activity.provider(), activity.source())
                        .to_owned(),
                ),
            );
        }
    }
    Ok(value)
}

/// Each segment effort's name as one defanged line.
fn neutralize_segment_names(row: &mut Map<String, Value>) {
    let Some(Value::Array(efforts)) = row.get_mut(SEGMENT_EFFORTS_KEY) else {
        return;
    };
    for effort in efforts.iter_mut().filter_map(Value::as_object_mut) {
        if let Some(name) = effort.get("name").and_then(Value::as_str) {
            let name = display_line(name, SEGMENT_NAME_MAX_CHARS);
            effort.insert("name".to_owned(), Value::String(name));
        }
    }
}

/// The athlete's private note, fenced, or removed when the read is not the
/// athlete's own (an external client, a human coach); the gear name as one
/// defanged line.
fn fence_athlete_only(row: &mut Map<String, Value>, withhold: bool) {
    let note = row
        .get(PRIVATE_NOTE_KEY)
        .and_then(Value::as_str)
        .filter(|_| !withhold)
        .and_then(|n| fence_athlete_text(n, MAX_PRIVATE_NOTE_CHARS));
    match note {
        Some(fenced) => {
            row.insert(PRIVATE_NOTE_KEY.to_owned(), Value::String(fenced));
        }
        None => {
            row.remove(PRIVATE_NOTE_KEY);
        }
    }
    if let Some(Value::Object(gear)) = row.get_mut("gear") {
        if let Some(name) = gear.get("name").and_then(Value::as_str) {
            let name = display_line(name, MAX_GEAR_NAME_CHARS);
            gear.insert("name".to_owned(), Value::String(name));
        }
    }
}

/// Fence one serialized activity's description and comment thread, and
/// neutralize its name, in place.
fn fence_self_report(row: &mut Map<String, Value>) {
    if let Some(name) = row.get("name").and_then(Value::as_str) {
        let name = display_line(name, ACTIVITY_NAME_MAX_CHARS);
        row.insert("name".to_owned(), Value::String(name));
    }
    let description = row
        .get("description")
        .and_then(Value::as_str)
        .and_then(|d| fence_athlete_text(d, MAX_DESCRIPTION_CHARS));
    match description {
        Some(fenced) => {
            row.insert("description".to_owned(), Value::String(fenced));
        }
        None => {
            row.remove("description");
        }
    }

    let Some(Value::Array(comments)) = row.get_mut("comments") else {
        return;
    };
    let oldest_kept = comments.len().saturating_sub(MAX_COMMENTS);
    comments.drain(..oldest_kept);
    comments.retain_mut(|comment| {
        let Some(entry) = comment.as_object_mut() else {
            return false;
        };
        let Some(text) = entry
            .get("text")
            .and_then(Value::as_str)
            .and_then(|t| fence_athlete_text(t, MAX_COMMENT_CHARS))
        else {
            return false;
        };
        entry.insert("text".to_owned(), Value::String(text));
        if let Some(author) = entry.get("author").and_then(Value::as_str) {
            let name = display_line(author, MAX_AUTHOR_CHARS);
            entry.insert("author".to_owned(), Value::String(name));
        }
        true
    });
    if comments.is_empty() {
        row.remove("comments");
    }
}
