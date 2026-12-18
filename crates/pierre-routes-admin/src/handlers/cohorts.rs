// ABOUTME: Admin cohort handlers — put an account in a cohort with an end date, take it out, list a cohort (carnet#2026)
// ABOUTME: Super-admin only, like the tier override; mounted for pierre-cli's token and the console's session alike

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Cohort membership over the admin API.
//!
//! `POST /admin/users/{user_id}/cohorts/{cohort}`,
//! `DELETE /admin/users/{user_id}/cohorts/{cohort}` and
//! `GET /admin/cohorts/{cohort}`, with the console's `/api/admin/...` twins,
//! and `POST /admin/cohorts/{cohort}/backfill` for `pierre-cli`.
//! `pierre-cli user cohort set|unset|list|backfill` drives the first set.
//!
//! An alpha membership lifts an athlete's reply caps under the fair-use
//! ceiling and decides the founding offer at checkout, and a staff one lifts
//! every cap, so every route here is super-admin only, as the tier override
//! is. The end date is decided by
//! `pierre_services::admin_ops::resolve_until`: a date the admin names, `none`
//! for no end, or the cohort's default from admin configuration when the body
//! names none.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, to_value, Value};
use tracing::info;

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::admin::models::ValidatedAdminToken;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::UserCohort;
use pierre_services::admin_ops::{self, BackfillSegment, CohortBackfill, CohortMember};

use super::api_keys::json_response;
use super::strava_pool::deny_if_not_super_admin;
use super::types::AdminResponse;
use super::user_removal::parse_user_id;
use crate::audit::AuditDetail;
use crate::context::AdminApiContext;

/// Body of `POST /admin/users/{user_id}/cohorts/{cohort}`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct SetCohortRequest {
    /// The last day the membership holds, `YYYY-MM-DD` read in Montreal, or
    /// `none` for no end. Absent takes the cohort's default end date.
    #[serde(default)]
    pub until: Option<String>,
    /// Admin-facing note: why, or which list the account came from.
    #[serde(default)]
    pub note: Option<String>,
}

/// Body of `POST /admin/cohorts/{cohort}/backfill`.
#[derive(Debug, Deserialize)]
pub(crate) struct BackfillCohortRequest {
    /// The last day every new membership holds, `YYYY-MM-DD` read in
    /// Montreal, or `none` for no end. Required: a launch-day backfill names
    /// its end rather than inheriting a default someone may have moved.
    pub until: String,
    /// Selects the accounts last active (`users.last_active`: logins,
    /// authenticated requests, messaging turns and any write on the account
    /// row) at or after the start of this day, `YYYY-MM-DD` read in Montreal.
    pub active_since: String,
    /// When set, keeps only the accounts created before the start of this
    /// day, `YYYY-MM-DD` read in Montreal.
    #[serde(default)]
    pub created_before: Option<String>,
    /// Also selects Pending accounts (signed up, never let in); never a
    /// Suspended one. Needs `created_before`. Absent is `false`, so an older
    /// `pierre-cli` keeps selecting Active accounts only.
    #[serde(default)]
    pub include_pending: bool,
    /// Count what would be written and write nothing.
    #[serde(default)]
    pub dry_run: bool,
}

/// A segment day the request names, as `field` spells it in the body.
fn segment_day(field: &str, text: &str) -> AppResult<CivilDate> {
    text.trim().parse::<CivilDate>().map_err(|e| {
        AppError::invalid_input(format!(
            "{field} '{text}' is not a date: write YYYY-MM-DD ({e})"
        ))
    })
}

/// The sentence the response and the audit trail say of a backfill.
fn backfill_sentence(result: &CohortBackfill) -> String {
    let cohort = result.cohort.label();
    let end = result
        .until
        .map_or_else(|| "with no end".to_owned(), |day| format!("through {day}"));
    let dated = result.created_before.map_or_else(
        || format!("active since {}", result.active_since),
        |before| {
            format!(
                "active since {}, created before {before}",
                result.active_since
            )
        },
    );
    let segment = if result.include_pending {
        format!("{dated}, pending included ({} pending)", result.pending)
    } else {
        dated
    };
    let already = format!(
        "{} of {} already in it",
        result.already_members, result.eligible
    );
    result.granted.map_or_else(
        || {
            format!(
                "Dry run: {} account(s) {segment} would join the {cohort} cohort {end}; {already}",
                result.would_grant
            )
        },
        |granted| {
            format!("Put {granted} account(s) {segment} in the {cohort} cohort {end}; {already}")
        },
    )
}

/// How an end reads in a sentence.
fn end_phrase(member: &CohortMember) -> String {
    member
        .until
        .map_or_else(|| "with no end".to_owned(), |day| format!("through {day}"))
}

/// What the audit trail keeps of a membership: its end and note. The account
/// is named by the row's target, and no account id or address sits in the
/// before and after, so an admin's deletion has none to scrub from them.
fn audit_view(member: &CohortMember) -> Value {
    json!({
        "until": member.until,
        "active": member.active,
        "note": member.note,
    })
}

