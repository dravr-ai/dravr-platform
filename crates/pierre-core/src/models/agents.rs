// ABOUTME: Agent data types shared across crates for AI persona definitions
// ABOUTME: Includes agent structs, categories, visibility, and request/response types
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::field_update::FieldUpdate;
use crate::tokens::CHARS_PER_TOKEN;

/// Activity data requirements for agent startup context assembly
///
/// Specifies exactly what activity data an agent needs pre-fetched
/// before the first conversation turn, enabling deterministic data
/// retrieval instead of relying on LLM interpretation of natural language.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityDataRequirements {
    /// Number of activities to fetch
    pub count: u32,

    /// Lookback time frame (e.g., "16w", "90d", "3m")
    /// Parsed as: number + unit where unit is w(eeks), d(ays), m(onths)
    #[serde(default)]
    pub time_frame: Option<String>,

    /// Data detail level: "summary" (default) or "detailed"
    /// Detailed mode includes lap splits, GPS data — needed for interval analysis
    #[serde(default = "ActivityDataRequirements::default_mode")]
    pub mode: String,

    /// Analysis type for data sufficiency guidance.
    /// Values: `general_overview`, `weekly_summary`, `trend_analysis`,
    /// `race_preparation`, `recovery_assessment`
    #[serde(default = "ActivityDataRequirements::default_analysis_type")]
    pub analysis_type: String,
}

impl ActivityDataRequirements {
    /// Detail level an agent gets when its frontmatter omits `mode`.
    ///
    /// `pub` because the coachless default window in
    /// `pierre_chat_pipeline::stages::prefetch` builds a requirement struct
    /// directly rather than through serde, and must land on the same value a
    /// agent would — two spellings of "summary" is one too many.
    #[must_use]
    pub fn default_mode() -> String {
        "summary".to_owned()
    }

    /// Analysis type an agent gets when its frontmatter omits `analysis_type`.
    /// `pub` for the reason given on [`Self::default_mode`].
    #[must_use]
    pub fn default_analysis_type() -> String {
        "general_overview".to_owned()
    }

    /// Parse `time_frame` string into seconds from now
    ///
    /// Supports: "16w" (weeks), "90d" (days), "3m" (months, 30 days each)
    #[must_use]
    pub fn time_frame_seconds(&self) -> Option<i64> {
        let tf = self.time_frame.as_ref()?;
        let tf = tf.trim();
        if tf.len() < 2 {
            return None;
        }

        let (num_str, unit) = tf.split_at(tf.len() - 1);
        let num: i64 = num_str.parse().ok()?;

        let seconds_per_day: i64 = 86_400;
        match unit {
            "d" => Some(num * seconds_per_day),
            "w" => Some(num * 7 * seconds_per_day),
            "m" => Some(num * 30 * seconds_per_day),
            _ => None,
        }
    }
}

/// Structured data requirements for agent startup context assembly
///
/// Defines what data should be pre-fetched before the agent conversation starts,
/// separating deterministic data fetching from creative LLM analysis.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DataRequirements {
    /// Activity data to pre-fetch
    #[serde(default)]
    pub activities: Option<ActivityDataRequirements>,

    /// Whether to also fetch the athlete profile
    #[serde(default)]
    pub athlete_profile: bool,
}

/// Prerequisites required to use an agent
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentPrerequisites {
    /// Required OAuth providers (e.g., strava, garmin)
    #[serde(default)]
    pub providers: Vec<String>,

    /// Minimum number of activities required
    #[serde(default)]
    pub min_activities: u32,

    /// Required activity types (e.g., Run, Ride, Swim)
    #[serde(default)]
    pub activity_types: Vec<String>,
}

/// Agent visibility for access control
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentVisibility {
    /// Only visible to the owner
    #[default]
    Private,
    /// Visible to all users in the tenant
    Tenant,
    /// Visible across all tenants (admin only)
    Global,
}

/// Agent publish status for Store workflow
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PublishStatus {
    /// Not submitted for review (default)
    #[default]
    Draft,
    /// Submitted and waiting for admin approval
    PendingReview,
    /// Approved and visible in Store
    Published,
    /// Rejected by admin (reason provided)
    Rejected,
}

