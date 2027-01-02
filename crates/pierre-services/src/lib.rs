// ABOUTME: Domain service layer for the Pierre platform — leaf services moved from pierre-server
// ABOUTME: Protocol-agnostic business logic reusable across REST, MCP, A2A transports
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pierre Services
//!
//! Wave 1 extraction of leaf domain services from `pierre-server`. Every
//! module here is protocol-agnostic and free of any dependency on the
//! pierre-server composition root — the only inputs are `pierre-core`,
//! sibling crates from this workspace, and external dravr-* crates.
//!
//! New services should land here (or in a future deeper crate) rather
//! than in `pierre-server`. The thin module hub at
//! `pierre_mcp_server::services` re-exports each module so existing
//! call-sites keep their `crate::services::X` paths during the
//! transition.

#![warn(missing_docs)]

/// The athlete's "who read my data" feed: outside clients' calls per call, their coach's reads per day (carnet#1543)
pub mod access_feed;
/// Admin reset of a whole account: every provider disconnected, every owned row wiped, the account kept.
pub mod account_reset;
/// The activity-sport vocabulary shared with the clients, for server-rendered text.
pub mod activity_sports;
/// Email to the admins: who receives it, and the pending sign-up alert (carnet#1056)
pub mod admin_mail;
/// Admin operations: user lifecycle, token management, settings, and analytics
pub mod admin_ops;
/// System-wide admin settings — auto-approval and its env shadow
pub mod admin_settings;
/// The passkey confirmation of a console action that yields a super-admin credential
pub mod admin_step_up;
/// Advice capture: turn an agent recommendation into a PendingAdvice (playbook memory)
pub mod advice_capture;
/// Hourly sweep of expired API keys
pub mod api_key_cleanup;
/// Archetype aggregation: roll per-user playbooks into k-anonymous cold-start priors
pub mod archetype_aggregation;
/// Adopting the activity cache into the activity store, once per environment (carnet#1482)
pub mod cache_adoption;
/// What Dravr sees of an athlete's calendars over the next days, read live (carnet#2035)
pub mod calendar_digest;
/// The personal calendars an athlete lets Dravr read: connect and token refresh (carnet#2035)
pub mod calendar_sources;
/// Who reads what is said in a conversation: the one room classifier (carnet#1422)
pub mod call_room;
/// Coach-access requests: a coach asks, an admin grants or declines (carnet#738)
pub mod coach_access;
/// An Intervals.icu key whose roster coaches active athletes files its owner's coach-access request, never a grant
pub mod coach_access_evidence;
/// A decided coach-access request told to its coach: the room line, the in-app notice, the email (carnet#1521)
pub mod coach_access_notice;
/// Coach Home's attention reasons and season state, from one roster row's signals (carnet#1252, #1250)
pub mod coach_attention;
/// Hourly purge of the athletes' records of their human coach's reads past 12 months (carnet#1445)
pub mod coach_read_retention;
/// A coach's after-the-fact review of the agent's group replies: flags, corrections, the weekly count (carnet#847)
pub mod coach_replies;
/// The human coach's roster from the database: access, members, consent, order (carnet#1251)
pub mod coach_roster;
/// The new-user cohort report the admin console and the daily digest read
pub mod new_user_cohort;

/// Authentication service: registration, login, password management, token refresh
pub mod auth;

/// Product analytics (`PostHog`) for messaging funnel, tool usage, and command tracking
pub mod analytics;

/// The anchors an athlete's workout families resolve on, from their stored physiology.
pub mod athlete_anchors;

/// The athlete's civil date, from the timezone on their user row.
pub mod athlete_clock;

/// The athlete's one VDOT, from a performance only (carnet#1693 item 5).
pub mod athlete_vdot;

/// The one display-name rule a member is rendered by, on every build.
pub mod athlete_display_name;

/// Whether a group's human coach may act for one athlete, by id (carnet#1070).
pub mod coached_athlete;

/// Whether a group member's data may be read by another person now: the coach by coach consent, a peer by peer consent (carnet#1174).
pub mod member_reads;

