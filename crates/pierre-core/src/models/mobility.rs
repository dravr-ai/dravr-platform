// ABOUTME: Mobility domain types for stretching exercises and yoga poses
// ABOUTME: Data models for recovery training recommendations and their list filters
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use serde::{Deserialize, Serialize};

// ============================================================================
// Stretching Exercise Types
// ============================================================================

/// Category of stretching exercise
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StretchingCategory {
    /// Held positions for flexibility improvement
    #[default]
    Static,
    /// Movement-based stretches for warmup
    Dynamic,
    /// Proprioceptive neuromuscular facilitation
    Pnf,
    /// Bouncing or momentum-based stretches
    Ballistic,
}

impl StretchingCategory {
    /// Convert to database string representation
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Dynamic => "dynamic",
            Self::Pnf => "pnf",
            Self::Ballistic => "ballistic",
        }
    }

    /// Parse from database string representation
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "dynamic" => Self::Dynamic,
            "pnf" => Self::Pnf,
            "ballistic" => Self::Ballistic,
            // Default to Static for unrecognized values
            _ => Self::Static,
        }
    }
}

/// Difficulty level for exercises and poses, ordered easiest first so a
/// maximum difficulty is a plain `<=` comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DifficultyLevel {
    /// Suitable for beginners with no prior experience
    #[default]
    Beginner,
    /// Requires some practice and flexibility
    Intermediate,
    /// For experienced practitioners
    Advanced,
}

impl DifficultyLevel {
    /// Convert to database string representation
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Beginner => "beginner",
            Self::Intermediate => "intermediate",
            Self::Advanced => "advanced",
        }
    }

    /// Parse from database string representation
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "intermediate" => Self::Intermediate,
            "advanced" => Self::Advanced,
            // Default to Beginner for unrecognized values
            _ => Self::Beginner,
        }
    }
}

/// A stretching exercise for recovery and flexibility
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StretchingExercise {
    /// Unique identifier
    pub id: String,
    /// Exercise name
    pub name: String,
    /// Detailed description
    pub description: String,
    /// Category of stretch
    pub category: StretchingCategory,
    /// Difficulty level
    pub difficulty: DifficultyLevel,
    /// Primary muscles targeted
    pub primary_muscles: Vec<String>,
    /// Secondary muscles involved
    pub secondary_muscles: Vec<String>,
    /// Hold duration in seconds
    pub duration_seconds: u32,
    /// Number of repetitions (for dynamic stretches)
    pub repetitions: Option<u32>,
    /// Number of sets
    pub sets: u32,
    /// Activity types this stretch is recommended for
    pub recommended_for_activities: Vec<String>,
    /// Conditions where this stretch should be avoided
    pub contraindications: Vec<String>,
    /// Step-by-step instructions
    pub instructions: Vec<String>,
    /// Form cues and tips
    pub cues: Vec<String>,
    /// Optional image URL
    pub image_url: Option<String>,
    /// Optional video URL
    pub video_url: Option<String>,
    /// Creation timestamp
    pub created_at: Timestamp,
    /// Last update timestamp
    pub updated_at: Timestamp,
}

// ============================================================================
// Muscle groups
// ============================================================================

/// The catalogue muscles each body area covers.
///
/// Catalogue rows name specific muscles (`hip_flexors`, `lower_back`) while
/// an athlete asks by area ("tight hips", "stiff back"), so an area named in a
/// muscle filter stands for every muscle listed here. The IT band is a band
/// of connective tissue that does not lengthen or release, so asking for it
/// finds the muscles beside it that rolling and stretching do reach: the outer
/// quadriceps and the hip muscles.
const BODY_AREAS: &[(&str, &[&str])] = &[
    (
        "it_band",
        &["vastus_lateralis", "tensor_fasciae_latae", "glutes"],
    ),
    (
        "hips",
        &[
            "hips",
            "hip_flexors",
            "psoas",
            "hip_abductors",
            "hip_adductors",
            "groin",
            "hip_rotators",
            "piriformis",
            "glutes",
            "tensor_fasciae_latae",
        ],
    ),
    (
        "back",
        &[
            "back",
            "lower_back",
            "upper_back",
            "spine",
            "thoracic_spine",
            "lats",
        ],
    ),
    ("shoulders", &["shoulders", "anterior_deltoids"]),
];

