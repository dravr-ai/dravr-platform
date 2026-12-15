// ABOUTME: Tells when an athlete's own words say one anchor's value and nothing else, in any supported locale
// ABOUTME: So the prompt does not carry a remembered FTP beside the one the profile gives

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Reading an anchor back from an athlete's words.
//!
//! [`crate::anchor_strings`] words a stored anchor; this module asks the other
//! question, whether a sentence the athlete wrote only repeats one. It reads
//! the same catalogue labels, so a label changed there is changed here.

use dravr_cageux::models::sport_alias;
use pierre_core::models::periodization::SportFamily;
use pierre_core::models::{AnchorName, AnchorUnit, SUPPORTED_LOCALES};

use crate::messaging_strings::{self, MessagingStringsRegistry};

/// Whether `text` says one value of `name` and nothing else, in an athlete's
/// own words.
///
/// That is the anchor's label in any supported locale ("HR" standing for
/// "heart rate"), then one number, then its unit or no unit ("FTP 285 W", "ma
/// FC de repos est à 46").
///
/// It errs towards no. Text that says anything more is more than the value,
/// and whoever asks would lose it: a second number, a unit that is not the
/// anchor's (a weight in kg), words after the number, a clause break, a sign
/// that bounds the number or makes it a change ("> 285", "+15"), or any word
/// before it but the anchor's own sport and a lead-in one ("my", "is about").
/// An old FTP, a target one, a running one and an indoor one are each a fact of
/// their own. So is text naming the metric otherwise than its label does
/// ("LTHR").
///
/// Text that names no sport says the anchor of the sport it leaves unsaid: the
/// bike for a power, the run for a pace, and for a heart rate `main_sport`, the
/// family the athlete mostly trains. A plain "FTP 285 W" is the bike's, and no
/// repeat of a run FTP.
#[must_use]
pub fn states_only_anchor(
    strings: &MessagingStringsRegistry,
    name: AnchorName,
    main_sport: Option<SportFamily>,
    text: &str,
) -> bool {
    let text = text.to_lowercase();
    let key = messaging_strings::envelope_anchor_label_key(name.code());
    SUPPORTED_LOCALES.iter().any(|locale| {
        let label = strings.get(&key, locale).to_lowercase();
        let abbreviated = label.replace("heart rate", "hr");
        !label.is_empty()
            && [label, abbreviated].iter().any(|label| {
                text.split_once(label.as_str())
                    .is_some_and(|(before, after)| {
                        leaves_only_a_value(name, main_sport, before, after)
                    })
            })
    })
}

/// Whether `before` and `after`, the lowercase text either side of the label
/// of `name`, hold one number in its unit and nothing else of substance, for
/// the sport `name` belongs to.
fn leaves_only_a_value(
    name: AnchorName,
    main_sport: Option<SportFamily>,
    before: &str,
    after: &str,
) -> bool {
    let inside_a_word =
        before.ends_with(char::is_alphanumeric) || after.starts_with(char::is_alphanumeric);
    let Some(at) = after.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    let (link, value) = after.split_at(at);
    let unit = value
        .trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ',' | ':'))
        .trim();
    let lead_in = [before, link];
    let of_its_sport = name.sport().is_none()
        || name.sport() == sport_left_unsaid(name.unit(), unit, main_sport)
        || lead_in
            .into_iter()
            .flat_map(words)
            .any(|word| names_own_sport(name, word));
    !inside_a_word
        && of_its_sport
        && (unit.is_empty() || written_units(name.unit()).contains(&unit))
        && lead_in.into_iter().all(|text| adds_nothing(name, text))
}

/// The sport an athlete means by a value in `metric`, written in `unit`, when
/// they name none: the bike for a power, the run for a pace unless it is per
/// 100 m, and `main_sport` for a heart rate. The profile row files its own
/// fields the same way (`ProfileTwin::anchor`).
fn sport_left_unsaid(
    metric: AnchorUnit,
    unit: &str,
    main_sport: Option<SportFamily>,
) -> Option<SportFamily> {
    match metric {
        AnchorUnit::Watts => Some(SportFamily::Ride),
        AnchorUnit::MetresPerSecond if unit.starts_with("/100") => Some(SportFamily::Swim),
        AnchorUnit::MetresPerSecond => Some(SportFamily::Run),
        AnchorUnit::BeatsPerMinute => main_sport,
        // No sport holds an anchor in these.
        AnchorUnit::Joules | AnchorUnit::Metres | AnchorUnit::MillilitresPerKgMin => None,
    }
}