/// What of a conversation's stored rows one person may read: the one withholding rule every transcript read goes through (carnet#1422).
pub mod transcript_reading;

/// Whether a stored A2A task is served to its owner now, by the reads it recorded: one answer for the export and the A2A task reads (carnet#1511).
pub mod task_reading;

/// A human coach's draft of an athlete's plan: the view, publish and discard (carnet#1069).
pub mod coach_plan_draft;

/// The athlete's own live plan written for them, their own overlay rebased over every write (carnet#1841).
pub mod own_plan;

/// The notice a human coach gets once an athlete has stopped changing their own plan (carnet#2216).
pub mod own_plan_notice;

/// The notices an athlete gets when their human coach publishes or pushes their plan (carnet#1069).
pub mod coach_plan_notice;
/// The human coaches an athlete shares their training with (carnet#1858).
pub mod coach_sharing;

/// The athlete's notices of their plan and their watch, told once (carnet#1858).
pub mod athlete_notices;

/// The notice an athlete gets when their human coach sets one of their thresholds (carnet#1561).
pub mod coach_physiology_notice;

/// The room post a coach's publish leaves in the athlete's group, naming the changed days (carnet#1249).
pub mod coach_plan_room_post;

/// The seam through which a group's own bound chat is posted into; implemented in `pierre-server` over the messaging adapters.
pub mod group_chat_poster;

/// The history of changes a coach and the thread's agent make to an athlete's plan (carnet#1815).
pub mod plan_change_history;
/// The goal-race fact a live plan converges on, and the superseded ones it retires.
pub mod plan_goal_fact;

/// The athlete's state as the use-case starters read it (carnet#828).
pub mod athlete_state;

/// The athlete context a claim is judged against, shared by every surface that
/// verifies one.
#[cfg(feature = "tools-verification")]
pub mod athlete_claim_context;

/// The use-case starters ranked from that state, worded for a surface.
pub mod use_case_rank;

/// The athlete's first-run flows: which are done, and the one write that marks them (carnet#1099).
pub mod first_run;

/// Athlete physiology snapshot builder for the personalized-physiology layer.
#[cfg(feature = "tools-verification")]
pub mod athlete_snapshot;

/// Claim verification: bullshit detector pipeline + evidence corpus singleton
#[cfg(feature = "tools-verification")]
pub mod claim_verification;

/// ClaimVerdict backfill over historical chat_messages
#[cfg(feature = "tools-verification")]
pub mod claim_verdict_backfill;

/// Chat verdict service: maps ClaimVerdict rows into chat-facing wire shapes
pub mod chat_verdicts;

/// Chat provider factory.
///
/// Construction + lifecycle for `ChatProvider` instances (env-based
/// singleton, tenant-credential build, periodic health probe). Pure
/// pierre-llm wiring, free of `ServerContext`.
pub mod chat_provider_factory;

/// Per-tenant chat-provider resolution from stored BYO LLM credentials, with a
/// short TTL cache, so production chat uses a tenant's own key.
pub mod tenant_chat_provider;

/// Chat stream event surface: token-level streaming primitives shared by
/// chat pipeline channel adapters and tool-loop strategies that support
/// progressive streaming.
pub mod chat_stream;

/// Package-over-catalogue resolution of flavours, skeletons and workout templates for a plan's agent
pub mod agent_package;

/// Boot repair of stored package flavours a stricter kernel refuses: quality purposes closed at cap-0 ladder levels
pub mod agent_package_repair;

/// The workout_plan block's payload — the saved plan projected for a card
pub mod fortnight;
pub mod plan_card;

/// Stored plan cards read back from history: a day's outside-the-evidence
/// mark worded as a live card words it (carnet#1552)
pub mod plan_card_history;

/// Whether a push-fed grant's history is in: one rule for the provider card,
/// the first welcome and the agent's prompt (carnet#1386, carnet#1623)
pub mod provider_history;

/// Agent-selection recording — the one emit site for `agent.selected`
pub mod agent_selection;

/// Agent generation from a conversation — the draft behind `/agent create`,
/// plus the per-user agent quota read.
///
pub mod agent_generation;

