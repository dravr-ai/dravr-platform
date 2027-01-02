// ABOUTME: Core data models and types for the Pierre fitness API
// ABOUTME: Re-exports Activity, User, SportType and other fundamental data structures
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Data Models
//!
// NOTE: All `.clone()` calls in this module are Safe - they are necessary for:
// - HashMap key ownership for statistics aggregation (stage_type.clone())
// - Data structure ownership transfers across model boundaries
//!
//! This module contains the core data structures used throughout the Pierre MCP Server.
//! These models provide a unified representation of fitness data from various providers
//! like Strava and Garmin.
//!
//! ## Design Principles
//!
//! - **Provider Agnostic**: Models abstract away provider-specific differences
//! - **Extensible**: Optional fields accommodate different provider capabilities
//! - **Serializable**: All models support JSON serialization for MCP protocol
//! - **Type Safe**: Strong typing prevents common data handling errors
//!
//! ## Core Models
//!
//! - `Activity`: Represents a single fitness activity (run, ride, etc.)
//! - `Athlete`: User profile information
//! - `Stats`: Aggregated fitness statistics
//! - `SportType`: Enumeration of supported activity types

// Domain modules
pub mod a2a;
/// The names of the anchors a sentence words: a sport family's, or one of the
/// athlete's own no sport holds.
mod anchor_names;
mod athlete;
/// A cached activity row's key, and its place as it is served: id, name, and
/// whether the athlete gave the name.
pub mod athlete_place;
/// The difficulty-calibration interview's topic table and next-topic policy.
pub mod calibration;
/// How often the coach checks in with an athlete on its own (carnet#831).
pub mod check_in;
/// The athlete's tap answer to the day's check-in (carnet#1855).
pub mod check_in_answer;
/// Whether a served activity window is the whole truth for the window asked.
pub mod coverage;
/// A member's provider read through their group coach's session: the
/// `delegated_connections` row and its lifecycle vocabulary.
pub mod delegated_connection;
/// Endurance athlete dossier composed at read time from physiology, goals,
/// zones and nutrition slots.
pub mod dossier;
/// The athlete's gear ledger: declared shoes, per-activity attribution and
/// the default pair a new activity accrues to.
pub mod gear;
/// The profile-recorded window of an athlete's most recent fixed-list walk.
pub mod guided_window;
mod health;
mod invitation;
/// One outage of one LLM account, shared by every instance (carnet#2152)
pub mod llm_account;
/// Measured-vs-estimated provenance carried by a physiological value.
pub mod measurement;
/// Where one person is told about one room: the app, its chat app, or both (carnet#1860)
pub mod notification_door;
mod nutrition;
mod oauth;
/// Guided-flow state + the two next-topic policies (coverage, calibration list).
pub mod onboarding;
/// The canonical six fitness-adapted health pillars (single source of truth
/// for per-user context, pillar-tagged facts, and the OKF bundle).
pub mod pillar;
/// What a server-initiated agent post is for: its claim row's purpose.
pub mod platform_post;
/// What a provider says about the athlete beyond their activities: zones,
/// gear, all-time records, best efforts, weight (provider context).
pub mod provider_context;
mod provider_thresholds;
/// Which of the athlete's workouts the agent reacts to when one syncs (carnet#2022).
mod reaction_choice;
/// Where an activity's route geometry came from (summary polyline or streams).
pub mod route_geometry;
pub mod routine;
/// The season walk's topic table and next-topic policy.
pub mod season;
mod sender_locale;
mod sleep;
/// An athlete's physiology anchors per sport family, and the `AthleteAnchors`
/// the workout families resolve on.
pub mod sport_anchors;
/// The coarse sport family a provider sport type belongs to.
pub mod sport_family;
/// The athlete's anchor a session's targets are written on, as a plan week
/// stores it.
pub mod target_anchor;
mod tenant;
mod tool_selection;
/// Endurance daily training-state rollup (`DailyTrainingState`) backing
/// the `training_history` table and the training-history tools.
pub mod training_history;
/// The athlete's unit system (metric or imperial) and the one rule that resolves it.
pub mod units;
mod user;
/// Endurance calendar-ledger shapes (`PlannedSession`, `CalendarKey`,
/// `PrescribedWorkout`) backing the `prescribed_workouts` table; the workout
/// template itself is the periodization kernel's.
pub mod workout_template;
/// Endurance per-user training-zone boundaries (HR + power) and the
/// zone-distribution aggregate computed across one or more activities.
pub mod zones;

