// ABOUTME: Admin routes for reading what athletes told the team: written messages, thumbs and reactions
// ABOUTME: A paged list, one item whole with its replies, and its screenshot — read-only, scoped, cross-tenant reads on the trail
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The admin Feedback screen's reads (carnet#2203).
//!
//! The team hears about each piece of feedback on a Slack card that carries a
//! short preview. These routes are where an admin reads it back: whole, with
//! the one reply it is about and never the conversation around that reply.
//! Answering stays in Slack.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use dravr_tronc::dates::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;

use pierre_core::admin::models::ValidatedAdminToken;
use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::{AppError, AppResult};
use pierre_database::repositories::{
    AdminFeedbackCursor, AdminFeedbackDetail, AdminFeedbackFilter, AdminFeedbackItem,
    AdminFeedbackKind, AdminFeedbackPage, AdminFeedbackReply,
};
use pierre_middleware::PeerAddress;

use super::admin_scope::{audit_cross_tenant_read, console_read_scope, CrossTenantRead};
use crate::context::AdminApiContext;

/// The rows one page returns when the request names no limit.
const DEFAULT_PAGE: u32 = 50;

/// The most rows one page returns.
const PAGE_MAX: u32 = 200;

/// The route templates a cross-tenant read of feedback is recorded under.
const LIST_ROUTE: &str = "/api/admin/feedback";
const DETAIL_ROUTE: &str = "/api/admin/feedback/{kind}/{id}";
const IMAGE_ROUTE: &str = "/api/admin/feedback/message/{id}/image";

/// Query parameters for the list.
#[derive(Debug, Deserialize)]
pub struct ListFeedbackQuery {
    /// What the caller asks to read; see [`pierre_core::admin::scope`].
    pub tenant_id: Option<String>,
    /// Only `message`, `up` or `down`; everything when absent.
    pub show: Option<String>,
    /// Only athletes whose name or email contains this text.
    pub athlete: Option<String>,
    /// Resume after this instant: the previous page's `next.before`.
    pub before: Option<Timestamp>,
    /// Resume after this row of that instant: the previous page's
    /// `next.before_id`.
    pub before_id: Option<String>,
    /// Maximum number of rows, clamped to `1..=200`. Defaults to 50.
    pub limit: Option<u32>,
}

/// Query parameters for reading one item.
#[derive(Debug, Deserialize)]
pub struct FeedbackScopeQuery {
    /// What the caller asks to read; see [`pierre_core::admin::scope`].
    pub tenant_id: Option<String>,
}

/// One piece of feedback on the wire.
#[derive(Debug, Serialize)]
pub struct FeedbackRow {
    /// `message` or `rating`.
    pub kind: &'static str,
    /// Row id, unique within its kind.
    pub id: String,
    /// The tenant it was given in.
    pub tenant_id: String,
    /// The athlete who gave it.
    pub user_id: String,
    /// Their display name, when they have one.
    pub athlete_name: Option<String>,
    /// Their email, while the account exists.
    pub athlete_email: Option<String>,
    /// `up` or `down` for a rating.
    pub rating: Option<String>,
    /// What they wrote; cut short in the list, `null` when they wrote nothing.
    pub words: Option<String>,
    /// The agent reply they rated or wrote about; cut short in the list.
    pub reply: Option<String>,
    /// The surface that reply was stored under: a messaging channel's name,
    /// `web` or `mobile` for the app; `null` where the row names none.
    pub channel: Option<String>,
    /// Whether a screenshot came with it.
    pub has_image: bool,
    /// Whether the team has written back since.
    pub replied: bool,
    /// When it was given.
    pub at: Timestamp,
}

impl From<AdminFeedbackItem> for FeedbackRow {
    fn from(item: AdminFeedbackItem) -> Self {
        let written = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
        Self {
            kind: item.kind.as_str(),
            id: item.id,
            tenant_id: item.tenant_id.to_string(),
            user_id: item.user_id.to_string(),
            athlete_name: written(item.athlete_name),
            athlete_email: item.athlete_email,
            rating: item.rating,
            words: written(item.words),
            reply: written(item.reply),
            channel: item.channel,
            has_image: item.has_image,
            replied: item.replied,
            at: item.at,
        }
    }
}

