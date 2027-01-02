// ABOUTME: Handlers for /api/chat/conversations/{id}/participants — list, add, remove
// ABOUTME: Membership-gated: only a participant may see or change who is in the thread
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
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use pierre_auth::auth::AuthResult;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::{ConversationRecord, ParticipantRole, TenantId};
use pierre_middleware::AuthenticatedUser;

use super::common::{
    conversation_not_found, get_tenant_id, refuse_foreign_thread, refuse_unshared_subject,
};
use super::dto::{AddParticipantRequest, ParticipantListResponse, ParticipantResponse};

/// The membership check every participant route reuses: the caller must
/// already be in the conversation, in this tenant.
///
/// A stranger gets the same 404 the conversation routes give, so the
/// existence of a thread is never disclosed to someone outside it. An
/// outside client (an API key) lists, adds and removes participants only on
/// a thread it opened itself (`refuse_foreign_thread`, carnet#1966): anyone
/// it added to another thread would read replies built from the agent's
/// memory (T3).
async fn require_participant(
    resources: &ServerContext,
    conversation_id: &str,
    auth: &AuthResult,
    tenant_id: TenantId,
) -> Result<ConversationRecord, AppError> {
    let conv = resources
        .common
        .repos
        .chat
        .get_conversation(conversation_id, &auth.user_id.to_string(), tenant_id)
        .await?
        .ok_or_else(conversation_not_found)?;
    refuse_unshared_subject(resources, auth, &conv).await?;
    refuse_foreign_thread(auth, &conv)?;
    Ok(conv)
}

/// List who is in the conversation, owner first.
pub(super) async fn list_participants(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(conversation_id): Path<String>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    require_participant(&resources, &conversation_id, &auth, tenant_id).await?;

    let participants = resources
        .common
        .repos
        .chat
        .list_participants(&conversation_id, tenant_id)
        .await?
        .into_iter()
        .map(ParticipantResponse::from)
        .collect();

    Ok((
        StatusCode::OK,
        Json(ParticipantListResponse { participants }),
    )
        .into_response())
}

/// Add a user to the conversation.
///
/// Only the account's own signed-in session adds someone.
///
/// Cross-tenant is refused explicitly: a conversation lives in one tenant
/// and every participant is a member of it, so a user with no `tenant_users`
/// row there is answered with 403 rather than silently written as a
/// membership the read predicate would never honour. Re-adding an existing
/// participant is idempotent and returns the row as it stands.
pub(super) async fn add_participant(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(conversation_id): Path<String>,
    Json(request): Json<AddParticipantRequest>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    // Whoever is added keeps reading and posting in the thread after an
    // admin's support session ends (carnet#1634).
    auth.refuse_impersonation(
        resources.common.repos.admin_audit.as_ref(),
        "add a conversation participant",
    )
    .await?;
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    let conversation = require_participant(&resources, &conversation_id, &auth, tenant_id).await?;
    // After an API key ends too, on a thread the key opened: any other thread
    // was refused it as unavailable over its transport just above.
    auth.require_own_session()?;
    // The personal thread is the athlete and Dravr alone — the thread Home
    // opens and the coach posts into. Talking with someone else is a group
    // (carnet#840).
    if conversation.personal {
        return Err(AppError::invalid_input(
            "The personal thread cannot be shared; start a group to talk with someone",
        ));
    }
    // A coach's thread about one athlete carries that athlete's data under
    // the coach's view alone; anyone added would read it (carnet#1070).
    if conversation.subject_user_id.is_some() {
        return Err(AppError::invalid_input(
            "A thread about one athlete's plan cannot be shared",
        ));
    }
    // A group's room is read by the group's members, each under their own
    // consent: someone added here would read what the members shared with
    // the group, or with its coach alone. Joining the group is how someone
    // enters its room (carnet#1511 design call 5).
    if conversation.group_id.is_some() {
        return Err(AppError::invalid_input(
            "A group's room is read by its members; invite them to the group instead",
        ));
    }

    let target = Uuid::parse_str(request.user_id.trim())
        .map_err(|_| AppError::invalid_input("user_id must be a UUID"))?;

    let in_tenant = resources
        .common
        .repos
        .tenants
        .get_user_role(target, tenant_id)
        .await?
        .is_some();
    if !in_tenant {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "Cannot add a user who is not a member of this conversation's tenant",
        ));
    }

    let participant = resources
        .common
        .repos
        .chat
        .add_participant(
            &conversation_id,
            tenant_id,
            &target.to_string(),
            &auth.user_id.to_string(),
        )
        .await?;

    Ok((
        StatusCode::CREATED,
        Json(ParticipantResponse::from(participant)),
    )
        .into_response())
}

/// Remove a member from the conversation.
///
/// The owner cannot be removed — 400, since the request is malformed rather
/// than forbidden: the thread has no meaning without them. A user who is
/// not a member of the thread is a 404.
pub(super) async fn remove_participant(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path((conversation_id, user_id)): Path<(String, String)>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    require_participant(&resources, &conversation_id, &auth, tenant_id).await?;

    let target = Uuid::parse_str(user_id.trim())
        .map_err(|_| AppError::invalid_input("user_id must be a UUID"))?;

    let is_owner = resources
        .common
        .repos
        .chat
        .list_participants(&conversation_id, tenant_id)
        .await?
        .iter()
        .any(|p| p.role == ParticipantRole::Owner && p.user_id == target.to_string());
    if is_owner {
        return Err(AppError::invalid_input(
            "The conversation's owner cannot be removed",
        ));
    }

    let removed = resources
        .common
        .repos
        .chat
        .remove_participant(&conversation_id, tenant_id, &target.to_string())
        .await?;
    if !removed {
        return Err(AppError::not_found("Participant not found"));
    }

    Ok((StatusCode::NO_CONTENT, ()).into_response())
}
