// ABOUTME: set_physiology's per-sport anchors — parse and range-check each statement, mirror a twin onto the profile row
// ABOUTME: A profile field and the per-sport anchor it mirrors never disagree after a save: whichever the call states wins
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The `sport_anchors` argument of `set_physiology` (carnet#1496).
//!
//! An anchor is stated per sport family with its value, the range it stands
//! for, whether a named test produced it (measured), a model did (estimated)
//! or the athlete gave the number with no test behind it (stated), who
//! produced it, on which day, by which method (for MAP, the definition it
//! follows) and how far to trust it.
//! Six anchors also live on the profile row that training load, zones and the
//! provider imports read ([`ProfileTwin`]): the bike's FTP and critical power,
//! the run's critical speed and threshold pace, and the main sport's maximum
//! and threshold heart rates. A stated twin anchor is mirrored onto its field,
//! and a plain field the call sets supersedes its stored twin anchor, so the
//! two never disagree; a call stating both for one twin is refused.

use std::collections::BTreeSet;

use dravr_cageux::physiological_constants::configuration_validation;
use dravr_cageux::plausibility::computation;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::constants::units::METERS_PER_KM;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::periodization::{
    AnchorConfidence, AnchorValue, AthleteAnchors, SportFamily,
};
use pierre_core::models::{
    sport_anchors, AnchorOrigin, AnchorUnit, HeldAnchors, MeasurementKind, MetricProvenance,
    ProfileTwin, ProvenancedValue, SportAnchor, SportAnchorName, UserPhysiologicalProfile,
    ATHLETE_REPORTED_ORIGIN, COACH_STATED_ORIGIN,
};
use serde_json::Value;

use super::physiology_args::{is_athletes_own, optional_label};

/// The argument name.
pub(crate) const SPORT_ANCHORS_ARG: &str = "sport_anchors";

/// Refuse a `set_physiology` call naming the athlete's human coach as who
/// produced a value: a sport anchor's `source`, or the `measurement_source`
/// the call's critical-power values carry, equal to [`COACH_STATED_ORIGIN`]
/// in any letter case (carnet#1561).
///
/// That origin is the coach's own edit from Group info, stored behind the
/// coaching gates and the athlete's consent; written by the agent, it would
/// have the athlete read a value as their coach's that no coach set. Checked
/// where the tool's arguments enter, never in the writer the coach's route
/// shares.
///
/// # Errors
/// Returns an invalid-input error naming the argument that carries it.
pub(crate) fn refuse_reserved_origin(args: &Value) -> AppResult<()> {
    let reserved = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .is_some_and(|origin| origin.trim().eq_ignore_ascii_case(COACH_STATED_ORIGIN))
    };
    if reserved(args.get("measurement_source")) {
        return Err(AppError::invalid_input(format!(
            "measurement_source '{COACH_STATED_ORIGIN}' is reserved for a value the athlete's human coach sets; name who produced it, or {ATHLETE_REPORTED_ORIGIN} when the athlete named none"
        )));
    }
    let entries = args
        .get(SPORT_ANCHORS_ARG)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if let Some(index) = entries
        .iter()
        .position(|entry| reserved(entry.get("source")))
    {
        return Err(AppError::invalid_input(format!(
            "sport_anchors[{index}]: source '{COACH_STATED_ORIGIN}' is reserved for a value the athlete's human coach sets; name who produced it, or leave source out for the athlete's own"
        )));
    }
    Ok(())
}

/// One anchor as the call states it, before it is dated.
#[derive(Debug, Clone)]
struct AnchorStatement {
    sport: SportFamily,
    anchor: SportAnchorName,
    value: f64,
    low: Option<f64>,
    high: Option<f64>,
    /// The kind the entry names. `None` when it names none, which
    /// [`parse_kind`] lets through only for the athlete's own number: it is
    /// stored as [`MeasurementKind::Stated`].
    kind: Option<MeasurementKind>,
    origin: String,
    measured_on: Option<CivilDate>,
    method: Option<String>,
    confidence: AnchorConfidence,
}

/// The `sport_anchors` one call carries; empty when it carries none.
#[derive(Debug, Default)]
pub(crate) struct SportAnchorUpdate {
    statements: Vec<AnchorStatement>,
}

