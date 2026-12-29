// ABOUTME: Notification triggers for intelligence events, agent traffic, sync failures, coach platform links and coach plans
// ABOUTME: Each trigger awaits its dispatch inside the caller's request — failures logged at WARN, never returned
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Notification Triggers
//!
//! One async function per product event, awaited by the caller.
//!
//! A trigger declares *what happened* — a [`NotificationEvent`] plus the
//! parameters that describe it — and dispatches it before it returns, so the
//! request or delivery that raised it does not answer while the notification
//! is still pending (carnet#1352). Failures are logged at WARN level and never reach
//! the caller: a notification that could not leave never fails the work that
//! raised it.
//!
//! No trigger writes a sentence. The facade renders the title, body and action
//! labels through its localizer in the recipient's own language, so the linked
//! chat channels read correctly the first time, and the stored
//! row keeps the event and its parameters so the notification centre can
//! render it again after the athlete changes language.
//!
//! These live here rather than in `dravr-commere` because they dispatch through
//! [`crate::NotificationService`], the platform facade that runs the messaging
//! sink after the upstream pipeline accepts a notification. Firing them at
//! `dravr-commere`'s own service would deliver every one of these categories to
//! the stored row only — which is exactly the gap the sink closes, and
//! most notifications the product raises go through a trigger.

use pierre_core::transport::TransportPolicy;
use std::sync::Arc;

use pierre_core::models::{NotificationRoom, NotificationScreen};
use serde_json::{json, Map, Value};
use tracing::warn;
use uuid::Uuid;

use crate::events::{
    NotificationActionSpec, SubjectAthlete, ACTION_DONE_WITHOUT_WATCH, ACTION_NOT_DONE,
    ACTION_OPEN_COACH_HOME, ACTION_OPEN_PROVIDER_APP, ACTION_RECONNECT,
    COACH_ACCESS_DECLINE_REASON_PARAM, OFF_ROSTER_CAUSE_APP_ACCESS, OFF_ROSTER_CAUSE_PARAM,
    OWN_PLAN_CHANGED_DATES_PARAM, PROPOSAL_SESSION_PARAM, PROPOSAL_WATCH_UPDATED_PARAM,
    SUBJECT_ATHLETE_DATA_KEY, WATCH_PUSH_CAUSE_PARAM, WATCH_PUSH_CAUSE_RECONNECT,
};
use crate::models::{NotificationActionType, NotificationCategory, TenantId};
use crate::{EventDispatch, NotificationEvent, NotificationService, PushTier, RoomDelivery};

/// Dispatches `dispatch` at the event's tier and waits for it to finish.
///
/// Each trigger declares its own [`PushTier`] because the trigger knows its
/// event's product semantics — the facade only compares the tier against the
/// recipient's persona floor. Failures are logged at WARN level but never
/// propagated to the caller.
///
/// The caller awaits the whole dispatch — the stored row and the linked-chat
/// copies — so a request that raises a notification answers
/// only once it has left. Nothing runs after the handler returns, where a
/// Cloud Run instance with `cpu_idle` has no CPU to run it and may be reaped
/// (carnet#1352).
async fn deliver(service: &NotificationService, dispatch: EventDispatch, tier: PushTier) {
    deliver_in_room(service, dispatch, tier, RoomDelivery::personal()).await;
}

/// [`deliver`] for an event about `room`, whose door decides where it goes
/// for the recipient (carnet#1860).
async fn deliver_in_room(
    service: &NotificationService,
    mut dispatch: EventDispatch,
    tier: PushTier,
    room: RoomDelivery,
) {
    // The stamp of the derivation the trigger fired from (carnet#769).
    dispatch.transport_policy = dispatch
        .transport_policy
        .strictest(service.derived_policy());
    // Boxed: the dispatch (localizer, persona gate, push, linked chats) is a
    // large future, and every caller awaits it inside its own.
    if let Err(e) = Box::pin(service.dispatch_event_in_room(&dispatch, tier, room)).await {
        warn!(
            user_id = %dispatch.user_id,
            notification_type = %dispatch.event.wire(),
            error = %e,
            "Notification dispatch failed"
        );
    }
}

/// The conversation `conversation_id` names, which the clients open as that
/// thread.
fn conversation_route(conversation_id: &str) -> Value {
    Value::Object(conversation_route_fields(conversation_id))
}

/// The fields of [`conversation_route`]: what every notification opening
/// that thread carries in its `data`, and what marks them read together.
pub(crate) fn conversation_route_fields(conversation_id: &str) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert(
        "screen".to_owned(),
        Value::from(NotificationScreen::Coach.as_str()),
    );
    fields.insert("action".to_owned(), Value::from("chat"));
    fields.insert("id".to_owned(), Value::from(conversation_id));
    fields
}

