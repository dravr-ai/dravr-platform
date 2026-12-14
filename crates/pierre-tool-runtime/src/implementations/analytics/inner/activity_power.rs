// ABOUTME: A session's power read by dravr-cageux against the athlete's saved FTP: NP, intensity factor and TSS
// ABOUTME: The saved FTP wins over the provider's own figures; without one only the provider's own are reported
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_cageux::config::intelligence::AlgorithmConfig;
use dravr_cageux::metrics::{MetricsCalculator, TssMethod};
use pierre_core::models::{Activity, ActivityBuilder};

/// A session's power, read by cageux against the athlete's saved FTP.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct PowerReading {
    /// Mean power in watts.
    pub(super) average_power: Option<u32>,
    /// Normalized power in watts: the provider's, else from the power stream.
    pub(super) normalized_power: Option<f64>,
    /// The saved FTP, which the intensity factor and TSS read the power
    /// against, even when the provider recorded its own.
    pub(super) ftp_watts: Option<u32>,
    /// The intensity factor against `ftp_watts`; without it, the provider's
    /// own when it recorded one.
    pub(super) intensity_factor: Option<f64>,
    /// The power's TSS against `ftp_watts`; without it, the provider's own
    /// when it recorded one.
    pub(super) training_stress_score: Option<f64>,
}

impl PowerReading {
    /// Whether the session recorded power at all.
    pub(super) const fn has_power(&self) -> bool {
        self.average_power.is_some() || self.normalized_power.is_some()
    }
}

/// Read `activity`'s power against `ftp_watts` through cageux's
/// [`MetricsCalculator`]: normalized power, the intensity factor and TSS.
///
/// The FTP is only ever the athlete's saved one. With it, the intensity
/// factor and TSS read the power against it, even when the provider recorded
/// its own: those read against the provider's FTP and would not match the
/// FTP shown beside them. TSS is kept only when cageux scored it on the
/// power: a session's heart rate or duration never stands in beside an
/// intensity factor read from its power.
///
/// Without it, the power is reported and nothing is read against a
/// threshold, never one the provider recorded or a critical power, which are
/// not the athlete's saved number. Only the provider's own intensity factor
/// and TSS are reported then, as it recorded them.
pub(super) fn read_power(
    activity: &Activity,
    ftp_watts: Option<u32>,
    algorithms: &AlgorithmConfig,
) -> PowerReading {
    // A device reporting 0 W carried no power meter for the session (cageux).
    let average_power = activity.average_power().filter(|watts| *watts > 0);
    let ftp_watts = ftp_watts.filter(|watts| *watts > 0);
    let power = ftp_watts.map(|_| power_alone(activity));
    let scored = power.as_ref().unwrap_or(activity);
    let calculator = MetricsCalculator::new()
        .with_user_data(ftp_watts.map(f64::from), None, None, None, None)
        .with_algorithm_config(algorithms.clone());
    let metrics = calculator.calculate_metrics(scored).ok();
    let normalized_power = metrics
        .as_ref()
        .and_then(|m| m.normalized_power)
        .filter(|watts| *watts > 0.0);
    let read = PowerReading {
        average_power,
        normalized_power,
        ..PowerReading::default()
    };
    if !read.has_power() {
        return read;
    }
    let Some(ftp) = ftp_watts else {
        return PowerReading {
            intensity_factor: activity.intensity_factor().map(f64::from),
            training_stress_score: activity.training_stress_score().map(f64::from),
            ..read
        };
    };
    let training_stress_score = calculator
        .score_tss(scored)
        .ok()
        .filter(|score| matches!(score.method, TssMethod::Power { .. }))
        .map(|score| score.tss);
    PowerReading {
        ftp_watts: Some(ftp),
        intensity_factor: metrics.and_then(|m| m.intensity_factor),
        training_stress_score,
        ..read
    }
}

