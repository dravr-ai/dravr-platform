// ABOUTME: pierre-server-local services that have not been extracted yet
// ABOUTME: Most domain services live in pierre-services, pierre-commands, pierre-chat-pipeline, etc.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! pierre-server-local services
//!
//! Wave 1 leaf services live in the `pierre-services` workspace crate.
//! Chat pipeline lives in `pierre-chat-pipeline`. Slash command parsing
//! lives in `pierre-commands`. Tool execution + group fitness live in
//! `pierre-tool-runtime`. The modules here are the ones that haven't
//! been extracted because they still touch pierre-server-internal
//! resources (Discord/Slack gateways, messaging ingress, endurance
//! training history compute, chat verdict materialization).

/// Importing an athlete's own export through dravr-barrage: stores, link custody, steps, sweeps.
pub mod archive_import;
/// Work this service delivers to itself through Cloud Tasks: task creation and delivery tokens.
pub mod cloud_tasks;
/// The untitled name a new conversation falls back to when nothing else names it.
#[cfg(any(
    feature = "client-chat",
    feature = "client-messaging",
    feature = "protocol-a2a"
))]
pub(crate) mod conversation_title;
/// One lock per conversation that every chat turn holds while it runs.
pub mod conversation_turn_lock;
/// The interrupted notice that closes a turn which stored its question and produced no reply.
// Needs the chat pipeline, which only `client-chat` brings in.
#[cfg(feature = "client-chat")]
pub(crate) mod failed_turn_notice;
/// Key rotation: the per-instance keyring reload and the rotation controller (carnet#1347)
pub mod key_rotation;
/// The lease a run holds on a recorded turn's row, and its hold as the chat pipeline reads it.
#[cfg(feature = "client-chat")]
pub mod turn_lease;
/// Tracks the detached turns a webhook starts, so shutdown can drain them.
pub mod turn_lifecycle;
/// Where a messaging turn is started: in this process, or as a Cloud Tasks request.
pub mod turn_runner;

/// Chat verdict service: maps ClaimVerdict rows into chat-facing wire shapes
pub mod chat_verdicts;
/// Client for the photograveur press service (Scene -> PNG).
pub mod photograveur_client;
/// The attribution a reply's charts and tables are drawn with (carnet#1154).
pub mod visual_attribution;

/// User-facing memory fact service: list and forget what the agent remembers (Sprint C5)
pub mod memory_facts;

/// User-facing persona cards handler: « Style de coaching » from the live contract registry
pub mod personas;

/// One cached activity's splits and laps for its view, read at most once per activity
pub mod activity_detail;

/// One cached activity's drawable route for the Home page, read at most once per activity
pub mod activity_route;

/// A completed workout's `.fit` file uploaded by the athlete: decoded, deduplicated, kept
pub mod activity_upload;

/// The deployment's blob store, which keeps every original file, and the drain of uploads into it
pub mod originals;

/// The periodic backfill that stores the samples of activities uploaded before the sample store held uploads
pub mod upload_streams_backfill;

/// The periodic recompute of the places athletes train from (carnet#1484)
pub mod places_worker;

/// The one-time recompute of every athlete's training history after the workout precedence rule changed
pub mod precedence_recompute;

/// The weekly promotion of every athlete's empty or unvouched resting HR, `VO2max` and weight anchors
#[cfg(feature = "tools-config")]
pub mod anchor_promotion;

/// The one-time repair giving every profile row its mirrored thresholds' origins (carnet#2155)
#[cfg(feature = "tools-config")]
pub mod threshold_origin_repair;

/// What one Terra webhook event carried, stored through the activity cache and the wellness store
#[cfg(feature = "provider-terra")]
pub mod terra_ingest;

/// The athlete's training status for Home: form and its band, the form trend, load against baseline
pub mod training_status;

/// The athlete's weekly training volume for Home: distance, time and climbing per sport, week by week
pub mod training_volume;

/// The athlete's gear ledger over their cached workouts: lazy default pairs, choices once per workout
pub mod gear_ledger;
/// An uploaded lab report read into pending FHIR Observations for the athlete's review (carnet#1544)
pub mod lab_documents;

/// Discord Gateway WebSocket client — bridges real-time messages and reactions to the webhook pipeline
#[cfg(feature = "client-messaging")]
pub mod discord_gateway;

/// The startup publish of the command menus to Telegram and Messenger, for the bot and page the binary names
#[cfg(feature = "client-messaging")]
pub mod channel_menus;

/// Slack Socket Mode WebSocket client — bridges real-time Slack events to the webhook pipeline
#[cfg(feature = "client-messaging")]
pub mod slack_socket;

/// Messaging ingress: OTP flow, channel linking, session resolution, slash command dispatch
#[cfg(feature = "client-messaging")]
pub mod messaging_ingress;

/// `feedback.recorded`: the one notify event thumbs, reactions and the feedback thread emit (carnet#1235).
#[cfg(any(feature = "client-chat", feature = "client-messaging"))]
pub(crate) mod feedback_events;