/// Data source and device tracking (from dravr-equilibre)
pub mod data_source;

/// Provider data freshness and refresh configuration
pub mod refresh;

// Activity and sport types come from dravr-cageux (canonical source)
pub use dravr_cageux::models::activity;
pub use dravr_cageux::models::activity::{
    Activity, ActivityBuilder, ActivityComment, ActivityTag, Feel, GearRef, HeartRateZone, Lap,
    PowerZone, SegmentEffort, Split, TagSource, TaggedBy, TimeSeriesData,
};
pub use dravr_cageux::models::sport;
pub use dravr_cageux::models::sport::SportType;
// A session a provider's calendar plans for the athlete, in the periodization
// grammar — read back from TrainingPeaks and Intervals.icu, from any calendar
// provider that declares the planned-workouts capability.
pub use dravr_cageux::models::planned_workout::{PlannedWorkout, PlannedWorkoutBuilder};
// Form banding lives in the sports-science engine (dravr-cageux) so every
// surface reads the same edges; see `FormBand` for why raw TSB is never banded.
pub use dravr_cageux::training_load::FormBand;

mod sport_profile;
pub use sport_profile::{sport_wire_label, SportProfile};

// Sleep domain
pub use sleep::{SleepSession, SleepStage, SleepStageType};

// Health domain
pub use health::{HealthMetrics, RecoveryMetrics};

// Data source domain (from dravr-equilibre)
pub use data_source::{DataSource, DeviceType};

// Provider data refresh domain
pub use refresh::{DataFreshness, ProviderFreshness, RefreshConfig, RefreshStatus};

// Stored health models for persistence (from dravr-equilibre)
pub use dravr_equilibre::{
    StoredDailyActivity, StoredHealthMetrics, StoredRecoveryMetrics, StoredSleepSession,
    SyncResult, SyncStatus,
};

// One record per night or date across providers, primary source first and
// each metric it lacks taken from the next source that has it. Only the
// record type: the merge itself is called in one place, the stored-health
// read chokepoint in pierre-services (carnet#1281).
pub use dravr_equilibre::{
    Merged, SleepStage as StoredSleepStage, SleepStageType as StoredSleepStageType,
};

// Nutrition domain
pub use nutrition::{FoodItem, MealEntry, MealType, NutritionLog};

// Athlete domain
pub use athlete::{ActiveStreak, Athlete, PeriodTotals, Stats};
pub use delegated_connection::{
    DelegatedConnection, DelegationEndReason, DelegationStatus, RosterAccess, RosterAthlete,
};
pub use reaction_choice::ReactionChoice;
pub use units::UnitSystem;

// Places of activities (carnet#1484)
pub use athlete_place::{CachedRowKey, PlaceRef, StoredHome};
pub use route_geometry::RouteGeometrySource;

pub use check_in::CheckInCadence;
pub use check_in_answer::{
    CheckInAnswer, CheckInAnswerKind, CheckInCard, CheckInDetail, CheckInPause, Energy, Legs,
    PainLevel, CHECK_IN_ANSWER_BLOCK_TYPE,
};
pub use notification_door::{
    DoorFacts, DoorReach, DoorRecord, DoorTopic, NotificationDoor, NotificationRoom,
    CHAT_ACTIVITY_QUIETS_APP,
};

// Physiology provenance domain
pub use anchor_names::{AnchorName, AthleteAnchorName};
pub use measurement::{
    AnchorOrigin, AnchorProvenance, AnchorStamp, MeasurementKind, MetricProvenance, ProfileVdot,
    ProvenancedValue, ThresholdProvenance, ThresholdStatedOn, ATHLETE_REPORTED_ORIGIN,
    COACH_STATED_ORIGIN,
};
pub use provider_thresholds::{ProviderThreshold, ProviderThresholds};
pub use sport_anchors::{AnchorUnit, HeldAnchors, ProfileTwin, SportAnchor, SportAnchorName};
pub use target_anchor::TargetAnchor;