/// The words that lead up to a value without saying anything about it:
/// articles, possessives, "is" and "about", in every supported locale. A word
/// that is not here may be the one that makes the value another fact.
const LEAD_IN_WORDS: &[&str] = &[
    // English
    "my", "the", "a", "is", "of", "at", "about", "around", //
    // French
    "ma", "mon", "la", "le", "une", "un", "est", "à", "de", "environ", //
    // Spanish
    "mi", "el", "una", "es", "unos", //
    // German
    "meine", "mein", "die", "der", "das", "ist", "liegt", "bei", "etwa", //
    // Portuguese
    "minha", "meu", "o", "uma", "é", "cerca",
];

/// Whether `text`, lowercase, only leads up to a value of `name`: words that
/// are the anchor's own sport or [`LEAD_IN_WORDS`], and the signs that mean
/// "is" or "about". Any other sign may be the one that makes the value another
/// fact: a bound, a change, a clause break.
fn adds_nothing(name: AnchorName, text: &str) -> bool {
    text.chars()
        .all(|c| c.is_alphabetic() || c.is_whitespace() || matches!(c, ':' | '=' | '~' | '≈'))
        && words(text).all(|word| LEAD_IN_WORDS.contains(&word) || names_own_sport(name, word))
}

/// The words of `text`.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphabetic())
        .filter(|word| !word.is_empty())
}

/// Whether `word`, lowercase, names the sport `name` belongs to.
fn names_own_sport(name: AnchorName, word: &str) -> bool {
    name.sport()
        .is_some_and(|family| sport_alias::resolve_sport_type(word) == Some(family.sport()))
}