/// Agent Store browse / search / install, shared by the REST routes and the
/// chat-callable `store` MCP tools.
pub mod agent_store;

/// Agent lifecycle operations: prerequisites, assignments, and generation
pub mod agents;

/// Which agent may answer in a conversation: its bound agent while its owner can read it, else its room's.
pub mod answering_agent;

/// Commitment sweep: counts one athlete's due commitments against real
/// activity data and hands the verdict to a reporter for delivery, when the
/// routine engine fires their verdict routine.
pub mod commitment_sweep;

/// The daily sweep sending each data access request's reminders once per
/// stage (carnet#1646).
pub mod data_access_request_sweep;
/// The athlete's statutory data access requests: the letter, the legal
/// deadline and the state (carnet#1646).
pub mod data_access_requests;

/// Conversation compaction: keeps long conversations under the context window
pub mod conversation_compaction;
/// Forging a fresh chat conversation — the ceremony the messaging self-heal
/// and `/reset` both run.
pub mod conversation_forge;

/// Which system agent answers when nobody picked one: a person's own thread,
/// or a group.
pub mod default_agent;

/// Whether an athlete's lead fits the sport they mostly train, and which
/// agent would (carnet#2207).
pub mod lead_offer;

/// The rule table that picks the agents beside an athlete's lead
/// (carnet#1097).
pub mod team_rules;

/// The one write path of every provider's activities: kept in the activity store (carnet#1482)
pub mod live_activities;

/// Whether a coached athlete missed planned sessions on consecutive planned days (carnet#1792)
pub mod missed_sessions;

/// Whether a coached athlete with nothing planned is in a break unusual for them (carnet#1792, P3b)
pub mod break_baseline;

/// The unusual-break routine's switch: turned on from its card, paused, deleted, its hour moved (carnet#1793)
pub mod break_nudge;

/// The unusual-break routine's telemetry: events that count what happened and name no person (carnet#1797)
pub mod break_nudge_events;

/// The platform's keys for barrage: the Index-key HMAC and the checkpoint signer (carnet#1542).
pub mod barrage_keys;
/// The activity store over dravr-barrage, its record store opener and its projection into the cache (carnet#1482)
pub mod barrage_live_store;
/// A consent grant's receipt as a compact JWS signed by the checkpoint key (carnet#1544).
pub mod grant_receipt_jws;
/// Deletions of an activity recorded before they start and re-run by the resume sweep until both stores agree (carnet#2034)
pub mod owed_deletion;
/// The deletion receipt anchor's place in the signed tree (carnet#2044).
pub mod receipt_anchor;
/// The hourly `record_log` worker: keyed backfills, baseline, orphan sweep, signed checkpoints (carnet#1542).
pub mod record_log_worker;

/// The athlete's originals bundle: built on request, tracked, downloaded, swept.
pub mod originals_bundle;
/// Passkey enrolment by emailed link: request, open, register, list, cancel, remove (carnet#1849)
pub mod passkey_enrolment;
/// Hourly sweep of expired passkey ceremonies and enrolment links (carnet#1849)
pub mod passkey_sweep;

/// Sealing an originals bundle with the athlete's passphrase as an age v1 file (scrypt recipient).
pub mod originals_seal;

/// The activity store's projection into the activity cache: the cache's one writer (carnet#1482)
pub mod activity_cache_sink;

/// The one stored route track read, and a cached row's provider-free local track (carnet#1484)
pub mod activity_track;

/// Athlete places: the places worker's recompute, and naming a place (carnet#1484)
pub mod athlete_places;

/// The athlete's own loops near a point, ranked for an asked effort (carnet#1665)
pub mod athlete_loops;

/// A deleted activity's gear released, and the workout merge the gear ledger reads (carnet#711)
pub mod gear_release;

/// The one provider data purge: the tables and the activity store's live records (carnet#1482)
pub mod provider_purge;

/// Garmin push ingest: each stored batch's records written to Dravr's stores (carnet#1155)
pub mod garmin_push;

