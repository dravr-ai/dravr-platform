// ABOUTME: The athlete's tap answer to the day's check-in — four canonical answers and the form behind « Je précise… »
// ABOUTME: Legs, energy and pain picked on the form, an optional note and pause; which answers alert the human coach (carnet#1855)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The check-in's tap answer (carnet#1855).
//!
//! One answer set, word for word on every surface: « Le plan me va » ·
//! « Fatigue : allège un peu » · « Douleur ou malade » · « Je précise… ».
//! The last opens a form: legs, energy and pain, each picked from three
//! values, a note for the human coach and a pause (illness, injury,
//! travel). Pain has no default: the form sends what the athlete picked.
//! Sleep is never asked — a provider measures it, and a surface shows it as
//! a fact beside the form.
//!
//! An answer is a typed field next to the day's free-text reply, stored once
//! per local day and editable for [`CHECK_IN_EDIT_WINDOW`]. « Douleur ou
//! malade », a strong pain and any pause tell the athlete's human coach at
//! once ([`CheckInAnswer::alerts_human_coach`]). There are no streaks.

use std::error::Error;
use std::fmt;

use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use serde::{Deserialize, Serialize};

/// How long after it was first given an answer can still be changed: the
/// card in the thread is editable this long, and only this long.
pub const CHECK_IN_EDIT_WINDOW: Elapsed = Elapsed::minutes(15);

/// The longest note for the human coach the form takes, in characters.
pub const CHECK_IN_NOTE_MAX_CHARS: usize = 500;

/// Declare one of the form's closed choices: its variants, their stored and
/// wire spelling, and the reading back of that spelling.
macro_rules! check_in_choice {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// Every value, in the order the form offers them.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The wire and stored spelling.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire),+
                }
            }

            /// Read the wire spelling back; anything else is `None`.
            #[must_use]
            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|choice| choice.as_str() == value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

check_in_choice! {
    /// The four canonical answers, in the order every surface shows them.
    CheckInAnswerKind {
        /// « Le plan me va ».
        PlanOk => "plan_ok",
        /// « Fatigue : allège un peu ».
        Fatigue => "fatigue",
        /// « Douleur ou malade ».
        PainOrIll => "pain_or_ill",
        /// « Je précise… »: the form.
        Detailed => "detailed",
    }
}

check_in_choice! {
    /// How the legs feel.
    Legs {
        /// Fraîches.
        Fresh => "fresh",
        /// Normales.
        Normal => "normal",
        /// Lourdes.
        Heavy => "heavy",
    }
}

check_in_choice! {
    /// How much energy the athlete has.
    Energy {
        /// Haute.
        High => "high",
        /// Normale.
        Normal => "normal",
        /// Basse.
        Low => "low",
    }
}

check_in_choice! {
    /// The pain the athlete reports.
    PainLevel {
        /// Aucune.
        None => "none",
        /// Légère.
        Light => "light",
        /// Forte: the human coach is told at once.
        Strong => "strong",
    }
}

check_in_choice! {
    /// Why the athlete pauses training: each tells the human coach at once.
    CheckInPause {
        /// Maladie.
        Illness => "illness",
        /// Blessure.
        Injury => "injury",
        /// Voyage.
        Travel => "travel",
    }
}

/// The form behind « Je précise… ». It asks nothing a provider measures:
/// a field it does not name, sleep among them, is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckInDetail {
    /// How the legs feel.
    pub legs: Legs,
    /// How much energy the athlete has.
    pub energy: Energy,
    /// The pain they report; the form preselects nothing, so it is always
    /// the athlete's own pick.
    pub pain: PainLevel,
    /// Their note for the human coach, trimmed; never empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The pause they start, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause: Option<CheckInPause>,
}

/// Why an answer is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckInAnswerError {
    /// « Je précise… » sent without its form.
    MissingDetail,
    /// A one-tap answer sent with a form.
    UnexpectedDetail,
    /// The note is longer than [`CHECK_IN_NOTE_MAX_CHARS`].
    NoteTooLong,
}

impl fmt::Display for CheckInAnswerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDetail => {
                f.write_str("the detailed answer needs its detail: legs, energy and pain")
            }
            Self::UnexpectedDetail => f.write_str("only the detailed answer carries a detail"),
            Self::NoteTooLong => write!(
                f,
                "the note is longer than {CHECK_IN_NOTE_MAX_CHARS} characters"
            ),
        }
    }
}