/// The Slack client the server's own Web API calls go through, addressed where the adapter factory says
#[cfg(any(feature = "client-chat", feature = "client-messaging"))]
pub(crate) mod ops_slack;

/// Account-approved notifier: email + localized message on each linked channel
#[cfg(feature = "client-messaging")]
pub(crate) mod user_approval_notifier;

/// Resolves a tenant's messaging channel to an outbound adapter and its config —
/// the seam every proactive sender shares.
#[cfg(feature = "client-messaging")]
pub mod adapter_resolver;

/// Backfill-completion notifier: pushes a "your history is ready" notice back to
/// the channel that triggered a historical activity backfill.
#[cfg(feature = "client-messaging")]
pub mod backfill_notifier;

/// The coaching text skill's turns: an A2A message entering the chat pipeline.
#[cfg(feature = "protocol-a2a")]
pub mod a2a_coaching;
/// A verified coach post the platform makes on its own initiative.
#[cfg(feature = "client-messaging")]
pub mod platform_post;

/// Where a post the coach makes on its own lands: the athlete's own thread,
/// and the messaging DM they last wrote from while its window is open.
#[cfg(feature = "client-messaging")]
pub(crate) mod post_delivery;

/// A question asked again on its asker's behalf, in their Home or a coach's
/// lane, and its answer delivered where they asked from (carnet#2048).
#[cfg(all(feature = "client-messaging", feature = "client-chat"))]
pub mod ask_privately;

/// The coach's first post once an athlete's data lands (carnet#831).
#[cfg(all(feature = "client-messaging", feature = "health-sync"))]
pub mod first_sync_post;

/// The athlete's tap answer to the day's check-in: its card, the human
/// coach's alert and the agent's proposal (carnet#1855).
#[cfg(feature = "client-messaging")]
pub(crate) mod check_in_answer;
/// The coach's check-in on the cadence the athlete chose (carnet#831).
#[cfg(feature = "client-messaging")]
pub mod check_in_post;
/// The agent's proposal after a check-in answer, queued as a Cloud Tasks
/// delivery so it runs inside a request (carnet#1352).
#[cfg(feature = "client-messaging")]
pub(crate) mod check_in_proposal;

/// The coach's morning brief of the athletes To handle holds (carnet#1791).
#[cfg(feature = "client-messaging")]
pub mod morning_brief;

/// Pausing and resuming a built-in routine through the setting it encodes
/// (carnet#1794).
#[cfg(feature = "client-messaging")]
pub(crate) mod builtin_routines;

/// The human coach's morning digest inside the brief: the day's check-ins,
/// the proposals waiting on their call, and the 15 h default (carnet#1856).
#[cfg(feature = "client-messaging")]
pub mod coach_digest;

/// The coach's athletes with words unread in their one-athlete room: the
/// « Mes athlètes » badge's one source (carnet#1988).
#[cfg(feature = "tools-groups")]
pub mod coach_unread;

/// One firing of a routine its owner built with the agent (carnet#1793).
#[cfg(feature = "client-messaging")]
pub(crate) mod custom_routine;

/// One firing of a routine a human coach built about an athlete or about
/// their roster (carnet#1886).
#[cfg(feature = "client-messaging")]
pub(crate) mod coach_routine;

/// One morning of the unusual-break routine: the reading under the athlete's
/// grant, and the message written from its counts (carnet#1793).
#[cfg(feature = "client-messaging")]
pub(crate) mod baseline_nudge;

/// The sweep every one-time announcement shares: each person told once, held
/// for their quiet hours, counts only. Started only by an admin route, so it
/// and its subjects are built with the admin API.
#[cfg(all(feature = "client-messaging", feature = "client-admin-api"))]
pub(crate) mod announcement;
/// The one-time notice asking accounts that owe the Terms, and are never
/// refused for them, to accept (carnet#1081).
#[cfg(all(feature = "client-messaging", feature = "client-admin-api"))]
pub(crate) mod legal_terms_announcement;
/// The one-time notice that Dravr credits itself in the workout names it
/// writes (carnet#2019).
#[cfg(all(feature = "client-messaging", feature = "client-admin-api"))]
pub(crate) mod workout_credit_announcement;

/// A coaching group's weekly digest as a routine: its clock, its firing, and
/// the row kept in step with the group's digest mode (carnet#1795).
#[cfg(all(feature = "client-messaging", feature = "client-groups"))]
pub(crate) mod group_digest_routine;

/// The commitment verdict as a routine: one athlete's morning pass, and the
/// routine kept in step with their commitments (carnet#1795).
#[cfg(feature = "client-messaging")]
pub(crate) mod commitment_verdict;

/// The claim on one firing of a routine: its day, or one landed activity
/// (ADR-036).
#[cfg(feature = "client-messaging")]
pub(crate) mod routine_claim;

/// Whether a routine's next post carries the offer to change it
/// (carnet#1793).
#[cfg(feature = "client-messaging")]
pub(crate) mod routine_change_offer;