impl PublishStatus {
    /// Convert to database string representation
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::PendingReview => "pending_review",
            Self::Published => "published",
            Self::Rejected => "rejected",
        }
    }

    /// Parse from database string representation
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s {
            "pending_review" => Self::PendingReview,
            "published" => Self::Published,
            "rejected" => Self::Rejected,
            _ => Self::Draft,
        }
    }

    /// Check if agent is visible in the Store
    #[must_use]
    pub const fn is_published(&self) -> bool {
        matches!(self, Self::Published)
    }
}

impl AgentVisibility {
    /// Convert to database string representation
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Tenant => "tenant",
            Self::Global => "global",
        }
    }

    /// Parse from database string representation
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s {
            "tenant" => Self::Tenant,
            "global" => Self::Global,
            _ => Self::Private,
        }
    }
}

/// Agent category for organization
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentCategory {
    /// Training and workout focused agents
    Training,
    /// Nutrition and diet focused agents
    Nutrition,
    /// Recovery and rest focused agents
    Recovery,
    /// Recipe and meal planning focused agents
    Recipes,
    /// Mobility, stretching, and yoga focused agents
    Mobility,
    /// Analysis and insights focused agents
    Analysis,
    /// User-defined custom category
    #[default]
    Custom,
}

impl AgentCategory {
    /// Every category, in the order the Store and the tool schemas list them.
    pub const ALL: [Self; 7] = [
        Self::Training,
        Self::Nutrition,
        Self::Recovery,
        Self::Recipes,
        Self::Mobility,
        Self::Analysis,
        Self::Custom,
    ];

    /// Convert to database string representation
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Training => "training",
            Self::Nutrition => "nutrition",
            Self::Recovery => "recovery",
            Self::Recipes => "recipes",
            Self::Mobility => "mobility",
            Self::Analysis => "analysis",
            Self::Custom => "custom",
        }
    }

    /// Parse from database string representation (case-insensitive)
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "training" => Self::Training,
            "nutrition" => Self::Nutrition,
            "recovery" => Self::Recovery,
            "recipes" => Self::Recipes,
            "mobility" => Self::Mobility,
            "analysis" => Self::Analysis,
            _ => Self::Custom,
        }
    }

    /// Human-readable display name for UI
    #[must_use]
    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::Training => "Training",
            Self::Nutrition => "Nutrition",
            Self::Recovery => "Recovery",
            Self::Recipes => "Recipes",
            Self::Mobility => "Mobility",
            Self::Analysis => "Analysis",
            Self::Custom => "Custom",
        }
    }
}

/// A Agent is a custom AI persona with a system prompt
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    /// Unique identifier
    pub id: Uuid,
    /// User who created the agent (admin user for system agents)
    pub user_id: Uuid,
    /// Tenant for multi-tenancy isolation
    pub tenant_id: String,
    /// Display title for the agent
    pub title: String,
    /// Optional description explaining the agent's purpose
    pub description: Option<String>,
    /// System prompt that shapes AI responses
    pub system_prompt: String,
    /// Category for organization
    pub category: AgentCategory,
    /// Tags for filtering and search (stored as JSON array)
    pub tags: Vec<String>,
    /// Sample prompts for quick-start suggestions (stored as JSON array)
    #[serde(default)]
    pub sample_prompts: Vec<String>,
    /// Estimated token count of system prompt
    pub token_count: u32,
    /// Creation timestamp
    pub created_at: Timestamp,
    /// Last update timestamp
    pub updated_at: Timestamp,
    /// Whether this is a system agent (admin-created)
    #[serde(default)]
    pub is_system: bool,
    /// Visibility level for the agent
    #[serde(default)]
    pub visibility: AgentVisibility,
    /// Prerequisites required to use this agent (providers, activities, etc.)
    #[serde(default)]
    pub prerequisites: AgentPrerequisites,
    /// ID of the agent this was forked from (None for original agents).
    ///
    /// Persisted as TEXT in the database (matching the other agent id columns)
    /// and parsed into a `Uuid` on read; serializes as a string on the wire.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<Uuid>,
    /// Maximum tool call iterations for this agent (overrides global config)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tool_iterations: Option<i32>,
    /// LLM sampling temperature override for this agent. `None` means use the
    /// provider/server default. Expected range 0.0..=2.0; not clamped here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Query auto-sent on first message to provide analysis context
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_query: Option<String>,
    /// Structured data requirements for deterministic activity pre-fetching
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_requirements: Option<DataRequirements>,

    // -- Structured sections (populated for system agents and structured user agents) --
    /// Agent purpose/description extracted from ## Purpose section
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// Usage scenarios extracted from ## When to Use section (not counted in tokens)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when_to_use: Option<String>,
    /// Core AI instructions extracted from ## Instructions section
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Sample questions extracted from ## Example Inputs section
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example_inputs: Option<String>,
    /// Response style guidance extracted from ## Example Outputs section
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example_outputs: Option<String>,
    /// Success definition extracted from ## Success Criteria section
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success_criteria: Option<String>,
    /// Origin of this agent: "contremaitre" (git-managed), "seed" (seeded from files), "custom" (user/admin created)
    #[serde(default = "default_source")]
    pub source: String,
    /// Addressable catalogue handle — the `@handle` a user types to invite
    /// this agent into a conversation. Stored in the `agents.slug` column.
    ///
    /// A handle is owned by exactly one origin agent (a seeded agent or a
    /// agent approved into the Store); the partial unique index
    /// `idx_agents_handle` enforces that. A user's installed copy (a row
    /// with `forked_from` set) carries its origin's handle as a reference so
    /// the copy resolves by the same name. A personal agent that was never
    /// published has no handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

