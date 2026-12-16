// ABOUTME: The athlete's anchor a session's targets are written on, as a plan week stores it beside the day
// ABOUTME: Its kind, the athlete's own statement kept apart from it, so a build that knows only measured and estimated still reads it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The anchor a session sits on (carnet#1496, carnet#2094).
//!
//! A plan week stores each measured day's anchor ([`TargetAnchor`]) in its
//! `days_json`, and a week is decoded whole: a day one build cannot decode
//! costs another build the whole week. So the athlete's own statement
//! ([`MeasurementKind::Stated`]) is stored in a key of its own beside the
//! kind, which an older build ignores, rather than as a kind it cannot read.

use dravr_cageux::periodization::{AnchorValue, RelativeIntensity, SportFamily, WorkoutStep};
use schemars::{Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};

use super::measurement::MeasurementKind;
use super::sport_anchors::{HeldAnchors, SportAnchorName};
use super::SportType;

/// The athlete's anchor a session's targets are written on, as it stood when
/// the session was measured: what a notice about the session names ("FTP
/// 285 W from intervals.icu"), with how far to trust it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TargetAnchor {
    /// The sport family the session is in: a speed anchor reads as pace per
    /// kilometre on the run and per 100 m in the pool. Absent on an anchor
    /// stored before the field existed, which still has to decode: a plan
    /// week is read whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sport: Option<SportFamily>,
    /// Which anchor the targets are a percentage of.
    pub anchor: SportAnchorName,
    // Never `MeasurementKind::Stated`: a plan week is read whole, and a
    // build that knows only measured and estimated must still read one
    // written here, so that kind is kept apart, in `stated`
    // (`reading_kind` joins the two).
    /// Measured by a named test, or estimated: an estimate reads as one
    /// whatever its confidence. Absent when the anchor is the athlete's own
    /// stated number (`stated`), or was stored before kinds were recorded,
    /// which reads as an estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "recorded_kind_schema")]
    pub kind: Option<MeasurementKind>,
    /// Whether the anchor is a number the athlete stated as their own, which
    /// reads as that number.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stated: bool,
    /// Its value with range, origin, day, method and confidence.
    #[serde(flatten)]
    pub value: AnchorValue,
    /// Whether the conversions between this sport's anchors (MAP to CP, CP
    /// to FTP, `vVO2max` to CS) were the athlete's own rather than the
    /// default ratios.
    pub own_conversions: bool,
}

/// The wire shape of [`TargetAnchor::kind`]: `measured`, `estimated` or
/// `null`. `stated` is the key beside it, never a value of this one, so the
/// schema does not advertise it.
fn recorded_kind_schema(_: &mut SchemaGenerator) -> Schema {
    schemars::json_schema!({
        "type": ["string", "null"],
        "enum": [
            MeasurementKind::Measured.as_str(),
            MeasurementKind::Estimated.as_str(),
            null
        ],
    })
}

impl TargetAnchor {
    /// The kind the anchor reads with: [`MeasurementKind::Stated`] when the
    /// athlete stated it as their own number, else the kind it records.
    #[must_use]
    pub const fn reading_kind(&self) -> Option<MeasurementKind> {
        if self.stated {
            Some(MeasurementKind::Stated)
        } else {
            self.kind
        }
    }
}

