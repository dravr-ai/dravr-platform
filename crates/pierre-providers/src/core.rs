// ABOUTME: Core provider traits and interfaces for unified fitness data access
// ABOUTME: Defines the foundational abstractions for all fitness data providers
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pluggable Provider Architecture - Shared Request/Response Traits (Phase 1)
//!
//! This module defines the shared request/response contract that all fitness providers
//! must implement. The `FitnessProvider` trait serves as the unified interface for
//! accessing fitness data from multiple providers (Strava, Garmin, WHOOP, Synthetic).
//!
//! ## Shared Request/Response Pattern
//!
//! ### Request Side (Shared Method Parameters)
//!
//! All providers accept standardized request parameters:
//! - **IDs**: String identifiers for resources (`activity_id`, etc.)
//! - **Pagination**: `PaginationParams` for cursor-based or offset-based paging
//! - **Date Ranges**: `Timestamp` for time-based queries
//! - **Options**: `Option<T>` for optional filtering/limiting
//!
//! ### Response Side (Shared Domain Models)
//!
//! All providers return standardized domain models:
//! - **Activity**: Unified workout/activity representation
//! - **Athlete**: User profile information
//!
//! Sleep, recovery and body metrics are not read through this trait: every
//! source's health data is synced into stored rows by dravr-enforme and read
//! from there, merged across sources.
//!
//! ### Error Handling (Shared Result Type)
//!
//! All providers use `AppResult<T>` for consistent error handling across:
//! - Authentication failures
//! - API rate limiting
//! - Network errors
//! - Data validation errors
//!
//! ## Architecture Benefits
//!
//! 1. **Provider Interchangeability**: Swap providers without changing application code
//! 2. **Type Safety**: Compile-time guarantees for request/response contracts
//! 3. **Extensibility**: Add new providers by implementing `FitnessProvider` trait
//! 4. **Consistency**: Uniform error handling and data models across all providers
//!
//! ## Example: Adding a New Provider
//!
//! ```rust,no_run
//! use pierre_providers::core::{FitnessProvider, ProviderConfig, OAuth2Credentials};
//! use pierre_core::models::{Activity, Athlete};
//! use pierre_core::errors::AppResult;
//! use async_trait::async_trait;
//!
//! // Step 1: Define provider struct
//! pub struct CustomProvider {
//!     config: ProviderConfig,
//!     // ... provider-specific fields (e.g., HTTP client, tokens)
//! }
//!
//! // Step 2: Implement shared FitnessProvider trait
//! #[async_trait]
//! impl FitnessProvider for CustomProvider {
//!     fn name(&self) -> &'static str {
//!         "custom"
//!     }
//!
//!     fn config(&self) -> &ProviderConfig {
//!         &self.config
//!     }
//!
//!     async fn set_credentials(&self, _credentials: OAuth2Credentials) -> AppResult<()> {
//!         // Provider-specific OAuth handling (store tokens, configure client)
//!         Ok(())
//!     }
//!
//!     async fn get_athlete(&self) -> AppResult<Athlete> {
//!         // Fetch from provider API and convert to shared Athlete model
//!         Ok(Athlete {
//!             id: "12345".to_owned(),
//!             username: "athlete".to_owned(),
//!             firstname: Some("John".to_owned()),
//!             lastname: Some("Doe".to_owned()),
//!             profile_picture: None,
//!             provider: "custom".to_owned(),
//!             sex: None,
//!             created_at: None,
//!             active_streak: None,
//!         })
//!     }
//!
//!     async fn get_activities_with_params(
//!         &self,
//!         _params: &pierre_providers::core::ActivityQueryParams,
//!     ) -> AppResult<Vec<Activity>> {
//!         // Fetch from provider API and map to shared Activity models
//!         Ok(vec![])
//!     }
//!
//!     // ... implement remaining trait methods
//! #   async fn is_authenticated(&self) -> bool { true }
//! #   async fn refresh_token_if_needed(&self) -> AppResult<()> { Ok(()) }
//! #   async fn get_activities_cursor(&self, _params: &pierre_core::pagination::PaginationParams) -> AppResult<pierre_core::pagination::CursorPage<Activity>> {
//! #       Ok(pierre_core::pagination::CursorPage::new(vec![], None, None, false))
//! #   }
//! #   async fn get_activity(&self, _id: &str) -> AppResult<Activity> {
//! #       Err(pierre_core::errors::AppError::not_found("Activity not found"))
//! #   }
//! }
//! ```
//!
//! ## Provider-Specific Details vs Shared Interface
//!
//! - **Internal**: Providers use custom DTOs (e.g., `StravaActivityResponse`)
//! - **External**: Providers expose shared models (e.g., `Activity`)
//! - **Conversion**: Providers implement mapping logic internally
//!
//! This separation allows providers to adapt their specific API formats while
//! maintaining a consistent interface for the rest of the application.

