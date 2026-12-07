// ABOUTME: A coach's read of a coached athlete's stored wellness carries only what their grant names
// ABOUTME: Sleep, HRV, resting heart rate, weight, readiness and daily notes; the athlete's own read is whole

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#1387 Phase 3, decision Q5 (Phil, 2026-11-06): the wellness consent
//! names the athlete's sleep, HRV, resting heart rate, weight, readiness and
//! daily notes, and a coach's read under it returns only those — in the
//! coach's thread and with `athlete=` over MCP alike. The athlete's sources
//! record more (blood pressure, glucose, body composition, the day's activity
//! totals, intraday heart rate...), which stays on the athlete's own read.
//!
//! The suite reuses the wellness suite's world (Phase 1's fixture with each
//! person's week of wellness) and files the athlete's unnamed health beside it.
//!
//! Each stored row is cut down before the sources merge, so a source that
//! recorded only unnamed metrics never stands for a coach's day: the merged
//! record carries the id, source and time of a source that recorded
//! something named.

use std::slice;

use dravr_barrage::Stream;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::constants::oauth::providers::SENSITIVE_T2;
use pierre_core::constants::oauth::INTERVALS_ICU;
use pierre_core::constants::oauth_providers::NoticeKind;
use pierre_core::models::carried_read::CLASS_WELLNESS;
use pierre_core::models::{
    DataSource, DeviceType, StoredDailyActivity, StoredHealthMetrics, StoredRecoveryMetrics,
    StoredSleepSession,
};
use pierre_database::repositories::{
    AgentRecordWrite, AgentReviewState, ClinicalRecordWrite, CoachReadClass, RecordFiling,
    WellnessWriteMode,
};
use pierre_providers::ai_scope;
use pierre_services::provider_notice::grant_consent;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::coach_athlete_reads_test::{mentions, ok, refused_reason, Fixture, UPLOAD};
use crate::coach_athlete_wellness_reads_test::{naming_mira, world, NIGHTS};
use crate::helpers::garmin_consent::give_garmin_ai_consent;
use crate::tier_consent_test::{allow_memory_to_ai, coach_flag};

/// What the coach's read says the grant covers.
const GRANT_NAMES: &str = "Mira Subject shares their sleep, HRV, resting heart rate, weight, \
     readiness and daily notes with you, and nothing else of their health";

/// The weigh-in Garmin filed three days ago, beside Intervals.icu's blood
/// pressure and glucose for the same day.
const GARMIN_WEIGHT: f64 = 60.75;

/// The athlete's health beyond what their grant names, from Intervals.icu:
/// yesterday's full body reading and recovery vitals, a day with only their
/// blood pressure, today's activity totals, and a night with its blood oxygen;
/// today, from Garmin, a blood pressure reading beside their weigh-in; and
/// three days ago a Garmin weigh-in, the day's primary, with Intervals.icu's
/// blood pressure and glucose merged into it.
async fn file_unnamed_health(f: &Fixture) {
    let repos = f.repos();
    let athlete = f.athlete;
    let data_source = |provider: &str| DataSource {
        id: String::new(),
        user_id: athlete.id.to_string(),
        provider: provider.to_owned(),
        device_model: None,
        software_version: None,
        source: None,
        device_type: DeviceType::Band,
        original_source_name: None,
    };
    let icu = repos
        .data_sources
        .upsert_data_source(&athlete.tenant, &data_source(INTERVALS_ICU))
        .await
        .unwrap();
    let garmin = repos
        .data_sources
        .upsert_data_source(&athlete.tenant, &data_source("garmin"))
        .await
        .unwrap();
    let now = Timestamp::now();
    let today = now.utc_date();
    let body = |source: &str, source_name: &str, days_ago: i64| StoredHealthMetrics {
        id: String::new(),
        user_id: athlete.id.to_string(),
        data_source_id: source.to_owned(),
        date: today - Elapsed::days(days_ago),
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
        source_name: source_name.to_owned(),
        recorded_at: now,
    };
    for day in [
        StoredHealthMetrics {
            weight_kg: Some(61.25),
            body_fat_pct: Some(17.4),
            muscle_mass_kg: Some(48.1),
            bmi: Some(21.3),
            bone_mass_kg: Some(2.6),
            water_pct: Some(58.2),
            systolic_bp: Some(118),
            diastolic_bp: Some(76),
            blood_glucose: Some(92.5),
            vo2_max: Some(54.5),
            ..body(&icu, INTERVALS_ICU, 1)
        },
        StoredHealthMetrics {
            systolic_bp: Some(121),
            diastolic_bp: Some(79),
            ..body(&icu, INTERVALS_ICU, 2)
        },
        StoredHealthMetrics {
            systolic_bp: Some(131),
            diastolic_bp: Some(84),
            body_fat_pct: Some(17.9),
            ..body(&garmin, "garmin", 0)
        },
        StoredHealthMetrics {
            weight_kg: Some(GARMIN_WEIGHT),
            ..body(&garmin, "garmin", 3)
        },
        StoredHealthMetrics {
            systolic_bp: Some(124),
            diastolic_bp: Some(81),
            blood_glucose: Some(95.5),
            ..body(&icu, INTERVALS_ICU, 3)
        },
    ] {
        repos
            .health_snapshots
            .upsert_health_snapshot(&athlete.tenant, &day, WellnessWriteMode::FullDay, now)
            .await
            .unwrap();
    }
    repos
        .daily_activity
        .upsert_daily_activity(
            &athlete.tenant,
            &StoredDailyActivity {
                id: String::new(),
                user_id: athlete.id.to_string(),
                data_source_id: icu.clone(),
                date: today,
                steps: Some(12_345),
                active_kcal: Some(640.5),
                total_kcal: Some(2_301.5),
                intensity_minutes: Some(55),
                source_name: INTERVALS_ICU.to_owned(),
                recorded_at: now,
            },
            WellnessWriteMode::FullDay,
            now,
        )
        .await
        .unwrap();
    repos
        .recovery
        .upsert_recovery_metrics(
            &athlete.tenant,
            &StoredRecoveryMetrics {
                id: format!("icu-day-{}", Uuid::new_v4()),
                user_id: athlete.id.to_string(),
                data_source_id: icu.clone(),
                date: today - Elapsed::days(1),
                recovery_score: None,
                readiness_score: Some(68),
                hrv_ms: None,
                hrv_rmssd: Some(64.5),
                resting_heart_rate: Some(47),
                stress_score: Some(22),
                body_battery: Some(81),
                spo2: Some(97.5),
                respiratory_rate: Some(14.5),
                skin_temp_deviation: Some(0.3),
                daily_strain: Some(12.5),
                athlete_note: Some("legs heavy after the long run".to_owned()),
                source_name: INTERVALS_ICU.to_owned(),
                recorded_at: now,
            },
            WellnessWriteMode::FullDay,
            now,
        )
        .await
        .unwrap();
    let woke = now - Elapsed::days(NIGHTS) - Elapsed::minutes(5);
    repos
        .sleep
        .upsert_sleep_session(
            &athlete.tenant,
            &StoredSleepSession {
                id: format!("icu-sleep-{}", Uuid::new_v4()),
                user_id: athlete.id.to_string(),
                data_source_id: icu,
                is_nap: false,
                start_datetime: woke - Elapsed::hours(7),
                end_datetime: woke,
                total_sleep_seconds: Some(25_100),
                deep_sleep_seconds: Some(5_400),
                light_sleep_seconds: None,
                rem_sleep_seconds: None,
                awake_seconds: None,
                sleep_efficiency: Some(93.5),
                avg_heart_rate: Some(52.5),
                min_heart_rate: Some(45),
                avg_hrv: Some(70.5),
                sleep_score: None,
                avg_spo2: Some(96.5),
                stages: Vec::new(),
                source_name: INTERVALS_ICU.to_owned(),
            },
            now,
        )
        .await
        .unwrap();
}

