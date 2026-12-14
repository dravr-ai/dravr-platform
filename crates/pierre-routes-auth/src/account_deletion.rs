// ABOUTME: Self-serve account deletion — the athlete previews then deletes their own account, re-proving who they are
// ABOUTME: Runs the admin removal path (provider grants revoked upstream, every owned row gone in one transaction)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `GET /api/user/account-deletion` and `POST /api/user/account-deletion`.
//!
//! The athlete deletes their own account from the privacy pane on web and
//! mobile (App Store guideline 5.1.1(v) requires the in-app path). This is
//! the same removal an admin runs ([`user_removal::remove_user`]), so a
//! self-serve delete withdraws every provider's grant upstream first, then
//! deletes in one transaction every row each provider contributed and every
//! row the user owns, refusing to commit while one survives. Session refresh
//! tokens, device tokens, messaging sessions and channel links, and
//! coaching-group memberships go with it. The same transaction tombstones
//! the account's provider accounts and email and appends a hash-chained
//! deletion receipt, whose id and hash the answer carries.
//!
//! The request must come from a signed-in session (never an API key or a
//! messaging channel link), name the account's email as a deliberate
//! confirmation, and carry the account password unless the account signs in
//! only through Google or Apple. An admin deletes its own account here as
//! anyone does (carnet#1589), and the platform's last active admin is
//! refused by the deletion itself. Anything another person relies on — a group
//! the user owns or coaches, an invite they created, a tenant others belong
//! to, an agent others use, a subscription the billing provider may still
//! charge — refuses the delete with 409 naming each, touching nothing, so the
//! athlete can resolve them and retry.

use secrecy::{ExposeSecret, SecretString};
use std::collections::BTreeSet;

use axum::{
    extract::State,
    http::{header::RETRY_AFTER, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::{field::Empty, info, warn, Span};
use uuid::Uuid;

use pierre_auth::apple_oidc::AppleOidcClient;
use pierre_auth::auth::AuthMethod;
use pierre_auth::firebase_identity::FirebaseIdentityDeleter;
use pierre_auth::password::verify_password;
use pierre_auth::security::cookies::clear_auth_cookie;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{normalize_email, User, UserReference, FEDERATED_ONLY_PASSWORD_HASH};
use pierre_services::admin_ops::AccountCaller;
use pierre_services::oauth_flow::OAuthService;
use pierre_services::product_update_contacts::ProductUpdateContacts;
use pierre_services::user_removal::{self, ExternalIdentities, UserRemoval};

use crate::password_attempts::meter_password_attempt;
use crate::AuthRoutesContext;

/// Why a deletion request was refused, as the `error` field of the refusal
/// body: the clients pick their localized message by it.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum DeletionRefusal {
    /// The typed confirmation is not the account's email.
    EmailMismatch,
    /// The account has a password and the request carried none.
    PasswordRequired,
    /// The password does not match the account's.
    PasswordIncorrect,
    /// Rows other people rely on reference the user; nothing was touched.
    Blocked,
    /// The account spent its window of password attempts.
    TooManyAttempts,
}

/// Body of `POST /api/user/account-deletion`.
#[derive(Debug, Deserialize)]
pub(crate) struct DeleteAccountRequest {
    /// The account's email, typed by the athlete as the confirmation.
    pub confirm_email: String,
    /// The account password; required unless the account signs in only
    /// through a federated identity.
    #[serde(default)]
    pub password: Option<SecretString>,
}

/// Body of `GET /api/user/account-deletion`: what a delete would ask for and
/// what it would do, read before the athlete confirms.
#[derive(Debug, Serialize)]
pub(crate) struct AccountDeletionPreview {
    /// The email the confirmation must match.
    pub email: String,
    /// Whether the delete asks for the account password.
    pub requires_password: bool,
    /// Providers the delete disconnects, by user-facing name, deduplicated.
    pub providers: Vec<String>,
    /// What refuses the delete until the athlete resolves it; empty when the
    /// account can be deleted now.
    pub blockers: Vec<UserReference>,
}

/// The signed-in user behind a deletion request, refusing every credential
/// but a first-party session. An admin deletes its own account as anyone
/// does (carnet#1589); the deletion refuses the platform's last active
/// admin. Refused to an admin's support session when `deleting` names the
/// deletion.
///
/// Reached by an account that owes the legal acceptance (carnet#1081): a
/// person who does not agree can always leave.
async fn session_user(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    deleting: Option<&str>,
) -> AppResult<User> {
    let auth = resources
        .auth_middleware
        .authenticate_request_owing_terms(headers)
        .await?;
    // An admin deletes an account from the admin console, where it is
    // audited as theirs, never by acting as its owner (carnet#1634).
    if let Some(action) = deleting {
        auth.refuse_impersonation(resources.repos.admin_audit.as_ref(), action)
            .await?;
    }
    if !matches!(auth.auth_method, AuthMethod::JwtToken { .. }) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "An account can only be deleted from a signed-in session",
        ));
    }
    Span::current().record("user_id", auth.user_id.to_string());
    let user = resources
        .repos
        .users
        .get_global(auth.user_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("User {}", auth.user_id)))?;
    Ok(user)
}

/// Whether the account holds a password it can be re-proven with.
fn has_password(user: &User) -> bool {
    user.password_hash != FEDERATED_ONLY_PASSWORD_HASH
}

/// A refusal the clients localize by its `error` code.
fn refusal(status: StatusCode, reason: DeletionRefusal, message: &str) -> Response {
    (status, Json(json!({ "error": reason, "message": message }))).into_response()
}