/// Validated form of an agent handle as it arrives from a caller (a path
/// segment, an `@mention`).
///
/// The alphabet is the one the seeded catalogue already uses for its
/// markdown file names: lowercase ASCII letters, digits, `-` and `_`, at
/// most [`AgentHandle::MAX_LEN`] characters, starting with a letter or digit.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AgentHandle(String);

impl AgentHandle {
    /// Longest handle accepted or derived.
    pub const MAX_LEN: usize = 40;

    /// Validate a caller-supplied handle.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::invalid_input`] when the input is empty, too long,
    /// starts with a separator, or contains a character outside the alphabet.
    pub fn parse(raw: &str) -> AppResult<Self> {
        let candidate = raw.strip_prefix('@').unwrap_or(raw);
        let starts_alnum = candidate
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        let alphabet_ok = candidate
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if candidate.is_empty() || candidate.len() > Self::MAX_LEN || !starts_alnum || !alphabet_ok
        {
            return Err(AppError::invalid_input(format!(
                "Invalid agent handle '{raw}': lowercase letters, digits, '-' or '_', \
                 starting with a letter or digit, at most {} characters",
                Self::MAX_LEN
            )));
        }
        Ok(Self(candidate.to_owned()))
    }

    /// Derive the base handle for an agent from its display title.
    ///
    /// Lowercases, folds every run of characters outside the alphabet into a
    /// single `-`, trims separators at both ends and truncates to
    /// [`Self::MAX_LEN`]. A title with no usable character derives to `agent`.
    /// The result is the first candidate; see [`Self::candidate`] for the
    /// numbered ones a collision falls through to.
    #[must_use]
    pub fn derive(title: &str) -> Self {
        let mut base = String::with_capacity(title.len());
        let mut pending_separator = false;
        for c in title.chars() {
            let lower = c.to_ascii_lowercase();
            if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
                if pending_separator && !base.is_empty() {
                    base.push('-');
                }
                pending_separator = false;
                base.push(lower);
            } else {
                pending_separator = true;
            }
        }
        base.truncate(Self::MAX_LEN);
        let trimmed = base.trim_end_matches('-');
        if trimmed.is_empty() {
            Self("coach".to_owned())
        } else {
            Self(trimmed.to_owned())
        }
    }

    /// The `attempt`-th candidate for this base handle: the base itself for
    /// attempt `0`, then `base-2`, `base-3`, … — shortened so the suffix
    /// still fits inside [`Self::MAX_LEN`].
    #[must_use]
    pub fn candidate(&self, attempt: u32) -> Self {
        if attempt == 0 {
            return self.clone();
        }
        let suffix = format!("-{}", attempt + 1);
        let keep = Self::MAX_LEN.saturating_sub(suffix.len());
        let mut base = self.0.clone();
        base.truncate(keep);
        let trimmed = base.trim_end_matches('-');
        Self(format!("{trimmed}{suffix}"))
    }

    /// The handle as stored and rendered (without the `@`).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AgentHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn default_source() -> String {
    "custom".to_owned()
}

