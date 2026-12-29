// ABOUTME: Notification facade — the dravr-commere dispatcher plus the platform's own delivery sinks
// ABOUTME: Owns the NotificationChannelSink SPI so a notification can reach a linked chat channel

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pierre Notifications
//!
//! Where the platform's own delivery sinks compose onto `dravr-commere`.
//!
//! The notification models, persistence, preference/quiet-hours/frequency
//! policy and cron scheduling all live in that standalone crate.
//!
//! `dravr-commere`'s dispatcher has exactly one sink: it persists the
//! notification row, which the clients read through their notification feed.
//!
//! The native app's phones are pushed through APNs (carnet#1857) once
//! [`NotificationService::with_apns`] attaches a client: a persisted
//! notification whose recipient's door opens the app, and that is not a
//! product update, goes to each of the recipient's active devices in the
//! tenant that allows alerts and whose sign-in is still live. A device whose
//! sign-in ended is deactivated instead. Without a client nothing is pushed
//! and the stored row is all there is.
//!
//! An athlete who talks to Dravr on Telegram, Slack or `WhatsApp` would
//! therefore see a notification only when they next open the app — not for
//! training, not for recovery, not for agent follow-ups.
//! [`NotificationChannelSink`] is the seam that reaches them where they are,
//! for every category at once:
//! [`NotificationService::dispatch_event`] and
//! [`NotificationService::dispatch_with_tier`] run the upstream pipeline first,
//! so preferences, quiet hours and frequency caps decide as they always did,
//! and deliver to the linked channel only when the pipeline actually accepted
//! the notification.
//!
//! The sink is an SPI rather than a direct dependency because the messaging
//! adapters, channel-link repository and localized string registry live above
//! this crate; the concrete implementation is
//! `pierre_services::notification_channel_sink::MessagingChannelSink`, wired at
//! startup. This mirrors how `pierre_services::provider_refresh` takes its push
//! notifier as a trait.

use std::borrow::Cow;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::notifications::apns::ApnsClient;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{DoorReach, DoorTopic, NotificationRoom};
use pierre_core::transport::TransportPolicy;
use serde_json::json;
use tracing::{debug, info, warn};
use uuid::Uuid;

// Re-export all public modules from dravr-commere
pub use dravr_commere::constants;
pub use dravr_commere::models;

/// The closed product-event vocabulary a notification row records, and the
/// catalogue keys the sentence is rendered from at read time.
pub mod events;

/// The persona push-tier ladder, per-user push policy, and the
/// [`PersonaPolicyGate`] SPI the dispatch facade resolves policies through.
pub mod policy;

/// Event-shaped helpers that declare a product event and fire it through
/// [`NotificationService::dispatch_event`], so every product event reaches
/// the platform's sinks and not only the upstream two.
pub mod triggers;

// Re-export primary public types at crate root
pub use dravr_commere::{
    CommereError, CommereResult, DispatchOutcome, DispatchRequest, PushOptions, SuppressionReason,
    TenantId,
};
pub use events::{EventDispatch, NotificationActionSpec, NotificationEvent, SubjectAthlete};
pub use policy::{DigestCadence, PersonaPolicyGate, PushPolicy, PushTier};

/// The push routing field naming the event, its stored `notification_type`
/// (`check_in`, `coach_digest`, …): every push carries it beside the `v` and
/// `notification_id` dravr-commere sets.
const PUSH_EVENT_FIELD: &str = "event";

/// The route keys a product event's push carries as routing fields when its
/// route sets them as strings: where tapping the notification opens, as the
/// feed's own `data` names it.
const PUSH_ROUTE_FIELDS: [&str; 3] = ["screen", "action", "id"];

/// The push routing field naming the athlete a coach's notice is about, by
/// id: a coach's decision push sends it back, and a tap on any other opens
/// that athlete.
pub(crate) const PUSH_ATHLETE_FIELD: &str = "athlete_user_id";

/// JSON key marking a persisted notification the persona policy withheld from
/// every channel.
///
/// The persona digest returns rows carrying this marker on the cadence the
/// recipient's persona contract names; the in-app list shows them like any
/// other notification.
pub const PERSONA_GATED_DATA_KEY: &str = "persona_gated";

/// Whether an accepted notification also goes out on the chat the channel
/// sink picks for the recipient, or stays in the app (the stored row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChannelFanOut {
    /// The stored row and the channel sink's chat: the open DM the recipient
    /// last wrote from (carnet#1948).
    ChannelSink,
    /// The stored row only.
    InAppOnly,
}

/// Where a notification about one room goes for its recipient: their
/// notification door (carnet#1860).
///
/// Implemented once, by `pierre_services::notification_door::DoorResolver`,
/// and consumed once, by the delivery step behind every dispatch: an SPI for
/// the reason [`NotificationChannelSink`] is one, the doors, the chat links
/// and the groups all live above this crate. The decision itself is
/// [`pierre_core::models::DoorFacts::reach`].
#[async_trait]
pub trait DoorGate: Send + Sync {
    /// Where a notification about `topic` in `room` reaches `user_id` now.
    /// A gate that cannot read the door answers both, so no notification is
    /// lost to a failed read.
    async fn reach(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        room: NotificationRoom,
        topic: DoorTopic,
    ) -> DoorReach;
}

