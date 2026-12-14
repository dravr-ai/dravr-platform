// ABOUTME: The words of one envelope finding and of the anchor a session's targets sit on, from the fixed messaging.envelope.* sentences
// ABOUTME: One renderer for the envelope notice under a reply and the coach's family editor, so both say a finding the same way

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Envelope sentences (carnet#1495, carnet#1515).
//!
//! The chat pipeline's envelope notice writes each finding of the warn-only
//! envelope check, and the anchor a session's targets sit on, from the
//! dravr-contremaitre `messaging.envelope.*` strings. The coach's "build from
//! family" editor shows the same findings live, before the session is saved;
//! both read their sentences here, so the editor's line and the notice the
//! save would have earned are the same words. A low-confidence anchor is
//! never shown as one precise number, save a threshold the athlete stated as
//! their own on the profile row, and an estimate never as a measurement,
//! whatever its confidence. No sentence frames load as risk.

use pierre_contremaitre::anchor_strings::{self, AnchorReader, NamedAnchor};
use pierre_contremaitre::messaging_strings::{
    envelope_finding_key, envelope_param_key, filled, MessagingStringsRegistry,
};
use pierre_core::models::periodization::{EnvelopeFinding, FindingCode, SportFamily};
use pierre_core::models::{TargetAnchor, UnitSystem};
use pierre_services::notification_text;
use tracing::warn;

/// The preset parameters a stated value can leave the range of, each with its
/// own sentence; any other key reads through the generic one.
const PARAM_KEYS: [&str; 6] = [
    "sets",
    "reps",
    "work_seconds",
    "rest_seconds",
    "set_rest_seconds",
    "duration_minutes",
];

/// The stated preset value a finding is about: its key when the finding is a
/// value outside its preset's range, `None` for every other finding.
#[must_use]
pub fn stated_param(finding: &EnvelopeFinding) -> Option<&'static str> {
    match (finding.code, finding.key.as_deref()) {
        (FindingCode::ParamOutOfRange, Some(param)) => {
            PARAM_KEYS.iter().copied().find(|known| *known == param)
        }
        _ => None,
    }
}

/// The sentence for one finding, its numbers filled; `None` when its string
/// is missing or a slot it names has no number.
#[must_use]
pub fn finding_sentence(
    strings: &MessagingStringsRegistry,
    locale: &str,
    finding: &EnvelopeFinding,
) -> Option<String> {
    let key = stated_param(finding).map_or_else(
        || envelope_finding_key(finding.code.as_str()),
        envelope_param_key,
    );
    let ratio = matches!(finding.code, FindingCode::RatioCeiling);
    // A missing number leaves its slot as written, so `filled` withholds the
    // sentence instead of showing it with an empty gap.
    let number = |value: Option<f32>, slot: usize| {
        value.map_or_else(
            || format!("{{{slot}}}"),
            |v| {
                if ratio {
                    notification_text::decimal(f64::from(v), locale)
                } else {
                    format!("{:.0}", v.round())
                }
            },
        )
    };
    let rendered = filled(strings.render(
        &key,
        locale,
        &[&number(finding.measured, 0), &number(finding.bound, 1)],
    ));
    if rendered.is_none() {
        warn!(
            code = finding.code.as_str(),
            locale, "envelope sentence: a finding has no string or no number for its slot"
        );
    }
    rendered
}

/// The sentence naming the anchor a session's targets sit on.
///
/// It is the one every anchor is worded with,
/// [`anchor_strings::anchor_sentence`]: its label, its value (a range or an
/// estimate at low confidence, an estimate at any confidence unless measured
/// or stated by the athlete on the profile row, a speed as pace in `units`),
/// and who set it, named for `reader`.
#[must_use]
pub fn anchor_sentence(
    strings: &MessagingStringsRegistry,
    locale: &str,
    reader: AnchorReader,
    units: UnitSystem,
    anchor: &TargetAnchor,
) -> Option<String> {
    anchor_strings::anchor_sentence(
        strings,
        locale,
        reader,
        units,
        NamedAnchor {
            // An anchor stored before it named its sport: a speed reads as
            // run pace, the sport the profile row's speeds belong to.
            sport: anchor.sport.unwrap_or(SportFamily::Run),
            name: anchor.anchor,
            point: &anchor.value,
            kind: anchor.kind,
        },
    )
}
