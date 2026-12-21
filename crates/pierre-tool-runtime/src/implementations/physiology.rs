// ABOUTME: save_physiology, the one writer of user_physiological_profiles that set_physiology and the REST edits share, and the tool set
// ABOUTME: Read-modify-write so saving one measurement never nulls the rest of the athlete's profile
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Athlete Physiology Tool
//!
//! `user_physiological_profiles` is read by every computation that can be
//! personalised — training-history TSS, the Endurance dossier and interval
//! export tools, and the athlete snapshot. Until this
//! tool existed nothing wrote it, so those readers always fell back to
//! `AthleteInputs::default()` and every TSS estimate dropped to the static
//! per-sport table or the duration-only rung.
//!
//! Two properties make this tool safe to hand to the agent mid-conversation:
//!
//! - **Read-modify-write.** The underlying upsert sets every column from
//!   `EXCLUDED.*`, so a naive "save just the FTP" would null out max HR,
//!   weight and both zone sets. This reads the stored row first and merges.
//! - **Read-back.** The response carries the profile as re-read from the
//!   database, not the arguments that were passed in. An agent that reports
//!   what the result says cannot confirm a save that did not land — which is
//!   the failure this tool was written for.
//!
//! Derived zones are persisted in the same write: supplying FTP populates
//! `power_zones`, and supplying both resting and max HR populates `hr_zones`.
//! Both are cut by dravr-cageux's one zone model, which
//! `calculate_personalized_zones` renders for display too.
//!
//! Every value this tool writes is the athlete's own: saving FTP, threshold
//! HR, max HR or threshold pace clears any provenance a provider import
//! recorded for it ([`super::physiology_import`]), so a later import keeps the
//! athlete's number instead of replacing it.

use crate::annotations::{annotations, Effect, Reach};
use crate::tool_data::{ToolData, WriteKind};
use dravr_barrage::Stream;
use pierre_providers::ai_scope;
use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_cageux::algorithms::PREDICTABLE_VDOT;
use dravr_cageux::physiological_constants::physiological_defaults::{
    LACTATE_THRESHOLD_MAX, LACTATE_THRESHOLD_MIN,
};
use dravr_cageux::plausibility::computation;
use dravr_tronc::dates::CivilDate;
use serde_json::{json, Map, Value};
use tracing::info;
use uuid::Uuid;

use crate::context::ToolExecutionContext;
use crate::conversions::{answers_with, ok_typed, tool_definition, tool_result_to_response};
use crate::implementations::configuration::{
    validate_parameter_ranges, validate_parameter_relationships,
};
use crate::implementations::lactate_thresholds::EstimateLactateThresholdsTool;
use crate::implementations::physiology_anchors::{self, SportAnchorUpdate};
use crate::implementations::physiology_args::{
    optional_label, optional_number, optional_whole_number, parse_fitness_level, parse_sex,
    provenance_from_args, VdotStatement,
};
use crate::implementations::physiology_import::ImportProviderThresholdsTool;
use crate::implementations::physiology_output::{profile_payload, SetPhysiologyResult};
use crate::implementations::plan_flavour::RecommendPlanFlavourTool;
use crate::implementations::vo2max_estimate::EstimateVo2maxTool;
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use crate::training_history_compute::{recompute_stored_history, HistoryRefresh};
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::config::profiles::FitnessLevel;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::periodization::SportFamily;
use pierre_core::models::{
    sport_anchors, AnchorStamp, AthleteAnchorName, HeldAnchors, MeasurementKind, MetricProvenance,
    PhysiologicalSex, ProfileVdot, ProvenancedValue, SportAnchorName, SportType, TenantId,
    UserPhysiologicalProfile, ATHLETE_REPORTED_ORIGIN,
};
use pierre_fitness_compute::AthleteInputs;
use pierre_mcp_schema::{JsonSchema, PropertySchema};
use pierre_services::athlete_clock::athlete_today;
use pierre_services::athlete_vdot::vdot_beyond_tables_warning;
use pierre_services::effective_physiology::{record_manual_measurements, ManualMeasurements};
use pierre_tools_core::ToolResult;

/// Longest `measurement_source`, or sport anchor `source` or `method`,
/// accepted, in characters: room for "3-min all-out test on the velodrome",
/// short of a pasted paragraph.
pub(crate) const MEASUREMENT_SOURCE_MAX_CHARS: usize = 80;

/// The fields one call's `measurement_kind`, `measurement_source` and
/// `measured_on` describe, as the error messages name them.
const PROVENANCED_FIELDS: &str =
    "critical_power_watts, w_prime_joules, critical_speed_mps or d_prime_meters";