// User domain
pub use invitation::{InvitationKind, PreApprovedEmail, UserInvitation};
pub use sender_locale::{locale_from_language_tag, whatsapp_sender_locale};
pub use user::{
    default_locale, locale_from_accept_language, normalize_email, page_locale, roster_display_name,
    supported_ui_locale, AdminRosterGrant, CoachingPersona, ColorScheme, PhysiologicalSex, User,
    UserId, UserPhysiologicalProfile, UserReference, UserReferenceKind, UserStatus,
    FEDERATED_ONLY_PASSWORD_HASH, SUPPORTED_LOCALES,
};

// Endurance zones + dossier + training-history + workout-template domain
pub use calibration::{CalibrationConditions, CalibrationTopic, LONG_SESSION_MIN};
pub use dossier::{Dossier, DossierFact};
pub use gear::{
    default_pair, parse_shoe_sport, shoe_sport_slug, ActivityGearKey, AthleteGear,
    AttributionSource, GearAttribution, GearDeclaration, GearKind,
    DEFAULT_SHOE_WARN_DISTANCE_METERS, MAX_GEAR_PER_ATHLETE,
};
pub use guided_window::GuidedWindow;
pub use onboarding::{
    CoverageMap, CoverageTarget, GuidedFlow, LoadSnapshot, OnboardingState, TopicSlug,
    TopicVisibility, WalkAudience, WalkEnd, COMPLETION_RELEASE_WINDOW_MINUTES, MAX_PROBE_ATTEMPTS,
};
pub use pillar::Pillar;
pub use platform_post::PostPurpose;
pub use routine::{
    ActivityFilter, BaselineGrant, BriefSettings, ConversationReach, CustomDraft, CustomRoutine,
    CustomSettings, DailyCap, DraftRefusal, GatePolicy, LeftOut, Review, Routine, RoutineKind,
    RoutineRun, RoutineScope, RoutineState, RoutineTrigger, RunOutcome, Schedule, Silence,
    TriggerKind, Weekdays, WhenCaught, BASELINE_NUDGE_HOUR, BREAK_BASELINE_PURPOSE,
    COMMITMENT_VERDICT_HOUR, EVENT_MIN_MINUTES, GROUP_DIGEST_HOUR, INSTRUCTION_CHARS,
    MAX_ACTIVE_CUSTOM_ROUTINES, MORNING_BRIEF_HOUR, NO_WAKE_BEFORE_HOUR, ROSTER_ROUTINE_ATHLETES,
    TITLE_MAX_CHARS,
};
pub use season::{SeasonConditions, SeasonTopic};
pub use sport_family::SportFamily;
pub use training_history::{DailyTrainingKey, DailyTrainingState};
pub use workout_template::{
    CalendarEventRef, CalendarEventSource, CalendarKey, CompletedSession, ImportedActivity,
    LibraryWorkoutRef, PlannedCalendar, PlannedSession, PlannedSessionKind, PrescribedWorkout,
    PushedEventPairing,
};
pub use zones::{HrZoneSet, PowerZoneSet, ZoneDistribution};

// Periodization kernel (dravr-cageux). The workout template and its intensity
// vocabulary live there, next to the flavours, season skeletons and selection
// table that reference them. The flat names stay resolvable at
// `pierre_core::models::X` so every platform crate keeps one import path for
// the types it used before the move; the module re-export reaches the rest.
/// The whole periodization kernel — every catalogue type (`Flavour`,
/// `SkeletonTemplate`, `SelectionTable`, `WorkoutParams`, `PhaseFit`,
/// `WorkoutFilter`, the vocabulary enums, `CatalogueError`) reachable as
/// `pierre_core::models::periodization::X`, so a platform crate never adds
/// its own `dravr-cageux` dependency to reach one.
pub use dravr_cageux::periodization;
pub use dravr_cageux::periodization::{
    FuelingProtocol, IntensityDistribution, RelativeIntensity, WorkoutStep, WorkoutTargetZones,
    WorkoutTemplate,
};