impl SportAnchorUpdate {
    /// Parse and range-check `sport_anchors`.
    ///
    /// # Errors
    /// Returns an invalid-input error naming the entry when one is not an
    /// object, names a sport or anchor the tool does not know, offers an
    /// anchor in a sport that cannot hold it (power in the pool, speed on the
    /// bike), carries a value or range outside the anchor's bounds or a range
    /// that does not hold its value, names a kind it cannot take or none where
    /// one is required ([`parse_kind`]), carries an overlong method or source
    /// or a future day, or repeats an earlier entry.
    pub(crate) fn from_args(args: &Value) -> AppResult<Self> {
        let Some(raw) = args.get(SPORT_ANCHORS_ARG).filter(|v| !v.is_null()) else {
            return Ok(Self::default());
        };
        let items = raw.as_array().ok_or_else(|| {
            AppError::invalid_input("sport_anchors must be an array of anchor objects")
        })?;
        let mut seen = BTreeSet::new();
        let mut statements = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let statement = AnchorStatement::parse(item)
                .map_err(|e| AppError::invalid_input(format!("sport_anchors[{index}]: {e}")))?;
            if !seen.insert((statement.sport, statement.anchor)) {
                return Err(AppError::invalid_input(format!(
                    "sport_anchors[{index}] repeats the {} {} anchor; state each once",
                    statement.sport,
                    statement.anchor.as_str()
                )));
            }
            statements.push(statement);
        }
        Ok(Self { statements })
    }

    /// Whether the call states no anchor.
    pub(crate) const fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }

    /// Refuse an entry that names no kind for an anchor `held` as measured.
    ///
    /// Read as stated, it would replace a test's result, with its method and
    /// day, without the call having said so.
    ///
    /// # Errors
    /// Returns an invalid-input error naming the entry and the kinds it may
    /// state.
    pub(crate) fn refuse_unnamed_kind_over_measured(&self, held: &HeldAnchors) -> AppResult<()> {
        let replaced = self.statements.iter().position(|s| {
            s.kind.is_none() && held.kind(s.sport, s.anchor) == Some(MeasurementKind::Measured)
        });
        replaced.map_or(Ok(()), |index| {
            Err(AppError::invalid_input(format!(
                "sport_anchors[{index}]: kind is required, since the value saved for this anchor was measured: measured when a new named test produced this one, stated when the athlete replaces it with their own number"
            )))
        })
    }

    /// The stated anchors as stored, each dated `today` when the call named
    /// no day.
    pub(crate) fn anchors(&self, today: CivilDate) -> Vec<SportAnchor> {
        self.statements
            .iter()
            .map(|s| {
                // Range-checked against bounds far inside f32.
                #[allow(clippy::cast_possible_truncation)]
                let narrow = |v: f64| v as f32;
                SportAnchor {
                    sport: s.sport,
                    anchor: s.anchor,
                    kind: s.kind.unwrap_or(MeasurementKind::Stated),
                    value: AnchorValue {
                        value: narrow(s.value),
                        low: s.low.map(narrow),
                        high: s.high.map(narrow),
                        origin: Some(s.origin.clone()),
                        as_of: Some(s.measured_on.unwrap_or(today)),
                        method: s.method.clone(),
                        confidence: s.confidence,
                    },
                }
            })
            .collect()
    }
}

impl AnchorStatement {
    /// Parse one entry. The error is the reason alone; the caller names the
    /// entry.
    fn parse(item: &Value) -> Result<Self, String> {
        let object = item
            .as_object()
            .ok_or_else(|| "each anchor must be an object".to_owned())?;
        let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::trim);
        let sport_raw = text("sport").ok_or_else(|| "sport is required".to_owned())?;
        let sport = SportFamily::ALL
            .iter()
            .copied()
            .find(|family| family.as_str() == sport_raw.to_ascii_lowercase())
            .ok_or_else(|| format!("sport must be ride, run or swim; got '{sport_raw}'"))?;
        let anchor_raw = text("anchor").ok_or_else(|| "anchor is required".to_owned())?;
        let anchor = SportAnchorName::parse(&anchor_raw.to_ascii_lowercase()).ok_or_else(|| {
            format!(
                "anchor must be one of {}; got '{anchor_raw}'",
                SportAnchorName::ALL.map(SportAnchorName::as_str).join(", ")
            )
        })?;
        if !anchor.offered_in(sport) {
            return Err(match anchor.unit() {
                AnchorUnit::Watts => {
                    format!("{} is a power anchor, and swim has none", anchor.as_str())
                }
                _ => format!("{} is a speed anchor, and ride has none", anchor.as_str()),
            });
        }
        let number = |key: &str| -> Result<Option<f64>, String> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .map(Some)
                    .ok_or_else(|| format!("{key} must be a number")),
            }
        };
        let value = number("value")?.ok_or_else(|| "value is required".to_owned())?;
        let low = number("low")?;
        let high = number("high")?;
        let (min, max) = bounds(sport, anchor);
        for (name, candidate) in [("value", Some(value)), ("low", low), ("high", high)] {
            if let Some(v) = candidate {
                if !(min..=max).contains(&v) {
                    return Err(format!(
                        "{name} for the {sport} {} must be between {min} and {max} {}, got {v}",
                        anchor.as_str(),
                        unit_label(anchor.unit())
                    ));
                }
            }
        }
        if low.is_some_and(|l| l > value) || high.is_some_and(|h| h < value) {
            return Err("low and high must hold the value between them".to_owned());
        }
        let confidence = match text("confidence") {
            None => AnchorConfidence::Low,
            Some(raw) => AnchorConfidence::ALL
                .iter()
                .copied()
                .find(|level| level.as_str() == raw.to_ascii_lowercase())
                .ok_or_else(|| format!("confidence must be low, medium or high; got '{raw}'"))?,
        };
        let label = |key: &str| optional_label(item, key).map_err(|refused| refused.message);
        let method = label("method")?;
        let origin = label("source")?.unwrap_or_else(|| AnchorOrigin::Athlete.as_str().to_owned());
        let kind = parse_kind(object.get("kind"), &origin, method.as_deref())?;
        let measured_on = text("measured_on")
            .map(|raw| {
                CivilDate::parse_from_str(raw, "%Y-%m-%d")
                    .map_err(|_| format!("measured_on must be a date as YYYY-MM-DD; got '{raw}'"))
            })
            .transpose()?;
        if let Some(day) = measured_on {
            if day > Timestamp::now().utc_date() {
                return Err(format!("measured_on cannot be in the future; got {day}"));
            }
        }
        Ok(Self {
            sport,
            anchor,
            value,
            low,
            high,
            kind,
            origin,
            measured_on,
            method,
            confidence,
        })
    }
}