/// The athlete allows their health records' AI use (`sensitive_t2`).
async fn allow_health_records(f: &Fixture) {
    grant_consent(
        f.repos(),
        f.athlete.tenant.as_uuid(),
        f.athlete.id,
        SENSITIVE_T2,
        NoticeKind::AiConsent,
        "Health records",
    )
    .await
    .unwrap();
}

/// The rows of `payload[key]`.
fn rows<'payload>(payload: &'payload Value, key: &str) -> &'payload Vec<Value> {
    payload[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} in {payload}"))
}

/// The row of `payload[key]` whose `date` (or night) is `days_ago` days back.
fn row_on<'payload>(payload: &'payload Value, key: &str, days_ago: i64) -> &'payload Value {
    let date = (Timestamp::now().utc_date() - Elapsed::days(days_ago)).to_string();
    rows(payload, key)
        .iter()
        .find(|row| row["date"] == date.as_str())
        .unwrap_or_else(|| panic!("{key} on {date} in {payload}"))
}

/// Whether every row of `payload[key]` leaves each of `unnamed` out, its
/// `filled` included.
fn leaves_out(payload: &Value, key: &str, unnamed: &[&str]) -> bool {
    rows(payload, key).iter().all(|row| {
        unnamed.iter().all(|field| row[*field].is_null())
            && row["filled"].as_array().is_none_or(|filled| {
                filled
                    .iter()
                    .all(|metric| !unnamed.iter().any(|field| metric["metric"] == *field))
            })
    })
}

const UNNAMED_BODY: [&str; 9] = [
    "body_fat_pct",
    "muscle_mass_kg",
    "bmi",
    "bone_mass_kg",
    "water_pct",
    "systolic_bp",
    "diastolic_bp",
    "blood_glucose",
    "vo2_max",
];

const UNNAMED_RECOVERY: [&str; 6] = [
    "stress_score",
    "body_battery",
    "spo2",
    "respiratory_rate",
    "skin_temp_deviation",
    "daily_strain",
];

#[tokio::test]
async fn a_coachs_health_snapshot_read_carries_what_the_consent_names_and_the_athletes_own_carries_all(
) {
    let f = world().await;
    file_unnamed_health(&f).await;
    f.share_wellness(true).await;
    // Garmin's weigh-in reaches a model only under the athlete's Garmin AI
    // consent (carnet#1157); the coach reads under the athlete's consents.
    give_garmin_ai_consent(f.repos(), f.athlete.id, f.athlete.tenant).await;

    let thread = ok(
        f.in_thread("get_health_snapshots", json!({})).await,
        "snapshots in the thread",
    );
    let over_mcp = ok(
        f.call(
            &f.mcp_executor(),
            f.coach,
            "get_health_snapshots",
            naming_mira(json!({})),
        )
        .await,
        "snapshots over MCP",
    );
    for (label, coachs) in [("thread", &thread), ("mcp", &over_mcp)] {
        assert!(
            leaves_out(coachs, "snapshots", &UNNAMED_BODY),
            "bug ({label}): a coach's read carries no body composition, blood pressure, glucose \
             or VO2max estimate: {coachs}"
        );
        assert!(
            rows(coachs, "snapshots")
                .iter()
                .all(|day| day["weight_kg"].is_number()),
            "bug ({label}): a day with nothing named, the blood-pressure-only day, is left out: \
             {coachs}"
        );
        assert_eq!(
            row_on(coachs, "snapshots", 1)["weight_kg"],
            61.25,
            "({label}) the weigh-in is named: {coachs}"
        );
        assert!(
            rows(coachs, "daily_activity").is_empty(),
            "bug ({label}): a coach's read carries none of the athlete's daily activity totals: \
             {coachs}"
        );
        assert!(
            mentions(&coachs["not_shared"], GRANT_NAMES)
                && mentions(&coachs["not_shared"], "blood pressure"),
            "bug ({label}): the read says what is shared and that nothing else is read: {coachs}"
        );
    }
    // Three days ago Garmin's weigh-in is the day's primary and
    // Intervals.icu filled its blood pressure and glucose in: on the coach's
    // read those fills go, and with them the source that gave nothing named.
    let merged_day = row_on(&thread, "snapshots", 3);
    assert_eq!(
        (
            &merged_day["weight_kg"],
            &merged_day["sources"],
            &merged_day["filled"]
        ),
        (&json!(GARMIN_WEIGHT), &json!(["garmin"]), &json!([])),
        "bug: a source that gave only unnamed metrics is not named, nor are its fills: \
         {merged_day}"
    );

    // Glucose is a T2 record: the athlete's own agent reads it once they
    // allowed their health records' AI use (J2).
    allow_health_records(&f).await;
    let own = f
        .own_read(f.athlete, "get_health_snapshots", json!({}))
        .await;
    let own_merged_day = row_on(&own, "snapshots", 3);
    assert_eq!(
        (
            &own_merged_day["weight_kg"],
            &own_merged_day["systolic_bp"],
            &own_merged_day["sources"]
        ),
        (
            &json!(GARMIN_WEIGHT),
            &json!(124),
            &json!(["garmin", INTERVALS_ICU])
        ),
        "the athlete's own read carries the day whole, both sources named: {own_merged_day}"
    );
    let yesterday = row_on(&own, "snapshots", 1);
    assert_eq!(
        (
            &yesterday["systolic_bp"],
            &yesterday["blood_glucose"],
            &yesterday["body_fat_pct"],
            &yesterday["vo2_max"],
        ),
        (&json!(118), &json!(92.5), &json!(17.4), &json!(54.5)),
        "the athlete's own read carries all of their health: {own}"
    );
    assert_eq!(row_on(&own, "snapshots", 2)["systolic_bp"], 121, "{own}");
    assert_eq!(rows(&own, "daily_activity")[0]["steps"], 12_345, "{own}");
    assert!(
        own.get("not_shared").is_none(),
        "the athlete's own read says nothing is left out: {own}"
    );
}

