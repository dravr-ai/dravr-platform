// ABOUTME: Which of the athlete's workouts the agent reacts to when one syncs — every activity, key sessions only, or off
// ABOUTME: Key sessions until the athlete chooses otherwise in Settings (carnet#2022)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Reaction choice (carnet#2022).
//!
//! When a live sync lands a workout, the agent may write the athlete a short
//! reaction to it. The athlete chooses which workouts get one: every
//! activity, key sessions only (long, hard, a race, or far off their plan),
//! or none. An athlete who never chose reads [`ReactionChoice::Key`].
//!
//! Stored per user (`user_reaction_preferences`), so every surface and the
//! routine engine read the same answer whichever device it was made on.

use serde::{Deserialize, Serialize};

/// Which of the athlete's workouts the agent reacts to when one syncs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactionChoice {
    /// Every activity that syncs.
    Every,
    /// Key sessions only: long, hard, a race, or far off the plan. Every
    /// athlete's default.
    #[default]
    Key,
    /// None: the athlete starts the conversation about a workout.
    Off,
}

impl ReactionChoice {
    /// Every choice, in the order it is offered.
    pub const ALL: [Self; 3] = [Self::Every, Self::Key, Self::Off];

    /// The wire and stored spelling: `every`, `key` or `off`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Every => "every",
            Self::Key => "key",
            Self::Off => "off",
        }
    }

    /// Read the wire spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|choice| choice.as_str() == value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_spellings_round_trip() {
        for choice in ReactionChoice::ALL {
            assert_eq!(
                ReactionChoice::parse(choice.as_str()),
                Some(choice),
                "bug: {} does not read back as itself",
                choice.as_str()
            );
        }
        for other in ["all", "Key", ""] {
            assert_eq!(
                ReactionChoice::parse(other),
                None,
                "bug: {other:?} was read as a choice"
            );
        }
    }

    #[test]
    fn serde_spells_as_the_wire_does() {
        for choice in ReactionChoice::ALL {
            let json = serde_json::to_string(&choice).ok();
            assert_eq!(
                json,
                Some(format!("\"{}\"", choice.as_str())),
                "bug: serde and as_str spell {} differently",
                choice.as_str()
            );
        }
    }
}
