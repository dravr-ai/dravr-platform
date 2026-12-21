// ABOUTME: Gives a profile row saved before carnet#2155 the origin of the coach's or app's anchor its threshold mirrors
// ABOUTME: One athlete at a time, scoped to their tenant; the server's one-time pass walks every profile holder

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The one-time repair of mirrored threshold origins (carnet#2155).
//!
//! Before carnet#2155, `set_physiology` mirrored a per-sport anchor onto the
//! profile row's threshold with no provenance, which the row reads as the
//! athlete's own, whoever set the anchor. The anchor table kept the right
//! origin. This gives each row the entry the mirror writes today, for every
//! threshold still holding the number its stored anchor mirrors
//! ([`repair_mirrored_origins`]).

use std::sync::Arc;

use pierre_core::errors::AppResult;
use pierre_core::models::periodization::SportFamily;
use pierre_core::models::{
    MetricProvenance, ProfileTwin, SportAnchor, TenantId, UserPhysiologicalProfile,
};
use uuid::Uuid;

use crate::implementations::physiology_anchors;
use crate::runtime::ToolRuntime;

/// Repair the profile row of `user_id` in `tenant_id`, and answer whether it
/// was written. A user with no profile row, or whose row holds no
/// threshold a coach's or an app's anchor mirrors, is left as it is.
///
/// # Errors
/// Returns a database error when the row or its anchors cannot be read, or
/// the row cannot be written.
pub async fn repair_threshold_origins(
    runtime: &Arc<dyn ToolRuntime>,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<bool> {
    let profiles = &runtime.repos().user_physiological_profile;
    let Some(mut profile) = profiles
        .get_user_physiological_profile(tenant_id, user_id)
        .await?
    else {
        return Ok(false);
    };
    let stored = profiles.list_sport_anchors(tenant_id, user_id).await?;
    if !repair_mirrored_origins(&mut profile, &stored) {
        return Ok(false);
    }
    profiles
        .upsert_user_physiological_profile(tenant_id, user_id, &profile)
        .await?;
    Ok(true)
}

/// The value and the provenance entry the profile row holds for one of its
/// four scalar thresholds, the value in the field's own unit; `None` for
/// critical power and speed, which keep their provenance in the value.
fn scalar_twin(
    profile: &UserPhysiologicalProfile,
    twin: ProfileTwin,
) -> Option<(Option<f64>, Option<&MetricProvenance>)> {
    let entries = &profile.threshold_provenance;
    match twin {
        ProfileTwin::FtpWatts => {
            Some((profile.ftp_watts.map(f64::from), entries.ftp_watts.as_ref()))
        }
        ProfileTwin::ThresholdPaceSecPerKm => Some((
            profile.threshold_pace_sec_per_km,
            entries.threshold_pace_sec_per_km.as_ref(),
        )),
        ProfileTwin::MaxHr => Some((profile.max_hr.map(f64::from), entries.max_hr.as_ref())),
        ProfileTwin::ThresholdHr => Some((
            profile.threshold_hr.map(f64::from),
            entries.threshold_hr.as_ref(),
        )),
        ProfileTwin::CriticalPowerWatts | ProfileTwin::CriticalSpeedMps => None,
    }
}

/// Give a profile row saved before a mirrored threshold kept its origin the
/// origin of the stored twin anchor it was mirrored from (carnet#2155), as
/// `mirror_onto` writes it today. Answers whether anything changed.
///
/// A threshold is repaired only when the row holds it with no entry, which
/// read as the athlete's own, and it is still the number the anchor mirrors:
/// one the athlete changed since with a plain field is theirs, and one an
/// import wrote carries its entry. An anchor the rule gives no entry (the
/// athlete's own, or a test they named) changes nothing.
fn repair_mirrored_origins(profile: &mut UserPhysiologicalProfile, stored: &[SportAnchor]) -> bool {
    // Watts and beats are whole numbers and a pace is the same quotient the
    // mirror computed: any other value is another number.
    const SAME_VALUE: f64 = 1e-6;
    let primary = SportFamily::of(&profile.primary_sport);
    let mut repaired = false;
    for anchor in stored {
        let Some(twin) = anchor.anchor.profile_twin(anchor.sport, primary) else {
            continue;
        };
        let Some((Some(held), None)) = scalar_twin(profile, twin) else {
            continue;
        };
        let mut mirrored = profile.clone();
        physiology_anchors::mirror_onto(&mut mirrored, twin, anchor);
        let Some((Some(value), Some(_))) = scalar_twin(&mirrored, twin) else {
            continue;
        };
        if (value - held).abs() < SAME_VALUE {
            *profile = mirrored;
            repaired = true;
        }
    }
    repaired
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::CivilDate;
    use pierre_core::models::periodization::{AnchorConfidence, AnchorValue};
    use pierre_core::models::{MeasurementKind, SportAnchorName, SportType, COACH_STATED_ORIGIN};

    use super::*;

    /// A `sport` `name` anchor of `value` as `origin` set it, of `kind`, on
    /// 20 November.
    fn anchor_of(
        sport: SportFamily,
        name: SportAnchorName,
        value: f32,
        origin: &str,
        kind: MeasurementKind,
    ) -> SportAnchor {
        SportAnchor {
            sport,
            anchor: name,
            kind,
            value: AnchorValue {
                value,
                low: None,
                high: None,
                origin: Some(origin.to_owned()),
                as_of: CivilDate::from_ymd(2026, 11, 20).ok(),
                method: None,
                confidence: AnchorConfidence::Low,
            },
        }
    }

    /// A ride FTP anchor of 262 W as `origin` set it, of `kind`.
    fn ftp(origin: &str, kind: MeasurementKind) -> SportAnchor {
        anchor_of(SportFamily::Ride, SportAnchorName::Ftp, 262.0, origin, kind)
    }

    /// A rider's profile row holding an FTP of `watts` with no entry.
    fn saved(watts: u32) -> UserPhysiologicalProfile {
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        profile.ftp_watts = Some(watts);
        profile
    }

    #[test]
    fn a_repair_names_only_a_coachs_or_an_apps_still_mirrored_threshold() {
        let mut app = saved(262);
        assert!(
            repair_mirrored_origins(&mut app, &[ftp("wahoo", MeasurementKind::Estimated)]),
            "bug: an app's still-mirrored FTP was not repaired"
        );
        assert_eq!(
            app.threshold_provenance
                .ftp_watts
                .as_ref()
                .and_then(|entry| entry.origin.as_deref()),
            Some("wahoo"),
            "bug: an app's still-mirrored FTP was not given its origin"
        );
        for (what, mut profile, anchor) in [
            (
                "the athlete's own",
                saved(262),
                ftp("athlete", MeasurementKind::Measured),
            ),
            (
                "a test they named",
                saved(262),
                ftp("lab", MeasurementKind::Measured),
            ),
            (
                "changed since",
                saved(250),
                ftp(COACH_STATED_ORIGIN, MeasurementKind::Estimated),
            ),
        ] {
            assert!(
                !repair_mirrored_origins(&mut profile, &[anchor]),
                "bug: {what} was repaired"
            );
            assert!(
                profile.threshold_provenance.ftp_watts.is_none(),
                "bug: {what} was given an origin"
            );
        }
        let mut imported = saved(262);
        imported.threshold_provenance.ftp_watts = Some(MetricProvenance {
            kind: MeasurementKind::Estimated,
            origin: Some("intervals.icu".to_owned()),
            as_of: None,
        });
        assert!(
            !repair_mirrored_origins(
                &mut imported,
                &[ftp(COACH_STATED_ORIGIN, MeasurementKind::Estimated)]
            ),
            "bug: an imported FTP's entry was replaced"
        );
    }

    #[test]
    fn a_repair_reads_a_pace_in_seconds_per_km_and_the_main_sports_heart_rate() {
        // A rider's row: a threshold pace of 250 s/km and a max HR of 190,
        // neither with an entry.
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        profile.threshold_pace_sec_per_km = Some(250.0);
        profile.max_hr = Some(190);
        let run_max_hr = anchor_of(
            SportFamily::Run,
            SportAnchorName::MaxHeartRate,
            190.0,
            COACH_STATED_ORIGIN,
            MeasurementKind::Estimated,
        );
        assert!(
            !repair_mirrored_origins(&mut profile, &[run_max_hr]),
            "bug: a run max HR was read as a rider's profile max HR"
        );
        let threshold_speed = anchor_of(
            SportFamily::Run,
            SportAnchorName::ThresholdSpeed,
            4.0,
            "wahoo",
            MeasurementKind::Estimated,
        );
        let ride_max_hr = anchor_of(
            SportFamily::Ride,
            SportAnchorName::MaxHeartRate,
            190.0,
            COACH_STATED_ORIGIN,
            MeasurementKind::Estimated,
        );
        assert!(
            repair_mirrored_origins(&mut profile, &[threshold_speed, ride_max_hr]),
            "bug: a still-mirrored pace and main-sport max HR were not repaired"
        );
        assert_eq!(
            profile
                .threshold_provenance
                .threshold_pace_sec_per_km
                .as_ref()
                .and_then(|entry| entry.origin.as_deref()),
            Some("wahoo"),
            "bug: an app's 4 m/s was not matched to the row's 250 s/km"
        );
        assert_eq!(
            profile
                .threshold_provenance
                .max_hr
                .as_ref()
                .and_then(|entry| entry.origin.as_deref()),
            Some(COACH_STATED_ORIGIN),
            "bug: the coach's ride max HR on a rider's row was not given its origin"
        );
        assert_eq!(
            (profile.threshold_pace_sec_per_km, profile.max_hr),
            (Some(250.0), Some(190)),
            "bug: the repair moved a threshold's value"
        );
    }
}
