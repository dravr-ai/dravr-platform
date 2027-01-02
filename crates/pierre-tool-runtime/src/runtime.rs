// ABOUTME: Narrow runtime façade exposing only the bits tool implementations need
// ABOUTME: Lets tools/ depend on a focused surface instead of the full ServerContext god-object
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `ToolRuntime` — narrow service façade for tool execution.
//!
//! `ServerContext` (the canonical DI container in pierre-server, at
//! `crate::mcp::resources::ServerContext`) exposes 50+ services. Tools only
//! need a small subset (database, repos, cache, providers, tool registry, a
//! few prompts). `ToolRuntime` declares exactly that subset as a trait so:
//!
//! * tools cannot reach into unrelated services by accident,
//! * tool implementations sit in a leaf-ward crate that does not need to
//!   drag in everything `ServerContext` touches, and
//! * tests can substitute a hand-rolled fake instead of building a full
//!   `ServerContext`.
//!
//! `ServerContext` implements `ToolRuntime` over in pierre-server; the
//! `Arc<dyn ToolRuntime>` handle stored on `ToolExecutionContext::resources`
//! is just a narrow view of the same shared container.

use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use dravr_arpenteur::OwnOverpass;
use dravr_tronc::dates::Timestamp;
use dravr_tronc::iam::IdTokenSource;
use pierre_config::api_providers::ExternalServicesConfig;
use pierre_core::http_client::api_inner_client;
use pierre_core::models::TenantId;
use pierre_core::redaction;
use tracing::info;
use uuid::Uuid;

use crate::consent_offers::ConsentOfferStore;
use crate::envelope_notices::EnvelopeNotices;
use crate::guardian::{Guardian, GuardianTurns};
use crate::incomplete_window::IncompleteWindows;
use crate::private_asker::PrivateAsker;
use crate::reconnect::ReconnectOffers;
use crate::registry::ToolRegistry;
#[cfg(feature = "client-chat")]
use crate::state_refusal::StateRefusals;
use crate::tool_selection::ToolSelectionService;
use crate::turn_tools::TurnTools;
use dravr_cageux::config::intelligence::IntelligenceConfig;
use pierre_cache::Cache;
use pierre_config::environment::ServerConfig;
use pierre_contremaitre::cageux_config::CageuxConfigRegistry;
use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
use pierre_contremaitre::TrainingCatalogueRegistry;
use pierre_database::backends::factory::Database;
use pierre_database::database::repositories::AgentsRepository;
use pierre_database::repositories::{BackfillJobKind, ProviderPurge};
use pierre_database::RepositoryRegistry;
use pierre_fitness_compute::weather_clients::WeatherClients;
use pierre_llm::LlmProvider;
use pierre_providers::originals::OriginalsStore;
use pierre_providers::ProviderRegistry;
use pierre_runtime_context::{AdminConfigLookup, DataContext};
use pierre_services::group_chat_poster::GroupChatPoster;
use pierre_services::live_activities::{LandedSession, LiveActivityStore};
use pierre_services::user_routines::{BuiltinRoutines, RoutineScheduler};

#[cfg(feature = "health-sync")]
use dravr_enforme::SyncOrchestrator;
#[cfg(feature = "client-notifications")]
use pierre_notifications::NotificationService;

/// A background read that finished, and the conversation it answers
/// ([`BackfillNotifier::push_backfill_complete`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackfillCompletion<'job> {
    /// The athlete.
    pub user_id: Uuid,
    /// The tenant that owns the rows.
    pub tenant_id: TenantId,
    /// The conversation that asked.
    pub pierre_conversation_id: &'job str,
    /// The backend that was read.
    pub provider: &'job str,
    /// The read window's `after` lower bound in unix seconds (`0` when the
    /// read had none).
    pub after_ts: i64,
    /// The net distinct activities the read wrote.
    pub activity_count: usize,
    /// What finished: the answer a [`BackfillJobKind::LiveRead`] owes depends
    /// on whether the athlete has asked something newer since.
    pub kind: BackfillJobKind,
    /// The athlete's message a live read answers; `None` for every other
    /// kind, and for a read no stored message asked.
    pub asked_message_id: Option<&'job str>,
    /// A [`BackfillJobKind::LiveRead`] that never landed: every attempt
    /// failed, so nothing new is stored. Its re-ask is answered from what
    /// was, labelled as the provider being unavailable, which the model
    /// words; no note or list says data landed. `false` for every other kind.
    pub provider_unavailable: bool,
}

