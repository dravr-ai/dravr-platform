// ABOUTME: Admin API key management route handlers
// ABOUTME: Handles provisioning, revocation, listing, and token info for API keys
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Issuing and revoking an account's API key over the admin API.
//!
//! A key acts as the account that holds it, so both take the account first,
//! as every admin write on one does ([`owner_in_reach`]): an admin account
//! takes a console session or a super-admin token, and a token bound to one
//! tenant acts on the accounts held entirely within it, any other answering
//! as a missing one. A token bound to no tenant names the one account it acts
//! on and is served for an ordinary one: that is the key-provisioning
//! service token.
//!
//! A key issued with a device login's token always expires
//! ([`check_key_lifetime`]).

use secrecy::SecretString;
use std::sync::Arc;

use axum::{
    body::Bytes, extract::State, http::StatusCode, response::IntoResponse, Extension, Json,
};
use serde_json::{from_slice, json, to_value};
use tracing::{info, warn};

use pierre_auth::api_keys::{ApiKey, ApiKeyManager, ApiKeyTier, CreateApiKeyRequest};
use pierre_core::admin::models::{
    AdminPermission as AdminPerm, ValidatedAdminToken, DEVICE_CLI_API_KEY_MAX_DAYS,
};
use pierre_core::admin::scope::ScopeCaller;
use pierre_core::constants::{
    tiers,
    time_constants::{SECONDS_PER_DAY, SECONDS_PER_HOUR, SECONDS_PER_MONTH, SECONDS_PER_WEEK},
};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::User;
use pierre_database::database::repositories::AdminRepository;
use pierre_middleware::redaction::mask_email;
use pierre_services::admin_ops::{AccountCaller, ActingOn};

use super::types::{
    AdminResponse, ProvisionApiKeyRequest, ProvisionApiKeyResponse, RateLimitInfo, RevokeKeyRequest,
};
use super::user_removal::account_in_reach;
use crate::context::AdminApiContext;
use dravr_tronc::dates::Timestamp;

/// Helper function for JSON responses with status
pub(crate) fn json_response<T: serde::Serialize>(
    value: T,
    status: StatusCode,
) -> impl IntoResponse {
    (status, Json(value))
}

/// Convert rate limit period string to window duration in seconds
fn convert_rate_limit_period(period: &str) -> AppResult<u32> {
    match period.to_lowercase().as_str() {
        "hour" => Ok(SECONDS_PER_HOUR),
        "day" => Ok(SECONDS_PER_DAY),
        "week" => Ok(SECONDS_PER_WEEK),
        "month" => Ok(SECONDS_PER_MONTH),
        other => Err(AppError::invalid_input(format!(
            "Invalid rate limit period: {other}. Valid options: hour, day, week, month"
        ))),
    }
}

/// Validate API key tier from string
fn validate_tier(tier_str: &str) -> Result<ApiKeyTier, String> {
    match tier_str {
        tiers::TRIAL => Ok(ApiKeyTier::Trial),
        tiers::STARTER => Ok(ApiKeyTier::Starter),
        tiers::PROFESSIONAL => Ok(ApiKeyTier::Professional),
        tiers::ENTERPRISE => Ok(ApiKeyTier::Enterprise),
        _ => Err(format!(
            "Invalid tier: {tier_str}. Supported: trial, starter, professional, enterprise"
        )),
    }
}

