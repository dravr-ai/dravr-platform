// ABOUTME: How one of an athlete's anchors reads: its value (plain only when measured at medium or high confidence, or stated by the athlete), its pace, who set it
// ABOUTME: The envelope notice, the coach's editor, the physiology screen and the prompt's athlete context word an anchor through these
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! How an anchor reads (carnet#1495, carnet#1516, carnet#1562).
//!
//! A low-confidence anchor is never shown as one precise number: it reads as
//! the range it states, or as an estimate when it states none. Watts and
//! beats per minute read as whole numbers. A speed reads as a pace: per
//! 100 m in the pool in either unit system, since the app has no pool
//! setting and the activity view writes pool pace per 100 m too; per
//! kilometre or per mile on land, as the reader's setting says. Who set it
//! reads as the reader's own value, as the athlete's own in a coach's view,
//! or as "from" whoever produced it; an origin stored as a code (imported,
//! estimated, promoted) reads in words, never as the code (carnet#1563).
//!
//! Only a measured anchor, or one the athlete stated as their own
//! ([`MeasurementKind::Stated`]), is stated as a plain number. One estimated,
//! or recording no kind, reads as an estimate at any confidence: the
//! Methodology framing rule (an estimate is quoted with an estimate marker,
//! never stated as a measurement) turns on how a value was produced, not on
//! how far it is trusted. The number an athlete gave as theirs names no test
//! and is no estimate, so it reads as they gave it (carnet#2094).
//!
//! The envelope notice names the anchor a session sits on with these, the
//! athlete's physiology screen lists every stored anchor with them, and the
//! athlete context in the agent's prompt names each anchor with
//! [`anchor_sentence`], so the same anchor never reads two ways.

use pierre_core::constants::time_constants::SECONDS_PER_MINUTE;
use pierre_core::constants::units::METERS_PER_KM;
use pierre_core::models::periodization::{AnchorConfidence, AnchorValue, SportFamily};
use pierre_core::models::{
    AnchorName, AnchorOrigin, AnchorUnit, MeasurementKind, TargetAnchor, UnitSystem,
    COACH_STATED_ORIGIN,
};

use crate::messaging_strings::{
    self, MessagingStringsRegistry, KEY_ENVELOPE_ANCHOR, KEY_ENVELOPE_ANCHOR_ESTIMATE,
    KEY_ENVELOPE_ANCHOR_RANGE, KEY_ENVELOPE_SOURCE_ATHLETE, KEY_ENVELOPE_SOURCE_ESTIMATED,
    KEY_ENVELOPE_SOURCE_FROM, KEY_ENVELOPE_SOURCE_IMPORTED, KEY_ENVELOPE_SOURCE_OWN,
    KEY_ENVELOPE_SOURCE_PROMOTED, KEY_HUMAN_COACH_ANCHOR_SOURCE_FOR_ATHLETE,
    KEY_HUMAN_COACH_ANCHOR_SOURCE_FOR_COACH,
};

/// The distance a swim pace is written per, in metres, in either unit system.
const SWIM_PACE_METRES: f64 = 100.0;

/// Who reads an anchor, which decides how one the athlete set is named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorReader {
    /// The athlete, about their own anchors: "your own value".
    Athlete,
    /// A coach, about one athlete's anchors: "the athlete's own value".
    Coach,
}

