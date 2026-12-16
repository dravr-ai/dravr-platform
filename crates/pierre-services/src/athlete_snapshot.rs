// ABOUTME: Builds an AthleteMetrics snapshot (personalized-layer input) from a user's stored physiology + recent activities
// ABOUTME: Reads the physiological profile, activity cache and synced nights; runs cageux pace/zone math + the training-history form compute
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Athlete snapshot builder
//!
//! [`build_athlete_metrics`] assembles the [`AthleteMetrics`] snapshot that the
//! personalized-physiology layer scores claims against. It is the one
//! place that reaches for the athlete's data — the `dravr_colleur` crate stays
//! dependency-light and only sees the resulting plain struct.
//!
//! Three reads (physiology profile, recent activities, synced nights) plus
//! pure cageux compute:
//!
//! - The `UserPhysiologicalProfile` supplies `VO2max`, max HR, and FTP.
//! - The athlete's VDOT comes from a performance only
//!   ([`resolve_athlete_vdot`]): a VDOT they stated while under 12 weeks old,
//!   else their best run of the last 6 weeks in the activity cache, else their
//!   saved threshold pace. It feeds a [`VO2MaxCalculator`] for the Daniels
//!   training-pace ranges; with none, the VDOT and the pace ranges stay `None`
//!   and claims about them go unchecked. A `VO2max` is never read as a VDOT.
//! - The activity cache supplies `data_days` (the stale-estimate guard) and,
//!   via [`compute_training_history`], today's form reading: CTL, TSB, TSB as a
//!   share of CTL, and its band.
//! - The sleep sessions and recovery readings health sync stores supply the
//!   overnight HRV, resting heart rate and sleep ([`RecoveryReadings`]), read
//!   through [`stored_health`] so each source's provider terms apply before
//!   the sources merge (carnet#853). WHOOP's own scores never enter: only
//!   measurements are read, and health sync drops the scores at ingestion.
//!
//! Any missing input degrades to `None` for that metric; a user with no
//! profile, a thin history and no synced nights yields a snapshot whose
//! [`AthleteMetrics::is_usable`] is false, so the personalized layer stays
//! silent.

use std::collections::BTreeMap;

use dravr_cageux::config::intelligence::AlgorithmConfig;
use dravr_cageux::config::intelligence::{TrainingZonesConfig, VO2MaxCalculator};
use dravr_cageux::form_reading::FormReading;
use dravr_colleur::personalized_recovery::BASELINE_DAYS;
use dravr_colleur::{AthleteMetrics, NightlyMetric, RecoveryReadings, StoredMetric};
use dravr_tronc::dates::civil_clock::{clock_date, local_date, resolve_zone};
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp, Zone};
use pierre_core::ai_policy::ProviderTerms;
use pierre_core::constants::time_constants::SECONDS_PER_HOUR_F64;
use pierre_core::models::{Activity, DailyTrainingState, TenantId, UserPhysiologicalProfile};
use pierre_core::models::{MeasurementKind, ProvenancedValue, ATHLETE_REPORTED_ORIGIN};
use pierre_core::models::{Merged, StoredRecoveryMetrics, StoredSleepSession};
use pierre_database::RepositoryRegistry;
use pierre_fitness_compute::{compute_training_history, AthleteInputs};
use pierre_providers::ai_scope;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use uuid::Uuid;

use crate::athlete_vdot::{self, resolve_athlete_vdot};
use crate::effective_physiology::{effective_physiology, EffectivePhysiology};
use crate::stored_health::{self, Anchors, SourceFilter};

/// Lookback window for the activity read backing `data_days` and the form compute.
const ACTIVITY_LOOKBACK_DAYS: i64 = 180;
/// Compute window for the training-history form series (CTL warm-up is supplied
/// by the wider activity read above).
const TSB_COMPUTE_DAYS: i64 = 90;
/// Cap on activities loaded for the snapshot.
const ACTIVITY_READ_LIMIT: i64 = 500;
/// Days read before the overnight-readings window, so a night that began the
/// evening before its first day is still read.
const NIGHTS_READ_MARGIN_DAYS: i64 = 2;

