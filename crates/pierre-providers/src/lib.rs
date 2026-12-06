// ABOUTME: Fitness data provider implementations for Strava, Garmin, WHOOP, COROS, Terra
// ABOUTME: Core provider traits, circuit breaker, retry utilities, and streaming activity iteration
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Fitness data provider implementations and core abstractions.
//!
//! This crate provides the unified provider system for integrating with external
//! fitness data sources (Strava, Garmin, WHOOP, COROS, Terra).

// Re-export pierre-core modules so moved files can keep `use crate::errors::*` etc.
pub use pierre_core::constants;
pub use pierre_core::errors;
pub use pierre_core::models;
pub use pierre_core::pagination;

// Core provider infrastructure
/// Shared page-count policy every provider's activity fetch clamps to.
pub mod activity_paging;
/// Which connection answers activity questions: health, then capability, then recency
pub mod activity_source;
/// When a read is for a model, the typed AI-policy filters, and the governed provider
pub mod ai_scope;
/// The terms descriptor of an imported archive (`strava_archive`)
pub mod archive_descriptor;
/// Backend resolver for routing user-facing provider names to OAuth vs session-read mirror backends
pub mod backend_resolver;
/// Activity reads answered from the activity cache, for providers read from Dravr's own stores
mod cached_activity_reads;
/// Circuit breaker pattern for provider resilience
pub mod circuit_breaker;
/// Single-flight for the activity pre-fetch a provider connect starts
pub mod connect_prefetch;
/// Core provider traits and interfaces
pub mod core;
/// Fragment-aware activity deduplication for overlapping GPS recordings
pub mod deduplication;
/// Reads on behalf of a coached athlete through a coach's own provider credential
pub mod delegation;
/// Which activity fields and stream channels each backend supplies, per mode
pub mod field_support;
/// The process-wide bound on concurrent FIT decodes (the decoder is dravr-barrage's)
pub mod fit_decode;
/// Shared HTTP client for provider API calls
pub mod http_client;
/// The provider-side owner id behind an access token, for providers whose token response leaves it out
pub mod owner_id;

/// The files athletes uploaded: bytes in the blob store, a row naming each, every write verified
pub mod originals;
/// Which precedence source a stored row is
pub mod precedence;
/// A provider's own zones, gear, records, best efforts and weight: the refusal of a provider with none
pub mod provider_context;
/// What each provider's terms allow for its data: AI and transport policies
pub mod provider_terms;
/// Global provider registry and factory
pub mod registry;
/// Provider request budgets per OAuth app, admitted before every provider call
pub mod request_budget;
/// A planned session's calendar title: from its structure alone, or free text cut short
pub mod session_title;
/// Service Provider Interface for external providers
pub mod spi;
/// The one write-back of a token a provider refreshed or rotated on its own, over the row it was read from
pub mod token_writeback;
/// The athlete's uploaded `.fit` files read as a provider, with no connection behind it
pub mod upload_provider;
/// Provider utility functions (retry, type conversion)
pub mod utils;

// Provider implementations (conditionally compiled)

/// COROS provider for GPS sports watch data
#[cfg(feature = "provider-coros")]
pub mod coros_provider;
/// Garmin Connect provider implementation
#[cfg(feature = "provider-garmin")]
pub mod garmin_provider;
/// Intervals.icu calendar rendering: a `PlannedSession` into the event body and the workout text DSL.
#[cfg(feature = "provider-intervals-icu")]
mod intervals_icu_calendar;
/// Intervals.icu workout library: a `PlannedSession` into the library workout body, and the folder listing a save is matched against.
#[cfg(feature = "provider-intervals-icu")]
mod intervals_icu_library;
/// Intervals.icu planned workouts: the calendar's workout and race events, and the activities that completed them.
#[cfg(feature = "provider-intervals-icu")]
mod intervals_icu_planned;
/// Intervals.icu pull-only provider (Endurance Phase 4)
#[cfg(feature = "provider-intervals-icu")]
pub mod intervals_icu_provider;
/// Intervals.icu coach roster: the athletes a coach's API key can read.
#[cfg(feature = "provider-intervals-icu")]
mod intervals_icu_roster;
/// Intervals.icu athlete self-report: the inverted `feel` scale, RPE, and the activity comment thread.
#[cfg(feature = "provider-intervals-icu")]
mod intervals_icu_self_report;
/// Intervals.icu sport settings: the FTP, heart-rate thresholds and threshold pace kept per sport.
#[cfg(feature = "provider-intervals-icu")]
mod intervals_icu_settings;
/// Intervals.icu activity provenance: the service that recorded a relayed activity.
#[cfg(feature = "provider-intervals-icu")]
mod intervals_icu_source;
/// Intervals.icu activity streams: the streams.json wire shape and its time series.
#[cfg(feature = "provider-intervals-icu")]
mod intervals_icu_streams;
/// Neutral session rendering for the calendars whose terms take rights over what Dravr writes.
#[cfg(any(feature = "provider-wahoo", feature = "provider-garmin"))]
mod neutral_session;
/// Session-read provider — routes each read of a signed-in session to the dedicated service
#[cfg(feature = "provider-sciotte")]
pub mod sciotte_provider;
/// The athlete's self-report on a session-read activity, read in the scale of the platform it came from.
#[cfg(feature = "provider-sciotte")]
mod sciotte_self_report;