impl Error for CheckInAnswerError {}

/// An answer as the wire and the store carry it, before it is checked.
#[derive(Debug, Clone, Deserialize)]
struct UncheckedAnswer {
    answer: CheckInAnswerKind,
    #[serde(default)]
    detail: Option<CheckInDetail>,
}

/// One check-in answer: a canonical answer, and the form when it is
/// « Je précise… ».
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UncheckedAnswer")]
pub struct CheckInAnswer {
    answer: CheckInAnswerKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<CheckInDetail>,
}

impl TryFrom<UncheckedAnswer> for CheckInAnswer {
    type Error = CheckInAnswerError;

    fn try_from(unchecked: UncheckedAnswer) -> Result<Self, Self::Error> {
        Self::try_new(unchecked.answer, unchecked.detail)
    }
}

impl CheckInAnswer {
    /// The answer `kind`, with `detail` when it is the form. A note is
    /// trimmed, and a blank one is no note.
    ///
    /// # Errors
    ///
    /// [`CheckInAnswerError`] when the form is missing from « Je précise… »,
    /// sent with a one-tap answer, or its note is too long.
    pub fn try_new(
        kind: CheckInAnswerKind,
        detail: Option<CheckInDetail>,
    ) -> Result<Self, CheckInAnswerError> {
        let detail = match (kind, detail) {
            (CheckInAnswerKind::Detailed, None) => return Err(CheckInAnswerError::MissingDetail),
            (CheckInAnswerKind::Detailed, Some(mut detail)) => {
                detail.note = detail
                    .note
                    .map(|note| note.trim().to_owned())
                    .filter(|note| !note.is_empty());
                if detail
                    .note
                    .as_ref()
                    .is_some_and(|note| note.chars().count() > CHECK_IN_NOTE_MAX_CHARS)
                {
                    return Err(CheckInAnswerError::NoteTooLong);
                }
                Some(detail)
            }
            (_, Some(_)) => return Err(CheckInAnswerError::UnexpectedDetail),
            (_, None) => None,
        };
        Ok(Self {
            answer: kind,
            detail,
        })
    }

    /// The canonical answer picked.
    #[must_use]
    pub const fn kind(&self) -> CheckInAnswerKind {
        self.answer
    }

    /// The form, for « Je précise… ».
    #[must_use]
    pub const fn detail(&self) -> Option<&CheckInDetail> {
        self.detail.as_ref()
    }

    /// The pause the answer starts, if any.
    #[must_use]
    pub fn pause(&self) -> Option<CheckInPause> {
        self.detail.as_ref().and_then(|detail| detail.pause)
    }

    /// Whether the athlete said they are ill, in pain or away: « Douleur ou
    /// malade », or a pause for illness, injury or travel. The unusual-break
    /// routine says nothing about a break they explained this way.
    #[must_use]
    pub fn declares_pause(&self) -> bool {
        self.answer == CheckInAnswerKind::PainOrIll || self.pause().is_some()
    }

    /// Whether the answer tells the athlete's human coach at once:
    /// « Douleur ou malade », a strong pain, or any pause.
    #[must_use]
    pub fn alerts_human_coach(&self) -> bool {
        match self.answer {
            CheckInAnswerKind::PainOrIll => true,
            CheckInAnswerKind::Detailed => self
                .detail
                .as_ref()
                .is_some_and(|detail| detail.pain == PainLevel::Strong || detail.pause.is_some()),
            CheckInAnswerKind::PlanOk | CheckInAnswerKind::Fatigue => false,
        }
    }
}

/// The `type` discriminator of the card an answer posts into the thread —
/// see [`CheckInCard`].
pub const CHECK_IN_ANSWER_BLOCK_TYPE: &str = "check_in_answer";

