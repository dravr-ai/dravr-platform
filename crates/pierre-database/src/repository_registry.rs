// ABOUTME: Trait-object registry that holds Arc<dyn Repository> for every domain
// ABOUTME: Built once at startup from SQLite or PostgreSQL backend, eliminates runtime dispatch
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::fmt;
use std::sync::Arc;

#[cfg(feature = "postgresql")]
use crate::backends::postgres::PostgresDatabase;
use crate::database::Database as SqliteDatabase;
use crate::repositories::AgentArtefactRepository;
use crate::repositories::PendingStepUpRepository;
use crate::repositories::{
    A2ARepository, A2ATaskReaperRepository, AccountAccessRepository, AccountDeletionRepository,
    AccountResetRepository, ActivityBackfillJobRepository, ActivityCacheRepository,
    ActivityConversationRepository, ActivityRouteTrackRepository, ActivityStreamRepository,
    ActivityWriteIntentRepository, AdminAuditRepository, AdminFeedbackRepository, AdminRepository,
    AgentDraftsRepository, AgentWrittenRecordRepository, AgentsRepository, ApiKeyRepository,
    AppAttestKeyRepository, ArchiveErasureRepository, AthleteGearRepository,
    AthleteNoticeClaimRepository, AthletePlaceRepository, CalendarPreferenceRepository,
    CalendarSourceRepository, ChatRepository, CheckInAnswerRepository, CheckInPreferenceRepository,
    ClaimVerdictRepository, CoachAccessRequestRepository, CoachAttentionDismissalRepository,
    CoachDataReadRepository, CoachReplyReviewRepository, CoachingGroupRepository,
    CommitmentRepository, DailyActivityRepository, DataAccessRequestRepository,
    DataSourceRepository, DelegatedConnectionRepository, DossierRepository,
    EmailVerificationRepository, EngagementRepository, FeatureFlagsRepository,
    FederatedIdentityRepository, FeedbackMessageRepository, FirebaseIdentityDeletionRepository,
    FirstRunProgressRepository, FitnessConfigRepository, GarminPushInboxRepository,
    GrantMemberReadRepository, HarnessMemoryRepository, HealthRecordRepository,
    HealthSnapshotRepository, HomePreferencesRepository, HostProfileClaimRepository,
    ImpersonationRepository, ImportTombstoneRepository, LegalAcceptanceRepository,
    LlmAccountOutageRepository, LlmCredentialRepository, LlmUsageRepository, McpTaskRepository,
    MemoryExtractionJobRepository, MessagingRepository, MobilityRepository,
    NotificationDoorRepository, NotificationRepository, OAuth2ServerRepository,
    OAuthClientStateRepository, OAuthGrantEventRepository, OAuthStandingPolicyRepository,
    OAuthTokenRepository, OwnPlanChangeRepository, PasskeyCeremonyRepository,
    PasskeyEnrolmentLinkRepository, PasswordResetRepository, PeerDataReadRepository,
    PersonaDigestReturnRepository, PersonalBestRepository, PlanChangeEventRepository,
    PlatformPostClaimRepository, PlaybookRepository, PreApprovedEmailRepository,
    PrescribedWorkoutRepository, ProductUpdatesRepository, ProfileRepository,
    ProviderConnectionRepository, ProviderDataRepository, PushedDataRepository,
    ReactionPreferencesRepository, RecipeRepository, RecoveryRepository, ReplyLedgerRepository,
    ReplyOverageSettingsRepository, ResumableTurnRepository, RouteSummaryRepository,
    RoutineConsentRepository, RoutineRepository, RoutineRunRepository, SecurityRepository,
    SeederRepository, SelfServeSignupRepository, SessionLandingJobRepository,
    SessionRefreshTokenRepository, ShortLinkRepository, SignupCodeRepository,
    SignupCohortRepository, SleepRepository, StoreListingsRepository,
    StravaSeatReclaimWarningRepository, SubscriptionsRepository, SyncCursorRepository,
    SystemSettingsRepository, TenantRepository, ToolSelectionRepository, TrainingHistoryRepository,
    TrainingPlanRepository, UnitPreferencesRepository, UploadedActivityFileRepository,
    UsageCounterRepository, UsageRepository, UseCaseExposureRepository, UserCohortRepository,
    UserExportBundleRepository, UserExportRepository, UserInvitationRepository,
    UserMcpTokenRepository, UserOnboardingRepository, UserPasskeyRepository,
    UserPhysiologicalProfileRepository, UserRateLimitOverrideRepository, UserRepository,
    UserTierOverrideRepository, UserToolOverrideRepository, WeatherCacheRepository,
    WebsiteSignInTokenRepository, WhatsNewPostsRepository, WorkerRunRepository,
    WorkoutPreferencesRepository, WorkoutTemplateRepository,
};
use dravr_riviere::TimeSeriesStore;