// OAuth domain
pub use oauth::{
    connection_needs_reauth, refresh_due, AuthRequest, AuthResponse, ConnectionStatus,
    ConnectionType, OAuthNotification, ProviderAccountRole, ProviderConnection, ReauthMark,
    StravaPoolApp, StravaSeatHolder, StravaSeatReclaimWarning, StravaTokenApp, UserOAuthApp,
    UserOAuthToken, UserSession, API_KEY_TOKEN_TYPE, PERMISSION_WITHDRAWN,
};

// OAuth client state for provider authorization flows
mod oauth_client;
pub use oauth_client::OAuthClientState;

// Tenant domain
pub use tenant::{
    ClientGrantStanding, LlmCredentialRecord, LlmCredentialSummary, OAuthClientGrant,
    StandingChild, StandingGrant, Tenant, TenantId, TenantOAuthCredentials,
};

// Tool selection domain
pub use tool_selection::{
    CategorySummary, EffectiveTool, SetToolOverrideRequest, TenantPlan, TenantToolOverride,
    ToolAvailabilitySummary, ToolCatalogEntry, ToolCategory, ToolEnablementSource,
};

// Step-up child grants: one-off T2 access under a live grant (carnet#1544 slice 4b)
mod child_grant;
pub use child_grant::{
    ChildGrant, HostProfileBasis, HostProfileClaim, PendingStepUpKind, StepUpResult, StepUpTerms,
    WriteChildGrant, AGENT_WRITE_SCOPE, HOST_PROFILE_CLAIM_MAX_AGE_SECS, OWNER_VERIFIED_ACR,
    PENDING_STEP_UP_TTL_SECS, STEP_UP_MAX_AGE_SECS,
};

// A consent grant's receipts (carnet#1544)
mod grant_receipt;
pub use grant_receipt::{
    details_member, GrantActor, GrantApproval, GrantEvent, GrantReceipt, OAuthGrantEvent,
    ReceiptApproval, StandingPolicyRef,
};

// An athlete's standing policies: renewals of a preset grant without the screen (carnet#1544)
mod standing_policy;
pub use standing_policy::OAuthStandingPolicy;

// OAuth 2.0 server persistence models
mod oauth2_server;
pub use oauth2_server::{
    DeviceAuthorization, OAuth2AuthCode, OAuth2Client, OAuth2ClientSweep, OAuth2PushedRequest,
    OAuth2RefreshToken, OAuth2State, PendingClientLimits, PendingClientStore, RegistrationOrigin,
};

// First-party refresh tokens — the credential a device holds between JWTs
mod session_refresh_token;
pub use session_refresh_token::SessionRefreshToken;

// Coach-access requests — a coach asks, an admin decides (carnet#738)
mod coach_access;
pub use coach_access::{
    normalize_decline_reason, CoachAccessRequest, CoachAccessStatus, DECLINE_REASON_MAX_CHARS,
};

// A coach's after-the-fact review of the agent's group replies (carnet#847)
mod coach_review;
pub use coach_review::{
    CoachReply, CoachReplyCorrection, CoachReplyFilter, CoachReplyFlag, CoachReplyReview,
    CoachReviewWeek, NewReplyCorrection, NewReplyFlag, ReplyFlagReason, ReplyReviewKind,
    ReplyReviewStamp,
};

// Signup codes — a shareable code that approves whoever enters it (carnet#1128)
mod signup_code;
pub use signup_code::{
    GroupInviteFunnelRow, GroupInviteHold, SignupCode, SignupCodeCohort, SignupCodeRedemption,
    SignupCodeSource,
};

// User cohorts — a named group an admin puts an account in, with an end date (carnet#2026)
mod user_cohort;
pub use user_cohort::{
    carried_cohort, last_day_of, start_of_cohort_day, until_from_date, PercentDiscount, UserCohort,
    UserCohortGrant, COHORT_END_ZONE,
};