/// The athlete's stored IANA timezone, or `None` when it cannot be read.
///
/// A failure here is not worth failing the snapshot over: every caller degrades
/// to UTC, which is what an athlete with no zone on file already gets.
async fn load_user_timezone(repos: &RepositoryRegistry, user_id: Uuid) -> Option<String> {
    match repos.users.get_global(user_id).await {
        Ok(user) => user.and_then(|u| u.timezone),
        Err(e) => {
            tracing::warn!(error = %e, "personalized verification: user timezone load failed");
            None
        }
    }
}

/// The verifier's copy of a provenanced profile value: the number, whether it
/// is an estimate the reply must quote as one, and who produced it. An
/// athlete-reported origin names no test, so citing it attributes nothing.
///
/// The verifier asks an estimate marker of any value not `measured`. A number
/// the athlete stated as their own is no estimate and the prompt gives it
/// bare, so it passes as a measured one does.
fn stored_metric<T>(stored: &ProvenancedValue<T>, value: f64) -> StoredMetric {
    let origin = stored.provenance.origin.clone();
    StoredMetric {
        value,
        measured: match stored.provenance.kind {
            MeasurementKind::Measured | MeasurementKind::Stated => true,
            MeasurementKind::Estimated => false,
        },
        origin_attributes: origin
            .as_deref()
            .is_some_and(|o| o.trim().to_lowercase() != ATHLETE_REPORTED_ORIGIN),
        origin,
    }
}

/// Assemble the [`AthleteMetrics`] snapshot for one athlete.
///
/// Best-effort: a failed read logs and leaves the affected metrics `None`,
/// never erroring the turn.
pub async fn build_athlete_metrics(
    repos: &RepositoryRegistry,
    policies: &dyn ProviderTerms,
    algorithm_config: &AlgorithmConfig,
    training_zones: &TrainingZonesConfig,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AthleteMetrics {
    let mut metrics = AthleteMetrics::default();

    // The profile's anchors, and the latest measurement of each it lacks: a
    // VO2max the athlete's watch measured describes them when the profile
    // holds none (Athlete Data Consolidation §5).
    let vo2_max = Anchors {
        vo2_max: true,
        ..Anchors::default()
    };
    let effective = match effective_physiology(repos, policies, tenant_id, user_id, vo2_max).await {
        Ok(effective) => effective,
        Err(e) => {
            tracing::warn!(error = %e, "personalized verification: physiology load failed");
            EffectivePhysiology::default()
        }
    };
    let profile = effective.profile.clone();

    // The VO2max, and only the VO2max: a VDOT is read from a performance
    // below, once the activities are loaded.
    metrics.vo2max = effective.vo2_max();

    if let Some(p) = &profile {
        metrics.ftp_watts = p.ftp_watts.map(f64::from);
        metrics.max_hr = p.max_hr.map(f64::from);
        metrics.critical_power_watts = p
            .critical_power_watts
            .as_ref()
            .map(|v| stored_metric(v, f64::from(v.value)));
        metrics.w_prime_joules = p
            .w_prime_joules
            .as_ref()
            .map(|v| stored_metric(v, f64::from(v.value)));
        metrics.critical_speed_mps = p
            .critical_speed_mps
            .as_ref()
            .map(|v| stored_metric(v, v.value));
        metrics.d_prime_meters = p.d_prime_meters.as_ref().map(|v| stored_metric(v, v.value));
    }

    // The athlete's own zone: every calendar-day boundary below is theirs, not
    // the server's. A 21:00 America/Toronto session belongs to the day they
    // trained (registre#200).
    let user_timezone = load_user_timezone(repos, user_id).await;

    let now = Timestamp::now();
    let activities = match repos
        .activity_cache
        .get_cached_activities(
            user_id,
            &tenant_id,
            None,
            now - Elapsed::days(ACTIVITY_LOOKBACK_DAYS),
            now,
            ACTIVITY_READ_LIMIT,
        )
        .await
    {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!(error = %e, "personalized verification: activity load failed");
            Vec::new()
        }
    };
    // The metrics judge what a model said, so they read what it may see
    // (carnet#723), one session per workout: a ride held under two providers,
    // or live and in the athlete's export, loads the form once and trains on
    // one day.
    let (activities, _) = merge_duplicates(
        ai_scope::filter_activities(policies, activities),
        &DedupConfig::from_env(),
    );

    // data_days = distinct calendar days with an activity — the density signal
    // gating whether the personalized layer trusts the snapshot enough to contradict an agent.
    let zone = resolve_zone(user_timezone.as_deref());
    let mut activity_days: Vec<_> = activities
        .iter()
        .map(|a| local_date(a.start_date(), &zone))
        .collect();
    activity_days.sort_unstable();
    activity_days.dedup();
    metrics.data_days = u32::try_from(activity_days.len()).unwrap_or(u32::MAX);

    fill_vdot_and_paces(
        &mut metrics,
        profile.as_ref(),
        &activities,
        now,
        algorithm_config,
        training_zones,
    );

    metrics.recovery =
        load_recovery_readings(repos, policies, tenant_id, user_id, &zone, now).await;

    if !activities.is_empty() {
        metrics.form = form_today(
            &activities,
            profile.as_ref(),
            algorithm_config,
            clock_date(now, &zone),
            user_timezone.as_deref(),
        );
    }

    metrics
}

