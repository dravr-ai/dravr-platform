// ABOUTME: What the activity analysis says of a session: its figures in words, its effort, and its pieces
// ABOUTME: Names what each intensity factor and TSS was read against, and why a power was read against nothing
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_cageux::config::intelligence::AlgorithmConfig;
use dravr_cageux::key_session::HARD_INTENSITY_FACTOR;
use dravr_cageux::physiological_constants::business_thresholds::{
    ACHIEVEMENT_DISTANCE_THRESHOLD_KM, ACHIEVEMENT_ELEVATION_THRESHOLD_M,
};
use dravr_cageux::riding_time;
use dravr_cageux::zones::{HrIntensity, HrZones};
use pierre_config::constants::units::METERS_PER_KM;
use pierre_core::models::Activity;
use pierre_fitness_compute::{read_power, PowerReading};

/// Why a session's power is not read against a threshold.
pub(super) const FTP_UNAVAILABLE: &str =
    "the athlete's FTP is not saved (set_physiology), so no intensity \
                               factor or TSS is read against it; any shown are the provider's \
                               own; never assume one";

/// Why a session off the bike has its power read against nothing.
pub(super) const FTP_IS_THE_BIKES: &str = "the FTP an athlete saves is the bike's, and no other \
                                           sport's power is read against it; any intensity \
                                           factor or TSS shown is the provider's own; never \
                                           assume a threshold";

/// Generate insights and recommendations from activity data
///
/// The session's intensity is graded from its power when it was read against
/// the athlete's FTP: an intensity factor of cageux's
/// [`HARD_INTENSITY_FACTOR`] or more is a high-intensity effort. Otherwise
/// its average heart rate is read against the athlete's own zones: zone 4 or
/// above is one. Without either, power and heart rate are reported but not
/// graded.
pub(super) fn generate_activity_insights(
    activity: &Activity,
    power: &PowerReading,
    hr_zones: Option<&HrZones>,
) -> (Vec<String>, Vec<&'static str>) {
    let mut insights = Vec::new();
    let mut recommendations = Vec::new();

    // Analyze distance
    if let Some(distance) = activity.distance_meters() {
        let km = distance / METERS_PER_KM;
        insights.push(format!("Activity covered {km:.2} km"));
        if km > ACHIEVEMENT_DISTANCE_THRESHOLD_KM {
            recommendations.push("Great long-distance effort! Ensure proper recovery time");
        }
    }

    // Analyze elevation
    if let Some(elevation) = activity.elevation_gain() {
        insights.push(format!("Total elevation gain: {elevation:.0} meters"));
        if elevation > ACHIEVEMENT_ELEVATION_THRESHOLD_M {
            recommendations.push("Significant elevation - consider targeted hill training");
        }
    }

    // Analyze heart rate
    let average_heart_rate = activity.average_heart_rate();
    if let Some(avg_hr) = average_heart_rate {
        insights.push(format!("Average heart rate: {avg_hr} bpm"));
    }
    let hard_by_heart_rate = average_heart_rate.is_some_and(|avg_hr| {
        let bpm = u16::try_from(avg_hr).unwrap_or(u16::MAX);
        hr_zones.is_some_and(|zones| zones.intensity(bpm) >= HrIntensity::Hard)
    });

    // Analyze power
    if let Some(watts) = power.average_power {
        insights.push(format!("Average power: {watts} W"));
    }
    if let Some(watts) = power.normalized_power {
        insights.push(format!("Normalized power: {watts:.0} W"));
    }
    // Against the saved FTP when the session is read against it; otherwise
    // the provider's own, or a session in pieces not all read one way.
    let read_against = match power.ftp_watts {
        Some(ftp) => format!(" against the saved FTP of {ftp} W"),
        None if activity.pieces().is_empty() => ", as the provider recorded it".to_owned(),
        None => ", over the whole session".to_owned(),
    };
    if let Some(factor) = power.intensity_factor {
        insights.push(format!("Intensity factor: {factor:.2}{read_against}"));
    }
    if let Some(tss) = power.training_stress_score {
        insights.push(format!("Training stress score: {tss:.0}{read_against}"));
    }

    // Power read against the saved FTP grades the effort; heart rate
    // otherwise, never a provider's figure read against its own FTP.
    let hard = power
        .intensity_factor
        .filter(|_| power.ftp_watts.is_some())
        .map_or(hard_by_heart_rate, |factor| factor >= HARD_INTENSITY_FACTOR);
    if hard {
        recommendations.push("High-intensity effort detected - monitor recovery");
    }

    // Analyze calories
    if let Some(calories) = activity.calories() {
        insights.push(format!("Calories burned: {calories}"));
    }

    (insights, recommendations)
}

/// Why the session's power is not read against an FTP; `None` when it can be,
/// or when the session recorded no power.
///
/// The saved FTP is the bike's, so a ride without one is told to save it, and
/// no other sport is: saving it would change nothing about a run.
pub(super) fn ftp_unavailable_reason(
    activity: &Activity,
    power: &PowerReading,
    ftp_watts: Option<u32>,
) -> Option<String> {
    if !power.recorded {
        return None;
    }
    if !activity.sport_type().is_cycling() {
        return Some(FTP_IS_THE_BIKES.to_owned());
    }
    let saved = ftp_watts.is_some_and(|watts| watts > 0);
    (!saved).then(|| FTP_UNAVAILABLE.to_owned())
}

/// What a session recorded in pieces is the sum of, one line a piece; none
/// for a session in one recording.
///
/// The session has no normalized power of its own, so the reader sees each
/// piece's, and when `session_tss` is the pieces' sum the first line says so:
/// a recording of the whole session can have given it another.
pub(super) fn piece_insights(
    activity: &Activity,
    session_tss: Option<f64>,
    ftp_watts: Option<u32>,
    algorithms: &AlgorithmConfig,
) -> Vec<String> {
    let pieces = activity.pieces();
    if pieces.is_empty() {
        return Vec::new();
    }
    let readings: Vec<PowerReading> = pieces
        .iter()
        .map(|piece| read_power(piece, ftp_watts, algorithms))
        .collect();
    let sum: Option<f64> = readings
        .iter()
        .map(|power| power.training_stress_score)
        .sum();
    let summed = sum
        .zip(session_tss)
        .is_some_and(|(sum, session)| (sum - session).abs() < 0.5);
    let mut lines = vec![format!(
        "Recorded in {} pieces{}",
        pieces.len(),
        if summed {
            ", each scored on its own and summed"
        } else {
            ""
        }
    )];
    lines.extend(
        pieces
            .iter()
            .zip(readings)
            .enumerate()
            .map(|(index, (piece, power))| {
                let minutes = riding_time::riding_seconds(piece) / 60;
                let mut figures = vec![format!("Piece {}: {minutes} min", index + 1)];
                if let Some(watts) = power.normalized_power {
                    figures.push(format!("normalized power {watts:.0} W"));
                } else if let Some(watts) = power.average_power {
                    figures.push(format!("average power {watts} W"));
                }
                if let Some(tss) = power.training_stress_score {
                    figures.push(format!("training stress score {tss:.0}"));
                }
                figures.join(", ")
            }),
    );
    lines
}
