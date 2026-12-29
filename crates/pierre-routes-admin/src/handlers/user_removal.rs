// ABOUTME: Admin routes that remove a user completely, disconnect one provider, or reset a user's onboarding or account
// ABOUTME: All go through the provider-disconnect chokepoint, so every grant they drop is revoked at the provider

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Admin removal over the admin API.
//!
//! `DELETE /admin/users/{user_id}` used to delete the row and lean on the
//! cascade: the token rows went, the grant at Strava did not, so the athlete
//! kept a seat on Strava's side after losing it on ours. Both routes here hand
//! the work to [`pierre_services::user_removal`], which reaches the same
//! disconnect chokepoint the athlete's own disconnect uses.
//!
//! Emails appear in response bodies (the admin asked about that account)
//! and never in logs, which carry the user id.
//!
//! Both routes reach every tenant that holds the user, so a token scoped to
//! one tenant acts only on a user who is held entirely within it, and a
//! token bound to no tenant without the super-admin flag acts on no user:
//! it reaches no tenant ([`ValidatedAdminToken::reach`], the scope rule's
//! one reading, carnet#1589). A suspension, an approval and a password
//! reset change the account in every tenant too, and take the same rule.
//! Over this API an admin account is removed, disconnected, suspended,
//! approved (by id, or through the pre-approval of its address) or handed a
//! password reset only by an admin's console session or a super-admin
//! token, so a `ManageUsers` token can neither take out the admins above it
//! nor become one, and the last active admin is removed by no one. That rank
//! rule is the service layer's ([`AccountCaller::acting_on`]): the service
//! writes take nothing else, so no handler reaches a write without it.
//!
//! Every write on one account reads it through [`account_in_reach`], in one
//! order: an account outside the caller's tenant answers 404 as a missing
//! one does, before the rank rule, so a bound token never learns that an
//! account outside its tenant is an admin; then the rank (403); then an
//! account held in the caller's tenant and in another too (403). Issuing and
//! revoking an account's API key take a bound token through the same read
//! (`handlers::api_keys`).

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde_json::{json, to_value, Value};
use tracing::{error, info, warn};
use uuid::Uuid;

use pierre_core::admin::models::ValidatedAdminToken;
use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::User;
use pierre_database::repositories::subject_hash;
use pierre_database::repositories::OnboardingResetScope;
use pierre_services::account_reset::{self, AccountResetOutcome, OwnedGroups};
use pierre_services::admin_ops::{self, AccountCaller, ActingOn, AdminStandingLost};
use pierre_services::onboarding_reset::{self, OnboardingResetOutcome};
use pierre_services::product_update_contacts::sync_contact_through;
use pierre_services::user_removal::{
    self, ExternalIdentities, HeldProvider, Interruption, ProviderDisconnection, UserRemoval,
};

use super::api_keys::json_response;
use super::strava_pool::deny_if_not_super_admin;
use super::types::{AdminResponse, DeleteUserRequest, ResetAccountRequest, ResetOnboardingRequest};
use super::users::deny_without_manage_users;
use crate::audit::AuditDetail;
use crate::context::AdminApiContext;

/// What a delete answers when the database refused it over a reference the
/// blocker read did not see (one written between that read and the delete).
const RESIDUAL_REFERENCE: &str =
    "User is still referenced by a row that does not cascade; reassign it and retry";

/// A refusal in the neighbouring handlers' response shape.
pub(super) fn refusal(status: StatusCode, message: String, data: Option<Value>) -> Response {
    json_response(
        AdminResponse {
            success: false,
            message,
            data,
        },
        status,
    )
    .into_response()
}

/// The answer to a removal that failed part-way: the failing step's status,
/// and a message and body naming what was done, so an admin never reads a
/// partial removal as "nothing happened".
fn interrupted(user_id: Uuid, interruption: &Interruption) -> Response {
    interrupted_as(user_id, interruption, Interruption::describe)
}

