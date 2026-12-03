// ABOUTME: Agent traffic triggers: an agent's reply in a room, and a routine's post or brief digest that landed in the app
// ABOUTME: All bypass the frequency cap; what a routine raises reaches the app alone, never a linked chat

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Agent triggers (bypass frequency cap).

use std::sync::Arc;
use std::time::Duration;

use pierre_core::models::NotificationRoom;
use pierre_core::transport::TransportPolicy;
use serde_json::json;
use tracing::warn;
use uuid::Uuid;

use super::{conversation_route, deliver_in_room};
use crate::events::{NotificationActionSpec, ACTION_REPLY};
use crate::models::{NotificationActionType, NotificationCategory, TenantId};
use crate::{EventDispatch, NotificationEvent, NotificationService, PushTier, RoomDelivery};

/// How long an agent's in-app reply may sit unread before
/// [`trigger_agent_message_in_room`] is raised for it.
///
/// Both apps advance the thread's read marker the moment a reply lands on a
/// thread the athlete is looking at; a reply still unread once this has
/// passed was not seen, and is the one worth a push.
pub const UNSEEN_REPLY_GRACE: Duration = Duration::from_secs(5);

/// Trigger notification when an agent sends a message to an athlete in
/// `room`: the athlete's door for that room decides whether their phone is
/// pushed and whether their linked chats are told (carnet#1860).
pub async fn trigger_agent_message_in_room(
    service: &Arc<NotificationService>,
    athlete_id: Uuid,
    tenant_id: TenantId,
    conversation_id: &str,
    agent_name: &str,
    room: NotificationRoom,
) {
    deliver_in_room(
        service,
        agent_message_dispatch(athlete_id, tenant_id, conversation_id, agent_name),
        PushTier::P1,
        RoomDelivery::message_in(room),
    )
    .await;
}

/// Trigger the notification that a routine's post, written by `agent_name`,
/// landed in the recipient's app thread `conversation_id` (carnet#1948).
///
/// App only. A routine's post goes to a chat whenever one can take it
/// (carnet#1947), so one that landed in the app found every chat closed to
/// it: behind the recipient's door, or past Meta's 24-hour window. A pointer
/// on a chat would be free-form text sent where the post itself could not go.
pub async fn trigger_routine_post(
    service: &Arc<NotificationService>,
    recipient_id: Uuid,
    tenant_id: TenantId,
    conversation_id: &str,
    agent_name: &str,
) {
    deliver_in_app(
        service,
        agent_message_dispatch(recipient_id, tenant_id, conversation_id, agent_name),
        PushTier::P1,
    )
    .await;
}

/// The [`NotificationEvent::AgentMessage`] telling `recipient_id` that
/// `agent_name` wrote in their thread `conversation_id`, answerable from the
/// push.
fn agent_message_dispatch(
    recipient_id: Uuid,
    tenant_id: TenantId,
    conversation_id: &str,
    agent_name: &str,
) -> EventDispatch {
    EventDispatch {
        user_id: recipient_id,
        tenant_id,
        category: NotificationCategory::Coach,
        event: NotificationEvent::AgentMessage,
        params: json!({ "agent_name": agent_name }),
        route: conversation_route(conversation_id),
        actions: Some(vec![NotificationActionSpec {
            id: ACTION_REPLY,
            action_type: NotificationActionType::QuickReply,
        }]),
        bypass_frequency_cap: true,
        transport_policy: TransportPolicy::AnyTransport,
    }
}

/// Trigger the push that the human coach's morning digest landed in their
/// own thread `conversation_id` with `pending` proposals waiting on their
/// call (carnet#1856).
///
/// Its words are what a lock screen may show: how many proposals wait,
/// never an athlete's name or what anyone reported; the digest itself is
/// read once the phone is unlocked. It is a message in the coach's personal
/// room, so their notification door decides whether the phone is pushed
/// (carnet#1860).
///
/// App only, as for [`trigger_routine_post`]: the digest landed in the app
/// because no chat could take it (carnet#1948).
pub async fn trigger_coach_digest(
    service: &Arc<NotificationService>,
    coach_id: Uuid,
    tenant_id: TenantId,
    conversation_id: &str,
    pending: u32,
) {
    let dispatch = EventDispatch {
        user_id: coach_id,
        tenant_id,
        category: NotificationCategory::Coach,
        event: NotificationEvent::CoachDigest,
        params: json!({ "item_count": pending }),
        route: conversation_route(conversation_id),
        actions: None,
        bypass_frequency_cap: true,
        transport_policy: TransportPolicy::AnyTransport,
    };
    deliver_in_app(service, dispatch, PushTier::P1).await;
}

/// [`super::deliver`] to the app alone: the stored row and the device push, never
/// a linked chat. The recipient's door still decides whether their phone is
/// pushed.
async fn deliver_in_app(
    service: &NotificationService,
    mut dispatch: EventDispatch,
    tier: PushTier,
) {
    // The stamp of the derivation the trigger fired from (carnet#769).
    dispatch.transport_policy = dispatch
        .transport_policy
        .strictest(service.derived_policy());
    // Boxed for the reason `deliver_in_room` is.
    if let Err(e) = Box::pin(service.dispatch_event_in_app(&dispatch, tier)).await {
        warn!(
            user_id = %dispatch.user_id,
            notification_type = %dispatch.event.wire(),
            error = %e,
            "Notification dispatch failed"
        );
    }
}