/// Per-locale overlay for a [`Agent`]'s user-facing content.
///
/// The canonical English copy stays on the `agents` row (title / description
/// / purpose / instructions columns). An `AgentTranslation` row provides the
/// localized copy for a given BCP-47 short locale ("fr", "en", "es", "de",
/// "pt"). Fields are individually optional so translators can ship partial
/// rows without blocking on full content parity.
///
/// `source_sha` holds the first 16 hex chars of `sha256(en.md)` captured at
/// translation time. At read time the repository compares it to the current
/// English-source hash; a mismatch marks the translation stale and the caller
/// falls back to the canonical English fields on [`Agent`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTranslation {
    /// References `agents.id`. Cascade-deleted with the parent row.
    pub agent_id: String,
    /// BCP-47 short locale code the translation applies to (`fr`, `en`, `es`,
    /// `de`, `pt`). The canonical English lives on the `agents` row itself;
    /// an `agent_translations` row with `locale = "en"` is only used if someone
    /// wants to override the canonical without rewriting the agent file.
    pub locale: String,
    /// Localized display title; falls back to `agents.title` when `None`.
    pub title: Option<String>,
    /// Localized short description; falls back to `agents.description`.
    pub description: Option<String>,
    /// Localized purpose section; falls back to `agents.purpose`.
    pub purpose: Option<String>,
    /// Localized instruction block fed to the LLM. Falls back to
    /// `agents.instructions` when `None` or when `source_sha` is stale.
    pub instructions: Option<String>,
    /// First 16 hex chars of `sha256(en.md)` at translation time. `None`
    /// means the translation predates drift-tracking and is always treated as
    /// "stale" (reader falls back to English).
    pub source_sha: Option<String>,
    /// Translation row creation timestamp.
    pub created_at: Timestamp,
    /// Last-updated timestamp bumped on retranslation.
    pub updated_at: Timestamp,
}

impl AgentTranslation {
    /// Returns `true` when the translation is safe to surface to the user.
    ///
    /// A translation is fresh when its [`Self::source_sha`] matches the
    /// canonical English source hash passed in. A missing `source_sha` or any
    /// mismatch is treated as stale; the caller should fall back to the
    /// canonical English fields and log a warning.
    #[must_use]
    pub fn is_fresh(&self, canonical_sha: &str) -> bool {
        self.source_sha
            .as_deref()
            .is_some_and(|s| s == canonical_sha)
    }
}

/// Lightweight overlay of translatable [`Agent`] fields.
///
/// Built by the repository from an `agent_translations` row and applied onto
/// a canonical English `Agent` to produce the locale-aware view surfaced to
/// the user. Each field is independently optional — partial translations
/// keep their English siblings.
#[derive(Debug, Clone, Default)]
pub struct AgentFieldOverlay {
    /// Localized display title; when `Some`, replaces `Agent::title`.
    pub title: Option<String>,
    /// Localized short description; when `Some`, replaces `Agent::description`.
    pub description: Option<String>,
    /// Localized purpose section; when `Some`, replaces `Agent::purpose`.
    pub purpose: Option<String>,
    /// Localized instruction block; when `Some`, replaces `Agent::instructions`.
    pub instructions: Option<String>,
    /// Localized tag list; when `Some`, replaces `Agent::tags` whole.
    pub tags: Option<Vec<String>>,
    /// Localized sample prompts; when `Some` and non-empty, replaces
    /// `Agent::sample_prompts` whole. An empty list is a translation that
    /// carried no Example Inputs, which keeps the canonical ones.
    pub sample_prompts: Option<Vec<String>>,
}

impl AgentFieldOverlay {
    /// Overlay any `Some` fields onto `agent` in place. `None` fields leave
    /// the canonical English intact — partial translations are the norm, not
    /// the exception.
    pub fn apply(&self, agent: &mut Agent) {
        if let Some(title) = self.title.clone() {
            agent.title = title;
        }
        if self.description.is_some() {
            agent.description.clone_from(&self.description);
        }
        if self.purpose.is_some() {
            agent.purpose.clone_from(&self.purpose);
        }
        if let Some(tags) = self.tags.clone() {
            agent.tags = tags;
        }
        if self.instructions.is_some() {
            agent.instructions.clone_from(&self.instructions);
        }
        if let Some(samples) = self.sample_prompts.as_ref().filter(|s| !s.is_empty()) {
            agent.sample_prompts.clone_from(samples);
        }
    }
}

