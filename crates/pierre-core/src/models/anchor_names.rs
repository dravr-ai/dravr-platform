// ABOUTME: The names of the athlete's anchors a sentence words: a sport family's, or one of their own no sport holds
// ABOUTME: Resting heart rate, VO2max, W′ and D′ beside each family's anchors, each with its label code and unit
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Anchor names (carnet#2094).
//!
//! A sport family's anchors are cageux's ([`SportAnchorName`]); the athlete's
//! own — the resting heart rate, `VO2max`, W′ and D′ — belong to no sport
//! ([`AthleteAnchorName`]). [`AnchorName`] names either, so the one anchor
//! sentence (`pierre_contremaitre::anchor_strings::anchor_sentence`) words
//! both with the same label, value and source.

use dravr_cageux::periodization::SportFamily;

use super::sport_anchors::{AnchorUnit, SportAnchorName};

/// One of the athlete's own anchors, which no sport family holds: the resting
/// heart rate, `VO2max`, and the finite work and distance capacities beside
/// critical power and speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AthleteAnchorName {
    /// Resting heart rate, bpm.
    RestingHeartRate,
    /// `VO2max`, ml/kg/min.
    Vo2max,
    /// W′, the work capacity above critical power, joules.
    WPrime,
    /// D′, the distance capacity above critical speed, metres.
    DPrime,
}

impl AthleteAnchorName {
    /// Every one, in the order a reader lists them.
    pub const ALL: [Self; 4] = [
        Self::RestingHeartRate,
        Self::Vo2max,
        Self::WPrime,
        Self::DPrime,
    ];

    /// Its code, as its label's catalogue key names it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RestingHeartRate => "resting_heart_rate",
            Self::Vo2max => "vo2max",
            Self::WPrime => "w_prime",
            Self::DPrime => "d_prime",
        }
    }

    /// The unit it is in.
    #[must_use]
    pub const fn unit(self) -> AnchorUnit {
        match self {
            Self::RestingHeartRate => AnchorUnit::BeatsPerMinute,
            Self::Vo2max => AnchorUnit::MillilitresPerKgMin,
            Self::WPrime => AnchorUnit::Joules,
            Self::DPrime => AnchorUnit::Metres,
        }
    }
}

/// Which anchor a sentence names: one of a sport family's, or one of the
/// athlete's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorName {
    /// One sport family's anchor, in that family.
    Sport(SportFamily, SportAnchorName),
    /// One of the athlete's own, which no sport holds.
    Athlete(AthleteAnchorName),
}

impl AnchorName {
    /// Its code, as its label's catalogue key names it.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Sport(_, name) => name.as_str(),
            Self::Athlete(name) => name.as_str(),
        }
    }

    /// The unit it is in.
    #[must_use]
    pub const fn unit(self) -> AnchorUnit {
        match self {
            Self::Sport(_, name) => name.unit(),
            Self::Athlete(name) => name.unit(),
        }
    }

    /// The sport family it belongs to; `None` for one of the athlete's own.
    #[must_use]
    pub const fn sport(self) -> Option<SportFamily> {
        match self {
            Self::Sport(sport, _) => Some(sport),
            Self::Athlete(_) => None,
        }
    }
}