/// Where the next older page resumes.
#[derive(Debug, Serialize)]
pub struct FeedbackNext {
    /// Sent back as `before`.
    pub before: Timestamp,
    /// Sent back as `before_id`.
    pub before_id: String,
}

/// Response for `GET /api/admin/feedback`.
#[derive(Debug, Serialize)]
pub struct FeedbackListResponse {
    /// The tenants the read covered.
    pub scope: AdminScope,
    /// The page, newest first.
    pub items: Vec<FeedbackRow>,
    /// The cursor of the next older page; `null` on the last.
    pub next: Option<FeedbackNext>,
}

/// One message that followed the feedback in the athlete's thread.
#[derive(Debug, Serialize)]
pub struct FeedbackReplyRow {
    /// Row id.
    pub id: String,
    /// `team`, or `athlete` when they wrote again.
    pub author: &'static str,
    /// What was written.
    pub body: String,
    /// When it was sent.
    pub at: Timestamp,
}

impl From<AdminFeedbackReply> for FeedbackReplyRow {
    fn from(reply: AdminFeedbackReply) -> Self {
        Self {
            id: reply.id,
            author: reply.author.as_str(),
            body: reply.body,
            at: reply.at,
        }
    }
}

/// Response for `GET /api/admin/feedback/{kind}/{id}`.
#[derive(Debug, Serialize)]
pub struct FeedbackDetailResponse {
    /// The feedback, uncut.
    #[serde(flatten)]
    pub item: FeedbackRow,
    /// The agent behind the reply it is about.
    pub agent_name: Option<String>,
    /// The conversation that reply is in.
    pub conversation_id: Option<String>,
    /// That reply.
    pub message_id: Option<String>,
    /// The web route a message was written from.
    pub screen: Option<String>,
    /// The client's build when a message was sent.
    pub app_version: Option<String>,
    /// The client's language when a message was sent.
    pub locale: Option<String>,
    /// What followed, oldest first.
    pub replies: Vec<FeedbackReplyRow>,
}

impl From<AdminFeedbackDetail> for FeedbackDetailResponse {
    fn from(detail: AdminFeedbackDetail) -> Self {
        let (conversation_id, message_id) = detail
            .about
            .map(|about| (about.conversation_id, about.message_id))
            .unzip();
        Self {
            item: detail.item.into(),
            agent_name: detail.agent_name,
            conversation_id,
            message_id,
            screen: detail.screen,
            app_version: detail.app_version,
            locale: detail.locale,
            replies: detail.replies.into_iter().map(Into::into).collect(),
        }
    }
}

/// The filter `show` names.
fn parse_show(raw: Option<&str>) -> AppResult<Option<AdminFeedbackFilter>> {
    raw.map(str::trim)
        .filter(|show| !show.is_empty())
        .map(|show| {
            AdminFeedbackFilter::parse(show).ok_or_else(|| {
                AppError::invalid_input(format!("show must be message, up or down, not {show:?}"))
            })
        })
        .transpose()
}

/// `GET /api/admin/feedback` — both kinds of feedback, newest first.
///
/// # Errors
/// What the scope rule refuses, an invalid-input error for an unknown `show`
/// or a cursor missing one of its halves, and a database error.
pub async fn handle_list_feedback(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    peer: PeerAddress,
    headers: HeaderMap,
    Query(params): Query<ListFeedbackQuery>,
) -> AppResult<impl IntoResponse> {
    let scope = console_read_scope(&admin_token, params.tenant_id.as_deref())?;
    let after = match (params.before, params.before_id.as_deref()) {
        (Some(at), Some(id)) => Some(AdminFeedbackCursor { at, id }),
        (None, None) => None,
        _ => {
            return Err(AppError::invalid_input(
                "before and before_id go together: send both, as the previous page gave them",
            ))
        }
    };
    let limit = params.limit.unwrap_or(DEFAULT_PAGE).clamp(1, PAGE_MAX);
    // One row past the page says whether an older page exists.
    let mut items = context
        .repos
        .admin_feedback
        .list_admin_feedback(&AdminFeedbackPage {
            scope,
            filter: parse_show(params.show.as_deref())?,
            athlete: params.athlete.as_deref(),
            after,
            limit: limit + 1,
        })
        .await?;
    let more = items.len() > limit as usize;
    items.truncate(limit as usize);
    let next = items.last().filter(|_| more).map(|last| FeedbackNext {
        before: last.at,
        before_id: last.id.clone(),
    });

    audit_cross_tenant_read(
        CrossTenantRead::AthleteFeedback,
        &context,
        &admin_token,
        (peer, &headers),
        LIST_ROUTE,
        scope,
        json!({ "scope": scope, "total": items.len() }),
    )
    .await;

    Ok((
        StatusCode::OK,
        Json(FeedbackListResponse {
            scope,
            items: items.into_iter().map(Into::into).collect(),
            next,
        }),
    ))
}

