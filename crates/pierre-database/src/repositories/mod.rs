// ABOUTME: Repository module — re-exports the per-domain repository traits and types
// ABOUTME: Per-domain files were split out of the original 3500-line repositories.rs (Finding B)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Repository traits for agent-to-agent (`A2A`) protocol persistence.
pub mod a2a;
/// The one `A2ARepository` body, emitted per backend.
pub(crate) mod a2a_backend;
/// Repository trait for the A2A reaper's bulk fail (one statement, written once).
pub mod a2a_task_reaper;
/// Repository trait for the browser that chose an account's password, and its session cut-off.
pub mod account_access;
/// An account deletion in one transaction, with its hash-chained receipt and the chain's verifier.
pub mod account_deletion;
/// A whole-account reset in one transaction: every owned row wiped, the account and its sign-in kept.
pub mod account_reset;
/// Repository trait for historical activity backfills still owed (resumed by a sweep).
pub mod activity_backfill_jobs;
/// Repository traits for the provider-agnostic activity cache (stale-while-revalidate).
pub mod activity_cache;
/// `ActivityConversationRepository`: the thread each activity's view opened.
pub mod activity_conversations;
/// `ActivityRouteTrackRepository`: one stored route read per activity.
pub mod activity_route_tracks;
/// `ActivityStreamRepository`: the one per-activity sample store (pushed, uploaded or imported samples).
pub mod activity_streams;
/// Walk steps' writes to the activity store, recorded before they land, until settled.
pub mod activity_write_intents;
/// Repository traits for admin tokens and admin overrides.
pub mod admin;
/// The admin audit trail: one row per admin write (carnet#1391).
pub mod admin_audit;
/// The admin Feedback screen's scoped reads over both kinds of athlete feedback.
pub mod admin_feedback;
/// What a user write does, in its own transaction, to the credentials an account holds as an admin.
pub(crate) mod admin_standing;
/// Repository trait for agent package artefacts (flavour, skeleton, workouts beside an agent's prompt).
pub mod agent_artefacts;
/// Repository trait for the agent drafts `/agent create` parks for `/confirm` and `/deny`.
pub mod agent_drafts;
/// The agent row decoders both backends share, emitted per backend.
pub(crate) mod agent_rows;
/// Outside clients' proposed records, pending the athlete's review (carnet#1544)
pub mod agent_written_records;
/// Repository traits for the agents catalogue and coaching groups.
pub mod agents;
/// The one `AgentsRepository` body, emitted per backend.
pub(crate) mod agents_backend;
/// The inherent helpers the `AgentsRepository` bodies share, emitted per backend.
pub(crate) mod agents_helpers_backend;
/// The fork and delete bodies of `AgentsRepository`, emitted per backend.
pub(crate) mod agents_lifecycle_backend;
/// Shared statements, row decode and body for API-key and JWT usage accounting both backends serve.
pub mod analytics;
/// Repository trait for API keys.
pub mod api_keys;
/// Repository trait and shared body for iOS App Attest keys.
pub mod app_attest_keys;
/// The outbox of deleted accounts whose imported history dravr-barrage still holds.
pub mod archive_erasures;
/// Repository trait, statements and shared body for the athlete's gear ledger (carnet#711).
pub mod athlete_gear;
/// Repository trait for the notices an athlete is owed exactly once (carnet#1858).
pub mod athlete_notice_claims;
/// `AthletePlaceRepository`: the places an athlete trains from, clustered from trimmed starts.
pub mod athlete_places;
/// Repository trait and shared body for the calendar an athlete chose for Dravr's pushes (carnet#1393).
pub mod calendar_preferences;
/// Repository trait and shared body for the personal calendars an athlete lets Dravr read (carnet#2035).
pub mod calendar_sources;
/// Repository traits for chat conversation persistence.
pub mod chat;
/// A conversation archived by `/reset` and reactivated: its statements and the bodies behind them.
pub(crate) mod chat_archive;
pub(crate) mod chat_backend;
/// A user's conversation slots: the decision under the owner slot lock, and the insert.
pub(crate) mod chat_conversation_slot;
/// A conversation its owner deletes, outright or only while empty: its statements and the bodies behind them.
pub(crate) mod chat_delete;
/// A participant's thumbs on one reply: its statements and the bodies behind them.
pub(crate) mod chat_feedback;
/// A participant's page of conversations and its total: the list statements.
pub(crate) mod chat_list;
/// A thread's rows about a group member: the prompt read that keeps only the readable ones.
pub(crate) mod chat_member_rows;
/// A chat row written with the members it is about, in one transaction (carnet#1422).
pub(crate) mod chat_message_write;
/// An owner's personal and plan threads: their reads and designations (carnet#840, carnet#1841).
pub(crate) mod chat_owner_threads;
/// Who belongs to a conversation: its membership statements and the bodies behind them.
pub(crate) mod chat_participants;
/// A participant's read marker moved, and the coach's unread rooms (carnet#1988).
pub(crate) mod chat_read_marker;
/// The row parsers `chat_backend` emits per backend.
pub(crate) mod chat_rows;
/// A stopped notice gaining the envelope notice its turn's writes earned.
pub(crate) mod chat_stop_notice;
/// A coach's thread bound to one athlete: its row, statements and open attempt.
pub mod chat_subject;
/// A thread read in windows, and the topics its dividers open.
pub(crate) mod chat_windows;
/// Repository trait for the check-in's tap answers (carnet#1855).
pub mod check_in_answers;
/// Repository trait for the check-in cadence each athlete chose.
pub mod check_in_preferences;
/// Statements and decoders for the blind-grading pool of claim verdicts.
pub mod claim_verdict_grading;
/// Repository traits for claim verdict (bullshit detector) persistence.
pub mod claim_verdicts;
/// Repository trait and shared body for coach-access requests (carnet#738).
pub mod coach_access_requests;
/// What a member answers about their coach's AI assistant (carnet#1511): its repository trait and shared body.
pub mod coach_assistant;
/// Repository trait and shared body for a coach's "Traité" on Coach Home attention reasons (carnet#1252).
pub mod coach_attention_dismissals;
/// The athlete's record of their human coach's reads of their data (carnet#1445).
pub mod coach_data_reads;
/// Repository trait and shared body for a coach's review of the agent's group replies (carnet#847).
pub mod coach_reply_reviews;
/// Shared statements, row decoders and body for coaching groups, members, invites and the transcript.
pub mod coaching_groups;
/// Repository trait for athlete commitments swept against real activity data.
pub mod commitments;
/// Repository trait and shared body for the athlete's statutory data access requests (carnet#1646).
pub mod data_access_requests;
/// Repository traits for data source registration persistence.
pub mod data_source;
/// Repository trait, shared statements and body for delegated connections: a member's provider read through their group coach.
pub mod delegated_connections;
/// Shared statements and body for email-verification tokens.
pub mod email_verification_tokens;
/// Repository trait and body for the admin Engagement screen's scoped reads.
pub mod engagement;
/// Repository traits for feature-flag tenant defaults + per-user overrides.
pub mod feature_flags;
/// Repository trait, statements and body for the external sign-in identities each account is reached by.
pub mod federated_identities;
/// Repository trait for the in-app feedback thread with the Dravr team (carnet#1235).
pub mod feedback_messages;
/// The outbox of Firebase identities still to delete at Google after their account went.
pub mod firebase_identity_deletions;
/// Repository trait for the days each athlete met a first-run flow's done rule (carnet#1099).
pub mod first_run_progress;
/// Repository traits for fitness configuration persistence.
pub mod fitness_config;
/// `GarminPushInboxRepository`: every batch Garmin pushes, written before the 200.
pub mod garmin_push_inbox;
/// A consent grant's receipts: the `record_log` worker's outbox, the athlete's grant history.
pub mod grant_events;
/// Repository trait for when an outside client's grant last read another member (carnet#1511 call 30).
pub mod grant_member_reads;
/// Connecting a group to a messaging chat from the web app (carnet#1683): its repository trait and shared body.
pub mod group_chat_connect;
/// Shared statements for a group's weekly digest lease, run by the coaching-group repository body.
pub(crate) mod group_digest_sql;
pub use group_digest_sql::DigestClaim;
/// Shared statements for group invites, run by the coaching-group repository body.
pub(crate) mod group_invite_sql;
/// Shared statements for group memberships, run by the coaching-group repository body.
pub(crate) mod group_member_sql;
/// Shared statements for a coaching group's room transcript.
pub(crate) mod group_transcript;
/// Repository traits for coaching harness memory (Tier 0 foundations).
pub mod harness_memory;
/// Repository traits for health, sleep, recovery, time-series persistence and sync cursors.
pub mod health;
/// Shared statements, row decoders and body for data sources, sleep, recovery and health snapshots.
pub mod health_persistence;
/// The T2–T3 health records an import or a lab document yields (carnet#1544).
pub mod health_records;
/// The per-request Host Profile claims a step-up of a client with no metadata document stands on (carnet#1544).
pub mod host_profile_claims;
/// Repository trait, statements and shared body for admin impersonation sessions.
pub mod impersonation;
/// Tombstones of a deleted account's provider accounts and email, by hash, refused until cleared.
pub mod import_tombstones;
/// Repository trait, statements and shared body for each person's terms and privacy acceptance.
pub mod legal_acceptance;
/// The one consume body every selector.verifier link token shares.
pub(crate) mod link_token_consume;
/// How each backend stores a list-of-strings column.
pub(crate) mod list_columns;
/// Repository trait, statements and shared body for LLM account outages.
pub mod llm_account_outages;
/// Shared statements and body for tenant and user LLM provider credentials.
pub mod llm_credentials;
/// Shared statements, row decode and body for the LLM usage rows both backends serve.
pub mod llm_usage;
/// Repository trait for MCP Tasks extension handle persistence.
pub mod mcp_tasks;
/// Shared body of the coaching harness memory repository.
pub mod memory;
/// Repository trait for post-turn memory extractions still owed (resumed by a sweep).
pub mod memory_extraction_jobs;
/// Repository traits for inbound/outbound messaging channel persistence.
pub mod messaging;
/// The one `MessagingRepository` body, emitted per backend.
pub(crate) mod messaging_backend;
/// Shared statements, row decode and body for the link-state lifecycle both backends serve.
pub mod messaging_link_states;
/// The proactive-notice ledger read a failed delivery resolves through.
pub mod messaging_proactive;
/// Shared SQL and body for the reaction → chat-message lookup both backends serve.
pub mod messaging_reactions;
/// Whether a messaging session's chat is a direct message or a room
pub mod messaging_session_chat;
/// Repository traits for mobility (yoga and stretching) persistence.
pub mod mobility;
/// Repository trait for each person's notification door per room (carnet#1860).
pub mod notification_doors;
/// Repository traits for `OAuth` and system notification persistence.
pub mod notifications;
/// Repository traits for `OAuth` tokens, `OAuth2` server state, `OAuth` client state, provider connections.
pub mod oauth;
/// Shared statements and body for the OAuth client states minted per authorization round trip.
pub mod oauth_client_state;
/// The plan dates an athlete changed that their coach is not told of yet (carnet#2216)
pub mod own_plan_changes_untold;
/// Repository traits, statements and shared bodies for passkeys, their ceremonies and enrolment links (carnet#1849).
pub mod passkeys;
/// Shared statements and body for password-reset tokens: issue, consume once under a lockout, invalidate, rate-limit.
pub mod password_reset_tokens;
/// A member's record of fellow group members reading their data under peer consent (carnet#1543).
pub mod peer_data_reads;
/// Repository trait, statements and shared body for the in-app step-up asks an athlete approves in the Dravr app (carnet#1833).
pub mod pending_step_ups;
/// Repository trait for the persona-held notifications each digest returned.
pub mod persona_digest_returns;
/// Repository trait for an athlete's personal bests at the standard running distances.
pub mod personal_bests;
/// The history of changes to an athlete's plan in a coach's workspace (carnet#1815).
pub mod plan_change_events;
/// Repository trait for the once-claim on a post the coach makes on its own initiative.
pub mod platform_post_claims;
/// Repository trait for procedural coaching memory (playbooks + pending advice).
pub mod playbooks;
/// Shared statements and body for the pre-approved email allow-list.
pub mod pre_approved_emails;
/// `PrescribedWorkoutRepository`: the ledger of calendar entries Dravr wrote to a provider.
pub mod prescribed_workouts;
/// Repository trait, statements and shared body for each person's What's New email choice.
pub mod product_updates;
/// Shared statements, row decoder and body for provider connections and their reauth lifecycle.
pub mod provider_connections;
/// Deleting every row one provider contributed, per user on disconnect or platform-wide on termination.
pub mod provider_data;
/// The provider data purge every caller makes: the tables and the activity store
pub mod provider_purge;
/// `PushedDataRepository`: newest-receipt-wins writes for data a provider pushes.
pub mod pushed_data;
/// Repository traits for recipe persistence.
pub mod recipes;
/// `ReplyLedgerRepository`: which stored replies drew on whose monthly allowance.
pub mod reply_ledger;
/// The rules that decide whether a reply past the allowance is sold, and when it is reported.
pub mod reply_overage_sale;
/// `ReplyOverageSettingsRepository`: whether a payer's extra replies sell, where they bill.
pub mod reply_overage_settings;
/// Repository trait for messaging turns the shutdown drain handed off to another instance.
pub mod resumable_turns;
/// `RouteSummaryRepository`: cached GPX terrain + climbs JSON per activity
pub mod route_summaries;
/// Repository trait for the unusual-break routine's switch and its consent receipts.
pub mod routine_consent;
/// Repository trait for what each firing of a routine did (ADR-036).
pub mod routine_runs;
/// Repository trait for routines and when each fires next (ADR-036).
pub mod routines;
/// Repository traits for security/audit/key-version persistence.
pub mod security;
/// Repository trait and shared statements for seed-only repository operations.
pub mod seeder;
/// Per-backend seed codecs and the shared seeder body.
pub mod seeder_body;
/// Repository trait and statements for the accounts strangers' sign-up opened lately, which the hourly ceiling counts.
pub mod self_serve_signups;
/// `SessionLandingJobRepository`: landed workouts still to react to, recorded before the write returns.
pub mod session_landing_jobs;
/// Shared statements and body for first-party session refresh tokens.
pub mod session_refresh_tokens;
/// Repository trait + helper for the channel-agnostic URL shortener.
pub mod short_links;
/// Repository trait, statements and shared body for admin signup codes.
pub mod signup_codes;
/// Repository trait and statements for the new-user cohort: each account created in a window and its activation milestones.
pub mod signup_cohort;
/// An athlete's standing policies: "always allow this app this preset" (carnet#1544).
pub mod standing_policies;
/// Repository trait for the agent marketplace: review workflow, catalogue browsing, installs, the @handle.
pub mod store_listings;
pub(crate) mod store_listings_backend;
/// Repository trait for the warnings the Strava seat-reclaim sweeper sent before a reclaim.
pub mod strava_seat_reclaim_warnings;
/// `SubscriptionsRepository`: provider-agnostic billing subscriptions and webhook event dedupe.
pub mod subscriptions;
/// Ends the support sessions bound to a credential inside the write that revokes it (carnet#1511).
pub mod support_binding;
/// Shared statements, decoders and body for provider sync cursors and the connected-user roster.
pub mod sync_cursors;
/// The one body of the system-settings key/value store, emitted per backend.
pub mod system_settings;
/// Repository traits for tenants and subscriptions.
pub mod tenants;
/// Shared statements, decoder and body for the riviere time-series store.
pub mod time_series;
/// Shared statements, row decoders and body for the OAuth 2.0 server (clients, codes, refresh tokens, states, grants, device codes).
pub mod tokens;
/// Repository traits for tool selection telemetry persistence.
pub mod tool_selection;
/// Shared statements and body for the daily training-state history.
pub mod training_history;
/// Agent-authored training plans (outline + weekly microcycles).
pub mod training_plans;
/// `UploadedActivityFileRepository`: what names each `.fit` file athletes uploaded.
pub mod uploaded_activity_files;
/// Repository traits for API/`LLM`/usage-counter accounting and `LLM` credentials.
pub mod usage;
/// Shared statements, row decode and body for the usage counters both backends serve.
pub mod usage_counters;
/// Repository trait for the use-case starters each athlete was shown and tapped (carnet#828).
pub mod use_case_exposures;
/// Repository traits for device refresh tokens and email pre-approvals.
pub mod user_access;
/// Repository trait, statements and shared body for per-user cohort membership (carnet#2026).
pub mod user_cohorts;
/// The tables an athlete's data export reads, and the ones it withholds with a reason each.
pub mod user_export;
/// `UserExportBundleRepository`: the durable state of each originals bundle an athlete asked for.
pub mod user_export_bundles;
/// Repository trait and shared body for the per-user choices Home's layout honours.
pub mod user_home_preferences;
/// Repository trait, statements and shared body for single-use user invitations.
pub mod user_invitations;
/// Repository trait, statements and shared body for user MCP tokens.
pub mod user_mcp_tokens;
/// A user's own OAuth app: statements, row decoder and its sealed client secret.
pub(crate) mod user_oauth_apps;
/// Statements, row decoders and the one `OAuthTokenRepository` body for provider OAuth tokens, the Strava pool and BYO OAuth apps.
pub mod user_oauth_tokens;
/// Repository trait for durable per-user onboarding step completion state.
pub mod user_onboarding;
/// The stated VDOT's three columns on the physiology row: bound and read back together.
pub(crate) mod user_physiological_profile_vdot;
/// `UserPhysiologicalProfileRepository` + `DossierRepository`: physiology row and the read-time dossier composer
pub mod user_physiological_profiles;
/// Statements and row decoder for an athlete's per-sport anchors, emitted by the profile repository's macro.
pub(crate) mod user_physiology_sport_anchors;
/// Shared statements and bodies for the single-column preference writes on the users row.
pub mod user_preferences;
/// Repository trait, statements and shared body for the profile document, goals and user configuration.
pub mod user_profiles;
/// Repository trait, statements and shared body for per-user rate-limit overrides.
pub mod user_rate_limit_overrides;
/// Repository trait and shared body for which of the athlete's workouts the agent reacts to (carnet#2022).
pub mod user_reaction_preferences;
/// The rows that block deleting a user, the ones the delete clears itself, and
/// the conflict a residual reference maps to.
pub(crate) mod user_references;
/// Shared statements of the user repository, run by its body in `users`.
pub(crate) mod user_sql;
/// Repository trait, statements and shared body for per-user admin tier overrides.
pub mod user_tier_overrides;
/// Repository trait, statements and shared body for per-user admin tool overrides.
pub mod user_tool_overrides;
/// Repository trait and shared body for the inputs that decide each athlete's unit system (carnet#835).
pub mod user_unit_preferences;
/// Repository trait and shared body for the per-user choices about the workouts Dravr writes (carnet#2019).
pub mod user_workout_preferences;
/// Repository traits for user accounts, profiles, password resets, physiological profile.
pub mod users;
/// The per-backend uuid column codec shared repository bodies take as an argument.
pub mod uuid_columns;
/// Repository traits for weather cache persistence.
pub mod weather;
/// Repository trait, statements and shared body for dravr.ai docs sign-in tokens.
pub mod website_sign_in_tokens;
/// Repository trait, statements and shared body for the published What's New posts.
pub mod whats_new_posts;
/// Repository trait for the periodic-worker ledger: last tick and current lease per worker.
pub mod worker_runs;
/// `WorkoutTemplateRepository`: user-authored Endurance workout templates.
pub mod workout_templates;
/// Repository traits for prescribed workouts, templates, route summaries, training history.
pub mod workouts;