/// The day Garmin, the day's higher-ranked source, recorded only unnamed
/// metrics and Intervals.icu something named.
const PROBE_DAY: i64 = 5;

/// The day both sources recorded only unnamed metrics.
const UNNAMED_ONLY_DAY: i64 = 6;

/// Intervals.icu's weigh-in on [`PROBE_DAY`].
const ICU_WEIGHT: f64 = 60.25;

/// Intervals.icu's resting heart rate on [`PROBE_DAY`].
const ICU_RESTING_HR: u32 = 49;

/// What [`file_probe_days`] filed on [`PROBE_DAY`], as the store holds it.
struct Probe {
    garmin_body: StoredHealthMetrics,
    icu_body: StoredHealthMetrics,
    garmin_morning: StoredRecoveryMetrics,
    icu_morning: StoredRecoveryMetrics,
}

/// On [`PROBE_DAY`], Garmin's blood pressure and body fat beside
/// Intervals.icu's weigh-in, and Garmin's stress and body battery beside
/// Intervals.icu's resting heart rate; on [`UNNAMED_ONLY_DAY`], Garmin's
/// blood pressure beside Intervals.icu's glucose, and Garmin's blood oxygen
/// beside Intervals.icu's stress. Garmin synced hours after Intervals.icu.
async fn file_probe_days(f: &Fixture) -> Probe {
    let repos = f.repos();
    let athlete = f.athlete;
    let data_source = |provider: &str| DataSource {
        id: String::new(),
        user_id: athlete.id.to_string(),
        provider: provider.to_owned(),
        device_model: None,
        software_version: None,
        source: None,
        device_type: DeviceType::Band,
        original_source_name: None,
    };
    let mut source_ids = Vec::new();
    for provider in ["garmin", INTERVALS_ICU] {
        let id = repos
            .data_sources
            .upsert_data_source(&athlete.tenant, &data_source(provider))
            .await
            .unwrap();
        source_ids.push((provider, id));
    }
    let now = Timestamp::now();
    let today = now.utc_date();
    let synced = |provider: &str| {
        if provider == "garmin" {
            now - Elapsed::hours(2)
        } else {
            now - Elapsed::hours(6)
        }
    };
    let body = |(provider, id): &(&str, String), days_ago: i64| StoredHealthMetrics {
        id: String::new(),
        user_id: athlete.id.to_string(),
        data_source_id: id.clone(),
        date: today - Elapsed::days(days_ago),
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
        source_name: (*provider).to_owned(),
        recorded_at: synced(provider),
    };
    let morning = |(provider, id): &(&str, String), days_ago: i64| StoredRecoveryMetrics {
        id: format!("{provider}-probe-{days_ago}"),
        user_id: athlete.id.to_string(),
        data_source_id: id.clone(),
        date: today - Elapsed::days(days_ago),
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
        source_name: (*provider).to_owned(),
        recorded_at: synced(provider),
    };
    let (garmin, icu) = (&source_ids[0], &source_ids[1]);
    for day in [
        StoredHealthMetrics {
            systolic_bp: Some(127),
            diastolic_bp: Some(83),
            body_fat_pct: Some(18.1),
            ..body(garmin, PROBE_DAY)
        },
        StoredHealthMetrics {
            weight_kg: Some(ICU_WEIGHT),
            ..body(icu, PROBE_DAY)
        },
        StoredHealthMetrics {
            systolic_bp: Some(119),
            diastolic_bp: Some(77),
            ..body(garmin, UNNAMED_ONLY_DAY)
        },
        StoredHealthMetrics {
            blood_glucose: Some(90.5),
            ..body(icu, UNNAMED_ONLY_DAY)
        },
    ] {
        let mode = WellnessWriteMode::FullDay;
        repos
            .health_snapshots
            .upsert_health_snapshot(&athlete.tenant, &day, mode, day.recorded_at)
            .await
            .unwrap();
    }
    for day in [
        StoredRecoveryMetrics {
            stress_score: Some(31),
            body_battery: Some(64),
            ..morning(garmin, PROBE_DAY)
        },
        StoredRecoveryMetrics {
            resting_heart_rate: Some(ICU_RESTING_HR),
            ..morning(icu, PROBE_DAY)
        },
        StoredRecoveryMetrics {
            spo2: Some(96.0),
            ..morning(garmin, UNNAMED_ONLY_DAY)
        },
        StoredRecoveryMetrics {
            stress_score: Some(27),
            ..morning(icu, UNNAMED_ONLY_DAY)
        },
    ] {
        let mode = WellnessWriteMode::FullDay;
        repos
            .recovery
            .upsert_recovery_metrics(&athlete.tenant, &day, mode, day.recorded_at)
            .await
            .unwrap();
    }

    let window = (now - Elapsed::days(30), now + Elapsed::days(1));
    let stored_body = repos
        .health_snapshots
        .get_health_snapshots(athlete.id, &athlete.tenant, window.0, window.1)
        .await
        .unwrap();
    let stored_mornings = repos
        .recovery
        .get_recovery_metrics(athlete.id, &athlete.tenant, window.0, window.1)
        .await
        .unwrap();
    let probe_date = today - Elapsed::days(PROBE_DAY);
    let body_of = |provider: &str| {
        stored_body
            .iter()
            .find(|day| day.source_name == provider && day.date == probe_date)
            .cloned()
            .unwrap_or_else(|| panic!("{provider}'s probe body day"))
    };
    let morning_of = |provider: &str| {
        stored_mornings
            .iter()
            .find(|day| day.source_name == provider && day.date == probe_date)
            .cloned()
            .unwrap_or_else(|| panic!("{provider}'s probe morning"))
    };
    let probe = Probe {
        garmin_body: body_of("garmin"),
        icu_body: body_of(INTERVALS_ICU),
        garmin_morning: morning_of("garmin"),
        icu_morning: morning_of(INTERVALS_ICU),
    };
    assert!(
        probe.garmin_body.data_source_id != probe.icu_body.data_source_id
            && probe.garmin_morning.data_source_id != probe.icu_morning.data_source_id,
        "the two sources' rows are told apart by the source they were stored under"
    );
    probe
}