// iOS App Attest keys — the installs of Dravr's iOS app that Apple attested
mod app_attest_key;
pub use app_attest_key::{AppAttestEnvironment, AppAttestKey};

// What an account pays for, and the tenant plan that buys
mod user_tier;
pub use user_tier::UserTier;

// User MCP token types for AI client authentication
mod user_mcp_token;
pub use user_mcp_token::{
    CreateUserMcpTokenRequest, UserMcpToken, UserMcpTokenCreated, UserMcpTokenInfo,
    ValidatedUserMcpToken,
};

// Chat conversation and message record types
mod conversation;
// A coach's quote of their athlete's group-room words (carnet#1249)
mod room_quote;
// A group member's data a stored row drew on, and how (carnet#1511 call 19)
pub mod carried_read;
pub use carried_read::{CarriedRead, CarriedReads, ReadWay, RowPlace};
pub use conversation::{
    is_in_app_channel, is_turn_marker_block, split_visuals, AddMessageParams, AgentRuntimeContext,
    AiConsentOffer, AnsweredBy, AnsweringAgent, ConversationLastMessage, ConversationPage,
    ConversationParticipant, ConversationRecord, ConversationSubject, ConversationSummary,
    ConversationTurnId, InputSource, MessageFeedbackRecord, MessagePage, MessageRecord,
    ParticipantRole, PersistedAction, PersistedReplyBlock, ThreadTopic, TurnOrigin,
    UpsertMessageFeedbackParams, ACTIONS_BLOCK_TYPE, AGENT_WELCOME_FINISH_REASON,
    AI_CONSENT_BLOCK_TYPE, CHANNEL_TYPE_API, CHANNEL_TYPE_MOBILE, CHANNEL_TYPE_WEB,
    COMMAND_FINISH_REASON, DIVIDER_FINISH_REASON, ENVELOPE_NOTICE_BLOCK_TYPE,
    FILTERED_REPLY_FINISH_REASON, GUARDIAN_DENIED_FINISH_REASON, NOTICE_FINISH_REASON,
    STOPPED_TURN_FINISH_REASON, STOP_CAVEAT_SEPARATOR, TRUNCATED_REPLY_FINISH_REASON,
    TURN_AUTHOR_BLOCK_TYPE, TURN_STOP_BLOCK_TYPE, UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON,
    WITHHELD_REPLY_FINISH_REASON,
};
pub use room_quote::{RoomQuote, ROOM_QUOTE_BLOCK_TYPE};
// Turn markers a stored row carries: a stop's state, a question answered privately (carnet#2048)
mod turn_marker;
pub use turn_marker::{
    AnswerTo, AskedPrivately, PrivateReach, StopState, ANSWER_TO_BLOCK_TYPE,
    ASKED_PRIVATELY_BLOCK_TYPE,
};

// API key types for authentication and rate limiting
mod api_key;
pub use api_key::{
    ApiKey, ApiKeyData, ApiKeyRequestDay, ApiKeyResponse, ApiKeyTier, ApiKeyUsage,
    ApiKeyUsageStats, CreateApiKeyRequest, CreateApiKeyRequestSimple, AGENT_TURN_ROUTE,
};

// A2A protocol data types
pub use a2a::{
    A2AClient, A2APushNotificationConfig, A2ASession, A2ATask, A2AUsage, A2AUsageStats, TaskStatus,
};

/// Usage, dashboard, and quota tracking types.
pub mod usage;

/// Tier-keyed quota configuration, one per account tier.
pub mod tier_quota;
pub use tier_quota::{
    SessionReadCap, SessionReadCaps, TierQuotaConfig, ATHLETE, ENTERPRISE, PROFESSIONAL,
    SESSION_READ_CAPS_CATEGORY, STARTER,
};