/// The fields one `set_physiology` call carries. Every field is optional; the
/// tool rejects a call that sets none of them.
struct PhysiologyUpdate {
    ftp_watts: Option<u32>,
    threshold_pace_sec_per_km: Option<f64>,
    max_hr: Option<u16>,
    resting_hr: Option<u16>,
    threshold_hr: Option<u16>,
    lactate_threshold_percentage: Option<f64>,
    vo2_max: Option<f64>,
    /// How `vo2_max` was found; saved with it, absent saving none.
    vo2_max_method: Option<String>,
    /// A VDOT the athlete or coach stated.
    vdot: Option<f64>,
    /// The day and method of `vdot`.
    vdot_statement: VdotStatement,
    weight: Option<f64>,
    age: Option<u16>,
    fitness_level: Option<FitnessLevel>,
    primary_sport: Option<SportType>,
    training_experience_years: Option<u8>,
    sex: Option<PhysiologicalSex>,
    critical_power_watts: Option<u32>,
    w_prime_joules: Option<u32>,
    critical_speed_mps: Option<f64>,
    d_prime_meters: Option<f64>,
    /// How every critical-power family value in this call was obtained.
    /// Present exactly when one of them is.
    provenance: Option<MetricProvenance>,
    /// Whether the call named `measurement_kind`; one that did not leaves the
    /// kind to the athlete's own number ([`MeasurementKind::Stated`]).
    provenance_kind_named: bool,
}

impl PhysiologyUpdate {
    /// Refuse a call that names no `measurement_kind` while one of its
    /// critical-power family values replaces one held as measured: the call
    /// would take the value's test with it and leave the athlete's own number
    /// in its place without saying so.
    ///
    /// # Errors
    /// Returns an invalid-input error naming the field and the kinds the call
    /// may state.
    fn refuse_unnamed_kind_over_measured(&self, held: &HeldAnchors) -> AppResult<()> {
        if self.provenance_kind_named {
            return Ok(());
        }
        let replaced = [
            (
                "critical_power_watts",
                self.critical_power_watts.is_some(),
                held.kind(SportFamily::Ride, SportAnchorName::CriticalPower),
            ),
            (
                "w_prime_joules",
                self.w_prime_joules.is_some(),
                held.own_kind(AthleteAnchorName::WPrime),
            ),
            (
                "critical_speed_mps",
                self.critical_speed_mps.is_some(),
                held.kind(SportFamily::Run, SportAnchorName::CriticalSpeed),
            ),
            (
                "d_prime_meters",
                self.d_prime_meters.is_some(),
                held.own_kind(AthleteAnchorName::DPrime),
            ),
        ]
        .into_iter()
        .find(|(_, set, kind)| *set && *kind == Some(MeasurementKind::Measured));
        replaced.map_or(Ok(()), |(field, _, _)| {
            Err(AppError::invalid_input(format!(
                "measurement_kind is required, since the {field} saved was measured: measured when a new named test produced this one, stated when the athlete replaces it with their own number"
            )))
        })
    }

    /// Parse the tool arguments, converting each numeric field into the width
    /// the stored profile uses. An out-of-width value is reported as a range
    /// error rather than wrapping.
    fn from_args(args: &Value) -> AppResult<Self> {
        let ftp_watts = optional_whole_number(args, "ftp_watts")?
            .map(|v| {
                u32::try_from(v)
                    .map_err(|_| AppError::invalid_input(format!("ftp_watts is out of range: {v}")))
            })
            .transpose()?;
        let max_hr = optional_whole_number(args, "max_hr")?
            .map(|v| {
                u16::try_from(v)
                    .map_err(|_| AppError::invalid_input(format!("max_hr is out of range: {v}")))
            })
            .transpose()?;
        let resting_hr = optional_whole_number(args, "resting_hr")?
            .map(|v| {
                u16::try_from(v).map_err(|_| {
                    AppError::invalid_input(format!("resting_hr is out of range: {v}"))
                })
            })
            .transpose()?;
        let threshold_hr = optional_whole_number(args, "threshold_hr")?
            .map(|v| {
                u16::try_from(v).map_err(|_| {
                    AppError::invalid_input(format!("threshold_hr is out of range: {v}"))
                })
            })
            .transpose()?;
        let age = optional_whole_number(args, "age")?
            .map(|v| {
                u16::try_from(v)
                    .map_err(|_| AppError::invalid_input(format!("age is out of range: {v}")))
            })
            .transpose()?;
        let training_experience_years = optional_whole_number(args, "training_experience_years")?
            .map(|v| {
                u8::try_from(v).map_err(|_| {
                    AppError::invalid_input(format!(
                        "training_experience_years is out of range: {v}"
                    ))
                })
            })
            .transpose()?;

        let fitness_level = args
            .get("fitness_level")
            .and_then(Value::as_str)
            .map(parse_fitness_level)
            .transpose()?;
        // `from_provider_string` is the platform's canonical sport parser and
        // maps an unrecognised label to `SportType::Other` instead of failing,
        // so an athlete naming a sport the enum has no variant for still gets
        // the rest of their measurements saved.
        let primary_sport = args
            .get("primary_sport")
            .and_then(Value::as_str)
            .map(|s| SportType::from_provider_string(s, None));

        let sex = args
            .get("sex")
            .and_then(Value::as_str)
            .map(parse_sex)
            .transpose()?;

        let critical_power_watts = optional_whole_number(args, "critical_power_watts")?
            .map(|v| {
                u32::try_from(v).map_err(|_| {
                    AppError::invalid_input(format!("critical_power_watts is out of range: {v}"))
                })
            })
            .transpose()?;
        let w_prime_joules = optional_whole_number(args, "w_prime_joules")?
            .map(|v| {
                u32::try_from(v).map_err(|_| {
                    AppError::invalid_input(format!("w_prime_joules is out of range: {v}"))
                })
            })
            .transpose()?;
        let critical_speed_mps = optional_number(args, "critical_speed_mps")?;
        let d_prime_meters = optional_number(args, "d_prime_meters")?;
        let vo2_max = optional_number(args, "vo2_max")?;
        let vo2_max_method = optional_label(args, "vo2_max_method")?;
        if vo2_max_method.is_some() && vo2_max.is_none() {
            return Err(AppError::invalid_input(
                "vo2_max_method describes a vo2_max; pass vo2_max too",
            ));
        }
        let vdot = optional_number(args, "vdot")?;
        let vdot_statement = VdotStatement::from_args(args, vdot.is_some())?;
        let carries_provenanced_value = critical_power_watts.is_some()
            || w_prime_joules.is_some()
            || critical_speed_mps.is_some()
            || d_prime_meters.is_some();
        // A critical-power family value never lands without saying whether it
        // was measured, modelled or the athlete's own number: the kind is what
        // keeps a modelled number from reaching the athlete as a measurement.
        // One the athlete gives with no kind is their own, as an FTP is. A
        // kind with nothing to describe is refused, so no caller believes it
        // qualified the FTP.
        let statement = provenance_from_args(args, carries_provenanced_value)?;
        if !carries_provenanced_value && statement.as_ref().is_some_and(|s| s.kind_named) {
            return Err(AppError::invalid_input(format!(
                "measurement_kind describes {PROVENANCED_FIELDS}, and this call sets none of them"
            )));
        }
        let (provenance, provenance_kind_named) =
            statement.map_or((None, false), |s| (Some(s.provenance), s.kind_named));

        Ok(Self {
            ftp_watts,
            threshold_pace_sec_per_km: optional_number(args, "threshold_pace_sec_per_km")?,
            max_hr,
            resting_hr,
            threshold_hr,
            lactate_threshold_percentage: optional_number(args, "lactate_threshold_percentage")?,
            vo2_max,
            vo2_max_method,
            vdot,
            vdot_statement,
            weight: optional_number(args, "weight")?,
            age,
            fitness_level,
            primary_sport,
            training_experience_years,
            sex,
            critical_power_watts,
            w_prime_joules,
            critical_speed_mps,
            d_prime_meters,
            provenance,
            provenance_kind_named,
        })
    }