/// Where an insight the agent computed opens: the conversation it was computed
/// in, where the agent's own answer explains the number.
///
/// An insight computed outside any conversation — an MCP or A2A client calling
/// the tool directly — has no thread in the app to open, so it carries no
/// destination and the clients show it as information rather than as a link.
fn insight_route(conversation_id: Option<&str>) -> Value {
    conversation_id.map_or_else(|| json!({}), conversation_route)
}

// ============================================================================
// Intelligence / Training Triggers
// ============================================================================
//
// Each of these fires from inside the tool that computed the number, so
// `conversation_id` is the conversation the tool ran in, when it ran in one.

/// Trigger notification when acute training load exceeds threshold.
pub async fn trigger_training_load_alert(
    service: &Arc<NotificationService>,
    user_id: Uuid,
    tenant_id: TenantId,
    atl_value: f64,
    conversation_id: Option<&str>,
) {
    let dispatch = EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::Training,
        event: NotificationEvent::TrainingLoadAlert,
        params: json!({ "atl_value": format!("{atl_value:.0}") }),
        route: insight_route(conversation_id),
        actions: None,
        bypass_frequency_cap: false,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger notification when recovery score drops below threshold.
pub async fn trigger_low_recovery_score(
    service: &Arc<NotificationService>,
    user_id: Uuid,
    tenant_id: TenantId,
    score: f64,
    conversation_id: Option<&str>,
) {
    let dispatch = EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::Recovery,
        event: NotificationEvent::LowRecoveryScore,
        params: json!({ "score": format!("{score:.0}") }),
        route: insight_route(conversation_id),
        actions: None,
        bypass_frequency_cap: false,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger notification when TSS trend suggests overtraining risk.
pub async fn trigger_overtraining_warning(
    service: &Arc<NotificationService>,
    user_id: Uuid,
    tenant_id: TenantId,
    conversation_id: Option<&str>,
) {
    let dispatch = EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::Recovery,
        event: NotificationEvent::OvertrainingWarning,
        params: json!({}),
        route: insight_route(conversation_id),
        actions: None,
        bypass_frequency_cap: false,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger notification when a synced run sets an all-time best effort.
///
/// `distance` is the standard distance's catalogue code (`5k`, `10k`,
/// `half_marathon`, `marathon`), never a name: the renderer names it in the
/// reader's own language, so the row reads right again after a language
/// change. `time_display` is the effort's elapsed time, `h:mm:ss` or `m:ss`.
/// `transport_policy` is the run's own (carnet#769): the sync that finds the
/// record runs in no derivation the facade could read it from.
pub async fn trigger_personal_record(
    service: &Arc<NotificationService>,
    user_id: Uuid,
    tenant_id: TenantId,
    activity_id: &str,
    distance: &str,
    time_display: &str,
    transport_policy: TransportPolicy,
) {
    let dispatch = EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::Achievement,
        event: NotificationEvent::PersonalRecord,
        params: json!({ "distance": distance, "time_display": time_display }),
        route: json!({ "screen": NotificationScreen::Activity.as_str(), "id": activity_id }),
        actions: None,
        bypass_frequency_cap: false,
        transport_policy,
    };
    deliver(service, dispatch, PushTier::P3).await;
}

/// Trigger notification when a fitness metric improves (FTP, `VO2max`, etc.).
pub async fn trigger_fitness_improvement(
    service: &Arc<NotificationService>,
    user_id: Uuid,
    tenant_id: TenantId,
    metric_name: &str,
    value_display: &str,
    conversation_id: Option<&str>,
) {
    let dispatch = EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::Achievement,
        event: NotificationEvent::FitnessImprovement,
        params: json!({ "metric_name": metric_name, "value_display": value_display }),
        route: insight_route(conversation_id),
        actions: None,
        bypass_frequency_cap: false,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P3).await;
}

// ============================================================================
// Agent Triggers (bypass frequency cap)
// ============================================================================

mod agent;
pub mod security;

pub use agent::{trigger_check_in, trigger_coach_digest, trigger_routine_post};
pub use agent::{CheckInPush, DigestDecision, PostPreview};

// ============================================================================
// Agent Administration Triggers
// ============================================================================
//
// An administrator editing a system agent or assigning one reaches every
// athlete it concerns. Neither is a message: they keep the daily cap, and they
// carry no destination — no screen shows an agent's definition, and no thread
// with a newly assigned agent exists yet.

/// Trigger notification when an administrator edits a system agent the
/// athlete is assigned.
pub async fn trigger_agent_updated(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    agent_name: &str,
) {
    let dispatch = EventDispatch {
        user_id: athlete_id,
        tenant_id,
        category: NotificationCategory::Coach,
        event: NotificationEvent::AgentUpdated,
        params: json!({ "agent_name": agent_name }),
        route: json!({}),
        actions: None,
        bypass_frequency_cap: false,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P3).await;
}

/// Trigger notification when an administrator assigns the athlete a system
/// agent.
pub async fn trigger_agent_assigned(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    agent_name: &str,
) {
    let dispatch = EventDispatch {
        user_id: athlete_id,
        tenant_id,
        category: NotificationCategory::Coach,
        event: NotificationEvent::AgentAssigned,
        params: json!({ "agent_name": agent_name }),
        route: json!({}),
        actions: None,
        bypass_frequency_cap: false,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P2).await;
}

// ============================================================================
// Provider / System Triggers
// ============================================================================

/// Trigger notification when a provider sync fails.
///
/// `provider_name` is the provider as the athlete knows it. The provider's own
/// error never reaches the athlete: it is internal detail, and it is in no
/// language the athlete reads.
pub async fn trigger_sync_failure(
    service: &Arc<NotificationService>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider_name: &str,
) {
    let dispatch = EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::System,
        event: NotificationEvent::SyncFailure,
        params: json!({ "provider_name": provider_name }),
        route: json!({
            "screen": NotificationScreen::Connections.as_str(),
            "provider": provider_name,
        }),
        actions: Some(vec![NotificationActionSpec {
            id: ACTION_RECONNECT,
            action_type: NotificationActionType::OpenScreen,
        }]),
        bypass_frequency_cap: false,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P1).await;
}