use crate::backend_resolver::user_facing_name;
use crate::delegation::{CoachRoster, DelegatedReads};
use crate::errors::{AppError, AppResult};
use crate::models::provider_context::{
    ProviderActivitySearch, ProviderActivitySearchPage, ProviderActivityZones, ProviderBestEffort,
    ProviderGear, ProviderPersonalRecord, ProviderWeight,
};
use crate::models::{
    Activity, Athlete, CalendarEventRef, CompletedSession, ImportedActivity, LibraryWorkoutRef,
    PlannedCalendar, PlannedSession, PlannedWorkout, ProviderThresholds, SportType, TenantId,
    TimeSeriesData, API_KEY_TOKEN_TYPE,
};
use crate::pagination::{CursorPage, PaginationParams};
use crate::provider_context::unsupported as context_unsupported;
use crate::request_budget::RequestBudget;
use async_trait::async_trait;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_database::repositories::{ActivityCacheRepository, ActivityStreamRepository};
use pierre_database::RepositoryRegistry;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use uuid::Uuid;

/// Callback invoked when a provider refreshes its OAuth tokens internally.
///
/// The auth layer sets this callback to persist refreshed credentials to the database.
/// Returns a future that completes when persistence is done (errors are logged, not propagated).
pub type TokenRefreshCallback =
    Arc<dyn Fn(OAuth2Credentials) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// The stores one connection's owner holds in one tenant, which a provider
/// that pushes its data to Dravr reads instead of reading the provider
/// ([`crate::spi::ProviderCapabilities::PUSH_ONLY`]).
///
/// The auth layer binds them through [`FitnessProvider::bind_owner_stores`]
/// beside the credentials, for the user and tenant the credentials were read
/// for, so a read can never reach another athlete's rows.
#[derive(Clone)]
pub struct OwnerStores {
    /// The activity cache the provider's pushed activities are written to.
    pub activity_cache: Arc<dyn ActivityCacheRepository>,
    /// The samples the provider pushed for each activity.
    pub activity_streams: Arc<dyn ActivityStreamRepository>,
    /// The connection's owner.
    pub user_id: Uuid,
    /// The tenant the connection lives in.
    pub tenant_id: TenantId,
}

impl OwnerStores {
    /// The stores `repos` holds, bound to `user_id` in `tenant_id`.
    #[must_use]
    pub fn from_repos(repos: &RepositoryRegistry, user_id: Uuid, tenant_id: TenantId) -> Self {
        Self {
            activity_cache: Arc::clone(&repos.activity_cache),
            activity_streams: Arc::clone(&repos.activity_streams),
            user_id,
            tenant_id,
        }
    }
}

impl fmt::Debug for OwnerStores {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnerStores")
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .finish_non_exhaustive()
    }
}

/// Authentication credentials for `OAuth2` providers (Shared Request Type)
///
/// This struct serves as the standardized authentication request/response format
/// across all fitness providers. All providers accept and return credentials in
/// this unified format, regardless of their internal OAuth implementation details.
///
/// # Usage Pattern
///
/// Providers receive credentials via `set_credentials()` and use them internally
/// for API authentication. The credential lifecycle is managed by the auth layer,
/// which handles token refresh and expiration automatically.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuth2Credentials {
    /// OAuth client ID from provider
    pub client_id: String,
    /// OAuth client secret from provider
    #[serde(serialize_with = "pierre_core::secret::serialize_exposed")]
    pub client_secret: SecretString,
    /// Current access token
    #[serde(serialize_with = "pierre_core::secret::serialize_exposed_option")]
    pub access_token: Option<SecretString>,
    /// Refresh token for obtaining new access tokens
    #[serde(serialize_with = "pierre_core::secret::serialize_exposed_option")]
    pub refresh_token: Option<SecretString>,
    /// When the access token expires
    pub expires_at: Option<Timestamp>,
    /// Granted OAuth scopes
    pub scopes: Vec<String>,
    /// What `access_token` is, and so how a call presents it
    #[serde(default)]
    pub kind: CredentialKind,
    /// The budget every request these credentials authorize is admitted
    /// against before it is sent: the OAuth app that signs them, or a
    /// personal API key's own windows.
    /// `None` sends uncounted (a provider no budget applies to, or a test).
    #[serde(skip)]
    pub request_budget: Option<RequestBudget>,
}

/// What a stored credential's `access_token` is: dravr-enforme's type, the
/// one owner of how intervals.icu presents each kind (carnet#997), so the
/// activity path here and enforme's wellness path cannot diverge.
pub use dravr_enforme::CredentialKind;