/// `point`'s value as it reads in `locale`, `kind` saying whether it was
/// measured, estimated or stated by the athlete.
///
/// One the athlete stated as their own ([`MeasurementKind::Stated`]) reads as
/// the number they gave, whatever the low confidence the reader maps a row
/// value at, or as the range they gave beside it ("240–260 W"), with no
/// estimate marker, at any confidence. Otherwise, at low confidence it is the
/// range the anchor states ("about 245–265 W (estimate)"), or an estimate when
/// it states none. At medium or high confidence a measured anchor reads as the
/// value itself, and any other as an estimate of it ("about 280 W
/// (estimate)"): an estimate is never stated as a measurement, and a kind that
/// was never recorded is no measurement.
/// A speed reads as a pace in `sport`, per 100 m in the pool and per
/// kilometre or mile on land as `units` reads.
///
/// Empty when the catalogue holds no string for an estimate or a range; the
/// caller decides whether to show the anchor without it.
#[must_use]
pub fn anchor_value_text(
    strings: &MessagingStringsRegistry,
    locale: &str,
    unit: AnchorUnit,
    sport: SportFamily,
    units: UnitSystem,
    point: &AnchorValue,
    kind: Option<MeasurementKind>,
) -> String {
    if kind == Some(MeasurementKind::Stated) {
        return anchor_range_text(unit, sport, units, point)
            .unwrap_or_else(|| with_unit(unit, sport, units, point.value));
    }
    if point.confidence != AnchorConfidence::Low {
        let value = with_unit(unit, sport, units, point.value);
        return if kind == Some(MeasurementKind::Measured) {
            value
        } else {
            strings.render(KEY_ENVELOPE_ANCHOR_ESTIMATE, locale, &[&value])
        };
    }
    match (point.low, point.high) {
        (Some(low), Some(high)) => {
            let (first, second) = ordered_for_display(unit, low, high);
            strings.render(
                KEY_ENVELOPE_ANCHOR_RANGE,
                locale,
                &[
                    &bare(unit, sport, units, first),
                    &with_unit(unit, sport, units, second),
                ],
            )
        }
        _ => strings.render(
            KEY_ENVELOPE_ANCHOR_ESTIMATE,
            locale,
            &[&with_unit(unit, sport, units, point.value)],
        ),
    }
}

/// One anchor an athlete holds, as a sentence names it.
#[derive(Debug, Clone, Copy)]
pub struct NamedAnchor<'point> {
    /// Which anchor it is: one of a sport family's, where a speed reads as
    /// pace per kilometre or mile on land and per 100 m in the pool, or one
    /// of the athlete's own.
    pub name: AnchorName,
    /// Its value with range, origin, day, method and confidence.
    pub point: &'point AnchorValue,
    /// Whether it was measured, estimated or stated by the athlete; `None`
    /// when it records no kind, which reads as an estimate.
    pub kind: Option<MeasurementKind>,
}

impl<'point> NamedAnchor<'point> {
    /// The anchor a session's targets sit on, as the session recorded it.
    #[must_use]
    pub const fn from_target(anchor: &'point TargetAnchor) -> Self {
        // An anchor stored before it named its sport: a speed reads as run
        // pace, the sport the profile row's speeds belong to.
        let sport = match anchor.sport {
            Some(sport) => sport,
            None => SportFamily::Run,
        };
        Self {
            name: AnchorName::Sport(sport, anchor.anchor),
            point: &anchor.value,
            kind: anchor.reading_kind(),
        }
    }
}

/// The sentence naming one anchor in `locale`.
///
/// It carries its label, its value as [`anchor_value_text`] reads it, and who
/// set it as [`anchor_source_text`] names it for `reader` ("Anchor: FTP
/// 285 W, from intervals.icu.").
///
/// The envelope notice and the coach's family editor name the anchor a
/// session sits on with it, and the athlete context in the agent's prompt
/// names each anchor the athlete holds with it.
///
/// `None` when the catalogue holds no label for the anchor, or the sentence
/// would leave a slot unfilled.
#[must_use]
pub fn anchor_sentence(
    strings: &MessagingStringsRegistry,
    locale: &str,
    reader: AnchorReader,
    units: UnitSystem,
    anchor: NamedAnchor<'_>,
) -> Option<String> {
    let label = strings.get(
        &messaging_strings::envelope_anchor_label_key(anchor.name.code()),
        locale,
    );
    if label.is_empty() {
        return None;
    }
    // The family decides only how a speed reads, and none of the athlete's
    // own anchors is a speed.
    let sport = anchor.name.sport().unwrap_or(SportFamily::Run);
    let value = anchor_value_text(
        strings,
        locale,
        anchor.name.unit(),
        sport,
        units,
        anchor.point,
        anchor.kind,
    );
    let source = anchor_source_text(strings, locale, reader, anchor.point.origin.as_deref());
    messaging_strings::filled(strings.render(
        KEY_ENVELOPE_ANCHOR,
        locale,
        &[&label, &value, &source],
    ))
}

/// The range `point` states, as "365–395 W" or "4:05–4:15/km".
///
/// Both ends are written as [`anchor_value_text`] writes them, a pace range
/// from its faster end. `None` unless the anchor states both ends.
#[must_use]
pub fn anchor_range_text(
    unit: AnchorUnit,
    sport: SportFamily,
    units: UnitSystem,
    point: &AnchorValue,
) -> Option<String> {
    let (Some(low), Some(high)) = (point.low, point.high) else {
        return None;
    };
    let (first, second) = ordered_for_display(unit, low, high);
    Some(format!(
        "{}–{}",
        bare(unit, sport, units, first),
        with_unit(unit, sport, units, second)
    ))
}