// ============================================================================
// Delegated Connection Triggers (bypass frequency cap)
// ============================================================================
//
// A group's coach reads a member's workouts through the coach's own account
// on a coaching platform once the member confirms. Each step reaches the
// other side: the member is asked, the coach hears the answer, and both hear
// when the platform drops the athlete from the coach's roster, the likely
// cause named where an opt-in decides it ([`RosterListing`]). They bypass the
// daily cap like agent traffic: each is a one-off answer between two people,
// and a coach linking a whole squad must not lose the last replies.
// The member's request opens the group's info over their copy of the group's
// chat, where they answer it; their other notices open their connections,
// where the platform's card names the link. The coach's name the group and
// carry no destination, like the group's weekly digest. Each of the coach's
// names the member it concerns under `SUBJECT_ATHLETE_DATA_KEY`, which is what
// a `per_athlete` persona digest rolls the coach's withheld notices up on.

/// A delegated-connection notice for `user_id`, in category `coach`.
fn delegation_dispatch(
    user_id: Uuid,
    tenant_id: TenantId,
    event: NotificationEvent,
    params: Value,
    route: Value,
) -> EventDispatch {
    EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::Coach,
        event,
        params,
        route,
        actions: None,
        bypass_frequency_cap: true,
        transport_policy: TransportPolicy::AnyTransport,
    }
}

/// The data of a coach's notice about one member: no destination, and the
/// member it concerns.
fn about_member(member_id: Uuid, member_name: &str) -> Value {
    let subject = SubjectAthlete {
        id: member_id,
        name: member_name.to_owned(),
    };
    json!({ SUBJECT_ATHLETE_DATA_KEY: subject.to_value() })
}

/// The coaching platform a link notice is about.
#[derive(Debug, Clone, Copy)]
pub struct LinkPlatform<'a> {
    /// The platform as clients key it (`trainingpeaks`, `intervals_icu`):
    /// the connections card a notice opens.
    pub provider: &'a str,
    /// The platform's brand, as the notice's words name it.
    pub name: &'a str,
}

/// What a coaching platform's roster listing an athlete rests on, which
/// decides what the two roster-drop notices say a drop may mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RosterListing {
    /// The coaching relation alone: the notices say only that the drop
    /// happened.
    Relation,
    /// The relation and the athlete's own app-access opt-in (Intervals.icu):
    /// the notices name that setting as the likely cause
    /// ([`OFF_ROSTER_CAUSE_APP_ACCESS`]).
    AppAccessOptIn,
}

/// The coaching platform whose roster dropped a linked athlete, as both
/// roster-drop notices name it.
#[derive(Debug, Clone, Copy)]
pub struct RosterPlatform<'link> {
    /// The card the member's notice opens and the brand both notices name.
    pub platform: LinkPlatform<'link>,
    /// What its roster listing an athlete rests on.
    pub listing: RosterListing,
}

/// A roster-drop notice's `params`, with [`OFF_ROSTER_CAUSE_APP_ACCESS`]
/// under [`OFF_ROSTER_CAUSE_PARAM`] when `listing` rests on the opt-in.
fn with_roster_cause(mut params: Value, listing: RosterListing) -> Value {
    if let (RosterListing::AppAccessOptIn, Value::Object(fields)) = (listing, &mut params) {
        fields.insert(
            OFF_ROSTER_CAUSE_PARAM.to_owned(),
            Value::from(OFF_ROSTER_CAUSE_APP_ACCESS),
        );
    }
    params
}