pub use a2a::*;
pub use a2a_task_reaper::*;
pub use account_access::AccountAccessRepository;
pub use account_deletion::{
    verify_receipt_chain, AccountDeletion, AccountDeletionPlan, AccountDeletionRepository,
    ChainBreak, ChainVerification, DeletionActor, DeletionReceipt, PlannedBackend, ReceiptAnchor,
    GENESIS_HASH,
};
pub use account_reset::{
    AccountReset, AccountResetCommit, AccountResetRepository, AccountResetWipe, OwnedGroup,
    POSTGRES_ACCOUNT_RESET, POSTGRES_ONLY_RESET_TABLES, RESET_BLOCKERS_SQL, RESET_KEEP,
    SQLITE_ACCOUNT_RESET,
};
pub use activity_backfill_jobs::*;
pub use activity_cache::*;
pub use activity_conversations::*;
pub use activity_route_tracks::*;
pub use activity_streams::*;
pub use activity_write_intents::{
    ActivityWriteIntent, ActivityWriteIntentRepository, CLAIM_KIND_PREFIX,
};
pub use admin::*;
pub use admin_audit::{
    AdminAuditRepository, AuditEventFilter, AuditEventRecord, AuditOutcome, AuditSource,
    NewAuditEvent, RecentReadKey, SettledAuditEvent, AUDIT_PAGE_MAX,
};
pub use admin_feedback::{
    AdminFeedbackCursor, AdminFeedbackDetail, AdminFeedbackFilter, AdminFeedbackItem,
    AdminFeedbackKind, AdminFeedbackPage, AdminFeedbackReply, AdminFeedbackRepository,
};
pub use admin_standing::{StandingWrite, WithdrawnAdminCredentials};
pub use agent_artefacts::*;
pub use agent_drafts::*;
pub use agent_written_records::{
    AgentRecordOutboxRow, AgentRecordWrite, AgentReviewState, AgentWrittenRecordRepository,
    ClinicalReviewOutboxRow, StoredAgentRecord, AGENT_WRITE_PROVIDER, MAX_AGENT_RECORDS_PAGE,
};
pub use agents::*;
pub use api_keys::*;
pub use app_attest_keys::AppAttestKeyRepository;
pub use archive_erasures::{ArchiveErasureRepository, PendingArchiveErasure};
pub use athlete_gear::{AthleteGearRepository, GearDeletion};
pub use athlete_notice_claims::{AthleteNoticeClaimRepository, NoticeClaim};
pub use athlete_places::{
    AthletePlace, AthletePlaceRepository, CachedRowsStamp, PlaceNameSource, PlaceRun,
};
pub use calendar_preferences::{CalendarPreference, CalendarPreferenceRepository};
pub use calendar_sources::{
    CalendarCredentials, CalendarSource, CalendarSourceKind, CalendarSourceRepository,
    CalendarSourceStatus, NewCalendarSource,
};
pub use chat::*;
pub use chat_member_rows::{
    DurableRows, MemberReplay, ReadableReads, RowRead, WindowCount, AUTHOR_READ_PREFIX,
    UNATTRIBUTED_READ_KEY, UNKNOWN_MARK_KEY,
};
pub use chat_subject::{
    NewSubjectConversation, OpenedSubjectThread, SubjectBinding, SubjectThreads,
};
pub use check_in_answers::{
    AnswerEdit, CardText, CheckInAnswerRepository, NewCheckInAnswer, StoredCheckInAnswer,
};
pub use check_in_preferences::CheckInPreferenceRepository;
pub use claim_verdicts::*;
pub use coach_access_requests::CoachAccessRequestRepository;
pub use coach_assistant::CoachAssistantRepository;
pub use coach_attention_dismissals::{
    AttentionDismissal, AttentionDismissalKey, CoachAttentionDismissalRepository,
};
pub use coach_data_reads::{
    CoachDataRead, CoachDataReadRepository, CoachReadClass, CoachReadSurface, NewCoachDataRead,
    RecordedTransport,
};
pub use coach_reply_reviews::CoachReplyReviewRepository;
pub use commitments::*;
pub use data_access_requests::{
    DataAccessLaw, DataAccessRequest, DataAccessRequestRepository, DataAccessScope,
    DataAccessStatus, ReminderStage, DUE_SOON_DAYS,
};
pub use data_source::*;
pub use delegated_connections::*;
pub use engagement::EngagementRepository;
pub use feature_flags::*;
pub use federated_identities::{FederatedIdentityRepository, HeldProviderToken};
pub use feedback_messages::{
    FeedbackAbout, FeedbackAuthor, FeedbackImage, FeedbackMessage, FeedbackMessageRepository,
    FeedbackWriter, NewFeedbackMessage,
};
pub use firebase_identity_deletions::{
    FirebaseIdentityDeletionRepository, IdentityCleanupKind, PendingFirebaseDeletion,
    QueuedAppleRevocations,
};
pub use first_run_progress::{FirstRunDay, FirstRunProgressRepository};
pub use fitness_config::*;
pub use garmin_push_inbox::*;
pub use grant_events::{OAuthGrantEventRepository, MAX_GRANT_RECEIPT_ATTEMPTS};
pub use grant_member_reads::GrantMemberReadRepository;
pub use group_chat_connect::GroupChatConnectRepository;
pub use group_transcript::TranscriptReadable;
pub use harness_memory::*;
pub use health::*;
pub use health_records::{
    ClinicalRecordWrite, ClinicalSelection, HealthRecordRepository, LabDocumentFile,
    LabDocumentWrite, RecordFiling, RecordWindow, ReviewDecision, SelfReportWrite,
    StoredClinicalRecord, StoredLabDocument, StoredSelfReport, LAB_DOCUMENT_PROVIDER,
    LAB_DOCUMENT_SOURCE_MARKER, MAX_HEALTH_RECORDS_PAGE,
};
pub use host_profile_claims::HostProfileClaimRepository;
pub use impersonation::*;
pub use import_tombstones::{
    athlete_marker, email_identity_hash, provider_identity_hash, subject_hash, ImportTombstone,
    ImportTombstoneRepository, TombstoneKind,
};
pub use legal_acceptance::{LegalAcceptanceRepository, LegalStanding};
pub use llm_account_outages::LlmAccountOutageRepository;
pub use mcp_tasks::*;
pub use memory_extraction_jobs::*;
pub use messaging::*;
pub use messaging_proactive::{ProactiveNotice, ProactiveNoticePart};
pub use mobility::*;
pub use notification_doors::NotificationDoorRepository;
pub use notifications::*;
pub use oauth::*;
pub use own_plan_changes_untold::{ChangedPlanDate, OwnPlanChangeRepository};
pub use passkeys::{
    NewPasskeyEnrolmentLink, PasskeyCeremony, PasskeyCeremonyKind, PasskeyCeremonyRepository,
    PasskeyEnrolmentLink, PasskeyEnrolmentLinkRepository, PasskeyLinkPurpose, UserPasskey,
    UserPasskeyRepository,
};
pub use peer_data_reads::{NewPeerDataRead, PeerDataRead, PeerDataReadRepository};
pub use pending_step_ups::{NewPendingStepUp, PendingStepUp, PendingStepUpRepository};
pub use persona_digest_returns::PersonaDigestReturnRepository;
pub use personal_bests::{PersonalBest, PersonalBestRepository};
pub use personal_bests::{PersonalBestSeed, PersonalBestSeedCandidate};
pub use plan_change_events::{
    NewPlanChangeEvent, PlanChangeEvent, PlanChangeEventRepository, PlanChangeKind,
    PlanChangeQuery, PlanChangeSource, PublishedChange, PublishedOnDate,
};
pub use platform_post_claims::{PlatformPostClaimRepository, UnpostedClaim};
pub use playbooks::*;
pub use prescribed_workouts::*;
pub use product_updates::ProductUpdatesRepository;
pub use provider_data::*;
pub use provider_purge::ProviderPurge;
pub use pushed_data::*;
pub use recipes::*;
pub use reply_ledger::{
    ClaimedExtra, CountedReply, ExtrasOffer, FailedOutcome, PendingExtras, ReplyCount, ReplyKind,
    ReplyLedgerRepository, ReplyMetering, ReplyVoid, StoredReply, VoidOutcome,
};
pub use reply_overage_settings::{
    ExtrasCarrier, ExtrasSettings, ExtrasState, ReplyOverageSettingsRepository, SoldAs,
};
pub use resumable_turns::*;
pub use route_summaries::*;
pub use routine_consent::{
    BaselineWithdrawal, ConsentEvent, ConsentEventKind, Granted, NewBaselineGrant,
    RoutineConsentRepository, Withdrawal, Withdrawn, CONSENT_SOURCE_ACCOUNT_RESET,
    CONSENT_SOURCE_CARD, CONSENT_SOURCE_CHAT_CARD, CONSENT_SOURCE_RECONCILE,
    CONSENT_SOURCE_SETTINGS,
};
pub use routine_runs::{
    HeldAtListing, ListedAthlete, ListedItem, NewRoutineRun, RoutineRunRepository, RunWithItems,
};
pub use routines::{
    Activation, CustomChange, NewBuiltinRoutine, NewCustomRoutine, NewGroupRoutine, NextFiring,
    RoutineChange, RoutineRepository, WhoseActivity,
};
pub use security::*;
pub use seeder::*;
pub use self_serve_signups::SelfServeSignupRepository;
pub use session_landing_jobs::{
    LandingClaim, OverdueLandingRow, SessionLandingJobRepository, SessionLandingJobRow,
};
pub use short_links::*;
pub use signup_codes::SignupCodeRepository;
pub use signup_cohort::{NewUserMilestones, NewUserTurn, SignupCohortRepository};
pub use standing_policies::OAuthStandingPolicyRepository;
pub use store_listings::*;
pub use strava_seat_reclaim_warnings::StravaSeatReclaimWarningRepository;
pub use subscriptions::*;
pub use system_settings::SystemSettingsRepository;
pub use tenants::*;
pub use tokens::grant_backfill::UngrantedRefreshFamilies;
pub use tool_selection::*;
pub use training_plans::*;
pub use uploaded_activity_files::{
    ContentNamedFile, UploadHolder, UploadNameLock, UploadedActivityFileRepository,
    UploadedFileWrite, UPLOAD_ORIGIN,
};
pub use usage::*;
pub use use_case_exposures::{UseCaseExposure, UseCaseExposureRepository};
pub use user_access::*;
pub use user_cohorts::*;
pub use user_export::{
    UserExportPage, UserExportRepository, UserExportTable, CREDENTIAL_MARKERS,
    NOT_CREDENTIAL_COLUMNS, USER_EXPORT_EXCLUDED_TABLES, USER_EXPORT_TABLES,
};
pub use user_export_bundles::{
    BundleContents, BundleStatus, ExportBundle, UserExportBundleRepository,
};
pub use user_home_preferences::{
    HomePreferences, HomePreferencesRepository, HomePreferencesUpdate,
};
pub use user_invitations::UserInvitationRepository;
pub use user_mcp_tokens::*;
pub use user_onboarding::*;
pub use user_physiological_profiles::*;
pub use user_profiles::ProfileRepository;
pub use user_rate_limit_overrides::*;
pub use user_reaction_preferences::ReactionPreferencesRepository;
pub use user_references::{
    UserPurge, DELETION_BLOCKERS_SQL, DELETION_RETAINED, POSTGRES_ONLY_USER_OWNED_TABLES,
    POSTGRES_USER_PURGE, SQLITE_USER_PURGE,
};
pub use user_tier_overrides::*;
pub use user_tool_overrides::*;
pub use user_unit_preferences::UnitPreferencesRepository;
pub use user_workout_preferences::{
    WorkoutPreferences, WorkoutPreferencesRepository, WorkoutPreferencesUpdate,
};
pub use users::*;
pub use weather::*;
pub use website_sign_in_tokens::WebsiteSignInTokenRepository;
pub use whats_new_posts::{NewWhatsNewPost, WhatsNewPostsRepository};
pub use worker_runs::*;
pub use workout_templates::*;
pub use workouts::*;

use async_trait::async_trait;
use pierre_core::errors::AppResult;

/// Database lifecycle trait for connection creation and schema migration.
///
/// Individual data access is provided by the focused repository traits above.
/// Backends implement both `DatabaseProvider` (for lifecycle) and whichever
/// repository traits they support (for data access).
#[async_trait]
pub trait DatabaseProvider: Send + Sync {
    /// Create a new database connection with encryption key
    async fn new(database_url: &str, encryption_key: Vec<u8>) -> AppResult<Self>
    where
        Self: Sized;

    /// Run database migrations to set up schema
    async fn migrate(&self) -> AppResult<()>;
}
