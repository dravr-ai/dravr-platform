// ABOUTME: A coach's read of an athlete's stored wellness, cut down to what their wellness grant names
// ABOUTME: Each stored record's metrics mapped onto GrantNamed; a metric no entry names, or a record left empty, is left out

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # What the wellness grant names
//!
//! An athlete grants their coach `coach_wellness_read` against a consent
//! that names what it shares: their sleep, HRV, resting heart rate, weight,
//! readiness and daily notes (`delegation.wellnessApps*`, five locales).
//! Their sources record more than that, and none of the rest was shared, so
//! a coach's read shows what [`GrantNamed`] lists and nothing else of their
//! health (Phil, 2026-11-06). The athlete's own read is unchanged.
//!
//! Each stored record maps its metrics onto the list in one place
//! ([`GrantedOnly`]): a metric no entry names is left out, and so is a
//! record left with none. A field added to one of these records upstream
//! stops the build until it is mapped here, so a new metric never reaches a
//! coach by default.
//!
//! The mapping runs on each stored row before the rows merge across sources
//! ([`readable_wellness`]): a day's primary is then picked among rows that
//! carry something named, so the merged record's id, source and time never
//! belong to a source that recorded only what the grant leaves out.

use dravr_barrage::Stream;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::{
    StoredDailyActivity, StoredHealthMetrics, StoredRecoveryMetrics, StoredSleepSession,
};
use pierre_services::stored_health::{self, RowProjection};
use pierre_tools_core::ToolResult;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::{wellness_data, GrantNamed};
use crate::context::scoped_read_subject;
use crate::read_subject::{platform_refusal, READ_SUBJECT_ERROR_CODE};

/// The `reason` of a refusal of a read of what the grant does not name.
const UNNAMED_REASON: &str = "wellness_not_named";

/// What the athlete's sources may record that the wellness grant does not
/// name, as a coach's read says it is left out, glucose aside
/// ([`not_named`]).
const NOT_NAMED_BUT_GLUCOSE: &str = "blood pressure, body composition, blood oxygen, breathing \
     rate, skin temperature, stress, daily activity totals and intraday heart rate";

/// What a coach's read says it leaves out: [`NOT_NAMED_BUT_GLUCOSE`], and
/// glucose too unless the athlete's health-records grant names it
/// (`health_records`).
fn not_named(health_records: bool) -> String {
    if health_records {
        NOT_NAMED_BUT_GLUCOSE.to_owned()
    } else {
        format!("glucose, {NOT_NAMED_BUT_GLUCOSE}")
    }
}

/// Whether the in-flight coach's read may keep the athlete's health records
/// (T2): their `coach_sensitive_t2_read` stands and has not lapsed. Their own
/// consent to AI use of those records is applied apart, by the tier gate.
pub(crate) fn health_records_named() -> bool {
    scoped_read_subject().is_some_and(|subject| {
        subject
            .access
            .consents
            .sensitive_t2_standing(Timestamp::now())
    })
}

/// `value`, a metric the grant names as `_entry`: kept on a coach's read.
///
/// The entry is read by the type checker alone: it ties each kept field to
/// [`GrantNamed`], so an entry taken off the list stops the build until the
/// fields it kept are left out here too.
const fn named<T>(_entry: GrantNamed, value: Option<T>) -> Option<T> {
    value
}

/// A stored wellness record a coach's read shows only the named part of.
pub(crate) trait GrantedOnly: Sized {
    /// The record with only the metrics [`GrantNamed`] lists, health records
    /// among them while `health_records` (the athlete's health-records grant
    /// stands); `None` when it carries none of them.
    fn granted_only(self, health_records: bool) -> Option<Self>;
}

impl GrantedOnly for StoredHealthMetrics {
    fn granted_only(self, health_records: bool) -> Option<Self> {
        let Self {
            id,
            user_id,
            data_source_id,
            date,
            weight_kg,
            // Body composition, blood pressure and the watch's VO2max
            // estimate: none is named. Glucose only under the health-records
            // grant.
            body_fat_pct: _,
            muscle_mass_kg: _,
            bmi: _,
            bone_mass_kg: _,
            water_pct: _,
            systolic_bp: _,
            diastolic_bp: _,
            blood_glucose,
            vo2_max: _,
            source_name,
            recorded_at,
        } = self;
        let weight_kg = named(GrantNamed::Weight, weight_kg);
        let blood_glucose = named(
            GrantNamed::HealthRecords,
            blood_glucose.filter(|_| health_records),
        );
        (weight_kg.is_some() || blood_glucose.is_some()).then_some(Self {
            id,
            user_id,
            data_source_id,
            date,
            weight_kg,
            body_fat_pct: None,
            muscle_mass_kg: None,
            bmi: None,
            bone_mass_kg: None,
            water_pct: None,
            systolic_bp: None,
            diastolic_bp: None,
            blood_glucose,
            vo2_max: None,
            source_name,
            recorded_at,
        })
    }
}