/// The ways an athlete writes `unit` after a number, in lowercase.
const fn written_units(unit: AnchorUnit) -> &'static [&'static str] {
    match unit {
        AnchorUnit::Watts => &["w", "watt", "watts"],
        AnchorUnit::BeatsPerMinute => &["bpm"],
        AnchorUnit::Joules => &["j", "kj"],
        AnchorUnit::Metres => &["m"],
        AnchorUnit::MillilitresPerKgMin => &["ml/kg/min"],
        AnchorUnit::MetresPerSecond => &["/km", "min/km", "/mi", "min/mi", "/100 m", "/100m"],
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::periodization::SportFamily;
    use pierre_core::models::{AnchorName, AthleteAnchorName, SportAnchorName};

    use super::states_only_anchor;
    use crate::messaging_strings::MessagingStringsRegistry;

    const RIDE_FTP: AnchorName = AnchorName::Sport(SportFamily::Ride, SportAnchorName::Ftp);
    const RIDE_MAX_HR: AnchorName =
        AnchorName::Sport(SportFamily::Ride, SportAnchorName::MaxHeartRate);
    const RUN_THRESHOLD: AnchorName =
        AnchorName::Sport(SportFamily::Run, SportAnchorName::ThresholdSpeed);
    const RESTING_HR: AnchorName = AnchorName::Athlete(AthleteAnchorName::RestingHeartRate);
    const VO2MAX: AnchorName = AnchorName::Athlete(AthleteAnchorName::Vo2max);

    #[test]
    fn the_athletes_words_for_one_value_are_read_in_every_locale() {
        let strings = MessagingStringsRegistry::new();
        for (name, text) in [
            (RIDE_FTP, "FTP 285 W"),
            (RIDE_FTP, "my FTP is about 285"),
            (RIDE_FTP, "ftp: 285w"),
            (RIDE_FTP, "FTP ~ 285 W"),
            (RIDE_FTP, "cycling FTP 285 watts"),
            (RIDE_FTP, "une FTP de 285 W"),
            (RIDE_MAX_HR, "max heart rate 188"),
            (RIDE_MAX_HR, "my max HR is 188 bpm"),
            (RIDE_MAX_HR, "FC max à 188 bpm"),
            (RIDE_MAX_HR, "FC máxima 188"),
            (RIDE_MAX_HR, "maximale Herzfrequenz 188 bpm"),
            (RUN_THRESHOLD, "allure seuil 4:15/km"),
            (RUN_THRESHOLD, "threshold pace 4:15 min/km"),
            (RESTING_HR, "resting HR around 44"),
            (RESTING_HR, "ma FC de repos est à 46"),
            (RESTING_HR, "FC en reposo 46 bpm"),
            (RESTING_HR, "FC de repouso 46"),
            (RESTING_HR, "Ruheherzfrequenz 46"),
            (VO2MAX, "VO2max 58.4 ml/kg/min"),
            (VO2MAX, "VO2máx 58,4"),
            (RIDE_FTP, "meine FTP liegt bei etwa 285 W"),
            (RIDE_FTP, "minha FTP é cerca de 285 W"),
            (RIDE_FTP, "mi FTP es de unos 285 W"),
        ] {
            assert!(
                states_only_anchor(&strings, name, Some(SportFamily::Ride), text),
                "bug: {text:?} says the {} and nothing else",
                name.code()
            );
        }
    }

    #[test]
    fn words_that_say_more_than_one_value_are_never_read_as_the_anchor() {
        let strings = MessagingStringsRegistry::new();
        for (name, text) in [
            // A weight, alone or beside the metric: nothing else carries it.
            (RIDE_FTP, "weight 72 kg"),
            (RIDE_FTP, "weight 72 kg, FTP 285 W"),
            (RIDE_FTP, "FTP 285 W, weight 72 kg"),
            (RIDE_FTP, "FTP 285 W at 72 kg"),
            (RIDE_FTP, "FTP unknown but weight 72 kg"),
            (RIDE_FTP, "weight unknown, FTP 285 W"),
            (RIDE_FTP, "FTP 3.9 W/kg"),
            // Another sport's, or another setting's.
            (RIDE_FTP, "running FTP 300 W"),
            (RIDE_FTP, "FTP en course à pied 300 W"),
            (RIDE_FTP, "indoor FTP 270 W"),
            (RIDE_FTP, "FTP (home trainer) 270 W"),
            (RIDE_FTP, "FTP corriendo 300 W"),
            (RIDE_FTP, "Lauf-FTP 300 W"),
            (RESTING_HR, "resting heart rate after a swim 52"),
            (RESTING_HR, "resting HR at altitude 52"),
            // The athlete's, but not today's value.
            (RIDE_FTP, "my FTP before the injury was 310 W"),
            (RIDE_FTP, "old FTP 310 W"),
            (RIDE_FTP, "target FTP 300 W"),
            (RIDE_FTP, "mon ancienne FTP était de 310 W"),
            (RIDE_FTP, "FTP estimated at 310 W"),
            // A range, a day or a remark beside the value.
            (RIDE_FTP, "FTP 280-290 W"),
            (RIDE_FTP, "FTP 285 W since June"),
            (RIDE_FTP, "FTP 285 W on 2026-09-30"),
            // A bound, a change or a doubt rather than the value.
            (RIDE_FTP, "FTP > 285 W"),
            (RIDE_FTP, "FTP ≥ 285 W"),
            (RIDE_FTP, "FTP +15 W"),
            (RIDE_FTP, "FTP -15 W"),
            (RIDE_FTP, "FTP? 285 W"),
            // No value, or another metric.
            (RIDE_FTP, "never tested my FTP"),
            (RIDE_FTP, "critical power 262 W"),
            (VO2MAX, "vVO2max 17 km/h"),
            (RIDE_MAX_HR, "FC maximale 188"),
            (RIDE_FTP, ""),
        ] {
            assert!(
                !states_only_anchor(&strings, name, Some(SportFamily::Ride), text),
                "bug: {text:?} would be lost as a repeat of the {}",
                name.code()
            );
        }
    }

    /// The bundle may hold only another sport's anchor of the metric, and then
    /// nothing else in it gives the value the athlete stated.
    #[test]
    fn a_value_naming_no_sport_repeats_only_the_anchor_of_the_sport_it_leaves_unsaid() {
        let strings = MessagingStringsRegistry::new();
        let in_sport = AnchorName::Sport;
        let (ride, run, swim) = (SportFamily::Ride, SportFamily::Run, SportFamily::Swim);
        let (ftp, pace, max_hr) = (
            SportAnchorName::Ftp,
            SportAnchorName::ThresholdSpeed,
            SportAnchorName::MaxHeartRate,
        );
        for (name, main_sport, text, repeats) in [
            (in_sport(ride, ftp), Some(run), "FTP 285 W", true),
            (in_sport(run, ftp), Some(run), "FTP 285 W", false),
            (in_sport(run, ftp), Some(run), "running FTP 285 W", true),
            (
                in_sport(run, pace),
                Some(swim),
                "threshold pace 4:15/km",
                true,
            ),
            (
                in_sport(swim, pace),
                Some(swim),
                "threshold pace 4:15/km",
                false,
            ),
            (
                in_sport(swim, pace),
                Some(run),
                "threshold pace 1:35/100m",
                true,
            ),
            (
                in_sport(run, pace),
                Some(run),
                "threshold pace 1:35/100m",
                false,
            ),
            (
                in_sport(swim, pace),
                Some(run),
                "swim threshold pace 1:35",
                true,
            ),
            (
                in_sport(swim, max_hr),
                Some(swim),
                "max heart rate 188",
                true,
            ),
            (
                in_sport(swim, max_hr),
                Some(ride),
                "max heart rate 188",
                false,
            ),
            (in_sport(swim, max_hr), None, "max heart rate 188", false),
        ] {
            assert_eq!(
                states_only_anchor(&strings, name, main_sport, text),
                repeats,
                "bug: {text:?} is read for the wrong sport against {name:?}, main sport {main_sport:?}"
            );
        }
    }
}