impl Agent {
    /// Tag marking an agent as a coach-facing builder persona.
    ///
    /// Agents carrying this tag (e.g. "Taper Builder", "Polarized Workout
    /// Builder") are authored for professional coaches to generate plans, not
    /// for athletes to chat with. They are surfaced only to users who coach
    /// others (`users.coaches_others`, the onboarding role answer); athletes
    /// never see or get recommended them.
    ///
    /// The tag keeps saying `coach` under ADR-026: the audience it names is
    /// the human professional, which is sense B, and only the persona an
    /// athlete talks to became an agent.
    pub const COACH_TOOL_TAG: &'static str = "coach-tool";

    /// Whether this agent is a coach-facing builder persona (see
    /// [`Self::COACH_TOOL_TAG`]).
    #[must_use]
    pub fn is_coach_facing(&self) -> bool {
        self.tags.iter().any(|tag| tag == Self::COACH_TOOL_TAG)
    }

    /// The editable content a version-history snapshot records.
    ///
    /// One shape for both sides of the history: the repository stores it as
    /// `agent_versions.content_snapshot`, and the diff route builds it from the
    /// live agent to compare a stored version against the current content.
    #[must_use]
    pub fn content_snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "title": self.title,
            "description": self.description,
            "system_prompt": self.system_prompt,
            "category": self.category.as_str(),
            "tags": self.tags,
            "sample_prompts": self.sample_prompts,
            "token_count": self.token_count,
            "visibility": self.visibility.as_str(),
            "prerequisites": self.prerequisites,
        })
    }

    /// Calculate section-aware token count when structured fields are available.
    ///
    /// Counted sections: `purpose`, `instructions`, `example_inputs`, `example_outputs`, `success_criteria`.
    /// Not counted: `when_to_use` (UI-only metadata).
    /// Falls back to `system_prompt` length when no structured sections are present.
    #[must_use]
    pub fn compute_token_count(&self) -> u32 {
        if self.instructions.is_some() || self.purpose.is_some() {
            let total_chars = self.purpose.as_ref().map_or(0, String::len)
                + self.instructions.as_ref().map_or(0, String::len)
                + self.example_inputs.as_ref().map_or(0, String::len)
                + self.example_outputs.as_ref().map_or(0, String::len)
                + self.success_criteria.as_ref().map_or(0, String::len);
            #[allow(clippy::cast_possible_truncation)]
            let count = (total_chars / CHARS_PER_TOKEN) as u32;
            count
        } else {
            #[allow(clippy::cast_possible_truncation)]
            let count = (self.system_prompt.len() / CHARS_PER_TOKEN) as u32;
            count
        }
    }
}

/// The first agent of `system` an athlete may be answered by.
///
/// `system` is the system-agent catalogue, newest first: skipping the
/// coach-facing agents keeps a newly seeded coach tool from becoming every
/// athlete's and every group's default.
#[must_use]
pub fn first_athlete_facing(system: &[Agent]) -> Option<&Agent> {
    system.iter().find(|agent| !agent.is_coach_facing())
}

/// Agent with computed context-dependent fields for list responses
///
/// Per-user preferences (`is_favorite`, `is_active`, `use_count`, `last_used_at`) are
/// sourced from the `agent_assignments` table, not the `agents` table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentListItem {
    /// The agent data
    #[serde(flatten)]
    pub agent: Agent,
    /// Whether this agent is on the current user's team (computed from
    /// query): an `agent_assignments` row with `is_member`, never a row that
    /// only counts usage
    pub is_assigned: bool,
    /// Whether this agent is marked as favorite by the current user
    pub is_favorite: bool,
    /// Whether this agent is currently active for the user
    pub is_active: bool,
    /// Number of times the current user has used this agent
    pub use_count: u32,
    /// Last time the current user used this agent
    pub last_used_at: Option<Timestamp>,
}