impl GrantedOnly for StoredRecoveryMetrics {
    fn granted_only(self, _health_records: bool) -> Option<Self> {
        let Self {
            id,
            user_id,
            data_source_id,
            date,
            recovery_score,
            readiness_score,
            hrv_ms,
            hrv_rmssd,
            resting_heart_rate,
            // The source's stress and energy scores, blood oxygen, breathing
            // rate, skin temperature and day strain: none is named.
            stress_score: _,
            body_battery: _,
            spo2: _,
            respiratory_rate: _,
            skin_temp_deviation: _,
            daily_strain: _,
            athlete_note,
            source_name,
            recorded_at,
        } = self;
        let kept = Self {
            id,
            user_id,
            data_source_id,
            date,
            recovery_score: named(GrantNamed::Readiness, recovery_score),
            readiness_score: named(GrantNamed::Readiness, readiness_score),
            hrv_ms: named(GrantNamed::Hrv, hrv_ms),
            hrv_rmssd: named(GrantNamed::Hrv, hrv_rmssd),
            resting_heart_rate: named(GrantNamed::RestingHeartRate, resting_heart_rate),
            stress_score: None,
            body_battery: None,
            spo2: None,
            respiratory_rate: None,
            skin_temp_deviation: None,
            daily_strain: None,
            athlete_note: named(GrantNamed::DailyNotes, athlete_note),
            source_name,
            recorded_at,
        };
        let carries_any = kept.recovery_score.is_some()
            || kept.readiness_score.is_some()
            || kept.daily_hrv().is_some()
            || kept.resting_heart_rate.is_some()
            || kept.athlete_note.is_some();
        carries_any.then_some(kept)
    }
}

impl GrantedOnly for StoredSleepSession {
    fn granted_only(self, _health_records: bool) -> Option<Self> {
        let Self {
            id,
            user_id,
            data_source_id,
            is_nap,
            start_datetime,
            end_datetime,
            total_sleep_seconds,
            deep_sleep_seconds,
            light_sleep_seconds,
            rem_sleep_seconds,
            awake_seconds,
            sleep_efficiency,
            // The night's average heart rate and blood oxygen: vitals, neither
            // named.
            avg_heart_rate: _,
            min_heart_rate,
            avg_hrv,
            sleep_score,
            avg_spo2: _,
            stages,
            source_name,
        } = self;
        // The sleep itself is named, so a night always stays.
        Some(Self {
            id,
            user_id,
            data_source_id,
            is_nap,
            start_datetime,
            end_datetime,
            total_sleep_seconds: named(GrantNamed::Sleep, total_sleep_seconds),
            deep_sleep_seconds: named(GrantNamed::Sleep, deep_sleep_seconds),
            light_sleep_seconds: named(GrantNamed::Sleep, light_sleep_seconds),
            rem_sleep_seconds: named(GrantNamed::Sleep, rem_sleep_seconds),
            awake_seconds: named(GrantNamed::Sleep, awake_seconds),
            sleep_efficiency: named(GrantNamed::Sleep, sleep_efficiency),
            avg_heart_rate: None,
            // The night's lowest heart rate is the resting rate it reads.
            min_heart_rate: named(GrantNamed::RestingHeartRate, min_heart_rate),
            avg_hrv: named(GrantNamed::Hrv, avg_hrv),
            sleep_score: named(GrantNamed::Sleep, sleep_score),
            avg_spo2: None,
            stages,
            source_name,
        })
    }
}

impl GrantedOnly for StoredDailyActivity {
    /// A day's steps, energy and intensity minutes: the grant names none of
    /// a day's activity totals.
    fn granted_only(self, _health_records: bool) -> Option<Self> {
        None
    }
}