/// Holds one `Arc<dyn Repository>` per domain trait.
///
/// Built by the [`Database`](crate::backends::factory::Database) handle when it
/// is constructed, via [`RepositoryRegistry::from_sqlite`] or
/// [`RepositoryRegistry::from_postgres`], and shared behind an `Arc` by every
/// clone of that handle. Consumers access repositories directly without
/// runtime enum dispatch.
pub struct RepositoryRegistry {
    /// User account CRUD and lookup
    pub users: Arc<dyn UserRepository>,
    /// User profile operations
    pub profiles: Arc<dyn ProfileRepository>,
    /// Admin token management
    pub admin: Arc<dyn AdminRepository>,
    /// API key CRUD and usage tracking
    pub api_keys: Arc<dyn ApiKeyRepository>,
    /// Chat conversation and message storage
    pub chat: Arc<dyn ChatRepository>,
    /// Agent persona management
    pub agents: Arc<dyn AgentsRepository>,
    /// Athlete commitments swept against real activity data
    pub commitments: Arc<dyn CommitmentRepository>,
    /// User fitness configuration
    pub fitness_config: Arc<dyn FitnessConfigRepository>,
    /// Admin impersonation sessions
    pub impersonation: Arc<dyn ImpersonationRepository>,
    /// LLM provider credential management
    pub llm_credentials: Arc<dyn LlmCredentialRepository>,
    /// LLM usage tracking for cost analysis
    pub llm_usage: Arc<dyn LlmUsageRepository>,
    /// Multi-channel messaging gateway
    pub messaging: Arc<dyn MessagingRepository>,
    /// Stretching exercises and yoga poses
    pub mobility: Arc<dyn MobilityRepository>,
    /// OAuth completion notifications
    pub notifications: Arc<dyn NotificationRepository>,
    /// `OAuth2` authorization server (clients, codes, tokens)
    pub oauth2_server: Arc<dyn OAuth2ServerRepository>,
    /// OAuth client state (CSRF protection)
    pub oauth_client_state: Arc<dyn OAuthClientStateRepository>,
    /// User OAuth provider tokens
    pub oauth_tokens: Arc<dyn OAuthTokenRepository>,
    /// The browser that chose an account's password, and the instant its earlier sessions end
    pub account_access: Arc<dyn AccountAccessRepository>,
    /// Email-verification token management
    pub email_verification: Arc<dyn EmailVerificationRepository>,
    /// The external sign-in identities (a Google account id) each account is reached by
    pub federated_identities: Arc<dyn FederatedIdentityRepository>,
    /// Password reset token management
    pub password_reset: Arc<dyn PasswordResetRepository>,
    /// The passkeys each person registered (carnet#1849)
    pub user_passkeys: Arc<dyn UserPasskeyRepository>,
    /// `WebAuthn` ceremonies in flight, each finished once (carnet#1849)
    pub passkey_ceremonies: Arc<dyn PasskeyCeremonyRepository>,
    /// The emailed passkey enrolment and recovery links, each redeemed once (carnet#1849)
    pub passkey_enrolment_links: Arc<dyn PasskeyEnrolmentLinkRepository>,
    /// The in-app step-up asks: written by a refusal an approval would cure,
    /// read and answered by the athlete in the Dravr app (carnet#1833)
    pub pending_step_ups: Arc<dyn PendingStepUpRepository>,
    /// Standing per-email pre-approvals consulted by the registration approval
    /// decision; managed by `pierre-cli user allow / disallow / list-allowed`
    pub pre_approved_emails: Arc<dyn PreApprovedEmailRepository>,
    /// Single-use magic links that open the members part of the dravr.ai docs
    pub website_sign_in_tokens: Arc<dyn WebsiteSignInTokenRepository>,
    /// Single-use invitations an admin mails to an address with no account
    pub user_invitations: Arc<dyn UserInvitationRepository>,
    /// Shareable codes an admin mints so whoever enters one is approved
    pub signup_codes: Arc<dyn SignupCodeRepository>,
    /// Accounts strangers' sign-up opened lately, which the hourly ceiling counts
    pub self_serve_signups: Arc<dyn SelfServeSignupRepository>,
    /// The new-user cohort: each account created in a window and its activation milestones
    pub signup_cohort: Arc<dyn SignupCohortRepository>,
    /// Provider connection tracking
    pub provider_connections: Arc<dyn ProviderConnectionRepository>,
    /// The calendar an athlete chose for Dravr's pushes (carnet#1393)
    pub calendar_preferences: Arc<dyn CalendarPreferenceRepository>,
    /// The personal calendars an athlete lets Dravr read (carnet#2035)
    pub calendar_sources: Arc<dyn CalendarSourceRepository>,
    /// The athlete's record of their human coach's reads of their data, purged
    /// after 12 months (carnet#1445)
    pub coach_data_reads: Arc<dyn CoachDataReadRepository>,
    /// A member's record of fellow group members reading their data under
    /// their peer consent, purged with the coach reads (carnet#1543)
    pub peer_data_reads: Arc<dyn PeerDataReadRepository>,
    /// The history of changes a coach and the thread's agent made to an
    /// athlete's plan in the coach's workspace (carnet#1815)
    pub plan_change_events: Arc<dyn PlanChangeEventRepository>,
    /// Recipe CRUD with nutrition
    pub recipes: Arc<dyn RecipeRepository>,
    /// RSA keypairs, key rotation, audit events
    pub security: Arc<dyn SecurityRepository>,
    /// First-party refresh tokens — the credential a device holds between JWTs
    pub session_refresh_tokens: Arc<dyn SessionRefreshTokenRepository>,
    /// iOS App Attest keys: the app installs Apple attested, and their counters
    pub app_attest_keys: Arc<dyn AppAttestKeyRepository>,
    /// Coach-access requests: a coach asks, an admin grants or declines
    pub coach_access_requests: Arc<dyn CoachAccessRequestRepository>,
    /// The athlete's statutory data access requests and the reminders the
    /// daily sweep claims on them (carnet#1646)
    pub data_access_requests: Arc<dyn DataAccessRequestRepository>,
    /// A coach's flags and corrections on the agent's group replies (carnet#847)
    pub coach_reply_reviews: Arc<dyn CoachReplyReviewRepository>,
    /// A coach's "Traité" on Coach Home attention reasons (carnet#1252)
    pub coach_attention_dismissals: Arc<dyn CoachAttentionDismissalRepository>,
    /// Seed-only database operations
    pub seeder: Arc<dyn SeederRepository>,
    /// Procedural coaching memory: learned `trigger -> intervention` playbooks + pending advice
    pub playbooks: Arc<dyn PlaybookRepository>,
    /// Agent-authored training plans: outline (macrocycle) + weekly microcycles
    pub training_plans: Arc<dyn TrainingPlanRepository>,
    /// URL shortener: `code` → `target_url` for `WhatsApp`-clickable chat links
    pub short_links: Arc<dyn ShortLinkRepository>,
    /// When each outside client's grant last read another member
    /// (carnet#1511 call 30)
    pub grant_member_reads: Arc<dyn GrantMemberReadRepository>,
    /// Warnings the Strava seat-reclaim sweeper sent before a reclaim
    pub strava_seat_reclaim_warnings: Arc<dyn StravaSeatReclaimWarningRepository>,
    /// Use-case starters each athlete was shown and tapped (carnet#828)
    pub use_case_exposures: Arc<dyn UseCaseExposureRepository>,
    /// The days each athlete met a first-run flow's done rule (carnet#1099)
    pub first_run_progress: Arc<dyn FirstRunProgressRepository>,
    /// All-time best efforts at the standard running distances, and the runs scanned for them
    pub personal_bests: Arc<dyn PersonalBestRepository>,
    /// The persona-held notifications each persona digest returned
    pub persona_digest_returns: Arc<dyn PersonaDigestReturnRepository>,
    /// The once-claims on the posts the coach makes to an athlete on its own initiative
    pub platform_post_claims: Arc<dyn PlatformPostClaimRepository>,
    /// How often the coach checks in with each athlete, as they chose it (carnet#831)
    pub check_in_preferences: Arc<dyn CheckInPreferenceRepository>,
    /// The check-in's tap answers, one per athlete and local day (carnet#1855)
    pub check_in_answers: Arc<dyn CheckInAnswerRepository>,
    /// Each person's notification door per room, and what was observed of
    /// them on the room's chat app (carnet#1860)
    pub notification_doors: Arc<dyn NotificationDoorRepository>,
    /// The notices an athlete is owed exactly once: claimed before they are
    /// sent, a question's answer recorded once (carnet#1858)
    pub athlete_notice_claims: Arc<dyn AthleteNoticeClaimRepository>,
    /// The dates of their own plan an athlete changed that their human coach
    /// is not told of yet (carnet#2216)
    pub own_plan_changes: Arc<dyn OwnPlanChangeRepository>,
    /// What makes the platform speak first, and when each fires next (ADR-036)
    pub routines: Arc<dyn RoutineRepository>,
    /// What each firing of a routine did, and the athletes a brief listed
    pub routine_runs: Arc<dyn RoutineRunRepository>,
    /// The unusual-break routine's switch and its consent receipts
    /// (carnet#1793): a grant or a withdrawal moves both in one transaction
    pub routine_consents: Arc<dyn RoutineConsentRepository>,
    /// The athletes' in-app feedback threads with the Dravr team (carnet#1235)
    pub feedback_messages: Arc<dyn FeedbackMessageRepository>,
    /// The T2–T3 health records imports and lab documents yield (carnet#1544)
    pub health_records: Arc<dyn HealthRecordRepository>,
    /// Outside clients' proposed records, pending the athlete's review (carnet#1544)
    pub agent_written_records: Arc<dyn AgentWrittenRecordRepository>,
    /// Durable per-user onboarding step completion state (server-driven onboarding flow)
    pub user_onboarding: Arc<dyn UserOnboardingRepository>,
    /// Store listings for agent marketplace
    pub store_listings: Arc<dyn StoreListingsRepository>,
    /// Tenant CRUD and user-tenant roles
    pub tenants: Arc<dyn TenantRepository>,
    /// Per-tenant MCP tool configuration
    pub tool_selection: Arc<dyn ToolSelectionRepository>,
    /// Usage analytics and statistics
    pub usage: Arc<dyn UsageRepository>,
    /// Rate-limiting usage counters
    pub usage_counters: Arc<dyn UsageCounterRepository>,
    /// User MCP token management
    pub user_mcp_tokens: Arc<dyn UserMcpTokenRepository>,
    /// Agent-to-Agent protocol
    pub a2a: Arc<dyn A2ARepository>,
    /// Coaching group CRUD, membership, and invites
    pub groups: Arc<dyn CoachingGroupRepository>,
    /// Data source (device/provider) tracking
    pub data_sources: Arc<dyn DataSourceRepository>,
    /// Sleep session persistence
    pub sleep: Arc<dyn SleepRepository>,
    /// Recovery metrics persistence
    pub recovery: Arc<dyn RecoveryRepository>,
    /// Health snapshot persistence
    pub health_snapshots: Arc<dyn HealthSnapshotRepository>,
    /// A day's activity totals persistence
    pub daily_activity: Arc<dyn DailyActivityRepository>,
    /// Sync cursor tracking for CDC-based incremental sync
    pub sync_cursors: Arc<dyn SyncCursorRepository>,
    /// Coaching harness memory (compaction, facts, sessions)
    pub memory: Arc<dyn HarnessMemoryRepository>,
    /// Claim verdicts from the bullshit detector pipeline
    pub claim_verdicts: Arc<dyn ClaimVerdictRepository>,
    /// MCP Tasks extension handles (io.modelcontextprotocol/tasks)
    pub mcp_tasks: Arc<dyn McpTaskRepository>,
    /// Messaging turns the shutdown drain handed off for another instance to answer
    pub resumable_turns: Arc<dyn ResumableTurnRepository>,
    /// When each periodic worker last ticked, so a schedule survives the process
    pub worker_runs: Arc<dyn WorkerRunRepository>,
    /// When each of the platform's LLM accounts ran out and came back
    pub llm_account_outages: Arc<dyn LlmAccountOutageRepository>,
    /// Post-turn memory extractions still owed, for the resume sweep
    pub memory_extraction_jobs: Arc<dyn MemoryExtractionJobRepository>,
    /// Historical activity backfills still owed, for the resume sweep
    pub activity_backfill_jobs: Arc<dyn ActivityBackfillJobRepository>,
    /// Walk steps' writes to the activity store, recorded before they land
    pub activity_write_intents: Arc<dyn ActivityWriteIntentRepository>,
    /// The A2A reaper's bulk fail of tasks a dead instance left non-terminal
    pub a2a_task_reaper: Arc<dyn A2ATaskReaperRepository>,
    /// Stripe-backed subscription rows (one per (tenant, `stripe_subscription`))
    pub subscriptions: Arc<dyn SubscriptionsRepository>,
    /// dravr-meteo persistent weather cache (geographic + hourly buckets)
    pub weather_cache: Arc<dyn WeatherCacheRepository>,
    /// The admin's key/value settings (`system_settings`), for code that
    /// holds the registry but no backend handle
    pub system_settings: Arc<dyn SystemSettingsRepository>,
    /// Endurance typed physiological profile (FTP, threshold pace, zones)
    pub user_physiological_profile: Arc<dyn UserPhysiologicalProfileRepository>,
    /// Endurance dossier composer (read-time aggregate from physiology /
    /// goals / zones / nutrition)
    pub dossier: Arc<dyn DossierRepository>,
    /// Endurance daily training-state rollups (CTL/ATL/TSB/ACWR/monotony/
    /// strain/`ramp_rate`/`daily_load`)
    pub training_history: Arc<dyn TrainingHistoryRepository>,
    /// Endurance cached GPX terrain + climbs per activity
    pub route_summaries: Arc<dyn RouteSummaryRepository>,
    /// Endurance prescribed-workout audit trail (one row per push to a provider calendar)
    pub prescribed_workouts: Arc<dyn PrescribedWorkoutRepository>,
    /// Endurance user-authored workout templates (the catalogue bank lives in TOML)
    pub workout_templates: Arc<dyn WorkoutTemplateRepository>,
    /// Agent package artefacts — the flavour, skeleton and workouts an agent ships beside its prompt
    pub agent_artefacts: Arc<dyn AgentArtefactRepository>,
    /// Continuous time-series points (`data_point_series` table). Implements
    /// riviere's `TimeSeriesStore`; backs the dravr-enforme write adapter.
    pub time_series_points: Arc<dyn TimeSeriesStore>,
    /// Delegated connections: a group member's provider read through the
    /// session of the group's human coach, proposed by the coach and
    /// confirmed by the member.
    pub delegated_connections: Arc<dyn DelegatedConnectionRepository>,
    /// Per-user rate-limit overrides (industry-standard exemption pattern).
    /// Row presence wins over `UserTier::monthly_limit()` in admin views and
    /// the rate-limit middleware.
    pub user_rate_limit_overrides: Arc<dyn UserRateLimitOverrideRepository>,
    /// Per-user admin tier override marker. Row presence makes the billing
    /// webhook skip `set_tier`/`set_plan` so a Stripe event cannot clobber a
    /// manual admin override.
    pub user_tier_overrides: Arc<dyn UserTierOverrideRepository>,
    /// Per-user cohort membership with an optional end (carnet#2026). It
    /// never touches `users.tier`: the quota check, checkout and analytics
    /// read it beside the tier.
    pub user_cohorts: Arc<dyn UserCohortRepository>,
    /// Which stored replies drew on whose monthly allowance (carnet#1062).
    /// Its write stores the reply too, in the same transaction.
    pub reply_ledger: Arc<dyn ReplyLedgerRepository>,
    /// Whether each payer's extra replies sell, where they bill and over
    /// which period (carnet#1062). Its writes take the payer's lock the
    /// ledger's count takes.
    pub reply_overage_settings: Arc<dyn ReplyOverageSettingsRepository>,
    /// Per-user choices Home's layout honours on every device
    pub home_preferences: Arc<dyn HomePreferencesRepository>,
    /// Each person's What's New email choice and its consent receipts
    pub product_updates: Arc<dyn ProductUpdatesRepository>,
    /// Each person's terms and privacy acceptance and its receipts (carnet#1081)
    pub legal_acceptances: Arc<dyn LegalAcceptanceRepository>,
    /// The published What's New posts, newest first
    pub whats_new_posts: Arc<dyn WhatsNewPostsRepository>,
    /// An athlete's own rows, a page at a time, for the portable data export
    pub user_export: Arc<dyn UserExportRepository>,
    /// The unit system each athlete chose in Settings; metric when none (carnet#835, carnet#1044)
    pub unit_preferences: Arc<dyn UnitPreferencesRepository>,
    /// Per-user choices about the workouts Dravr writes to a provider calendar;
    /// the Dravr credit on when none (carnet#2019)
    pub workout_preferences: Arc<dyn WorkoutPreferencesRepository>,
    /// Which of the athlete's workouts the agent reacts to when one syncs;
    /// key sessions only when none (carnet#2022)
    pub reaction_preferences: Arc<dyn ReactionPreferencesRepository>,
    /// The athlete's gear ledger: declared shoes and per-activity attribution
    pub athlete_gear: Arc<dyn AthleteGearRepository>,
    /// Per-user admin tool override. Row presence force-enables/disables a
    /// single MCP tool for one user, overlaid above the tenant tool-selection
    /// computation (below `PIERRE_DISABLED_TOOLS`, above plan + tenant override).
    pub user_tool_overrides: Arc<dyn UserToolOverrideRepository>,
    /// Runtime feature-flag storage. Backs `/api/me/features` and the admin
    /// per-tenant/per-user toggle endpoints.
    pub feature_flags: Arc<dyn FeatureFlagsRepository>,
    /// Deleted accounts whose imported history dravr-barrage still holds:
    /// written by the account delete, drained by the erasure sweep.
    pub archive_erasures: Arc<dyn ArchiveErasureRepository>,
    /// A consent grant's receipts: written by the grant writes, logged and
    /// signed by the `record_log` worker, read by the athlete.
    pub oauth_grant_events: Arc<dyn OAuthGrantEventRepository>,
    /// An athlete's standing policies ("always allow this app this preset"):
    /// written by the consent screen, read where it would be skipped.
    pub oauth_standing_policies: Arc<dyn OAuthStandingPolicyRepository>,
    /// The per-request Host Profile claims a step-up of a client with no
    /// metadata document stands on: written by `/mcp`, read at approval.
    pub host_profile_claims: Arc<dyn HostProfileClaimRepository>,
    /// Firebase identities still to delete at Google after their account
    /// went: written by the account delete, drained by its post-commit call
    /// and the retry sweep.
    pub firebase_identity_deletions: Arc<dyn FirebaseIdentityDeletionRepository>,
    /// Every batch Garmin pushes, written before the route answers and
    /// worked through under a lease, so a push outlives the instance that
    /// received it.
    pub garmin_push_inbox: Arc<dyn GarminPushInboxRepository>,
    /// Each workout a live write landed, recorded before the write returns
    /// and run as its own delivery, so the reaction to it outlives the
    /// instance that saw it land (carnet#1352).
    pub session_landing_jobs: Arc<dyn SessionLandingJobRepository>,
    /// Writes for data a provider pushes out of order: newest receipt wins,
    /// day rows merge, one-shot files are kept until their samples land.
    pub pushed_data: Arc<dyn PushedDataRepository>,
    /// An account deletion in one transaction with its hash-chained receipt,
    /// and the receipt chain an admin verifies.
    pub account_deletion: Arc<dyn AccountDeletionRepository>,
    /// A whole-account reset in one transaction: every row the account owns
    /// wiped, the account and its sign-in kept, no tombstone and no receipt.
    pub account_reset: Arc<dyn AccountResetRepository>,
    /// Tombstones of deleted accounts' provider accounts and emails: written
    /// by the account deletion, read by every door that would import them.
    pub import_tombstones: Arc<dyn ImportTombstoneRepository>,
    /// Parked actions awaiting their owner: the agent drafts of `/agent create`.
    pub agent_drafts: Arc<dyn AgentDraftsRepository>,
    /// The admin audit trail: one row per admin write through the admin
    /// API, or `pierre-cli` straight to the database (carnet#1391).
    pub admin_audit: Arc<dyn AdminAuditRepository>,
    /// What athletes told the team, as the admin Feedback screen reads it.
    pub admin_feedback: Arc<dyn AdminFeedbackRepository>,
    /// The admin Engagement screen's reads, each in one admin scope.
    pub engagement: Arc<dyn EngagementRepository>,
    /// Provider-agnostic activity cache. Backs stale-while-revalidate reads on
    /// the chat path so a slow session read (Garmin's) or redundant API call
    /// never blocks a turn.
    pub activity_cache: Arc<dyn ActivityCacheRepository>,
    /// One stored route read per activity, so each activity's geometry costs
    /// at most one provider read.
    pub activity_route_tracks: Arc<dyn ActivityRouteTrackRepository>,
    /// The places an athlete trains from, clustered from trimmed starts by
    /// the places worker and named by the athlete.
    pub athlete_places: Arc<dyn AthletePlaceRepository>,
    /// The one per-activity sample store (pushed, uploaded or imported
    /// samples), kept apart from the cached row every list read deserializes.
    pub activity_streams: Arc<dyn ActivityStreamRepository>,
    /// The thread each activity's view opened, so reopening the activity on
    /// any device resumes it.
    pub activity_conversations: Arc<dyn ActivityConversationRepository>,
    /// The `.fit` files athletes uploaded: the record behind every
    /// activity cached under the `upload` key (carnet#818).
    pub uploaded_activity_files: Arc<dyn UploadedActivityFileRepository>,
    /// The durable state of the athletes' originals bundles: building, ready
    /// or failed, until they expire (carnet#1541).
    pub user_export_bundles: Arc<dyn UserExportBundleRepository>,
    /// Deletes every row one provider contributed: one user's on disconnect,
    /// every tenant's on the admin's termination purge.
    pub provider_data: Arc<dyn ProviderDataRepository>,
}

