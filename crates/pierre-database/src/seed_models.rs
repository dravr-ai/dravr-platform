// ABOUTME: Data transfer types for seeder binaries that populate reference and demo data
// ABOUTME: Used by SeederRepository trait implementations for SQLite and PostgreSQL
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Seed-specific data types used by the [`SeederRepository`](crate::repositories::SeederRepository) trait.
//!
//! These types carry owned data from seeder binaries into database-backend-specific
//! implementations, avoiding lifetime complexity across async boundaries.

use dravr_tronc::dates::Timestamp;
use std::fmt;
use uuid::Uuid;

use pierre_core::models::{TenantId, UsageAttribution};
use pierre_core::permissions::UserRole;

// ================================
// LLM Usage Seeder
// ================================

/// LLM usage record for seeding analytics dashboards
#[derive(Debug)]
pub struct SeedLlmUsageRecord {
    /// Unique record ID
    pub id: Uuid,
    /// Tenant that owns this usage
    pub tenant_id: Uuid,
    /// User who triggered the call
    pub user_id: Uuid,
    /// Associated conversation (if from chat)
    pub conversation_id: Option<String>,
    /// LLM provider name (e.g., "gemini", "groq")
    pub provider: String,
    /// Model identifier (e.g., "gemini-2.5-flash-preview")
    pub model: String,
    /// Tokens in the prompt
    pub prompt_tokens: i64,
    /// Tokens in the completion
    pub completion_tokens: i64,
    /// Total tokens (prompt + completion)
    pub total_tokens: i64,
    /// Call type (e.g., "chat", "insight", "`mcp_tool`")
    pub call_type: String,
    /// Number of tool calls made
    pub tool_calls_count: i64,
    /// Execution time in milliseconds
    pub execution_time_ms: i64,
    /// When the call was made
    pub created_at: Timestamp,
    /// Who the seeded call is charged to and why: every seeded row carries a
    /// bucket, as every live row does (carnet#2025).
    pub attribution: UsageAttribution,
}

// ================================
// Synthetic Activities Seeder
// ================================

/// Synthetic activity record for testing without OAuth providers
#[derive(Debug)]
pub struct SeedSyntheticActivity {
    /// Unique activity ID
    pub id: Uuid,
    /// User who "did" the activity
    pub user_id: Uuid,
    /// Tenant scope
    pub tenant_id: Uuid,
    /// Activity name (e.g., "Morning Run #42")
    pub name: String,
    /// Sport type (e.g., "run", "ride", "`nordic_ski`")
    pub sport_type: String,
    /// When the activity started
    pub start_date: Timestamp,
    /// Duration in seconds
    pub duration_seconds: i64,
    /// Distance in meters (None for non-distance activities)
    pub distance_meters: Option<f64>,
    /// Elevation gain in meters
    pub elevation_gain: Option<f64>,
    /// Average heart rate in BPM
    pub average_heart_rate: i32,
    /// Maximum heart rate in BPM
    pub max_heart_rate: i32,
    /// Average speed in m/s
    pub average_speed: Option<f64>,
    /// Maximum speed in m/s
    pub max_speed: Option<f64>,
    /// Estimated calories burned
    pub calories: Option<i32>,
    /// City where activity took place
    pub city: String,
    /// Region/state/province
    pub region: String,
    /// Country
    pub country: String,
    /// Where the activity started, when it was recorded outdoors with GPS
    pub start_latitude: Option<f64>,
    /// Longitude of [`Self::start_latitude`]
    pub start_longitude: Option<f64>,
    /// Record creation timestamp
    pub created_at: Timestamp,
    /// Record update timestamp
    pub updated_at: Timestamp,
}

/// Provider connection for registering synthetic data source
#[derive(Debug)]
pub struct SeedProviderConnection {
    /// Unique connection ID
    pub id: Uuid,
    /// User who owns the connection
    pub user_id: Uuid,
    /// Tenant scope
    pub tenant_id: Uuid,
    /// Provider name (e.g., "synthetic")
    pub provider: String,
    /// Connection type (e.g., "synthetic")
    pub connection_type: String,
    /// When the connection was established
    pub connected_at: Timestamp,
    /// JSON metadata about the connection
    pub metadata: String,
}

// ================================
// Demo Data Seeder
// ================================