/// `POST /admin/users/{user_id}/cohorts/{cohort}` — put the account in the
/// cohort, or move the end and note of the membership it holds.
pub(crate) async fn handle_set_user_cohort(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Path((user_id, cohort)): Path<(String, String)>,
    Json(request): Json<SetCohortRequest>,
) -> AppResult<Response> {
    if let Some(denied) = deny_if_not_super_admin(&admin_token) {
        return Ok(denied);
    }
    let user_id = parse_user_id(&user_id)?;
    let cohort = UserCohort::parse_label(&cohort)?;

    let before = match context
        .repos
        .user_cohorts
        .list_for_user(user_id)
        .await?
        .into_iter()
        .find(|grant| grant.cohort == cohort)
    {
        Some(grant) => audit_view(&CohortMember::from_grant(grant, None, Timestamp::now())?),
        None => Value::Null,
    };
    let member = admin_ops::set_cohort(
        &context.repos,
        context.admin_config.as_deref(),
        user_id,
        cohort,
        request.until.as_deref(),
        request.note,
        admin_token.operator_user_id,
    )
    .await?;
    info!(
        target_user_id = %user_id,
        cohort = cohort.label(),
        token_id = %admin_token.token_id,
        "Cohort membership set via the admin API"
    );

    let email = member.email.clone().unwrap_or_else(|| user_id.to_string());
    let message = format!(
        "{email} is in the {} cohort {}",
        cohort.label(),
        end_phrase(&member)
    );
    let after = audit_view(&member);
    let audit = AuditDetail::new(
        "user.cohort.set",
        format!(
            "Put {email} in the {} cohort {}",
            cohort.label(),
            end_phrase(&member)
        ),
    )
    .target(json!({ "user_id": user_id, "cohort": cohort.label() }))
    .change(before, after);
    Ok(audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message,
                data: to_value(&member).ok(),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}

/// `DELETE /admin/users/{user_id}/cohorts/{cohort}` — take the account out of
/// the cohort. Answers 200 either way, saying whether it was in it.
pub(crate) async fn handle_unset_user_cohort(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Path((user_id, cohort)): Path<(String, String)>,
) -> AppResult<Response> {
    if let Some(denied) = deny_if_not_super_admin(&admin_token) {
        return Ok(denied);
    }
    let user_id = parse_user_id(&user_id)?;
    let cohort = UserCohort::parse_label(&cohort)?;

    let removed = admin_ops::unset_cohort(&context.repos, user_id, cohort).await?;
    info!(
        target_user_id = %user_id,
        cohort = cohort.label(),
        removed,
        token_id = %admin_token.token_id,
        "Cohort membership removal processed via the admin API"
    );
    let message = if removed {
        format!("User {user_id} removed from the {} cohort", cohort.label())
    } else {
        format!("User {user_id} was not in the {} cohort", cohort.label())
    };
    let audit = AuditDetail::new(
        "user.cohort.unset",
        format!("Removed user {user_id} from the {} cohort", cohort.label()),
    )
    .target(json!({ "user_id": user_id, "cohort": cohort.label(), "removed": removed }));
    Ok(audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message,
                data: Some(json!({
                    "user_id": user_id,
                    "cohort": cohort.label(),
                    "removed": removed,
                })),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}

/// `GET /admin/cohorts/{cohort}` — every member of the cohort, ended
/// memberships included, earliest grant first, each saying whether it holds
/// now.
pub(crate) async fn handle_list_cohort(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Path(cohort): Path<String>,
) -> AppResult<Response> {
    if let Some(denied) = deny_if_not_super_admin(&admin_token) {
        return Ok(denied);
    }
    let cohort = UserCohort::parse_label(&cohort)?;
    let members = admin_ops::list_cohort(&context.repos, cohort).await?;
    let active = members.iter().filter(|member| member.active).count();
    info!(
        cohort = cohort.label(),
        count = members.len(),
        active,
        token_id = %admin_token.token_id,
        "Cohort listed via the admin API"
    );
    Ok(json_response(
        AdminResponse {
            success: true,
            message: format!(
                "{} member(s) of the {} cohort, {active} active",
                members.len(),
                cohort.label()
            ),
            data: to_value(json!({
                "cohort": cohort.label(),
                "members": members,
                "total": members.len(),
                "active": active,
            }))
            .ok(),
        },
        StatusCode::OK,
    )
    .into_response())
}

/// `POST /admin/cohorts/{cohort}/backfill` — put every Active account last
/// active since a day, and optionally created before another, in the cohort
/// with one end; with `include_pending`, Pending accounts too (a created-before
/// day is then required), never Suspended ones. An account already in the
/// cohort is left as it stands, so a re-run writes nothing; `dry_run` counts
/// and writes nothing.
pub(crate) async fn handle_backfill_cohort(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Path(cohort): Path<String>,
    Json(request): Json<BackfillCohortRequest>,
) -> AppResult<Response> {
    if let Some(denied) = deny_if_not_super_admin(&admin_token) {
        return Ok(denied);
    }
    let cohort = UserCohort::parse_label(&cohort)?;
    let segment = BackfillSegment {
        active_since: segment_day("active_since", &request.active_since)?,
        created_before: request
            .created_before
            .as_deref()
            .map(|text| segment_day("created_before", text))
            .transpose()?,
        include_pending: request.include_pending,
    };
    let result = admin_ops::backfill_cohort(
        &context.repos,
        cohort,
        &request.until,
        segment,
        request.dry_run,
        admin_token.operator_user_id,
    )
    .await?;
    info!(
        cohort = cohort.label(),
        dry_run = result.dry_run,
        include_pending = result.include_pending,
        eligible = result.eligible,
        pending = result.pending,
        would_grant = result.would_grant,
        granted = ?result.granted,
        token_id = %admin_token.token_id,
        "Cohort backfill processed via the admin API"
    );

    let message = backfill_sentence(&result);
    let action = if result.dry_run {
        "user.cohort.backfill.dry_run"
    } else {
        "user.cohort.backfill"
    };
    let audit = AuditDetail::new(action, message.clone()).target(json!({
        "cohort": cohort.label(),
        "until": result.until,
        "active_since": result.active_since,
        "created_before": result.created_before,
        "include_pending": result.include_pending,
        "eligible": result.eligible,
        "pending": result.pending,
        "would_grant": result.would_grant,
        "granted": result.granted,
    }));
    Ok(audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message,
                data: to_value(&result).ok(),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}