/// The kind a stored row's `token_type` names: a personal API key is stored
/// with [`API_KEY_TOKEN_TYPE`], anything else is an OAuth access token.
#[must_use]
pub fn credential_kind(token_type: &str) -> CredentialKind {
    if token_type == API_KEY_TOKEN_TYPE {
        CredentialKind::ApiKey
    } else {
        CredentialKind::OAuthBearer
    }
}

/// Provider configuration containing all necessary endpoints and settings (Shared Request Type)
///
/// This struct defines the standardized configuration format for all fitness providers.
/// Configurations are each provider's defaults with the deployment's endpoint
/// overrides applied (`ProviderRegistry::with_endpoint_overrides`, over the
/// `PIERRE_<PROVIDER>_*` values read at startup), or are provided directly when
/// creating provider instances.
///
/// # Configuration Sources
///
/// 1. **Environment Variables**: `PIERRE_<PROVIDER>_*` (recommended for cloud deployment)
/// 2. **Direct Instantiation**: Programmatically set for testing/advanced scenarios
/// 3. **Registry Defaults**: Loaded automatically by `ProviderRegistry::new()`
///
/// # Example
///
/// ```rust
/// use pierre_providers::core::ProviderConfig;
///
/// let config = ProviderConfig {
///     name: "strava".to_owned(),
///     auth_url: "https://www.strava.com/oauth/authorize".to_owned(),
///     token_url: "https://www.strava.com/oauth/token".to_owned(),
///     api_base_url: "https://www.strava.com/api/v3".to_owned(),
///     revoke_url: Some("https://www.strava.com/oauth/revoke".to_owned()),
///     default_scopes: vec!["activity:read_all".to_owned()],
///};
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Provider name (e.g., "strava", "whoop", "garmin", "synthetic")
    pub name: String,
    /// OAuth authorization endpoint URL
    pub auth_url: String,
    /// OAuth token endpoint URL
    pub token_url: String,
    /// Base URL for provider API calls
    pub api_base_url: String,
    /// Optional token revocation endpoint URL
    pub revoke_url: Option<String>,
    /// Default OAuth scopes to request
    pub default_scopes: Vec<String>,
}

/// Query parameters for fetching activities with time-based filtering
///
/// This struct provides flexible activity querying with optional pagination
/// and timestamp-based filtering. When `before` and `after` are specified,
/// they enable efficient date range queries without fetching all activities.
///
/// # Strava API Mapping
///
/// - `before`: Maps to Strava's `before` parameter (activities before this epoch timestamp)
/// - `after`: Maps to Strava's `after` parameter (activities after this epoch timestamp)
/// - `limit`: Maps to Strava's `per_page` parameter
/// - `offset`: Converted to page number for Strava's pagination
#[derive(Debug, Clone, Default)]
pub struct ActivityQueryParams {
    /// Maximum number of activities to return
    pub limit: Option<usize>,
    /// Number of activities to skip (for offset-based pagination)
    pub offset: Option<usize>,
    /// Unix timestamp (seconds) - return activities before this time
    pub before: Option<i64>,
    /// Unix timestamp (seconds) - return activities after this time
    pub after: Option<i64>,
}

impl ActivityQueryParams {
    /// Create new query params with limit and offset for pagination
    #[must_use]
    pub const fn with_pagination(limit: Option<usize>, offset: Option<usize>) -> Self {
        Self {
            limit,
            offset,
            before: None,
            after: None,
        }
    }

    /// Create new query params with timestamp filtering
    #[must_use]
    pub const fn with_time_range(before: Option<i64>, after: Option<i64>) -> Self {
        Self {
            limit: None,
            offset: None,
            before,
            after,
        }
    }
}

/// Core fitness data provider trait - Shared Request/Response Interface for all providers
///
/// This trait defines the complete contract for fitness data providers. All providers
/// (Strava, Garmin, WHOOP, Synthetic) implement this trait, ensuring consistent
/// request/response patterns across the entire system.
///
/// # Shared Request/Response Contract
///
/// - **Request Parameters**: Standardized method signatures (IDs, pagination, dates)
/// - **Response Types**: Unified domain models (Activity, Athlete, etc.)
/// - **Error Handling**: Consistent `AppResult<T>` for all operations
/// - **Authentication**: Uniform `OAuth2Credentials` flow
///
/// # Provider Responsibilities
///
/// Implementors must:
/// 1. Convert provider-specific API responses to shared domain models
/// 2. Handle provider-specific authentication flows
/// 3. Implement rate limiting and retry logic
/// 4. Map provider errors to standard `AppError` types
///
/// # Thread Safety
///
/// All implementations must be `Send + Sync` for concurrent access across async tasks.
#[async_trait]
pub trait FitnessProvider: Send + Sync {
    /// Get provider name (e.g., "strava", "whoop", "garmin", "synthetic")
    fn name(&self) -> &'static str;