/// The athlete's overnight readings over the last week, read under each
/// source's provider terms. A failed read logs and leaves that half empty.
async fn load_recovery_readings(
    repos: &RepositoryRegistry,
    policies: &dyn ProviderTerms,
    tenant_id: TenantId,
    user_id: Uuid,
    zone: &Zone,
    now: Timestamp,
) -> RecoveryReadings {
    let start = now - Elapsed::days(BASELINE_DAYS + NIGHTS_READ_MARGIN_DAYS);
    let window = (start, now);
    let nights = match stored_health::merged_sleep(
        repos,
        policies,
        user_id,
        &tenant_id,
        window,
        SourceFilter::All,
        stored_health::as_stored,
    )
    .await
    {
        Ok(read) => read.records,
        Err(e) => {
            tracing::warn!(error = %e, "personalized verification: sleep sessions load failed");
            Vec::new()
        }
    };
    let mornings = match stored_health::merged_recovery(
        repos,
        policies,
        user_id,
        &tenant_id,
        window,
        SourceFilter::All,
        stored_health::as_stored,
    )
    .await
    {
        Ok(read) => read.records,
        Err(e) => {
            tracing::warn!(error = %e, "personalized verification: recovery readings load failed");
            Vec::new()
        }
    };
    recovery_readings(nights, mornings, zone, clock_date(now, zone))
}

/// One reading per civil day of HRV, resting HR and sleep, from the nights and
/// mornings each source synced.
///
/// Rows come merged across sources by the read, the way every sleep and
/// recovery tool reads them, so one night two devices recorded counts once. A
/// night belongs to the day it ended on, in the athlete's zone; naps are left
/// out.
///
/// A day's HRV and resting HR are read two ways, because the night and the
/// next morning can each carry one: morning-first (the recovery reading's,
/// else the night's own average HRV and lowest heart rate), as the readiness
/// tools quote them, and night-first, as the sleep tools quote them.
fn recovery_readings(
    nights: Vec<Merged<StoredSleepSession>>,
    mornings: Vec<Merged<StoredRecoveryMetrics>>,
    zone: &Zone,
    today: CivilDate,
) -> RecoveryReadings {
    let mut sleep: BTreeMap<CivilDate, f64> = BTreeMap::new();
    let mut night_hrv: BTreeMap<CivilDate, f64> = BTreeMap::new();
    let mut night_min_hr: BTreeMap<CivilDate, f64> = BTreeMap::new();
    for night in nights {
        let session = night.record;
        if session.is_nap {
            continue;
        }
        let day = session.night_date(zone);
        *sleep.entry(day).or_insert(0.0) += hours_asleep(&session);
        if let Some(value) = session.avg_hrv {
            night_hrv.entry(day).or_insert(value);
        }
        if let Some(value) = session.min_heart_rate {
            night_min_hr.entry(day).or_insert_with(|| f64::from(value));
        }
    }
    let mut morning_hrv: BTreeMap<CivilDate, f64> = BTreeMap::new();
    let mut morning_resting_hr: BTreeMap<CivilDate, f64> = BTreeMap::new();
    for morning in mornings {
        let reading = morning.record;
        if let Some(value) = reading.daily_hrv() {
            morning_hrv.insert(reading.date, value);
        }
        if let Some(value) = reading.resting_heart_rate {
            morning_resting_hr.insert(reading.date, f64::from(value));
        }
    }
    let metric = |daily: BTreeMap<CivilDate, f64>| {
        NightlyMetric::from_daily(&daily.into_iter().collect::<Vec<_>>(), today)
    };
    RecoveryReadings {
        hrv_ms: metric(preferring(&morning_hrv, &night_hrv)),
        hrv_ms_by_night: metric(preferring(&night_hrv, &morning_hrv)),
        resting_hr_bpm: metric(preferring(&morning_resting_hr, &night_min_hr)),
        resting_hr_bpm_by_night: metric(preferring(&night_min_hr, &morning_resting_hr)),
        sleep_hours: metric(sleep),
    }
}