/// Whether no row of `payload[key]` is dated `days_ago` days back.
fn no_row_on(payload: &Value, key: &str, days_ago: i64) -> bool {
    let date = (Timestamp::now().utc_date() - Elapsed::days(days_ago)).to_string();
    rows(payload, key)
        .iter()
        .all(|row| row["date"] != date.as_str())
}

/// The fields of a merged row that say which stored row stands for its day.
///
/// A tool answers no `recorded_at` for a stored day (carnet#1629): the
/// stored id and source tell the rows apart.
fn standing(row: &Value) -> Value {
    assert_eq!(row.get("recorded_at"), None, "no reading time: {row}");
    json!({
        "source_name": row["source_name"],
        "id": row["id"],
        "data_source_id": row["data_source_id"],
        "sources": row["sources"],
        "filled": row["filled"],
    })
}

#[tokio::test]
async fn a_source_that_recorded_only_unnamed_metrics_never_stands_for_a_coachs_day() {
    let f = world().await;
    let probe = file_probe_days(&f).await;
    f.share_wellness(true).await;
    // Under the athlete's Garmin AI consent (carnet#1157), so Garmin's rows
    // reach the reads below and their absence from the coach's day is the
    // sharing grant's doing, not the consent's.
    give_garmin_ai_consent(f.repos(), f.athlete.id, f.athlete.tenant).await;

    let icu_stands = |id: &str, data_source_id: &str| {
        json!({
            "source_name": INTERVALS_ICU,
            "id": id,
            "data_source_id": data_source_id,
            "sources": [INTERVALS_ICU],
            "filled": [],
        })
    };
    let body_stands = icu_stands(&probe.icu_body.id, &probe.icu_body.data_source_id);
    let morning_stands = icu_stands(&probe.icu_morning.id, &probe.icu_morning.data_source_id);
    for (label, executor, params) in [
        ("thread", f.thread_executor(), json!({})),
        ("mcp", f.mcp_executor(), naming_mira(json!({}))),
    ] {
        let read = |tool: &'static str| f.call(&executor, f.coach, tool, params.clone());
        let snapshots = ok(read("get_health_snapshots").await, label);
        let day = row_on(&snapshots, "snapshots", PROBE_DAY);
        assert_eq!(
            day["weight_kg"], ICU_WEIGHT,
            "({label}) the weigh-in is named: {day}"
        );
        assert_eq!(
            standing(day),
            body_stands,
            "bug ({label}): the day stands on Intervals.icu's weigh-in, never on Garmin's row of \
             unnamed metrics: {day}"
        );
        assert!(
            !day.to_string().to_lowercase().contains("garmin"),
            "bug ({label}): the coach's day carries no trace of Garmin's unnamed reading: {day}"
        );
        assert!(
            no_row_on(&snapshots, "snapshots", UNNAMED_ONLY_DAY),
            "bug ({label}): a day with only unnamed metrics yields no row: {snapshots}"
        );

        let recovery = ok(read("get_recovery_metrics").await, label);
        let morning = row_on(&recovery, "metrics", PROBE_DAY);
        assert_eq!(
            morning["resting_heart_rate"], ICU_RESTING_HR,
            "({label}) the resting heart rate is named: {morning}"
        );
        assert_eq!(
            standing(morning),
            morning_stands,
            "bug ({label}): the morning stands on Intervals.icu's reading, never on Garmin's \
             stress and body battery: {morning}"
        );
        assert!(
            !morning.to_string().to_lowercase().contains("garmin"),
            "bug ({label}): the coach's morning carries no trace of Garmin's reading: {morning}"
        );
        assert!(
            no_row_on(&recovery, "metrics", UNNAMED_ONLY_DAY),
            "bug ({label}): a morning with only unnamed metrics yields no row: {recovery}"
        );
    }

    // The athlete's own read is unchanged: Garmin stands for both days, its
    // unnamed metrics kept, Intervals.icu's filled in, both sources named.
    // Glucose is a T2 record: the athlete's own agent reads it once they
    // allowed their health records' AI use (J2).
    allow_health_records(&f).await;
    let own = f
        .own_read(f.athlete, "get_health_snapshots", json!({}))
        .await;
    let own_day = row_on(&own, "snapshots", PROBE_DAY);
    assert_eq!(
        (
            &own_day["id"],
            &own_day["sources"],
            &own_day["systolic_bp"],
            &own_day["body_fat_pct"],
            &own_day["weight_kg"],
        ),
        (
            &json!(probe.garmin_body.id),
            &json!(["garmin", INTERVALS_ICU]),
            &json!(127),
            &json!(18.1),
            &json!(ICU_WEIGHT),
        ),
        "the athlete's own read carries the day whole: {own_day}"
    );
    let own_unnamed = row_on(&own, "snapshots", UNNAMED_ONLY_DAY);
    assert_eq!(
        (&own_unnamed["systolic_bp"], &own_unnamed["blood_glucose"]),
        (&json!(119), &json!(90.5)),
        "the athlete's own read keeps the day the grant names nothing of: {own_unnamed}"
    );
    let own_recovery = f
        .own_read(f.athlete, "get_recovery_metrics", json!({}))
        .await;
    let own_morning = row_on(&own_recovery, "metrics", PROBE_DAY);
    assert_eq!(
        (
            &own_morning["id"],
            &own_morning["sources"],
            &own_morning["stress_score"],
            &own_morning["resting_heart_rate"],
        ),
        (
            &json!(probe.garmin_morning.id),
            &json!(["garmin", INTERVALS_ICU]),
            &json!(31),
            &json!(ICU_RESTING_HR),
        ),
        "the athlete's own read carries the morning whole: {own_morning}"
    );
    assert_eq!(
        row_on(&own_recovery, "metrics", UNNAMED_ONLY_DAY)["spo2"],
        96.0,
        "the athlete's own read keeps the morning the grant names nothing of: {own_recovery}"
    );
}