/// Who set an anchor whose origin is `origin`, as `reader` reads it, in
/// `locale`.
///
/// A stored origin code ([`AnchorOrigin::parse`]), in any letter case,
/// reads in the words [`origin_code_key`] gives it, never as the code: an
/// anchor the athlete stated reads as the reader's own value, or as the
/// athlete's own in a coach's view, and an anchor naming no origin is the
/// athlete's. One the athlete's human coach set ([`COACH_STATED_ORIGIN`], in
/// any letter case) reads as set by their coach, or by a coach in a coach's
/// view (carnet#1561). Any other origin is the provider, app or test that
/// produced the anchor, and reads as "from" it, exactly as named.
#[must_use]
pub fn anchor_source_text(
    strings: &MessagingStringsRegistry,
    locale: &str,
    reader: AnchorReader,
    origin: Option<&str>,
) -> String {
    let Some(origin) = origin else {
        return strings.get(origin_code_key(AnchorOrigin::Athlete, reader), locale);
    };
    // Matched whatever its case, as the codes below are, so a "Coach" never
    // reads raw; ahead of them, since `coach` is no stored code and would
    // otherwise read as "from coach".
    if origin.eq_ignore_ascii_case(COACH_STATED_ORIGIN) {
        return strings.get(
            match reader {
                AnchorReader::Athlete => KEY_HUMAN_COACH_ANCHOR_SOURCE_FOR_ATHLETE,
                AnchorReader::Coach => KEY_HUMAN_COACH_ANCHOR_SOURCE_FOR_COACH,
            },
            locale,
        );
    }
    // The model writes a per-sport anchor's source as free text, so a code
    // can arrive as "Imported" or "PROMOTED"; the code's words are the same.
    // Only this reading folds case: stored data decodes exactly as written.
    AnchorOrigin::parse(&origin.to_ascii_lowercase()).map_or_else(
        || strings.render(KEY_ENVELOPE_SOURCE_FROM, locale, &[origin]),
        |code| strings.get(origin_code_key(code, reader), locale),
    )
}

/// The key of the words a stored origin code reads as for `reader`. The one
/// place an [`AnchorOrigin`] is given its words: a new origin does not
/// compile until it has them.
const fn origin_code_key(code: AnchorOrigin, reader: AnchorReader) -> &'static str {
    match code {
        AnchorOrigin::Athlete => match reader {
            AnchorReader::Athlete => KEY_ENVELOPE_SOURCE_OWN,
            AnchorReader::Coach => KEY_ENVELOPE_SOURCE_ATHLETE,
        },
        AnchorOrigin::Imported => KEY_ENVELOPE_SOURCE_IMPORTED,
        AnchorOrigin::Estimated => KEY_ENVELOPE_SOURCE_ESTIMATED,
        AnchorOrigin::Promoted => KEY_ENVELOPE_SOURCE_PROMOTED,
    }
}

/// A range's ends in the order they read: a pace range runs from the faster
/// pace (the higher speed) to the slower one.
fn ordered_for_display(unit: AnchorUnit, low: f32, high: f32) -> (f32, f32) {
    if unit == AnchorUnit::MetresPerSecond {
        (high, low)
    } else {
        (low, high)
    }
}

/// A value with its unit: watts, beats per minute, joules, metres, ml/kg/min,
/// or a speed as a pace — per 100 m in the pool, per kilometre or mile on
/// land as `units` reads.
fn with_unit(unit: AnchorUnit, sport: SportFamily, units: UnitSystem, value: f32) -> String {
    let number = bare(unit, sport, units, value);
    match unit {
        AnchorUnit::Watts => format!("{number} W"),
        AnchorUnit::BeatsPerMinute => format!("{number} bpm"),
        AnchorUnit::Joules => format!("{number} J"),
        AnchorUnit::Metres => format!("{number} m"),
        AnchorUnit::MillilitresPerKgMin => format!("{number} ml/kg/min"),
        AnchorUnit::MetresPerSecond if sport == SportFamily::Swim => format!("{number}/100 m"),
        AnchorUnit::MetresPerSecond => format!("{number}/{}", units.distance_symbol()),
    }
}