/// [`interrupted`], with the operation's own account of what it left alone:
/// `describe` renders the interruption given the failure as the caller may
/// show it.
fn interrupted_as(
    user_id: Uuid,
    interruption: &Interruption,
    describe: impl FnOnce(&Interruption, &str) -> String,
) -> Response {
    let error = &interruption.error;
    warn!(
        user_id = %user_id,
        disconnected = interruption.disconnected.len(),
        failed_provider = interruption.failed.as_ref().map(|f| f.provider.as_str()),
        error = %error.internal_details(),
        "Admin removal interrupted"
    );
    let cause = if error.code == ErrorCode::ResourceLocked {
        RESIDUAL_REFERENCE.to_owned()
    } else {
        error.sanitized_message()
    };
    let status =
        StatusCode::from_u16(error.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    refusal(
        status,
        describe(interruption, &cause),
        to_value(json!({
            "disconnected": interruption.disconnected,
            "failed": interruption.failed,
            "account_removed": false,
        }))
        .ok(),
    )
}

/// The account `user_id` names, taken by `caller`, and the providers it
/// holds: the read every write on one account makes, in one order.
///
/// 1. A malformed id answers 400.
/// 2. What the caller reaches ([`ValidatedAdminToken::reach`]): a token
///    bound to no tenant without the super-admin flag reaches none, 403.
/// 3. The account, found where the caller's reads find it
///    (`admin_ops::find_user_in_admin_scope`): one outside the tenant a
///    bound token reaches answers 404 like a missing one.
/// 4. The rank rule ([`AccountCaller::acting_on`]): an admin account takes a
///    console session or a super-admin token, 403.
/// 5. The write reaches every tenant the account is a member of or holds a
///    provider in, so a bound token acts only when every one of them is its
///    own ([`AdminScope::holds_entirely`]), 403. Every membership row counts,
///    an inactive or ownerless tenant's too: a delete clears the account's
///    rows there as well.
///
/// # Errors
///
/// What each step refuses, and a database error when the account or its
/// tenants cannot be read.
pub(super) async fn account_in_reach<'c>(
    ctx: &AdminApiContext,
    admin_token: &ValidatedAdminToken,
    caller: &'c AccountCaller,
    user_id: &str,
) -> AppResult<(ActingOn<'c>, Vec<HeldProvider>)> {
    let user_uuid = parse_user_id(user_id)?;
    let scope = admin_token.reach()?;
    let account = admin_ops::find_user_in_admin_scope(&ctx.repos, scope.tenant_filter(), user_uuid)
        .await
        .inspect_err(|_| warn!("User not found in admin scope: {user_id}"))?;
    let acting = caller.acting_on(account)?;
    let held = user_removal::held_providers(&ctx.repos, user_uuid).await?;
    let memberships = ctx
        .repos
        .tenants
        .list_membership_tenant_ids(user_uuid)
        .await?;
    let tenants = memberships
        .into_iter()
        .chain(held.iter().map(|provider| provider.tenant_id));
    if let AdminScope::Tenant { tenant_id } = scope {
        if !scope.holds_entirely(tenants) {
            return Err(AppError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "Token is scoped to tenant {tenant_id}; the user belongs to or holds a provider in a tenant outside it"
                ),
            ));
        }
    }
    Ok((acting, held))
}

/// Parse a user id from a route path, 400 when it is not one.
pub(super) fn parse_user_id(user_id: &str) -> AppResult<Uuid> {
    Uuid::parse_str(user_id).map_err(|e| {
        warn!(error = %e, "Invalid user ID format");
        AppError::invalid_input(format!("Invalid user ID format: {e}"))
    })
}

/// The refusal a disconnect or delete takes when the composition root wired
/// no chokepoint: acting without it would leave the grant authorized upstream.
fn disconnect_unavailable() -> AppError {
    AppError::resource_unavailable("Provider disconnect is not wired on this server")
}