/// Request to create a new agent
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateAgentRequest {
    /// Display title for the agent
    pub title: String,
    /// Optional description explaining the agent's purpose
    pub description: Option<String>,
    /// System prompt that shapes AI responses.
    /// When `instructions` is provided, `system_prompt` is derived from it at the DB layer.
    pub system_prompt: String,
    /// Category for organization
    #[serde(default)]
    pub category: AgentCategory,
    /// Tags for filtering and search
    #[serde(default)]
    pub tags: Vec<String>,
    /// Sample prompts for quick-start suggestions
    #[serde(default)]
    pub sample_prompts: Vec<String>,
    /// Query auto-sent on first message to provide analysis context
    #[serde(default)]
    pub startup_query: Option<String>,
    /// Structured data requirements for deterministic activity pre-fetching
    #[serde(default)]
    pub data_requirements: Option<DataRequirements>,

    // -- Structured sections (optional, for marketplace-quality agents) --
    /// Agent purpose (from ## Purpose section)
    #[serde(default)]
    pub purpose: Option<String>,
    /// Usage scenarios (from ## When to Use section)
    #[serde(default)]
    pub when_to_use: Option<String>,
    /// Core AI instructions (from ## Instructions section).
    /// When provided, this overrides `system_prompt` for runtime use.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Sample questions (from ## Example Inputs section)
    #[serde(default)]
    pub example_inputs: Option<String>,
    /// Response style guidance (from ## Example Outputs section)
    #[serde(default)]
    pub example_outputs: Option<String>,
    /// Success definition (from ## Success Criteria section)
    #[serde(default)]
    pub success_criteria: Option<String>,

    /// Per-agent tool-loop iteration budget for a chat turn. `None` leaves the
    /// agent on the admin configuration value, then the platform default.
    /// Accepted range is
    /// `MIN_MAX_TOOL_ITERATIONS ..= MAX_MAX_TOOL_ITERATIONS` from
    /// [`crate::constants::tool_execution`].
    #[serde(default)]
    pub max_tool_iterations: Option<i32>,
}

/// Request to update an existing agent
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateAgentRequest {
    /// New display title (if provided)
    pub title: Option<String>,
    /// New description (if provided)
    pub description: Option<String>,
    /// New system prompt (if provided). When changed, also updates stored
    /// `instructions`.
    pub system_prompt: Option<String>,
    /// New category (if provided)
    pub category: Option<AgentCategory>,
    /// New tags (if provided)
    pub tags: Option<Vec<String>>,
    /// New sample prompts (if provided)
    pub sample_prompts: Option<Vec<String>>,
    /// New startup query (if provided, set to empty string to clear)
    pub startup_query: Option<String>,
    /// New data requirements (if provided)
    pub data_requirements: Option<DataRequirements>,

    // -- Structured sections (optional) --
    /// New `purpose` (if provided)
    pub purpose: Option<String>,
    /// New `when_to_use` (if provided)
    pub when_to_use: Option<String>,
    /// New `instructions` (if provided). When changed, also updates `system_prompt`.
    pub instructions: Option<String>,
    /// New `example_inputs` (if provided)
    pub example_inputs: Option<String>,
    /// New `example_outputs` (if provided)
    pub example_outputs: Option<String>,
    /// New `success_criteria` (if provided)
    pub success_criteria: Option<String>,

    /// New per-agent tool-loop iteration budget.
    /// [`FieldUpdate::Keep`] leaves the stored value untouched,
    /// `FieldUpdate::Set(None)` clears it so the agent inherits the admin
    /// configuration value again, and `FieldUpdate::Set(Some(v))` pins `v`.
    /// Accepted range is
    /// `MIN_MAX_TOOL_ITERATIONS ..= MAX_MAX_TOOL_ITERATIONS` from
    /// [`crate::constants::tool_execution`].
    #[serde(default, skip_serializing_if = "FieldUpdate::is_keep")]
    pub max_tool_iterations: FieldUpdate<i32>,
}

impl UpdateAgentRequest {
    /// The `(system_prompt, instructions)` an edit of `stored` leaves behind.
    ///
    /// The two are one text: `system_prompt` is what a turn runs on, and
    /// `instructions`, where an agent has them, are its copy in the structured
    /// sections. The one the request changes becomes both, `instructions`
    /// first when it changes both. A blank prompt is no change: an agent
    /// always keeps one to run on. A client may send back a text it only read,
    /// so one equal to the stored text is not a change; `instructions` are
    /// compared without their edge whitespace, which such a client may trim.
    #[must_use]
    pub fn prompt_after(&self, stored: &Agent) -> (String, Option<String>) {
        let kept = stored.instructions.as_deref().unwrap_or_default();
        if let Some(new) = self
            .instructions
            .as_ref()
            .filter(|new| !new.trim().is_empty() && new.trim() != kept.trim())
        {
            return (new.clone(), Some(new.clone()));
        }
        let prompt = self.new_system_prompt().unwrap_or(&stored.system_prompt);
        let instructions = match self.instructions.as_deref() {
            Some("") => Some(String::new()),
            _ if !kept.is_empty() && *prompt != stored.system_prompt => Some(prompt.clone()),
            _ => stored.instructions.clone(),
        };
        (prompt.clone(), instructions)
    }