/// How many names one muscle-group filter reads. The value is the caller's and
/// each name becomes a clause of the catalogue query, so the list is bounded.
const MAX_GROUP_NAMES: usize = 16;

/// The catalogue muscle names a muscle-group filter matches.
///
/// A body area (`hips`, `back`, `shoulders`) expands to every muscle it
/// covers; any other value is a muscle as the catalogue spells it
/// (`hamstrings`, `calves`) and matches itself. A value may name several
/// ("hips and hamstrings", "hips, calves") and matches any of them, up to
/// the first 16 names. Matching ignores case, and a space reads as the
/// catalogue's underscore. The answer is never empty: a value naming nothing
/// comes back as the empty name, which no catalogue row carries.
#[must_use]
pub fn muscles_in_group(group: &str) -> Vec<String> {
    let listed = group.to_lowercase().replace(" and ", ",");
    let names = listed
        .split([',', ';', '/', '&', '+'])
        .map(|name| name.split_whitespace().collect::<Vec<_>>().join("_"))
        .filter(|name| !name.is_empty())
        .take(MAX_GROUP_NAMES);
    let mut matched: Vec<String> = Vec::new();
    for name in names {
        let muscles = BODY_AREAS
            .iter()
            .find(|(area, _)| *area == name)
            .map_or_else(
                || vec![name.clone()],
                |(_, muscles)| muscles.iter().map(|m| (*m).to_owned()).collect(),
            );
        for muscle in muscles {
            if !matched.contains(&muscle) {
                matched.push(muscle);
            }
        }
    }
    if matched.is_empty() {
        // Never the separators themselves: `","` sits between any two elements
        // of the JSON-array text the catalogue query searches.
        matched.push(String::new());
    }
    matched
}

/// Filter options for listing stretching exercises
#[derive(Debug, Clone, Default)]
pub struct ListStretchingFilter {
    /// Filter by category
    pub category: Option<StretchingCategory>,
    /// Filter by difficulty
    pub difficulty: Option<DifficultyLevel>,
    /// Filter by muscle group: a catalogue muscle, or a body area that
    /// [`muscles_in_group`] expands
    pub muscle_group: Option<String>,
    /// Filter by activity type
    pub activity_type: Option<String>,
    /// Maximum number of results
    pub limit: Option<u32>,
    /// Offset for pagination
    pub offset: Option<u32>,
}

// ============================================================================
// Yoga Pose Types
// ============================================================================

/// Category of yoga pose
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum YogaCategory {
    /// Standing poses for strength and grounding
    #[default]
    Standing,
    /// Seated poses for hip opening and forward folds
    Seated,
    /// Lying face-up for relaxation and stretching
    Supine,
    /// Lying face-down for backbends
    Prone,
    /// Head below heart for circulation
    Inversion,
    /// Single-leg or arm balance poses
    Balance,
    /// Spinal rotation poses
    Twist,
}

impl YogaCategory {
    /// Convert to database string representation
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Standing => "standing",
            Self::Seated => "seated",
            Self::Supine => "supine",
            Self::Prone => "prone",
            Self::Inversion => "inversion",
            Self::Balance => "balance",
            Self::Twist => "twist",
        }
    }

    /// Parse from database string representation
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "seated" => Self::Seated,
            "supine" => Self::Supine,
            "prone" => Self::Prone,
            "inversion" => Self::Inversion,
            "balance" => Self::Balance,
            "twist" => Self::Twist,
            // Default to Standing for unrecognized values
            _ => Self::Standing,
        }
    }
}

/// Type of yoga pose focus
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum YogaPoseType {
    /// Primary focus on flexibility and stretching
    #[default]
    Stretch,
    /// Primary focus on building strength
    Strength,
    /// Primary focus on balance and stability
    Balance,
    /// Primary focus on calming and restoration
    Relaxation,
    /// Primary focus on breath control
    Breathing,
}

impl YogaPoseType {
    /// Convert to database string representation
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Stretch => "stretch",
            Self::Strength => "strength",
            Self::Balance => "balance",
            Self::Relaxation => "relaxation",
            Self::Breathing => "breathing",
        }
    }

    /// Parse from database string representation
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "strength" => Self::Strength,
            "balance" => Self::Balance,
            "relaxation" => Self::Relaxation,
            "breathing" => Self::Breathing,
            // Default to Stretch for unrecognized values
            _ => Self::Stretch,
        }
    }
}