    /// Names of the fields this call sets, for the response and the log line.
    ///
    /// Only names travel — the measurements themselves are health data and
    /// stay out of the admin log.
    fn field_names(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if self.ftp_watts.is_some() {
            names.push("ftp_watts");
        }
        if self.threshold_pace_sec_per_km.is_some() {
            names.push("threshold_pace_sec_per_km");
        }
        if self.max_hr.is_some() {
            names.push("max_hr");
        }
        if self.resting_hr.is_some() {
            names.push("resting_hr");
        }
        if self.threshold_hr.is_some() {
            names.push("threshold_hr");
        }
        if self.lactate_threshold_percentage.is_some() {
            names.push("lactate_threshold_percentage");
        }
        if self.vo2_max.is_some() {
            names.push("vo2_max");
        }
        if self.vdot.is_some() {
            names.push("vdot");
        }
        if self.weight.is_some() {
            names.push("weight");
        }
        if self.age.is_some() {
            names.push("age");
        }
        if self.fitness_level.is_some() {
            names.push("fitness_level");
        }
        if self.primary_sport.is_some() {
            names.push("primary_sport");
        }
        if self.training_experience_years.is_some() {
            names.push("training_experience_years");
        }
        if self.sex.is_some() {
            names.push("sex");
        }
        if self.critical_power_watts.is_some() {
            names.push("critical_power_watts");
        }
        if self.w_prime_joules.is_some() {
            names.push("w_prime_joules");
        }
        if self.critical_speed_mps.is_some() {
            names.push("critical_speed_mps");
        }
        if self.d_prime_meters.is_some() {
            names.push("d_prime_meters");
        }
        names
    }