/// Take `owner`, the account a key is issued to or revoked from, for `caller`.
///
/// A token bound to one tenant takes it as every account write does
/// ([`account_in_reach`]); `None` is an account outside its tenant, which the
/// handler answers as a missing one. Any other caller has named the one
/// account it acts on, and the rank rule decides
/// ([`AccountCaller::acting_on`]).
///
/// # Errors
///
/// A permission error for an admin account and a caller below super-admin, or
/// for a bound token and an account held in another tenant too; a database
/// error when the account cannot be read.
async fn owner_in_reach<'c>(
    ctx: &AdminApiContext,
    admin_token: &ValidatedAdminToken,
    caller: &'c AccountCaller,
    owner: User,
) -> AppResult<Option<ActingOn<'c>>> {
    match admin_token.scope_caller()? {
        ScopeCaller::BoundTo(_) => {
            match account_in_reach(ctx, admin_token, caller, &owner.id.to_string()).await {
                Ok((acting, _)) => Ok(Some(acting)),
                Err(e) if e.code == ErrorCode::ResourceNotFound => Ok(None),
                Err(e) => Err(e),
            }
        }
        ScopeCaller::Platform | ScopeCaller::Unbound => caller.acting_on(owner).map(Some),
    }
}

/// The account `email` names, taken for `caller` ([`owner_in_reach`]). A key
/// is issued to an existing account only: `None` when there is none, or none
/// the caller reaches.
async fn owner_named<'c>(
    ctx: &AdminApiContext,
    admin_token: &ValidatedAdminToken,
    caller: &'c AccountCaller,
    email: &str,
) -> AppResult<Option<ActingOn<'c>>> {
    match ctx.repos.users.get_by_email(email).await? {
        Some(owner) => owner_in_reach(ctx, admin_token, caller, owner).await,
        None => Ok(None),
    }
}

/// The account holding the key `api_key_id`, taken for `caller`
/// ([`owner_in_reach`]): `None` when there is no such key, or its account is
/// not one the caller reaches.
async fn owner_of_key<'c>(
    ctx: &AdminApiContext,
    admin_token: &ValidatedAdminToken,
    caller: &'c AccountCaller,
    api_key_id: &str,
) -> AppResult<Option<ActingOn<'c>>> {
    let Some(api_key) = ctx.repos.api_keys.get_by_id(api_key_id, None).await? else {
        return Ok(None);
    };
    match ctx.repos.users.get_global(api_key.user_id).await? {
        Some(owner) => owner_in_reach(ctx, admin_token, caller, owner).await,
        None => Ok(None),
    }
}

/// Create and store an API key for the account `acting` took: the key
/// authenticates as that account, so nothing issues one without the rank rule
/// having read it.
async fn create_and_store_api_key(
    ctx: &AdminApiContext,
    acting: &ActingOn<'_>,
    request: &ProvisionApiKeyRequest,
    tier: &ApiKeyTier,
    admin_token: &ValidatedAdminToken,
) -> Result<(ApiKey, String), String> {
    let api_key_manager = ApiKeyManager::new();
    let create_request = CreateApiKeyRequest {
        name: request
            .description
            .clone()
            .unwrap_or_else(|| format!("API Key provisioned by {}", admin_token.service_name)),
        description: Some(format!(
            "Provisioned by admin service: {}",
            admin_token.service_name
        )),
        tier: tier.clone(),
        rate_limit_requests: request.rate_limit_requests,
        expires_in_days: request.expires_in_days.map(i64::from),
    };

    let (mut final_api_key, api_key_string) =
        match api_key_manager.create_api_key(acting.id(), create_request) {
            Ok((key, key_string)) => (key, key_string),
            Err(e) => {
                return Err(format!("Failed to generate API key: {e}"));
            }
        };

    if let Some(requests) = request.rate_limit_requests {
        final_api_key.rate_limit_requests = requests;
        if let Some(ref period) = request.rate_limit_period {
            match convert_rate_limit_period(period) {
                Ok(window_seconds) => {
                    final_api_key.rate_limit_window_seconds = window_seconds;
                }
                Err(e) => {
                    return Err(e.to_string());
                }
            }
        }
    }

    if let Err(e) = ctx.repos.api_keys.create(&final_api_key).await {
        return Err(format!("Failed to create API key: {e}"));
    }

    Ok((final_api_key, api_key_string))
}