/// The room a notification is about, and whether the room's chat already
/// carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoomDelivery {
    /// The room whose door decides where it goes.
    pub room: NotificationRoom,
    /// What it is about, where that changes the door.
    pub topic: DoorTopic,
    /// The room's chat already received this notification's content (the
    /// group's weekly digest posted into its connected chat): the chat door
    /// is then served by the chat itself, and no direct message repeats it.
    pub posted_in_chat: bool,
}

impl RoomDelivery {
    /// A message in the recipient's personal room: what every notification
    /// that names no room is about.
    #[must_use]
    pub const fn personal() -> Self {
        Self {
            room: NotificationRoom::Personal,
            topic: DoorTopic::Message,
            posted_in_chat: false,
        }
    }

    /// A message in `room` whose content the room's chat does not carry.
    #[must_use]
    pub const fn message_in(room: NotificationRoom) -> Self {
        Self {
            room,
            topic: DoorTopic::Message,
            posted_in_chat: false,
        }
    }

    /// The day's check-in in the recipient's personal room: once it was
    /// answered on the chat, the app door stays shut on it for the day.
    #[must_use]
    pub(crate) const fn check_in() -> Self {
        Self {
            room: NotificationRoom::Personal,
            topic: DoorTopic::CheckIn,
            posted_in_chat: false,
        }
    }
}

/// Whether the sign-in a device was registered under is still live.
///
/// Implemented once, by `pierre_services::device_sign_ins::SessionFamilies`,
/// and consumed once, by the push step behind every dispatch: an SPI for the
/// reason [`DoorGate`] is one, the sign-ins live above this crate. A device
/// whose sign-in ended — signed out, revoked with the account's other
/// sign-ins, replayed, or lapsed — is never pushed again and is deactivated.
#[async_trait]
pub trait DeviceSignIns: Send + Sync {
    /// Whether `user_id`'s sign-in `grant_id` is still live.
    ///
    /// # Errors
    ///
    /// When the sign-in cannot be read: the device is then skipped for this
    /// push and kept.
    async fn sign_in_live(&self, user_id: Uuid, grant_id: &str) -> AppResult<bool>;

    /// Whether `user_id`'s account may be pushed now: `false` while it is
    /// suspended, pending approval, deactivated or refused for the Terms it
    /// owes, or when it no longer exists. Read at every send, so lifting a
    /// suspension restores the push with no new registration: the devices
    /// are skipped, never deactivated.
    ///
    /// # Errors
    ///
    /// When the account cannot be read: nothing is pushed for this
    /// notification, and every device is kept.
    async fn account_open(&self, user_id: Uuid) -> AppResult<bool>;
}

/// The APNs client every push goes through, and the sign-ins each device is
/// checked against before it is sent to.
struct Apns {
    /// Shared with the composition root that built it; one client, and its
    /// cached provider token, serves every concurrent dispatch.
    client: Arc<ApnsClient>,
    /// Shared with the composition root: the one reader of the sign-ins,
    /// called from every concurrent dispatch.
    sign_ins: Arc<dyn DeviceSignIns>,
}

/// Both doors: what a dispatch reaches with no door gate attached.
const EVERY_DOOR: DoorReach = DoorReach {
    app: true,
    chat: true,
};

/// A platform delivery sink for an accepted notification.
///
/// Implemented once, by the messaging sink in `pierre-services`, and consumed
/// once, by the delivery step behind [`NotificationService::dispatch_event`]
/// and [`NotificationService::dispatch_with_tier`]. Delivery is best-effort by
/// contract: a sink must not fail the dispatch, because the notification is
/// already persisted and visible in-app by the time a sink runs. It reports
/// how many channels it reached, which is how a caller that must know whether
/// the recipient was reached outside the app (see
/// [`Delivery::reached_outside_the_app`]) learns it.
#[async_trait]
pub trait NotificationChannelSink: Send + Sync {
    /// Deliver `request` on whatever channels this sink owns, returning how
    /// many accepted it.
    ///
    /// Called only for notifications the upstream pipeline accepted — never
    /// for one suppressed by category, quiet hours or a frequency cap.
    async fn deliver(&self, request: &DispatchRequest) -> usize;
}

/// How far one [`NotificationService::dispatch_event`] got.
#[derive(Debug)]
pub struct Delivery {
    /// The pipeline's verdict. [`DispatchOutcome::Persisted`] also
    /// stands for a notification the persona gate withheld from every
    /// channel.
    pub outcome: DispatchOutcome,
    /// Linked chat channels the channel sink delivered it to; zero when the
    /// notification was suppressed, persona-gated, dispatched to the app
    /// alone, kept off the chat by the recipient's door or already carried by
    /// the room's chat, or the recipient links no channel.
    pub channels: usize,
    /// The recipient's phones APNs accepted it for; zero when it was
    /// suppressed, persona-gated, kept off the app by the recipient's door,
    /// a product update, or no APNs client is attached, and when no device
    /// of theirs allows alerts under a live sign-in. Accepted is not read.
    pub devices: usize,
}

impl Delivery {
    /// Whether the notification reached its recipient outside the app: a
    /// message on at least one linked chat channel, or an alert APNs accepted
    /// for at least one of their phones. A notification that was only
    /// persisted is in the in-app list, which the recipient sees only when
    /// they next open the app.
    #[must_use]
    pub const fn reached_outside_the_app(&self) -> bool {
        self.channels > 0 || self.devices > 0
    }
}

/// The user-facing text of one notification, rendered in one locale.
#[derive(Debug, Clone)]
pub struct NotificationText {
    /// The notification headline.
    pub title: String,
    /// The notification body.
    pub body: String,
    /// Action-button labels, in the order [`EventDispatch::actions`] declares
    /// them. Empty when the event attaches no buttons.
    pub action_titles: Vec<String>,
}