/// The card an answer posts into the athlete's thread.
///
/// It is carried by the answer's `user` row inside
/// `chat_messages.content_blocks`. The row's text is the answer in the
/// athlete's words, for history and the model; this is what a client draws
/// the card from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckInCard {
    /// The stored answer the card shows.
    pub answer_id: String,
    /// The athlete's local day it answers.
    pub date: CivilDate,
    /// The answer.
    #[serde(flatten)]
    pub answer: CheckInAnswer,
    /// Until when the athlete can change it.
    pub editable_until: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detail(pain: PainLevel, pause: Option<CheckInPause>) -> CheckInDetail {
        CheckInDetail {
            legs: Legs::Normal,
            energy: Energy::Normal,
            pain,
            note: None,
            pause,
        }
    }

    #[test]
    fn illness_pain_and_every_pause_declare_a_pause_and_tiredness_does_not() {
        let one_tap = |kind| CheckInAnswer::try_new(kind, None).expect("a one-tap answer");
        assert!(
            one_tap(CheckInAnswerKind::PainOrIll).declares_pause(),
            "bug: « Douleur ou malade » is not read as a declared pause"
        );
        for pause in CheckInPause::ALL {
            let answer = CheckInAnswer::try_new(
                CheckInAnswerKind::Detailed,
                Some(detail(PainLevel::None, Some(*pause))),
            )
            .expect("a detailed answer");
            assert!(
                answer.declares_pause(),
                "bug: a pause for {pause} is not read as a declared pause"
            );
        }
        for quiet in [CheckInAnswerKind::PlanOk, CheckInAnswerKind::Fatigue] {
            assert!(
                !one_tap(quiet).declares_pause(),
                "bug: the answer {quiet} silences the unusual-break routine"
            );
        }
        let strong_pain = CheckInAnswer::try_new(
            CheckInAnswerKind::Detailed,
            Some(detail(PainLevel::Strong, None)),
        )
        .expect("a detailed answer");
        assert!(
            !strong_pain.declares_pause(),
            "bug: a pain level with no pause is read as a declared pause"
        );
    }

    #[test]
    fn only_the_detailed_answer_carries_a_form() {
        assert_eq!(
            CheckInAnswer::try_new(CheckInAnswerKind::Detailed, None),
            Err(CheckInAnswerError::MissingDetail),
            "bug: CheckInAnswer::try_new(CheckInAnswerKind::Detailed, None) read back wrong"
        );
        for kind in [
            CheckInAnswerKind::PlanOk,
            CheckInAnswerKind::Fatigue,
            CheckInAnswerKind::PainOrIll,
        ] {
            assert_eq!(
                CheckInAnswer::try_new(kind, Some(detail(PainLevel::None, None))),
                Err(CheckInAnswerError::UnexpectedDetail),
                "bug: CheckInAnswer::try_new(kind, Some(detail(PainLevel::None,... read back wrong"
            );
            assert!(
                CheckInAnswer::try_new(kind, None).is_ok(),
                "bug: CheckInAnswer::try_new(kind, None).is_ok() does not hold"
            );
        }
    }

    #[test]
    fn pain_or_illness_a_strong_pain_and_a_pause_alert_the_human_coach() {
        let alerts = |kind, form| {
            CheckInAnswer::try_new(kind, form)
                .map(|answer| answer.alerts_human_coach())
                .ok()
        };
        assert_eq!(
            alerts(CheckInAnswerKind::PlanOk, None),
            Some(false),
            "bug: alerts(CheckInAnswerKind::PlanOk, None) read back wrong"
        );
        assert_eq!(
            alerts(CheckInAnswerKind::Fatigue, None),
            Some(false),
            "bug: alerts(CheckInAnswerKind::Fatigue, None) read back wrong"
        );
        assert_eq!(
            alerts(CheckInAnswerKind::PainOrIll, None),
            Some(true),
            "bug: alerts(CheckInAnswerKind::PainOrIll, None) read back wrong"
        );
        let form = |pain, pause| Some(detail(pain, pause));
        assert_eq!(
            alerts(CheckInAnswerKind::Detailed, form(PainLevel::Light, None)),
            Some(false),
            "bug: alerts(CheckInAnswerKind::Detailed, form(PainLevel::Light... read back wrong"
        );
        assert_eq!(
            alerts(CheckInAnswerKind::Detailed, form(PainLevel::Strong, None)),
            Some(true),
            "bug: alerts(CheckInAnswerKind::Detailed, form(PainLevel::Stron... read back wrong"
        );
        for pause in CheckInPause::ALL {
            assert_eq!(
                alerts(
                    CheckInAnswerKind::Detailed,
                    form(PainLevel::None, Some(*pause))
                ),
                Some(true),
                "{pause} alerts"
            );
        }
    }

    #[test]
    fn a_note_is_trimmed_a_blank_one_dropped_and_a_long_one_refused() {
        let with_note = |note: &str| {
            let mut form = detail(PainLevel::None, None);
            form.note = Some(note.to_owned());
            CheckInAnswer::try_new(CheckInAnswerKind::Detailed, Some(form))
        };
        let trimmed = with_note("  sore calf  ").ok();
        assert_eq!(
            trimmed
                .as_ref()
                .and_then(|answer| answer.detail()?.note.clone()),
            Some("sore calf".to_owned()),
            "bug: trimmed .as_ref() .and_then(|answer| answer.detail()?.not... read back wrong"
        );
        let blank = with_note("   ").ok();
        assert_eq!(
            blank
                .as_ref()
                .and_then(|answer| answer.detail()?.note.clone()),
            None,
            "bug: blank .as_ref() .and_then(|answer| answer.detail()?.note.... read back wrong"
        );
        assert_eq!(
            with_note(&"é".repeat(CHECK_IN_NOTE_MAX_CHARS + 1)),
            Err(CheckInAnswerError::NoteTooLong),
            "bug: with_note(&'é'.repeat(CHECK_IN_NOTE_MAX_CHARS + 1)) read back wrong"
        );
        assert!(
            with_note(&"é".repeat(CHECK_IN_NOTE_MAX_CHARS)).is_ok(),
            "bug: with_note(&'é'.repeat(CHECK_IN_NOTE_MAX_CHARS)).is_ok() does not hold"
        );
    }

    #[test]
    fn the_wire_shape_reads_back_and_is_checked_on_the_way_in() {
        let wire = serde_json::json!({
            "answer": "detailed",
            "detail": { "legs": "heavy", "energy": "low", "pain": "strong", "pause": "injury" }
        });
        let answer: CheckInAnswer = serde_json::from_value(wire.clone()).expect("an answer");
        assert!(
            answer.alerts_human_coach(),
            "bug: answer.alerts_human_coach() does not hold"
        );
        assert_eq!(
            serde_json::to_value(&answer).ok(),
            Some(wire),
            "bug: serde_json::to_value(&answer).ok() read back wrong"
        );
        assert_eq!(
            serde_json::to_value(
                CheckInAnswer::try_new(CheckInAnswerKind::PlanOk, None).expect("an answer")
            )
            .ok(),
            Some(serde_json::json!({ "answer": "plan_ok" })),
            "bug: serde_json::to_value( CheckInAnswer::try_new(CheckInAnswe... read back wrong"
        );
        for refused in [
            serde_json::json!({ "answer": "detailed" }),
            serde_json::json!({ "answer": "great" }),
            serde_json::json!({ "answer": "plan_ok", "detail": { "legs": "fresh", "energy": "high", "pain": "none" } }),
            // Pain has no default: the form always sends the athlete's pick.
            serde_json::json!({ "answer": "detailed", "detail": { "legs": "fresh", "energy": "high" } }),
            // Sleep is measured, never asked.
            serde_json::json!({ "answer": "detailed", "detail": { "legs": "fresh", "energy": "high", "pain": "none", "sleep": "bad" } }),
        ] {
            assert!(
                serde_json::from_value::<CheckInAnswer>(refused.clone()).is_err(),
                "{refused} is refused"
            );
        }
    }

    #[test]
    fn every_choice_reads_back_its_own_spelling_only() {
        for kind in CheckInAnswerKind::ALL {
            assert_eq!(
                CheckInAnswerKind::parse(kind.as_str()),
                Some(*kind),
                "bug: CheckInAnswerKind::parse(kind.as_str()) read back wrong"
            );
        }
        for pause in CheckInPause::ALL {
            assert_eq!(
                CheckInPause::parse(pause.as_str()),
                Some(*pause),
                "bug: CheckInPause::parse(pause.as_str()) read back wrong"
            );
        }
        assert_eq!(
            Legs::parse("Heavy"),
            None,
            "bug: Legs::parse('Heavy') read back wrong"
        );
        assert_eq!(
            PainLevel::parse(""),
            None,
            "bug: PainLevel::parse('') read back wrong"
        );
    }
}