/// A value without its unit: a whole number, or a speed as `m:ss` of pace.
fn bare(unit: AnchorUnit, sport: SportFamily, units: UnitSystem, value: f32) -> String {
    if unit != AnchorUnit::MetresPerSecond || value <= 0.0 {
        return format!("{:.0}", value.round());
    }
    let per = if sport == SportFamily::Swim {
        SWIM_PACE_METRES
    } else {
        // A kilometre, or a mile: the metres in one of `units`' distance units.
        METERS_PER_KM / units.distance_from_km(1.0)
    };
    // A pace of at most a few minutes: far inside u64.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seconds = (per / f64::from(value)).round() as u64;
    format!(
        "{}:{:02}",
        seconds / SECONDS_PER_MINUTE,
        seconds % SECONDS_PER_MINUTE
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::{
        sport_anchors, AthleteAnchorName, MetricProvenance, ProvenancedValue, SportAnchorName,
        SportType, UserPhysiologicalProfile, ATHLETE_REPORTED_ORIGIN, SUPPORTED_LOCALES,
    };
    use uuid::Uuid;

    /// Whether `text` carries `code` as a word of its own, the way an
    /// interpolated origin code would read ("from imported"): a word that
    /// merely starts with it ("the athlete's") is not the code.
    fn names_the_code(text: &str, code: &str) -> bool {
        text.split_whitespace()
            .any(|word| word.trim_matches(|c: char| c.is_ascii_punctuation()) == code)
    }

    fn point(value: f32, range: Option<(f32, f32)>, confidence: AnchorConfidence) -> AnchorValue {
        AnchorValue {
            value,
            low: range.map(|(low, _)| low),
            high: range.map(|(_, high)| high),
            origin: None,
            as_of: None,
            method: None,
            confidence,
        }
    }

    #[test]
    fn a_swim_speed_reads_as_pace_per_100_metres() {
        assert_eq!(
            with_unit(
                AnchorUnit::MetresPerSecond,
                SportFamily::Swim,
                UnitSystem::Metric,
                1.25
            ),
            "1:20/100 m",
            "bug: a pool speed reads as pace per 100 m"
        );
        assert_eq!(
            with_unit(
                AnchorUnit::MetresPerSecond,
                SportFamily::Run,
                UnitSystem::Metric,
                4.0
            ),
            "4:10/km",
            "bug: a run speed reads as pace per km"
        );
        assert_eq!(
            with_unit(
                AnchorUnit::BeatsPerMinute,
                SportFamily::Run,
                UnitSystem::Metric,
                171.6
            ),
            "172 bpm",
            "bug: a heart rate reads as whole beats per minute"
        );
    }

    #[test]
    fn an_imperial_reader_reads_run_pace_per_mile_and_pool_pace_per_100_metres() {
        assert_eq!(
            with_unit(
                AnchorUnit::MetresPerSecond,
                SportFamily::Run,
                UnitSystem::Imperial,
                4.0
            ),
            "6:42/mi",
            "bug: an imperial runner reads 4 m/s as pace per mile (1609.344 m / 4 m/s = 402 s)"
        );
        assert_eq!(
            with_unit(
                AnchorUnit::MetresPerSecond,
                SportFamily::Swim,
                UnitSystem::Imperial,
                1.25
            ),
            "1:20/100 m",
            "bug: there is no pool setting, so pool pace stays per 100 m on imperial"
        );
        assert_eq!(
            with_unit(
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Imperial,
                285.0
            ),
            "285 W",
            "bug: watts are watts in either system"
        );
    }

    #[test]
    fn a_low_confidence_value_reads_as_its_range_or_an_estimate_never_a_point() {
        let strings = MessagingStringsRegistry::new();
        let ranged = point(255.0, Some((245.0, 265.0)), AnchorConfidence::Low);
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &ranged,
                Some(MeasurementKind::Measured)
            ),
            "about 245–265 W (estimate)",
            "bug: a low-confidence anchor with a range reads as that range, measured or not"
        );
        let bare_point = point(285.0, None, AnchorConfidence::Low);
        assert_eq!(
            anchor_value_text(
                &strings,
                "fr",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &bare_point,
                Some(MeasurementKind::Measured)
            ),
            "environ 285 W (estimation)",
            "bug: a low-confidence anchor with no range reads as an estimate, in the reader's words"
        );
        let measured = point(380.0, Some((365.0, 395.0)), AnchorConfidence::High);
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &measured,
                Some(MeasurementKind::Measured)
            ),
            "380 W",
            "bug: a measured high-confidence anchor reads as its value"
        );
    }

    #[test]
    fn an_estimated_anchor_reads_as_an_estimate_whatever_its_confidence() {
        let strings = MessagingStringsRegistry::new();
        let high = point(380.0, Some((365.0, 395.0)), AnchorConfidence::High);
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &high,
                Some(MeasurementKind::Estimated)
            ),
            "about 380 W (estimate)",
            "bug: an estimate stored at high confidence reads as a measured number"
        );
        let medium_pace = point(4.0, None, AnchorConfidence::Medium);
        assert_eq!(
            anchor_value_text(
                &strings,
                "fr",
                AnchorUnit::MetresPerSecond,
                SportFamily::Run,
                UnitSystem::Metric,
                &medium_pace,
                Some(MeasurementKind::Estimated)
            ),
            "environ 4:10/km (estimation)",
            "bug: an estimated pace at medium confidence reads as an estimate, in the reader's words"
        );
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &high,
                None
            ),
            "about 380 W (estimate)",
            "bug: an anchor recording no kind is no measurement, so it is never stated as one"
        );
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &high,
                Some(MeasurementKind::Measured)
            ),
            "380 W",
            "bug: a measured high-confidence anchor still reads as its value"
        );
    }

    #[test]
    fn a_stated_range_reads_from_its_faster_end_in_the_readers_units() {
        let pace = point(4.0, Some((3.92, 4.08)), AnchorConfidence::Medium);
        assert_eq!(
            anchor_range_text(
                AnchorUnit::MetresPerSecond,
                SportFamily::Run,
                UnitSystem::Metric,
                &pace
            )
            .as_deref(),
            Some("4:05–4:15/km"),
            "bug: a pace range opens on its faster end"
        );
        assert_eq!(
            anchor_range_text(
                AnchorUnit::MetresPerSecond,
                SportFamily::Run,
                UnitSystem::Imperial,
                &pace
            )
            .as_deref(),
            Some("6:34–6:51/mi"),
            "bug: an imperial reader reads both ends per mile"
        );
        let power = point(380.0, Some((365.0, 395.0)), AnchorConfidence::High);
        assert_eq!(
            anchor_range_text(
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &power
            )
            .as_deref(),
            Some("365–395 W"),
            "bug: a power range opens on its low end"
        );
        let half = AnchorValue {
            high: None,
            ..power
        };
        assert_eq!(
            anchor_range_text(
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &half
            ),
            None,
            "bug: one end is not a range"
        );
    }

    #[test]
    fn an_anchor_the_athlete_set_is_named_for_its_reader() {
        let strings = MessagingStringsRegistry::new();
        assert_eq!(
            anchor_source_text(&strings, "en", AnchorReader::Athlete, None),
            "your own value",
            "bug: an anchor naming no origin is the athlete's own"
        );
        assert_eq!(
            anchor_source_text(
                &strings,
                "en",
                AnchorReader::Coach,
                Some(ATHLETE_REPORTED_ORIGIN)
            ),
            "the athlete's own value",
            "bug: a coach reads an athlete-reported anchor as the athlete's"
        );
        assert_eq!(
            anchor_source_text(&strings, "en", AnchorReader::Athlete, Some("intervals.icu")),
            "from intervals.icu",
            "bug: an anchor someone else produced names them"
        );
    }

    #[test]
    fn an_imported_anchor_reads_as_another_app_never_as_the_code() {
        let strings = MessagingStringsRegistry::new();
        let imported = Some(AnchorOrigin::Imported.as_str());
        assert_eq!(
            anchor_source_text(&strings, "en", AnchorReader::Athlete, imported),
            "from another app",
            "bug: an imported anchor reads as the code 'imported'"
        );
        assert_eq!(
            anchor_source_text(&strings, "en", AnchorReader::Coach, imported),
            "from another app",
            "bug: a coach reads an imported anchor differently from the athlete"
        );
        assert_eq!(
            anchor_source_text(&strings, "fr", AnchorReader::Athlete, imported),
            "d'une autre app",
            "bug: an imported anchor is not worded in the reader's language"
        );
    }

    #[test]
    fn an_estimated_anchor_reads_as_not_yet_measured_never_as_the_code() {
        let strings = MessagingStringsRegistry::new();
        let estimated = Some(AnchorOrigin::Estimated.as_str());
        assert_eq!(
            anchor_source_text(&strings, "en", AnchorReader::Athlete, estimated),
            "not yet measured",
            "bug: an estimated anchor reads as the code 'estimated'"
        );
        assert_eq!(
            anchor_source_text(&strings, "es", AnchorReader::Coach, estimated),
            "aún sin medir",
            "bug: an estimated anchor is not worded in the reader's language"
        );
    }

    #[test]
    fn a_promoted_anchor_reads_as_recent_measurements_never_as_the_code() {
        let strings = MessagingStringsRegistry::new();
        let promoted = Some(AnchorOrigin::Promoted.as_str());
        assert_eq!(
            anchor_source_text(&strings, "en", AnchorReader::Athlete, promoted),
            "from recent measurements",
            "bug: a promoted anchor reads as the code 'promoted'"
        );
        assert_eq!(
            anchor_source_text(&strings, "de", AnchorReader::Coach, promoted),
            "aus aktuellen Messungen",
            "bug: a promoted anchor is not worded in the reader's language"
        );
    }

    #[test]
    fn an_origin_code_in_any_case_reads_in_words_and_a_name_keeps_its_case() {
        let strings = MessagingStringsRegistry::new();
        for (locale, origin, words) in [
            ("en", "Imported", "from another app"),
            ("en", "PROMOTED", "from recent measurements"),
            ("en", "Estimated", "not yet measured"),
            ("en", "Athlete", "your own value"),
            ("en", "Athlete-Reported", "your own value"),
            ("fr", "IMPORTED", "d'une autre app"),
            ("fr", "Promoted", "de mesures récentes"),
            ("fr", "eStImAtEd", "en attente d'une mesure"),
        ] {
            assert_eq!(
                anchor_source_text(&strings, locale, AnchorReader::Athlete, Some(origin)),
                words,
                "bug: the code written as '{origin}' does not read in its {locale} words"
            );
        }
        assert_eq!(
            anchor_source_text(&strings, "en", AnchorReader::Athlete, Some("Intervals.icu")),
            "from Intervals.icu",
            "bug: a provider's name is not shown exactly as stored"
        );
        assert_eq!(
            anchor_source_text(&strings, "fr", AnchorReader::Coach, Some("TrainingPeaks")),
            "de TrainingPeaks",
            "bug: a provider's name is not shown exactly as stored"
        );
    }

    #[test]
    fn no_origin_code_reaches_a_reader_raw_in_any_locale() {
        let strings = MessagingStringsRegistry::new();
        let spellings: Vec<(AnchorOrigin, &str)> = AnchorOrigin::ALL
            .into_iter()
            .map(|code| (code, code.as_str()))
            .chain([(AnchorOrigin::Athlete, ATHLETE_REPORTED_ORIGIN)])
            .collect();
        for (code, stored) in spellings {
            for locale in SUPPORTED_LOCALES {
                for reader in [AnchorReader::Athlete, AnchorReader::Coach] {
                    let text = anchor_source_text(&strings, locale, reader, Some(stored));
                    assert!(
                        !names_the_code(&text, stored),
                        "bug: the stored code '{stored}' reaches a {reader:?} raw in {locale}: '{text}'"
                    );
                    assert_eq!(
                        Some(text),
                        strings.get_exact(origin_code_key(code, reader), locale),
                        "bug: '{stored}' has no words of its own in {locale}, or reads through another key"
                    );
                }
            }
        }
    }

    #[test]
    fn an_anchor_a_coach_set_is_named_for_its_reader() {
        let strings = MessagingStringsRegistry::new();
        assert_eq!(
            anchor_source_text(
                &strings,
                "en",
                AnchorReader::Athlete,
                Some(COACH_STATED_ORIGIN)
            ),
            "set by your coach", // humanCoach.anchorSource.forAthlete
            "bug: the athlete reads an anchor their coach set as their coach's"
        );
        assert_eq!(
            anchor_source_text(
                &strings,
                "en",
                AnchorReader::Coach,
                Some(COACH_STATED_ORIGIN)
            ),
            "set by a coach",
            "bug: a coach reads an anchor a coach set as a coach's, never as the athlete's own"
        );
        assert_eq!(
            anchor_source_text(&strings, "en", AnchorReader::Athlete, Some("Coach")),
            "set by your coach", // humanCoach.anchorSource.forAthlete
            "bug: the coach origin in another case reads raw as \"from Coach\""
        );
    }

    /// The FTP an athlete saved with `set_physiology`, as the one anchors
    /// reader maps it off the profile row: low confidence, their origin, and
    /// the kind it reads it with.
    fn row_ftp(watts: u32) -> Option<(AnchorValue, Option<MeasurementKind>)> {
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        profile.ftp_watts = Some(watts);
        let held = sport_anchors::held_anchors(&profile, &[]);
        let kind = held.kind(SportFamily::Ride, SportAnchorName::Ftp);
        held.values().ride.ftp.clone().map(|ftp| (ftp, kind))
    }

    #[test]
    fn a_number_the_athlete_stated_with_a_range_reads_as_that_range_at_any_confidence() {
        let strings = MessagingStringsRegistry::new();
        for confidence in [
            AnchorConfidence::Low,
            AnchorConfidence::Medium,
            AnchorConfidence::High,
        ] {
            let ftp = point(250.0, Some((240.0, 260.0)), confidence);
            let read = |kind| {
                anchor_value_text(
                    &strings,
                    "en",
                    AnchorUnit::Watts,
                    SportFamily::Ride,
                    UnitSystem::Metric,
                    &ftp,
                    kind,
                )
            };
            assert_eq!(
                read(Some(MeasurementKind::Stated)),
                "240–260 W",
                "bug: a stated range reads as a bare midpoint or an estimate at {confidence:?}"
            );
            assert_ne!(
                read(Some(MeasurementKind::Estimated)),
                "240–260 W",
                "bug: an estimate reads without its marker at {confidence:?}"
            );
        }
        let one_end = AnchorValue {
            low: Some(240.0),
            ..point(250.0, None, AnchorConfidence::Low)
        };
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &one_end,
                Some(MeasurementKind::Stated)
            ),
            "250 W",
            "bug: a stated number with one end of a range reads as a range"
        );
        let pace = point(4.0, Some((3.9, 4.1)), AnchorConfidence::Low);
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::MetresPerSecond,
                SportFamily::Run,
                UnitSystem::Metric,
                &pace,
                Some(MeasurementKind::Stated)
            ),
            "4:04–4:16/km",
            "bug: a stated pace range does not read from its faster end"
        );
    }

    #[test]
    fn a_threshold_the_athlete_stated_reads_as_their_number_never_an_estimate() {
        let strings = MessagingStringsRegistry::new();
        let (ftp, kind) = row_ftp(250).expect("the row FTP maps onto the bike");
        assert_eq!(
            (ftp.confidence, kind),
            (AnchorConfidence::Low, Some(MeasurementKind::Stated)),
            "premise: the reader maps a row value the athlete stated at low confidence"
        );
        for (locale, read) in [("en", "250 W"), ("fr", "250 W")] {
            assert_eq!(
                anchor_value_text(
                    &strings,
                    locale,
                    AnchorUnit::Watts,
                    SportFamily::Ride,
                    UnitSystem::Metric,
                    &ftp,
                    kind
                ),
                read,
                "bug: the FTP the athlete stated reads as an estimate in {locale}"
            );
        }
        // The athlete's origin alone is no statement: an anchor recording no
        // kind, whoever set it, reads as an estimate (carnet#1562).
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &ftp,
                None
            ),
            "about 250 W (estimate)",
            "bug: an anchor recording no kind reads as the athlete's own number"
        );
        let imported = AnchorValue {
            origin: Some("intervals.icu".to_owned()),
            ..ftp.clone()
        };
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &imported,
                Some(MeasurementKind::Estimated)
            ),
            "about 250 W (estimate)",
            "bug: a provider's FTP reads as the athlete's own number"
        );
        assert_eq!(
            anchor_value_text(
                &strings,
                "en",
                AnchorUnit::Watts,
                SportFamily::Ride,
                UnitSystem::Metric,
                &ftp,
                Some(MeasurementKind::Estimated)
            ),
            "about 250 W (estimate)",
            "bug: an anchor recording an estimated kind reads as stated because its origin is the athlete's"
        );
    }

    #[test]
    fn the_sentence_names_the_anchor_its_value_and_who_set_it() {
        let strings = MessagingStringsRegistry::new();
        let (ftp, kind) = row_ftp(250).expect("the row FTP maps onto the bike");
        let named = NamedAnchor {
            name: AnchorName::Sport(SportFamily::Ride, SportAnchorName::Ftp),
            point: &ftp,
            kind,
        };
        assert_eq!(
            anchor_sentence(
                &strings,
                "en",
                AnchorReader::Coach,
                UnitSystem::Metric,
                named
            )
            .as_deref(),
            Some("Anchor: FTP 250 W, the athlete's own value."),
            "bug: a coach's reading of the athlete's stated FTP"
        );
        assert_eq!(
            anchor_sentence(
                &strings,
                "en",
                AnchorReader::Athlete,
                UnitSystem::Metric,
                named
            )
            .as_deref(),
            Some("Anchor: FTP 250 W, your own value."),
            "bug: the athlete's reading of their own stated FTP"
        );
    }

    /// Every anchor a sentence can name, a sport family's or the athlete's
    /// own, has its label in every locale the compiled catalogue carries:
    /// an anchor with none is left out of the sentence, so a missing label
    /// would drop the anchor from the notice, the screen and the prompt.
    #[test]
    fn every_anchor_has_its_label_in_every_compiled_locale() {
        let strings = MessagingStringsRegistry::new();
        let codes = SportAnchorName::ALL
            .map(SportAnchorName::as_str)
            .into_iter()
            .chain(AthleteAnchorName::ALL.map(AthleteAnchorName::as_str));
        for code in codes {
            for locale in SUPPORTED_LOCALES {
                let label =
                    strings.get_exact(&messaging_strings::envelope_anchor_label_key(code), locale);
                assert!(
                    label.is_some_and(|label| !label.trim().is_empty()),
                    "bug: the anchor '{code}' has no label in {locale}, so no sentence names it"
                );
            }
        }
    }

    #[test]
    fn the_athletes_own_anchors_read_with_their_unit_source_and_framing() {
        let strings = MessagingStringsRegistry::new();
        let mut profile = UserPhysiologicalProfile::new(Uuid::nil(), SportType::Ride);
        profile.resting_hr = Some(46);
        profile.vo2_max = Some(58.4);
        profile.vo2_max_method = Some("cooper_test".to_owned());
        profile.w_prime_joules = Some(ProvenancedValue::new(
            18_500,
            MetricProvenance {
                kind: MeasurementKind::Estimated,
                origin: Some("vekta".to_owned()),
                as_of: None,
            },
        ));
        profile.d_prime_meters = Some(ProvenancedValue::new(
            180.0,
            MetricProvenance {
                kind: MeasurementKind::Measured,
                origin: Some(ATHLETE_REPORTED_ORIGIN.to_owned()),
                as_of: None,
            },
        ));
        let held = sport_anchors::held_anchors(&profile, &[]);
        let sentence = |name: AthleteAnchorName| {
            let point = held.own(name).expect("the profile holds it");
            anchor_sentence(
                &strings,
                "en",
                AnchorReader::Coach,
                UnitSystem::Metric,
                NamedAnchor {
                    name: AnchorName::Athlete(name),
                    point,
                    kind: held.own_kind(name),
                },
            )
        };

        assert_eq!(
            sentence(AthleteAnchorName::RestingHeartRate).as_deref(),
            Some("Anchor: resting heart rate 46 bpm, the athlete's own value."),
            "bug: the resting heart rate the athlete stated reads as an estimate"
        );
        assert_eq!(
            sentence(AthleteAnchorName::Vo2max).as_deref(),
            Some("Anchor: VO2max about 58 ml/kg/min (estimate), the athlete's own value."),
            "bug: a VO2max found by an equation reads as a plain number"
        );
        assert_eq!(
            sentence(AthleteAnchorName::WPrime).as_deref(),
            Some("Anchor: W′ about 18500 J (estimate), from vekta."),
            "bug: W′ lost its estimate marker or its producer"
        );
        assert_eq!(
            sentence(AthleteAnchorName::DPrime).as_deref(),
            Some("Anchor: D′ about 180 m (estimate), the athlete's own value."),
            "bug: a D′ read off the profile row at low confidence reads as one precise number"
        );
    }
}