    /// Overlay the supplied fields onto the stored profile, leaving every
    /// field this call did not mention exactly as it was. A threshold the
    /// call sets becomes the athlete's own, stated on `today`: its provenance
    /// (a provider's, the coach's or an app's), if any, is
    /// cleared; one it does not set keeps its own. A
    /// resting heart rate, `VO2max` or weight the call sets is stamped as the
    /// athlete's, stated on `today`, so the weekly promotion never replaces it.
    /// A `VO2max` carries the call's method or none, never an earlier one; a
    /// VDOT carries its day (`today` when the call gives none) and method.
    fn apply_to(&self, profile: &mut UserPhysiologicalProfile, today: CivilDate) {
        if let Some(v) = self.ftp_watts {
            profile.ftp_watts = Some(v);
            profile.threshold_provenance.ftp_watts = None;
            profile.threshold_stated_on.ftp_watts = Some(today);
        }
        if let Some(v) = self.threshold_pace_sec_per_km {
            profile.threshold_pace_sec_per_km = Some(v);
            profile.threshold_provenance.threshold_pace_sec_per_km = None;
            profile.threshold_stated_on.threshold_pace_sec_per_km = Some(today);
        }
        if let Some(v) = self.max_hr {
            profile.max_hr = Some(v);
            profile.threshold_provenance.max_hr = None;
            profile.threshold_stated_on.max_hr = Some(today);
        }
        if let Some(v) = self.resting_hr {
            profile.resting_hr = Some(v);
            profile.anchor_provenance.resting_hr = Some(AnchorStamp::athlete(today));
        }
        if let Some(v) = self.threshold_hr {
            profile.threshold_hr = Some(v);
            profile.threshold_provenance.threshold_hr = None;
            profile.threshold_stated_on.threshold_hr = Some(today);
        }
        if let Some(v) = self.lactate_threshold_percentage {
            profile.lactate_threshold_percentage = Some(v);
        }
        if let Some(v) = self.vo2_max {
            profile.vo2_max = Some(v);
            profile.anchor_provenance.vo2_max = Some(AnchorStamp::athlete(today));
            profile.vo2_max_method.clone_from(&self.vo2_max_method);
        }
        if let Some(value) = self.vdot {
            profile.vdot = Some(ProfileVdot {
                value,
                as_of: self.vdot_statement.as_of.unwrap_or(today),
                method: self.vdot_statement.method.clone(),
            });
        }
        if let Some(v) = self.weight {
            profile.weight = Some(v);
            profile.anchor_provenance.weight = Some(AnchorStamp::athlete(today));
        }
        if let Some(v) = self.age {
            profile.age = Some(v);
        }
        if let Some(v) = self.fitness_level {
            profile.fitness_level = v;
        }
        if let Some(ref v) = self.primary_sport {
            profile.primary_sport = v.clone();
        }
        if let Some(v) = self.training_experience_years {
            profile.training_experience_years = Some(v);
        }
        // The athlete's own statement, which a provider's report never
        // replaces.
        if let Some(v) = self.sex {
            profile.sex = Some(v);
        }
        // `from_args` guarantees a provenance whenever one of these is set.
        if let Some(ref provenance) = self.provenance {
            overlay(
                &mut profile.critical_power_watts,
                self.critical_power_watts,
                provenance,
            );
            overlay(&mut profile.w_prime_joules, self.w_prime_joules, provenance);
            overlay(
                &mut profile.critical_speed_mps,
                self.critical_speed_mps,
                provenance,
            );
            overlay(&mut profile.d_prime_meters, self.d_prime_meters, provenance);
        }
    }
}

/// Replace a stored provenanced value when the call supplies a new one,
/// pairing it with the call's provenance; leave it untouched otherwise.
fn overlay<T>(
    stored: &mut Option<ProvenancedValue<T>>,
    supplied: Option<T>,
    provenance: &MetricProvenance,
) {
    if let Some(value) = supplied {
        *stored = Some(ProvenancedValue::new(value, provenance.clone()));
    }
}

/// Range-check the profile columns [`validate_parameter_ranges`] does not.
///
/// The heart-rate, VO2 max and FTP bounds are applied by
/// [`validate_parameter_ranges`]; these are the remaining profile columns,
/// bounded by cageux's [`computation`] plausibility set.
fn validate_uncovered_ranges(profile: &UserPhysiologicalProfile, errors: &mut Vec<String>) {
    if let Some(weight) = profile.weight {
        if !computation::WEIGHT_KG.in_range(weight) {
            errors.push(format!(
                "weight must be between {} and {} kg, got {weight:.1}",
                computation::WEIGHT_KG.min,
                computation::WEIGHT_KG.max
            ));
        }
    }
    if let Some(age) = profile.age {
        if !computation::AGE_YEARS.in_range(u64::from(age)) {
            errors.push(format!(
                "age must be between {} and {} years, got {age}",
                computation::AGE_YEARS.min,
                computation::AGE_YEARS.max
            ));
        }
    }
    if let Some(years) = profile.training_experience_years {
        if !computation::TRAINING_EXPERIENCE_YEARS.in_range(u64::from(years)) {
            errors.push(format!(
                "training_experience_years must be at most {}, got {years}",
                computation::TRAINING_EXPERIENCE_YEARS.max
            ));
        }
    }
    if let Some(pace) = profile.threshold_pace_sec_per_km {
        if !computation::THRESHOLD_PACE_SEC_PER_KM.in_range(pace) {
            errors.push(format!(
                "threshold_pace_sec_per_km must be between {} and {} seconds, got {pace:.1}",
                computation::THRESHOLD_PACE_SEC_PER_KM.min,
                computation::THRESHOLD_PACE_SEC_PER_KM.max
            ));
        }
    }
    // Race times are predicted across cageux's 20-90; outside Daniels'
    // tables (30-85) a VDOT is saved with a warning ([`save_physiology`]).
    if let Some(ref vdot) = profile.vdot {
        if !PREDICTABLE_VDOT.contains(&vdot.value) {
            errors.push(format!(
                "vdot must be between {} and {}, got {:.1}",
                PREDICTABLE_VDOT.start(),
                PREDICTABLE_VDOT.end(),
                vdot.value
            ));
        }
    }
    if let Some(pct) = profile.lactate_threshold_percentage {
        if !(LACTATE_THRESHOLD_MIN..=LACTATE_THRESHOLD_MAX).contains(&pct) {
            errors.push(format!(
                "lactate_threshold_percentage must be between {LACTATE_THRESHOLD_MIN} and {LACTATE_THRESHOLD_MAX} (fraction of VO2max), got {pct:.2}"
            ));
        }
    }
    if let Some(ref cp) = profile.critical_power_watts {
        if !computation::CRITICAL_POWER_WATTS.in_range(cp.value) {
            errors.push(format!(
                "critical_power_watts must be between {} and {} W, got {}",
                computation::CRITICAL_POWER_WATTS.min,
                computation::CRITICAL_POWER_WATTS.max,
                cp.value
            ));
        }
    }
    if let Some(ref w_prime) = profile.w_prime_joules {
        if !computation::W_PRIME_JOULES.in_range(w_prime.value) {
            errors.push(format!(
                "w_prime_joules must be between {} and {} J (W′ is in joules: 20 kJ is 20000), got {}",
                computation::W_PRIME_JOULES.min,
                computation::W_PRIME_JOULES.max,
                w_prime.value
            ));
        }
    }
    if let Some(ref cs) = profile.critical_speed_mps {
        if !computation::CRITICAL_SPEED_MPS.in_range(cs.value) {
            errors.push(format!(
                "critical_speed_mps must be between {} and {} m/s (4:00/km is 4.17), got {:.2}",
                computation::CRITICAL_SPEED_MPS.min,
                computation::CRITICAL_SPEED_MPS.max,
                cs.value
            ));
        }
    }
    if let Some(ref d_prime) = profile.d_prime_meters {
        if !computation::D_PRIME_METERS.in_range(d_prime.value) {
            errors.push(format!(
                "d_prime_meters must be between {} and {} m, got {:.1}",
                computation::D_PRIME_METERS.min,
                computation::D_PRIME_METERS.max,
                d_prime.value
            ));
        }
    }
    if let Some(years) = profile.training_experience_years {
        if let Some(age) = profile.age {
            if u64::from(years) >= u64::from(age) {
                errors.push(format!(
                    "training_experience_years ({years}) must be less than age ({age})"
                ));
            }
        }
    }
}

