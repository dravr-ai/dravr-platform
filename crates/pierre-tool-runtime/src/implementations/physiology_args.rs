// ABOUTME: Argument parsing for set_physiology: numbers, labels, past days, the stated VDOT and a measurement's provenance
// ABOUTME: Each reader refuses a value it cannot read rather than dropping it, so no measurement is silently lost
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::config::profiles::FitnessLevel;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{AnchorOrigin, MeasurementKind, MetricProvenance, PhysiologicalSex};
use serde_json::Value;

use crate::implementations::physiology::MEASUREMENT_SOURCE_MAX_CHARS;

/// Read an optional number, rejecting a non-numeric value rather than
/// silently ignoring it — a dropped measurement is exactly the failure this
/// tool exists to end.
pub(crate) fn optional_number(args: &Value, key: &str) -> AppResult<Option<f64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => raw
            .as_f64()
            .ok_or_else(|| AppError::invalid_input(format!("'{key}' must be a number")))
            .map(Some),
    }
}

/// Read an optional whole number, tolerating the `285.0` an LLM emits where
/// the schema says integer — the same leniency `commitment_create` needed
/// after strict rejection killed live calls.
pub(crate) fn optional_whole_number(args: &Value, key: &str) -> AppResult<Option<u64>> {
    let Some(n) = optional_number(args, key)? else {
        return Ok(None);
    };
    if n.fract() != 0.0 || !(0.0..=1_000_000.0).contains(&n) {
        return Err(AppError::invalid_input(format!(
            "'{key}' must be a whole number, got {n}"
        )));
    }
    // Guarded above: non-negative, integral, and far inside u64.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(Some(n as u64))
}

/// Parse a fitness level from the athlete-facing label, case-insensitively.
///
/// Spelled out rather than deferring to serde: the enum derives `Deserialize`
/// with no rename rule, so serde would accept only `"Recreational"` and
/// reject the `"recreational"` an LLM writes.
pub(super) fn parse_fitness_level(raw: &str) -> AppResult<FitnessLevel> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "beginner" => Ok(FitnessLevel::Beginner),
        "recreational" => Ok(FitnessLevel::Recreational),
        "intermediate" => Ok(FitnessLevel::Intermediate),
        "advanced" => Ok(FitnessLevel::Advanced),
        "elite" => Ok(FitnessLevel::Elite),
        "professional" => Ok(FitnessLevel::Professional),
        other => Err(AppError::invalid_input(format!(
            "fitness_level must be one of beginner, recreational, intermediate, advanced, elite, professional; got '{other}'"
        ))),
    }
}

/// Parse `sex`. Strict: only the two values the published equations take.
pub(super) fn parse_sex(raw: &str) -> AppResult<PhysiologicalSex> {
    PhysiologicalSex::parse(raw.trim().to_ascii_lowercase().as_str()).ok_or_else(|| {
        AppError::invalid_input(format!("sex must be one of male, female; got '{raw}'"))
    })
}

/// Parse `measurement_kind`. Strict: a kind the tool cannot read must not be
/// guessed into a measurement.
fn parse_measurement_kind(raw: &str) -> AppResult<MeasurementKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "measured" => Ok(MeasurementKind::Measured),
        "estimated" => Ok(MeasurementKind::Estimated),
        "stated" => Ok(MeasurementKind::Stated),
        other => Err(AppError::invalid_input(format!(
            "measurement_kind must be measured, estimated or stated; got '{other}'"
        ))),
    }
}

/// Whether `origin` names the athlete: the origin a value they state without
/// naming a source carries, in any letter case.
pub(super) fn is_athletes_own(origin: &str) -> bool {
    AnchorOrigin::parse(&origin.to_ascii_lowercase()) == Some(AnchorOrigin::Athlete)
}

/// Read an optional text argument, trimmed, refusing a value that is no text:
/// a source or a kind dropped in silence would leave an app's value to read
/// as the athlete's own.
fn optional_text<'args>(args: &'args Value, key: &str) -> AppResult<Option<&'args str>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => raw
            .as_str()
            .map(|text| Some(text.trim()))
            .ok_or_else(|| AppError::invalid_input(format!("{key} must be text; got {raw}"))),
    }
}

