// ABOUTME: A session's power read by dravr-cageux against the athlete's saved FTP: NP, intensity factor and TSS
// ABOUTME: The one reading the activity analysis, the snapshot and the intervals export share, so a session has one of each
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_cageux::config::intelligence::AlgorithmConfig;
use dravr_cageux::metrics::{MetricsCalculator, TssMethod, TssScore};
use dravr_cageux::models::activity::Activity;

/// A session's power, read by cageux against the athlete's saved FTP.
#[derive(Debug, Default, Clone, Copy)]
pub struct PowerReading {
    /// Whether the session recorded power at all.
    pub recorded: bool,
    /// Mean power in watts; `None` for a session recorded in pieces whose
    /// power is each piece's own ([`Activity::power_is_the_sessions`]).
    pub average_power: Option<u32>,
    /// Normalized power in watts: the provider's, else from the power stream;
    /// `None` where [`Self::average_power`] is.
    pub normalized_power: Option<f64>,
    /// The saved FTP, when the intensity factor and TSS read the power
    /// against it; `None` when they are the provider's own, or absent.
    pub ftp_watts: Option<u32>,
    /// The intensity factor against `ftp_watts`; without it, the provider's
    /// own when it recorded one.
    pub intensity_factor: Option<f64>,
    /// The power's TSS against `ftp_watts`; without it, the provider's own
    /// when it recorded one.
    pub training_stress_score: Option<f64>,
}

/// Read `activity`'s power against `ftp_watts` through cageux's
/// [`MetricsCalculator`]: normalized power, the intensity factor and TSS.
///
/// The FTP is only ever the athlete's saved one, the bike's, and cageux
/// decides whether the session is scored against it, as it does for training
/// load: a ride's normalized power is, ahead of the TSS its provider
/// recorded; a ride with average power alone keeps the provider's TSS when it
/// has one; no other sport's power ever is. A TSS is kept only when it comes
/// from the power or the provider: a session's heart rate or duration never
/// stands in beside an intensity factor read from its power.
///
/// A session not scored against the saved FTP, or an athlete without one, is
/// never read against a threshold they did not save: not the FTP the provider
/// recorded, nor a critical power. Only the provider's own intensity factor
/// and TSS are reported then, as it recorded them.
///
/// A session recorded in pieces ([`Activity::pieces`]) has its pieces' TSS
/// summed, and the intensity factor that gives that sum, when each of them is
/// scored one of those two ways.
#[must_use]
pub fn read_power(
    activity: &Activity,
    ftp_watts: Option<u32>,
    algorithms: &AlgorithmConfig,
) -> PowerReading {
    let calculator = MetricsCalculator::new()
        .with_user_data(ftp_watts.map(f64::from), None, None, None, None)
        .with_algorithm_config(algorithms.clone());
    let metrics = calculator.calculate_metrics(activity).ok();
    let normalized_power = metrics
        .as_ref()
        .and_then(|m| m.normalized_power)
        .filter(|watts| *watts > 0.0);
    let pieces = activity.pieces();
    let one_power = activity.power_is_the_sessions();
    let average_power = measured_average(activity).filter(|_| one_power);
    let read = PowerReading {
        recorded: average_power.is_some()
            || normalized_power.is_some()
            || pieces
                .iter()
                .any(|piece| read_power(piece, None, algorithms).recorded),
        average_power,
        normalized_power,
        ..PowerReading::default()
    };
    if !read.recorded {
        return read;
    }

    let score = |recording: &Activity| calculator.score_tss(recording).ok();
    if one_power {
        return match score(activity) {
            Some(score) if score.method.reads_profile_ftp() => PowerReading {
                ftp_watts,
                intensity_factor: metrics.and_then(|m| m.intensity_factor),
                training_stress_score: Some(score.tss),
                ..read
            },
            _ => PowerReading {
                intensity_factor: activity.intensity_factor().map(f64::from),
                training_stress_score: activity.training_stress_score().map(f64::from),
                ..read
            },
        };
    }
    let reported =
        |score: TssScore| score.method.reads_profile_ftp() || score.method == TssMethod::Provider;
    score(activity)
        .filter(|session| {
            reported(*session)
                || pieces
                    .iter()
                    .all(|piece| score(piece).is_some_and(reported))
        })
        .map_or(read, |session| PowerReading {
            ftp_watts: ftp_watts.filter(|_| session.method.reads_profile_ftp()),
            intensity_factor: metrics.and_then(|m| m.intensity_factor),
            training_stress_score: Some(session.tss),
            ..read
        })
}

/// The session's mean power; `None` for a device reporting 0 W, which carried
/// no power meter for it (cageux).
fn measured_average(activity: &Activity) -> Option<u32> {
    activity.average_power().filter(|watts| *watts > 0)
}

#[cfg(test)]
mod tests {
    use dravr_cageux::models::activity::{ActivityBuilder, TimeSeriesData};
    use dravr_cageux::models::sport::SportType;
    use dravr_tronc::dates::{Elapsed, Timestamp};

    use super::*;

    /// An hour of `sport`, as `build` fills it in.
    fn hour_of(
        sport: SportType,
        build: impl FnOnce(ActivityBuilder) -> ActivityBuilder,
    ) -> Activity {
        build(ActivityBuilder::new(
            "g",
            "Session",
            sport,
            Timestamp::now(),
            3600,
            "garmin",
        ))
        .build()
    }

    /// An hour's ride, as `build` fills it in.
    fn ride(build: impl FnOnce(ActivityBuilder) -> ActivityBuilder) -> Activity {
        hour_of(SportType::Ride, build)
    }