impl fmt::Debug for RepositoryRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RepositoryRegistry").finish_non_exhaustive()
    }
}

impl RepositoryRegistry {
    /// Build the registry from a `SQLite` database.
    ///
    /// The `Database` struct implements every repository trait directly,
    /// so a single `Arc<Database>` is cloned into each slot.
    #[must_use]
    pub fn from_sqlite(db: Arc<SqliteDatabase>) -> Self {
        Self {
            users: db.clone(),
            profiles: db.clone(),
            admin: db.clone(),
            api_keys: db.clone(),
            chat: db.clone(),
            agents: db.clone(),
            commitments: db.clone(),
            fitness_config: db.clone(),
            impersonation: db.clone(),
            llm_credentials: db.clone(),
            llm_usage: db.clone(),
            messaging: db.clone(),
            mobility: db.clone(),
            notifications: db.clone(),
            oauth2_server: db.clone(),
            oauth_client_state: db.clone(),
            oauth_tokens: db.clone(),
            account_access: db.clone(),
            email_verification: db.clone(),
            password_reset: db.clone(),
            user_passkeys: db.clone(),
            passkey_ceremonies: db.clone(),
            passkey_enrolment_links: db.clone(),
            pending_step_ups: db.clone(),
            pre_approved_emails: db.clone(),
            federated_identities: db.clone(),
            website_sign_in_tokens: db.clone(),
            user_invitations: db.clone(),
            signup_codes: db.clone(),
            self_serve_signups: db.clone(),
            signup_cohort: db.clone(),
            provider_connections: db.clone(),
            calendar_preferences: db.clone(),
            calendar_sources: db.clone(),
            coach_data_reads: db.clone(),
            peer_data_reads: db.clone(),
            plan_change_events: db.clone(),
            recipes: db.clone(),
            security: db.clone(),
            session_refresh_tokens: db.clone(),
            app_attest_keys: db.clone(),
            coach_access_requests: db.clone(),
            data_access_requests: db.clone(),
            coach_reply_reviews: db.clone(),
            coach_attention_dismissals: db.clone(),
            seeder: db.clone(),
            playbooks: db.clone(),
            training_plans: db.clone(),
            short_links: db.clone(),
            grant_member_reads: db.clone(),
            strava_seat_reclaim_warnings: db.clone(),
            use_case_exposures: db.clone(),
            first_run_progress: db.clone(),
            personal_bests: db.clone(),
            persona_digest_returns: db.clone(),
            platform_post_claims: db.clone(),
            check_in_preferences: db.clone(),
            check_in_answers: db.clone(),
            notification_doors: db.clone(),
            athlete_notice_claims: db.clone(),
            own_plan_changes: db.clone(),
            routines: db.clone(),
            routine_runs: db.clone(),
            routine_consents: db.clone(),
            feedback_messages: db.clone(),
            health_records: db.clone(),
            agent_written_records: db.clone(),
            user_onboarding: db.clone(),
            store_listings: db.clone(),
            tenants: db.clone(),
            tool_selection: db.clone(),
            usage: db.clone(),
            usage_counters: db.clone(),
            user_mcp_tokens: db.clone(),
            a2a: db.clone(),
            groups: db.clone(),
            data_sources: db.clone(),
            sleep: db.clone(),
            recovery: db.clone(),
            health_snapshots: db.clone(),
            daily_activity: db.clone(),
            sync_cursors: db.clone(),
            memory: db.clone(),
            claim_verdicts: db.clone(),
            mcp_tasks: db.clone(),
            resumable_turns: db.clone(),
            worker_runs: db.clone(),
            llm_account_outages: db.clone(),
            memory_extraction_jobs: db.clone(),
            activity_backfill_jobs: db.clone(),
            activity_write_intents: db.clone(),
            a2a_task_reaper: db.clone(),
            subscriptions: db.clone(),
            weather_cache: db.clone(),
            system_settings: db.clone(),
            user_physiological_profile: db.clone(),
            dossier: db.clone(),
            training_history: db.clone(),
            route_summaries: db.clone(),
            prescribed_workouts: db.clone(),
            workout_templates: db.clone(),
            agent_artefacts: db.clone(),
            time_series_points: db.clone(),
            delegated_connections: db.clone(),
            user_rate_limit_overrides: db.clone(),
            user_tier_overrides: db.clone(),
            user_cohorts: db.clone(),
            reply_ledger: db.clone(),
            reply_overage_settings: db.clone(),
            home_preferences: db.clone(),
            product_updates: db.clone(),
            legal_acceptances: db.clone(),
            whats_new_posts: db.clone(),
            user_export: db.clone(),
            unit_preferences: db.clone(),
            workout_preferences: db.clone(),
            reaction_preferences: db.clone(),
            athlete_gear: db.clone(),
            user_tool_overrides: db.clone(),
            activity_cache: db.clone(),
            activity_route_tracks: db.clone(),
            athlete_places: db.clone(),
            activity_streams: db.clone(),
            activity_conversations: db.clone(),
            uploaded_activity_files: db.clone(),
            user_export_bundles: db.clone(),
            provider_data: db.clone(),
            feature_flags: db.clone(),
            archive_erasures: db.clone(),
            oauth_grant_events: db.clone(),
            oauth_standing_policies: db.clone(),
            host_profile_claims: db.clone(),
            firebase_identity_deletions: db.clone(),
            garmin_push_inbox: db.clone(),
            session_landing_jobs: db.clone(),
            pushed_data: db.clone(),
            account_deletion: db.clone(),
            account_reset: db.clone(),
            import_tombstones: db.clone(),
            admin_audit: db.clone(),
            admin_feedback: db.clone(),
            engagement: db.clone(),
            agent_drafts: db,
        }
    }