    /// Get provider configuration (endpoints, scopes, etc.)
    fn config(&self) -> &ProviderConfig;

    /// Set `OAuth2` credentials for this provider
    async fn set_credentials(&self, credentials: OAuth2Credentials) -> AppResult<()>;

    /// Check if provider has valid authentication
    async fn is_authenticated(&self) -> bool;

    /// Refresh access token if needed
    async fn refresh_token_if_needed(&self) -> AppResult<()>;

    /// Register a callback to persist refreshed tokens to the database.
    /// Called once by the auth layer after provider creation. Providers that
    /// perform internal token refresh should store this and invoke it after
    /// updating in-memory credentials.
    fn set_token_refresh_callback(&self, _callback: TokenRefreshCallback) {
        // No-op by default — providers that don't do OAuth refresh ignore this
    }

    /// Bind the stores the connection's owner holds in its tenant. Called
    /// once by the auth layer after provider creation, beside
    /// [`Self::set_token_refresh_callback`]. A provider that pushes its data
    /// to Dravr ([`crate::spi::ProviderCapabilities::PUSH_ONLY`]) keeps them
    /// and serves every data read from them; one read on request ignores
    /// them.
    fn bind_owner_stores(&self, _stores: OwnerStores) {
        // No-op by default — a provider read on request has no use for them
    }

    /// Get user's athlete profile
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use pierre_providers::core::FitnessProvider;
    /// # async fn example(provider: &impl FitnessProvider) -> Result<(), pierre_core::errors::AppError> {
    /// let athlete = provider.get_athlete().await?;
    /// println!("Athlete: {} (ID: {})", athlete.username, athlete.id);
    /// if let Some(first) = &athlete.firstname {
    ///     println!("Name: {}", first);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    async fn get_athlete(&self) -> AppResult<Athlete>;

    /// Get user's activities with offset-based pagination
    ///
    /// For time-based filtering, use `get_activities_with_params` instead.
    async fn get_activities(
        &self,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> AppResult<Vec<Activity>> {
        self.get_activities_with_params(&ActivityQueryParams::with_pagination(limit, offset))
            .await
    }

    /// Get user's activities with full query parameters including time filtering
    ///
    /// This method supports:
    /// - `limit`: Maximum number of activities to return
    /// - `offset`: Skip this many activities (for offset-based pagination)
    /// - `before`: Unix timestamp - return activities before this time
    /// - `after`: Unix timestamp - return activities after this time
    ///
    /// For Strava, `before` and `after` map directly to API parameters, enabling
    /// efficient date range queries without fetching all activities first.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use pierre_providers::core::{FitnessProvider, ActivityQueryParams};
    /// # use dravr_tronc::dates::{Elapsed, Timestamp};
    /// # async fn example(provider: &impl FitnessProvider) -> Result<(), pierre_core::errors::AppError> {
    /// // Get last 10 activities
    /// let params = ActivityQueryParams::with_pagination(Some(10), None);
    /// let activities = provider.get_activities_with_params(&params).await?;
    ///
    /// // Get activities from the last 30 days
    /// let thirty_days_ago = (Timestamp::now() - Elapsed::days(30)).epoch_seconds();
    /// let time_params = ActivityQueryParams::with_time_range(None, Some(thirty_days_ago));
    /// let recent = provider.get_activities_with_params(&time_params).await?;
    ///
    /// for activity in &recent {
    ///     println!("{}: {:.1} km", activity.name(), activity.distance_meters().unwrap_or(0.0) / 1000.0);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    async fn get_activities_with_params(
        &self,
        params: &ActivityQueryParams,
    ) -> AppResult<Vec<Activity>>;

    /// Whether the most recent [`Self::get_activities_with_params`] on this
    /// provider read the newest activities its source shows.
    ///
    /// `true` for every API provider: their list endpoint is the head. A
    /// session-read source can hand back a capture whose head it never saw —
    /// the session reader's Strava walk carries complete weeks, and the
    /// in-progress week comes from one best-effort fetch that can fail — and
    /// reports `false` so the caller declines to stamp that capture as fresh
    /// (carnet#151).
    fn head_complete(&self) -> bool {
        true
    }

    /// Get user's activities with cursor-based pagination (recommended)
    ///
    /// This method provides efficient, consistent pagination using opaque cursors.
    /// Cursors prevent duplicates and missing items when data changes during pagination.
    async fn get_activities_cursor(
        &self,
        params: &PaginationParams,
    ) -> AppResult<CursorPage<Activity>>;

    /// Get specific activity by ID
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use pierre_providers::core::FitnessProvider;
    /// # async fn example(provider: &impl FitnessProvider) -> Result<(), pierre_core::errors::AppError> {
    /// let activity = provider.get_activity("12345678").await?;
    /// println!("Activity: {}", activity.name());
    /// println!("Type: {:?}", activity.sport_type());
    /// if let Some(distance) = activity.distance_meters() {
    ///     println!("Distance: {:.2} km", distance / 1000.0);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    async fn get_activity(&self, id: &str) -> AppResult<Activity>;