impl<'job> BackfillCompletion<'job> {
    /// A finished [`BackfillJobKind::Backfill`] of `activity_count`
    /// activities from `provider`, back to `after_ts`.
    #[must_use]
    pub const fn backfill(
        user_id: Uuid,
        tenant_id: TenantId,
        pierre_conversation_id: &'job str,
        provider: &'job str,
        after_ts: i64,
        activity_count: usize,
    ) -> Self {
        Self {
            user_id,
            tenant_id,
            pierre_conversation_id,
            provider,
            after_ts,
            activity_count,
            kind: BackfillJobKind::Backfill,
            asked_message_id: None,
            provider_unavailable: false,
        }
    }
}

/// What asked for a history walk, logged so a walk can be traced to its ask.
///
/// It changes nothing of what the walk does, whether it was asked through
/// `activity_backfill::history_walk::start_history_walk` or resumed alone
/// through `resume_incomplete_walk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkTrigger {
    /// The athlete just connected the provider: a sign-in stored a session,
    /// or an OAuth grant landed.
    Connected,
    /// A connect's first data landed (the first sync).
    FirstSync,
    /// A read of the history found depth missing.
    DepthMissing,
    /// The personal-best seed found an athlete whose history no walk copied.
    Seed,
    /// The resume sweep found a history whose walk an older capture read, or
    /// that ended incomplete, with nobody asking for it.
    CaptureMoved,
    /// A step of the walk found its phase taken by a purge while it ran, and
    /// asked again once it stopped: a grant connected meanwhile reopens it.
    PhaseReset,
    /// The head refresh of a session the walk windows count succeeded (the
    /// capture sweep, or a chat turn's live read of its list head): its walk
    /// that ended incomplete is resumed from its cursor, and no other walk
    /// is asked.
    HeadRefreshed,
}

/// A history walk that reached the end of the athlete's history
/// ([`BackfillNotifier::push_history_walk_complete`]). No conversation asked
/// for it: a connection or a first sync did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryWalkCompletion<'job> {
    /// The athlete.
    pub user_id: Uuid,
    /// The tenant that owns the rows.
    pub tenant_id: TenantId,
    /// The backend that was walked.
    pub provider: &'job str,
    /// The start of the oldest activity the walked key holds.
    pub oldest: Timestamp,
    /// The activities the whole walk wrote, every step's.
    pub activity_count: usize,
}

/// A detail walk that ended having stored segment efforts
/// ([`BackfillNotifier::push_detail_walk_complete`]).
///
/// No conversation waits on it: the ask that recorded it was answered with
/// what was read then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetailWalkCompletion<'job> {
    /// The athlete.
    pub user_id: Uuid,
    /// The tenant that owns the rows.
    pub tenant_id: TenantId,
    /// The backend the walk read through.
    pub provider: &'job str,
    /// When the ask that recorded the walk was made (unix ms): the walk's
    /// identity, which its one post is claimed under.
    pub asked_at_ms: i64,
    /// The activities whose segment efforts the whole walk stored.
    pub activity_count: usize,
}