/// The kind an entry names, or `None` when it may leave it out.
///
/// A number the athlete gave with no test behind it is
/// [`MeasurementKind::Stated`]: asked for by name, or taken when the entry
/// names neither a kind nor a method and the athlete is its source. It is the
/// athlete's own number, so it is refused for any other source (their human
/// coach, a provider, an app), which produced it by a method of its own, and
/// for an entry that names a method, which is the account of a test.
/// `measured` and `estimated` are kept as given.
fn parse_kind(
    raw: Option<&Value>,
    origin: &str,
    method: Option<&str>,
) -> Result<Option<MeasurementKind>, String> {
    let athletes_own = is_athletes_own(origin);
    let named = raw
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .ok_or_else(|| format!("kind must be measured, estimated or stated; got {v}"))
        })
        .transpose()?;
    match named.as_deref() {
        Some("measured") => Ok(Some(MeasurementKind::Measured)),
        Some("estimated") => Ok(Some(MeasurementKind::Estimated)),
        Some("stated") if !athletes_own => Err(format!(
            "kind stated is the athlete's own number, and '{origin}' produced this one: measured when a named test produced it, estimated otherwise"
        )),
        Some("stated") if method.is_some() => Err(
            "kind stated names no method: measured when a named test produced it, estimated otherwise"
                .to_owned(),
        ),
        Some("stated") => Ok(Some(MeasurementKind::Stated)),
        Some(other) => Err(format!(
            "kind must be measured, estimated or stated; got '{other}'"
        )),
        None if athletes_own && method.is_none() => Ok(None),
        None => Err(
            "kind is required unless the athlete stated the number with no method: measured only when a named test produced it, estimated otherwise"
                .to_owned(),
        ),
    }
}

/// The inclusive bounds an anchor's value and range must sit in, in its unit.
fn bounds(sport: SportFamily, anchor: SportAnchorName) -> (f64, f64) {
    let swim = matches!(sport, SportFamily::Swim);
    // Every bound is a small whole number of bpm or watts.
    #[allow(clippy::cast_precision_loss)]
    match anchor {
        SportAnchorName::Ftp => (
            configuration_validation::FTP_MIN as f64,
            configuration_validation::FTP_MAX as f64,
        ),
        SportAnchorName::CriticalPower => (
            f64::from(computation::CRITICAL_POWER_WATTS.min),
            f64::from(computation::CRITICAL_POWER_WATTS.max),
        ),
        SportAnchorName::Map => (computation::MAP_WATTS.min, computation::MAP_WATTS.max),
        _ if swim && matches!(anchor.unit(), AnchorUnit::MetresPerSecond) => (
            computation::SWIM_SPEED_MPS.min,
            computation::SWIM_SPEED_MPS.max,
        ),
        SportAnchorName::CriticalSpeed => (
            computation::CRITICAL_SPEED_MPS.min,
            computation::CRITICAL_SPEED_MPS.max,
        ),
        SportAnchorName::ThresholdSpeed => (
            METERS_PER_KM / computation::THRESHOLD_PACE_SEC_PER_KM.max,
            METERS_PER_KM / computation::THRESHOLD_PACE_SEC_PER_KM.min,
        ),
        SportAnchorName::Vvo2max => (
            computation::RUN_AEROBIC_SPEED_MPS.min,
            computation::RUN_AEROBIC_SPEED_MPS.max,
        ),
        SportAnchorName::MaxHeartRate => (
            configuration_validation::MAX_HR_MIN as f64,
            configuration_validation::MAX_HR_MAX as f64,
        ),
        SportAnchorName::ThresholdHeartRate => (
            configuration_validation::THRESHOLD_HR_MIN as f64,
            configuration_validation::THRESHOLD_HR_MAX as f64,
        ),
    }
}

/// The unit's short label, for error messages.
const fn unit_label(unit: AnchorUnit) -> &'static str {
    match unit {
        AnchorUnit::Watts => "W",
        AnchorUnit::MetresPerSecond => "m/s",
        AnchorUnit::BeatsPerMinute => "bpm",
        AnchorUnit::Joules => "J",
        AnchorUnit::Metres => "m",
        AnchorUnit::MillilitresPerKgMin => "ml/kg/min",
    }
}