/// One value per day from either series, `first`'s on a day both carry.
fn preferring(
    first: &BTreeMap<CivilDate, f64>,
    second: &BTreeMap<CivilDate, f64>,
) -> BTreeMap<CivilDate, f64> {
    let mut merged = second.clone();
    merged.extend(first);
    merged
}

/// Time asleep in a session, in hours: the source's total, or the session's
/// span when the source reports none.
fn hours_asleep(session: &StoredSleepSession) -> f64 {
    let seconds = session.total_sleep_seconds.map_or_else(
        || {
            (session.end_datetime - session.start_datetime)
                .num_seconds()
                .max(0) as f64
        },
        f64::from,
    );
    seconds / SECONDS_PER_HOUR_F64
}

/// Set the athlete's one VDOT, from a performance only, and the Daniels pace
/// ranges it cuts.
///
/// No VDOT leaves both empty, and the verifier silent on them.
fn fill_vdot_and_paces(
    metrics: &mut AthleteMetrics,
    profile: Option<&UserPhysiologicalProfile>,
    activities: &[Activity],
    now: Timestamp,
    algorithm_config: &AlgorithmConfig,
    training_zones: &TrainingZonesConfig,
) {
    let Some(reading) = resolve_athlete_vdot(profile, activities, now, algorithm_config) else {
        return;
    };
    metrics.vdot = Some(reading.vdot);
    // Pace zones read only the VDOT and the threshold share; the calculator's
    // heart-rate fields are not read by them.
    let calculator =
        VO2MaxCalculator::new(reading.vdot, 0, 0, athlete_vdot::lactate_threshold(profile));
    match calculator.calculate_pace_zones(training_zones) {
        Ok(paces) => {
            metrics.easy_pace_range = Some(paces.easy_pace_range);
            metrics.marathon_pace_range = Some(paces.marathon_pace_range);
            metrics.threshold_pace_range = Some(paces.threshold_pace_range);
            metrics.interval_pace_range = Some(paces.vo2max_pace_range);
        }
        Err(e) => {
            tracing::warn!(error = %e, "personalized verification: no pace zones for this VDOT");
        }
    }
}