    /// Build the registry from a `PostgreSQL` database.
    #[cfg(feature = "postgresql")]
    #[must_use]
    pub fn from_postgres(db: Arc<PostgresDatabase>) -> Self {
        Self {
            users: db.clone(),
            profiles: db.clone(),
            admin: db.clone(),
            api_keys: db.clone(),
            chat: db.clone(),
            agents: db.clone(),
            commitments: db.clone(),
            fitness_config: db.clone(),
            impersonation: db.clone(),
            llm_credentials: db.clone(),
            llm_usage: db.clone(),
            messaging: db.clone(),
            mobility: db.clone(),
            notifications: db.clone(),
            oauth2_server: db.clone(),
            oauth_client_state: db.clone(),
            oauth_tokens: db.clone(),
            account_access: db.clone(),
            email_verification: db.clone(),
            password_reset: db.clone(),
            user_passkeys: db.clone(),
            passkey_ceremonies: db.clone(),
            passkey_enrolment_links: db.clone(),
            pending_step_ups: db.clone(),
            pre_approved_emails: db.clone(),
            federated_identities: db.clone(),
            website_sign_in_tokens: db.clone(),
            user_invitations: db.clone(),
            signup_codes: db.clone(),
            self_serve_signups: db.clone(),
            signup_cohort: db.clone(),
            provider_connections: db.clone(),
            calendar_preferences: db.clone(),
            calendar_sources: db.clone(),
            coach_data_reads: db.clone(),
            peer_data_reads: db.clone(),
            plan_change_events: db.clone(),
            recipes: db.clone(),
            security: db.clone(),
            session_refresh_tokens: db.clone(),
            app_attest_keys: db.clone(),
            coach_access_requests: db.clone(),
            data_access_requests: db.clone(),
            coach_reply_reviews: db.clone(),
            coach_attention_dismissals: db.clone(),
            seeder: db.clone(),
            playbooks: db.clone(),
            training_plans: db.clone(),
            short_links: db.clone(),
            grant_member_reads: db.clone(),
            strava_seat_reclaim_warnings: db.clone(),
            use_case_exposures: db.clone(),
            first_run_progress: db.clone(),
            personal_bests: db.clone(),
            persona_digest_returns: db.clone(),
            platform_post_claims: db.clone(),
            check_in_preferences: db.clone(),
            check_in_answers: db.clone(),
            notification_doors: db.clone(),
            athlete_notice_claims: db.clone(),
            own_plan_changes: db.clone(),
            routines: db.clone(),
            routine_runs: db.clone(),
            routine_consents: db.clone(),
            feedback_messages: db.clone(),
            health_records: db.clone(),
            agent_written_records: db.clone(),
            user_onboarding: db.clone(),
            store_listings: db.clone(),
            tenants: db.clone(),
            tool_selection: db.clone(),
            usage: db.clone(),
            usage_counters: db.clone(),
            user_mcp_tokens: db.clone(),
            a2a: db.clone(),
            groups: db.clone(),
            data_sources: db.clone(),
            sleep: db.clone(),
            recovery: db.clone(),
            health_snapshots: db.clone(),
            daily_activity: db.clone(),
            sync_cursors: db.clone(),
            memory: db.clone(),
            claim_verdicts: db.clone(),
            mcp_tasks: db.clone(),
            resumable_turns: db.clone(),
            worker_runs: db.clone(),
            llm_account_outages: db.clone(),
            memory_extraction_jobs: db.clone(),
            activity_backfill_jobs: db.clone(),
            activity_write_intents: db.clone(),
            a2a_task_reaper: db.clone(),
            subscriptions: db.clone(),
            weather_cache: db.clone(),
            system_settings: db.clone(),
            user_physiological_profile: db.clone(),
            dossier: db.clone(),
            training_history: db.clone(),
            route_summaries: db.clone(),
            prescribed_workouts: db.clone(),
            workout_templates: db.clone(),
            agent_artefacts: db.clone(),
            time_series_points: db.clone(),
            delegated_connections: db.clone(),
            user_rate_limit_overrides: db.clone(),
            user_tier_overrides: db.clone(),
            user_cohorts: db.clone(),
            reply_ledger: db.clone(),
            reply_overage_settings: db.clone(),
            home_preferences: db.clone(),
            product_updates: db.clone(),
            legal_acceptances: db.clone(),
            whats_new_posts: db.clone(),
            user_export: db.clone(),
            unit_preferences: db.clone(),
            workout_preferences: db.clone(),
            reaction_preferences: db.clone(),
            athlete_gear: db.clone(),
            user_tool_overrides: db.clone(),
            activity_cache: db.clone(),
            activity_route_tracks: db.clone(),
            athlete_places: db.clone(),
            activity_streams: db.clone(),
            activity_conversations: db.clone(),
            uploaded_activity_files: db.clone(),
            user_export_bundles: db.clone(),
            provider_data: db.clone(),
            feature_flags: db.clone(),
            archive_erasures: db.clone(),
            oauth_grant_events: db.clone(),
            oauth_standing_policies: db.clone(),
            host_profile_claims: db.clone(),
            firebase_identity_deletions: db.clone(),
            garmin_push_inbox: db.clone(),
            session_landing_jobs: db.clone(),
            pushed_data: db.clone(),
            account_deletion: db.clone(),
            account_reset: db.clone(),
            import_tombstones: db.clone(),
            admin_audit: db.clone(),
            admin_feedback: db.clone(),
            engagement: db.clone(),
            agent_drafts: db,
        }
    }
}