/// Validate the profile as it would stand after the merge.
///
/// Validating the merged row rather than the incoming arguments is what
/// catches a contradiction spread across two calls — saving `resting_hr: 60`
/// on Monday and `max_hr: 55` on Tuesday is just as wrong as sending both at
/// once, and only the merged view sees it.
pub(crate) fn validate_merged(profile: &UserPhysiologicalProfile) -> AppResult<()> {
    let mut ranges = Map::new();
    if let Some(v) = profile.max_hr {
        ranges.insert("max_hr".to_owned(), json!(v));
    }
    if let Some(v) = profile.resting_hr {
        ranges.insert("resting_hr".to_owned(), json!(v));
    }
    if let Some(v) = profile.vo2_max {
        ranges.insert("vo2_max".to_owned(), json!(v));
    }
    if let Some(v) = profile.ftp_watts {
        ranges.insert("ftp".to_owned(), json!(v));
    }
    if let Some(v) = profile.threshold_hr {
        ranges.insert("threshold_hr".to_owned(), json!(v));
    }

    let mut errors = Vec::new();
    validate_parameter_ranges(&ranges, &mut errors);
    validate_uncovered_ranges(profile, &mut errors);
    // Every relationship check below reads values the range pass just
    // cleared, so a rejected number never reaches the derived lactate
    // threshold.
    if !errors.is_empty() {
        return Err(AppError::invalid_input(errors.join("; ")));
    }

    let mut relationships = ranges;
    // The LTHR the TSS engine will score against — the measured one, else the
    // estimate from the lactate threshold and max HR — through the same
    // `lactate_threshold_hr` every training-load reader uses. Checking that
    // number keeps the relationship test honest about the value the engine
    // will consume.
    //
    // An estimate is deliberately kept out of the range map above:
    // `THRESHOLD_HR_MIN` is 100 bpm, which the estimate for a legitimate
    // 100-125 bpm max HR at the 0.65 floor falls under, and rejecting that
    // profile would be wrong. A measured value was range-checked there.
    if let Some(lthr) = profile.lactate_threshold_hr() {
        // Bounded by the cleared ranges: threshold HR <= 200, or max HR <= 220
        // times a fraction below one.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lthr_bpm = lthr.round() as u64;
        relationships.insert("threshold_hr".to_owned(), json!(lthr_bpm));
    }
    validate_parameter_relationships(&relationships, &mut errors);
    errors
        .is_empty()
        .ok_or_else(|| AppError::invalid_input(errors.join("; ")))
}

/// The athlete's stored profile, for a write that merges into it.
///
/// # Errors
///
/// Returns the repository error, or an unavailable-over-transport refusal
/// when the profile was written from first-party-only data and the caller is
/// external: such a profile is neither read nor merged into (carnet#769).
pub(crate) async fn profile_for_write(
    resources: &Arc<dyn ToolRuntime>,
    tenant_id: TenantId,
    user_id: Uuid,
) -> AppResult<Option<UserPhysiologicalProfile>> {
    let existing = resources
        .repos()
        .user_physiological_profile
        .get_user_physiological_profile(tenant_id, user_id)
        .await?;
    if existing
        .as_ref()
        .is_some_and(|profile| !ai_scope::admit_derived(profile.transport_policy))
    {
        return Err(AppError::unavailable_over_transport(
            "this athlete's physiology is not available over this interface",
        ));
    }
    Ok(existing)
}