/// Best-effort sink that pushes a "your historical backfill finished" notice
/// back to the messaging channel that triggered it.
///
/// A deep-history `get_activities` ask on a session-read mirror provider warms
/// the durable cache off the request path (see [`crate::activity_backfill`]) and
/// returns silently. When the originating turn came from a messaging channel,
/// the backfill job can later resolve that channel from the Pierre conversation
/// id and ping the user that their older history is now ready.
///
/// The push is best-effort: the implementation owns its own error handling and
/// returns unit, so a notification failure never affects the backfill itself.
///
/// The same seam carries the chat half of the provider-reconnect notice
/// ([`BackfillNotifier::push_reauth_to_chat`]): the messaging
/// adapters, the channel-link rows and the link-token secret it needs live in
/// the server crate, behind the implementation.
#[async_trait]
pub trait BackfillNotifier: Send + Sync {
    /// Answer the conversation a finished background read was asked from
    /// ([`BackfillCompletion`]). Best-effort — implementations swallow and
    /// log their own failures.
    ///
    /// The completion's `after_ts` keys the durable cross-replica dedup
    /// claim, so the answer is sent exactly once per `(user, provider,
    /// window)` even when several replicas finish the same read. A live read
    /// whose asking message is no longer the conversation's newest gets a
    /// one-line note that its data landed instead of an answer to a question
    /// the athlete has moved on from.
    async fn push_backfill_complete(&self, completion: BackfillCompletion<'_>);

    /// Tell the athlete a history walk no conversation asked for reached the
    /// end of their history ([`HistoryWalkCompletion`]): one short message in
    /// their personal thread naming the oldest year it reached and how many
    /// activities it brought in. Sent once per `(user, provider, oldest
    /// activity)` across replicas. Best-effort — implementations swallow and
    /// log their own failures.
    async fn push_history_walk_complete(&self, completion: HistoryWalkCompletion<'_>);

    /// Tell the athlete a detail walk ended having stored the segment efforts
    /// of `activity_count` of their activities ([`DetailWalkCompletion`]):
    /// one short line in their personal thread, counts only, never a
    /// segment's name. Sent once per walk, `(user, provider, asked_at_ms)`,
    /// across replicas, so a later walk tells its own end. Best-effort —
    /// implementations swallow and log their own failures.
    async fn push_detail_walk_complete(&self, completion: DetailWalkCompletion<'_>);

    /// Answer the conversation behind `pierre_conversation_id` that
    /// `provider`'s session expired and must be reconnected — a localized
    /// message plus a one-time hosted-login link, routed to the originating
    /// channel (any channel) via the same rail as
    /// [`Self::push_backfill_complete`].
    ///
    /// Fired from a background job, where an auth failure would
    /// otherwise be silent (the foreground tool loop already nudges inline).
    /// It is the conversation's answer, not the connection's notice: the flag
    /// and the once-per-transition notice are
    /// [`crate::protocol::reauth_notice::flag_needs_reauth`]'s, which the
    /// backfill runs first. This is not deduped: the link is re-sent on every
    /// expired-session backfill the athlete asks for until they reconnect, so
    /// a first link that was broken or never clicked does not silence them.
    /// Implementations swallow and log their own failures.
    async fn push_provider_reauth(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        pierre_conversation_id: &str,
        provider: &str,
    );

    /// Send the chat half of the reconnect notice on one chat, the one a
    /// notification's relay takes (carnet#1948): the open DM `user_id` last
    /// wrote from or, with none of those open, a Telegram, Slack or Discord
    /// link they never wrote on. The reconnect sentence is in that link's
    /// locale, with a one-time sign-in link minted for that channel where
    /// `provider` has a hosted login, and the same sentence without one
    /// otherwise. With no open chat, each DM whose window closed is reported
    /// held. Returns 1 when the chat accepted it, else 0.
    ///
    /// Called only by [`crate::protocol::reauth_notice`], after it won the
    /// connection's once-per-transition claim, so an implementation sends
    /// unconditionally. Best-effort: a chat whose channel is unconfigured is
    /// logged and sent nothing, and no other chat is tried; one that refuses
    /// the send is queued for retry, bounded by the link's life and, as
    /// `retry` says, by the connection staying `needs_reauth`, and is not
    /// counted.
    async fn push_reauth_to_chat(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        retry: ReauthRetry,
    ) -> usize;
}

/// How long a reconnect notice's chat copy that a channel refused stays owed
/// to the athlete, for the retry worker that re-sends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReauthRetry {
    /// While the connection stays `needs_reauth`: the athlete reconnecting,
    /// or the connection going, makes the notice moot, and the queued copy
    /// is cancelled. Bounded by the link's life too.
    WhileFlagged,
    /// Until the link in it would expire, whatever the connection's rows: a
    /// withdrawn grant's rows are deleted right after its notice is claimed,
    /// so they cannot say whether the athlete is still owed it.
    UntilLinkExpires,
}

/// Where a live write's landing goes (carnet#1486).
///
/// The activity store decides the landing inside its own ingest; the writer
/// only hands it on, and awaits the hand-off: the sink records the landing
/// before it returns and runs it later, inside a request of its own
/// (carnet#1352), so a writer that returns has not left the landing on a
/// task nothing waits for. Best-effort: the sink logs its own failures.
#[async_trait]
pub trait SessionLandedSink: Send + Sync {
    /// A live write landed `session` for the athlete: record it, and start
    /// the run that reacts to it. Never runs the reaction on the caller's
    /// path but where nothing could record it.
    async fn record_landing(&self, user_id: Uuid, tenant_id: TenantId, session: LandedSession);
}

/// Narrow façade over the server's shared services that tool implementations
/// are allowed to depend on.
///
/// Implemented by `ServerContext` for production. Tests can implement it on
/// their own fakes if they only want to wire a subset of the dependencies.
pub trait ToolRuntime: Send + Sync + 'static {
    /// Database handle (for lifecycle and system settings — most data
    /// access should go through [`Self::repos`]).
    fn database(&self) -> &Arc<Database>;

    /// Repository registry — primary data-access surface.
    fn repos(&self) -> &Arc<RepositoryRegistry>;

    /// Shared cache layer.
    fn cache(&self) -> &Arc<Cache>;

    /// The files athletes uploaded, kept in the deployment's blob store.
    fn originals(&self) -> &Arc<OriginalsStore>;

    /// Server configuration (immutable runtime settings).
    fn config(&self) -> &Arc<ServerConfig>;

    /// Registry of fitness providers (Strava, Garmin, …).
    fn provider_registry(&self) -> &Arc<ProviderRegistry>;

    /// The context's weather clients (history, forecast, place geocoder), on
    /// the origins the deployment's weather configuration names. Every
    /// weather call a tool makes goes through these.
    fn weather(&self) -> &Arc<WeatherClients>;

    /// Dravr's own Overpass instance, which route discovery asks before the
    /// public ones; `None` when the deployment runs none. One value for the
    /// process, so its identity-token cache outlives a single search.
    fn own_overpass(&self) -> Option<&OwnOverpass>;

    /// Hot-reloadable `IntelligenceConfig` snapshot registry.
    fn cageux_config_registry(&self) -> &Arc<CageuxConfigRegistry>;

    /// The string catalogue registry, for tools that hand the agent a fact as
    /// a sentence in the athlete's locale.
    fn messaging_strings_registry(&self) -> &Arc<MessagingStringsRegistry>;

    /// Convenience: snapshot of the current `IntelligenceConfig`.
    fn cageux_config(&self) -> Arc<IntelligenceConfig<true>> {
        self.cageux_config_registry().current()
    }

    /// Admin config lookup — the compliance rail resolves the tenant's
    /// three-zone cuts (`tid_cuts.*`) through it.
    ///
    /// `None` when admin config is not wired into the running server; the
    /// rail then places bands on the catalogue defaults, which are
    /// `TidCuts::default()`. Returns an owned `Arc` because the concrete
    /// service in `pierre-server` is not stored as a trait object.
    fn admin_config(&self) -> Option<Arc<dyn AdminConfigLookup>>;

    /// Tool registry (for discovery / introspection from inside tools).
    fn tool_registry(&self) -> &Arc<ToolRegistry>;

    /// Tool-selection scoring service.
    fn tool_selection(&self) -> &Arc<ToolSelectionService>;

    /// The effective [`Guardian`] (per-turn budget policy) for this
    /// dispatch: the hot-reloadable
    /// [`crate::guardian::config::GuardianConfigRegistry`] snapshot of the
    /// stored `guardian_config` row. Because the snapshot can be swapped by an
    /// admin update between calls, a caller needing a consistent policy across
    /// several reads binds ONE returned `Arc` locally rather than re-fetching
    /// mid-flow.
    fn guardian(&self) -> Arc<Guardian>;

    /// The process-wide, tenant-scoped per-turn budget store. Shared
    /// across every dispatch path — including the executor an ACP agent's
    /// tool-host surface holds — so a turn's budget accumulates no matter which
    /// path serves each tool call.
    fn guardian_turns(&self) -> &Arc<GuardianTurns> {
        static TURNS: LazyLock<Arc<GuardianTurns>> =
            LazyLock::new(|| Arc::new(GuardianTurns::new()));
        &TURNS
    }

    /// The process-wide store of the served-without-a-provider offer one turn
    /// raised. Shared across every dispatch path for the same reason
    /// [`Self::guardian_turns`] is: the Copilot-headless loop's tools run in an
    /// ACP subprocess whose calls land on the tool-host surface's own executor,
    /// so the offer stamped there reaches the loop only through a shared store.
    fn reconnect_offers(&self) -> &Arc<ReconnectOffers> {
        static OFFERS: LazyLock<Arc<ReconnectOffers>> =
            LazyLock::new(|| Arc::new(ReconnectOffers::new()));
        &OFFERS
    }

    /// The one write path of every live provider read (carnet#1482).
    fn live_activities(&self) -> &Arc<dyn LiveActivityStore>;

    /// The one provider data purge: the tables, then the live store's
    /// records of the provider (carnet#1482).
    fn provider_purge(&self) -> &Arc<dyn ProviderPurge>;

    /// The process-wide store of the envelope findings one headless turn's
    /// writes reported (carnet#1495). Shared for the reason
    /// [`Self::reconnect_offers`] is: the headless loop's tools run on the
    /// tool-host surface's own executor.
    fn envelope_notices(&self) -> &Arc<EnvelopeNotices> {
        static NOTICES: LazyLock<Arc<EnvelopeNotices>> =
            LazyLock::new(|| Arc::new(EnvelopeNotices::new()));
        &NOTICES
    }

    /// The process-wide store of the AI consents one headless turn's reads
    /// offered as switches under the reply (carnet#1968). Shared for the
    /// reason [`Self::reconnect_offers`] is: the headless loop's tools run on
    /// the tool-host surface's own executor.
    fn consent_offers(&self) -> &Arc<ConsentOfferStore> {
        static OFFERS: LazyLock<Arc<ConsentOfferStore>> =
            LazyLock::new(|| Arc::new(ConsentOfferStore::new()));
        &OFFERS
    }

    /// The process-wide store of the tools each outside caller's turn ran
    /// (carnet#1543). Shared for the reason [`Self::reconnect_offers`] is: a
    /// headless turn's tools run on the tool-host surface's own executor.
    fn turn_tools(&self) -> &Arc<TurnTools> {
        static TOOLS: LazyLock<Arc<TurnTools>> = LazyLock::new(|| Arc::new(TurnTools::new()));
        &TOOLS
    }

    /// The process-wide store of the turns that read an incomplete activity
    /// window. Shared across every dispatch path for the same reason
    /// [`Self::reconnect_offers`] is: a headless turn's tools run on the
    /// tool-host surface's own executor, so the mark reaches the loop only
    /// through a shared store.
    fn incomplete_windows(&self) -> &Arc<IncompleteWindows> {
        static WINDOWS: LazyLock<Arc<IncompleteWindows>> =
            LazyLock::new(|| Arc::new(IncompleteWindows::new()));
        &WINDOWS
    }

    /// The process-wide store of the loopback calls each turn's state
    /// refused (carnet#2041). Shared for the reason
    /// [`Self::reconnect_offers`] is: a headless turn's tools run on the
    /// tool-host surface's own executor, so its round learns which of them
    /// were refused only through a shared store.
    #[cfg(feature = "client-chat")]
    fn state_refusals(&self) -> &Arc<StateRefusals> {
        static REFUSALS: LazyLock<Arc<StateRefusals>> =
            LazyLock::new(|| Arc::new(StateRefusals::default()));
        &REFUSALS
    }

    /// Coaches repository (kept as a method because it returns `&dyn`).
    fn agents_manager(&self) -> &dyn AgentsRepository;

    /// Optional LLM provider (when configured).
    fn llm_provider(&self) -> Option<&Arc<dyn LlmProvider>>;

    /// Hot-reloadable evidence registry for claim verification.
    ///
    /// Gated behind the `contremaitre` feature because the registry only
    /// exists when the contremaitre GitHub-sync subsystem is wired in.
    fn evidence_registry(&self) -> &Arc<pierre_contremaitre::EvidenceRegistry>;

    /// Hot-reloadable training catalogue — the workout template bank, the
    /// flavours, the season skeletons and the selection table, seeded from
    /// the compiled-in mirror and overlaid by the contremaitre sync.
    fn training_catalogue(&self) -> &Arc<TrainingCatalogueRegistry>;

    /// Materialize a [`DataContext`] (the focused data-access slice).
    fn data(&self) -> DataContext;

    /// Optional best-effort notifier that pushes a backfill-completion notice
    /// back to the messaging channel that triggered a historical
    /// [`crate::activity_backfill`] job. Defaults to `None` so existing
    /// `ToolRuntime` impls (and test fakes) keep compiling unchanged; the
    /// production `ServerContext` overrides it once the push lands.
    fn backfill_notifier(&self) -> Option<&Arc<dyn BackfillNotifier>> {
        None
    }

    /// Optional seam into a group's own bound Telegram, Slack or Discord
    /// chat, through which a coach's plan publish leaves its room post there
    /// too (carnet#1249). Defaults to `None` — a build without messaging has
    /// no chat to post into, and the post stays in the group's room
    /// transcript; the production `ServerContext` overrides it.
    fn group_chat_poster(&self) -> Option<&Arc<dyn GroupChatPoster>> {
        None
    }

    /// Optional seam that asks a question again in its asker's private
    /// place: their Home, or a coach's lane (carnet#2048). Defaults to `None`
    /// — a build without it never offers `answer_privately`; the production
    /// `ServerContext` overrides it.
    fn private_asker(&self) -> Option<&Arc<dyn PrivateAsker>> {
        None
    }

    /// Optional seam a live write hands the workout it landed to
    /// (carnet#1486): the server's sink posts the coach's reaction or sends
    /// the per-session digest. Defaults to `None` — a runtime with no server
    /// behind it announces nothing; the production `ServerContext` overrides
    /// it.
    fn session_landed_sink(&self) -> Option<Arc<dyn SessionLandedSink>> {
        None
    }

    /// Optional seam into the routine engine, through which a routine an
    /// outside AI tool resumed has its next firing queued (carnet#1794), and a
    /// change to the athlete's own plan the wake that tells their coach
    /// (carnet#2216).
    /// Defaults to `None` — a build without the engine writes the row with
    /// its next firing and the engine's reconcile queues the wake; the
    /// production `ServerContext` overrides it.
    fn routine_scheduler(&self) -> Option<&dyn RoutineScheduler> {
        None
    }

    /// Optional seam through which a built-in routine (the check-in, a human
    /// coach's morning brief) is paused or resumed by the setting it encodes
    /// (carnet#1794). Defaults to `None` — a build without messaging runs no
    /// built-in routine, and a call for one is refused; the production
    /// `ServerContext` overrides it.
    fn builtin_routines(&self) -> Option<&dyn BuiltinRoutines> {
        None
    }

    /// Optional notification service (present when `client-notifications`
    /// is enabled and a notification backend is wired).
    #[cfg(feature = "client-notifications")]
    fn notification_service(&self) -> Option<&Arc<NotificationService>>;

    /// Sync orchestrator for refreshing fitness data from providers.
    #[cfg(feature = "health-sync")]
    fn sync_orchestrator(&self) -> Option<&Arc<SyncOrchestrator>>;
}

/// Dravr's own Overpass instance, from `OVERPASS_SELF_HOSTED_URL` and
/// `OVERPASS_SELF_HOSTED_AUDIENCE` (carnet#1940), or `None` when the
/// deployment runs none and route discovery walks the public instances.
///
/// The one place both the server and the live route-discovery lane build it,
/// so the lane asks the instance the way a deployment does. One
/// identity-token source per call: a caller holds the value for the process,
/// so a token is minted once an hour, not once per route search. No audience
/// sends no token, the shape of a loopback instance.
#[must_use]
pub fn own_overpass_from_config(services: &ExternalServicesConfig) -> Option<OwnOverpass> {
    let origin = services.overpass_self_hosted_url.clone()?;
    let id_tokens = services
        .overpass_self_hosted_audience
        .as_ref()
        .map(|audience| Arc::new(IdTokenSource::new(audience, api_inner_client().clone())));
    info!(
        origin = %redaction::redact_url(&origin),
        authenticated = id_tokens.is_some(),
        "Route discovery asks Dravr's own Overpass instance first"
    );
    Some(OwnOverpass { origin, id_tokens })
}