/// The athlete's form on `today`, their civil day: CTL minus ATL at the end of
/// yesterday, so a session today does not move it, read as the share of
/// yesterday's CTL the tools render.
///
/// The reading is the one a daily row hands every other surface
/// ([`DailyTrainingState::form_reading`]), so a reply is checked against the
/// CTL, share and band the athlete was shown. A series that stops short of
/// `today` yields no reading rather than an older day passed off as now.
///
/// `None` when cageux refuses the configured training-load parameters; the
/// refusal is logged and the snapshot carries no form rather than a made-up one.
fn form_today(
    activities: &[Activity],
    profile: Option<&UserPhysiologicalProfile>,
    algorithm_config: &AlgorithmConfig,
    today: CivilDate,
    user_timezone: Option<&str>,
) -> Option<FormReading> {
    let inputs = AthleteInputs::from_profile(profile);
    // The window's end is the athlete's civil day, because the rollup
    // buckets each activity on theirs. Bounding it with the server's put
    // the current local day past `to` for every zone ahead of UTC, and the
    // series simply lost it (registre#260).
    match compute_training_history(
        activities,
        inputs,
        today - Elapsed::days(TSB_COMPUTE_DAYS),
        today,
        algorithm_config,
        user_timezone,
    ) {
        Ok(states) => states
            .last()
            .filter(|state| state.date == today)
            .map(DailyTrainingState::form_reading),
        Err(e) => {
            tracing::warn!(error = %e, "personalized verification: training-load series refused");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use pierre_database::repositories::WellnessWriteMode;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use super::*;
    use dravr_equilibre_sync::{merge_recovery_metrics, merge_sleep_sessions, Sourced};
    use pierre_core::ai_policy::{AiUse, SourcePolicy};
    use pierre_core::models::{DataSource, DeviceType};
    use pierre_core::transport::TransportPolicy;
    use pierre_providers::ai_scope::StoredHealthRecord;
    use pierre_providers::ai_scope::{ai_read, with_ai_consent};
    use pierre_providers::precedence::wellness_source;
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::server::create_test_user;

    /// Each row paired with the source its key classifies to.
    fn sourced<T: StoredHealthRecord>(rows: Vec<T>) -> Vec<Sourced<T>> {
        rows.into_iter()
            .map(|row| {
                let source = wellness_source(row.source_name(), None);
                Sourced::new(row, source)
            })
            .collect()
    }

    use crate::training_history_read::tests::athlete;

    fn night(source: &str, start: Timestamp, hours: u32, hrv: Option<f64>) -> StoredSleepSession {
        StoredSleepSession {
            id: Uuid::new_v4().to_string(),
            user_id: Uuid::new_v4().to_string(),
            data_source_id: format!("{source}-device"),
            is_nap: false,
            start_datetime: start,
            end_datetime: start + Elapsed::hours(i64::from(hours)),
            total_sleep_seconds: Some(hours * 3600),
            deep_sleep_seconds: None,
            light_sleep_seconds: None,
            rem_sleep_seconds: None,
            awake_seconds: None,
            sleep_efficiency: None,
            avg_heart_rate: None,
            min_heart_rate: Some(45),
            avg_hrv: hrv,
            sleep_score: None,
            avg_spo2: None,
            stages: Vec::new(),
            source_name: source.to_owned(),
        }
    }

    fn morning(source: &str, date: CivilDate, hrv: f64, resting_hr: u32) -> StoredRecoveryMetrics {
        StoredRecoveryMetrics {
            id: Uuid::new_v4().to_string(),
            user_id: Uuid::new_v4().to_string(),
            data_source_id: format!("{source}-device"),
            date,
            recovery_score: None,
            readiness_score: None,
            hrv_ms: None,
            hrv_rmssd: Some(hrv),
            resting_heart_rate: Some(resting_hr),
            stress_score: None,
            body_battery: None,
            spo2: None,
            respiratory_rate: None,
            skin_temp_deviation: None,
            daily_strain: None,
            athlete_note: None,
            source_name: source.to_owned(),
            recorded_at: date.and_hms(8, 0, 0).unwrap().and_utc().unwrap(),
        }
    }

    /// 23:00 UTC on the evening before `day`.
    fn bedtime(day: CivilDate) -> Timestamp {
        (day - Elapsed::days(1))
            .and_hms(23, 0, 0)
            .unwrap()
            .and_utc()
            .unwrap()
    }

    #[test]
    fn a_night_two_devices_recorded_counts_once_on_the_day_it_ended() {
        let today = CivilDate::from_ymd(2026, 10, 9).unwrap();
        let mut nights: Vec<StoredSleepSession> = (1..=4)
            .map(|back| night("garmin", bedtime(today - Elapsed::days(back)), 8, None))
            .collect();
        // Last night, from a strap and a watch at once: one night, not 14 h.
        nights.push(night("whoop", bedtime(today), 7, None));
        nights.push(night("garmin", bedtime(today), 7, Some(41.0)));
        // An afternoon nap is not a night.
        let mut nap = night(
            "garmin",
            today.and_hms(14, 0, 0).unwrap().and_utc().unwrap(),
            1,
            None,
        );
        nap.is_nap = true;
        nights.push(nap);
        let mornings = vec![
            morning("garmin", today - Elapsed::days(2), 60.0, 47),
            morning("garmin", today - Elapsed::days(1), 58.0, 48),
        ];

        let readings = recovery_readings(
            merge_sleep_sessions(sourced(nights), &Zone::utc()),
            merge_recovery_metrics(sourced(mornings)),
            &Zone::utc(),
            today,
        );

        let sleep = readings.sleep_hours.unwrap();
        assert_eq!(sleep.last, Some(7.0));
        assert_eq!(sleep.prior_mean, Some(8.0));
        // Today has no morning reading, so the night's own HRV stands for it.
        let hrv = readings.hrv_ms.unwrap();
        assert_eq!(hrv.last, Some(41.0));
        assert_eq!(hrv.week_mean, Some(53.0), "two mornings and last night");
        assert_eq!(hrv.prior_mean, None, "two mornings make no baseline");
        // No night but last night's carries its own HRV, so read night-first
        // the days are the same.
        assert_eq!(readings.hrv_ms_by_night, Some(hrv));
        // Resting HR: the night's lowest heart rate fills days with no morning.
        let resting_hr = readings.resting_hr_bpm.unwrap();
        assert_eq!(resting_hr.last, Some(45.0));
        assert_eq!(
            resting_hr.prior_mean,
            Some(f64::from(45 + 45 + 47 + 48) / 4.0)
        );
        // Read night-first, as the sleep tools quote it, every night's own
        // lowest heart rate (45) stands over the mornings' 47 and 48.
        let by_night = readings.resting_hr_bpm_by_night.unwrap();
        assert_eq!(by_night.last, Some(45.0));
        assert_eq!(by_night.prior_mean, Some(45.0));
    }

    #[test]
    fn a_night_belongs_to_the_day_it_ended_on_in_the_athletes_zone() {
        let today = CivilDate::from_ymd(2026, 10, 9).unwrap();
        let nights = || {
            vec![
                // Ends 03:00 UTC on the 9th: 23:00 on the 8th in Toronto.
                night(
                    "garmin",
                    Timestamp::parse_from_rfc3339("2026-10-08T21:00:00Z").unwrap(),
                    6,
                    None,
                ),
                // Ends 11:00 UTC on the 9th: 07:00 on the 9th in Toronto.
                night(
                    "garmin",
                    Timestamp::parse_from_rfc3339("2026-10-09T04:00:00Z").unwrap(),
                    7,
                    None,
                ),
            ]
        };
        let toronto = recovery_readings(
            merge_sleep_sessions(sourced(nights()), &Zone::utc()),
            Vec::new(),
            &Zone::from_name("America/Toronto").unwrap(),
            today,
        );
        assert_eq!(
            toronto.sleep_hours.unwrap().last,
            Some(7.0),
            "two nights, two days"
        );
        // Bucketed on UTC days both land on the 9th, as one 13-hour day.
        let utc = recovery_readings(
            merge_sleep_sessions(sourced(nights()), &Zone::utc()),
            Vec::new(),
            &Zone::utc(),
            today,
        );
        assert_eq!(utc.sleep_hours.unwrap().last, Some(13.0));
    }

    /// WHOOP's data barred from models, Garmin's allowed. No shipped provider
    /// bars measurements today (WHOOP's descriptor redacts only its scores);
    /// this proves the snapshot reads through the per-source gate rather than
    /// around it.
    struct Terms;

    const NEVER_AI: SourcePolicy = SourcePolicy {
        direct: AiUse::Deny,
        by_source: &[],
        other_sources: AiUse::Deny,
    };

    impl ProviderTerms for Terms {
        fn ai_policy(&self, provider: &str) -> Option<&'static SourcePolicy> {
            match provider {
                "whoop" => Some(&NEVER_AI),
                "garmin" => Some(&SourcePolicy::ALLOW_ALL),
                _ => None,
            }
        }

        fn transport_policy(&self, provider: &str) -> Option<TransportPolicy> {
            matches!(provider, "whoop" | "garmin").then_some(TransportPolicy::AnyTransport)
        }
    }

    /// An athlete whose Garmin watch and WHOOP strap both synced the last
    /// seven nights and mornings: Garmin 7 h a night and HRV 55, then 6 h and
    /// 50 last night; WHOOP 9 h and HRV 80 every night.
    async fn athlete_with_two_sources() -> (Arc<RepositoryRegistry>, TenantId, Uuid) {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let user = create_test_user(&format!("nights-{}@example.com", Uuid::new_v4()), None);
        let user_id = repos.users.create(&user).await.unwrap();
        let tenant = TenantId::generate();
        let today = Timestamp::now().utc_date();
        for provider in ["garmin", "whoop"] {
            let data_source_id = repos
                .data_sources
                .upsert_data_source(
                    &tenant,
                    &DataSource {
                        id: String::new(),
                        user_id: user_id.to_string(),
                        provider: provider.to_owned(),
                        device_model: None,
                        software_version: None,
                        source: None,
                        device_type: DeviceType::Watch,
                        original_source_name: None,
                    },
                )
                .await
                .unwrap();
            for back in 0..7 {
                let day = today - Elapsed::days(back);
                let (hours, hrv) = match (provider, back) {
                    ("whoop", _) => (9, 80.0),
                    ("garmin", 0) => (6, 50.0),
                    _ => (7, 55.0),
                };
                let mut session = night(provider, bedtime(day), hours, None);
                session.user_id = user_id.to_string();
                session.data_source_id.clone_from(&data_source_id);
                repos
                    .sleep
                    .upsert_sleep_session(&tenant, &session, Timestamp::now())
                    .await
                    .unwrap();
                let mut reading = morning(provider, day, hrv, 48);
                reading.user_id = user_id.to_string();
                reading.data_source_id.clone_from(&data_source_id);
                repos
                    .recovery
                    .upsert_recovery_metrics(
                        &tenant,
                        &reading,
                        WellnessWriteMode::FullDay,
                        Timestamp::now(),
                    )
                    .await
                    .unwrap();
            }
        }
        (repos, tenant, user_id)
    }

    async fn snapshot(
        repos: &RepositoryRegistry,
        tenant: TenantId,
        user_id: Uuid,
    ) -> AthleteMetrics {
        build_athlete_metrics(
            repos,
            &Terms,
            &AlgorithmConfig::default(),
            &TrainingZonesConfig::default(),
            tenant,
            user_id,
        )
        .await
    }

    #[tokio::test]
    async fn a_ride_held_live_and_in_the_export_trains_on_one_day() {
        let fx = athlete().await;
        fx.cache_strava_twins(3).await;

        let metrics = snapshot(fx.db.repositories(), fx.tenant, fx.user_id).await;

        // The capture sits at midnight UTC of its day and the export past
        // midnight UTC of the next: read as two copies they were two days.
        assert_eq!(metrics.data_days, 1, "one workout, one day");
    }

    #[tokio::test]
    async fn the_snapshot_reads_the_synced_nights_a_model_may_see() {
        let (repos, tenant, user_id) = athlete_with_two_sources().await;

        // An athlete who gave Garmin's AI consent and not WHOOP's: a model
        // read declares its consents, and one that declares none withholds
        // Garmin too (carnet#1157).
        let (metrics, withheld) = ai_read(with_ai_consent(
            BTreeSet::from(["whoop".to_owned()]),
            Box::pin(snapshot(&repos, tenant, user_id)),
        ))
        .await;

        assert!(
            metrics.is_usable(),
            "overnight readings alone make the layer usable"
        );
        assert_eq!(metrics.data_days, 0, "no activity history was needed");
        let sleep = metrics.recovery.sleep_hours.unwrap();
        assert_eq!(sleep.last, Some(6.0), "Garmin's night, not WHOOP's 9 h");
        assert_eq!(sleep.prior_mean, Some(7.0));
        let hrv = metrics.recovery.hrv_ms.unwrap();
        assert_eq!(hrv.last, Some(50.0));
        assert_eq!(hrv.prior_mean, Some(55.0));
        assert_eq!(metrics.recovery.resting_hr_bpm.unwrap().last, Some(48.0));
        // The sleep tools' reading of the same night: its lowest heart rate.
        assert_eq!(
            metrics.recovery.resting_hr_bpm_by_night.unwrap().last,
            Some(45.0)
        );
        assert_eq!(
            withheld.dropped, 14,
            "WHOOP's seven nights and seven mornings"
        );
    }

    #[tokio::test]
    async fn outside_a_model_read_every_source_merges() {
        let (repos, tenant, user_id) = athlete_with_two_sources().await;

        let metrics = snapshot(&repos, tenant, user_id).await;

        // WHOOP ranks first for sleep and recovery, so its values lead the merge.
        assert_eq!(metrics.recovery.sleep_hours.unwrap().last, Some(9.0));
        assert_eq!(metrics.recovery.hrv_ms.unwrap().last, Some(80.0));
    }
}