/// The anchor `steps` for `sport` are written on, with its kind.
///
/// It is the basis of the first step whose target is a percentage of an
/// anchor, when the athlete holds that anchor in the sport's family. `None`
/// for a sport no family covers, or targets that name no anchor the athlete
/// holds.
#[must_use]
pub fn target_anchor(
    steps: &[WorkoutStep],
    sport: &SportType,
    anchors: &HeldAnchors,
) -> Option<TargetAnchor> {
    let family = SportFamily::of(sport)?;
    let held = anchors.values().for_family(family);
    let name =
        steps
            .iter()
            .find_map(|step| match RelativeIntensity::parse(&step.target_zone)? {
                RelativeIntensity::Percent {
                    threshold: Some(basis),
                    ..
                } => SportAnchorName::of_basis(basis),
                _ => None,
            })?;
    let kind = anchors.kind(family, name);
    let stated = kind == Some(MeasurementKind::Stated);
    Some(TargetAnchor {
        sport: Some(family),
        anchor: name,
        kind: kind.filter(|_| !stated),
        stated,
        value: name.get(held)?.clone(),
        own_conversions: !held.ratios().defaults_only,
    })
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use dravr_cageux::periodization::AnchorConfidence;
    use dravr_tronc::dates::CivilDate;
    use uuid::Uuid;

    use super::*;
    use crate::models::sport_anchors::held_anchors;
    use crate::models::{SportAnchor, UserPhysiologicalProfile};

    type TestResult = Result<(), Box<dyn Error>>;

    fn stored(sport: SportFamily, anchor: SportAnchorName, value: f32) -> SportAnchor {
        SportAnchor {
            sport,
            anchor,
            kind: MeasurementKind::Measured,
            value: AnchorValue {
                value,
                low: Some(value * 0.95),
                high: Some(value * 1.05),
                origin: Some("lab".to_owned()),
                as_of: CivilDate::from_ymd(2026, 11, 1).ok(),
                method: Some("ramp_peak".to_owned()),
                confidence: AnchorConfidence::High,
            },
        }
    }

    fn step(target: &str) -> WorkoutStep {
        WorkoutStep {
            label: "Work".to_owned(),
            duration_seconds: 30,
            distance_meters: None,
            target_zone: target.to_owned(),
            repeat: 1,
            repeat_group: None,
            note: None,
        }
    }

    #[test]
    fn the_recorded_kind_advertises_only_what_it_can_carry() -> TestResult {
        let schema = schemars::schema_for!(TargetAnchor);
        let advertised = serde_json::to_value(&schema)?;
        let values: Vec<&str> = advertised["properties"]["kind"]["enum"]
            .as_array()
            .ok_or("the kind property lists its values")?
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(
            values,
            ["measured", "estimated"],
            "bug: the schema offers a kind the field never holds: {advertised}"
        );
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        profile.ftp_watts = Some(250);
        let steps = [step("50% FTP")];
        let stated = target_anchor(&steps, &SportType::Ride, &held_anchors(&profile, &[]))
            .ok_or("stated")?;
        assert_eq!(
            serde_json::to_value(&stated)?.get("kind"),
            None,
            "bug: a stated anchor wrote `stated` into the kind key an older build cannot read"
        );
        Ok(())
    }

    #[test]
    fn an_anchor_stored_before_it_named_its_sport_still_decodes() -> TestResult {
        // The shape the per-sport anchors release stored in days_json: a plan
        // week is decoded whole, so one undecodable day would cost the week.
        let stored = serde_json::json!({
            "anchor": "ftp", "value": 285.0, "origin": "athlete",
            "confidence": "low", "own_conversions": false
        });
        let anchor: TargetAnchor = serde_json::from_value(stored)?;
        assert_eq!(
            anchor.sport, None,
            "bug: a missing sport must read as unknown"
        );
        assert_eq!(
            anchor.anchor,
            SportAnchorName::Ftp,
            "bug: the stored anchor name decoded as another anchor"
        );
        assert_eq!(
            anchor.reading_kind(),
            None,
            "bug: an anchor stored before kinds were reads as the athlete's statement"
        );
        Ok(())
    }

    #[test]
    fn a_session_names_the_held_anchor_its_targets_are_written_on() -> TestResult {
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        profile.ftp_watts = Some(285);
        let row_only = held_anchors(&profile, &[]);
        let steps = [step("Z2"), step("100-110% MAP"), step("50% FTP")];
        assert_eq!(
            target_anchor(&steps, &SportType::Ride, &row_only),
            None,
            "bug: a session named an anchor although the first its targets name, MAP, is not held"
        );

        let held = held_anchors(
            &profile,
            &[stored(SportFamily::Ride, SportAnchorName::Map, 380.0)],
        );
        let anchor = target_anchor(&steps, &SportType::GravelRide, &held).ok_or("MAP anchor")?;
        assert_eq!(
            anchor.anchor,
            SportAnchorName::Map,
            "bug: the session names an anchor other than the first its targets are written on"
        );
        assert!(
            (anchor.value.value - 380.0).abs() < f32::EPSILON,
            "bug: the session's anchor is not the stored MAP's value"
        );
        assert_eq!(
            anchor.kind,
            Some(MeasurementKind::Measured),
            "bug: the anchor a session sits on drops the stored anchor's kind"
        );
        assert!(
            !anchor.own_conversions,
            "bug: MAP alone states one end of no ratio, yet the conversions read as the athlete's own"
        );

        let ftp_steps = [step("119% FTP")];
        let ftp = target_anchor(&ftp_steps, &SportType::Ride, &row_only).ok_or("FTP anchor")?;
        assert_eq!(
            ftp.anchor,
            SportAnchorName::Ftp,
            "bug: the session names an anchor other than the FTP its targets are written on"
        );
        assert_eq!(
            ftp.value.origin.as_deref(),
            Some("athlete"),
            "bug: the row FTP's anchor lost the athlete as its origin"
        );
        assert_eq!(
            ftp.reading_kind(),
            Some(MeasurementKind::Stated),
            "bug: the session's anchor lost the athlete's statement"
        );
        // Kept beside the kind, so a build that knows only measured and
        // estimated still decodes the plan week it is stored in.
        let stored = serde_json::to_value(&ftp)?;
        assert!(
            stored.get("kind").is_none() && stored["stated"] == serde_json::json!(true),
            "bug: a stated anchor is stored with a kind an older build cannot read: {stored}"
        );
        assert_eq!(
            serde_json::from_value::<TargetAnchor>(stored)?,
            ftp,
            "bug: a stated anchor does not read back as it was stored"
        );
        assert_eq!(
            target_anchor(&ftp_steps, &SportType::Yoga, &row_only),
            None,
            "bug: a sport no family covers names an anchor"
        );
        Ok(())
    }
}