    /// The `system_prompt` this request writes, `None` when absent or blank.
    #[must_use]
    pub fn new_system_prompt(&self) -> Option<&String> {
        self.system_prompt
            .as_ref()
            .filter(|prompt| !prompt.trim().is_empty())
    }
}

/// Filter options for listing agents
#[derive(Debug, Clone, Default)]
pub struct ListAgentsFilter {
    /// Filter by category
    pub category: Option<AgentCategory>,
    /// Filter to favorites only
    pub favorites_only: bool,
    /// Maximum number of results
    pub limit: Option<u32>,
    /// Offset for pagination
    pub offset: Option<u32>,
    /// Include system agents (default: true)
    pub include_system: bool,
    /// Include hidden agents (default: false)
    pub include_hidden: bool,
}

impl ListAgentsFilter {
    /// Create a filter with sensible defaults (include system agents, exclude hidden)
    #[must_use]
    pub fn with_defaults() -> Self {
        Self {
            include_system: true,
            include_hidden: false,
            ..Default::default()
        }
    }
}

/// One user's own state on an agent: their `agent_assignments` row, or its
/// defaults when they have none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentUserState {
    /// The agent is on the user's team (carnet#1096).
    pub is_member: bool,
    /// The user marked it a favourite.
    pub is_favorite: bool,
    /// How many times the user used it.
    pub use_count: u32,
    /// When the user last used it.
    pub last_used_at: Option<Timestamp>,
}

/// Agent assignment info
#[derive(Debug, Clone, serde::Serialize)]
pub struct AgentAssignment {
    /// User ID
    pub user_id: String,
    /// User email (for display)
    pub user_email: Option<String>,
    /// When assigned
    pub assigned_at: String,
    /// Who assigned
    pub assigned_by: Option<String>,
}

/// A store listing tracks the publishing state of an agent in the Store
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreListing {
    /// Unique identifier for the listing
    pub id: Uuid,
    /// Agent this listing belongs to
    pub agent_id: Uuid,
    /// Tenant for multi-tenancy isolation
    pub tenant_id: String,
    /// Publishing status for Store workflow
    #[serde(default)]
    pub publish_status: PublishStatus,
    /// When the agent was published to the store
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<Timestamp>,
    /// When the agent was submitted for review
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_submitted_at: Option<Timestamp>,
    /// When admin made the review decision
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_decision_at: Option<Timestamp>,
    /// Admin user who made the review decision
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_decision_by: Option<String>,
    /// Reason for rejection (if rejected)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejection_reason: Option<String>,
    /// Number of Store installs (denormalized for performance)
    #[serde(default)]
    pub install_count: u32,
    /// URL to agent icon/avatar for Store display
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// Author profile ID (for published agents)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    /// Creation timestamp
    pub created_at: Timestamp,
    /// Last update timestamp
    pub updated_at: Timestamp,
}

/// An agent combined with its store listing data (for store-related queries)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentWithListing {
    /// The agent data
    #[serde(flatten)]
    pub agent: Agent,
    /// The store listing data
    pub listing: StoreListing,
}

/// Store admin statistics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreAdminStats {
    /// Number of agents pending review
    pub pending_count: u32,
    /// Number of published agents
    pub published_count: u32,
    /// Number of rejected agents
    pub rejected_count: u32,
    /// Total installs across all published agents
    pub total_installs: u32,
    /// Rejection rate as percentage
    pub rejection_rate: f64,
}

/// Request to create a system agent
#[derive(Debug)]
pub struct CreateSystemAgentRequest {
    /// Display title
    pub title: String,
    /// Description
    pub description: Option<String>,
    /// System prompt
    pub system_prompt: String,
    /// Category
    pub category: AgentCategory,
    /// Tags
    pub tags: Vec<String>,
    /// Sample prompts for quick-start suggestions
    pub sample_prompts: Vec<String>,
    /// Visibility
    pub visibility: AgentVisibility,
}