/// The recipient's connections, opened on the card of `provider` (the
/// platform as the user knows it): the card that names a link, or the
/// calendar a coach's push wrote.
fn connections_route(provider: &str) -> Value {
    json!({
        "screen": NotificationScreen::Connections.as_str(),
        "provider": provider,
    })
}

/// The recipient's own copy of a group's chat, `conversation_id`, with the
/// group's info over it: where a member answers a link and grants its
/// consents.
fn group_info_route(conversation_id: &str) -> Value {
    json!({
        "screen": NotificationScreen::GroupInfo.as_str(),
        "id": conversation_id,
    })
}

/// Trigger notification asking a member to confirm the link on `platform`
/// their group's coach proposed. Their confirmation is the consent to the read.
///
/// It opens the group's info over `member_room`, the member's own copy of the
/// group's chat, where the link waits with its consents; a member with no
/// copy yet is sent to their connections, whose card names the group.
pub async fn trigger_delegation_proposed(
    service: &Arc<NotificationService>,
    member_id: Uuid,
    tenant_id: TenantId,
    platform: LinkPlatform<'_>,
    coach_name: &str,
    group_name: &str,
    member_room: Option<&str>,
) {
    let dispatch = delegation_dispatch(
        member_id,
        tenant_id,
        NotificationEvent::DelegationProposed,
        json!({
            "coach_name": coach_name,
            "group_name": group_name,
            "platform_name": platform.name,
        }),
        member_room.map_or_else(|| connections_route(platform.provider), group_info_route),
    );
    deliver(service, dispatch, PushTier::P1).await;
}