    /// Get specific activity by ID with full detail-endpoint enrichment.
    ///
    /// Providers that expose a richer endpoint for a single activity
    /// (e.g. Strava's `GET /activities/{id}` returning segment efforts,
    /// laps, splits, `elev_high`/`elev_low`, `device_name`) should
    /// override this method to parse that response and populate the
    /// extra fields on the returned [`Activity`]. Providers that do not
    /// have a detail endpoint inherit the default implementation, which
    /// delegates to [`get_activity`](Self::get_activity) — equivalent
    /// to the summary fetch.
    ///
    /// `get_activities` calls this method for every activity of the last
    /// [`pierre_core::config::fitness::DETAIL_WINDOW_DAYS`] days that has no
    /// stored detail yet, so any enrichment a provider adds here flows into
    /// agent reasoning for "analyze my last run" style queries.
    async fn get_activity_detailed(&self, id: &str) -> AppResult<Activity> {
        self.get_activity(id).await
    }

    /// Whether this integration reads an activity's recorded samples at all:
    /// whether [`get_activity_with_streams`](Self::get_activity_with_streams)
    /// has a sample source behind it.
    ///
    /// `false` by default, and for every integration that inherits the
    /// streams-less default below: WHOOP serves no per-sample data upstream,
    /// and COROS (registre#509) and Terra (registre#859) are not wired to
    /// theirs. A caller that needs a track asks this
    /// before spending a detail read that can never carry one — the Home
    /// route read settles such an activity as having no track to draw instead
    /// of retrying a read that cannot succeed.
    fn serves_activity_streams(&self) -> bool {
        false
    }

    /// Get one activity with its per-second time-series streams attached,
    /// where the provider integration has a sample source.
    ///
    /// A third tier above [`get_activity_detailed`](Self::get_activity_detailed),
    /// split out because streams cost an extra provider round trip per
    /// activity: the N+1 detail-promotion path must never pay it, while the
    /// per-activity export tools (`export_routes`,
    /// `extract_activity_streams`, `export_intervals`) need it. The default
    /// delegates to the detail fetch — an activity whose
    /// [`Activity::time_series_data`] is `None`, which is the honest result
    /// for a provider with no stream source.
    /// [`crate::models::TimeSeriesData`] cannot be attached to a built
    /// [`Activity`], so overrides populate it on the builder inside their
    /// own fetch.
    ///
    /// On an integration that [serves streams](Self::serves_activity_streams)
    /// the two absent answers are kept apart: a stream set of zero samples
    /// ([`no_recorded_samples`]) is the provider saying the activity recorded
    /// none — a manual entry, a ride without a sensor — while `None` is a
    /// read that did not reach the samples, which proves nothing about them.
    async fn get_activity_with_streams(&self, id: &str) -> AppResult<Activity> {
        self.get_activity_detailed(id).await
    }

    /// Get one activity's per-sample time series without the activity itself.
    ///
    /// For a caller that already holds the activity — a sync that listed it —
    /// and needs only its samples: where a provider serves streams on their
    /// own endpoint this is one round trip, where
    /// [`get_activity_with_streams`](Self::get_activity_with_streams) pays two.
    /// The default reads the series off that fuller fetch. `Ok(None)` is a
    /// provider with no stream source; an activity the provider holds no
    /// samples for is a stream set of zero samples ([`no_recorded_samples`]).
    async fn get_activity_streams(&self, id: &str) -> AppResult<Option<TimeSeriesData>> {
        Ok(self
            .get_activity_with_streams(id)
            .await?
            .time_series_data()
            .cloned())
    }

    // ── Training-calendar reads ──────────────────────────────────────────

    /// Read the workouts the provider's calendar plans for the athlete over
    /// `[after, before]` (inclusive calendar days, in the athlete's own
    /// calendar), oldest first, each in the periodization step grammar.
    ///
    /// A provider overrides this when its descriptor declares
    /// [`ProviderCapabilities::PLANNED_WORKOUTS`](crate::spi::ProviderCapabilities::PLANNED_WORKOUTS).
    /// Every other provider inherits the refusal from
    /// [`planned_workouts_unsupported`], naming itself: an empty list would
    /// read as a calendar with nothing planned on it.
    async fn list_planned_workouts(
        &self,
        after: CivilDate,
        before: CivilDate,
    ) -> AppResult<Vec<PlannedWorkout>> {
        let _ = (after, before);
        Err(planned_workouts_unsupported(self.name()))
    }