/// Health data sync adapter bridging dravr-enforme store traits to pierre-database
#[cfg(feature = "health-sync")]
pub mod health_sync;

/// The T2–T3 records an import or a lab document yields, as the platform stores them (carnet#1544)
pub mod health_records;

/// Outside clients' proposals under an agent-write grant (carnet#1544)
pub mod agent_writes;

/// The lab reader's configurable model: none by default, else one tool-free HTTP provider or Ollama (carnet#1544)
pub mod lab_document_model;

/// The one projection of a batch of wellness records: the archive sink, Terra and the device health sync file theirs through it
pub mod wellness_projection;
/// The one writer of wellness rows: every ingress writes nights, days, sources and series through it
pub mod wellness_store;
/// What the wellness store may keep of a WHOOP record: measurements, never WHOOP's own scores
pub mod whoop_terms;

/// The one row-level merge of stored activity copies into workouts, and the gates a read applies first
pub mod workouts;

/// Health sync's daily-summary reads, made on the dedicated session-read service
#[cfg(feature = "health-sync")]
pub mod sciotte_health_reader;

/// Which LLM accounts are empty, shared by every instance through the database
pub mod llm_account_outages;
/// The `llm_usage` recorder every LLM call writes its usage row through
pub mod llm_usage_recorder;
/// Memory extraction: Tier 2 background distillation of user facts from finished turns
pub mod memory_extraction;
/// Re-running the extractions an instance died owing, from the job ledger
pub mod memory_extraction_resume;

/// The one-time in-app question asking the athlete to allow the agent's tier consents
pub mod agent_consent_prompt;
/// Deciding whether an extracted fact is new or a restatement of an existing one.
pub mod memory_dedup;
/// Folding an athlete's already-stored duplicate facts into their anchors.
pub mod memory_dedup_backfill;
/// User-facing memory fact service — list and forget what the agent remembers
pub mod memory_facts;
/// The tier consent on the agent's memory: notes and memory under `sensitive_t3`, health facts under `sensitive_t2`
pub mod memory_tier;
/// Re-cutting a tenant's stored zone copies with cageux's one zone model.
pub mod zone_backfill;

/// OKF bundle rendering — the per-user Dossier projected to markdown for the prompt
pub mod okf;

/// PAR-Q+ pre-participation medical-safety gate (structured Y/N → medical flags)
pub mod parq;

/// The athlete's medical/PAR-Q flag read and the figures-withheld statement every surface carries
pub mod medical_flag;

/// Plan fuelling under a medical flag: rates refused on save, withheld on every read surface
pub mod plan_fueling;

/// « Style de coaching » persona cards rendered from the live persona-contract registry
pub mod personas;

/// The messaging intake walk — profile type, then the PAR-Q+.
///
/// Asked by the platform rather than the agent, so a standardised instrument
/// reaches the athlete verbatim instead of paraphrased.
pub mod intake;

/// A coach's « I train too » setting: the one write behind `PUT /api/me/trains`.
pub mod trains_setting;

/// Ending a guided walk, the one way: retired by compare-and-set, its profile
/// window closed, whether it ran out of questions or the athlete stopped it.
pub mod walk_end;

/// Plan-save ramp check — the opening week against the athlete's real load.
pub mod ramp_check;

/// Server lifecycle notify events raised from the binary's startup and
/// SIGTERM paths.
pub mod server_lifecycle;

/// The athlete's recent training load — one source for the calibration
/// baseline and the plan-save ramp check.
pub mod recent_load;

pub mod about_you;
pub mod email_verification;
/// A group owner with coach access claims the coach seat of their coachless
/// group (carnet#1650)
pub mod group_coach_claim;
/// The public invite card, the invite funnel and the held invite's card
/// (carnet#1649, carnet#1650)
pub mod group_invite_card;
/// A group invite held for an account until it can join (carnet#1648)
pub mod group_invite_hold;
pub mod link_token;
/// Signup codes: mint, list, revoke, resolve and claim (carnet#1128)
pub mod signup_codes;
/// The email domains self-serve sign-up refuses (carnet#2224)
pub mod signup_domains;
/// The per-address window and the bot check a door that opens an account applies
pub mod signup_guards;
/// The admin's bounds on self-serve sign-up (carnet#1063)
pub mod signup_policy;