#[tokio::test]
async fn a_coachs_recovery_and_sleep_reads_carry_only_what_the_consent_names() {
    let f = world().await;
    file_unnamed_health(&f).await;
    f.share_wellness(true).await;
    // The daily note reaches the coach's agent only under the athlete's
    // sensitive_t3 (carnet#1544); this test is about what the grant names.
    allow_memory_to_ai(f.repos(), f.athlete.tenant.as_uuid(), f.athlete.id).await;

    let recovery = ok(
        f.in_thread("get_recovery_metrics", json!({})).await,
        "recovery",
    );
    assert!(
        leaves_out(&recovery, "metrics", &UNNAMED_RECOVERY),
        "bug: no stress, energy, blood oxygen, breathing, skin temperature or strain: {recovery}"
    );
    let day = row_on(&recovery, "metrics", 1);
    assert_eq!(
        (
            &day["readiness_score"],
            &day["hrv_rmssd"],
            &day["resting_heart_rate"]
        ),
        (&json!(68), &json!(64.5), &json!(47)),
        "readiness, HRV and resting heart rate are named: {day}"
    );
    assert!(
        mentions(&day["athlete_note"], "legs heavy"),
        "the daily note is named: {day}"
    );
    assert!(mentions(&recovery["not_shared"], GRANT_NAMES), "{recovery}");

    let sleep = ok(f.in_thread("get_sleep_sessions", json!({})).await, "sleep");
    assert!(
        rows(&sleep, "sessions")
            .iter()
            .all(|night| night["avg_spo2"].is_null() && night["avg_heart_rate"].is_null()),
        "bug: no night carries its blood oxygen or average heart rate: {sleep}"
    );
    let night = rows(&sleep, "sessions")
        .iter()
        .find(|night| night["total_sleep_seconds"] == 25_100)
        .unwrap_or_else(|| panic!("the night with its vitals: {sleep}"));
    assert_eq!(
        (
            &night["min_heart_rate"],
            &night["avg_hrv"],
            &night["sleep_efficiency"]
        ),
        (&json!(45), &json!(70.5), &json!(93.5)),
        "the night's sleep, HRV and lowest heart rate are named: {night}"
    );

    let own_recovery = f
        .own_read(f.athlete, "get_recovery_metrics", json!({}))
        .await;
    let own_day = row_on(&own_recovery, "metrics", 1);
    assert_eq!(
        (
            &own_day["stress_score"],
            &own_day["spo2"],
            &own_day["daily_strain"]
        ),
        (&json!(22), &json!(97.5), &json!(12.5)),
        "the athlete's own read carries every reading: {own_day}"
    );
    let own_sleep = f.own_read(f.athlete, "get_sleep_sessions", json!({})).await;
    assert!(
        rows(&own_sleep, "sessions")
            .iter()
            .any(|night| night["avg_spo2"] == 96.5 && night["avg_heart_rate"] == 52.5),
        "{own_sleep}"
    );
}

#[tokio::test]
async fn a_coachs_heart_rate_series_read_is_refused_and_their_hrv_series_reads() {
    let f = world().await;
    f.share_wellness(true).await;
    for params in [json!({}), json!({ "metric": "heart_rate" })] {
        for (label, refused) in [
            (
                "thread",
                f.in_thread("get_heart_rate_series", params.clone()).await,
            ),
            (
                "mcp",
                f.call(
                    &f.mcp_executor(),
                    f.coach,
                    "get_heart_rate_series",
                    naming_mira(params.clone()),
                )
                .await,
            ),
        ] {
            assert_eq!(
                refused_reason(&refused),
                "wellness_not_named",
                "bug ({label}): the grant does not name the athlete's intraday heart rate"
            );
            let message = refused.error.clone().unwrap_or_default();
            assert!(
                message.contains(GRANT_NAMES) && message.contains("'hrv_rmssd'"),
                "bug ({label}): the refusal says what is shared and what to ask instead: \
                 {message}"
            );
            assert!(
                !mentions(refused.result.as_ref().unwrap(), "57.0"),
                "bug ({label}): nothing was read before the refusal"
            );
        }
    }
    let hrv = ok(
        f.in_thread("get_heart_rate_series", json!({ "metric": "hrv_rmssd" }))
            .await,
        "hrv series",
    );
    assert!(mentions(&hrv, "66.75"), "the athlete's HRV series: {hrv}");

    let own = f
        .own_read(f.athlete, "get_heart_rate_series", json!({}))
        .await;
    assert!(
        mentions(&own, "57.0"),
        "the athlete's own read carries their heart rate: {own}"
    );
}