    /// Read the planned calendar and the pairing of Dravr's pushes there.
    ///
    /// Over `[after, before]`, for the missed-session check (carnet#1792).
    ///
    /// A provider whose calendar pairs Dravr's own pushes with activities
    /// overrides it; every other one reads [`Self::list_planned_workouts`]
    /// and reports no pairing for them (`pushed: None`), never an empty one.
    async fn read_planned_calendar(
        &self,
        after: CivilDate,
        before: CivilDate,
    ) -> AppResult<PlannedCalendar> {
        Ok(PlannedCalendar {
            planned: self.list_planned_workouts(after, before).await?,
            pushed: None,
        })
    }

    // ── Provider context ─────────────────────────────────────────────────
    //
    // What the provider itself says about the athlete beyond their activities
    // (carnet#1622): its zones, gear, all-time records, best efforts and
    // weight. These are the provider's figures, read live, handed on as the
    // provider's, and never stored or fed into a Dravr calculation (see
    // `pierre_core::models::provider_context`). Each read defaults to the
    // refusal of `crate::provider_context::unsupported`: an empty answer
    // would read as an athlete with none. `Ok(None)` is a read that found
    // nothing there; `Ok(Some(vec![]))` is a read that found an empty list.

    /// The provider's heart rate and pace zones of activity `id`, with the
    /// time the activity spent in each. `None` when the provider reported no
    /// zones for it.
    async fn read_activity_zones(&self, id: &str) -> AppResult<Option<ProviderActivityZones>> {
        let _ = id;
        Err(context_unsupported(self.name(), "activity zones"))
    }

    /// The shoes and bikes the athlete keeps with the provider, with their
    /// mileage. Read-only context: never written into the gear ledger.
    async fn read_gear(&self) -> AppResult<Option<Vec<ProviderGear>>> {
        Err(context_unsupported(self.name(), "the athlete's gear"))
    }

    /// The all-time records the provider lists on the athlete's profile.
    async fn read_personal_records(&self) -> AppResult<Option<Vec<ProviderPersonalRecord>>> {
        Err(context_unsupported(self.name(), "personal records"))
    }

    /// The best efforts the provider found in activity `id`.
    async fn read_activity_best_efforts(
        &self,
        id: &str,
    ) -> AppResult<Option<Vec<ProviderBestEffort>>> {
        let _ = id;
        Err(context_unsupported(self.name(), "activity best efforts"))
    }

    /// The athlete's weight as the provider holds it. Provider context only:
    /// it never enters the effective physiology.
    async fn read_weight(&self) -> AppResult<Option<ProviderWeight>> {
        Err(context_unsupported(self.name(), "the athlete's weight"))
    }

    /// A page of the provider's own filtered list of the athlete's
    /// activities, for a backfill that must reach past the newest rows
    /// [`get_activities_with_params`](Self::get_activities_with_params) sees.
    async fn search_activities(
        &self,
        search: &ProviderActivitySearch,
    ) -> AppResult<ProviderActivitySearchPage> {
        let _ = search;
        Err(context_unsupported(
            self.name(),
            "a filtered activity search",
        ))
    }

    // ── Coach roster ─────────────────────────────────────────────────────

    /// The athletes the account behind the stored credential coaches, and
    /// the account's own email, as the platform lists them.
    ///
    /// A coaching platform whose descriptor declares
    /// [`ProviderCapabilities::COACH_ROSTER`](crate::spi::ProviderCapabilities::COACH_ROSTER)
    /// and that lists its roster through an API overrides this. Every other
    /// provider inherits the refusal: an empty roster would read as a coach
    /// with no athletes.
    async fn read_coach_roster(&self) -> AppResult<CoachRoster> {
        Err(AppError::invalid_input(format!(
            "{} does not list a coach's athletes",
            user_facing_name(self.name())
        )))
    }

    // ── Athlete settings ─────────────────────────────────────────────────

    /// The training thresholds the athlete keeps on the provider: FTP,
    /// threshold and maximum heart rate, threshold pace. `primary_sport` is
    /// the athlete's main sport when Dravr knows it, which decides whose
    /// settings the heart-rate thresholds come from on a provider that keeps
    /// them per sport.
    ///
    /// A provider that keeps such settings and serves them through an API
    /// overrides this. Every other provider inherits the refusal: thresholds
    /// that are all absent would read as an athlete who set none.
    async fn read_thresholds(
        &self,
        primary_sport: Option<&SportType>,
    ) -> AppResult<ProviderThresholds> {
        let _ = primary_sport;
        Err(AppError::invalid_input(format!(
            "{} does not expose athlete thresholds",
            user_facing_name(self.name())
        )))
    }