/// Locale stamped on every seeded account.
///
/// The `users.locale` column defaults to
/// the platform default (`fr`), which is wrong for seeded accounts: the demo and
/// visual-test users drive English screenshots, Playwright assertions,
/// and the admin bootstrap. Seeding is an assert-this-state operation — the
/// upsert rewrites the locale the same way it rewrites the password hash — so a
/// re-run flips an already-seeded database to English without a reset.
pub const SEED_LOCALE: &str = "en";

/// Demo user for seeding test data
pub struct SeedDemoUser {
    /// User ID
    pub id: Uuid,
    /// Email address
    pub email: String,
    /// Display name
    pub display_name: String,
    /// Bcrypt-hashed password
    pub password_hash: String,
    /// The account's tier slug, as `UserTier::as_str` spells it
    pub tier: String,
    /// Account status ("active", "pending", "suspended")
    pub status: String,
    /// The account's role; `users.is_admin` is stored from it
    pub role: UserRole,
    /// BCP-47 short locale for the account's user-facing messaging. Seeded
    /// demo accounts are English; the column's own default is the platform
    /// default (`fr`), which is not what a demo or a test account wants.
    pub locale: String,
    /// Record creation timestamp
    pub created_at: Timestamp,
}

impl fmt::Debug for SeedDemoUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeedDemoUser")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("display_name", &self.display_name)
            .field("password_hash", &"[REDACTED]")
            .field("tier", &self.tier)
            .field("status", &self.status)
            .field("role", &self.role)
            .field("locale", &self.locale)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Tenant for seeding
#[derive(Debug)]
pub struct SeedTenant {
    /// Tenant ID
    pub id: Uuid,
    /// Tenant display name
    pub name: String,
    /// URL-safe slug
    pub slug: String,
    /// The tenant's plan, as `TenantPlan::as_str` spells it
    pub plan: String,
    /// User who owns this tenant
    pub owner_user_id: Uuid,
    /// Record creation timestamp
    pub created_at: Timestamp,
    /// Record update timestamp
    pub updated_at: Timestamp,
}

/// API key for seeding
pub struct SeedApiKey {
    /// Key ID
    pub id: Uuid,
    /// User who owns the key
    pub user_id: Uuid,
    /// Key name
    pub name: String,
    /// Key description
    pub description: String,
    /// Hashed key value
    pub key_hash: String,
    /// Key prefix for identification
    pub key_prefix: String,
    /// Key tier
    pub tier: String,
    /// Rate limit (requests per window)
    pub rate_limit: Option<i32>,
    /// When the key expires (None = no expiry)
    pub expires_at: Option<Timestamp>,
    /// Record creation timestamp
    pub created_at: Timestamp,
}

impl fmt::Debug for SeedApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeedApiKey")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("name", &self.name)
            .field("description", &self.description)
            .field("key_hash", &"[REDACTED]")
            .field("key_prefix", &self.key_prefix)
            .field("tier", &self.tier)
            .field("rate_limit", &self.rate_limit)
            .field("expires_at", &self.expires_at)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// A2A client for seeding
#[derive(Debug)]
pub struct SeedA2AClient {
    /// Client ID
    pub id: Uuid,
    /// User who owns the client
    pub user_id: Uuid,
    /// Client name
    pub name: String,
    /// Client description
    pub description: String,
    /// JSON capabilities array
    pub capabilities: String,
    /// Record creation timestamp
    pub created_at: Timestamp,
    /// Record update timestamp
    pub updated_at: Timestamp,
}

/// API key usage record for seeding analytics
#[derive(Debug)]
pub struct SeedApiKeyUsage {
    /// Record ID
    pub id: Uuid,
    /// API key that was used
    pub api_key_id: Uuid,
    /// When the call was made
    pub timestamp: Timestamp,
    /// Tool that was called
    pub tool_name: String,
    /// HTTP status code returned
    pub status_code: i32,
    /// Response time in milliseconds
    pub response_time_ms: i32,
}

/// A2A usage record for seeding analytics
#[derive(Debug)]
pub struct SeedA2AUsage {
    /// Record ID
    pub id: Uuid,
    /// A2A client that made the call
    pub client_id: Uuid,
    /// When the call was made
    pub timestamp: Timestamp,
    /// Tool that was called
    pub tool_name: String,
    /// HTTP status code returned
    pub status_code: i32,
    /// Response time in milliseconds
    pub response_time_ms: i32,
}

// ================================
// Agent Seeder
// ================================