impl NotificationText {
    /// The catalogue keys themselves, for a service assembled without a
    /// localizer.
    ///
    /// Such a service holds no string catalogue and no way to read the
    /// recipient's locale, so the only honest thing it can persist is the key
    /// naming the sentence. The notification centre renders the row from its
    /// event and parameters regardless of what the columns hold, and every
    /// deployment wires a localizer, since the composition root wires one
    /// unconditionally.
    #[must_use]
    pub fn keys(dispatch: &EventDispatch) -> Self {
        Self {
            title: dispatch.event.title_key().to_owned(),
            body: dispatch.event.body_key().to_owned(),
            action_titles: dispatch.actions.as_ref().map_or_else(Vec::new, |actions| {
                actions
                    .iter()
                    .map(|action| {
                        events::action_label_key(action.id)
                            .unwrap_or(action.id)
                            .to_owned()
                    })
                    .collect()
            }),
        }
    }
}

/// Renders a product event as the sentence one recipient reads.
///
/// Implemented once, by `pierre_services::notification_localizer`, and
/// consumed once, by [`NotificationService::dispatch_event`]. It is an SPI
/// rather than a direct dependency for the same reason
/// [`NotificationChannelSink`] is: the string catalogue and the user
/// repository that holds each athlete's locale both live above this crate.
#[async_trait]
pub trait NotificationLocalizer: Send + Sync {
    /// The title, body and action labels for `dispatch`, in the recipient's
    /// stored locale.
    async fn localize(&self, dispatch: &EventDispatch) -> NotificationText;

    /// The words a phone's lock screen shows for `dispatch` in place of its
    /// own, in the recipient's stored locale: the event's
    /// [`NotificationEvent::lock_screen_keys`], or `None` when it has none.
    /// They carry no parameter, so no action labels either.
    async fn localize_for_lock_screen(&self, dispatch: &EventDispatch) -> Option<NotificationText>;
}

/// The platform's notification service.
///
/// `dravr-commere`'s pipeline plus the delivery sinks this platform adds on
/// top. [`Deref`]s to the upstream service, so device tokens, preferences,
/// and analytics are reached exactly as before. A
/// notification is raised through [`Self::dispatch_event`] (or
/// [`Self::dispatch_event_in_app`], or [`Self::dispatch_with_tier`] for a
/// pre-rendered request), which is what keeps the persona gate and the channel
/// fan-out in one place instead of at every call site. The upstream `dispatch`
/// stays reachable through the deref and runs neither.
pub struct NotificationService {
    /// The upstream pipeline: preferences and persistence.
    inner: dravr_commere::NotificationService,
    /// Platform sinks that run after the pipeline accepts a notification.
    /// `None` when no channel sink is configured (messaging not compiled in,
    /// or no messaging channel configured for the deployment).
    channel_sink: Option<Arc<dyn NotificationChannelSink>>,
    /// Resolves the per-user persona push policy. `None` when persona gating
    /// is not wired (bare test services); every dispatch then behaves as if
    /// no policy existed.
    policy_gate: Option<Arc<dyn PersonaPolicyGate>>,
    /// Resolves each recipient's notification door for the room a dispatch
    /// is about. `None` on a bare service: every dispatch then reaches both
    /// the app and the linked chats, as before doors existed.
    door_gate: Option<Arc<dyn DoorGate>>,
    /// Renders each event as the recipient's own sentence. `None` when no
    /// string catalogue is wired (bare test services); the row then carries
    /// the catalogue keys, which the notification centre resolves anyway.
    localizer: Option<Arc<dyn NotificationLocalizer>>,
    /// Reads the stamp of the derivation a dispatch runs in (carnet#769): what
    /// the turn or tool raising the notification has served so far. `None`
    /// on a bare service, whose rows then carry only the stamp their caller
    /// names.
    provenance: Option<ProvenanceProbe>,
    /// Pushes the recipient's phones. `None` when no APNs key is configured
    /// (and on bare test services): nothing is pushed.
    apns: Option<Apns>,
}

impl fmt::Debug for NotificationService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotificationService")
            .field("channel_sink", &self.channel_sink.is_some())
            .field("localizer", &self.localizer.is_some())
            .field("apns", &self.apns.is_some())
            .finish_non_exhaustive()
    }
}

/// Reads the [`TransportPolicy`] of the derivation on the calling task.
///
/// An SPI for the reason [`NotificationLocalizer`] is one: the
/// accumulator lives above this crate (`pierre_providers::ai_scope`).
pub type ProvenanceProbe = Arc<dyn Fn() -> TransportPolicy + Send + Sync>;

