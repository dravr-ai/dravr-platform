// ABOUTME: Where a question is asked privately — the asker's Home or a coach's lane — and how its answer reaches them
// ABOUTME: The place is read under the asker's own tenant; the reach off the messaging session the room was asked in

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The private place and the reach (carnet#2048).
//!
//! Both are read here, server-side, from the conversation and the message
//! asked: nothing the asking turn says chooses them. The place lives under
//! the asker's own tenant, never the room's — a messaging group chat bound to
//! a coaching group lives under its bot's — and is never forged but for
//! Home, which every person has: a coach's lane is the thread they already
//! keep about the room's one athlete, or none, and then Home.

use pierre_core::models::groups::CoachingGroup;
use pierre_core::models::{ConversationRecord, PrivateReach};
use pierre_services::coached_athlete::solo_athlete;
use pierre_services::personal_thread::{resolve_personal_thread, PersonalForge};
use pierre_tool_runtime::private_asker::AskPrivately;
use serde_json::Value;
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::conversation_title::fresh_title_fallback;

/// The coach's lane for a question asked in `origin`.
///
/// The thread they keep about the one athlete of the room's group, when they
/// are its coach and keep one. `None` otherwise, and the question goes to Home.
pub(super) async fn lane(
    resources: &ServerContext,
    request: &AskPrivately,
    origin: &ConversationRecord,
) -> Option<String> {
    let athlete = coached_room_athlete(resources, request, origin).await?;
    resources
        .common
        .repos
        .chat
        .subject_conversation(&request.asker.to_string(), request.asker_tenant, athlete)
        .await
        .inspect_err(|e| {
            warn!(error = %e, "answer privately: the coach's lane could not be read; asking in Home");
        })
        .ok()
        .flatten()
        .map(|conversation| conversation.id)
}

/// The one athlete of `origin`'s group, when the asker is its coach.
async fn coached_room_athlete(
    resources: &ServerContext,
    request: &AskPrivately,
    origin: &ConversationRecord,
) -> Option<Uuid> {
    let group = room_group(resources, request, origin).await?;
    if group.coach_user_id != Some(request.asker) {
        return None;
    }
    solo_athlete(&resources.common.repos, &group)
        .await
        .inspect_err(|e| {
            warn!(error = %e, "answer privately: the room's athlete could not be read; asking in Home");
        })
        .ok()
        .flatten()
}

/// The group `origin` is the room of; `None` for a conversation bound to no
/// group, and for a group that cannot be read (logged).
async fn room_group(
    resources: &ServerContext,
    request: &AskPrivately,
    origin: &ConversationRecord,
) -> Option<CoachingGroup> {
    let group_id = origin.group_id.as_deref()?;
    resources
        .common
        .repos
        .groups
        .get_group(group_id, request.origin_conversation_tenant)
        .await
        .inspect_err(|e| {
            warn!(error = %e, "answer privately: the room's group could not be read; asking in Home");
        })
        .ok()
        .flatten()
}

/// The asker's Home, forged when they have none yet. `None` (logged) when it
/// cannot be resolved.
pub(super) async fn home(resources: &ServerContext, request: &AskPrivately) -> Option<String> {
    let asker = request.asker.to_string();
    let title_fallback = fresh_title_fallback(resources, &asker).await;
    let resolved = resolve_personal_thread(
        &resources.common.repos,
        &asker,
        request.asker_tenant,
        PersonalForge {
            title_fallback: &title_fallback,
            // A question asked on someone's behalf never starts a walk.
            guided_flow: false,
            llm_chain: &resources.common.config.llm_chain,
        },
    )
    .await;
    match resolved {
        Ok(thread) => Some(thread.conversation.id),
        Err(e) => {
            warn!(error = %e, "answer privately: the asker's Home could not be resolved");
            None
        }
    }
}

/// How the answer reaches the asker: privately on the messaging group chat
/// the question was asked in, or in the app. A session that cannot be read
/// leaves the answer in the app.
pub(super) async fn reach(resources: &ServerContext, request: &AskPrivately) -> PrivateReach {
    let session = resources
        .common
        .repos
        .messaging
        .get_session_by_pierre_conversation_id(
            request.origin_conversation_tenant,
            &request.origin_conversation_id,
        )
        .await;
    match session {
        Ok(Some(session)) => chat_reach(&session, request.asker).unwrap_or(PrivateReach::App),
        Ok(None) => PrivateReach::App,
        Err(e) => {
            warn!(error = %e, "answer privately: the room's messaging session could not be read; the answer is delivered in the app");
            PrivateReach::App
        }
    }
}

/// The reach of an answer asked from the group chat `session` writes into:
/// its channel, the bot's tenant the session lives under, the chat, and the
/// asker's own id on the channel. `None` for a session that is no group
/// chat's, whose chat is not on record, or that is not the asker's.
fn chat_reach(session: &Value, asker: Uuid) -> Option<PrivateReach> {
    let text = |key: &str| session.get(key).and_then(Value::as_str);
    if session.get("is_direct_message").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    if Uuid::parse_str(text("user_id")?).ok()? != asker {
        return None;
    }
    Some(PrivateReach::Chat {
        channel: text("channel_type")?.to_owned(),
        channel_tenant_id: text("tenant_id")?.to_owned(),
        room_chat_id: text("channel_conversation_id")?.to_owned(),
        sender_channel_id: text("channel_user_id")?.to_owned(),
        // The session records the chat, not the forum topic a message was
        // posted in: the room's line lands where the room's other
        // answered-privately notice does (`room_echo`).
        thread_id: None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn session(asker: Uuid, is_direct_message: &Value) -> Value {
        json!({
            "id": "session-1",
            "user_id": asker.to_string(),
            "tenant_id": "bot-tenant",
            "channel_type": "telegram",
            "channel_user_id": "4242",
            "channel_conversation_id": "-100777",
            "pierre_conversation_id": "room",
            "is_direct_message": is_direct_message,
        })
    }

    /// A group chat's session names the asker's own channel id beside the
    /// room's: the answer is addressed to the one, never the other.
    #[test]
    fn a_group_chat_session_reaches_the_asker_on_its_channel() {
        let asker = Uuid::new_v4();
        assert_eq!(
            chat_reach(&session(asker, &json!(false)), asker),
            Some(PrivateReach::Chat {
                channel: "telegram".to_owned(),
                channel_tenant_id: "bot-tenant".to_owned(),
                room_chat_id: "-100777".to_owned(),
                sender_channel_id: "4242".to_owned(),
                thread_id: None,
            }),
            "bug: a group chat's session did not reach its asker on the chat's channel"
        );
    }

    /// A direct message, a session whose chat is not on record, and another
    /// member's session all leave the answer in the app.
    #[test]
    fn any_other_session_leaves_the_answer_in_the_app() {
        let asker = Uuid::new_v4();
        assert_eq!(
            chat_reach(&session(asker, &json!(true)), asker),
            None,
            "bug: a direct message's session is read as a group chat's"
        );
        assert_eq!(
            chat_reach(&session(asker, &Value::Null), asker),
            None,
            "bug: a session whose chat is not on record is read as a group chat's"
        );
        assert_eq!(
            chat_reach(&session(Uuid::new_v4(), &json!(false)), asker),
            None,
            "bug: another member's session reaches the asker"
        );
    }
}