/// What the in-flight read may show of each of the athlete's stored rows,
/// for the merge to run on: each row whole on a caller's own read; on a
/// coach's read, each with only what the grant names ([`GrantNamed`]), and
/// their health records only while that grant of its own stands
/// ([`health_records_named`]), a row left with none of it dropped before it
/// can stand for its day.
pub(crate) fn readable_wellness<T: GrantedOnly>() -> RowProjection<T> {
    if scoped_read_subject().is_none() {
        stored_health::as_stored
    } else if health_records_named() {
        |row: T| row.granted_only(true)
    } else {
        |row: T| row.granted_only(false)
    }
}

/// A confirmed agent record's fields, as the in-flight read may show them
/// beside a tool's result.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReadableAgentRow {
    /// The row's fields this read shows.
    pub(crate) row: Value,
    /// Whether the row is the athlete's wellness, so a coach's read of it
    /// goes on their record (carnet#1445).
    pub(crate) wellness: bool,
}

/// A barrage field of an agent record's row, beside the field of the stored
/// record its stream's native reader returns that holds the same measure
/// (or, with no field of its own there, the closest one of the same entry):
/// the [`GrantedOnly`] cut of that stored field decides the barrage one.
type Correspondence = &'static [(&'static str, &'static str)];

/// owl's `sleep.summary` against [`StoredSleepSession`]. Its breathing rate
/// and skin temperature have no stored field, so no coach's read keeps them.
/// Its `score` is paired with nothing: it carries a score of any `scheme`
/// (a stress score as much as a sleep one), as `recovery.daily.summary`'s
/// `scores` do ([`NO_FIELDS`]), so no coach's read keeps it.
const SLEEP_FIELDS: Correspondence = &[
    ("total_sleep_s", "total_sleep_seconds"),
    ("time_in_bed_s", "total_sleep_seconds"),
    ("deep_s", "deep_sleep_seconds"),
    ("light_s", "light_sleep_seconds"),
    ("rem_s", "rem_sleep_seconds"),
    ("awake_s", "awake_seconds"),
    ("latency_s", "awake_seconds"),
    ("awakenings", "awake_seconds"),
    ("efficiency_pct", "sleep_efficiency"),
    ("avg_hr", "avg_heart_rate"),
    ("lowest_hr", "min_heart_rate"),
    ("avg_hrv_ms", "avg_hrv"),
    ("avg_spo2_pct", "avg_spo2"),
];

/// What dates a `sleep.summary` row and qualifies its measures.
const SLEEP_FRAME: &[&str] = &[
    "effective_at",
    "effective_end",
    "local_date",
    "is_nap",
    "hrv_method",
    "stages_available",
];

/// owl's `cardio.daily.summary` against [`StoredRecoveryMetrics`]. Its
/// day's average, lowest and highest heart rate have no stored field, so no
/// coach's read keeps them.
const CARDIO_DAILY_FIELDS: Correspondence = &[
    ("resting_hr", "resting_heart_rate"),
    ("hrv_rmssd_ms", "hrv_rmssd"),
    ("hrv_sdnn_ms", "hrv_ms"),
    ("resp_rate", "respiratory_rate"),
    ("spo2_pct", "spo2"),
    ("skin_temp_delta_c", "skin_temp_deviation"),
];

/// What dates a `cardio.daily.summary` row and qualifies its measures.
const CARDIO_DAILY_FRAME: &[&str] = &["local_date", "hrv_window", "selected_from"];

/// What dates a daily row.
const DAILY_FRAME: &[&str] = &["local_date", "selected_from"];

/// owl's `body.summary` against [`StoredHealthMetrics`].
const BODY_FIELDS: Correspondence = &[
    ("weight_kg", "weight_kg"),
    ("bmi", "bmi"),
    ("body_fat_pct", "body_fat_pct"),
];

/// What dates a `body.summary` row.
const BODY_FRAME: &[&str] = &["effective_at"];

/// No field paired: owl's `activity.daily.summary` against
/// [`StoredDailyActivity`], whose day's activity totals no coach's read
/// keeps, and its `recovery.daily.summary` against
/// [`StoredRecoveryMetrics`]: its self-reported soreness, fatigue and injury
/// have no stored field, and its `scores` list carries any scheme's score
/// (a stress or strain score as much as a readiness one), so no coach's read
/// keeps a record of it.
const NO_FIELDS: Correspondence = &[];