/// Create provision response
fn create_provision_response(
    api_key: &ApiKey,
    api_key_string: String,
    user: &User,
    tier: &ApiKeyTier,
    period_name: &str,
) -> ProvisionApiKeyResponse {
    ProvisionApiKeyResponse {
        success: true,
        api_key_id: api_key.id.clone(),
        api_key: SecretString::from(api_key_string),
        user_id: user.id.to_string(),
        tier: format!("{tier:?}").to_lowercase(),
        expires_at: api_key.expires_at.map(Timestamp::to_rfc3339),
        rate_limit: Some(RateLimitInfo {
            requests: api_key.rate_limit_requests,
            period: period_name.to_owned(),
        }),
    }
}

/// Parse and validate provision API key request
fn parse_provision_request(
    body: &Bytes,
) -> Result<ProvisionApiKeyRequest, (StatusCode, Json<AdminResponse>)> {
    from_slice::<ProvisionApiKeyRequest>(body).map_err(|e| {
        warn!(error = %e, "Invalid JSON body in provision API key request");
        (
            StatusCode::BAD_REQUEST,
            Json(AdminResponse {
                success: false,
                message: format!("Invalid JSON body: {e}"),
                data: None,
            }),
        )
    })
}

/// Check if admin token has provision permission
fn check_provision_permission(
    admin_token: &ValidatedAdminToken,
) -> Result<(), (StatusCode, Json<AdminResponse>)> {
    admin_token
        .permissions
        .has_permission(&AdminPerm::ProvisionKeys)
        .ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                Json(AdminResponse {
                    success: false,
                    message: "Permission denied: ProvisionKeys required".to_owned(),
                    data: None,
                }),
            )
        })
}

/// Hold a key issued with a device login's token to a lifetime of 1 to
/// [`DEVICE_CLI_API_KEY_MAX_DAYS`] days, which the request must name. Any
/// other token's request is left as it is.
fn check_key_lifetime(
    admin_token: &ValidatedAdminToken,
    expires_in_days: Option<u32>,
) -> Result<(), (StatusCode, Json<AdminResponse>)> {
    let ends_in_time =
        expires_in_days.is_some_and(|days| (1..=DEVICE_CLI_API_KEY_MAX_DAYS).contains(&days));
    (ends_in_time || !admin_token.is_device_login()).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(AdminResponse {
                success: false,
                message: format!(
                    "expires_in_days is required and must be between 1 and \
                     {DEVICE_CLI_API_KEY_MAX_DAYS} for a key provisioned with a device login"
                ),
                data: None,
            }),
        )
    })
}

/// Validate tier string and return appropriate response on error
fn validate_tier_or_respond(
    tier_str: &str,
) -> Result<ApiKeyTier, (StatusCode, Json<AdminResponse>)> {
    validate_tier(tier_str).map_err(|msg| {
        (
            StatusCode::BAD_REQUEST,
            Json(AdminResponse {
                success: false,
                message: msg,
                data: None,
            }),
        )
    })
}

/// Record API key provisioning action in audit log
async fn record_provisioning_audit(
    admin_repo: &dyn AdminRepository,
    admin_token: &ValidatedAdminToken,
    api_key: &ApiKey,
    user_email: &str,
    tier: &ApiKeyTier,
    period_name: &str,
) {
    if let Err(e) = admin_repo
        .record_provisioned_key(
            &admin_token.token_id,
            &api_key.id,
            user_email,
            &format!("{tier:?}").to_lowercase(),
            api_key.rate_limit_requests,
            period_name,
        )
        .await
    {
        warn!("Failed to record admin provisioned key: {}", e);
    }
}