/// COROS athlete self-report: the feeling the athlete picked, read off a session-read activity.
#[cfg(feature = "provider-sciotte")]
pub mod coros_self_report;
/// Garmin Connect athlete self-report: RPE stored ×10 and the 0–100 feel score, read off a session-read activity.
#[cfg(feature = "provider-sciotte")]
mod garmin_self_report;
/// What a failed call to the session-read service is, as a platform error
#[cfg(feature = "provider-sciotte")]
pub mod sciotte_error;
/// The read error and busy wire value the session-read satellite names, under the platform's names
#[cfg(feature = "provider-sciotte")]
pub mod sciotte_names;
/// Every read through a platform-held signed-in session, storing a session the provider rotated
#[cfg(feature = "provider-sciotte")]
pub mod sciotte_session;
/// Strava API provider implementation
#[cfg(feature = "provider-strava")]
pub mod strava_provider;
/// Strava athlete self-report: Perceived Exertion as the API's number or the session-read slider band.
#[cfg(any(feature = "provider-strava", feature = "provider-sciotte"))]
mod strava_self_report;
#[cfg(feature = "provider-strava")]
pub mod strava_types;
/// Terra unified API provider (150+ wearables)
#[cfg(feature = "provider-terra")]
pub mod terra;
/// `TrainingPeaks` planned workouts: a session-read plan's blocks and targets in the periodization step grammar.
#[cfg(feature = "provider-sciotte")]
pub mod trainingpeaks_plan;
/// `TrainingPeaks` athlete self-report: the feeling rank (1 is the best face) and RPE, read off a session-read workout.
#[cfg(feature = "provider-sciotte")]
pub mod trainingpeaks_self_report;
/// Wahoo plan rendering: a `PlannedSession` into `plan.json` and the plan/workout form fields.
/// Wahoo provider descriptor: identity, capabilities, OAuth endpoints and its agreement's terms.
#[cfg(feature = "provider-wahoo")]
pub mod wahoo_descriptor;
#[cfg(feature = "provider-wahoo")]
pub mod wahoo_plan;
/// Wahoo Cloud API provider: completed workouts and their FIT samples, and calendar writes.
#[cfg(feature = "provider-wahoo")]
pub mod wahoo_provider;
/// Wahoo workout FIT files: the CDN activity file decoded into a time series, without position.
#[cfg(feature = "provider-wahoo")]
pub mod wahoo_streams;
/// WHOOP provider for sleep, recovery, and workout data
#[cfg(feature = "provider-whoop")]
pub mod whoop_provider;

// Re-export key types for convenience

pub use circuit_breaker::{CircuitBreaker, CircuitBreakerConfig, CircuitState};
pub use core::{
    credential_kind, ActivityQueryParams, CredentialKind, FitnessProvider as CoreFitnessProvider,
    OAuth2Credentials, OwnerStores, ProviderConfig, ProviderFactory, TokenRefreshCallback,
};
pub use http_client::{initialize_shared_client, shared_client};
pub use pierre_core::errors::provider::{ProviderError, ProviderResult};
#[cfg(feature = "provider-coros")]
pub use spi::CorosDescriptor;
#[cfg(feature = "provider-garmin")]
pub use spi::GarminDescriptor;
#[cfg(feature = "provider-sciotte")]
pub use spi::SciotteCorosDescriptor;
#[cfg(feature = "provider-sciotte")]
pub use spi::SciotteDescriptor;
#[cfg(feature = "provider-sciotte")]
pub use spi::SciotteGarminDescriptor;
#[cfg(feature = "provider-strava")]
pub use spi::StravaDescriptor;
#[cfg(feature = "provider-whoop")]
pub use spi::WhoopDescriptor;
pub use spi::{OAuthEndpoints, ProviderBundle, ProviderCapabilities, ProviderDescriptor};
#[cfg(feature = "provider-wahoo")]
pub use wahoo_descriptor::WahooDescriptor;

#[cfg(feature = "provider-terra")]
pub use terra::{
    TerraDescriptor, TerraProvider, TerraProviderFactory, TerraRecords, TerraWebhookHandler,
};

pub use registry::{create_registry_with_external_providers, global_registry, ProviderRegistry};