/// Write a stated twin anchor onto the profile field it mirrors, so training
/// load, zones and imports read the same number the workout families do.
///
/// A scalar threshold the athlete gave as their own becomes theirs on the
/// row, dated by the anchor, as a plain field write does, and so does one a
/// test they named measured (a lab's FTP). One their coach set, or an app
/// estimated, keeps the anchor's kind, origin and day as the row's provenance
/// (carnet#2155): the dossier and the export name who set it, and an import
/// refreshes only a value its own origin supplied, so it never replaces a
/// coach's number. The agent quotes a value the row's provenance names as an
/// estimate, so a test the athlete named stays theirs rather than read as
/// one. Critical power and speed keep the anchor's kind (stated included),
/// origin and day.
pub(crate) fn mirror_onto(
    profile: &mut UserPhysiologicalProfile,
    twin: ProfileTwin,
    anchor: &SportAnchor,
) {
    let value = f64::from(anchor.value.value);
    let as_of = anchor.value.as_of;
    let provenance = || MetricProvenance {
        kind: anchor.kind,
        origin: anchor.value.origin.clone(),
        as_of,
    };
    let origin = anchor.value.origin.as_deref();
    let coachs = origin == Some(COACH_STATED_ORIGIN);
    let estimated_elsewhere =
        !origin.is_none_or(is_athletes_own) && anchor.kind == MeasurementKind::Estimated;
    let supplied = (coachs || estimated_elsewhere).then(provenance);
    let stated_on = as_of.filter(|_| supplied.is_none());
    // Range-checked: watts at most 800 and bpm at most 220.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = |v: f64| v.round() as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let bpm = |v: f64| v.round() as u16;
    match twin {
        ProfileTwin::FtpWatts => {
            profile.ftp_watts = Some(whole(value));
            profile.threshold_provenance.ftp_watts = supplied;
            profile.threshold_stated_on.ftp_watts = stated_on;
        }
        ProfileTwin::CriticalPowerWatts => {
            profile.critical_power_watts = Some(ProvenancedValue::new(whole(value), provenance()));
        }
        ProfileTwin::CriticalSpeedMps => {
            profile.critical_speed_mps = Some(ProvenancedValue::new(value, provenance()));
        }
        ProfileTwin::ThresholdPaceSecPerKm => {
            profile.threshold_pace_sec_per_km = Some(METERS_PER_KM / value);
            profile.threshold_provenance.threshold_pace_sec_per_km = supplied;
            profile.threshold_stated_on.threshold_pace_sec_per_km = stated_on;
        }
        ProfileTwin::MaxHr => {
            profile.max_hr = Some(bpm(value));
            profile.threshold_provenance.max_hr = supplied;
            profile.threshold_stated_on.max_hr = stated_on;
        }
        ProfileTwin::ThresholdHr => {
            profile.threshold_hr = Some(bpm(value));
            profile.threshold_provenance.threshold_hr = supplied;
            profile.threshold_stated_on.threshold_hr = stated_on;
        }
    }
}

/// What one call writes to the anchor table once the profile row is saved:
/// the anchor table's rows need their profile row beside them.
#[derive(Debug, Default)]
pub(crate) struct AnchorWrites {
    /// Anchors to write or replace.
    pub(crate) upserts: Vec<SportAnchor>,
    /// Stored twin anchors a plain field this call sets supersedes.
    pub(crate) deletes: Vec<(SportFamily, SportAnchorName)>,
    /// Every per-sport anchor as it will stand after the writes.
    pub(crate) merged: Vec<SportAnchor>,
}

/// Reconcile the call's plain fields and stated anchors with what is stored.
///
/// `profile` already carries the plain fields (`plain_fields` names them).
/// Each stated twin anchor is mirrored onto its field; each plain twin field
/// supersedes its stored anchor, which is deleted, since the anchor's range
/// and confidence described the number the athlete just replaced. The merged
/// anchors are checked by [`check_relationships`] once the profile row has
/// passed its own validation.
///
/// # Errors
/// Returns an invalid-input error when the call states one twin both as a
/// field and as an anchor.
pub(crate) fn reconcile(
    profile: &mut UserPhysiologicalProfile,
    plain_fields: &[&str],
    stated: Vec<SportAnchor>,
    stored: &[SportAnchor],
) -> AppResult<AnchorWrites> {
    let primary = SportFamily::of(&profile.primary_sport);
    let same = |a: &SportAnchor, sport: SportFamily, name: SportAnchorName| {
        a.sport == sport && a.anchor == name
    };
    let mut deletes = Vec::new();
    for twin in ProfileTwin::ALL {
        if !plain_fields.contains(&twin.field()) {
            continue;
        }
        let Some((sport, name)) = twin.anchor(primary) else {
            continue;
        };
        if stated.iter().any(|a| same(a, sport, name)) {
            return Err(AppError::invalid_input(format!(
                "{} and the {sport} {} anchor are the same value; state it once, in sport_anchors to keep its range and confidence",
                twin.field(),
                name.as_str()
            )));
        }
        if stored.iter().any(|a| same(a, sport, name)) {
            deletes.push((sport, name));
        }
    }
    for anchor in &stated {
        if let Some(twin) = anchor.anchor.profile_twin(anchor.sport, primary) {
            mirror_onto(profile, twin, anchor);
        }
    }
    let merged: Vec<SportAnchor> = stored
        .iter()
        .filter(|a| {
            !deletes.contains(&(a.sport, a.anchor))
                && !stated.iter().any(|s| same(s, a.sport, a.anchor))
        })
        .cloned()
        .chain(stated.iter().cloned())
        .collect();
    Ok(AnchorWrites {
        upserts: stated,
        deletes,
        merged,
    })
}

/// Check the anchors `profile` and `merged` give each sport against the
/// relationships they must keep ([`relationship_errors`]).
///
/// Run after the profile row's own validation, so a contradiction on the row
/// (a threshold heart rate at or above the maximum) is reported in the row's
/// own words, and this catches what only the per-sport anchors hold.
///
/// # Errors
/// Returns an invalid-input error naming every broken relationship.
pub(crate) fn check_relationships(
    profile: &UserPhysiologicalProfile,
    merged: &[SportAnchor],
) -> AppResult<()> {
    let errors = relationship_errors(&sport_anchors::athlete_anchors(profile, merged));
    if errors.is_empty() {
        Ok(())
    } else {
        Err(AppError::invalid_input(errors.join("; ")))
    }
}