impl Deref for NotificationService {
    type Target = dravr_commere::NotificationService;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl NotificationService {
    /// Create a service backed by a `SQLite` database pool, with no channel
    /// sink attached. Add one with [`Self::with_channel_sink`].
    #[cfg(feature = "sqlite")]
    #[must_use]
    pub fn from_sqlite(pool: sqlx::SqlitePool) -> Self {
        Self {
            inner: dravr_commere::NotificationService::from_sqlite(pool),
            channel_sink: None,
            policy_gate: None,
            door_gate: None,
            localizer: None,
            provenance: None,
            apns: None,
        }
    }

    /// Create a service backed by a `PostgreSQL` database pool, with no channel
    /// sink attached. Add one with [`Self::with_channel_sink`].
    #[cfg(feature = "postgresql")]
    #[must_use]
    pub fn from_postgres(pool: sqlx::PgPool) -> Self {
        Self {
            inner: dravr_commere::NotificationService::from_postgres(pool),
            channel_sink: None,
            policy_gate: None,
            door_gate: None,
            localizer: None,
            provenance: None,
            apns: None,
        }
    }

    /// Mark read every unread notification that opens `conversation_id` — an
    /// agent's message, an insight computed there — once the user has read
    /// the thread itself. Returns how many were marked.
    ///
    /// # Errors
    ///
    /// When the store refuses the update.
    pub async fn mark_conversation_notifications_read(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        conversation_id: &str,
    ) -> CommereResult<u64> {
        let route = triggers::conversation_route_fields(conversation_id);
        self.inner
            .mark_notifications_read_matching(user_id, tenant_id, &route)
            .await
    }

    /// Attach the sink that delivers accepted notifications to a user's linked
    /// chat channels.
    #[must_use]
    pub fn with_channel_sink(mut self, sink: Arc<dyn NotificationChannelSink>) -> Self {
        self.channel_sink = Some(sink);
        self
    }

    /// Attach the gate that resolves each recipient's persona push policy.
    #[must_use]
    pub fn with_policy_gate(mut self, gate: Arc<dyn PersonaPolicyGate>) -> Self {
        self.policy_gate = Some(gate);
        self
    }

    /// Attach the gate that resolves each recipient's notification door.
    #[must_use]
    pub fn with_door_gate(mut self, gate: Arc<dyn DoorGate>) -> Self {
        self.door_gate = Some(gate);
        self
    }

    /// Attach the renderer that turns a product event into the recipient's
    /// own sentence.
    #[must_use]
    pub fn with_localizer(mut self, localizer: Arc<dyn NotificationLocalizer>) -> Self {
        self.localizer = Some(localizer);
        self
    }

    /// Attach the APNs client that pushes the recipient's phones, and the
    /// sign-ins each device is checked against before it is sent to.
    #[must_use]
    pub fn with_apns(mut self, client: Arc<ApnsClient>, sign_ins: Arc<dyn DeviceSignIns>) -> Self {
        self.apns = Some(Apns { client, sign_ins });
        self
    }

    /// Attach the probe that reads the stamp of the derivation each dispatch
    /// runs in, so a notification raised from what a turn served is stamped
    /// with it (carnet#769).
    #[must_use]
    pub fn with_provenance(mut self, probe: ProvenanceProbe) -> Self {
        self.provenance = Some(probe);
        self
    }

    /// The stamp of the derivation running on the calling task, as far as
    /// this service can tell: [`TransportPolicy::AnyTransport`] without a
    /// probe.
    #[must_use]
    pub fn derived_policy(&self) -> TransportPolicy {
        self.provenance
            .as_ref()
            .map_or(TransportPolicy::AnyTransport, |probe| probe())
    }

    /// Dispatch a product event at an explicit [`PushTier`].
    ///
    /// This is how every trigger raises a notification: it declares what
    /// happened and the parameters that describe it, the localizer renders
    /// the sentence in the recipient's language — so the linked chat channels
    /// read correctly the first time — and the stored
    /// row keeps the event plus its parameters so the notification centre can
    /// render it again when the athlete changes language.
    ///
    /// The returned [`Delivery`] carries the pipeline's verdict and how many
    /// linked channels were reached, so a caller that acts on the recipient
    /// having been told can tell a notification that reached them from one
    /// only persisted in-app.
    ///
    /// # Errors
    ///
    /// Returns the upstream [`CommereError`] when the pipeline itself fails.
    pub async fn dispatch_event(
        &self,
        dispatch: &EventDispatch,
        tier: PushTier,
    ) -> CommereResult<Delivery> {
        self.dispatch_event_to(
            dispatch,
            tier,
            ChannelFanOut::ChannelSink,
            RoomDelivery::personal(),
            &PushOptions::default(),
        )
        .await
    }

    /// Dispatch a product event about `room` at an explicit [`PushTier`]: the
    /// recipient's notification door for that room decides whether their
    /// linked chats are told (carnet#1860).
    ///
    /// Everything else runs as it does for [`Self::dispatch_event`]: the
    /// persona gate, the localizer, the user's preferences, and the stored
    /// row, which the app's notification list holds whatever the door.
    ///
    /// # Errors
    ///
    /// Returns the upstream [`CommereError`] when the pipeline itself fails.
    pub async fn dispatch_event_in_room(
        &self,
        dispatch: &EventDispatch,
        tier: PushTier,
        room: RoomDelivery,
    ) -> CommereResult<Delivery> {
        self.dispatch_event_to(
            dispatch,
            tier,
            ChannelFanOut::ChannelSink,
            room,
            &PushOptions::default(),
        )
        .await
    }

    /// Dispatch a product event at an explicit [`PushTier`] to the app alone.
    ///
    /// The persona gate, the localizer, the recipient's door and the stored
    /// row run exactly as they do for [`Self::dispatch_event`];
    /// the recipient's linked chat channels do not. For an event no linked
    /// chat may carry, such as a routine's post that landed in the app because
    /// no chat could take it (carnet#1948). The returned [`Delivery`] always
    /// counts zero channels.
    ///
    /// # Errors
    ///
    /// Returns the upstream [`CommereError`] when the pipeline itself fails.
    pub async fn dispatch_event_in_app(
        &self,
        dispatch: &EventDispatch,
        tier: PushTier,
    ) -> CommereResult<Delivery> {
        self.dispatch_event_in_app_in(
            dispatch,
            tier,
            RoomDelivery::personal(),
            &PushOptions::default(),
        )
        .await
    }

    /// [`Self::dispatch_event_in_app`] about `room`, whose door for the
    /// recipient decides whether their phones are pushed, with the push
    /// shaped by `push`: its category, collapse id, expiry and the routing
    /// fields the app reads (carnet#1857).
    ///
    /// # Errors
    ///
    /// Returns the upstream [`CommereError`] when the pipeline itself fails.
    pub(crate) async fn dispatch_event_in_app_in(
        &self,
        dispatch: &EventDispatch,
        tier: PushTier,
        room: RoomDelivery,
        push: &PushOptions,
    ) -> CommereResult<Delivery> {
        self.dispatch_event_to(dispatch, tier, ChannelFanOut::InAppOnly, room, push)
            .await
    }

    /// Render `dispatch` for its recipient and route it, fanning out to the
    /// linked chat channels only when `fan_out` says so, and pushing the
    /// recipient's phones shaped by `push`.
    async fn dispatch_event_to(
        &self,
        dispatch: &EventDispatch,
        tier: PushTier,
        fan_out: ChannelFanOut,
        room: RoomDelivery,
        push: &PushOptions,
    ) -> CommereResult<Delivery> {
        let text = self.render(dispatch).await;
        // Only a phone reads the lock-screen words: with no APNs client
        // nothing is pushed, so they are not rendered.
        let lock_screen = if self.apns.is_some() {
            self.render_for_lock_screen(dispatch).await
        } else {
            None
        };
        let actions = dispatch.actions.as_ref().map(|specs| {
            specs
                .iter()
                .zip(text.action_titles.iter())
                .map(|(spec, title)| models::NotificationAction {
                    id: spec.id.to_owned(),
                    title: title.clone(),
                    action_type: spec.action_type.clone(),
                })
                .collect()
        });
        let request = DispatchRequest {
            user_id: dispatch.user_id,
            tenant_id: dispatch.tenant_id,
            category: dispatch.category,
            notification_type: dispatch.event.wire().to_owned(),
            title: text.title,
            body: text.body,
            data: Some(events::event_data(
                dispatch.route.clone(),
                dispatch.params.clone(),
            )),
            image_url: None,
            actions,
            bypass_frequency_cap: dispatch.bypass_frequency_cap,
            transport_policy: events::push_policy(dispatch.transport_policy),
        };
        let push = with_route(push, &dispatch.route);
        self.route(&request, tier, fan_out, room, &push, lock_screen.as_ref())
            .await
    }

    /// What a phone's lock screen shows of `dispatch` in place of its own
    /// words, or `None` when its own words may show there: the post a row
    /// quotes reduced to who wrote it, or the event's generic
    /// [`NotificationEvent::lock_screen_keys`] words (carnet#1857).
    async fn render_for_lock_screen(&self, dispatch: &EventDispatch) -> Option<NotificationText> {
        if let Some(pointer) = events::without_quoted_post(dispatch) {
            return Some(self.render(&pointer).await);
        }
        let (title, body) = dispatch.event.lock_screen_keys()?;
        match &self.localizer {
            Some(localizer) => localizer.localize_for_lock_screen(dispatch).await,
            None => Some(NotificationText {
                title: title.to_owned(),
                body: body.to_owned(),
                action_titles: Vec::new(),
            }),
        }
    }

    /// `dispatch` in its recipient's words, or its catalogue keys on a
    /// service without a localizer.
    async fn render(&self, dispatch: &EventDispatch) -> NotificationText {
        match &self.localizer {
            Some(localizer) => localizer.localize(dispatch).await,
            None => NotificationText::keys(dispatch),
        }
    }
    /// Dispatch a notification at an explicit [`PushTier`] through the persona
    /// gate, the upstream pipeline, and every platform sink.
    ///
    /// The persona gate runs first. When the recipient's policy is **armed**
    /// and the event's tier falls above their floor (floor `Pn` delivers tiers
    /// ≤ `Pn` only), the notification is persisted directly — visible in-app
    /// and returned by the persona digest, its `data` carrying
    /// [`PERSONA_GATED_DATA_KEY`] — and the channel sink does not run. The
    /// returned [`DispatchOutcome::Persisted`] is then
    /// indistinguishable from an ungated dispatch: the true verdict lives in
    /// this method's structured logs, not in the outcome.
    /// [`Self::dispatch_event`] returns the whole [`Delivery`], whose channel
    /// count tells the two apart.
    ///
    /// When the policy is **not armed** (shadow mode), a structured
    /// shadow-verdict log records what enforcement would have done and the
    /// dispatch proceeds untouched.
    ///
    /// Past the gate, the upstream pipeline's verdict is authoritative: a
    /// [`DispatchOutcome::Suppressed`] means the user disabled the category, is
    /// inside quiet hours, or has hit the daily cap, and no sink runs. Anything
    /// else means the notification was persisted, so the sinks deliver it.
    ///
    /// # Errors
    ///
    /// Returns the upstream [`CommereError`] when persistence or the pipeline
    /// fails. Sink failures are logged by the sink and never surface here.
    pub async fn dispatch_with_tier(
        &self,
        request: &DispatchRequest,
        tier: PushTier,
    ) -> CommereResult<DispatchOutcome> {
        self.route(
            request,
            tier,
            ChannelFanOut::ChannelSink,
            RoomDelivery::personal(),
            &PushOptions::default(),
            None,
        )
        .await
        .map(|delivery| delivery.outcome)
    }

    /// Dispatch a pre-rendered notification at an explicit [`PushTier`] to the
    /// app alone: [`Self::dispatch_with_tier`] without the linked chat
    /// channels.
    ///
    /// For a notice whose chat copy the caller sends itself, because that copy
    /// carries something the stored row must not — the provider reconnect
    /// notice puts a one-time sign-in link in each chat, minted per channel,
    /// and a link token has no place in a persisted notification. The persona
    /// gate and the stored row run exactly as they do for
    /// [`Self::dispatch_with_tier`], and the returned outcome is how the caller
    /// learns whether the pipeline suppressed the notice.
    ///
    /// # Errors
    ///
    /// Returns the upstream [`CommereError`] when persistence or the pipeline
    /// fails.
    pub async fn dispatch_in_app_with_tier(
        &self,
        request: &DispatchRequest,
        tier: PushTier,
    ) -> CommereResult<DispatchOutcome> {
        self.route(
            request,
            tier,
            ChannelFanOut::InAppOnly,
            RoomDelivery::personal(),
            &PushOptions::default(),
            None,
        )
        .await
        .map(|delivery| delivery.outcome)
    }

    /// The persona push policy the attached gate resolves for `user_id`, or
    /// `None` when no gate is attached or no policy applies.
    ///
    /// The dispatch gate and the persona digest both read the policy through
    /// here, so what a digest returns and what the gate withheld are decided
    /// by one policy.
    pub async fn push_policy(&self, user_id: Uuid, tenant_id: TenantId) -> Option<PushPolicy> {
        match &self.policy_gate {
            Some(gate) => gate.policy_for(user_id, tenant_id).await,
            None => None,
        }
    }

    /// Where a notification about `room` reaches `request`'s recipient: the
    /// door gate's answer, or both doors on a service without one.
    pub async fn door_reach(&self, request: &DispatchRequest, room: RoomDelivery) -> DoorReach {
        match &self.door_gate {
            Some(gate) => {
                gate.reach(request.user_id, request.tenant_id, room.room, room.topic)
                    .await
            }
            None => EVERY_DOOR,
        }
    }

    /// The persona gate, the recipient's door, then the pipeline and every
    /// sink `fan_out` and the door allow, the push shaped by `push` and
    /// worded as `lock_screen` when the row's own words stay off a lock
    /// screen: the body of
    /// [`Self::dispatch_with_tier`] and of every event dispatch, reporting the
    /// whole [`Delivery`].
    async fn route(
        &self,
        request: &DispatchRequest,
        tier: PushTier,
        fan_out: ChannelFanOut,
        room: RoomDelivery,
        push: &PushOptions,
        lock_screen: Option<&NotificationText>,
    ) -> CommereResult<Delivery> {
        // The stored row carries the restriction of what it was derived from:
        // the caller's, tightened to the derivation this dispatch runs in, so
        // an external caller's read of the feed leaves a restricted row out
        // (carnet#789).
        let caller_policy = events::notification_policy(request.transport_policy);
        let policy = caller_policy.strictest(self.derived_policy());
        let stamped;
        let request = if policy == caller_policy {
            request
        } else {
            stamped = DispatchRequest {
                transport_policy: events::push_policy(policy),
                ..request.clone()
            };
            &stamped
        };
        if let Some(push_policy) = self.push_policy(request.user_id, request.tenant_id).await {
            let would_gate = push_policy.gates(tier);
            if push_policy.armed && would_gate {
                return self.persist_gated(request, tier, &push_policy).await;
            }
            if !push_policy.armed {
                info!(
                    user_id = %request.user_id,
                    persona = %push_policy.persona,
                    notification_type = %request.notification_type,
                    event_tier = %tier,
                    floor = ?push_policy.floor,
                    would_gate,
                    "persona notification policy shadow verdict"
                );
            }
        }
        let reach = self.door_reach(request, room).await;
        if reach != EVERY_DOOR {
            info!(
                user_id = %request.user_id,
                notification_type = %request.notification_type,
                room = %room.room.key(),
                app = reach.app,
                chat = reach.chat,
                "notification door decided where the notification goes"
            );
        }
        self.deliver(
            request,
            fan_out,
            reach,
            room.posted_in_chat,
            push,
            lock_screen,
        )
        .await
    }

    /// Persist a persona-gated notification without running the pipeline or
    /// the channel sink. The row is what the persona digest and
    /// the in-app list read; the `persona_gated` marker in `data` is how the
    /// digest finds it.
    async fn persist_gated(
        &self,
        request: &DispatchRequest,
        tier: PushTier,
        push_policy: &PushPolicy,
    ) -> CommereResult<Delivery> {
        // Every shipping call site passes an object or None; a non-object
        // payload is preserved under "payload" so the marker never destroys
        // caller data.
        let data = request.data.clone().map_or_else(
            || json!({ PERSONA_GATED_DATA_KEY: true }),
            |mut value| {
                if let Some(object) = value.as_object_mut() {
                    object.insert(PERSONA_GATED_DATA_KEY.to_owned(), json!(true));
                    value
                } else {
                    json!({ PERSONA_GATED_DATA_KEY: true, "payload": value })
                }
            },
        );
        let params = models::CreateNotificationParams {
            user_id: request.user_id,
            tenant_id: request.tenant_id,
            category: request.category,
            notification_type: request.notification_type.clone(),
            title: request.title.clone(),
            body: request.body.clone(),
            data: Some(data),
            image_url: request.image_url.clone(),
            actions: request.actions.clone(),
            transport_policy: request.transport_policy,
        };
        let notification = self.inner.create_notification(&params).await?;
        info!(
            user_id = %request.user_id,
            persona = %push_policy.persona,
            notification_type = %request.notification_type,
            event_tier = %tier,
            floor = ?push_policy.floor,
            notification_id = %notification.id,
            "persona notification policy gated a notification; persisted for the digest"
        );
        Ok(Delivery {
            outcome: DispatchOutcome::Persisted {
                notification_id: notification.id,
            },
            channels: 0,
            devices: 0,
        })
    }

    /// Run the upstream pipeline, which stores the row the app lists whatever
    /// the door, then the channel sink when it accepted, the door `reach`
    /// opens the chat, `fan_out` runs the channel sink, and the room's chat
    /// does not already carry it (`posted_in_chat`); then push the stored row
    /// to the recipient's phones, shaped by `push`, when the door opens the
    /// app and the words may show on a lock screen ([`lock_screen_alert`]).
    async fn deliver(
        &self,
        request: &DispatchRequest,
        fan_out: ChannelFanOut,
        reach: DoorReach,
        posted_in_chat: bool,
        push: &PushOptions,
        lock_screen: Option<&NotificationText>,
    ) -> CommereResult<Delivery> {
        let outcome = self.inner.dispatch(request).await?;

        if matches!(outcome, DispatchOutcome::Suppressed(_)) {
            debug!(
                user_id = %request.user_id,
                category = %request.category,
                "Notification suppressed upstream; channel sink skipped"
            );
            return Ok(Delivery {
                outcome,
                channels: 0,
                devices: 0,
            });
        }

        let chat = reach.chat
            && !posted_in_chat
            && fan_out == ChannelFanOut::ChannelSink
            && leaves_the_app(request.category);
        let channels = match &self.channel_sink {
            Some(sink) if chat => sink.deliver(request).await,
            Some(_) | None => 0,
        };

        let devices = match (&self.apns, &outcome) {
            (Some(apns), DispatchOutcome::Persisted { notification_id })
                if reach.app && leaves_the_app(request.category) =>
            {
                if let Some(alert) = lock_screen_alert(request, lock_screen) {
                    let push = push
                        .clone()
                        .field(PUSH_EVENT_FIELD, request.notification_type.as_str());
                    self.push(apns, *notification_id, &alert, &push).await
                } else {
                    debug!(
                        user_id = %request.user_id,
                        notification_type = %request.notification_type,
                        "APNs push held back: its words stay off the lock screen"
                    );
                    0
                }
            }
            _ => 0,
        };

        Ok(Delivery {
            outcome,
            channels,
            devices,
        })
    }

    /// Push the stored notification `notification_id` to `request`'s
    /// recipient's phones, shaped by `push`, returning how many APNs
    /// accepted.
    ///
    /// Best-effort, as a sink is: the row is stored and listed whatever this
    /// does. An account that is not open (suspended, say) is checked first:
    /// it is not pushed, and none of its devices is read or deactivated. Only
    /// active devices that allow alerts are read; one whose sign-in has ended
    /// is deactivated and not sent to, one whose sign-in cannot be read is
    /// skipped and kept.
    async fn push(
        &self,
        apns: &Apns,
        notification_id: Uuid,
        request: &DispatchRequest,
        push: &PushOptions,
    ) -> usize {
        let user_id = request.user_id;
        if !account_open(apns, user_id, notification_id).await {
            return 0;
        }
        let live = self.live_devices(apns, request).await;
        if live.is_empty() {
            return 0;
        }
        match self
            .inner
            .push_to_devices(&apns.client, notification_id, request, &live, push)
            .await
        {
            Ok(report) => {
                info!(
                    %user_id,
                    %notification_id,
                    notification_type = %request.notification_type,
                    accepted = report.accepted,
                    retired = report.retired,
                    failed = report.failed,
                    "APNs push sent"
                );
                report.accepted
            }
            Err(e) => {
                warn!(%user_id, %notification_id, error = %e, "APNs push refused before sending");
                0
            }
        }
    }

    /// `request`'s recipient's active devices that allow alerts under a
    /// sign-in still live; those whose sign-in ended are deactivated.
    async fn live_devices(
        &self,
        apns: &Apns,
        request: &DispatchRequest,
    ) -> Vec<models::ApnsDevice> {
        let (user_id, tenant_id) = (request.user_id, request.tenant_id);
        let devices = match self.inner.active_apns_devices(user_id, tenant_id).await {
            Ok(devices) => devices,
            Err(e) => {
                warn!(%user_id, error = %e, "APNs push: the recipient's devices are unreadable");
                return Vec::new();
            }
        };
        let mut live = Vec::with_capacity(devices.len());
        let mut ended = Vec::new();
        for device in devices {
            match apns.sign_ins.sign_in_live(user_id, &device.grant_id).await {
                Ok(true) => live.push(device),
                Ok(false) => ended.push(device),
                Err(e) => warn!(
                    %user_id,
                    device_id = %device.id,
                    error = %e,
                    "APNs push: the device's sign-in is unreadable; skipped and kept"
                ),
            }
        }
        if !ended.is_empty() {
            self.retire_ended(user_id, &ended).await;
        }
        live
    }

    /// Deactivate `user_id`'s devices `ended`, whose sign-in is over, each
    /// only while its row still holds the registration read here: an
    /// installation that signed in again in between, under a new sign-in or
    /// with a new token, keeps its row.
    async fn retire_ended(&self, user_id: Uuid, ended: &[models::ApnsDevice]) {
        match self.inner.deactivate_apns_devices_as_read(ended).await {
            Ok(retired) => {
                info!(%user_id, retired, "APNs push: deactivated the devices whose sign-in ended");
            }
            Err(e) => {
                warn!(%user_id, error = %e, "APNs push: deactivating the devices whose sign-in ended failed");
            }
        }
    }
}

/// Whether `user_id`'s account may be pushed `notification_id` now; a
/// closed account (suspended, say) or one that cannot be read is not, and
/// keeps its devices.
async fn account_open(apns: &Apns, user_id: Uuid, notification_id: Uuid) -> bool {
    match apns.sign_ins.account_open(user_id).await {
        Ok(open) => {
            if !open {
                info!(%user_id, %notification_id, "APNs push held back: the account is not open");
            }
            open
        }
        Err(e) => {
            warn!(
                %user_id,
                %notification_id,
                error = %e,
                "APNs push: the account is unreadable; nothing pushed"
            );
            false
        }
    }
}

/// `push` with the string-valued [`PUSH_ROUTE_FIELDS`] of `route` added as
/// routing fields, and the id of the athlete it is about
/// ([`PUSH_ATHLETE_FIELD`]), so a tap opens where the feed's row would.
/// Nothing else of the event leaves the server, the athlete's name included:
/// its parameters may name people.
fn with_route(push: &PushOptions, route: &serde_json::Value) -> PushOptions {
    let push = PUSH_ROUTE_FIELDS
        .into_iter()
        .filter_map(|key| Some((key, route.get(key)?.as_str()?)))
        .fold(push.clone(), |push, (key, value)| push.field(key, value));
    match SubjectAthlete::from_data(Some(route)) {
        Some(athlete) => push.field(PUSH_ATHLETE_FIELD, athlete.id.to_string()),
        None => push,
    }
}

/// What a phone's lock screen shows of `request`, or `None` when nothing
/// may show there and the phone is not pushed (carnet#1857).
///
/// A row restricted to Dravr's own surfaces is never pushed, whatever words
/// would show. Otherwise a row with `lock_screen` words shows those instead
/// of its own: a quoted post reduced to who wrote it, since a post can read
/// the athlete's sleep or recovery, or an event's generic words, since a
/// record's numbers and other people's names stay off a lock screen. Any
/// other row whose event keeps its words off the lock screen
/// ([`NotificationEvent::shows_on_a_lock_screen`]) is not pushed. A
/// pre-rendered type no event owns (the backfill count, the reconnect
/// notice) shows its own words, which its caller writes for any surface.
fn lock_screen_alert<'request>(
    request: &'request DispatchRequest,
    lock_screen: Option<&NotificationText>,
) -> Option<Cow<'request, DispatchRequest>> {
    if request.transport_policy.is_first_party_only() {
        return None;
    }
    if let Some(words) = lock_screen {
        return Some(Cow::Owned(DispatchRequest {
            title: words.title.clone(),
            body: words.body.clone(),
            ..request.clone()
        }));
    }
    let shows = NotificationEvent::from_wire(&request.notification_type)
        .is_none_or(NotificationEvent::shows_on_a_lock_screen)
        && !events::event_params(request.data.as_ref())
            .is_some_and(|params| params.contains_key(events::AGENT_MESSAGE_PREVIEW_PARAM));
    shows.then_some(Cow::Borrowed(request))
}