/// Store a merged, validated `profile` as its athlete's in `tenant_id`, and
/// return it as re-read from storage with what the save did to the stored
/// training history.
///
/// The profile is stamped with what this turn served (carnet#769): a value the
/// agent read off first-party-only data keeps the profile there. Its zones are
/// cut here by cageux's one zone model ([`UserPhysiologicalProfile::refresh_zones`])
/// rather than at read time, so the stored row carries the boundaries every
/// reader expects in `hr_zones_json` / `power_zones_json`.
/// The response describes the stored row, not the intent, so an agent cannot
/// confirm a save that did not land. The stored daily rollup was scored
/// against the thresholds it was computed with, so a save that moved one from
/// `load_inputs_before` recomputes it, and `get_training_history` agrees with
/// every tool computing load live.
///
/// # Errors
///
/// Returns the repository error of the write or the re-read, or a database
/// error when the row cannot be read back.
pub(crate) async fn store_profile(
    resources: &Arc<dyn ToolRuntime>,
    tenant_id: TenantId,
    mut profile: UserPhysiologicalProfile,
    load_inputs_before: &AthleteInputs,
) -> AppResult<(UserPhysiologicalProfile, HistoryRefresh)> {
    let user_id = profile.user_id;
    profile.transport_policy = profile
        .transport_policy
        .strictest(ai_scope::derived_policy());
    profile.refresh_zones();

    let repos = resources.repos();
    repos
        .user_physiological_profile
        .upsert_user_physiological_profile(tenant_id, user_id, &profile)
        .await?;
    let stored = repos
        .user_physiological_profile
        .get_user_physiological_profile(tenant_id, user_id)
        .await?
        .filter(ai_scope::admit_profile)
        .ok_or_else(|| {
            AppError::database("physiological profile was not readable immediately after its write")
        })?;
    let training_history = if AthleteInputs::from_profile(Some(&stored)) == *load_inputs_before {
        HistoryRefresh::Unaffected
    } else {
        recompute_stored_history(resources, tenant_id, user_id).await
    };
    Ok((stored, training_history))
}

/// Save `args` (`set_physiology`'s arguments) as `user_id`'s physiology in
/// `tenant_id`; answer with the profile re-read from storage.
///
/// The one writer of an athlete's physiology (carnet#1561): the tool and the
/// Settings › Physiology edits (athlete's and coach's) share its parse, bounds,
/// read-modify-write, twin mirroring and refusal of contradicting values. A
/// sport anchor's `source` is who set it; one naming none stores the athlete's.
///
/// # Errors
///
/// Invalid input when `args` sets nothing, fails a parse or a range, or
/// contradicts what is stored; unavailable-over-transport for a
/// first-party-only profile read externally; any repository error.
pub async fn save_physiology(
    resources: &Arc<dyn ToolRuntime>,
    tenant_id: TenantId,
    user_id: Uuid,
    args: &Value,
) -> AppResult<SetPhysiologyResult> {
    let update = PhysiologyUpdate::from_args(args)?;
    let anchor_update = SportAnchorUpdate::from_args(args)?;
    let mut updated_fields = update.field_names();
    if updated_fields.is_empty() && anchor_update.is_empty() {
        return Err(AppError::invalid_input(
            "set_physiology needs at least one measurement: ftp_watts, threshold_pace_sec_per_km, max_hr, resting_hr, threshold_hr, lactate_threshold_percentage, vo2_max, vdot, weight, age, fitness_level, primary_sport, training_experience_years, critical_power_watts, w_prime_joules, critical_speed_mps, d_prime_meters or sport_anchors",
        ));
    }

    let existing = profile_for_write(resources, tenant_id, user_id).await?;
    let created = existing.is_none();
    let load_inputs_before = AthleteInputs::from_profile(existing.as_ref());
    // A first save has no stored sport to keep. `Run` matches the column's
    // own schema default, so code and table agree rather than offering a
    // third answer; `primary_sport` is settable here, so the athlete's real
    // sport overwrites it as soon as they name it.
    let mut profile =
        existing.unwrap_or_else(|| UserPhysiologicalProfile::new(user_id, SportType::Run));
    profile.user_id = user_id;
    let repos = resources.repos();
    let today = athlete_today(repos, user_id).await;
    let stored_anchors = if created {
        Vec::new()
    } else {
        repos
            .user_physiological_profile
            .list_sport_anchors(tenant_id, user_id)
            .await?
    };
    // Against what is stored, before this call's own fields are laid over it.
    let held = sport_anchors::held_anchors(&profile, &stored_anchors);
    anchor_update.refuse_unnamed_kind_over_measured(&held)?;
    update.refuse_unnamed_kind_over_measured(&held)?;
    update.apply_to(&mut profile, today);
    let anchor_writes = physiology_anchors::reconcile(
        &mut profile,
        &updated_fields,
        anchor_update.anchors(today),
        &stored_anchors,
    )?;
    validate_merged(&profile)?;
    physiology_anchors::check_relationships(&profile, &anchor_writes.merged)?;
    // A resting heart rate or weight the athlete states is also that day's
    // measurement, which trends and merged reads see. Filed before the
    // profile: no transaction spans the two, and a row rewritten on retry is
    // harmless where a profile saved under a reported failure is not.
    record_manual_measurements(
        repos,
        tenant_id,
        user_id,
        ManualMeasurements {
            resting_hr: update.resting_hr,
            weight_kg: update.weight,
        },
    )
    .await?;
    let (stored, training_history) =
        store_profile(resources, tenant_id, profile, &load_inputs_before).await?;
    // After the profile row: an anchor row needs its profile beside it.
    let anchors = &repos.user_physiological_profile;
    for (sport, anchor) in &anchor_writes.deletes {
        anchors
            .delete_sport_anchor(tenant_id, user_id, *sport, *anchor)
            .await?;
    }
    for anchor in &anchor_writes.upserts {
        anchors
            .upsert_sport_anchor(tenant_id, user_id, anchor)
            .await?;
    }
    let sport_anchors = anchors.list_sport_anchors(tenant_id, user_id).await?;
    if !anchor_update.is_empty() {
        updated_fields.push(physiology_anchors::SPORT_ANCHORS_ARG);
    }

    info!(
        user_id = %user_id,
        tenant_id = %tenant_id,
        created = created,
        // Field names only — the measurements are health data.
        fields = %updated_fields.join(","),
        "saved athlete physiology"
    );

    // A VDOT this call saved beyond Daniels' tables is less certain, and the
    // athlete hears it.
    let warnings = update
        .vdot
        .and_then(vdot_beyond_tables_warning)
        .into_iter()
        .collect();
    Ok(SetPhysiologyResult {
        saved: true,
        created,
        updated_fields,
        warnings,
        profile: profile_payload(&stored, sport_anchors),
        training_history,
    })
}