/// Read an optional free-text label (`measurement_source`, `vo2_max_method`,
/// `vdot_method`, a sport anchor's `source` or `method`): trimmed, `None` when
/// blank, refused when it is no text or past [`MEASUREMENT_SOURCE_MAX_CHARS`].
pub(super) fn optional_label(args: &Value, key: &str) -> AppResult<Option<String>> {
    let label = optional_text(args, key)?
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if label
        .as_ref()
        .is_some_and(|l| l.chars().count() > MEASUREMENT_SOURCE_MAX_CHARS)
    {
        return Err(AppError::invalid_input(format!(
            "{key} must be at most {MEASUREMENT_SOURCE_MAX_CHARS} characters"
        )));
    }
    Ok(label)
}

/// Read an optional `YYYY-MM-DD` day no later than today (`measured_on`,
/// `vdot_as_of`).
fn optional_past_day(args: &Value, key: &str) -> AppResult<Option<CivilDate>> {
    let Some(raw) = args.get(key).and_then(Value::as_str) else {
        return Ok(None);
    };
    let day = CivilDate::parse_from_str(raw.trim(), "%Y-%m-%d").map_err(|_| {
        AppError::invalid_input(format!("{key} must be a date as YYYY-MM-DD; got '{raw}'"))
    })?;
    if day > Timestamp::now().utc_date() {
        return Err(AppError::invalid_input(format!(
            "{key} cannot be in the future; got {day}"
        )));
    }
    Ok(Some(day))
}

/// A stated VDOT's day and method, which describe the call's `vdot`.
pub(super) struct VdotStatement {
    /// The day it was true; the athlete's today when the call gives none.
    pub(super) as_of: Option<CivilDate>,
    /// How it was found.
    pub(super) method: Option<String>,
}

impl VdotStatement {
    /// Parse `vdot_as_of` and `vdot_method`, refusing either without `vdot`,
    /// so no caller believes it dated or labelled a VDOT it did not save.
    pub(super) fn from_args(args: &Value, has_vdot: bool) -> AppResult<Self> {
        let statement = Self {
            as_of: optional_past_day(args, "vdot_as_of")?,
            method: optional_label(args, "vdot_method")?,
        };
        if !has_vdot && (statement.as_of.is_some() || statement.method.is_some()) {
            return Err(AppError::invalid_input(
                "vdot_as_of and vdot_method describe a vdot; pass vdot too",
            ));
        }
        Ok(statement)
    }
}

/// The provenance one call gives its critical-power family values, and
/// whether the call named its kind.
pub(super) struct StatedProvenance {
    /// The provenance every provenanced value in the call takes.
    pub(super) provenance: MetricProvenance,
    /// Whether the call named `measurement_kind`; one that did not took
    /// [`MeasurementKind::Stated`] as the athlete's own number.
    pub(super) kind_named: bool,
}