    // ── Training-calendar writes ─────────────────────────────────────────
    //
    // The methods below are the whole surface a provider with a training
    // calendar offers: a key, a listing, a detail read, and three writes. The
    // listing and the writes default to an unsupported-capability error: the
    // read-side providers (Strava, WHOOP, the session-read mirrors) have no
    // planned-workout write API and inherit the defaults; Intervals.icu, Wahoo
    // and Garmin (its Training API) override them, and a future calendar
    // provider (TrainingPeaks) implements the same set. The reconciler in
    // `pierre_services::plan_calendar_push` is written against these alone.

    /// The key this provider's calendar stores for the entry Dravr keys
    /// `external_id` — what a reconcile compares a listed event's
    /// `external_id` with when it adopts an entry its ledger lost track of.
    ///
    /// Dravr's own key by default. A provider whose terms give it rights over
    /// whatever Dravr writes into it (Wahoo) stores an opaque derivative
    /// instead, since Dravr's key names the athlete's user id. A provider
    /// whose calendar keeps no per-entry key at all (Garmin) answers the one
    /// tag it files every entry of Dravr's under: the same value for every
    /// key, which the reconcile pairs with a lost key by the entry's date.
    fn calendar_key(&self, external_id: &str) -> String {
        external_id.to_owned()
    }

    /// Read the calendar events in `[from, to]` (inclusive) as
    /// [`CalendarEventRef`]s — the identity and freshness a reconcile needs to
    /// compare Dravr's ledger against what is actually on the calendar.
    async fn list_calendar_events(
        &self,
        from: CivilDate,
        to: CivilDate,
    ) -> AppResult<Vec<CalendarEventRef>> {
        let _ = (from, to);
        Err(AppError::invalid_input(format!(
            "{} does not expose a training calendar",
            self.name()
        )))
    }

    /// `event` as [`Self::list_calendar_events`] listed it, with what the
    /// listing left out — its `external_id` and `updated_at` — read from the
    /// entry itself.
    ///
    /// The default returns `event` unchanged and calls nothing: a listing that
    /// already carries both (Intervals.icu, Wahoo) has nothing to add. A
    /// provider whose listing names identity only overrides this with one
    /// read of the entry; the reconciler calls it only for an entry it is
    /// about to update and for a listed entry that might be one its ledger
    /// lost, on a date the push writes, so the reads are paid on the dates a
    /// push writes, never across the window it lists.
    async fn calendar_event_detail(&self, event: CalendarEventRef) -> AppResult<CalendarEventRef> {
        Ok(event)
    }

    /// Create one calendar entry. Returns the provider-side event id.
    async fn push_planned_session(&self, session: &PlannedSession) -> AppResult<String> {
        let _ = session;
        Err(AppError::invalid_input(format!(
            "{} does not support pushing planned workouts",
            self.name()
        )))
    }

    /// Replace the content of the calendar entry `provider_event_id` with
    /// `session`, in place — the entry keeps its provider id.
    async fn update_planned_session(
        &self,
        provider_event_id: &str,
        session: &PlannedSession,
    ) -> AppResult<()> {
        let _ = (provider_event_id, session);
        Err(AppError::invalid_input(format!(
            "{} does not support updating planned workouts",
            self.name()
        )))
    }

    /// Delete the calendar entries named by provider id. Ids the provider no
    /// longer knows are ignored; returns how many entries the provider
    /// reports deleted.
    async fn delete_planned_sessions(&self, provider_event_ids: &[String]) -> AppResult<u64> {
        let _ = provider_event_ids;
        Err(AppError::invalid_input(format!(
            "{} does not support deleting planned workouts",
            self.name()
        )))
    }

    /// Record the planned session `session` names as done: one activity
    /// carrying what a person stated, paired with that session. Returns the
    /// provider's id for the activity. The same session recorded again
    /// updates that activity ([`CompletedSession::record_key`]).
    ///
    /// A provider whose calendar pairs planned sessions with activities and
    /// takes a manual activity (Intervals.icu) overrides this. Every other
    /// provider inherits the refusal.
    async fn record_completed_session(&self, session: &CompletedSession) -> AppResult<String> {
        let _ = session;
        Err(AppError::invalid_input(format!(
            "{} does not record a planned session as done",
            user_facing_name(self.name())
        )))
    }

    /// Write `activities`, recordings another of the athlete's services
    /// holds, onto this calendar as new activities, each paired with the
    /// planned session it names. Returns the provider's id for each, in
    /// order. The same recording imported again updates its activity
    /// ([`ImportedActivity::record_key`]).
    ///
    /// A provider whose calendar takes manual activities (Intervals.icu)
    /// overrides this. Every other provider inherits the refusal.
    async fn import_activities(&self, activities: &[ImportedActivity]) -> AppResult<Vec<String>> {
        let _ = activities;
        Err(AppError::invalid_input(format!(
            "{} does not take imported activities",
            user_facing_name(self.name())
        )))
    }