/// Handle API key provisioning
pub(crate) async fn handle_provision_api_key(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    body: Bytes,
) -> AppResult<impl IntoResponse> {
    let request = match parse_provision_request(&body) {
        Ok(req) => req,
        Err(response) => return Ok(response),
    };

    let allowed = check_provision_permission(&admin_token)
        .and_then(|()| check_key_lifetime(&admin_token, request.expires_in_days));
    if let Err(response) = allowed {
        return Ok(response);
    }

    info!(
        "Provisioning API key for user: {} by token: {}",
        mask_email(&request.user_email),
        admin_token.token_id
    );

    let ctx = context.as_ref();

    let tier = match validate_tier_or_respond(&request.tier) {
        Ok(t) => t,
        Err(response) => return Ok(response),
    };

    let caller = AccountCaller::of_token(&admin_token);
    let Some(acting) = owner_named(ctx, &admin_token, &caller, &request.user_email).await? else {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(AdminResponse {
                success: false,
                message: format!(
                    "User with email '{}' not found. Users must register first before API keys can be provisioned.",
                    request.user_email
                ),
                data: None,
            }),
        ));
    };
    let user = acting.account();

    let (final_api_key, api_key_string) =
        match create_and_store_api_key(ctx, &acting, &request, &tier, &admin_token).await {
            Ok((key, key_string)) => (key, key_string),
            Err(error_msg) => {
                let status_code = if error_msg.contains("Invalid rate limit period")
                    || error_msg.contains("Invalid tier")
                {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                };

                return Ok((
                    status_code,
                    Json(AdminResponse {
                        success: false,
                        message: error_msg,
                        data: None,
                    }),
                ));
            }
        };

    let period_name = request.rate_limit_period.as_deref().unwrap_or("month");
    record_provisioning_audit(
        ctx.repos.admin.as_ref(),
        &admin_token,
        &final_api_key,
        &user.email,
        &tier,
        period_name,
    )
    .await;

    info!(
        "API key provisioned successfully: {} for user: {}",
        final_api_key.id,
        mask_email(&user.email)
    );

    let provision_response =
        create_provision_response(&final_api_key, api_key_string, user, &tier, period_name);

    Ok((
        StatusCode::CREATED,
        Json(AdminResponse {
            success: true,
            message: format!("API key provisioned successfully for {}", user.email),
            data: to_value(&provision_response).ok(),
        }),
    ))
}

/// Handle API key revocation
pub(crate) async fn handle_revoke_api_key(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Json(request): Json<RevokeKeyRequest>,
) -> AppResult<impl IntoResponse> {
    if !admin_token
        .permissions
        .has_permission(&AdminPerm::RevokeKeys)
    {
        return Ok(json_response(
            AdminResponse {
                success: false,
                message: "Permission denied: RevokeKeys required".to_owned(),
                data: None,
            },
            StatusCode::FORBIDDEN,
        ));
    }

    info!(
        "Revoking API key: {} by token: {}",
        request.api_key_id, admin_token.token_id
    );

    let ctx = context.as_ref();

    let caller = AccountCaller::of_token(&admin_token);
    let Some(acting) = owner_of_key(ctx, &admin_token, &caller, &request.api_key_id).await? else {
        return Ok(json_response(
            AdminResponse {
                success: false,
                message: format!("API key {} not found", request.api_key_id),
                data: None,
            },
            StatusCode::NOT_FOUND,
        ));
    };

    match ctx
        .repos
        .api_keys
        .deactivate(&request.api_key_id, acting.id())
        .await
    {
        Ok(()) => {
            info!("API key revoked successfully: {}", request.api_key_id);

            Ok(json_response(
                AdminResponse {
                    success: true,
                    message: format!("API key {} revoked successfully", request.api_key_id),
                    data: Some(json!({
                        "api_key_id": request.api_key_id,
                        "revoked_by": admin_token.service_name,
                        "reason": request.reason.unwrap_or_else(|| "Admin revocation".into())
                    })),
                },
                StatusCode::OK,
            ))
        }
        Err(e) => {
            warn!("Failed to revoke API key {}: {}", request.api_key_id, e);

            Ok(json_response(
                AdminResponse {
                    success: false,
                    message: format!("Failed to revoke API key: {e}"),
                    data: None,
                },
                StatusCode::INTERNAL_SERVER_ERROR,
            ))
        }
    }
}