/// A snapshot of an agent at a specific version
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentVersion {
    /// Unique identifier for this version
    pub id: String,
    /// Reference to the agent
    pub agent_id: String,
    /// Version number (incremented on each update)
    pub version: i32,
    /// Content hash at this version (SHA-256 of serialized content)
    pub content_hash: String,
    /// Full content snapshot as JSON
    pub content_snapshot: serde_json::Value,
    /// Summary of what changed in this version
    pub change_summary: Option<String>,
    /// When this version was created
    pub created_at: Timestamp,
    /// User who created this version
    pub created_by: Option<Uuid>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agent(id: &str, tags: &[&str]) -> Agent {
        serde_json::from_value(json!({
            "id": id,
            "user_id": "00000000-0000-0000-0000-000000000001",
            "tenant_id": "00000000-0000-0000-0000-000000000002",
            "title": "Agent",
            "description": null,
            "system_prompt": "Test.",
            "category": "training",
            "tags": tags,
            "token_count": 0,
            "created_at": "2026-10-03T00:00:00Z",
            "updated_at": "2026-10-03T00:00:00Z",
        }))
        .unwrap()
    }

    const COACH_TOOL: &str = "00000000-0000-0000-0000-00000000000a";
    const ENDURANCE: &str = "00000000-0000-0000-0000-00000000000b";
    const STRENGTH: &str = "00000000-0000-0000-0000-00000000000c";

    #[test]
    fn the_first_athlete_facing_agent_skips_newer_coach_tools() {
        let catalogue = [
            agent(COACH_TOOL, &[Agent::COACH_TOOL_TAG]),
            agent(ENDURANCE, &["endurance"]),
            agent(STRENGTH, &[]),
        ];
        assert_eq!(
            first_athlete_facing(&catalogue).map(|a| a.id.to_string()),
            Some(ENDURANCE.to_owned())
        );
    }

    /// What an edit of an agent holding `prompt` and `instructions` leaves.
    fn edited(
        prompt: &str,
        instructions: Option<&str>,
        request: serde_json::Value,
    ) -> (String, Option<String>) {
        let mut stored = agent(ENDURANCE, &[]);
        prompt.clone_into(&mut stored.system_prompt);
        stored.instructions = instructions.map(str::to_owned);
        serde_json::from_value::<UpdateAgentRequest>(request)
            .unwrap()
            .prompt_after(&stored)
    }

    fn both(text: &str) -> (String, Option<String>) {
        (text.to_owned(), Some(text.to_owned()))
    }

    #[test]
    fn the_text_an_edit_changes_becomes_the_prompt_and_the_instructions() {
        let old = Some("old");
        assert_eq!(
            edited("old", old, json!({"system_prompt": "new"})),
            both("new")
        );
        assert_eq!(
            edited("old", old, json!({"instructions": "new"})),
            both("new")
        );
        assert_eq!(
            edited(
                "old",
                old,
                json!({"system_prompt": "new", "instructions": "old"})
            ),
            both("new"),
            "instructions sent back unread overwrote the new prompt"
        );
        assert_eq!(
            edited(
                "old\n",
                Some("old\n"),
                json!({"system_prompt": "new", "instructions": "old"})
            ),
            both("new"),
            "instructions sent back trimmed overwrote the new prompt"
        );
        assert_eq!(
            edited(
                "old",
                old,
                json!({"system_prompt": "a", "instructions": "b"})
            ),
            both("b")
        );
    }

    #[test]
    fn an_edit_that_changes_neither_text_keeps_both() {
        let stored = ("live".to_owned(), Some("stale".to_owned()));
        assert_eq!(edited("live", Some("stale"), json!({"title": "T"})), stored);
        assert_eq!(
            edited(
                "live",
                Some("stale"),
                json!({"system_prompt": "live", "instructions": "stale"})
            ),
            stored
        );
    }

    #[test]
    fn a_blank_text_never_becomes_the_prompt() {
        for request in [json!({"instructions": "  "}), json!({"system_prompt": ""})] {
            assert_eq!(edited("old", Some("old"), request), both("old"));
        }
    }

    #[test]
    fn an_agent_without_instructions_gains_none_from_its_prompt() {
        let request = json!({"system_prompt": "new"});
        assert_eq!(edited("old", None, request), ("new".to_owned(), None));
        assert_eq!(
            edited("old", Some("old"), json!({"instructions": ""})),
            ("old".to_owned(), Some(String::new()))
        );
    }

    #[test]
    fn a_catalogue_of_coach_tools_has_no_athlete_facing_agent() {
        let catalogue = [agent(COACH_TOOL, &[Agent::COACH_TOOL_TAG])];
        assert!(first_athlete_facing(&catalogue).is_none());
        assert!(first_athlete_facing(&[]).is_none());
    }
}