/// Whether a notification of `category` may leave the app at all: reach a
/// linked chat or a phone's lock screen.
///
/// A product update never does (carnet#2016), whichever caller raised it and
/// whatever the recipient's door says: `WhatsApp` and Messenger forbid
/// promotion outside their 24-hour window, the privacy policy promises
/// product updates never come through a messaging app, and they are not
/// pushed (carnet#1857). It stays in the app.
const fn leaves_the_app(category: models::NotificationCategory) -> bool {
    !matches!(category, models::NotificationCategory::ProductUpdates)
}

/// Convert a `CommereError` to an `AppError` with structured mapping
#[must_use]
pub fn to_app_error(err: CommereError) -> AppError {
    match err {
        CommereError::Database(msg) => AppError::internal(msg),
        CommereError::Validation { field, reason } => {
            AppError::invalid_input(format!("{field}: {reason}"))
        }
        CommereError::Scheduling(msg) => AppError::invalid_input(msg),
        CommereError::NotFound { resource } => AppError::not_found(resource),
    }
}

#[cfg(test)]
mod tests {
    use super::leaves_the_app;
    use super::models::NotificationCategory;

    #[test]
    fn a_product_update_never_leaves_the_app() {
        assert!(
            !leaves_the_app(NotificationCategory::ProductUpdates),
            "bug: a product update could reach a linked chat or a phone"
        );
    }

    #[test]
    fn every_other_category_still_leaves_the_app() {
        for category in NotificationCategory::all() {
            if *category != NotificationCategory::ProductUpdates {
                assert!(
                    leaves_the_app(*category),
                    "bug: the product-update guard closed chats and phones to {category:?}"
                );
            }
        }
    }
}
