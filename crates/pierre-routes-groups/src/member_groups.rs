// ABOUTME: GET /api/groups/mine — every group the caller is an active member of, with their role and their group's human coach
// ABOUTME: Membership-gated and scoped to the caller's tenant; the read a member's app needs to find its coaches without a room row (carnet#1890)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The caller's own groups
//!
//! Every other `/api/groups/*` route takes a `group_id`, so a client holding
//! none could not ask which groups it belongs to. This read lists them: the
//! active groups in which the caller holds a live membership
//! (`left_at IS NULL`) under their tenant, the caller's role in each, and the
//! group's attached human coach named by id and display name. A removed
//! member, another user's group and a membership under another tenant never
//! appear.
//!
//! Groups are cross-tenant, so the tenant that scopes this read is the
//! membership row's (`coaching_group_members.tenant_id`): a member sees the
//! groups they joined from the tenant they are acting in.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use pierre_core::errors::AppError;
use pierre_middleware::AuthenticatedUser;
use pierre_runtime_context::{require_tenant, GroupsCtx, MiddlewareCtx};
use pierre_services::delegated_connections::person_name;

/// One group the caller is an active member of.
#[derive(Debug, Serialize, Deserialize)]
pub struct MemberGroupBody {
    /// Group ID
    pub id: String,
    /// Group name
    pub name: String,
    /// The caller's role in the group (`member`, `admin` or `owner`)
    pub role: String,
    /// The group's human coach, `None` when none is attached
    pub coach_user_id: Option<String>,
    /// The human coach's display name, else their email; `None` when no coach
    /// is attached or the coach's account no longer exists
    pub coach_display_name: Option<String>,
}

/// Body of `GET /api/groups/mine`.
#[derive(Debug, Serialize, Deserialize)]
pub struct MemberGroupsResponse {
    /// The caller's groups, most recently updated first
    pub groups: Vec<MemberGroupBody>,
}

/// GET `/api/groups/mine` — the groups the caller is an active member of.
///
/// # Errors
///
/// Returns an error when the caller has no tenant, or the groups or a coach's
/// account cannot be read.
pub(crate) async fn handle_mine<C: GroupsCtx + MiddlewareCtx>(
    State(resources): State<Arc<C>>,
    auth: AuthenticatedUser,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    let tenant_id = require_tenant(&resources, &auth).await?;
    let repos = resources.repos();
    let member_groups = repos
        .groups
        .list_member_groups(auth.user_id, tenant_id)
        .await?;

    let mut groups = Vec::with_capacity(member_groups.len());
    for member_group in member_groups {
        let group = member_group.group;
        let coach_display_name = match group.coach_user_id {
            Some(coach_id) => repos
                .users
                .get_global(coach_id)
                .await?
                .as_ref()
                .map(person_name),
            None => None,
        };
        groups.push(MemberGroupBody {
            id: group.id.to_string(),
            name: group.name,
            role: member_group.my_role.as_str().to_owned(),
            coach_user_id: group.coach_user_id.map(|id| id.to_string()),
            coach_display_name,
        });
    }
    Ok((StatusCode::OK, Json(MemberGroupsResponse { groups })).into_response())
}