/// The fields of `row`, a confirmed agent record of `stream`, the in-flight
/// read may show; `None` when it shows none of the record.
///
/// The caller's own read shows the row whole. A coach's read shows their
/// training and physiology streams whole (the sharing grant reads them), and
/// the health records whole past the tier gate, as `get_health_records`
/// reads them: that gate (`CoachReach::admits`, applied to each record
/// before it gets here) holds their vital signs, which the wellness grant
/// does not name, to the health-records grant as it holds T2. Their
/// wellness it cuts as their stored wellness is cut, by
/// [`readable_wellness`] on the stored record each stream's native reader
/// returns: a row is left out with the athlete's wellness withheld from
/// the coach, or with nothing [`GrantNamed`] lists; otherwise it keeps the
/// fields whose stored counterpart the cut keeps, with what dates it. A
/// field with no counterpart is left out, so a measure barrage adds never
/// reaches a coach by default. The athlete's intraday heart rate is never
/// named, so a coach's read shows none of `cardio.raw`.
pub(crate) fn readable_agent_row(stream: Stream, row: Value) -> Option<ReadableAgentRow> {
    let Some(subject) = scoped_read_subject() else {
        return Some(ReadableAgentRow {
            row,
            wellness: false,
        });
    };
    let now = Timestamp::now();
    let cut = match stream {
        Stream::Workout
        | Stream::WorkoutRaw
        | Stream::WorkoutRoute
        | Stream::TrainingLoad
        | Stream::Fitness
        | Stream::Profile
        | Stream::Labs
        | Stream::ClinicalRaw
        | Stream::Vitals
        | Stream::Reports
        | Stream::Medications
        | Stream::Conditions
        | Stream::Allergies
        | Stream::Immunizations
        | Stream::Procedures
        | Stream::RestrictedNotes
        | Stream::RestrictedClinical
        | Stream::RestrictedSelfReport => {
            return Some(ReadableAgentRow {
                row,
                wellness: false,
            })
        }
        _ if subject.wellness_withheld().is_some() => return None,
        Stream::Sleep => cut_row(
            readable_wellness::<StoredSleepSession>(),
            blank_night(now),
            (SLEEP_FIELDS, SLEEP_FRAME),
            row,
        ),
        Stream::CardioDaily => cut_row(
            readable_wellness::<StoredRecoveryMetrics>(),
            blank_recovery(now),
            (CARDIO_DAILY_FIELDS, CARDIO_DAILY_FRAME),
            row,
        ),
        Stream::RecoveryDaily => cut_row(
            readable_wellness::<StoredRecoveryMetrics>(),
            blank_recovery(now),
            (NO_FIELDS, DAILY_FRAME),
            row,
        ),
        Stream::Body => cut_row(
            readable_wellness::<StoredHealthMetrics>(),
            blank_body(now),
            (BODY_FIELDS, BODY_FRAME),
            row,
        ),
        Stream::ActivityDaily => cut_row(
            readable_wellness::<StoredDailyActivity>(),
            blank_activity(now),
            (NO_FIELDS, DAILY_FRAME),
            row,
        ),
        // `cardio.raw`, the athlete's intraday heart rate, and any stream
        // barrage adds: none is named.
        _ => return None,
    };
    cut.map(|row| ReadableAgentRow {
        row,
        wellness: true,
    })
}

/// A stored night carrying no measure, at `now`.
fn blank_night(now: Timestamp) -> StoredSleepSession {
    StoredSleepSession {
        id: String::new(),
        user_id: String::new(),
        data_source_id: String::new(),
        is_nap: false,
        start_datetime: now,
        end_datetime: now,
        total_sleep_seconds: None,
        deep_sleep_seconds: None,
        light_sleep_seconds: None,
        rem_sleep_seconds: None,
        awake_seconds: None,
        sleep_efficiency: None,
        avg_heart_rate: None,
        min_heart_rate: None,
        avg_hrv: None,
        sleep_score: None,
        avg_spo2: None,
        stages: Vec::new(),
        source_name: String::new(),
    }
}

/// A stored recovery day carrying no measure, dated `now`.
fn blank_recovery(now: Timestamp) -> StoredRecoveryMetrics {
    StoredRecoveryMetrics {
        id: String::new(),
        user_id: String::new(),
        data_source_id: String::new(),
        date: now.utc_date(),
        recovery_score: None,
        readiness_score: None,
        hrv_ms: None,
        hrv_rmssd: None,
        resting_heart_rate: None,
        stress_score: None,
        body_battery: None,
        spo2: None,
        respiratory_rate: None,
        skin_temp_deviation: None,
        daily_strain: None,
        athlete_note: None,
        source_name: String::new(),
        recorded_at: now,
    }
}