// ── Confirmed agent records, joined beside the read ─────────────────────

/// A record an outside client proposed of the athlete's `stream`, its row
/// `row`, dated two days back, and the athlete confirmed: its id.
async fn confirmed_agent_record(f: &Fixture, stream: Stream, row: Value) -> String {
    let id = format!("agent-named-{}", Uuid::new_v4());
    let tenant = f.athlete.tenant.to_string();
    let repo = &f.repos().agent_written_records;
    let tier = serde_json::to_value(stream.tier()).unwrap();
    let stored = repo
        .insert_agent_records(
            &tenant,
            f.athlete.id,
            &[AgentRecordWrite {
                id: id.clone(),
                client_grant_id: "grant-of-the-test".to_owned(),
                client_id: "client-of-the-test".to_owned(),
                stream: stream.name().to_owned(),
                tier: tier.as_str().unwrap().to_owned(),
                effective_at: Some(Timestamp::now() - Elapsed::days(2)),
                fields: row.to_string(),
                fhir: None,
                provenance: "{}".to_owned(),
            }],
            Timestamp::now(),
        )
        .await
        .unwrap();
    assert_eq!(stored, 1, "fixture: the proposal is stored");
    let decided = repo
        .decide_agent_records(
            &tenant,
            f.athlete.id,
            slice::from_ref(&id),
            AgentReviewState::Confirmed,
            Timestamp::now(),
        )
        .await
        .unwrap();
    assert_eq!(decided, vec![id.clone()], "fixture: {id} is confirmed");
    id
}

/// The joined agent record `id` of `payload`; `None` when it is not served.
fn agent_row<'payload>(payload: &'payload Value, id: &str) -> Option<&'payload Value> {
    payload["agent_records"]
        .as_array()
        .and_then(|records| records.iter().find(|record| record["id"] == id))
        .map(|record| &record["row"])
}

/// An agent's night two days back, with its vitals beside its sleep.
fn agent_night() -> Value {
    let woke = Timestamp::now() - Elapsed::days(2);
    json!({
        "effective_at": (woke - Elapsed::hours(8)).to_rfc3339(),
        "effective_end": woke.to_rfc3339(),
        "local_date": woke.utc_date().to_string(),
        "total_sleep_s": 27_000,
        "latency_s": 600,
        "lowest_hr": 44,
        "avg_hrv_ms": 71.5,
        "avg_hr": 51,
        "avg_spo2_pct": 96.5,
        "avg_resp_rate": 14.5,
        "skin_temp_delta_c": 0.4,
    })
}

/// What a sleep, body or cardio record of an agent carries that the
/// wellness grant does not name.
const UNNAMED_AGENT_FIELDS: [&str; 7] = [
    "avg_hr",
    "avg_spo2_pct",
    "avg_resp_rate",
    "skin_temp_delta_c",
    "body_fat_pct",
    "bmi",
    "spo2_pct",
];

#[tokio::test]
async fn a_coachs_read_cuts_a_confirmed_agent_record_as_it_cuts_the_stored_rows() {
    let f = world().await;
    f.share_wellness(true).await;
    let at = (Timestamp::now() - Elapsed::days(2)).to_rfc3339();
    let night = confirmed_agent_record(&f, Stream::Sleep, agent_night()).await;
    let weigh_in = confirmed_agent_record(
        &f,
        Stream::Body,
        json!({ "effective_at": at, "weight_kg": 61.5, "bmi": 21.1, "body_fat_pct": 17.4 }),
    )
    .await;
    let fat_only = confirmed_agent_record(
        &f,
        Stream::Body,
        json!({ "effective_at": at, "body_fat_pct": 17.9 }),
    )
    .await;

    let sleep = ok(
        f.in_thread("get_sleep_sessions", json!({})).await,
        "sleep in the thread",
    );
    let snapshots = ok(
        f.in_thread("get_health_snapshots", json!({})).await,
        "snapshots in the thread",
    );
    for (tool, payload) in [("sleep", &sleep), ("snapshots", &snapshots)] {
        let joined = payload["agent_records"]
            .as_array()
            .filter(|records| !records.is_empty())
            .unwrap_or_else(|| panic!("bug ({tool}): the named records are joined: {payload}"));
        // By key, never by substring: `avg_hrv_ms`, which is named, holds
        // `avg_hr`, which is not.
        for record in joined {
            for unnamed in UNNAMED_AGENT_FIELDS {
                assert!(
                    record["row"].get(unnamed).is_none(),
                    "bug ({tool}): a coach's read carries no agent record's {unnamed}: {record}"
                );
            }
        }
    }
    let coachs_night = agent_row(&sleep, &night)
        .unwrap_or_else(|| panic!("bug: the confirmed night is joined: {sleep}"));
    assert_eq!(
        (
            &coachs_night["total_sleep_s"],
            &coachs_night["latency_s"],
            &coachs_night["lowest_hr"],
            &coachs_night["avg_hrv_ms"]
        ),
        (&json!(27_000), &json!(600), &json!(44), &json!(71.5)),
        "bug: the night's sleep, resting rate and HRV are named: {coachs_night}"
    );
    assert_eq!(
        agent_row(&snapshots, &weigh_in).map(|row| &row["weight_kg"]),
        Some(&json!(61.5)),
        "bug: the agent's weigh-in is named: {snapshots}"
    );
    assert!(
        agent_row(&snapshots, &fat_only).is_none(),
        "bug: a record with nothing named is left out, not shown empty: {snapshots}"
    );

    // The athlete's own read carries every record whole.
    let own_sleep = f.own_read(f.athlete, "get_sleep_sessions", json!({})).await;
    let own_night = agent_row(&own_sleep, &night)
        .unwrap_or_else(|| panic!("the athlete's own night: {own_sleep}"));
    assert_eq!(
        (
            &own_night["avg_spo2_pct"],
            &own_night["avg_resp_rate"],
            &own_night["skin_temp_delta_c"],
            &own_night["avg_hr"]
        ),
        (&json!(96.5), &json!(14.5), &json!(0.4), &json!(51)),
        "the athlete's own read carries the night whole: {own_night}"
    );
    let own_body = f
        .own_read(f.athlete, "get_health_snapshots", json!({}))
        .await;
    assert_eq!(
        agent_row(&own_body, &weigh_in).map(|row| (&row["bmi"], &row["body_fat_pct"])),
        Some((&json!(21.1), &json!(17.4))),
        "the athlete's own read carries their body composition: {own_body}"
    );
    assert!(
        agent_row(&own_body, &fat_only).is_some(),
        "the athlete's own read carries the body-fat-only record: {own_body}"
    );
}