    /// Assert `power` carries the figures [`provider_scored`] records and
    /// names no FTP of the athlete's beside them.
    fn assert_the_providers_stand(power: &PowerReading, what: &str) {
        assert_eq!(power.ftp_watts, None, "bug: {what}: an FTP named");
        let factor = power.intensity_factor.expect("the provider's IF");
        assert!(
            (factor - 0.70).abs() < 1e-6,
            "bug: {what}: the provider's IF 0.70 did not stand: {factor}"
        );
        assert_eq!(
            power.training_stress_score,
            Some(49.0),
            "bug: {what}: the provider's TSS did not stand"
        );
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
        assert_the_providers_stand(&power, "no FTP saved");

        // Nor is the power read against the FTP the provider recorded.
        let power = read(&ride(|b| b.normalized_power(231).ftp(330)), None);
        assert_eq!(
            (power.intensity_factor, power.training_stress_score),
            (None, None),
            "bug: the power read against the provider's FTP"
        );
    }

    #[test]
    fn a_runs_provider_tss_stands_over_the_saved_cycling_ftp() {
        let run = hour_of(SportType::Run, |b| provider_scored(b.normalized_power(231)));
        assert_the_providers_stand(&read(&run, Some(250)), "a run");

        // With a TSS and no intensity factor recorded, none is read against
        // the bike's FTP beside it.
        let run = hour_of(SportType::Run, |b| {
            b.normalized_power(231).training_stress_score(49.0)
        });
        let power = read(&run, Some(250));
        assert_eq!(
            (
                power.ftp_watts,
                power.intensity_factor,
                power.training_stress_score
            ),
            (None, None, Some(49.0)),
            "bug: an intensity factor against another FTP than the TSS"
        );
    }

    #[test]
    fn a_run_is_never_read_against_the_saved_cycling_ftp() {
        // Against the bike's 250 W it would be IF 0.924 and 85 TSS.
        let run = hour_of(SportType::Run, |b| b.normalized_power(231));
        let power = read(&run, Some(250));
        assert!(power.recorded, "bug: the run's power lost");
        assert_eq!(
            power.normalized_power,
            Some(231.0),
            "bug: the run's power lost"
        );
        assert_eq!(
            (
                power.ftp_watts,
                power.intensity_factor,
                power.training_stress_score
            ),
            (None, None, None),
            "bug: a run read against the bike's FTP"
        );
    }

    #[test]
    fn a_ride_with_average_power_alone_keeps_the_providers_figures() {
        let average_only = |b: ActivityBuilder| b.average_power(210);
        assert_the_providers_stand(
            &read(&ride(|b| provider_scored(average_only(b))), Some(250)),
            "average power alone",
        );
        // Without a TSS recorded: (210 / 250)² x 100 = 70.6, 71, at IF 0.84.
        let power = read(&ride(average_only), Some(250));
        assert_eq!(power.ftp_watts, Some(250), "bug: the saved FTP not named");
        let factor = power.intensity_factor.expect("an intensity factor");
        assert!((factor - 0.84).abs() < 1e-9, "bug: IF {factor}");
        assert_eq!(power.training_stress_score, Some(71.0), "bug: TSS");
    }

    /// A ride recorded in two pieces: 65 min at 280 W, then 60 min as `easy`
    /// fills it in.
    fn split_ride(easy: impl FnOnce(ActivityBuilder) -> ActivityBuilder) -> Activity {
        let start = Timestamp::now() - Elapsed::hours(5);
        let part = |id: &str, at: Timestamp, minutes: u64| {
            ActivityBuilder::new(id, "Ride", SportType::Ride, at, minutes * 60, "garmin")
        };
        let mut session = part("hard", start, 65).normalized_power(280).build();
        session.extend_with_piece(&easy(part("easy", start + Elapsed::minutes(66), 60)).build());
        session
    }

    #[test]
    fn a_ride_in_pieces_has_their_tss_summed_and_no_power_of_its_own() {
        // 136 + 36 = 172 at the IF that gives it over 125 min:
        // √(172 is 1.2544 x 65 + 0.36 x 60, over 125) = 0.908.
        let power = read(&split_ride(|b| b.normalized_power(150)), Some(250));
        assert!(power.recorded, "bug: the pieces' power lost");
        assert_eq!(power.ftp_watts, Some(250), "bug: the saved FTP not named");
        assert_eq!(power.training_stress_score, Some(172.0), "bug: TSS");
        let factor = power.intensity_factor.expect("an intensity factor");
        assert!((factor - 0.9083).abs() < 1e-4, "bug: IF {factor}");
        assert_eq!(
            (power.average_power, power.normalized_power),
            (None, None),
            "bug: one piece's power passed for the session's"
        );

        // A piece the provider scored sums with one read on the saved FTP,
        // and the sum names no FTP.
        let mixed = read(&split_ride(|b| b.training_stress_score(40.0)), Some(250));
        assert_eq!(
            (mixed.ftp_watts, mixed.training_stress_score),
            (None, Some(176.0)),
            "bug: 136 + 40"
        );

        // A piece only a heart rate or a duration could score: this reading
        // has neither, so it gives no sum rather than another than the load's.
        let partial = read(&split_ride(|b| b.average_heart_rate(140)), Some(250));
        assert_eq!(
            (partial.ftp_watts, partial.training_stress_score),
            (None, None),
            "bug: a sum the training load does not read"
        );
    }

    #[test]
    fn a_ride_whose_power_cannot_be_scored_shows_the_providers_figures() {
        // Normalized power configured, and only an average recorded.
        let normalized_only = AlgorithmConfig {
            tss: "normalized_power".to_owned(),
            ..AlgorithmConfig::default()
        };
        let power = read_power(
            &ride(|b| provider_scored(b.average_power(210))),
            Some(250),
            &normalized_only,
        );
        assert_the_providers_stand(&power, "no normalized power");
    }
}