/// A stored body day carrying no measure, dated `now`.
fn blank_body(now: Timestamp) -> StoredHealthMetrics {
    StoredHealthMetrics {
        id: String::new(),
        user_id: String::new(),
        data_source_id: String::new(),
        date: now.utc_date(),
        weight_kg: None,
        body_fat_pct: None,
        muscle_mass_kg: None,
        bmi: None,
        bone_mass_kg: None,
        water_pct: None,
        systolic_bp: None,
        diastolic_bp: None,
        blood_glucose: None,
        vo2_max: None,
        source_name: String::new(),
        recorded_at: now,
    }
}

/// A stored day of activity totals carrying no measure, dated `now`.
fn blank_activity(now: Timestamp) -> StoredDailyActivity {
    StoredDailyActivity {
        id: String::new(),
        user_id: String::new(),
        data_source_id: String::new(),
        date: now.utc_date(),
        steps: None,
        active_kcal: None,
        total_kcal: None,
        intensity_minutes: None,
        source_name: String::new(),
        recorded_at: now,
    }
}

/// `row` cut by `project` through `blank`, the stored record its stream's
/// native reader returns, carrying no measure: each field `fields` pairs
/// with a stored one marks that one present, `project` cuts the record, and
/// the row keeps what the cut kept, with its `frame` (what dates it). `None`
/// when the cut leaves the record out, or the row is no object or cannot be
/// carried (left out, never shown uncut).
fn cut_row<T: Serialize + DeserializeOwned>(
    project: RowProjection<T>,
    blank: T,
    (fields, frame): (Correspondence, &[&str]),
    row: Value,
) -> Option<Value> {
    let Value::Object(row) = row else {
        return None;
    };
    let mut carrier = serde_json::to_value(blank).ok()?;
    for (field, stored) in fields {
        if row.get(*field).is_some_and(|value| !value.is_null()) {
            carrier[*stored] = json!(0);
        }
    }
    let kept = serde_json::to_value(project(serde_json::from_value(carrier).ok()?)?).ok()?;
    let shown: Map<String, Value> = row
        .into_iter()
        .filter(|(field, _)| {
            frame.contains(&field.as_str())
                || fields
                    .iter()
                    .any(|(named, stored)| *named == field.as_str() && !kept[*stored].is_null())
        })
        .collect();
    Some(Value::Object(shown))
}

/// What a coach's read of `athlete`'s stored wellness says of the rest of
/// their health: what the grant names, and that nothing else is read here,
/// never whether anything else exists.
fn not_named_note(athlete: &str, health_records: bool) -> String {
    let shared = if health_records {
        format!("{} and their health records", wellness_data())
    } else {
        wellness_data()
    };
    format!(
        "{athlete} shares their {shared} with you, and nothing else of their health: their {} \
         are not read here, whether or not their sources record them. Say so rather than \
         estimating them.",
        not_named(health_records)
    )
}

/// What the in-flight read says of the athlete's health the grant does not
/// name: the note on a coach's read, `None` on the caller's own.
pub(crate) fn unnamed_wellness_note() -> Option<String> {
    scoped_read_subject().map(|subject| {
        platform_refusal::note_or(not_named_note(
            &subject.access.display_name,
            health_records_named(),
        ))
    })
}