/// Platform-initiated outbound messaging: send a localized text on every
/// channel a user has linked (`client-messaging` feature).
#[cfg(feature = "client-messaging")]
pub mod messaging_broadcast;

/// Whether a chat may be written to unprompted right now: Meta's 24-hour
/// window, defined once for every sender bound by it (carnet#1947).
pub mod messaging_window;

/// Background outbound retry worker for messaging delivery queue
#[cfg(feature = "client-messaging")]
pub mod messaging_outbound;

// Outer doc omitted: `channel_adapters.rs`'s inner `//!` header is
// authoritative (an outer doc here would concatenate with it).
#[cfg(feature = "client-messaging")]
pub mod channel_adapters;

/// Seed messaging channel configs from environment variables on startup
#[cfg(feature = "client-messaging")]
pub mod messaging_seed;

/// Publish the slash-command catalogue to Telegram's `setMyCommands` so the
/// bot's `/` menu matches what the server dispatches (`client-messaging`).
#[cfg(feature = "client-messaging")]
pub mod telegram_bot_commands;

/// Publish the same catalogue as Messenger's persistent menu — the one
/// always-on menu surface a bot can set for itself (`client-messaging`).
#[cfg(feature = "client-messaging")]
pub mod messenger_persistent_menu;

/// Channel-group binding for the messaging ingress path — resolves or
/// auto-creates a `coaching_groups` row for a non-DM chat
#[cfg(feature = "client-messaging")]
pub mod messaging_group_bind;

// Outer doc intentionally omitted — `messaging_status_bridge.rs`'s
// inner `//!` header is authoritative. When both an outer `///` on
// the mod declaration and an inner `//!` in the module file exist,
// rustdoc concatenates them into one virtual doc block whose first
// paragraph trips `clippy::too_long_first_doc_paragraph`.
#[cfg(feature = "client-messaging")]
pub mod messaging_status_bridge;

/// Extension trait for turning `AppError` into a channel-safe reply
#[cfg(feature = "client-messaging")]
pub mod channel_error_reply;

/// OAuth flow orchestration: state validation, token exchange, credential storage
pub mod oauth_flow;

/// The registry-backed token endpoint and WHOOP owner-id lookups the code exchange uses
mod oauth_exchange_lookups;

/// Redeeming a callback's state, the only path to a flow's mobile redirect URL
mod oauth_state_redeem;

/// A push-only provider's connect taking the athlete's account over from every other holder
mod push_grant_takeover;

/// Announcing a provider connect: the notify event and the athlete's log entry
pub mod provider_connected;

/// Upstream grant revocation + provider-data purge for the disconnect chokepoint
pub mod provider_revocation;

/// The one retention policy of provider data, from `activity_retention.*` runtime config
pub mod retention_policy;

/// The hourly retention sweep: provider activities in barrage, wellness in the platform's tables
pub mod retention_sweep;

/// The Firebase identity deletion outbox: settles each attempt, sweeps the rest
pub mod firebase_identity_outbox;

/// What a Strava push event says is gone, recorded until Strava itself was asked about it
pub mod strava_claims;

/// What a Strava reconnect owes the grants it replaces: a guarded store, then revocation
pub mod strava_reconnect;

/// Hourly sweeper that warns, then disconnects, idle Strava seat holders under the runtime policy
pub mod strava_seat_reclaim;

/// Post-OAuth redirect URL validation and construction (allowlist, state decoding)
pub mod oauth_redirects;

