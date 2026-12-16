// ABOUTME: Database abstraction layer with repository traits and implementations
// ABOUTME: Provides SQLite and PostgreSQL backends with focused repository traits
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![deny(unsafe_code)]

//! # pierre-database
//!
//! Database abstraction layer for Pierre fitness platform. This crate provides:
//!
//! - **Repository trait definitions** for each database domain (focused, cohesive trait groups)
//! - **`SQLite` implementation** (default backend)
//! - **`PostgreSQL` implementation** (optional, via `postgresql` feature)
//! - **Shared utilities** for encryption, validation, transactions, and type mapping
//!
//! [`DatabaseProvider`](repositories::DatabaseProvider) handles lifecycle only
//! (`new` + `migrate`). Data access goes through individual repository traits.

/// Column decoders that fail closed on unparseable stored values.
pub mod column_decode;

/// A row's own uuid column, bound the way each backend's schema stores it.
pub(crate) mod uuid_column;

/// Keyed digests under the platform's Index key.
pub mod keyed;

/// The lock that runs a provider clear, or a user's billing changes, one at a
/// time across instances.
pub mod keyed_lock;

/// Repository trait definitions for each database domain.
pub mod repositories;

/// Data transfer types for seeder binaries
pub mod seed_models;

/// Groups `UserFact`s into the Dossier's pillar / north-star / medical buckets.
mod dossier_facts;

/// `SQLite` database implementation (core database operations)
pub mod database;

/// Database backend plugins (factory, shared utilities, `PostgreSQL`)
pub mod backends;

/// Trait-object registry for repository access without runtime enum dispatch
pub mod repository_registry;

/// Repository view-structs — narrow projections of `RepositoryRegistry` for
/// consumers that only need a cohesive subset of repository traits.
pub mod views;

pub use repositories::DatabaseProvider;
pub use repository_registry::RepositoryRegistry;
pub use views::{AgentRepos, AuthRepos, ContentRepos, FitnessRepos, UsageRepos};

// The continuous time-series store is riviere's `TimeSeriesStore`: the
// `time_series_points` registry field is that trait object, and nothing here
// re-exports its types. A crate driving the field names riviere's types, so it
// depends on dravr-riviere itself, as pierre-services and pierre-tool-runtime do.