/// The refusal, on a coach's read, of `tool_name` asked for `asked` (an
/// argument and its value, as the call sent them), which reads `what`, a
/// part of the athlete's health the grant does not name; `instead` says what
/// to ask for. In the shape of every read-subject refusal, as a tool body
/// answers it. `None` on the caller's own read.
pub(crate) fn unnamed_refusal(
    tool_name: &str,
    asked: &str,
    what: &str,
    instead: &str,
) -> Option<ToolResult> {
    let subject = scoped_read_subject()?;
    let note = not_named_note(&subject.access.display_name, health_records_named());
    Some(ToolResult::error(json!({
        "error_code": READ_SUBJECT_ERROR_CODE,
        "reason": UNNAMED_REASON,
        "error": format!("'{tool_name}' with {asked} reads the athlete's {what}. {note} {instead}"),
    })))
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::CivilDate;

    use super::*;

    #[test]
    fn the_note_names_what_is_shared_and_never_that_anything_is_missing() {
        let note = not_named_note("Mira", false).to_lowercase();
        assert!(
            note.starts_with("mira shares their sleep, hrv")
                && note.contains("blood pressure")
                && note.contains("daily activity totals"),
            "bug: the note says what the grant names and what it does not: {note}"
        );
        for missing in ["no data", "not saved", "missing", "none was"] {
            assert!(
                !note.contains(missing),
                "bug: what is not shared never reads as absent ({missing}): {note}"
            );
        }
    }

    fn body() -> StoredHealthMetrics {
        StoredHealthMetrics {
            id: "day".to_owned(),
            user_id: "athlete".to_owned(),
            data_source_id: "ds".to_owned(),
            date: CivilDate::from_ymd(2026, 11, 6).unwrap(),
            weight_kg: Some(61.5),
            body_fat_pct: Some(17.0),
            muscle_mass_kg: Some(48.0),
            bmi: Some(21.1),
            bone_mass_kg: Some(2.6),
            water_pct: Some(58.0),
            systolic_bp: Some(118),
            diastolic_bp: Some(76),
            blood_glucose: Some(92.0),
            vo2_max: Some(55.0),
            source_name: "withings".to_owned(),
            recorded_at: Timestamp::now(),
        }
    }

    #[test]
    fn a_body_day_keeps_its_weight_alone() {
        let kept = body().granted_only(false).unwrap();
        let shown = serde_json::to_value(&kept).unwrap();
        assert_eq!(shown["weight_kg"], 61.5, "weight is named: {shown}");
        for unnamed in [
            "body_fat_pct",
            "muscle_mass_kg",
            "bmi",
            "bone_mass_kg",
            "water_pct",
            "systolic_bp",
            "diastolic_bp",
            "blood_glucose",
            "vo2_max",
        ] {
            assert!(
                shown[unnamed].is_null(),
                "bug: {unnamed} is not named: {shown}"
            );
        }
        let no_weight = StoredHealthMetrics {
            weight_kg: None,
            ..body()
        };
        assert!(
            no_weight.granted_only(false).is_none(),
            "bug: a day with only unnamed metrics is left out, not shown empty"
        );
    }

    #[test]
    fn the_health_records_grant_keeps_glucose_and_no_other_unnamed_metric() {
        let kept = body().granted_only(true).unwrap();
        assert_eq!(
            (kept.blood_glucose, kept.weight_kg),
            (Some(92.0), Some(61.5)),
            "bug: the health-records grant keeps glucose beside the named weight"
        );
        assert_eq!(
            (kept.systolic_bp, kept.body_fat_pct, kept.vo2_max),
            (None, None, None),
            "bug: the health-records grant names glucose alone among the body metrics"
        );
        let glucose_only = StoredHealthMetrics {
            weight_kg: None,
            ..body()
        };
        assert!(
            glucose_only.clone().granted_only(true).is_some(),
            "a day with only glucose stands under the health-records grant"
        );
        assert!(
            glucose_only.granted_only(false).is_none(),
            "bug: without the grant a glucose-only day is left out"
        );

        let with_records = not_named_note("Mira", true).to_lowercase();
        assert!(
            with_records.contains("and their health records") && !with_records.contains("glucose"),
            "bug: under the grant glucose is shared, not listed as left out: {with_records}"
        );
        assert!(
            not_named_note("Mira", false).contains("glucose"),
            "without the grant glucose is left out"
        );
    }

    #[test]
    fn a_recovery_day_keeps_readiness_hrv_resting_rate_and_the_note() {
        let day = StoredRecoveryMetrics {
            id: "day".to_owned(),
            user_id: "athlete".to_owned(),
            data_source_id: "ds".to_owned(),
            date: CivilDate::from_ymd(2026, 11, 6).unwrap(),
            recovery_score: Some(71),
            readiness_score: Some(68),
            hrv_ms: None,
            hrv_rmssd: Some(68.4),
            resting_heart_rate: Some(46),
            stress_score: Some(22),
            body_battery: Some(80),
            spo2: Some(97.0),
            respiratory_rate: Some(14.5),
            skin_temp_deviation: Some(0.3),
            daily_strain: Some(12.0),
            athlete_note: Some("legs heavy".to_owned()),
            source_name: "garmin".to_owned(),
            recorded_at: Timestamp::now(),
        };
        let shown = serde_json::to_value(day.clone().granted_only(false).unwrap()).unwrap();
        for named in [
            "recovery_score",
            "readiness_score",
            "hrv_rmssd",
            "resting_heart_rate",
            "athlete_note",
        ] {
            assert!(!shown[named].is_null(), "bug: {named} is named: {shown}");
        }
        for unnamed in [
            "stress_score",
            "body_battery",
            "spo2",
            "respiratory_rate",
            "skin_temp_deviation",
            "daily_strain",
        ] {
            assert!(
                shown[unnamed].is_null(),
                "bug: {unnamed} is not named: {shown}"
            );
        }
        let unnamed_only = StoredRecoveryMetrics {
            recovery_score: None,
            readiness_score: None,
            hrv_rmssd: None,
            resting_heart_rate: None,
            athlete_note: None,
            ..day
        };
        assert!(
            unnamed_only.granted_only(false).is_none(),
            "bug: a day with only unnamed metrics is left out"
        );
    }

    #[test]
    fn a_night_keeps_its_sleep_hrv_and_lowest_heart_rate() {
        let night = StoredSleepSession {
            id: "night".to_owned(),
            user_id: "athlete".to_owned(),
            data_source_id: "ds".to_owned(),
            is_nap: false,
            start_datetime: Timestamp::now(),
            end_datetime: Timestamp::now(),
            total_sleep_seconds: Some(25_200),
            deep_sleep_seconds: Some(5_400),
            light_sleep_seconds: Some(12_600),
            rem_sleep_seconds: Some(7_200),
            awake_seconds: Some(900),
            sleep_efficiency: Some(93.0),
            avg_heart_rate: Some(52.5),
            min_heart_rate: Some(46),
            avg_hrv: Some(71.0),
            sleep_score: Some(84),
            avg_spo2: Some(96.0),
            stages: Vec::new(),
            source_name: "garmin".to_owned(),
        };
        let shown = serde_json::to_value(night.granted_only(false).unwrap()).unwrap();
        assert_eq!(shown["total_sleep_seconds"], 25_200, "{shown}");
        assert_eq!(shown["min_heart_rate"], 46, "{shown}");
        assert_eq!(shown["avg_hrv"], 71.0, "{shown}");
        assert!(
            shown["avg_heart_rate"].is_null() && shown["avg_spo2"].is_null(),
            "bug: the night's average heart rate and blood oxygen are not named: {shown}"
        );
    }

    #[test]
    fn a_day_of_activity_totals_is_never_named() {
        let day = StoredDailyActivity {
            id: "day".to_owned(),
            user_id: "athlete".to_owned(),
            data_source_id: "ds".to_owned(),
            date: CivilDate::from_ymd(2026, 11, 6).unwrap(),
            steps: Some(12_000),
            active_kcal: Some(640.0),
            total_kcal: Some(2_300.0),
            intensity_minutes: Some(55),
            source_name: "garmin".to_owned(),
            recorded_at: Timestamp::now(),
        };
        assert!(
            day.granted_only(false).is_none(),
            "bug: steps are not named"
        );
    }

    #[test]
    fn a_callers_own_read_keeps_each_row_whole() {
        let kept = readable_wellness::<StoredHealthMetrics>()(body()).unwrap();
        assert_eq!(
            (kept.body_fat_pct, kept.systolic_bp, kept.weight_kg),
            (Some(17.0), Some(118), Some(61.5)),
            "bug: outside a coach's read no row is cut down before the merge"
        );
    }

    /// `row` of a stream paired as `fields`, framed by `frame`, cut as a
    /// coach's read without the health-records grant cuts `blank`.
    fn coach_cut<T: GrantedOnly + Serialize + DeserializeOwned>(
        blank: T,
        shape: (Correspondence, &[&str]),
        row: Value,
    ) -> Option<Value> {
        cut_row(|record: T| record.granted_only(false), blank, shape, row)
    }

    #[test]
    fn an_agent_night_keeps_its_sleep_and_loses_its_vitals_on_a_coachs_read() {
        let row = json!({
            "effective_at": "2026-11-20T23:00:00Z",
            "effective_end": "2026-11-21T07:00:00Z",
            "local_date": "2026-11-21",
            "total_sleep_s": 27_000,
            "latency_s": 600,
            "lowest_hr": 44,
            "avg_hrv_ms": 71.5,
            "avg_hr": 51,
            "avg_spo2_pct": 96.5,
            "avg_resp_rate": 14.5,
            "skin_temp_delta_c": 0.4,
        });
        let shown = coach_cut(
            blank_night(Timestamp::now()),
            (SLEEP_FIELDS, SLEEP_FRAME),
            row,
        )
        .expect("bug: the sleep itself is named, so a night always stays");
        for kept in [
            "local_date",
            "effective_at",
            "total_sleep_s",
            "latency_s",
            "lowest_hr",
            "avg_hrv_ms",
        ] {
            assert!(!shown[kept].is_null(), "bug: {kept} is named: {shown}");
        }
        for cut in [
            "avg_hr",
            "avg_spo2_pct",
            "avg_resp_rate",
            "skin_temp_delta_c",
        ] {
            assert!(shown.get(cut).is_none(), "bug: {cut} is not named: {shown}");
        }
    }

    #[test]
    fn an_agent_nights_score_of_any_scheme_never_reaches_a_coachs_read() {
        let shown = coach_cut(
            blank_night(Timestamp::now()),
            (SLEEP_FIELDS, SLEEP_FRAME),
            json!({
                "local_date": "2026-11-21",
                "total_sleep_s": 27_000,
                "score": { "value": 22, "scheme": "garmin.stress" },
            }),
        )
        .expect("bug: the sleep itself is named, so a night always stays");
        assert_eq!(
            shown,
            json!({ "local_date": "2026-11-21", "total_sleep_s": 27_000 }),
            "bug: a score's free scheme says nothing of what it scores, so it is not named"
        );
    }

    #[test]
    fn an_agent_body_row_keeps_its_weight_alone_on_a_coachs_read() {
        let shown = coach_cut(
            blank_body(Timestamp::now()),
            (BODY_FIELDS, BODY_FRAME),
            json!({ "effective_at": "2026-11-20T07:00:00Z", "weight_kg": 61.5, "bmi": 21.1, "body_fat_pct": 17.0 }),
        )
        .expect("bug: the weigh-in is named");
        assert_eq!(
            shown,
            json!({ "effective_at": "2026-11-20T07:00:00Z", "weight_kg": 61.5 }),
            "bug: body composition is not named"
        );
        assert!(
            coach_cut(
                blank_body(Timestamp::now()),
                (BODY_FIELDS, BODY_FRAME),
                json!({ "effective_at": "2026-11-20T07:00:00Z", "body_fat_pct": 17.0 }),
            )
            .is_none(),
            "bug: a row with only unnamed measures is left out, not shown empty"
        );
    }

    #[test]
    fn an_agent_cardio_day_keeps_hrv_and_resting_rate_alone_on_a_coachs_read() {
        let shown = coach_cut(
            blank_recovery(Timestamp::now()),
            (CARDIO_DAILY_FIELDS, CARDIO_DAILY_FRAME),
            json!({
                "local_date": "2026-11-20",
                "resting_hr": 46,
                "hrv_rmssd_ms": 68.5,
                "hrv_window": "night",
                "avg_hr": 61,
                "max_hr": 171,
                "spo2_pct": 97.0,
                "resp_rate": 14.5,
                "skin_temp_delta_c": 0.3,
            }),
        )
        .expect("bug: HRV and resting heart rate are named");
        assert_eq!(
            shown,
            json!({
                "local_date": "2026-11-20",
                "resting_hr": 46,
                "hrv_rmssd_ms": 68.5,
                "hrv_window": "night",
            }),
            "bug: blood oxygen, breathing rate, skin temperature and the day's heart rate are \
             not named"
        );
    }

    #[test]
    fn an_agent_recovery_day_never_reaches_a_coachs_read() {
        let row = json!({
            "local_date": "2026-11-20",
            "scores": [{ "scheme": "garmin.stress", "value": 22 }],
            "soreness": 2,
            "fatigue": 3,
        });
        assert!(
            coach_cut(
                blank_recovery(Timestamp::now()),
                (NO_FIELDS, DAILY_FRAME),
                row
            )
            .is_none(),
            "bug: a score of any scheme and a self-report are not named"
        );
    }

    #[test]
    fn a_callers_own_read_keeps_an_agent_row_whole() {
        let row = json!({ "local_date": "2026-11-20", "spo2_pct": 97.0 });
        assert_eq!(
            readable_agent_row(Stream::CardioDaily, row.clone()),
            Some(ReadableAgentRow {
                row,
                wellness: false
            }),
            "bug: outside a coach's read an agent row is never cut"
        );
    }

    #[test]
    fn a_callers_own_read_gets_no_note() {
        assert!(
            unnamed_wellness_note().is_none(),
            "bug: outside a coach's read nothing is said to be left out"
        );
    }
}