/// Trigger notification telling the coach a member confirmed their link.
pub async fn trigger_delegation_confirmed(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    platform_name: &str,
    member_id: Uuid,
    member_name: &str,
    group_name: &str,
) {
    let dispatch = delegation_dispatch(
        coach_id,
        tenant_id,
        NotificationEvent::DelegationConfirmed,
        json!({
            "member_name": member_name,
            "group_name": group_name,
            "platform_name": platform_name,
        }),
        about_member(member_id, member_name),
    );
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger notification telling the coach a member declined their link.
pub async fn trigger_delegation_declined(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    platform_name: &str,
    member_id: Uuid,
    member_name: &str,
    group_name: &str,
) {
    let dispatch = delegation_dispatch(
        coach_id,
        tenant_id,
        NotificationEvent::DelegationDeclined,
        json!({
            "member_name": member_name,
            "group_name": group_name,
            "platform_name": platform_name,
        }),
        about_member(member_id, member_name),
    );
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger notification telling the coach a linked member left their
/// coaching-platform roster, which ended the link, naming the likely cause
/// where the `roster` listing rests on an opt-in.
pub async fn trigger_delegation_off_roster(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    roster: RosterPlatform<'_>,
    member_id: Uuid,
    member_name: &str,
    group_name: &str,
) {
    let dispatch = delegation_dispatch(
        coach_id,
        tenant_id,
        NotificationEvent::DelegationOffRoster,
        with_roster_cause(
            json!({
                "member_name": member_name,
                "group_name": group_name,
                "platform_name": roster.platform.name,
            }),
            roster.listing,
        ),
        about_member(member_id, member_name),
    );
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger notification telling the member their coach's roster dropped them.
///
/// Their workouts are no longer read through the coach's account; on a
/// `roster` whose listing rests on their app-access setting, the notice names
/// that setting as the likely cause. P1: their data on the platform stopped
/// flowing.
pub async fn trigger_delegation_off_coach_roster(
    service: &Arc<NotificationService>,
    member_id: Uuid,
    tenant_id: TenantId,
    roster: RosterPlatform<'_>,
    coach_name: &str,
    group_name: &str,
) {
    let dispatch = delegation_dispatch(
        member_id,
        tenant_id,
        NotificationEvent::DelegationOffCoachRoster,
        with_roster_cause(
            json!({
                "coach_name": coach_name,
                "group_name": group_name,
                "platform_name": roster.platform.name,
            }),
            roster.listing,
        ),
        connections_route(roster.platform.provider),
    );
    deliver(service, dispatch, PushTier::P1).await;
}

// ============================================================================
// Coach Plan Triggers (bypass frequency cap)
// ============================================================================
//
// A group's human coach builds a coached athlete's plan in a draft the athlete
// never sees (carnet#1069). Two of the coach's acts change what the athlete
// reads without the athlete doing anything, so each tells the athlete: the
// draft published as their plan, and that plan put on their provider calendar
// through the coach's link. Each is one person's act addressed to another,
// like a link notice, so it bypasses the daily cap the same way. A threshold
// the coach sets from Group info changes what the athlete's workouts are set
// on in the same way (carnet#1561), and tells them through the same dispatch.

/// A coach's notice for the athlete `athlete_id`, in category `coach`.
fn coach_plan_dispatch(
    athlete_id: Uuid,
    tenant_id: TenantId,
    event: NotificationEvent,
    params: Value,
    route: Value,
    transport_policy: TransportPolicy,
) -> EventDispatch {
    EventDispatch {
        user_id: athlete_id,
        tenant_id,
        category: NotificationCategory::Coach,
        event,
        params,
        route,
        actions: None,
        bypass_frequency_cap: true,
        transport_policy,
    }
}

/// Trigger notification telling an athlete their human coach published the
/// coach's draft of their plan, built for the goal race `race_name`.
///
/// `race_name` is `None` for a plan with no race yet: an athlete's own plan
/// starts at its first session (carnet#1841), and the notice then leaves the
/// race out rather than name an empty one.
///
/// It opens Home, where the published plan is. P1: the plan the athlete
/// trains on changed. `transport_policy` is the published plan's own
/// (carnet#769): the race the notice names is the plan's, and a route
/// publishing it runs in no derivation the facade could read it from.
pub async fn trigger_coach_plan_published(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    coach_name: &str,
    race_name: Option<&str>,
    transport_policy: TransportPolicy,
) {
    let params = race_name.map_or_else(
        || json!({ "coach_name": coach_name }),
        |race_name| json!({ "coach_name": coach_name, "race_name": race_name }),
    );
    let dispatch = coach_plan_dispatch(
        athlete_id,
        tenant_id,
        NotificationEvent::CoachPlanPublished,
        params,
        json!({ "screen": NotificationScreen::Activities.as_str() }),
        transport_policy,
    );
    deliver(service, dispatch, PushTier::P1).await;
}

/// Trigger notification telling an athlete their human coach put the
/// workouts of their plan on their `platform` calendar through the coach's
/// link.
///
/// It opens their connections on that platform's card, where the link and
/// its calendar-write consent are. P2: the plan itself did not change. Its
/// words carry the two names alone, nothing derived from the plan.
pub async fn trigger_coach_plan_pushed(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    coach_name: &str,
    platform: LinkPlatform<'_>,
) {
    let dispatch = coach_plan_dispatch(
        athlete_id,
        tenant_id,
        NotificationEvent::CoachPlanPushed,
        json!({ "coach_name": coach_name, "provider_name": platform.name }),
        connections_route(platform.provider),
        TransportPolicy::AnyTransport,
    );
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger notification telling an athlete their human coach set one of
/// their per-sport thresholds, `anchor` (its stored code, such as
/// `threshold_speed`), from Group info (carnet#1561).
///
/// The words name the coach and the anchor alone; the value is on the
/// athlete's physiology pane, which no screen token names, so the notice
/// carries no destination. P2: what the athlete's workouts are set on
/// changed, the plan itself did not.
pub async fn trigger_coach_physiology_set(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    coach_name: &str,
    anchor: &str,
) {
    let dispatch = coach_plan_dispatch(
        athlete_id,
        tenant_id,
        NotificationEvent::CoachPhysiologySet,
        json!({ "coach_name": coach_name, "anchor": anchor }),
        json!({}),
        TransportPolicy::AnyTransport,
    );
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger the alert telling a human coach about the athlete's check-in.
///
/// The athlete `athlete_id` reported pain or illness, a strong pain, or a
/// pause in the day's check-in (carnet#1855).
///
/// It goes out at once, past the daily cap, at P1: pain and illness bypass
/// the coach's digest by design. Its words name the athlete and nothing of
/// the answer — the lock screen shows it to whoever holds the phone — and it
/// opens the athlete, where the coach reads the answer in the app.
pub async fn trigger_check_in_alert(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    athlete_id: Uuid,
    athlete_name: &str,
) {
    let dispatch = EventDispatch {
        user_id: coach_id,
        tenant_id,
        category: NotificationCategory::Coach,
        event: NotificationEvent::CheckInAlert,
        params: json!({ "athlete_name": athlete_name }),
        route: about_member(athlete_id, athlete_name),
        actions: None,
        bypass_frequency_cap: true,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P1).await;
}

// ============================================================================
// Athlete notices of the plan and the watch (carnet#1858)
// ============================================================================
//
// Four things happen to an athlete's plan without the athlete doing anything,
// and each is told once, without nagging: the human coach approved a proposal,
// the coach had not answered when the default applied, the session did not
// reach the watch, and nothing synced after a planned session. Each is one
// message that names what happened and what to do. They bypass the daily cap
// — each answers something the athlete is waiting on — and the proposal's two
// name their room, so the athlete's door for that room decides where they
// arrive (carnet#1860). The words carry no health detail: the lock screen
// shows them to whoever holds the phone.

/// An athlete's notice about their plan or their watch, in `category`.
fn plan_notice(
    athlete_id: Uuid,
    tenant_id: TenantId,
    category: NotificationCategory,
    event: NotificationEvent,
    params: Value,
    route: Value,
    actions: Option<Vec<NotificationActionSpec>>,
) -> EventDispatch {
    EventDispatch {
        user_id: athlete_id,
        tenant_id,
        category,
        event,
        params,
        route,
        actions,
        bypass_frequency_cap: true,
        transport_policy: TransportPolicy::AnyTransport,
    }
}

/// Trigger the notice telling an athlete their human coach `coach_name`
/// approved the proposal on `session` (`3 × 8`, as the proposal wrote it).
///
/// `watch_updated` says the watch already holds the validated session, which
/// the body then says in place of the plan alone. It opens the room's
/// thread, `conversation_id`, whose proposal card updated in place. P1: the
/// plan the athlete trains on changed.
pub async fn trigger_plan_proposal_approved(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    approval: &ProposalApproval<'_>,
    room: NotificationRoom,
) {
    let dispatch = plan_notice(
        athlete_id,
        tenant_id,
        NotificationCategory::Coach,
        NotificationEvent::PlanProposalApproved,
        json!({
            "coach_name": approval.coach_name,
            PROPOSAL_SESSION_PARAM: approval.session,
            PROPOSAL_WATCH_UPDATED_PARAM: approval.watch_updated,
        }),
        conversation_route(approval.conversation_id),
        None,
    );
    deliver_in_room(
        service,
        dispatch,
        PushTier::P1,
        RoomDelivery::message_in(room),
    )
    .await;
}

/// What a coach's approval of a proposal tells the athlete.
#[derive(Debug, Clone, Copy)]
pub struct ProposalApproval<'a> {
    /// The coach, as the athlete's roster names them.
    pub coach_name: &'a str,
    /// The validated session, as the proposal wrote it.
    pub session: &'a str,
    /// The watch already holds the session.
    pub watch_updated: bool,
    /// The thread whose proposal card the approval updated.
    pub conversation_id: &'a str,
}

/// Trigger the notice telling an athlete their human coach `coach_name` had
/// not answered a proposal by the default hour, so the plan stays as it was.
///
/// Its words invite the athlete to stop the session and say so if it does not
/// go well. It opens the room's thread, `conversation_id`. P1: the athlete
/// trains on the plan this decides.
pub async fn trigger_plan_proposal_coach_silent(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    coach_name: &str,
    conversation_id: &str,
    room: NotificationRoom,
) {
    let dispatch = plan_notice(
        athlete_id,
        tenant_id,
        NotificationCategory::Coach,
        NotificationEvent::PlanProposalCoachSilent,
        json!({ "coach_name": coach_name }),
        conversation_route(conversation_id),
        None,
    );
    deliver_in_room(
        service,
        dispatch,
        PushTier::P1,
        RoomDelivery::message_in(room),
    )
    .await;
}

/// Trigger the notice telling an athlete the session did not reach their
/// watch through `platform`, for `cause` (a `WATCH_PUSH_CAUSE_*` value).
///
/// A sign-in the provider asks for carries the reconnect button and opens the
/// connections on the provider's card; a refusal opens the card alone. P1:
/// the watch does not hold what the plan says.
pub async fn trigger_watch_push_failed(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    platform: LinkPlatform<'_>,
    cause: &str,
) {
    let actions = (cause == WATCH_PUSH_CAUSE_RECONNECT).then(|| {
        vec![NotificationActionSpec {
            id: ACTION_RECONNECT,
            action_type: NotificationActionType::OpenScreen,
        }]
    });
    let dispatch = plan_notice(
        athlete_id,
        tenant_id,
        NotificationCategory::System,
        NotificationEvent::WatchPushFailed,
        json!({ "provider_name": platform.name, WATCH_PUSH_CAUSE_PARAM: cause }),
        connections_route(platform.provider),
        actions,
    );
    deliver(service, dispatch, PushTier::P1).await;
}

/// Trigger the notice telling a human coach, `coach_id`, that a session of
/// the athlete's plan did not reach the athlete's watch through
/// `provider_name`.
///
/// It names the athlete and the provider and nothing else, and opens the
/// athlete. P2: the athlete has been told what to do.
pub async fn trigger_watch_push_failed_coach(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    athlete_id: Uuid,
    athlete_name: &str,
    provider_name: &str,
) {
    let dispatch = plan_notice(
        coach_id,
        tenant_id,
        NotificationCategory::Coach,
        NotificationEvent::WatchPushFailedCoach,
        json!({ "athlete_name": athlete_name, "provider_name": provider_name }),
        about_member(athlete_id, athlete_name),
        None,
    );
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger the notice telling a human coach, `coach_id`, that the athlete
/// changed `dates` (`YYYY-MM-DD`, ascending) of their own plan.
///
/// It names the athlete and the dates, never what is planned on them, and
/// opens the athlete. P2: the change already applies.
pub async fn trigger_own_plan_changed_coach(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    athlete_id: Uuid,
    athlete_name: &str,
    dates: &[String],
) {
    let dispatch = plan_notice(
        coach_id,
        tenant_id,
        NotificationCategory::Coach,
        NotificationEvent::OwnPlanChangedCoach,
        json!({ "athlete_name": athlete_name, OWN_PLAN_CHANGED_DATES_PARAM: dates }),
        about_member(athlete_id, athlete_name),
        None,
    );
    deliver(service, dispatch, PushTier::P2).await;
}

/// Trigger the one question an athlete is asked when nothing synced after a
/// planned session.
///
/// It names the watch's own app, `platform`, and carries three answers —
/// open that app, « not tonight », « done without the watch ». It opens
/// Home, where the session is, and carries the planned day, `planned_on`
/// (`YYYY-MM-DD`), which the answers are recorded against.
///
/// P2: it asks, it does not announce a change.
pub async fn trigger_session_not_synced(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    platform: LinkPlatform<'_>,
    planned_on: &str,
) {
    let dispatch = plan_notice(
        athlete_id,
        tenant_id,
        NotificationCategory::System,
        NotificationEvent::SessionNotSynced,
        json!({ "provider_name": platform.name }),
        json!({
            "screen": NotificationScreen::Activities.as_str(),
            "date": planned_on,
        }),
        Some(vec![
            NotificationActionSpec {
                id: ACTION_OPEN_PROVIDER_APP,
                action_type: NotificationActionType::OpenScreen,
            },
            NotificationActionSpec {
                id: ACTION_NOT_DONE,
                action_type: NotificationActionType::OpenScreen,
            },
            NotificationActionSpec {
                id: ACTION_DONE_WITHOUT_WATCH,
                action_type: NotificationActionType::OpenScreen,
            },
        ]),
    );
    deliver(service, dispatch, PushTier::P2).await;
}

// ============================================================================
// Coach-access Triggers (bypass frequency cap)
// ============================================================================
//
// An admin decides a coach's request for coach access (ADR-018: asking
// never grants). The decision is a one-off answer to something the coach
// asked for and is waiting on, so it bypasses the daily cap like agent
// traffic, and goes out at P1: it changes what the coach can do in the app.

/// Trigger the notice telling a coach their coach-access request was
/// granted (carnet#1521).
///
/// It opens Home, which is the coach's Home now — the same destination the
/// published-plan notice opens — and carries the one button that says so.
/// Its words carry nothing of the request: the groups the grant attached are
/// said in each group's own room.
pub async fn trigger_coach_access_granted(
    service: &Arc<NotificationService>,
    user_id: Uuid,
    tenant_id: TenantId,
) {
    let dispatch = EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::System,
        event: NotificationEvent::CoachAccessGranted,
        params: json!({}),
        route: json!({ "screen": NotificationScreen::Activities.as_str() }),
        actions: Some(vec![NotificationActionSpec {
            id: ACTION_OPEN_COACH_HOME,
            action_type: NotificationActionType::OpenScreen,
        }]),
        bypass_frequency_cap: true,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P1).await;
}

/// Trigger the notice telling a coach their coach-access request was
/// declined, with the admin's `reason` when one was given.
///
/// It carries no destination: the request's declined state, where the coach
/// asks again, is wherever they asked from, which no screen token names. The
/// reason is the admin's own words, stored as a parameter so the feed
/// renders it inside the sentence of whatever language the coach reads.
pub async fn trigger_coach_access_declined(
    service: &Arc<NotificationService>,
    user_id: Uuid,
    tenant_id: TenantId,
    reason: Option<&str>,
) {
    let mut params = Map::new();
    if let Some(reason) = reason {
        params.insert(
            COACH_ACCESS_DECLINE_REASON_PARAM.to_owned(),
            Value::from(reason),
        );
    }
    let dispatch = EventDispatch {
        user_id,
        tenant_id,
        category: NotificationCategory::System,
        event: NotificationEvent::CoachAccessDeclined,
        params: Value::Object(params),
        route: json!({}),
        actions: None,
        bypass_frequency_cap: true,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver(service, dispatch, PushTier::P1).await;
}

#[cfg(test)]
mod tests {
    /// The service under test is the `SQLite` one.
    #[cfg(feature = "sqlite")]
    mod sqlite_dispatch {
        use std::sync::{Arc, Mutex, PoisonError};

        use async_trait::async_trait;
        use pierre_test_support::db::create_sqlite_test_db;
        use uuid::Uuid;

        use pierre_core::transport::TransportPolicy;

        use super::super::{
            trigger_coach_digest, trigger_routine_post, trigger_training_load_alert,
        };
        use crate::events::notification_policy;
        use crate::models::TenantId;
        use crate::{DispatchRequest, NotificationChannelSink, NotificationService};

        /// A linked chat channel that records whom it delivered to.
        #[derive(Default)]
        struct RecordingSink {
            delivered: Mutex<Vec<Uuid>>,
        }

        #[async_trait]
        impl NotificationChannelSink for RecordingSink {
            async fn deliver(&self, request: &DispatchRequest) -> usize {
                self.delivered
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request.user_id);
                1
            }
        }

        /// A trigger returns only once its dispatch has finished: the stored
        /// row is written and the linked chat has been told. Nothing is left to
        /// run after the request that raised it answers, where an instance
        /// with `cpu_idle` has no CPU for it (carnet#1352). The test runs on
        /// one thread, so a dispatch spawned instead of awaited would not have
        /// run when the trigger returns.
        #[tokio::test]
        async fn a_trigger_has_delivered_by_the_time_it_returns() {
            let db = create_sqlite_test_db().await.unwrap();
            let pool = db.sqlite_pool().unwrap().clone();
            let sink = Arc::new(RecordingSink::default());
            let channel_sink: Arc<dyn NotificationChannelSink> = Arc::<RecordingSink>::clone(&sink);
            let service =
                Arc::new(NotificationService::from_sqlite(pool).with_channel_sink(channel_sink));
            let (user_id, tenant_id) = (Uuid::new_v4(), TenantId(Uuid::new_v4()));

            trigger_training_load_alert(
                &service,
                user_id,
                tenant_id,
                120.0,
                Some("conversation-1"),
            )
            .await;

            let (_, total, _) = service
                .list_notifications(user_id, tenant_id, 10, 0, None, false)
                .await
                .unwrap();
            assert_eq!(total, 1, "the row is stored before the trigger returns");
            assert_eq!(
                sink.delivered
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_slice(),
                [user_id],
                "the linked chat is told before the trigger returns"
            );
        }

        /// carnet#1948: a routine's post landed in the app because no chat
        /// could take it, so its notification is stored for the app and no
        /// linked chat is told; the coach's morning digest alike.
        #[tokio::test]
        async fn a_routine_post_in_the_app_tells_no_chat() {
            let db = create_sqlite_test_db().await.unwrap();
            let pool = db.sqlite_pool().unwrap().clone();
            let sink = Arc::new(RecordingSink::default());
            let channel_sink: Arc<dyn NotificationChannelSink> = Arc::<RecordingSink>::clone(&sink);
            let service =
                Arc::new(NotificationService::from_sqlite(pool).with_channel_sink(channel_sink));
            let (user_id, tenant_id) = (Uuid::new_v4(), TenantId(Uuid::new_v4()));

            trigger_routine_post(
                &service,
                user_id,
                tenant_id,
                "conversation-1",
                "Coach",
                None,
            )
            .await;
            trigger_coach_digest(&service, user_id, tenant_id, "conversation-1", 2, None).await;

            let (_, total, _) = service
                .list_notifications(user_id, tenant_id, 10, 0, None, false)
                .await
                .unwrap();
            assert_eq!(
                total, 2,
                "bug: a routine's in-app notification was not stored"
            );
            assert!(
                sink.delivered
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_empty(),
                "bug: a routine post held off the chats was announced on a chat"
            );
        }

        /// A trigger fired inside a derivation that served first-party-only
        /// data is restricted by it; one fired outside any is left open
        /// (carnet#769).
        #[tokio::test]
        async fn a_trigger_carries_the_stamp_of_the_derivation_it_fired_from() {
            let db = create_sqlite_test_db().await.unwrap();
            let pool = db.sqlite_pool().unwrap().clone();
            for (probe, expected) in [
                (
                    TransportPolicy::FirstPartyOnly,
                    TransportPolicy::FirstPartyOnly,
                ),
                (TransportPolicy::AnyTransport, TransportPolicy::AnyTransport),
            ] {
                let service = Arc::new(
                    NotificationService::from_sqlite(pool.clone())
                        .with_provenance(Arc::new(move || probe)),
                );
                let (user_id, tenant_id) = (Uuid::new_v4(), TenantId(Uuid::new_v4()));
                trigger_training_load_alert(
                    &service,
                    user_id,
                    tenant_id,
                    120.0,
                    Some("conversation-1"),
                )
                .await;

                let (rows, total, _) = service
                    .list_notifications(user_id, tenant_id, 10, 0, None, false)
                    .await
                    .unwrap();
                assert_eq!(total, 1, "{probe:?}");
                assert_eq!(
                    notification_policy(rows[0].transport_policy),
                    expected,
                    "{probe:?}"
                );
                assert!(
                    rows[0]
                        .data
                        .as_ref()
                        .is_none_or(|data| data.get("first_party_only").is_none()),
                    "the restriction is the row's own field, never a key in its data: {:?}",
                    rows[0].data
                );
            }
        }
    }
}
