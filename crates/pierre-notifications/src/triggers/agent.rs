// ABOUTME: Agent traffic triggers: a routine's post or the coach's brief digest that landed in the app
// ABOUTME: Both bypass the frequency cap and reach the app alone, never a linked chat; an unread live reply notifies no one

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Agent triggers (bypass frequency cap).

use std::sync::Arc;

use pierre_core::transport::TransportPolicy;
use serde_json::{json, Value};
use tracing::warn;
use uuid::Uuid;

use super::conversation_route;
use crate::events::{
    NotificationActionSpec, ACTION_REPLY, AGENT_MESSAGE_PREVIEW_PARAM,
    AGENT_MESSAGE_PREVIEW_TITLE_PARAM,
};
use crate::models::{NotificationActionType, NotificationCategory, TenantId};
use crate::{EventDispatch, NotificationEvent, NotificationService, PushTier};

/// What a routine post's push shows of the post itself (carnet#1948).
///
/// Only for a post about its recipient alone: a lock screen shows it to
/// whoever holds the phone, so a post naming other people (a coach's brief)
/// is pushed without one.
#[derive(Debug, Clone, Copy)]
pub struct PostPreview<'post> {
    /// The push's title: the routine's own name, or the agent's.
    pub title: &'post str,
    /// The post's first line, shaped to one line of plain text.
    pub line: &'post str,
    /// Where the post itself may be served (carnet#769): a push quoting it
    /// goes no further, whichever task raises it.
    pub policy: TransportPolicy,
}

/// Trigger the notification that a routine's post, written by `agent_name`,
/// landed in the recipient's app thread `conversation_id` (carnet#1948).
///
/// With `preview` the push reads as the post: its title, then its first
/// line, restricted as the post is. Without one it says only that
/// `agent_name` wrote.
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
    preview: Option<PostPreview<'_>>,
) {
    let mut dispatch = agent_message_dispatch(recipient_id, tenant_id, conversation_id, agent_name);
    if let Some(preview) = preview {
        quote_post(&mut dispatch, preview);
    }
    deliver_in_app(service, dispatch, PushTier::P1).await;
}

/// Carry `preview` on an agent message: its words on the parameters, where
/// the renderer reads them, and the post's own transport policy on the
/// dispatch, since the push now quotes the post. A blank line carries
/// nothing: the push then says only who wrote.
fn quote_post(dispatch: &mut EventDispatch, preview: PostPreview<'_>) {
    let line = preview.line.trim();
    let Value::Object(params) = &mut dispatch.params else {
        return;
    };
    if line.is_empty() {
        return;
    }
    params.insert(AGENT_MESSAGE_PREVIEW_PARAM.to_owned(), Value::from(line));
    params.insert(
        AGENT_MESSAGE_PREVIEW_TITLE_PARAM.to_owned(),
        Value::from(preview.title.trim()),
    );
    dispatch.transport_policy = dispatch.transport_policy.strictest(preview.policy);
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

/// [`super::deliver`] to the app alone: the stored row, never a linked chat.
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

#[cfg(test)]
mod tests {
    /// The service under test is the `SQLite` one.
    #[cfg(feature = "sqlite")]
    mod sqlite_dispatch {
        use std::sync::Arc;

        use pierre_core::transport::TransportPolicy;
        use pierre_test_support::db::create_sqlite_test_db;
        use serde_json::Value;
        use uuid::Uuid;

        use super::super::{trigger_routine_post, PostPreview};
        use crate::events::{notification_policy, AGENT_MESSAGE_PREVIEW_PARAM, PARAMS_DATA_KEY};
        use crate::models::TenantId;
        use crate::NotificationService;

        /// carnet#1948: a push quoting a routine's post carries its line and
        /// goes no further than the post may (carnet#769), though it is
        /// raised after the turn that wrote the post has ended. A blank line
        /// quotes nothing, and the pointer left says only who wrote.
        #[tokio::test]
        async fn a_quoting_push_is_restricted_as_the_post_it_quotes() {
            let db = create_sqlite_test_db().await.unwrap();
            let pool = db.sqlite_pool().unwrap().clone();
            let service = Arc::new(NotificationService::from_sqlite(pool));
            for (line, quoted, expected) in [
                (
                    "Belle sortie ce matin.",
                    Some("Belle sortie ce matin."),
                    TransportPolicy::FirstPartyOnly,
                ),
                ("  ", None, TransportPolicy::AnyTransport),
            ] {
                let (user_id, tenant_id) = (Uuid::new_v4(), TenantId(Uuid::new_v4()));
                trigger_routine_post(
                    &service,
                    user_id,
                    tenant_id,
                    "conversation-1",
                    "Coach",
                    Some(PostPreview {
                        title: "Mon brief",
                        line,
                        policy: TransportPolicy::FirstPartyOnly,
                    }),
                )
                .await;

                let (rows, total, _) = service
                    .list_notifications(user_id, tenant_id, 10, 0, None, false)
                    .await
                    .unwrap();
                assert_eq!(total, 1, "bug: the routine's push was not stored: {line:?}");
                let params = rows[0]
                    .data
                    .as_ref()
                    .and_then(|data| data.get(PARAMS_DATA_KEY));
                assert_eq!(
                    params
                        .and_then(|params| params.get(AGENT_MESSAGE_PREVIEW_PARAM))
                        .and_then(Value::as_str),
                    quoted,
                    "bug: the push does not quote the post's line as given: {params:?}"
                );
                assert_eq!(
                    notification_policy(rows[0].transport_policy),
                    expected,
                    "bug: the push travels further than the post it quotes: {line:?}"
                );
            }
        }
    }
}