/// Agent record for seeding (flat database columns, not the parsed markdown structure)
#[derive(Debug)]
pub struct SeedAgent {
    /// Agent ID
    pub id: String,
    /// Admin user who created the agent
    pub user_id: Uuid,
    /// Tenant scope
    pub tenant_id: TenantId,
    /// Display title
    pub title: String,
    /// Short description (same as purpose)
    pub description: String,
    /// System prompt (same as instructions)
    pub system_prompt: String,
    /// Agent category
    pub category: String,
    /// JSON array of tags
    pub tags_json: String,
    /// JSON array of sample prompts
    pub sample_prompts_json: String,
    /// Estimated token count
    pub token_count: i64,
    /// Visibility level
    pub visibility: String,
    /// Unique slug identifier
    pub slug: String,
    /// Purpose section text
    pub purpose: Option<String>,
    /// When-to-use section text
    pub when_to_use: Option<String>,
    /// Instructions section text
    pub instructions: Option<String>,
    /// Example inputs section text
    pub example_inputs: Option<String>,
    /// Example outputs section text
    pub example_outputs: Option<String>,
    /// Success criteria section text
    pub success_criteria: Option<String>,
    /// JSON array of prerequisites
    pub prerequisites_json: String,
    /// Source markdown file path
    pub source_file: Option<String>,
    /// Content hash for change detection
    pub content_hash: Option<String>,
    /// Startup query text
    pub startup_query: Option<String>,
    /// JSON-serialized data requirements for deterministic pre-fetching
    pub data_requirements: Option<String>,
    /// Inline visuals grant, comma-joined wire names ("chart,table"); `None`
    /// when the agent frontmatter declares none.
    pub visuals: Option<String>,
    /// Record creation timestamp
    pub created_at: Timestamp,
    /// Record update timestamp
    pub updated_at: Timestamp,
}

/// Per-locale translation overlay for a seeded agent.
///
/// Produced by the seeder when a `agents/<category>/<slug>/<locale>.md` file
/// (with `<locale>` ≠ `en`) is discovered; persisted into the
/// `agent_translations` table keyed by `(agent_id, locale)`.
#[derive(Debug)]
pub struct SeedAgentTranslation {
    /// Agent this translation applies to; must match an existing row in `agents`.
    pub agent_id: String,
    /// BCP-47 short locale (`fr`, `es`, `de`, `pt`).
    pub locale: String,
    /// Localized display title; `None` leaves `agents.title` visible.
    pub title: Option<String>,
    /// Localized short description; `None` leaves `agents.description` visible.
    pub description: Option<String>,
    /// Localized `## Purpose` section; `None` leaves `agents.purpose` visible.
    pub purpose: Option<String>,
    /// Localized `## Instructions` section; `None` leaves `agents.instructions` visible.
    pub instructions: Option<String>,
    /// First 16 hex chars of `sha256(en.md)` at translation time — used by the
    /// reader to detect when English has drifted past this translation.
    pub source_sha: Option<String>,
    /// Localized tag list the `<locale>.md` declares; `None` leaves `agents.tags` visible.
    pub tags: Option<Vec<String>>,
    /// Localized `## Example Inputs` the `<locale>.md` declares; `None` leaves
    /// `agents.sample_prompts` visible.
    pub sample_prompts: Option<Vec<String>>,
}

/// Agent relation for seeding
#[derive(Debug)]
pub struct SeedAgentRelation {
    /// Relation ID
    pub id: String,
    /// Source agent ID
    pub agent_id: String,
    /// Related agent ID
    pub related_agent_id: String,
    /// Relation type ("related", "alternative", "prerequisite", "sequel")
    pub relation_type: String,
    /// Record creation timestamp
    pub created_at: Timestamp,
}

/// Agent author profile for seeding (Store creator profiles)
#[derive(Debug)]
pub struct SeedAgentAuthor {
    /// Author profile ID (TEXT PK in `agent_authors`)
    pub id: String,
    /// User who is the author
    pub user_id: Uuid,
    /// Tenant scope
    pub tenant_id: String,
    /// Display name in Store
    pub display_name: String,
    /// Record creation timestamp
    pub created_at: Timestamp,
    /// Record update timestamp
    pub updated_at: Timestamp,
}

/// Store listing for seeding
#[derive(Debug)]
pub struct SeedStoreListing {
    /// Listing ID
    pub id: String,
    /// Agent being listed
    pub agent_id: String,
    /// Tenant scope
    pub tenant_id: TenantId,
    /// Agent author ID (references `agent_authors.id`, not `users.id`)
    pub author_id: String,
    /// Record creation timestamp
    pub created_at: Timestamp,
}