/// The weekly promotion of the profile's resting heart rate, `VO2max` and weight
/// from the athlete's own measurements (DECISION 5).
pub mod anchor_promotion;
/// Stored continuous heart-rate and HRV series, read under each source's provider terms.
pub mod continuous_series;
/// The athlete's effective training anchors: the profile's, else the latest measurement.
pub mod effective_physiology;
/// Onboarding gate: requires at least one connected fitness provider before
/// the user can reach chat/agent/MCP tools.
pub mod onboarding_gate;
/// Admin reset of one user's onboarding, leaving every group row in place.
pub mod onboarding_reset;
/// Outcome evaluator: label due advice from real data + reinforce playbooks
pub mod outcome_evaluator;
/// Render a user's proven coaching playbooks into a system-prompt block
pub mod playbook_render;
/// Stored sleep, recovery and health-snapshot reads under each row's provider terms.
pub mod stored_health;
/// The daily training-load series read from stored activities, and the rows a model may read of it.
pub mod training_history_read;
/// Training-plan prompt-block renderer.
pub mod training_plan_render;

/// The tenant-aware pricing registry over embacle's price table, and the
/// usage-row cost adapters.
pub mod pricing;
/// Startup hook that loads `cat_llm_pricing` rows from
/// `admin_config_overrides` into the process-wide pricing registry.
pub mod pricing_loader;

/// Prompt exfiltration defense — fingerprint + reply scan for verbatim leaks
pub mod prompt_leak;

/// The Garmin attribution line a reply closes with, in every supported locale
pub mod reply_attribution;

/// Detects LLM-provider CLI error text that leaked into assistant replies
pub mod provider_error_filter;

/// The messaging delivery sink for dispatched notifications — the second sink
/// beside the persisted row (`client-messaging` feature).
#[cfg(feature = "client-messaging")]
pub mod notification_channel_sink;

/// The persona push-policy gate for dispatched notifications — resolves each
/// recipient's tier floor, digest cadence, and arming flag.
pub mod persona_notification_policy_gate;

/// Notification doors: where one person is told about one room — the app,
/// the room's chat app, or both (carnet#1860).
pub mod notification_door;

/// Whether the sign-in a phone registered for push under is still live, read
/// before every APNs push (carnet#1857).
pub mod device_sign_ins;

/// The exposure-notice version an account must accept before a provider login.
pub mod provider_notice;

/// Terms and privacy acceptance with the 16+ confirmation: what an account owes, and the one checked write (carnet#1081).
pub mod legal_acceptance;

/// The one renderer turning a stored notification event plus its parameters
/// into a sentence, in the locale of whoever is reading it.
pub mod notification_text;

/// The dispatch-time localizer: resolves the recipient's stored locale and
/// renders the event before the push and the linked channels go out.
pub mod notification_localizer;

/// Persona digests returning the pushes an armed persona floor withheld, on
/// the contract's cadence: daily, weekly and per-athlete on a daily tick,
/// per-session when a training session lands.
pub mod notification_digest_scheduler;

/// The in-app notice a published What's New post sends to every active
/// person What's New is on for, once, never on a linked chat (carnet#2016).
pub mod whats_new_notice;

/// Each person's Resend contact, kept in line with their What's New email
/// choice (carnet#2017).
pub mod product_update_contacts;

/// What's New by email: one Resend broadcast per segment (carnet#2017).
pub mod whats_new_email;

/// Whether billing is open for an account (carnet#1062).
pub mod billing_switch;

/// The plan step at sign-up: whether an account is asked to choose a plan,
/// and recording the free one (carnet#1062).
pub mod plan_step;

/// Whose monthly replies a turn draws on, how many are left, and the refusal
/// once they are spent (carnet#1062).
pub mod reply_allowance;

/// Extra replies past the monthly allowance: what should sell, what
/// admission may sell, and the provider state machine (carnet#1062).
pub mod reply_overage;

/// The usage-cap policy shared by chat turns and direct `/mcp` tool
/// calls — one ladder, one tier resolution, one bypass rule.
pub mod quota_policy;

/// Provider data refresh service: freshness checks, on-chat triggers, manual sync.
///
/// Owns `RefreshService`, `start_scheduled_sync` and `SyncMetrics`.
pub mod provider_refresh;

/// The one sync-failure notice each failing provider owes an athlete,
/// deduped on the connection and re-armed when a sync lands.
pub mod sync_failure_notice;

/// An athlete's all-time best efforts at the standard running distances, and
/// the one notice each new one sends.
pub mod personal_bests;