/// Parse the path id and read the user, 404 when there is none.
pub(super) async fn load_user(ctx: &AdminApiContext, user_id: &str) -> AppResult<(Uuid, User)> {
    let user_uuid = parse_user_id(user_id)?;
    let user = ctx
        .repos
        .users
        .get_global(user_uuid)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to fetch user from database");
            AppError::internal(format!("Failed to fetch user: {e}"))
        })?
        .ok_or_else(|| {
            warn!("User not found: {user_id}");
            AppError::not_found("User not found")
        })?;
    Ok((user_uuid, user))
}

/// `DELETE /admin/users/{user_id}/providers/{provider}` — disconnect one
/// provider for a user.
///
/// Runs the athlete's own disconnect on their behalf in every tenant that
/// holds the provider: the grant is revoked at the provider and the token and
/// connection rows go, freeing the seat on both sides. Each tenant's entry
/// says whether the provider confirmed the revocation. 404 for an unknown user
/// and for a provider the user holds no connection to; 400, changing nothing,
/// for a provider this build cannot disconnect. A disconnect that fails is
/// answered with the failing step's status and names what was already
/// disconnected, the failed tenant's possibly revoked grant included.
///
/// # Errors
///
/// Returns an invalid-input error for a malformed id, a not-found error for an
/// unknown user or one outside a bound token's tenant, a permission error
/// for a token that reaches no tenant, for a token below super-admin and an
/// admin account, or for a bound token and a user held outside its tenant
/// too, a resource-unavailable error when no chokepoint is
/// wired, and a database error when the held providers cannot be read; nothing
/// was changed then.
pub async fn handle_disconnect_user_provider(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Path((user_id, provider)): Path<(String, String)>,
) -> AppResult<Response> {
    if let Some(denied) = deny_without_manage_users(&admin_token) {
        return Ok(denied.into_response());
    }

    let ctx = context.as_ref();
    let caller = AccountCaller::of_token(&admin_token);
    let (acting, held) = account_in_reach(ctx, &admin_token, &caller, &user_id).await?;
    let user_uuid = acting.id();
    let user = acting.account();
    let disconnector = ctx
        .provider_disconnector
        .as_deref()
        .ok_or_else(disconnect_unavailable)?;

    let targets = user_removal::providers_named(held, &provider);

    let disconnected = match user_removal::disconnect_user_provider(disconnector, &acting, targets)
        .await
    {
        ProviderDisconnection::Disconnected(disconnected) => disconnected,
        ProviderDisconnection::NotRevocable(held) => {
            return Ok(refusal(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "This server cannot disconnect {provider}; nothing was revoked or removed. Deleting the user clears its rows."
                    ),
                    to_value(json!({ "not_revocable": held })).ok(),
                ));
        }
        ProviderDisconnection::Interrupted(interruption) => {
            return Ok(interrupted(user_uuid, &interruption));
        }
    };

    if disconnected.is_empty() {
        return Ok(refusal(
            StatusCode::NOT_FOUND,
            format!("User has no {provider} connection to disconnect"),
            None,
        ));
    }

    info!(
        user_id = %user_uuid,
        provider = %provider,
        tenants = disconnected.len(),
        token_id = %admin_token.token_id,
        "Admin disconnected a provider for a user"
    );

    Ok(json_response(
        AdminResponse {
            success: true,
            message: format!("Disconnected {provider} for {}", user.email),
            data: to_value(json!({
                "user_id": user_uuid.to_string(),
                "email": user.email,
                "disconnected": disconnected,
            }))
            .ok(),
        },
        StatusCode::OK,
    )
    .into_response())
}

