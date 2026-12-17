// ABOUTME: One session's training stress as training load counts it, with the intensity factor it stands on
// ABOUTME: Scored on the figures the activity store keeps, so a listed session and its day's load give one TSS
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_cageux::config::intelligence::AlgorithmConfig;
use dravr_cageux::metrics::{MetricsCalculator, TssMethod};
use dravr_cageux::models::activity::Activity;

use crate::training_history_compute::AthleteInputs;

/// A session's training stress as training load counts it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionStress {
    /// The TSS the session adds to its day.
    pub training_stress_score: f64,
    /// The intensity factor that TSS stands on: the power over the threshold
    /// it was scored against, or the provider's own beside the provider's
    /// TSS. `None` when the session was scored on its heart rate, its pace,
    /// the athlete's rating or its duration, which read no power.
    pub intensity_factor: Option<f64>,
}

impl SessionStress {
    /// `activity`'s stress against the athlete's thresholds, by the rule that
    /// scores every session of a training load
    /// ([`MetricsCalculator::score_tss`]); `None` when no rule can score it,
    /// and the load leaves it out.
    ///
    /// The session is read without its recorded samples
    /// ([`Activity::without_samples`]): the store a training load reads keeps
    /// none, so a figure only they could give is not one the load counts.
    #[must_use]
    pub fn of(
        activity: &Activity,
        inputs: AthleteInputs,
        algorithms: &AlgorithmConfig,
    ) -> Option<Self> {
        let calculator = MetricsCalculator::new()
            .with_user_data(
                inputs.ftp_watts,
                inputs.lthr,
                inputs.max_hr,
                inputs.resting_hr,
                inputs.weight_kg,
            )
            .with_critical_power(inputs.critical_power_watts)
            .with_threshold_pace(inputs.threshold_pace_s_per_km)
            .with_algorithm_config(algorithms.clone());
        Self::scored_by(&calculator, &activity.clone().without_samples())
    }

    fn scored_by(calculator: &MetricsCalculator, stored: &Activity) -> Option<Self> {
        let score = calculator.score_tss(stored).ok()?;
        let reads_power = match score.method {
            TssMethod::Power { .. } | TssMethod::Provider => true,
            TssMethod::Pieces { .. } => stored.pieces().iter().all(|piece| {
                Self::scored_by(calculator, piece)
                    .is_some_and(|stress| stress.intensity_factor.is_some())
            }),
            _ => false,
        };
        let intensity_factor = calculator
            .calculate_metrics(stored)
            .ok()
            .and_then(|metrics| metrics.intensity_factor)
            .filter(|_| reads_power);
        Some(Self {
            training_stress_score: score.tss,
            intensity_factor,
        })
    }
}

#[cfg(test)]
mod tests {
    use dravr_cageux::models::activity::{ActivityBuilder, TimeSeriesData};
    use dravr_cageux::models::sport::SportType;
    use dravr_cageux::training_load::TrainingLoadCalculator;
    use dravr_tronc::dates::{Elapsed, Timestamp, Zone};

    use super::*;

    const RIDER: AthleteInputs = AthleteInputs {
        ftp_watts: Some(250.0),
        lthr: Some(160.0),
        max_hr: Some(190.0),
        resting_hr: Some(50.0),
        weight_kg: None,
        critical_power_watts: None,
        threshold_pace_s_per_km: None,
    };

    /// `minutes` of riding from `at`, as `build` fills it in.
    fn ride(
        at: Timestamp,
        minutes: u64,
        build: impl FnOnce(ActivityBuilder) -> ActivityBuilder,
    ) -> Activity {
        let id = format!("ride-{minutes}");
        build(ActivityBuilder::new(
            id,
            "Ride",
            SportType::Ride,
            at,
            minutes * 60,
            "garmin",
        ))
        .build()
    }

    /// `activity`'s stress, which its day's load must hold too.
    fn stress(activity: &Activity) -> SessionStress {
        let algorithms = AlgorithmConfig::default();
        let stress = SessionStress::of(activity, RIDER, &algorithms).expect("a score");
        let calculator = TrainingLoadCalculator::from_config(
            algorithms,
            Zone::utc().date_at(activity.start_date()),
        );
        let day: Vec<f64> = RIDER
            .daily_tss(calculator, &[activity.clone().without_samples()])
            .into_values()
            .collect();
        assert_eq!(
            day,
            [stress.training_stress_score],
            "bug: the day's load counts another TSS than the session's"
        );
        stress
    }

    fn close(value: Option<f64>, expected: f64, what: &str) {
        let value = value.unwrap_or_else(|| panic!("bug: {what}: none"));
        assert!((value - expected).abs() < 1e-3, "bug: {what}: {value}");
    }

    #[test]
    fn a_ride_has_the_tss_of_the_saved_ftp_and_not_its_providers() {
        let now = Timestamp::now();
        let scored = stress(&ride(now, 60, |b| {
            b.normalized_power(231)
                .ftp(330)
                .intensity_factor(0.70)
                .training_stress_score(49.0)
        }));
        close(Some(scored.training_stress_score), 85.0, "TSS");
        close(scored.intensity_factor, 0.924, "intensity factor");
    }

    #[test]
    fn a_ride_in_pieces_has_their_sum_and_the_factor_that_gives_it() {
        let start = Timestamp::now() - Elapsed::hours(5);
        let mut session = ride(start, 65, |b| b.normalized_power(280));
        session.extend_with_piece(&ride(start + Elapsed::minutes(66), 60, |b| {
            b.normalized_power(150)
        }));
        let scored = stress(&session);
        close(Some(scored.training_stress_score), 172.0, "TSS");
        close(scored.intensity_factor, 0.9083, "intensity factor");
    }

    #[test]
    fn a_session_scored_on_its_heart_rate_shows_no_factor_beside_it() {
        // 3 h 15 ridden of 4 h at ((127 − 50) / 110)² = 0.49.
        let now = Timestamp::now();
        let scored = stress(&ride(now, 240, |b| {
            b.average_heart_rate(127)
                .moving_time_seconds(11_700)
                .intensity_factor(0.55)
        }));
        close(Some(scored.training_stress_score), 159.25, "TSS");
        assert_eq!(
            scored.intensity_factor, None,
            "bug: the provider's factor beside a TSS it does not give"
        );
    }

    #[test]
    fn samples_the_store_does_not_keep_change_nothing() {
        // An average of 200 W recorded, and samples that would give 240 W.
        let now = Timestamp::now();
        let samples = TimeSeriesData {
            timestamps: (0..3_600).collect(),
            heart_rate: None,
            power: Some(vec![Some(240); 3_600]),
            cadence: None,
            speed: None,
            altitude: None,
            temperature: None,
            gps_coordinates: None,
            distance: None,
            grade_smooth: None,
            moving: None,
        };
        let scored = stress(&ride(now, 60, |b| {
            b.average_power(200).time_series_data(samples)
        }));
        close(Some(scored.training_stress_score), 64.0, "TSS");
        close(scored.intensity_factor, 0.8, "intensity factor");
    }

    #[test]
    fn a_run_nothing_can_score_has_none() {
        let run = ActivityBuilder::new(
            "run",
            "Run",
            SportType::Run,
            Timestamp::now(),
            3_600,
            "garmin",
        )
        .build();
        assert_eq!(
            SessionStress::of(&run, RIDER, &AlgorithmConfig::default()),
            None,
            "bug: the load leaves this run out"
        );
    }
}