/// Parse the provenance one call gives its critical-power family values:
/// `None` when the call names none of `measurement_kind`,
/// `measurement_source` or `measured_on` and sets none of those values.
///
/// A value the call gives with no kind, from the athlete (no
/// `measurement_source`, or the athlete's own origin), is
/// [`MeasurementKind::Stated`]: the athlete's own number, as an FTP is.
/// `stated` named is the athlete's own number too, so it is refused for any
/// other source. A value another source produced names its kind.
///
/// # Errors
/// Returns an invalid-input error when `measurement_source` or `measured_on`
/// arrives with no value to describe, a value from a source other than the
/// athlete arrives without `measurement_kind`, `stated` names another
/// source, the kind or the source is no text, the source is too long, or the
/// date is not a `YYYY-MM-DD` day up to today.
pub(super) fn provenance_from_args(
    args: &Value,
    carries_value: bool,
) -> AppResult<Option<StatedProvenance>> {
    let named = optional_text(args, "measurement_kind")?
        .map(parse_measurement_kind)
        .transpose()?;
    let origin = optional_label(args, "measurement_source")?;
    let as_of = optional_past_day(args, "measured_on")?;
    let athletes_own = origin.as_deref().is_none_or(is_athletes_own);
    let kind = match named {
        Some(MeasurementKind::Stated) if !athletes_own => {
            return Err(AppError::invalid_input(format!(
                "measurement_kind stated is the athlete's own number, and '{}' produced this one: measured when a named test produced it, estimated otherwise",
                origin.unwrap_or_default()
            )));
        }
        Some(kind) => kind,
        None if carries_value && athletes_own => MeasurementKind::Stated,
        None if carries_value => {
            return Err(AppError::invalid_input(
                "measurement_kind is required with a measurement_source other than the athlete: measured only when the athlete named the test that produced it, estimated otherwise",
            ));
        }
        None if origin.is_some() || as_of.is_some() => {
            return Err(AppError::invalid_input(
                "measurement_source and measured_on describe a critical power, W′, critical speed or D′; pass one",
            ));
        }
        None => return Ok(None),
    };
    Ok(Some(StatedProvenance {
        provenance: MetricProvenance {
            kind,
            origin,
            as_of,
        },
        kind_named: named.is_some(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn statement(
        args: &Value,
        carries_value: bool,
    ) -> Result<Option<(MeasurementKind, bool)>, String> {
        provenance_from_args(args, carries_value)
            .map(|read| read.map(|s| (s.provenance.kind, s.kind_named)))
            .map_err(|e| e.to_string())
    }

    #[test]
    fn a_value_from_the_athlete_naming_no_kind_is_stated() {
        for args in [
            json!({}),
            json!({ "measurement_source": "athlete" }),
            json!({ "measurement_source": "Athlete-Reported", "measured_on": "2026-12-01" }),
        ] {
            assert_eq!(
                statement(&args, true),
                Ok(Some((MeasurementKind::Stated, false))),
                "bug: the athlete's own number with no kind is not stated: {args}"
            );
        }
        assert_eq!(
            statement(&json!({}), false),
            Ok(None),
            "bug: a call with no value to describe took a provenance"
        );
    }

    #[test]
    fn a_kind_named_is_kept_and_stated_belongs_to_the_athlete_alone() {
        for (kind, expected) in [
            ("measured", MeasurementKind::Measured),
            ("estimated", MeasurementKind::Estimated),
            (" Stated ", MeasurementKind::Stated),
        ] {
            assert_eq!(
                statement(&json!({ "measurement_kind": kind }), true),
                Ok(Some((expected, true))),
                "bug: kind {kind} was rewritten"
            );
        }
        let refused = statement(
            &json!({ "measurement_kind": "stated", "measurement_source": "vekta" }),
            true,
        );
        assert!(
            refused.is_err_and(|e| e.contains("athlete's own number")),
            "bug: a provider's value was stated as the athlete's own"
        );
        let unkinded = statement(&json!({ "measurement_source": "vekta" }), true);
        assert!(
            unkinded.is_err_and(|e| e.contains("measurement_kind is required")),
            "bug: a provider's value with no kind took the athlete's kind"
        );
        let unknown = statement(&json!({ "measurement_kind": "provider" }), true);
        assert!(
            unknown.is_err_and(|e| e.contains("measured, estimated or stated")),
            "bug: an unknown kind was not refused with the kinds there are"
        );
    }

    #[test]
    fn a_kind_or_source_that_is_no_text_is_refused_rather_than_read_as_the_athletes() {
        for args in [
            json!({ "measurement_source": ["vekta"] }),
            json!({ "measurement_kind": { "kind": "estimated" } }),
        ] {
            let read = statement(&args, true);
            assert!(
                read.as_ref().is_err_and(|e| e.contains("must be text")),
                "bug: {args} was dropped and the value taken as the athlete's own: {read:?}"
            );
        }
        assert_eq!(
            statement(
                &json!({ "measurement_source": null, "measurement_kind": null }),
                true
            ),
            Ok(Some((MeasurementKind::Stated, false))),
            "bug: a null kind and source are not read as left out"
        );
    }
}