// ============================================================================
// SetPhysiologyTool
// ============================================================================

/// Saves the athlete's physiological measurements to the profile every
/// personalised computation reads.
#[derive(Debug)]
pub struct SetPhysiologyTool;

/// The `sport_anchors` property: one object per anchor, each field declared
/// here beside the tool so its schema names every key the parser reads
/// ([`physiology_anchors::SportAnchorUpdate`]).
fn sport_anchors_property() -> PropertySchema {
    let item = PropertySchema {
        property_type: "object".to_owned(),
        properties: Some(BTreeMap::from([
            (
                "sport".to_owned(),
                PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("ride, run or swim.".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "anchor".to_owned(),
                PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("ftp, critical_power, map (W); critical_speed, vvo2max, threshold_speed (m/s); max_heart_rate, threshold_heart_rate (bpm).".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "value".to_owned(),
                PropertySchema {
                    property_type: "number".to_owned(),
                    description: Some("In its unit.".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "low".to_owned(),
                PropertySchema {
                    property_type: "number".to_owned(),
                    description: Some("Range low.".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "high".to_owned(),
                PropertySchema {
                    property_type: "number".to_owned(),
                    description: Some("Range high.".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "kind".to_owned(),
                PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("measured (named test), estimated or stated (default: athlete's own, no method).".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "confidence".to_owned(),
                PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("high: protocol test under 6 wk; medium: 6-12 wk, or 2-effort model; else low.".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "method".to_owned(),
                PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("Test used; for map its definition (ramp peak, VO2peak power, extrapolated).".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "source".to_owned(),
                PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("Who produced it; default athlete.".to_owned()),
                    ..Default::default()
                },
            ),
            (
                "measured_on".to_owned(),
                PropertySchema {
                    property_type: "string".to_owned(),
                    description: Some("YYYY-MM-DD.".to_owned()),
                    ..Default::default()
                },
            ),
        ])),
        required: Some(vec![
            "sport".to_owned(),
            "anchor".to_owned(),
            "value".to_owned(),
        ]),
        ..Default::default()
    };
    PropertySchema {
        property_type: "array".to_owned(),
        description: Some(
            "Per-sport anchors; a ride ftp or critical_power, run critical_speed or threshold_speed, or main-sport heart rate also sets that field.".to_owned(),
        ),
        items: Some(Box::new(item)),
        ..Default::default()
    }
}

impl SetPhysiologyTool {
    /// Field descriptions for the tool schema, kept beside the parser.
    fn properties() -> BTreeMap<String, PropertySchema> {
        let mut properties = BTreeMap::new();
        for (name, property_type, description) in [
            (
                "ftp_watts",
                "integer",
                "Functional Threshold Power in watts. Saving it also derives and stores the athlete's power zones.",
            ),
            (
                "threshold_pace_sec_per_km",
                "number",
                "Threshold pace in seconds per kilometre — the running equivalent of FTP. A 4:10/km threshold is 250.",
            ),
            (
                "max_hr",
                "integer",
                "Maximum heart rate in bpm. Saving it together with resting_hr derives and stores the athlete's heart-rate zones.",
            ),
            ("resting_hr", "integer", "Resting heart rate in bpm."),
            (
                "threshold_hr",
                "integer",
                "Lactate threshold heart rate (LTHR) in bpm, from a field, ramp or lab test. Heart-rate training load is scored against it.",
            ),
            (
                "lactate_threshold_percentage",
                "number",
                "Lactate threshold as a fraction of VO2 max, 0.65 to 0.95 (about 0.75-0.90 trained), as a lab reports it. Places threshold pace in the pace zones and, with max_hr, estimates the LTHR when no threshold_hr is saved.",
            ),
            ("vo2_max", "number", "VO2 max in ml/kg/min."),
            (
                "vo2_max_method",
                "string",
                "How vo2_max was found, e.g. lab test.",
            ),
            (
                "vdot",
                "number",
                "VDOT, 20-90, from a race; not a VO2max.",
            ),
            (
                "vdot_as_of",
                "string",
                "The vdot's race day, YYYY-MM-DD; default today.",
            ),
            (
                "vdot_method",
                "string",
                "How, e.g. 'race: 10 km in 41:21'.",
            ),
            ("weight", "number", "Body weight in kilograms."),
            ("age", "integer", "Age in years."),
            (
                "fitness_level",
                "string",
                "One of beginner, recreational, intermediate, advanced, elite, professional.",
            ),
            (
                "primary_sport",
                "string",
                "The athlete's main sport, e.g. run, ride, swim, trail_running.",
            ),
            (
                "training_experience_years",
                "integer",
                "Years of structured training experience.",
            ),
            (
                "sex",
                "string",
                "Physiological sex as the athlete states it: male or female. It selects sex-specific published equations (Keytel's energy estimate, the LT1 pace ratio).",
            ),
            (
                "critical_power_watts",
                "integer",
                "Critical power (CP) in watts: the asymptote of the power-duration curve.",
            ),
            (
                "w_prime_joules",
                "integer",
                "W′ (W prime) in joules, the work capacity above critical power: 20 kJ is 20000.",
            ),
            (
                "critical_speed_mps",
                "number",
                "Critical speed (CS) in metres per second, the running analogue of critical power: 4:00/km is 4.17.",
            ),
            (
                "d_prime_meters",
                "number",
                "D′ (D prime) in metres, the distance capacity above critical speed.",
            ),
            (
                "measured_on",
                "string",
                "Day of this call's CP, W′, CS or D′, YYYY-MM-DD.",
            ),
        ] {
            properties.insert(
                name.to_owned(),
                PropertySchema {
                    property_type: property_type.to_owned(),
                    description: Some(description.to_owned()),
                    ..Default::default()
                },
            );
        }
        properties.insert(
            "measurement_source".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(format!(
                    "Who produced this call's CP, W′, CS or D′: a provider or app (vekta, intervals.icu), a test (lab, 3-min all-out test), or {ATHLETE_REPORTED_ORIGIN} when the athlete named none; it is stored as the value's `origin`."
                )),
                ..Default::default()
            },
        );
        properties.insert(
            physiology_anchors::SPORT_ANCHORS_ARG.to_owned(),
            sport_anchors_property(),
        );
        properties.insert(
            "measurement_kind".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "For critical_power_watts, w_prime_joules, critical_speed_mps and d_prime_meters; applies to all of them in this call, so two sources take two calls. measured: the athlete named the test (lab, 3-min all-out, time trials fitted to the model); estimated: an app or provider modelled it; stated: the athlete's own number, no test. Left out, a value from the athlete is stated.".to_owned(),
                ),
                ..Default::default()
            },
        );
        properties
    }
}

#[async_trait]
impl McpTool<dyn ToolRuntime> for SetPhysiologyTool {
    fn definition(&self) -> Tool {
        let schema = JsonSchema {
            schema_type: "object".to_owned(),
            properties: Some(Self::properties()),
            // No field is individually required — the athlete states one
            // measurement at a time. The handler rejects a call that sets none.
            required: None,
            ..Default::default()
        };
        answers_with::<SetPhysiologyResult>(tool_definition(
            "set_physiology",
            "Save the athlete's physiological measurements: FTP, threshold pace, max, resting and threshold heart rate, lactate threshold, VO2 max, VDOT, weight, age, sex, critical power, W′, critical speed and D′, and per-sport anchors. A VDOT comes from a race and is saved with its day, never from a VO2 max. Training load is scored against what is saved here (a ride's power against the FTP, heart rate against its threshold). Fields left out keep their stored values. The result is the profile re-read after the write.",
            schema,
            annotations("Set physiology", Effect::AdditiveWrite, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        // The write lands in `user_physiological_profiles` and the reply is the
        // profile re-read from storage, so this both writes and reads identity
        // data. Without PROFILE the bits resolve to fitness:write, and the
        // read is not declared at all.
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::READS_DATA
            | ToolCapabilities::WRITES_DATA
            | ToolCapabilities::PROFILE
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            physiology_anchors::refuse_reserved_origin(&args)?;
            let tenant = TenantId::from_uuid(context.require_tenant()?);
            let saved = save_physiology(&context.resources, tenant, context.user_id, &args).await?;
            ok_typed("set_physiology", saved)
        }
        .await;
        tool_result_to_response(result)
    }
}

/// Build the physiology tool set for registration.
#[must_use]
pub fn create_physiology_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![
        Box::new(SetPhysiologyTool),
        Box::new(ImportProviderThresholdsTool),
        Box::new(EstimateVo2maxTool),
        Box::new(EstimateLactateThresholdsTool),
        Box::new(RecommendPlanFlavourTool),
    ]
}

// Guardian security classification (see `crate::security`). The write is
// internal and correctable, echoes no third-party text, and sends nothing
// outbound, so it carries no labels.
// Physiology the athlete set or imported, and their fitness
// configurations.
crate::declare_security!(
    SetPhysiologyTool => empty,
    reads: ToolData::own(&[Stream::Fitness, Stream::Profile])
        .writes(WriteKind::Structured),
);