/// The athlete's one personal thread, resolved on the server, and the topics
/// "+" and `/reset` open inside it (carnet#840).
pub mod personal_thread;

/// The language an athlete reads, resolved once for every surface
pub mod locale;

/// The unit system an athlete reads distances in, resolved once for every surface
pub mod units;

/// Whether Dravr credits itself in the names of the workouts it writes for an athlete
pub mod workout_credit;

/// One tick loop for every background worker
pub mod periodic;

/// Per-instance periodic loops under a supervisor
pub mod supervised;
// Outer doc omitted: `lease_guard.rs`'s inner `//!` header is the module's doc.
pub mod lease_guard;

// Outer doc omitted: `backoff.rs`'s inner `//!` header is the module's doc.
pub mod backoff;

/// Agent version diff computation
pub mod recipes;

pub mod connect_stall_sweeper;
/// Short-link table hygiene: periodic sweep of expired reconnect/connect links
pub mod mcp_task_sweeper;
pub mod oauth2_client_sweeper;
pub mod oauth_launch_sweeper;
pub mod short_link_sweeper;

/// Tenant administration: slug validation, tenant creation, user provisioning
pub mod tenant_admin;

/// Usage counter service: quota enforcement with burst zones and warning thresholds
pub mod usage_counter;

/// Background task for periodic pruning of old usage counter records
pub mod usage_pruning;

/// The routines a person built with the agent: listed, created, changed, deleted (carnet#1793).
pub mod user_routines;

/// The parked cards that offer to change a routine: which wait, and retiring them (carnet#1793)
pub mod routine_change_cards;

/// Account-status authorization gate shared by HTTP middleware and messaging ingress.
pub mod user_status_gate;

/// User-approval notification seam (email + linked-channel messages), and the
/// one announcement of an approval.
pub mod user_approval;

/// Activation on payment: a plan in force makes its pending account active (carnet#1062).
pub mod payment_activation;

/// Admin removal of a user and of one provider grant, through the disconnect chokepoint.
pub mod user_removal;

/// Signed-in-session persistence, and the admin clone of one account's session onto another.
pub mod signed_in_session;

/// The doors a deleted account's identities are refused at, and the explicit clear that reopens them.
pub mod import_tombstones;

/// Standing per-email pre-approval allow-list.
pub mod pre_approval;

/// Single-use invitations mailed to an address with no account.
pub mod invitation;

/// Lazy weather backfill — fills missing ambient temperature on activities
/// from start coordinates + start time via dravr-meteo.
pub mod weather_backfill;

/// Push an athlete's active training plan to a provider calendar and reconcile the ledger.
pub mod plan_calendar_push;

/// What kind of account a `TrainingPeaks` connection signed in with, and what a coach account is granted.
pub mod trainingpeaks_accounts;

/// A group's coach links coaching-platform roster athletes to members, who confirm; either side ends a link.
pub mod delegated_connections;

/// Where each athlete on a coach's coaching-platform roster stands with the coach's groups and links.
pub mod delegated_link_states;

/// The coaching-platform link a member who joins a coached group is proposed as they join.
pub mod delegated_link_on_join;

/// Whether a member's coaching-platform read goes through their human coach's own credential, decided once.
pub mod delegated_read;

/// Whether a linked member's wellness syncs through their human coach's key, decided at each sync.
#[cfg(feature = "health-sync")]
pub mod delegated_wellness;

/// What a human coach reads of a coached athlete's wellness: only what their link filed under `wellness_read`.
pub mod linked_wellness;

/// What a member lets their group's human coach do beyond reading their training: calendar writes, wellness reads.
pub mod coach_consents;

/// The coaching platforms a coach's own account reads group athletes through: `TrainingPeaks`, Intervals.icu.
pub mod coach_platform;

/// Why a delegated-connection step was refused, as the reason a client branches on.
pub mod delegation_refusal;

/// Whose data a provider push event is about: the token's owner, or the member a coach's confirmed link names.
pub mod webhook_owner;

/// Names a coaching group's AI agent and human coach for the person reading it.
pub mod group_staff;