/// `activity`'s power alone, without the intensity factor and TSS its
/// provider recorded: what cageux reads against the saved FTP.
///
/// cageux's [`MetricsCalculator`] takes a provider's own intensity factor and
/// TSS over reading the power, and cageux's `Activity` has no setter to clear
/// them. So the session is rebuilt from everything its power read takes: the
/// identity, sport and duration, the average and normalized power, and the
/// samples, whose power stream gives the normalized power when it can.
///
/// LIMITATION(registre#2113): `power_alone` copies the fields cageux's power read takes, because cageux's `Activity` cannot clear a provider's recorded IF and TSS.
fn power_alone(activity: &Activity) -> Activity {
    ActivityBuilder::new(
        activity.id(),
        activity.name(),
        activity.sport_type().clone(),
        activity.start_date(),
        activity.duration_seconds(),
        activity.provider(),
    )
    .average_power_opt(activity.average_power())
    .normalized_power_opt(activity.normalized_power())
    .time_series_data_opt(activity.time_series_data().cloned())
    .build()
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Timestamp;
    use pierre_core::models::{SportType, TimeSeriesData};

    use super::*;

    /// An hour's ride, as `build` fills it in.
    fn ride(build: impl FnOnce(ActivityBuilder) -> ActivityBuilder) -> Activity {
        build(ActivityBuilder::new(
            "g",
            "Ride",
            SportType::Ride,
            Timestamp::now(),
            3600,
            "garmin",
        ))
        .build()
    }

    /// The intensity factor of 0.70 and the TSS of 49 a provider scored
    /// against its own FTP of 330 W.
    fn provider_scored(builder: ActivityBuilder) -> ActivityBuilder {
        builder
            .ftp(330)
            .intensity_factor(0.70)
            .training_stress_score(49.0)
    }

    fn read(activity: &Activity, ftp_watts: Option<u32>) -> PowerReading {
        read_power(activity, ftp_watts, &AlgorithmConfig::default())
    }

    #[test]
    fn a_saved_ftp_wins_over_the_providers_own_intensity_factor_and_tss() {
        let power = read(
            &ride(|b| provider_scored(b.normalized_power(231))),
            Some(250),
        );
        assert_eq!(power.ftp_watts, Some(250), "bug: the saved FTP not carried");
        // cageux reads 231 W over the saved 250 W, not the provider's 0.70.
        let factor = power.intensity_factor.expect("an intensity factor");
        assert!(
            (factor - 0.924).abs() < 1e-9,
            "bug: IF {factor} is not the normalized power over the saved FTP"
        );
        // One hour at IF 0.924 is 85 points, not the provider's 49.
        assert_eq!(power.training_stress_score, Some(85.0), "bug: TSS");
    }

    #[test]
    fn a_saved_ftp_reads_the_power_stream_over_the_providers_own_figures() {
        // No summary power: an hour's stream at 240 W is all the power there is.
        let samples = TimeSeriesData {
            timestamps: (0..3600).collect(),
            heart_rate: None,
            power: Some(vec![Some(240); 3600]),
            cadence: None,
            speed: None,
            altitude: None,
            temperature: None,
            gps_coordinates: None,
            distance: None,
            grade_smooth: None,
            moving: None,
        };
        let power = read(
            &ride(|b| provider_scored(b.time_series_data(samples))),
            Some(250),
        );
        let normalized = power.normalized_power.expect("NP from the stream");
        assert!((normalized - 240.0).abs() < 1e-6, "bug: NP {normalized}");
        let factor = power.intensity_factor.expect("an intensity factor");
        assert!(
            (factor - 0.96).abs() < 1e-6,
            "bug: IF {factor} is not the stream's NP over the saved FTP"
        );
        // One hour at IF 0.96 is 92 points.
        assert_eq!(power.training_stress_score, Some(92.0), "bug: TSS");
    }

    #[test]
    fn without_a_saved_ftp_the_providers_own_intensity_factor_and_tss_stand() {
        let power = read(&ride(|b| provider_scored(b.normalized_power(231))), None);
        assert_eq!(power.ftp_watts, None, "bug: an FTP no one saved");
        let factor = power.intensity_factor.expect("the provider's IF");
        assert!(
            (factor - 0.70).abs() < 1e-6,
            "bug: the provider's IF 0.70 did not stand: {factor}"
        );
        assert_eq!(
            power.training_stress_score,
            Some(49.0),
            "bug: the provider's TSS did not stand"
        );

        // Nor is the power read against the FTP the provider recorded.
        let power = read(&ride(|b| b.normalized_power(231).ftp(330)), None);
        assert_eq!(
            (power.intensity_factor, power.training_stress_score),
            (None, None),
            "bug: the power read against the provider's FTP"
        );
    }
}