/// Stripe-backed subscription domain model.
pub mod subscription;
pub use subscription::{Subscription, SubscriptionStatus};
pub use usage::{
    CallOutcome, DelegatedRead, InsertLlmUsage, JwtMonthlyUsage, JwtUsage, LlmUsageAggregateRow,
    LlmUsageDailyRow, LlmUsageRecord, MonthlyLimitOverride, OutsideRead, OutsideReadKind,
    RequestLog, ToolUsage, TurnSummary, UsageAttribution, UsageCounterRecord, UsageOrigin,
    WindowUsage, DIRECT_TOOL_CALL_TYPE, TURN_SUMMARY_CALL_TYPE,
};

/// An agent package's training artefacts — flavour, skeleton, workouts — beside its prompt
pub mod agent_artefacts;
/// Agent (AI persona) data types for custom AI agent personas
pub mod agents;
pub use agent_artefacts::{
    sha256_hex, AgentArtefact, ArtefactKind, PackageArtefact, ParsedArtefact,
};
/// Mobility domain types for stretching and yoga
pub mod mobility;
pub use agents::{
    Agent, AgentAssignment, AgentCategory, AgentHandle, AgentListItem, AgentPrerequisites,
    AgentVersion, AgentVisibility, CreateAgentRequest, CreateSystemAgentRequest, ListAgentsFilter,
    PublishStatus, StoreAdminStats, UpdateAgentRequest,
};
/// Recipe data models for nutrition planning with training-aware meal timing (from dravr-cageux)
pub use dravr_cageux::models::recipes;
pub use mobility::{
    DifficultyLevel, ListStretchingFilter, ListYogaFilter, StretchingCategory, StretchingExercise,
    YogaCategory, YogaPose, YogaPoseType,
};
pub use recipes::{
    DietaryRestriction, IngredientUnit, MacroTargets, MealTiming, Recipe, RecipeConstraints,
    RecipeIngredient, SkillLevel, ValidatedNutrition,
};

/// Multi-channel messaging gateway types
pub mod messaging;

/// A coaching group's chat connected from the web app (carnet#1683), re-exported from [`groups`].
mod group_chat;
/// One entry of a group's room as one member reads it, re-exported from [`groups`].
mod group_room;
/// Coaching group models for multi-person AI coaching
pub mod groups;
/// Notification screen vocabulary — the app-side destinations a push notification names
pub mod notifications;
pub use groups::{
    CoachConsents, CoachingGroup, CreateGroupRequest, FreshMember, GroupAggregateStats,
    GroupContext, GroupHealthFlag, GroupInvite, GroupMember, GroupRole, GroupSummary,
    GroupSummaryBlock, GroupTranscriptEntry, GroupTrend, GroupWeeklyReport, HealthFlagSeverity,
    MemberFitnessSnapshot, MemberFlag, MemberSummaryCard, NewGroupTranscriptEntry,
    OvertrainingRiskLevel, SummaryDetailLevel, TranscriptSpeaker, UpdateGroupRequest,
};
pub use notifications::NotificationScreen;

/// Terms and privacy acceptance with the 16+ confirmation (carnet#1081)
pub mod legal_acceptance;
pub use legal_acceptance::{
    AccountOrigin, LegalAcceptance, LegalAcceptanceInput, LegalAcceptanceSource,
    LegalAcceptanceSurface, LegalAcceptedVersions, LegalRequirement, LegalStatus,
    LEGAL_ACCEPTANCE_ACTION, TERMS_NOT_ACCEPTED_REASON,
};

/// What's New: the product-updates email choice and the posts it announces (carnet#2015, carnet#2016)
pub mod whats_new;
pub use whats_new::{
    validate_whats_new_slug, IsoWeek, ProductUpdateConsentSource, ProductUpdateEmailFrequency,
    ProductUpdateLocaleGroup, ProductUpdatePreferences, ProductUpdateSurface, WhatsNewAudience,
    WhatsNewBroadcast, WhatsNewContent, WhatsNewCta, WhatsNewEntry, WhatsNewLocaleContent,
    WhatsNewPost, WhatsNewPostKind, WhatsNewSurface, WhatsNewWeight,
    PRODUCT_UPDATES_WORDING_VERSION, WHATS_NEW_CTA_DESTINATIONS,
};