    // ── Workout library writes ───────────────────────────────────────────

    /// Save `session` as a workout in the connected account's own workout
    /// library, in its folder named `folder` (created when the library has
    /// none by that name), and say where it landed.
    ///
    /// The library is always the account's own: a provider built to read or
    /// write a coached athlete refuses. A workout already in the folder with
    /// the same name and content is reported as saved and not written again;
    /// nothing in the library is ever replaced or deleted.
    ///
    /// A provider whose descriptor declares
    /// [`ProviderCapabilities::WORKOUT_LIBRARY`](crate::spi::ProviderCapabilities::WORKOUT_LIBRARY)
    /// overrides this. Every other provider inherits the refusal.
    async fn save_library_workout(
        &self,
        session: &PlannedSession,
        folder: &str,
    ) -> AppResult<LibraryWorkoutRef> {
        let _ = (session, folder);
        Err(AppError::invalid_input(format!(
            "{} keeps no workout library Dravr can save to",
            user_facing_name(self.name())
        )))
    }
}

/// The refusal of a planned-workout read by a provider that has none.
///
/// Names the provider the way the athlete knows it — a session-read mirror's
/// backend slug (`sciotte_garmin`) never reaches a reply — so the agent can
/// say which account cannot answer instead of reporting an empty calendar.
#[must_use]
pub fn planned_workouts_unsupported(provider: &str) -> AppError {
    AppError::invalid_input(format!(
        "{} does not expose planned workouts",
        user_facing_name(provider)
    ))
}

/// The stream set of an activity its provider holds no samples for: zero
/// samples on every channel.
///
/// The answer a streams read gives when it reached the provider and the
/// provider has nothing — Strava's streams endpoint answering `404` for a
/// manual entry, or a stream set without a single channel, a session-read detail
/// whose route holds no coordinates. It is kept apart from `None`, a read
/// that never reached the samples, so a caller can tell "recorded no GPS"
/// from "could not read it just now".
#[must_use]
pub const fn no_recorded_samples() -> TimeSeriesData {
    TimeSeriesData {
        timestamps: Vec::new(),
        heart_rate: None,
        power: None,
        cadence: None,
        speed: None,
        altitude: None,
        temperature: None,
        gps_coordinates: None,
        distance: None,
        grade_smooth: None,
        moving: None,
    }
}

/// `values` without the samples `timed` marks as having no instant on the
/// time axis; an index past the end of `timed` is kept.
///
/// A provider's time stream carries no gap marker of its own, so a sample
/// whose offset is `null` has nowhere to stand. Dropping that index from
/// every channel keeps the channels aligned with `timestamps` without
/// inventing an instant for it.
#[cfg(any(feature = "provider-strava", feature = "provider-intervals-icu"))]
pub(crate) fn keep_timed<T>(values: Vec<T>, timed: &[bool]) -> Vec<T> {
    values
        .into_iter()
        .enumerate()
        .filter(|(index, _)| timed.get(*index).copied().unwrap_or(true))
        .map(|(_, value)| value)
        .collect()
}

/// How many samples a stream set carries: the longest of its time axis and
/// its channels.
///
/// `timestamps` holds seconds from the activity start, never sample
/// indices. A stream set whose provider served no time axis (a session-read route
/// track, a streams answer without its `time` stream) leaves `timestamps`
/// empty and keeps its channels as served, so its length is read from the
/// channels and every time-based consumer finds nothing to time.
#[must_use]
pub fn stream_sample_count(series: &TimeSeriesData) -> usize {
    [
        Some(series.timestamps.len()),
        series.heart_rate.as_ref().map(Vec::len),
        series.power.as_ref().map(Vec::len),
        series.cadence.as_ref().map(Vec::len),
        series.speed.as_ref().map(Vec::len),
        series.altitude.as_ref().map(Vec::len),
        series.temperature.as_ref().map(Vec::len),
        series.gps_coordinates.as_ref().map(Vec::len),
        series.distance.as_ref().map(Vec::len),
        series.grade_smooth.as_ref().map(Vec::len),
        series.moving.as_ref().map(Vec::len),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(0)
}

/// Provider factory for creating instances
pub trait ProviderFactory: Send + Sync {
    /// Create a new provider instance with the given configuration.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider cannot be constructed — e.g. the
    /// session-read providers parse an embedded session-read config that, while
    /// validated at build time, surfaces a structured error rather than panics.
    fn create(&self, config: ProviderConfig) -> AppResult<Box<dyn FitnessProvider>>;

    /// Get supported provider names
    fn supported_providers(&self) -> &'static [&'static str];

    /// How this provider reads a coached athlete through a coach's own
    /// credential, or `None` when it cannot be read on anyone's behalf.
    fn delegated_reads(&self) -> Option<&dyn DelegatedReads> {
        None
    }
}
