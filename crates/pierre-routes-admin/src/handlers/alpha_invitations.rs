// ABOUTME: Admin handler for alpha invitations — the email-bound invite whose redemption puts the account in the alpha cohort (carnet#2026)
// ABOUTME: Super-admin only, like the cohort routes; an address with an account is pointed at the direct cohort grant instead

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The console's alpha invitations.
//!
//! `POST /api/admin/alpha-invitations`, mounted for the console session.
//!
//! An alpha invitation is the single-use mailed link of every invitation,
//! locked to the address, whose redemption also puts the new account in the
//! alpha cohort through the cohort's default end date in admin configuration
//! (`cohort.alpha.default_until`), granted by the inviter. A membership lifts
//! the athlete's reply caps under the fair-use ceiling, so the route is
//! super-admin only, as the cohort routes are.
//!
//! Only an address with no account is invited. For one that already has an
//! account the answer says so and names it, with whether it is in the cohort
//! now, so the console offers the direct grant
//! (`POST /admin/users/{id}/cohorts/alpha`) instead of a link that could never
//! be redeemed. Sending again replaces the earlier link, which is how an admin
//! re-sends an expired one; revoking and listing are the invitations' own.

use std::sync::Arc;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::info;

use dravr_tronc::dates::civil_clock::UTC_MINUTE;
use dravr_tronc::dates::Timestamp;
use pierre_core::admin::models::ValidatedAdminToken;
use pierre_core::errors::AppResult;
use pierre_core::models::{normalize_email, InvitationKind, UserCohort};
use pierre_middleware::redaction::mask_email;
use pierre_services::invitation::INVITATIONS_PER_ADDRESS_PER_HOUR;

use super::api_keys::json_response;
use super::invitations::{issue_and_deliver, Carrier, InviteReport};
use super::strava_pool::deny_if_not_super_admin;
use super::types::AdminResponse;
use super::user_removal::refusal;
use crate::audit::AuditDetail;
use crate::context::AdminApiContext;

/// Body of `POST /api/admin/alpha-invitations`.
#[derive(Debug, Deserialize)]
pub(crate) struct AlphaInviteRequest {
    /// The tester's address; normalized server-side.
    pub email: String,
    /// Answer the invitation's link instead of mailing it, for admin-driven
    /// testing on an environment whose test addresses have no mailbox, as the
    /// coach-seat invitation's `return_link` does.
    #[serde(default)]
    pub return_link: bool,
}

/// `POST /api/admin/alpha-invitations` — invite an alpha tester, or say that
/// the address already has an account.
pub(crate) async fn handle_issue_alpha_invitation(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Json(request): Json<AlphaInviteRequest>,
) -> AppResult<Response> {
    if let Some(denied) = deny_if_not_super_admin(&admin_token) {
        return Ok(denied);
    }
    let ctx = context.as_ref();
    let email = normalize_email(&request.email);

    if let Some(existing) = account_exists(ctx, &email).await? {
        return Ok(existing);
    }

    let carrier = if request.return_link {
        let Some(frontend_url) = ctx.frontend_url.as_deref() else {
            return Ok(refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "This server has no frontend URL to build an invitation link on".to_owned(),
                None,
            ));
        };
        Carrier::Admin { frontend_url }
    } else {
        let Some(notifier) = ctx.approval_notifier.as_ref() else {
            return Ok(refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "No invitation sent: this server has no mailer wired".to_owned(),
                None,
            ));
        };
        Carrier::Notifier(notifier.as_ref())
    };

    let report =
        issue_and_deliver(ctx, carrier, &email, &admin_token, InvitationKind::Alpha).await?;
    info!(
        recipient = %mask_email(&email),
        invited = report.invited(),
        token_id = %admin_token.token_id,
        "Alpha invitation requested"
    );

    match &report {
        InviteReport::Sent { expires_at } | InviteReport::Link { expires_at, .. } => {
            Ok(invited(&email, *expires_at, report.invite_url()))
        }
        // The address registered between the lookup above and the issue.
        InviteReport::AccountExists => {
            Ok(account_exists(ctx, &email).await?.unwrap_or_else(|| {
                refusal(
                    StatusCode::CONFLICT,
                    "This address already has an account".to_owned(),
                    None,
                )
            }))
        }
        InviteReport::BudgetSpent => Ok(refusal(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "No invitation sent: {INVITATIONS_PER_ADDRESS_PER_HOUR} already went to this \
                 address in the last hour"
            ),
            None,
        )),
        InviteReport::NoNotifier => Ok(refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "No invitation sent: this server has no mailer wired".to_owned(),
            None,
        )),
        InviteReport::NotDelivered => Ok(refusal(
            StatusCode::BAD_GATEWAY,
            "No invitation sent: its email could not be delivered, so the link was withdrawn"
                .to_owned(),
            None,
        )),
        InviteReport::NotAsked => Ok(refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            "No invitation was issued".to_owned(),
            None,
        )),
    }
}

/// The answer for an invitation that went out, mailed or handed back as
/// `invite_url`, with its audit row.
fn invited(email: &str, expires_at: Timestamp, invite_url: Option<&str>) -> Response {
    let mut data = json!({
        "outcome": "invited",
        "email": email,
        "expires_at": expires_at.to_rfc3339(),
    });
    if let (Some(url), Some(fields)) = (invite_url, data.as_object_mut()) {
        fields.insert("invite_url".to_owned(), Value::String(url.to_owned()));
    }
    let message = if invite_url.is_some() {
        format!(
            "Alpha invitation link issued, not mailed: it works once, until {}",
            expires_at.format_with(&UTC_MINUTE)
        )
    } else {
        format!(
            "Alpha invitation sent to {email}: its link works once, until {}",
            expires_at.format_with(&UTC_MINUTE)
        )
    };
    // The address is in the body, which the audit recorder never reads.
    let audit = AuditDetail::new(
        "alpha_invitation.issue",
        format!("Invited {email} into the alpha cohort"),
    )
    .target(json!({ "email": email }));
    audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message,
                data: Some(data),
            },
            StatusCode::OK,
        )
        .into_response(),
    )
}

/// The answer for an address that already has an account, naming it and
/// whether it is in the alpha cohort now, so the console offers the direct
/// grant; `None` when the address has no account.
///
/// # Errors
///
/// Returns the repository's error when a lookup fails.
async fn account_exists(ctx: &AdminApiContext, email: &str) -> AppResult<Option<Response>> {
    let Some(user) = ctx.repos.users.get_by_email(email).await? else {
        return Ok(None);
    };
    let in_alpha = ctx
        .repos
        .user_cohorts
        .get_active(user.id, UserCohort::Alpha, Timestamp::now())
        .await?
        .is_some();
    info!(
        recipient = %mask_email(email),
        in_alpha,
        "Alpha invitation not issued: the address already has an account"
    );
    let message = if in_alpha {
        "This address already has an account, and it is already in the alpha cohort".to_owned()
    } else {
        "This address already has an account: put it in the alpha cohort directly instead"
            .to_owned()
    };
    Ok(Some(
        json_response(
            AdminResponse {
                success: true,
                message,
                data: Some(json!({
                    "outcome": "account_exists",
                    "email": user.email,
                    "user_id": user.id.to_string(),
                    "display_name": user.display_name,
                    "in_alpha": in_alpha,
                })),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}