/// A yoga pose for recovery and flexibility
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct YogaPose {
    /// Unique identifier
    pub id: String,
    /// English name of the pose
    pub english_name: String,
    /// Sanskrit name (optional)
    pub sanskrit_name: Option<String>,
    /// Detailed description
    pub description: String,
    /// Benefits of the pose
    pub benefits: Vec<String>,
    /// Category of pose
    pub category: YogaCategory,
    /// Difficulty level
    pub difficulty: DifficultyLevel,
    /// Type of pose focus
    pub pose_type: YogaPoseType,
    /// Primary muscles targeted
    pub primary_muscles: Vec<String>,
    /// Secondary muscles involved
    pub secondary_muscles: Vec<String>,
    /// Chakras associated (optional)
    pub chakras: Vec<String>,
    /// Hold duration in seconds
    pub hold_duration_seconds: u32,
    /// Breath guidance instructions
    pub breath_guidance: Option<String>,
    /// Activity types this pose is recommended for
    pub recommended_for_activities: Vec<String>,
    /// Recovery contexts (`post_cardio`, `rest_day`, morning)
    pub recommended_for_recovery: Vec<String>,
    /// Conditions where this pose should be avoided
    pub contraindications: Vec<String>,
    /// Step-by-step instructions
    pub instructions: Vec<String>,
    /// Easier variations
    pub modifications: Vec<String>,
    /// Harder variations
    pub progressions: Vec<String>,
    /// Alignment cues
    pub cues: Vec<String>,
    /// Poses that should precede this one
    pub warmup_poses: Vec<String>,
    /// Poses that should follow this one
    pub followup_poses: Vec<String>,
    /// Optional image URL
    pub image_url: Option<String>,
    /// Optional video URL
    pub video_url: Option<String>,
    /// Creation timestamp
    pub created_at: Timestamp,
    /// Last update timestamp
    pub updated_at: Timestamp,
}

/// Filter options for listing yoga poses
#[derive(Debug, Clone, Default)]
pub struct ListYogaFilter {
    /// Filter by category
    pub category: Option<YogaCategory>,
    /// Filter by difficulty
    pub difficulty: Option<DifficultyLevel>,
    /// Filter by pose type
    pub pose_type: Option<YogaPoseType>,
    /// Filter by muscle group: a catalogue muscle, or a body area that
    /// [`muscles_in_group`] expands
    pub muscle_group: Option<String>,
    /// Filter by activity type
    pub activity_type: Option<String>,
    /// Filter by recovery context
    pub recovery_context: Option<String>,
    /// Maximum number of results
    pub limit: Option<u32>,
    /// Offset for pagination
    pub offset: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::{muscles_in_group, MAX_GROUP_NAMES};

    #[test]
    fn a_group_naming_several_areas_matches_each_of_them() {
        let hips = muscles_in_group("hips");
        assert!(hips.len() > 1, "{hips:?}");

        let mut both = hips.clone();
        both.push("hamstrings".to_owned());
        for group in [
            "hips and hamstrings",
            "Hips, Hamstrings",
            "hips, and hamstrings",
            "hips/hamstrings",
            "hips & hamstrings",
        ] {
            assert_eq!(muscles_in_group(group), both, "{group}");
        }
        assert_eq!(muscles_in_group("hips, glutes"), hips, "no muscle twice");
    }

    #[test]
    fn a_space_reads_as_the_catalogue_underscore() {
        assert_eq!(
            muscles_in_group("Lower Back"),
            ["lower_back"],
            "bug: a muscle written with a space is not the catalogue's spelling"
        );
        assert_eq!(
            muscles_in_group("it band"),
            muscles_in_group("it_band"),
            "bug: a body area written with a space does not expand"
        );
    }

    #[test]
    fn a_long_list_of_names_is_bounded() {
        let names: Vec<String> = (0..MAX_GROUP_NAMES * 4).map(|n| format!("m{n}")).collect();
        assert_eq!(
            muscles_in_group(&names.join(",")),
            names[..MAX_GROUP_NAMES],
            "only the first names filter"
        );
    }

    #[test]
    fn a_value_naming_nothing_still_filters() {
        for group in ["", " ", ",", " , & "] {
            assert_eq!(muscles_in_group(group), [""], "{group:?}");
        }
    }
}