#[tokio::test]
async fn a_coachs_training_read_joins_an_agents_cardio_day_only_under_the_wellness_grant() {
    let f = world().await;
    let day = (Timestamp::now() - Elapsed::days(2)).utc_date().to_string();
    let cardio = confirmed_agent_record(
        &f,
        Stream::CardioDaily,
        json!({
            "local_date": day,
            "resting_hr": 46,
            "hrv_rmssd_ms": 68.5,
            "spo2_pct": 97.0,
            "resp_rate": 14.5,
        }),
    )
    .await;
    let trends = json!({ "provider": UPLOAD, "metric": "distance", "timeframe": "month" });

    f.share_wellness(false).await;
    let withheld = ok(
        f.in_thread("analyze_performance_trends", trends.clone())
            .await,
        "trends without the wellness grant",
    );
    assert!(
        agent_row(&withheld, &cardio).is_none(),
        "bug: a training read never joins the athlete's withheld wellness: {withheld}"
    );

    f.share_wellness(true).await;
    let (shared, reads) =
        ai_scope::reading_members(f.in_thread("analyze_performance_trends", trends)).await;
    let shared = ok(shared, "trends under the wellness grant");
    let row = agent_row(&shared, &cardio)
        .unwrap_or_else(|| panic!("bug: under the grant the cardio day is joined: {shared}"));
    assert_eq!(
        row,
        &json!({ "local_date": day, "resting_hr": 46, "hrv_rmssd_ms": 68.5 }),
        "bug: the day's blood oxygen and breathing rate are not named"
    );
    // The call served the athlete's wellness, so it carries a wellness read:
    // a row derived from it is re-read only while the wellness grant stands.
    assert!(
        reads
            .iter()
            .any(|read| read.member == f.athlete.id && read.class == CLASS_WELLNESS),
        "bug: a training call that joined the athlete's wellness carries a wellness read: \
         {reads:?}"
    );
    // And the read is on the athlete's record, once (carnet#1445).
    let logged = f
        .recorded_from("analyze_performance_trends")
        .await
        .into_iter()
        .filter(|read| read.class == CoachReadClass::Wellness)
        .count();
    assert_eq!(
        logged, 1,
        "bug: the joined wellness goes on the athlete's record once"
    );
}

/// The day the agent records of the remaining streams are dated.
fn two_days_back() -> (String, String) {
    let at = Timestamp::now() - Elapsed::days(2);
    (at.utc_date().to_string(), at.to_rfc3339())
}

#[tokio::test]
async fn a_coachs_read_never_joins_an_agents_recovery_day_activity_totals_or_heart_rate() {
    let f = world().await;
    f.share_wellness(true).await;
    let (day, at) = two_days_back();
    let recovery = confirmed_agent_record(
        &f,
        Stream::RecoveryDaily,
        json!({
            "local_date": day,
            "scores": [{ "scheme": "garmin.readiness", "value": 71 }],
            "soreness": 2,
        }),
    )
    .await;
    let totals = confirmed_agent_record(
        &f,
        Stream::ActivityDaily,
        json!({ "local_date": day, "steps": 12_000, "active_kcal": 640.0 }),
    )
    .await;
    let intraday = confirmed_agent_record(
        &f,
        Stream::CardioRaw,
        json!({ "effective_at": at, "bpm": 61 }),
    )
    .await;
    for (tool, params, id, what) in [
        ("get_recovery_metrics", json!({}), &recovery, "recovery day"),
        (
            "get_stats",
            json!({ "provider": UPLOAD }),
            &totals,
            "activity totals",
        ),
        (
            "get_heart_rate_series",
            json!({ "metric": "hrv_rmssd" }),
            &intraday,
            "intraday heart rate",
        ),
    ] {
        let coach = ok(f.in_thread(tool, params.clone()).await, tool);
        assert!(
            agent_row(&coach, id).is_none(),
            "bug ({tool}): the wellness grant does not name the agent's {what}: {coach}"
        );
        // The athlete's own read joins it, so its absence above is the cut.
        let own = f.own_read(f.athlete, tool, params).await;
        assert!(
            agent_row(&own, id).is_some(),
            "the athlete's own {tool} read joins the agent's {what}: {own}"
        );
    }
}

#[tokio::test]
async fn a_coachs_training_read_joins_an_agents_profile_under_the_sharing_grant_alone() {
    let f = world().await;
    f.share_wellness(false).await;
    let profile = confirmed_agent_record(
        &f,
        Stream::Profile,
        json!({ "birth_year": 1994, "primary_sports": ["run"] }),
    )
    .await;
    // A training read of the profile stream that answers without a
    // provider: the upload source keeps no athlete profile to join beside.
    let configuration = ok(
        f.in_thread("get_user_configuration", json!({})).await,
        "get_user_configuration",
    );
    assert_eq!(
        agent_row(&configuration, &profile).map(|row| &row["birth_year"]),
        Some(&json!(1994)),
        "bug: the athlete's profile is training, read under the sharing grant: {configuration}"
    );
    assert!(
        f.recorded_from("get_user_configuration")
            .await
            .iter()
            .all(|read| read.class != CoachReadClass::Wellness),
        "bug: a profile is not the athlete's wellness, so no wellness read is recorded"
    );
}

// ── Vital signs: the health-records grant, never the wellness grant ──────

/// A blood pressure panel the athlete's import filed as a vital sign (T1),
/// its served copy carrying its category as the stored one does.
async fn file_native_vital_sign(f: &Fixture) {
    file_vital_sign(
        f,
        "vital-blood-pressure",
        json!([{ "coding": [{ "code": "vital-signs" }] }]),
    )
    .await;
}