/// The relationships each sport's merged anchors must keep, as error
/// messages: MAP above critical power and `vVO2max` above critical speed,
/// since the severe domain lies between each pair, and the threshold heart
/// rate below the maximum. Empty when every pair holds.
fn relationship_errors(anchors: &AthleteAnchors) -> Vec<String> {
    let mut errors = Vec::new();
    for sport in SportFamily::ALL {
        let held = anchors.for_family(*sport);
        for (upper, lower) in [
            (SportAnchorName::Map, SportAnchorName::CriticalPower),
            (SportAnchorName::Vvo2max, SportAnchorName::CriticalSpeed),
            (
                SportAnchorName::MaxHeartRate,
                SportAnchorName::ThresholdHeartRate,
            ),
        ] {
            if let (Some(high), Some(low)) = (upper.get(held), lower.get(held)) {
                if high.value <= low.value {
                    errors.push(format!(
                        "the {sport} {} ({}) must be above its {} ({})",
                        upper.as_str(),
                        high.value,
                        lower.as_str(),
                        low.value
                    ));
                }
            }
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;
    use pierre_core::models::{SportType, ThresholdProvenance};
    use serde_json::json;
    use uuid::Uuid;

    type TestResult = Result<(), Box<dyn Error>>;

    fn parse(entry: &Value) -> AppResult<SportAnchorUpdate> {
        SportAnchorUpdate::from_args(&json!({ "sport_anchors": [entry] }))
    }

    fn refusal(result: AppResult<SportAnchorUpdate>) -> Result<String, Box<dyn Error>> {
        match result {
            Ok(_) => Err("expected a refusal".into()),
            Err(e) => Ok(e.to_string()),
        }
    }

    fn date(year: i32, month: u32, day: u32) -> Result<CivilDate, Box<dyn Error>> {
        CivilDate::from_ymd(year, month, day)
            .ok()
            .ok_or_else(|| "fixture date".into())
    }

    #[test]
    fn a_full_statement_parses_and_dates_itself_today_when_undated() -> TestResult {
        let update = parse(&json!({
            "sport": "ride", "anchor": "map", "value": 380, "low": 365, "high": 395,
            "kind": "measured", "confidence": "high", "method": "ramp peak", "source": "lab"
        }))?;
        let today = date(2026, 11, 11)?;
        let anchors = update.anchors(today);
        assert_eq!(anchors.len(), 1);
        let map = &anchors[0];
        assert_eq!(map.anchor, SportAnchorName::Map);
        assert_eq!(map.value.as_of, Some(today));
        assert_eq!(map.value.origin.as_deref(), Some("lab"));
        assert_eq!(map.value.method.as_deref(), Some("ramp peak"));
        assert_eq!(map.value.confidence, AnchorConfidence::High);
        Ok(())
    }

    #[test]
    fn an_undeclared_confidence_is_low_and_an_unnamed_source_is_the_athlete() -> TestResult {
        let update = parse(&json!({
            "sport": "run", "anchor": "critical_speed", "value": 4.4, "kind": "estimated"
        }))?;
        let anchors = update.anchors(CivilDate::MIN);
        let anchor = anchors.first().ok_or("one anchor")?;
        assert_eq!(anchor.value.confidence, AnchorConfidence::Low);
        assert_eq!(anchor.value.origin.as_deref(), Some("athlete"));
        Ok(())
    }

    #[test]
    fn power_in_the_pool_and_speed_on_the_bike_are_refused() -> TestResult {
        assert!(refusal(parse(&json!({
            "sport": "swim", "anchor": "ftp", "value": 250, "kind": "measured"
        })))?
        .contains("swim has none"));
        assert!(refusal(parse(&json!({
            "sport": "ride", "anchor": "vvo2max", "value": 5.0, "kind": "measured"
        })))?
        .contains("ride has none"));
        Ok(())
    }

    #[test]
    fn a_swim_speed_is_held_to_swimming_bounds() -> TestResult {
        assert!(parse(&json!({
            "sport": "swim", "anchor": "critical_speed", "value": 1.25, "kind": "measured"
        }))
        .is_ok());
        assert!(refusal(parse(&json!({
            "sport": "swim", "anchor": "critical_speed", "value": 4.0, "kind": "measured"
        })))?
        .contains("between 0.4 and 2.2"));
        Ok(())
    }

    #[test]
    fn a_swim_heart_rate_is_held_to_heart_rate_bounds() -> TestResult {
        assert!(
            parse(&json!({
                "sport": "swim", "anchor": "max_heart_rate", "value": 150, "kind": "measured"
            }))
            .is_ok(),
            "bug: a swim max heart rate of 150 bpm was held to swim speed bounds"
        );
        assert!(
            parse(&json!({
                "sport": "swim", "anchor": "threshold_heart_rate", "value": 140, "kind": "measured"
            }))
            .is_ok(),
            "bug: a swim threshold heart rate of 140 bpm was held to swim speed bounds"
        );
        assert!(
            refusal(parse(&json!({
                "sport": "swim", "anchor": "max_heart_rate", "value": 1.5, "kind": "measured"
            })))?
            .contains("bpm"),
            "bug: a swim heart rate of 1.5 was not refused against heart-rate bounds in bpm"
        );
        Ok(())
    }

    #[test]
    fn a_range_must_hold_its_value_and_a_kind_is_required() -> TestResult {
        assert!(refusal(parse(&json!({
            "sport": "ride", "anchor": "ftp", "value": 280, "low": 290, "kind": "measured"
        })))?
        .contains("hold the value"));
        assert!(refusal(parse(&json!({
            "sport": "ride", "anchor": "ftp", "value": 280, "method": "ramp peak"
        })))?
        .contains("kind is required"));
        Ok(())
    }

    /// The kind `entry` is stored with.
    fn kind_of(entry: &Value) -> Result<MeasurementKind, Box<dyn Error>> {
        let anchors = parse(entry)?.anchors(date(2026, 11, 2)?);
        Ok(anchors.first().ok_or("one anchor")?.kind)
    }

    #[test]
    fn a_number_the_athlete_gave_with_no_test_is_stated() -> TestResult {
        let named = |source: Option<&str>, kind: Option<&str>| {
            let mut entry = json!({ "sport": "ride", "anchor": "ftp", "value": 250 });
            if let Some(source) = source {
                entry["source"] = json!(source);
            }
            if let Some(kind) = kind {
                entry["kind"] = json!(kind);
            }
            entry
        };
        for source in [
            None,
            Some("athlete"),
            Some("Athlete"),
            Some("athlete-reported"),
        ] {
            assert_eq!(
                kind_of(&named(source, None))?,
                MeasurementKind::Stated,
                "bug: the athlete's number with no kind and no method is not stated (source {source:?})"
            );
            assert_eq!(
                kind_of(&named(source, Some("stated")))?,
                MeasurementKind::Stated,
                "bug: a kind stated by name was not taken (source {source:?})"
            );
        }
        assert_eq!(
            kind_of(&named(None, Some("estimated")))?,
            MeasurementKind::Estimated,
            "bug: an explicit estimated was rewritten"
        );
        assert_eq!(
            kind_of(&named(None, Some("measured")))?,
            MeasurementKind::Measured,
            "bug: an explicit measured was rewritten"
        );
        Ok(())
    }

    #[test]
    fn a_value_another_source_produced_or_a_method_names_is_never_stated() -> TestResult {
        let ftp = |extra: Value| {
            let mut entry = json!({ "sport": "ride", "anchor": "ftp", "value": 250 });
            if let (Some(entry), Some(extra)) = (entry.as_object_mut(), extra.as_object()) {
                entry.extend(extra.clone());
            }
            entry
        };
        for source in ["coach", "intervals.icu", "lab"] {
            assert!(
                refusal(parse(&ftp(json!({ "source": source, "kind": "stated" }))))?
                    .contains("athlete's own number"),
                "bug: a value from {source} was taken as the athlete's stated number"
            );
            assert!(
                refusal(parse(&ftp(json!({ "source": source }))))?.contains("kind is required"),
                "bug: a value from {source} with no kind took a kind for the athlete"
            );
        }
        assert!(
            refusal(parse(&ftp(
                json!({ "kind": "stated", "method": "ramp peak" })
            )))?
            .contains("names no method"),
            "bug: a stated value kept the method of a test"
        );
        assert!(
            refusal(parse(&ftp(json!({ "kind": "approximate" }))))?
                .contains("measured, estimated or stated"),
            "bug: an unknown kind was not refused with the kinds there are"
        );
        assert!(
            refusal(parse(&ftp(json!({ "kind": ["measured"] }))))?
                .contains("measured, estimated or stated"),
            "bug: a kind that is no text was dropped and the value taken as stated"
        );
        for key in ["source", "method"] {
            assert!(
                refusal(parse(&ftp(json!({ key: ["vekta"] }))))?
                    .contains(&format!("{key} must be text")),
                "bug: a {key} that is no text was dropped and the value taken as the athlete's"
            );
        }
        Ok(())
    }

    #[test]
    fn a_measured_value_is_replaced_only_by_an_entry_that_names_its_kind() -> TestResult {
        let day = date(2026, 11, 2)?;
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        // Measured on the row alone, as a plain critical_power_watts saves it.
        profile.critical_power_watts = Some(ProvenancedValue::new(
            300,
            MetricProvenance {
                kind: MeasurementKind::Measured,
                origin: Some("lab".to_owned()),
                as_of: Some(day),
            },
        ));
        let stored = SportAnchorUpdate::from_args(&json!({ "sport_anchors": [
            { "sport": "ride", "anchor": "map", "value": 380, "kind": "measured", "method": "ramp peak" },
            { "sport": "ride", "anchor": "ftp", "value": 280, "kind": "estimated" }
        ]}))?
        .anchors(day);
        let held = sport_anchors::held_anchors(&profile, &stored);

        for (anchor, value) in [("map", 390), ("critical_power", 305)] {
            let entry = json!({ "sport": "ride", "anchor": anchor, "value": value });
            let refused = parse(&entry)?.refuse_unnamed_kind_over_measured(&held);
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.to_string().contains("sport_anchors[0]: kind is required")),
                "bug: a measured {anchor} gave way to an entry that names no kind: {refused:?}"
            );
            for kind in ["stated", "measured", "estimated"] {
                let mut named = entry.clone();
                named["kind"] = json!(kind);
                assert!(
                    parse(&named)?
                        .refuse_unnamed_kind_over_measured(&held)
                        .is_ok(),
                    "bug: a measured {anchor} cannot be replaced by one named {kind}"
                );
            }
        }
        for (sport, anchor, value) in [("ride", "ftp", 285), ("run", "max_heart_rate", 190)] {
            let entry = json!({ "sport": sport, "anchor": anchor, "value": value });
            assert!(
                parse(&entry)?
                    .refuse_unnamed_kind_over_measured(&held)
                    .is_ok(),
                "bug: the {sport} {anchor} was never measured, and an entry naming no kind is refused"
            );
        }
        Ok(())
    }

    #[test]
    fn a_stated_critical_power_mirrors_onto_the_row_as_stated() -> TestResult {
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        let cp = parse(&json!({
            "sport": "ride", "anchor": "critical_power", "value": 260
        }))?
        .anchors(date(2026, 11, 2)?);
        mirror_onto(
            &mut profile,
            ProfileTwin::CriticalPowerWatts,
            cp.first().ok_or("cp")?,
        );
        let row = profile
            .critical_power_watts
            .ok_or("the row's critical power")?;
        assert_eq!(
            row.value, 260,
            "bug: the row does not hold the critical power the anchor states"
        );
        assert_eq!(
            row.provenance.kind,
            MeasurementKind::Stated,
            "bug: the row's critical power disagrees with the anchor it mirrors"
        );
        Ok(())
    }

    #[test]
    fn the_coach_origin_is_refused_in_any_case_and_every_other_source_passes() {
        for source in ["coach", "Coach", " COACH "] {
            let refused = refuse_reserved_origin(&json!({ "sport_anchors": [
                { "sport": "ride", "anchor": "ftp", "value": 290, "kind": "measured" },
                { "sport": "ride", "anchor": "map", "value": 380, "kind": "measured", "source": source }
            ]}));
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.to_string().contains("sport_anchors[1]: source 'coach' is reserved")),
                "bug: the agent stored a sport anchor as its human coach's ({source:?}): {refused:?}"
            );
            let refused = refuse_reserved_origin(&json!({
                "critical_power_watts": 300, "measurement_kind": "measured", "measurement_source": source
            }));
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|e| e.to_string().contains("measurement_source 'coach' is reserved")),
                "bug: the agent stored a measurement as its human coach's ({source:?}): {refused:?}"
            );
        }
        for args in [
            json!({ "sport_anchors": [
                { "sport": "ride", "anchor": "ftp", "value": 290, "kind": "measured", "source": "coach's lab" }
            ]}),
            json!({ "measurement_source": "vekta", "critical_power_watts": 300, "measurement_kind": "estimated" }),
            json!({ "ftp_watts": 290 }),
        ] {
            assert!(
                refuse_reserved_origin(&args).is_ok(),
                "bug: a source other than the coach origin is refused: {args}"
            );
        }
    }

    #[test]
    fn the_same_anchor_twice_in_one_call_is_refused() -> TestResult {
        let refused = SportAnchorUpdate::from_args(&json!({ "sport_anchors": [
            { "sport": "run", "anchor": "max_heart_rate", "value": 192, "kind": "measured" },
            { "sport": "run", "anchor": "max_heart_rate", "value": 194, "kind": "measured" }
        ]}));
        assert!(refusal(refused)?.contains("state each once"));
        Ok(())
    }

    #[test]
    fn a_mirrored_threshold_becomes_the_athletes_own_and_dated() -> TestResult {
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Run);
        profile.threshold_provenance.ftp_watts = Some(MetricProvenance {
            kind: MeasurementKind::Estimated,
            origin: Some("intervals.icu".to_owned()),
            as_of: None,
        });
        let day = date(2026, 11, 2)?;
        let ftp = parse(&json!({
            "sport": "ride", "anchor": "ftp", "value": 291.6, "kind": "measured",
            "measured_on": "2026-11-02"
        }))?
        .anchors(day);
        mirror_onto(
            &mut profile,
            ProfileTwin::FtpWatts,
            ftp.first().ok_or("ftp")?,
        );
        assert_eq!(profile.ftp_watts, Some(292));
        assert!(profile.threshold_provenance.ftp_watts.is_none());
        assert_eq!(profile.threshold_stated_on.ftp_watts, Some(day));

        let pace = parse(&json!({
            "sport": "run", "anchor": "threshold_speed", "value": 4.0, "kind": "estimated"
        }))?
        .anchors(day);
        mirror_onto(
            &mut profile,
            ProfileTwin::ThresholdPaceSecPerKm,
            pace.first().ok_or("pace")?,
        );
        assert_eq!(profile.threshold_pace_sec_per_km, Some(250.0));
        Ok(())
    }

    #[test]
    fn a_coachs_or_an_apps_mirrored_threshold_keeps_its_origin_on_the_row() -> TestResult {
        let day = date(2026, 11, 20)?;
        for (origin, kind) in [
            (COACH_STATED_ORIGIN, MeasurementKind::Estimated),
            (COACH_STATED_ORIGIN, MeasurementKind::Measured),
            ("wahoo", MeasurementKind::Estimated),
        ] {
            let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
            profile.threshold_stated_on.ftp_watts = Some(date(2026, 10, 1)?);
            let mut ftp = parse(&json!({
                "sport": "ride", "anchor": "ftp", "value": 262, "kind": kind.as_str(),
                "measured_on": "2026-11-20"
            }))?
            .anchors(day);
            let ftp = ftp.first_mut().ok_or("ftp")?;
            ftp.value.origin = Some(origin.to_owned());
            mirror_onto(&mut profile, ProfileTwin::FtpWatts, ftp);
            assert_eq!(profile.ftp_watts, Some(262), "{origin}");
            assert_eq!(
                profile.threshold_provenance.ftp_watts,
                Some(MetricProvenance {
                    kind,
                    origin: Some(origin.to_owned()),
                    as_of: Some(day),
                }),
                "bug: the row reads {origin}'s FTP as the athlete's own"
            );
            assert_eq!(
                profile.threshold_stated_on.ftp_watts, None,
                "bug: {origin}'s FTP carries a day the athlete stated it"
            );
        }

        // A test the athlete named measured the value: it stays theirs, dated
        // by the anchor, and reads as no estimate.
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        let mut lab = parse(&json!({
            "sport": "ride", "anchor": "ftp", "value": 262, "kind": "measured",
            "measured_on": "2026-11-20"
        }))?
        .anchors(day);
        let lab = lab.first_mut().ok_or("lab ftp")?;
        lab.value.origin = Some("lab".to_owned());
        mirror_onto(&mut profile, ProfileTwin::FtpWatts, lab);
        assert_eq!(
            (
                profile.threshold_provenance.ftp_watts.as_ref(),
                profile.threshold_stated_on.ftp_watts
            ),
            (None, Some(day)),
            "bug: an FTP the athlete measured in a lab reads as someone else's"
        );

        // Threshold pace and both heart rates keep it too.
        let coachs = |entry: Value| -> Result<SportAnchor, Box<dyn Error>> {
            let mut anchor = parse(&entry)?.anchors(day).pop().ok_or("anchor")?;
            anchor.value.origin = Some(COACH_STATED_ORIGIN.to_owned());
            Ok(anchor)
        };
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        for (twin, entry) in [
            (
                ProfileTwin::ThresholdPaceSecPerKm,
                json!({ "sport": "run", "anchor": "threshold_speed", "value": 4.0, "kind": "estimated" }),
            ),
            (
                ProfileTwin::MaxHr,
                json!({ "sport": "ride", "anchor": "max_heart_rate", "value": 190, "kind": "estimated" }),
            ),
            (
                ProfileTwin::ThresholdHr,
                json!({ "sport": "ride", "anchor": "threshold_heart_rate", "value": 170, "kind": "estimated" }),
            ),
        ] {
            mirror_onto(&mut profile, twin, &coachs(entry)?);
        }
        let coach = Some(MetricProvenance {
            kind: MeasurementKind::Estimated,
            origin: Some(COACH_STATED_ORIGIN.to_owned()),
            as_of: Some(day),
        });
        assert_eq!(
            profile.threshold_provenance,
            ThresholdProvenance {
                ftp_watts: None,
                threshold_hr: coach.clone(),
                max_hr: coach.clone(),
                threshold_pace_sec_per_km: coach,
            },
            "bug: a coach's pace or heart rate reads as the athlete's own on the row"
        );
        assert!(
            profile.threshold_stated_on.is_empty(),
            "bug: a coach's pace or heart rate carries a day the athlete stated it: {:?}",
            profile.threshold_stated_on
        );
        Ok(())
    }

    #[test]
    fn a_plain_field_and_its_twin_anchor_in_one_call_are_refused() -> TestResult {
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        let stated = parse(&json!({
            "sport": "ride", "anchor": "ftp", "value": 290, "kind": "measured"
        }))?
        .anchors(date(2026, 11, 2)?);
        let Err(refused) = reconcile(&mut profile, &["ftp_watts"], stated, &[]) else {
            return Err("expected a refusal".into());
        };
        assert!(refused.to_string().contains("state it once"));
        Ok(())
    }

    #[test]
    fn a_plain_field_supersedes_its_stored_twin_and_a_stated_twin_mirrors() -> TestResult {
        let day = date(2026, 11, 2)?;
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        let stored = parse(&json!({
            "sport": "ride", "anchor": "max_heart_rate", "value": 186, "kind": "measured"
        }))?
        .anchors(day);
        let stated = parse(&json!({
            "sport": "ride", "anchor": "critical_power", "value": 300, "kind": "estimated",
            "source": "vekta"
        }))?
        .anchors(day);
        profile.max_hr = Some(190);
        let writes = reconcile(&mut profile, &["max_hr"], stated, &stored)?;
        assert_eq!(
            writes.deletes,
            vec![(SportFamily::Ride, SportAnchorName::MaxHeartRate)]
        );
        assert_eq!(writes.upserts.len(), 1);
        let cp = profile.critical_power_watts.as_ref().ok_or("mirrored CP")?;
        assert_eq!(cp.value, 300);
        assert_eq!(cp.provenance.origin.as_deref(), Some("vekta"));
        assert_eq!(cp.provenance.kind, MeasurementKind::Estimated);
        Ok(())
    }

    #[test]
    fn map_at_or_below_critical_power_is_a_relationship_error() {
        let mut anchors = AthleteAnchors::default();
        let point = |value: f32| AnchorValue {
            value,
            low: None,
            high: None,
            origin: None,
            as_of: None,
            method: None,
            confidence: AnchorConfidence::Low,
        };
        anchors.ride.critical_power = Some(point(300.0));
        anchors.ride.map = Some(point(390.0));
        assert_eq!(relationship_errors(&anchors), Vec::<String>::new());
        anchors.ride.map = Some(point(290.0));
        let errors = relationship_errors(&anchors);
        assert_eq!(errors.len(), 1);
        assert!(errors.iter().all(|e| e.contains("ride map")));
    }
}