/// `GET /api/user/account-deletion` — what deleting the signed-in account
/// asks for, which providers it disconnects, and what blocks it.
///
/// # Errors
///
/// Returns an authentication error without a session, a permission error for
/// an API key or a channel link, and a database error from the reads.
#[tracing::instrument(
    skip(resources, headers),
    fields(route = "account_deletion_preview", user_id = Empty)
)]
pub(crate) async fn handle_account_deletion_preview(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let user = session_user(&resources, &headers, None).await?;
    let providers: BTreeSet<String> = user_removal::held_providers(&resources.repos, user.id)
        .await?
        .into_iter()
        .map(|held| held.provider)
        .collect();
    let blockers = resources.repos.users.deletion_blockers(user.id).await?;
    let requires_password = has_password(&user);
    Ok((
        StatusCode::OK,
        Json(AccountDeletionPreview {
            email: user.email,
            requires_password,
            providers: providers.into_iter().collect(),
            blockers,
        }),
    )
        .into_response())
}

/// `POST /api/user/account-deletion` — delete the signed-in account.
///
/// Refuses with 400 when `confirm_email` is not the account's email, with
/// 403 when the account's password is missing or wrong, with 429 once the
/// account has spent its window of password attempts (shared with
/// `change-password`), and with 409 naming
/// each blocker while rows other people rely on reference the user; nothing
/// is touched then. Otherwise every provider is disconnected (revoked at the
/// provider) and the account is deleted with every row it owns; the auth
/// cookie is cleared and every device session ends with the account row.
/// The account's Firebase identity is deleted at Google after the account;
/// Firebase failing never fails or undoes the delete.
///
/// # Errors
///
/// Returns an authentication error without a session, a permission error for
/// an API key or a channel link, an invalid-input error for the platform's
/// last active admin, a database error from the reads that precede any
/// change, and the failing step's error when a disconnect or the account
/// delete fails part-way; the message then names
/// the providers already disconnected, since their grants stay withdrawn.
#[tracing::instrument(
    skip(resources, headers, request),
    fields(route = "account_deletion", user_id = Empty)
)]
pub(crate) async fn handle_delete_account(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<DeleteAccountRequest>,
) -> AppResult<Response> {
    let user = session_user(&resources, &headers, Some("delete the account")).await?;
    let user_id: Uuid = user.id;

    if normalize_email(&request.confirm_email) != normalize_email(&user.email) {
        return Ok(refusal(
            StatusCode::BAD_REQUEST,
            DeletionRefusal::EmailMismatch,
            "The email you typed does not match this account",
        ));
    }
    if has_password(&user) {
        let Some(password) = request.password.filter(|p| !p.expose_secret().is_empty()) else {
            return Ok(refusal(
                StatusCode::FORBIDDEN,
                DeletionRefusal::PasswordRequired,
                "Enter your password to delete this account",
            ));
        };
        if let Some(retry_after) = meter_password_attempt(&resources.rate_limiter, user_id).await? {
            let mut response = refusal(
                StatusCode::TOO_MANY_REQUESTS,
                DeletionRefusal::TooManyAttempts,
                "Too many password attempts; retry later",
            );
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(retry_after));
            return Ok(response);
        }
        if !verify_password(password, user.password_hash.clone()).await? {
            warn!(user_id = %user_id, "Account deletion refused: wrong password");
            return Ok(refusal(
                StatusCode::FORBIDDEN,
                DeletionRefusal::PasswordIncorrect,
                "The password is incorrect",
            ));
        }
    }

    let oauth_service = OAuthService::new(resources.data.clone(), resources.config.clone());
    let firebase = FirebaseIdentityDeleter::from_config(&resources.config.firebase);
    let apple = AppleOidcClient::from_config(&resources.config.oauth2_server);
    let contacts = ProductUpdateContacts::from_config(&resources.config);
    let holder = AccountCaller::account_holder(user_id);
    let outcome = user_removal::remove_user(
        &resources.repos,
        Some(&oauth_service),
        &ExternalIdentities {
            firebase: firebase.as_ref(),
            apple: apple.as_ref(),
        },
        contacts.as_ref(),
        Some(resources.cache.as_ref()),
        &holder.acting_on(user)?,
    )
    .await?;

    let report = match outcome {
        UserRemoval::Blocked(blockers) => {
            info!(
                user_id = %user_id,
                blockers = blockers.len(),
                "Account deletion refused: rows other people rely on reference the user"
            );
            return Ok((
                StatusCode::CONFLICT,
                Json(json!({
                    "error": DeletionRefusal::Blocked,
                    "message": user_removal::blockers_message(&blockers),
                    "blockers": blockers,
                })),
            )
                .into_response());
        }
        UserRemoval::Interrupted(interruption) => {
            let cause = interruption.error.message.clone();
            return Err(AppError::new(
                interruption.error.code,
                interruption.describe(&cause),
            ));
        }
        UserRemoval::Removed(report) => report,
    };

    info!(
        user_id = %user_id,
        disconnected = report.disconnected.len(),
        not_revocable = report.not_revocable.len(),
        memberships_removed = report.memberships_removed,
        "Account deleted by its owner"
    );

    let mut response_headers = HeaderMap::new();
    clear_auth_cookie(&mut response_headers);
    let disconnected: Vec<&str> = report
        .disconnected
        .iter()
        .map(|d| d.provider.as_str())
        .collect();
    Ok((
        StatusCode::OK,
        response_headers,
        Json(json!({
            "message": "Your account and its data were deleted",
            "disconnected_providers": disconnected,
            "receipt": {
                "id": report.ledger.receipt_id,
                "seq": report.ledger.receipt_seq,
                "hash": report.ledger.receipt_hash,
            },
        })),
    )
        .into_response())
}