/// Read one piece of feedback in the caller's scope and put the read on the
/// trail under `route`, against the tenant the feedback was given in.
async fn read_one(
    context: &AdminApiContext,
    admin_token: &ValidatedAdminToken,
    (peer, headers): (PeerAddress, &HeaderMap),
    route: &str,
    params: &FeedbackScopeQuery,
    (kind, id): (AdminFeedbackKind, &str),
) -> AppResult<AdminFeedbackDetail> {
    let scope = console_read_scope(admin_token, params.tenant_id.as_deref())?;
    let detail = context
        .repos
        .admin_feedback
        .get_admin_feedback(scope, kind, id)
        .await?
        .ok_or_else(|| AppError::not_found("This feedback no longer exists"))?;
    let read = AdminScope::Tenant {
        tenant_id: detail.item.tenant_id,
    };
    audit_cross_tenant_read(
        CrossTenantRead::AthleteFeedback,
        context,
        admin_token,
        (peer, headers),
        route,
        read,
        json!({ "scope": read, "kind": kind.as_str(), "id": id }),
    )
    .await;
    Ok(detail)
}

/// `GET /api/admin/feedback/{kind}/{id}` — one piece of feedback whole.
///
/// # Errors
/// What the scope rule refuses, not-found for an unknown kind or an item that
/// is gone or outside the scope, and a database error.
pub async fn handle_get_feedback(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    peer: PeerAddress,
    headers: HeaderMap,
    Path((kind, id)): Path<(String, String)>,
    Query(params): Query<FeedbackScopeQuery>,
) -> AppResult<impl IntoResponse> {
    let kind = AdminFeedbackKind::parse(&kind)
        .ok_or_else(|| AppError::not_found("This feedback no longer exists"))?;
    let detail = read_one(
        &context,
        &admin_token,
        (peer, &headers),
        DETAIL_ROUTE,
        &params,
        (kind, &id),
    )
    .await?;
    Ok((StatusCode::OK, Json(FeedbackDetailResponse::from(detail))))
}

/// `GET /api/admin/feedback/message/{id}/image` — the screenshot a written
/// message carries.
///
/// # Errors
/// As [`handle_get_feedback`]; not-found when the message carries none or the
/// store no longer holds it, and unavailable when no store is wired here.
pub async fn handle_get_feedback_image(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    peer: PeerAddress,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(params): Query<FeedbackScopeQuery>,
) -> AppResult<Response> {
    let gone = || AppError::not_found("Screenshot not found");
    let detail = read_one(
        &context,
        &admin_token,
        (peer, &headers),
        IMAGE_ROUTE,
        &params,
        (AdminFeedbackKind::Message, &id),
    )
    .await?;
    let image = detail.image.ok_or_else(gone)?;
    let bytes = context
        .originals
        .as_ref()
        .ok_or_else(|| AppError::resource_unavailable("No file store is wired to this server"))?
        .get_named_file(&detail.item.tenant_id, detail.item.user_id, &image.sha256)
        .await?
        .ok_or_else(gone)?;
    Ok((
        [
            (header::CONTENT_TYPE, image.media_type),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        bytes,
    )
        .into_response())
}