/// `DELETE /admin/users/{user_id}` — remove a user completely.
///
/// Refuses with 409, naming each row, while the user owns or coaches a group,
/// created an invite, holds admin or audit attribution, is the only owner
/// of a tenant others belong to, authored an agent others rely on, or holds a
/// subscription the billing provider may still charge; nothing is touched
/// then. Otherwise every provider's grant is withdrawn upstream before one
/// transaction deletes every provider's data and the account with its
/// memberships and every row no foreign key cascades to, tombstones its
/// provider accounts and email, and appends a chained deletion receipt (the
/// answer's `ledger`). A reference that appears between that check and the
/// delete is a 409 too, not a 500, and like any failure after a grant was
/// withdrawn it names what was already done.
///
/// # Errors
///
/// Returns an invalid-input error for a malformed id, a not-found error for an
/// unknown user or one outside a bound token's tenant, a permission error
/// for a token that reaches no tenant, for a token below super-admin and an
/// admin account, or for a bound token and a user held outside its tenant
/// too, a resource-unavailable error when the user holds
/// providers and no chokepoint is wired, and a database error from the reads
/// that precede any change. A disconnect or account delete that fails is
/// answered with the failing step's status, naming what was already done,
/// never returned as an error.
pub async fn handle_delete_user(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Path(user_id): Path<String>,
    Json(request): Json<DeleteUserRequest>,
) -> AppResult<Response> {
    if let Some(denied) = deny_without_manage_users(&admin_token) {
        return Ok(denied.into_response());
    }

    let ctx = context.as_ref();
    let caller = AccountCaller::of_token(&admin_token);
    let (acting, _) = account_in_reach(ctx, &admin_token, &caller, &user_id).await?;
    let user_uuid = acting.id();
    let user = acting.account();
    let reason = request.reason.as_deref().unwrap_or("No reason provided");

    let outcome = user_removal::remove_user(
        &ctx.repos,
        ctx.provider_disconnector.as_deref(),
        &ExternalIdentities {
            firebase: ctx.firebase_identity.as_deref(),
            apple: ctx.apple_identity.as_deref(),
        },
        ctx.product_update_contacts.as_deref(),
        ctx.cache.as_deref(),
        &acting,
    )
    .await?;

    let report = match outcome {
        UserRemoval::Blocked(blockers) => {
            info!(
                user_id = %user_uuid,
                blockers = blockers.len(),
                token_id = %admin_token.token_id,
                "User delete refused: references must be reassigned first"
            );
            return Ok(refusal(
                StatusCode::CONFLICT,
                user_removal::blockers_message(&blockers),
                to_value(json!({ "blockers": blockers })).ok(),
            ));
        }
        UserRemoval::Interrupted(interruption) => {
            return Ok(interrupted(user_uuid, &interruption));
        }
        UserRemoval::Removed(report) => report,
    };

    info!(
        user_id = %user_uuid,
        token_id = %admin_token.token_id,
        reason = %reason,
        "User deleted by admin"
    );
    // A deleted admin's device logins are revoked with it; the row names no
    // account, as the deletion's own row below.
    caller
        .record_withdrawn(
            &ctx.repos,
            &report.admin_credentials,
            AdminStandingLost::Deleted,
            None,
        )
        .await;

    // The trail keeps that an account was deleted, which receipt proves it and
    // the subject hash the tombstones carry, never which account: no id, no
    // email, and not the admin's free-text reason, which can name the
    // person (the deletion policy).
    let audit = AuditDetail::new(
        "user.delete",
        format!(
            "Deleted an account (receipt #{})",
            report.ledger.receipt_seq
        ),
    )
    .target(json!({
        "receipt_id": report.ledger.receipt_id,
        "receipt_seq": report.ledger.receipt_seq,
        "subject_hash": subject_hash(user_uuid),
        "providers_disconnected": report.disconnected.len(),
    }))
    .omit_route_params();

    Ok(audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message: "User deleted successfully".to_owned(),
                data: to_value(json!({
                    "deleted_user": {
                        "id": user_uuid.to_string(),
                        "email": user.email,
                    },
                    "disconnected": report.disconnected,
                    "not_revocable": report.not_revocable,
                    "memberships_removed": report.memberships_removed,
                    "rows_removed": report.rows_removed,
                    "firebase_identity": report.firebase_identity,
                    "ledger": report.ledger,
                    "reason": reason,
                }))
                .ok(),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}

/// `POST /admin/users/{user_id}/onboarding/reset` — send a user back through
/// onboarding.
///
/// Disconnects every provider but `TrainingPeaks` through the chokepoint
/// (revoked at the provider), then clears the user's onboarding step records,
/// the facts onboarding captured, the profile document and any guided walk
/// left open; `with_memory` widens that to every fact, agent note and in-app
/// conversation of the user's own. Groups, memberships, invites, room threads,
/// `manages_roster` and the tier are left as they are. A kept `TrainingPeaks`
/// connection is named, since it keeps the wizard's provider steps hidden. A
/// reset that fails part-way is answered with the failing step's status and
/// names what was already disconnected.
///
/// # Errors
///
/// Returns an invalid-input error for a malformed id, a not-found error for an
/// unknown user or one outside a bound token's tenant, a permission error
/// for a token that reaches no tenant, for a token below super-admin and an
/// admin account, or for a bound token and a user held outside its tenant
/// too, a resource-unavailable error when the user holds a
/// provider to disconnect and no chokepoint is wired, and a database error
/// from the reads that precede any change.
pub async fn handle_reset_user_onboarding(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Path(user_id): Path<String>,
    Json(request): Json<ResetOnboardingRequest>,
) -> AppResult<Response> {
    if let Some(denied) = deny_without_manage_users(&admin_token) {
        return Ok(denied.into_response());
    }

    let ctx = context.as_ref();
    let caller = AccountCaller::of_token(&admin_token);
    let (acting, _) = account_in_reach(ctx, &admin_token, &caller, &user_id).await?;
    let user_uuid = acting.id();
    let user = acting.account();
    let reason = request.reason.as_deref().unwrap_or("No reason provided");
    let scope = if request.with_memory {
        OnboardingResetScope::WithMemory
    } else {
        OnboardingResetScope::OnboardingOnly
    };

    let report = match onboarding_reset::reset_onboarding(
        &ctx.repos,
        ctx.provider_disconnector.as_deref(),
        &acting,
        scope,
    )
    .await?
    {
        OnboardingResetOutcome::Reset(report) => report,
        OnboardingResetOutcome::Interrupted(interruption) => {
            return Ok(interrupted_as(
                user_uuid,
                &interruption,
                onboarding_reset::describe_interruption,
            ));
        }
    };

    info!(
        user_id = %user_uuid,
        token_id = %admin_token.token_id,
        reason = %reason,
        with_memory = request.with_memory,
        "Onboarding reset by admin"
    );

    Ok(json_response(
        AdminResponse {
            success: true,
            message: format!("Onboarding reset for {}", user.email),
            data: to_value(json!({
                "user_id": user_uuid.to_string(),
                "email": user.email,
                "with_memory": request.with_memory,
                "disconnected": report.disconnected,
                "kept_for_groups": report.kept_for_groups,
                "not_revocable": report.not_revocable,
                "still_connected": report.still_connected(),
                "rows_changed": report.rows_changed,
                "reason": reason,
            }))
            .ok(),
        },
        StatusCode::OK,
    )
    .into_response())
}

/// `POST /admin/users/{user_id}/reset` — start a whole account over.
///
/// Super-admin only (403 otherwise, before the user is read). Refuses with
/// 409, naming each, while the account owns or coaches an active group,
/// created an invite to one, or authored an agent other users rely on;
/// nothing is touched then. With `delete_owned_groups`, the active groups the
/// account owns do not refuse: each is archived first through the owner's own
/// delete (members released, invites deactivated, room history kept), and a
/// group it only coaches still refuses. Otherwise every held provider — coaching
/// platforms included — is disconnected through the chokepoint (revoked at
/// the provider), its imported history and uploaded files are erased, and
/// one transaction wipes every row the account owns. The account row, its sign-in,
/// role, tier, tenant memberships and admin overrides stay; no tombstone,
/// no deletion receipt and no Firebase deletion is written. A provider this
/// build cannot revoke is kept and named. A reset that fails part-way is
/// answered with the failing step's status and names what was already
/// disconnected.
///
/// # Errors
///
/// Returns an invalid-input error for a malformed id, a not-found error for an
/// unknown user, a resource-unavailable error when no archive eraser is
/// wired, the account holds a provider and no chokepoint is wired, or
/// `delete_owned_groups` is asked and no group service is wired, and a
/// database error from the reads that precede any change.
pub async fn handle_reset_user(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Path(user_id): Path<String>,
    Json(request): Json<ResetAccountRequest>,
) -> AppResult<Response> {
    if let Some(denied) = deny_if_not_super_admin(&admin_token) {
        return Ok(denied);
    }

    let ctx = context.as_ref();
    let (user_uuid, user) = load_user(ctx, &user_id).await?;
    let reason = request.reason.as_deref().unwrap_or("No reason provided");
    let owned_groups = if request.delete_owned_groups {
        let Some(groups) = ctx.group_service.as_deref() else {
            return Err(AppError::resource_unavailable(
                "Group archiving is not wired on this server; the reset cannot delete the groups the user owns",
            ));
        };
        OwnedGroups::Archive(groups)
    } else {
        OwnedGroups::Refuse
    };

    let report = match account_reset::reset_account(
        &ctx.repos,
        ctx.provider_disconnector.as_deref(),
        ctx.archive_eraser.as_deref(),
        ctx.cache.as_deref(),
        user_uuid,
        owned_groups,
    )
    .await?
    {
        AccountResetOutcome::Blocked(refused) => {
            info!(
                user_id = %user_uuid,
                blockers = refused.blockers.len(),
                disconnected = refused.disconnected.len(),
                token_id = %admin_token.token_id,
                "Account reset refused: references must be reassigned first"
            );
            return Ok(refusal(
                StatusCode::CONFLICT,
                account_reset::blockers_message(&refused),
                to_value(json!({
                    "blockers": refused.blockers,
                    "disconnected": refused.disconnected,
                    "archive_erased": refused.archive_erased,
                    "groups_archived": refused.groups_archived,
                }))
                .ok(),
            ));
        }
        AccountResetOutcome::Interrupted(interrupted) => {
            return Ok(interrupted_as(
                user_uuid,
                &interrupted.interruption,
                |_, cause| account_reset::describe_interruption(&interrupted, cause),
            ));
        }
        AccountResetOutcome::Reset(report) => report,
    };
    // The reset wiped the What's New choice: the Resend contact follows it
    // to unsubscribed (carnet#2017), best effort.
    sync_contact_through(
        ctx.product_update_contacts.as_deref(),
        &ctx.repos,
        user_uuid,
    )
    .await;

    info!(
        user_id = %user_uuid,
        token_id = %admin_token.token_id,
        reason = %reason,
        "Account reset by admin"
    );

    // The account stays, so the trail names it by id (the route parameter);
    // the admin's free-text reason stays out of it, as for a delete.
    let audit = AuditDetail::new(
        "user.reset",
        format!(
            "Reset an account: {} groups archived, {} providers disconnected, {} tables wiped",
            report.groups_archived.len(),
            report.disconnected.len(),
            report.rows_changed.len()
        ),
    )
    .target(json!({
        "user_id": user_uuid.to_string(),
        "groups_archived": report
            .groups_archived
            .iter()
            .map(|group| group.group_id.as_str())
            .collect::<Vec<_>>(),
        "providers_disconnected": report.disconnected.len(),
        "providers_kept": report.not_revocable.len(),
        "rows_changed": report.rows_changed,
    }));

    Ok(audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message: format!("Account reset for {}", user.email),
                data: to_value(json!({
                    "user_id": user_uuid.to_string(),
                    "email": user.email,
                    "groups_archived": report.groups_archived,
                    "disconnected": report.disconnected,
                    "not_revocable": report.not_revocable,
                    "still_connected": !report.not_revocable.is_empty(),
                    "rows_changed": report.rows_changed,
                    "archive_erased": report.archive_erased,
                    "cache_entries_removed": report.cache_entries_removed,
                    "identity_cache_evicted": report.identity_cache_evicted,
                    "reason": reason,
                }))
                .ok(),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}