/// A blood pressure panel filed as `record_id` at T1, as barrage files an
/// Observation whose `category` (a list, or one concept as barrage also
/// reads it) names `vital-signs`; its resource's `id` is `record_id` too.
async fn file_vital_sign(f: &Fixture, record_id: &str, category: Value) {
    let repos = f.repos();
    let athlete = f.athlete;
    let source = repos
        .data_sources
        .upsert_data_source(
            &athlete.tenant,
            &DataSource {
                id: String::new(),
                user_id: athlete.id.to_string(),
                provider: INTERVALS_ICU.to_owned(),
                device_model: None,
                software_version: None,
                source: None,
                device_type: DeviceType::Band,
                original_source_name: None,
            },
        )
        .await
        .unwrap();
    let vital = json!({
        "resourceType": "Observation",
        "id": record_id,
        "category": category,
        "code": { "coding": [{ "code": "85354-9" }] },
    });
    let panel = ClinicalRecordWrite {
        record_id: record_id.to_owned(),
        resource_type: "Observation".to_owned(),
        tier: "T1".to_owned(),
        sensitivity_class: None,
        fhir_version: "4.0.1".to_owned(),
        resource: vital.to_string(),
        stripped: vital.to_string(),
        provenance: json!({ "resourceType": "Provenance" }).to_string(),
        flat: None,
        derivation: "verbatim".to_owned(),
        review_state: "none".to_owned(),
        checks: "[]".to_owned(),
        locator: None,
        read_by: None,
        effective_at: Some(Timestamp::now() - Elapsed::days(2)),
        lab_document_id: None,
        legacy_id: None,
    };
    repos
        .health_records
        .upsert_clinical_records(
            RecordFiling {
                tenant_id: &athlete.tenant,
                user_id: athlete.id,
                provider: INTERVALS_ICU,
                data_source_id: &source,
            },
            &[panel],
        )
        .await
        .unwrap();
}

/// Whether `payload` serves a vital sign among its stored `records`.
fn serves_a_vital_sign(payload: &Value) -> bool {
    payload["records"].as_array().is_some_and(|records| {
        records
            .iter()
            .any(|record| record["resource"]["category"][0]["coding"][0]["code"] == "vital-signs")
    })
}

/// Whether `payload` serves the stored record whose resource is `id`.
fn serves_record(payload: &Value, id: &str) -> bool {
    payload["records"]
        .as_array()
        .is_some_and(|records| records.iter().any(|record| record["resource"]["id"] == id))
}

#[tokio::test]
async fn a_vital_sign_with_one_category_object_is_the_vitals_streams_under_labs() {
    const PANEL: &str = "vital-one-category";
    let f = world().await;
    f.share_wellness(true).await;
    // One CodeableConcept, not a list: barrage reads it and files the panel
    // as a vital sign (T1) all the same.
    file_vital_sign(&f, PANEL, json!({ "coding": [{ "code": "vital-signs" }] })).await;

    // The wellness grant alone names no vital sign, under `labs` too.
    let labs = ok(
        f.in_thread("get_health_records", json!({ "kind": "labs" }))
            .await,
        "labs",
    );
    assert!(
        !serves_record(&labs, PANEL),
        "bug: the wellness grant alone read a vital sign under kind=labs: {labs}"
    );
    // The athlete's own labs read serves it, so its absence above is the rule.
    let own = f
        .own_read(f.athlete, "get_health_records", json!({ "kind": "labs" }))
        .await;
    assert!(
        serves_record(&own, PANEL),
        "the athlete's own labs read serves their vital sign: {own}"
    );

    // Under the athlete's health-records grant, the coach reads it under
    // both kinds.
    coach_flag(&f, true, None).await;
    for kind in ["labs", "vitals"] {
        let granted = ok(
            f.in_thread("get_health_records", json!({ "kind": kind }))
                .await,
            kind,
        );
        assert!(
            serves_record(&granted, PANEL),
            "bug ({kind}): the health-records grant reads the vital sign: {granted}"
        );
    }
}

#[tokio::test]
async fn a_coach_reads_the_athletes_vital_signs_only_under_the_health_records_grant() {
    let f = world().await;
    f.share_wellness(true).await;
    file_native_vital_sign(&f).await;
    let (_, at) = two_days_back();
    let spo2 = confirmed_agent_record(
        &f,
        Stream::Vitals,
        json!({ "effective_at": at, "code": "59408-5", "value": 97.0, "unit": "%" }),
    )
    .await;

    // The wellness grant alone names no vital sign: neither reader serves
    // one, whichever kind asks.
    for kind in ["vitals", "labs"] {
        let read = ok(
            f.in_thread("get_health_records", json!({ "kind": kind }))
                .await,
            kind,
        );
        assert!(
            !serves_a_vital_sign(&read),
            "bug ({kind}): the wellness grant alone reached a stored vital sign: {read}"
        );
        assert!(
            agent_row(&read, &spo2).is_none(),
            "bug ({kind}): the wellness grant alone reached an agent's vital sign: {read}"
        );
    }
    // The athlete's own read serves both, so their absence above is the rule.
    let own = f
        .own_read(f.athlete, "get_health_records", json!({ "kind": "vitals" }))
        .await;
    assert!(
        serves_a_vital_sign(&own) && agent_row(&own, &spo2).is_some(),
        "the athlete's own read serves their vital signs: {own}"
    );

    // Under the athlete's health-records grant to the coach, both readers
    // serve them.
    coach_flag(&f, true, None).await;
    let granted = ok(
        f.in_thread("get_health_records", json!({ "kind": "vitals" }))
            .await,
        "vitals under the health-records grant",
    );
    assert!(
        serves_a_vital_sign(&granted),
        "bug: the health-records grant reads the stored vital sign: {granted}"
    );
    assert_eq!(
        agent_row(&granted, &spo2).map(|row| &row["value"]),
        Some(&json!(97.0)),
        "bug: the health-records grant reads the agent's vital sign: {granted}"
    );
}