/// The one-time offer to hand the lead to the agent for the athlete's main
/// sport (carnet#2207).
#[cfg(feature = "client-messaging")]
pub(crate) mod lead_offer;

/// The gates every unprompted post passes, read per kind and trigger
/// (ADR-036).
#[cfg(feature = "client-messaging")]
pub(crate) mod routine_gates;

/// The reminder that what someone asked for pauses after two silent weeks
/// (carnet#2020).
#[cfg(feature = "client-messaging")]
pub(crate) mod silence_reminder;

/// A message the platform words itself and says once to one person
/// (carnet#2026).
#[cfg(feature = "client-messaging")]
pub(crate) mod platform_notice;

/// Tells a coach their monthly reply pool is nearly spent (carnet#1062).
#[cfg(all(feature = "client-chat", feature = "client-messaging"))]
pub(crate) mod reply_pool_alert;

/// The alpha testers' reminders, 14 days before their access and the
/// founding offer end (carnet#2026).
#[cfg(feature = "client-messaging")]
pub(crate) mod cohort_reminder;

/// What the light reaction to a landed workout reads, and whether it is a
/// key session (carnet#2022).
#[cfg(feature = "client-messaging")]
pub(crate) mod landing_read;

/// The one engine that decides when the platform speaks first (ADR-036).
#[cfg(feature = "client-messaging")]
pub mod routine_engine;

/// Wakes the server when a routine is due: a Cloud Tasks task per slot.
#[cfg(feature = "client-messaging")]
pub mod routine_waker;

/// Queues the check that follows a refused provider sign-in (carnet#1837).
#[cfg(all(feature = "protocol-rest", feature = "provider-sciotte"))]
pub mod sign_in_follow_up;

/// Queues what a provider connect owes after it answers (carnet#1352).
#[cfg(feature = "protocol-rest")]
pub mod connect_follow_up;

/// Queues the roster probe an Intervals.icu key link owes (carnet#1920).
#[cfg(feature = "protocol-rest")]
pub(crate) mod coach_access_probe;

/// Queues the website's docs sign-in link as a Cloud Tasks delivery
/// (carnet#1352).
#[cfg(feature = "client-admin-api")]
pub mod website_sign_in_link;

/// The coach's reaction to a workout a live sync just landed (carnet#1486).
#[cfg(feature = "client-messaging")]
pub mod activity_landed_post;

/// Where a live write's landing goes: the coach's landing post, the
/// per-session digest, or both (carnet#1486).
pub mod session_landed;

/// The landing ledger's runner: each landing recorded before the write
/// returns, then run inside a request (carnet#1352).
pub mod session_landing_jobs;

/// Where sold extra replies are reported from: a Cloud Tasks task per
/// reply, the five-minute sweep and the daily reconcile (carnet#1062).
pub mod reply_overage_jobs;

/// The two ways a proactive notice reaches an athlete: out through a
/// messaging channel's adapter, or into a first-party conversation as a
/// persisted turn. Gated with the notifier and the first post it serves: the
/// channel arm needs the messaging adapters.
#[cfg(feature = "client-messaging")]
pub(crate) mod backfill_delivery;

/// The activity window a backfill-completion notice lists, read under each
/// provider's terms as a model may see it.
#[cfg(feature = "client-messaging")]
pub(crate) mod backfill_window;

/// Spawns the coaching background workers (outcome evaluator, archetype
/// aggregation, resumes).
pub mod coaching_workers;

/// Turns a commitment sweep's refresh request into background provider
/// fetches, so a quiet athlete's window still gets counted.
pub mod commitment_refresher;

/// The disconnect chokepoint for a withdrawn OAuth grant, and the reconnect
/// notice of the grant-only athlete it served (carnet#1494).
pub mod grant_withdrawal;
/// Assembles and starts the Strava seat reclaimer (carnet#505).
pub mod seat_reclaim_worker;

/// Assembles and starts the one retention sweep of provider data (carnet#1482).
pub mod retention_sweep_worker;

/// Request-driven re-read that keeps the Guardian and harness policy converged on the database
pub mod settings_freshness;

/// The periodic walk of each Strava athlete's history that seeds their
/// all-time best efforts before any is announced (carnet#582).
#[cfg(feature = "health-sync")]
pub mod personal_best_seed;

/// Delivers a swept commitment verdict back to the athlete, applying the
/// per-channel proactive-messaging policy.
#[cfg(feature = "client-messaging")]
pub mod commitment_reporter;

/// Posts a group's weekly digest into the group's bound chat — the
/// implementation of the weekly digest's chat seam.
#[cfg(all(feature = "client-messaging", feature = "client-groups"))]
pub mod group_chat_poster;

/// AuthService-backed credential refresher installed on the health-sync
/// storage post-Arc (the refresh path needs the composition-root runtime).
#[cfg(feature = "health-sync")]
pub mod health_sync_refresher;
