// ABOUTME: Prompt hot-reload system read from the dravr-contremaitre repo via the GitHub Contents API
// ABOUTME: Provides PromptRegistry, sync engine, and webhook-driven updates
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Contremaitre — Prompt Hot-Reload System
//!
//! Manages system prompts and agent personas authored in the private
//! `dravr-contremaitre` GitHub repository. On startup the server pulls
//! the latest snapshot; a webhook endpoint triggers selective reload on
//! pushes. Admin write-back still commits to the repo via the GitHub
//! Contents API (writes are rare, attribution requires a real PAT).
//!
//! ## Read-path source of truth
//!
//! Reads go through [`store::github::GitHubPromptStore`], the GitHub
//! Contents API, at startup and on each webhook-triggered reload.
//!
//! Compiled-in `include_str!()` constants in `pierre-llm` serve as the
//! ultimate fallback when the store is unreachable.

/// Whether an athlete's own words only say one anchor's value
pub mod anchor_restatement;
/// How an athlete's anchor reads: its value, range or estimate, its pace and who set it
pub mod anchor_strings;
/// Hot-reloadable `IntelligenceConfig` snapshot registry — populated by the sync engine.
pub mod cageux_config;
/// Catalogue keys and the registry read for slash-command descriptions.
pub mod command_descriptions;
/// Environment-based configuration for repo, branch, PAT, and webhook secret
pub mod config;
/// Catalogue keys of the OAuth consent screen and its refusal pages
pub mod consent_strings;
/// Structured error types mapped to `AppError` via `ErrorCode`
pub mod errors;
/// Hot-reloadable evidence registry for the bullshit detector
pub mod evidence_registry;
/// Catalogue keys of the plan card's evidence chip and `/plan`'s day notes
pub mod evidence_strings;
/// Evidence-proposition half of the sync engine
pub mod evidence_sync;
/// GitHub Contents API client (used for admin writes; reads now go via [`store`])
pub mod github;
/// Persisted harness-config document — data types and validation
pub mod harness_config_document;
/// Hot-reloadable harness config snapshot (compaction + Tier 6 guardrails)
pub mod harness_config_registry;
/// Catalogue keys of the server-rendered hosted connect pages
pub mod hosted_strings;
/// Keys of the Terms card in messaging and its hosted page's done state
pub mod legal_strings;
/// Manifest parsing and SHA-256 hash computation for change detection
pub mod manifest;
/// Hot-reloadable user-facing messaging strings (channel replies, errors)
pub mod messaging_strings;
/// Hot-reloadable narration-vocabulary overlay feeding `pierre_core::narration`
pub mod narration_vocab;
/// Hot-reloadable per-event Slack routing rules for `dravr-tronc::notify`
pub mod notify_routing;
/// Catalogue keys of passkey enrolment: the hosted page and its two emails (carnet#1849)
pub mod passkey_strings;
/// Hot-reloadable coaching-persona contract registry — populated by the sync engine.
pub mod persona_contracts;
/// Catalogue keys of the refusals `name_place` answers with
pub mod place_strings;
/// Catalogue keys of the reconnect copy for a session its grant still serves,
/// and the reconnect push
pub mod reauth_strings;
/// In-memory prompt registry with compiled-in fallback
pub mod registry;
/// Read-only [`store::PromptStore`] trait and its GitHub backend
pub mod store;
/// Startup and webhook-triggered sync engine
pub mod sync;
/// Tier 6 text guardrails — per-locale disclaimer triggers, blocked topics, length caps
pub mod text_guardrails;
/// Hot-reloadable tool description overlays for MCP tool schemas
pub mod tool_descriptions;
/// Tool-description half of the sync engine, applied in one swap
mod tool_sync;
/// Hot-reloadable training catalogue — flavours, skeletons, workouts, selection table
pub mod training_catalogue;
/// Training-catalogue half of the sync engine
pub mod training_sync;
/// Use-case starter catalogue — compiled in from the pin, ranked into agent welcomes
pub mod use_case_catalogue;

pub use config::ContremaitreConfig;
pub use errors::ContremaitreError;
pub use evidence_registry::EvidenceRegistry;
pub use manifest::Manifest;
pub use messaging_strings::MessagingStringsRegistry;
pub use registry::PromptRegistry;
pub use store::PromptStore;
pub use tool_descriptions::ToolDescriptionRegistry;
pub use training_catalogue::{session_view, ResolvedWorkout, TrainingCatalogueRegistry};
pub use use_case_catalogue::UseCaseCatalogue;
