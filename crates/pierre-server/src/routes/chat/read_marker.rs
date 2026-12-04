// ABOUTME: POST/DELETE handlers for /api/chat/conversations/{id}/read — the caller's read marker
// ABOUTME: POST advances it (never backwards); DELETE clears it, which is "mark unread"
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
#[cfg(feature = "client-notifications")]
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use pierre_core::errors::AppError;
#[cfg(feature = "client-notifications")]
use pierre_core::models::TenantId;
use pierre_middleware::AuthenticatedUser;

use super::common::{get_tenant_id, refuse_unserved_thread_by_id};

/// Body of `POST …/read`. Optional: an empty body marks the whole thread read.
#[derive(Debug, Default, Deserialize)]
pub struct MarkReadRequest {
    /// The newest message the caller has seen. Absent means the newest
    /// `user`/`assistant` row of the conversation.
    #[serde(default)]
    pub up_to_message_id: Option<String>,
    /// The newest room entry the caller has seen, on a conversation tied to a
    /// group: a room thread shows the room's transcript, whose entries never
    /// land in the caller's own conversation (carnet#1988). Exclusive with
    /// `up_to_message_id`.
    #[serde(default)]
    pub up_to_entry_id: Option<String>,
}

/// What one `POST …/read` advances the marker to.
enum ReadUpTo<'body> {
    /// A message of the conversation, or its newest row when `None`.
    Message(Option<&'body str>),
    /// An entry of the conversation's own room.
    Entry(&'body str),
}

impl MarkReadRequest {
    /// The one target the body names. Naming both a message and a room entry
    /// is refused: the client means one row it has on screen.
    fn up_to(&self) -> Result<ReadUpTo<'_>, AppError> {
        let message = named(self.up_to_message_id.as_deref());
        let entry = named(self.up_to_entry_id.as_deref());
        match (message, entry) {
            (Some(_), Some(_)) => Err(AppError::invalid_input(
                "Name either up_to_message_id or up_to_entry_id, not both",
            )),
            (None, Some(entry)) => Ok(ReadUpTo::Entry(entry)),
            (message, None) => Ok(ReadUpTo::Message(message)),
        }
    }
}

/// An id the body names, trimmed; blank reads as absent.
fn named(id: Option<&str>) -> Option<&str> {
    id.map(str::trim).filter(|id| !id.is_empty())
}

/// Advance the caller's read marker, up to a message or a room entry.
///
/// Naming both is a 400. Monotonic: a client re-marking an older row than
/// the marker already covers changes nothing, so two tabs racing cannot
/// resurrect unread rows. A stranger, a message id that is not in this
/// conversation, and an entry id that is not of its own room (or a
/// conversation tied to no room) all get 404 — the existence of a thread is
/// never disclosed to someone outside it. An outside client marks only a
/// thread it opened (carnet#1966).
pub(super) async fn mark_read(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(conversation_id): Path<String>,
    body: Option<Json<MarkReadRequest>>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    refuse_unserved_thread_by_id(&resources, &auth, &conversation_id, tenant_id).await?;
    let request = body.map_or_default(|Json(request)| request);
    let chat = &resources.common.repos.chat;
    let user_id = auth.user_id.to_string();
    let marked = match request.up_to()? {
        ReadUpTo::Message(up_to) => {
            chat.mark_conversation_read(&conversation_id, &user_id, tenant_id, up_to)
                .await?
        }
        // An id that is no entry at all is refused as a foreign one is.
        ReadUpTo::Entry(entry) => match Uuid::parse_str(entry) {
            Ok(entry) => {
                chat.mark_conversation_read_to_entry(&conversation_id, &user_id, tenant_id, entry)
                    .await?
            }
            Err(_) => false,
        },
    };
    if !marked {
        return Err(AppError::not_found("Conversation not found"));
    }
    #[cfg(feature = "client-notifications")]
    clear_thread_notifications(&resources, auth.user_id, tenant_id, &conversation_id).await;

    Ok((StatusCode::NO_CONTENT, ()).into_response())
}

/// Mark read the caller's notifications that open `conversation_id`, now
/// that they have read the thread itself: the inbox keeps no "message from
/// your agent" for a reply already on screen.
///
/// Best-effort, as the read marker is: a row left unread costs one stale
/// badge, which the inbox's own mark-read clears.
#[cfg(feature = "client-notifications")]
pub(super) async fn clear_thread_notifications(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    conversation_id: &str,
) {
    let Some(service) = resources.common.notification_service.as_ref() else {
        return;
    };
    if let Err(e) = service
        .mark_conversation_notifications_read(
            user_id,
            pierre_notifications::TenantId(tenant_id.as_uuid()),
            conversation_id,
        )
        .await
    {
        warn!(
            conversation_id = %conversation_id,
            error = %e,
            "the thread's notifications could not be marked read"
        );
    }
}

/// Clear the caller's read marker — mark the thread unread.
///
/// Every `user`/`assistant` row counts as unread again until the thread is
/// opened. Idempotent for a participant; a stranger gets 404. An outside
/// client marks only a thread it opened (carnet#1966).
pub(super) async fn mark_unread(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(conversation_id): Path<String>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    refuse_unserved_thread_by_id(&resources, &auth, &conversation_id, tenant_id).await?;

    let cleared = resources
        .common
        .repos
        .chat
        .clear_conversation_read_marker(&conversation_id, &auth.user_id.to_string(), tenant_id)
        .await?;
    if !cleared {
        return Err(AppError::not_found("Conversation not found"));
    }

    Ok((StatusCode::NO_CONTENT, ()).into_response())
}
