// ABOUTME: Admin system settings route handlers
// ABOUTME: Handles the auto-approval and sign-up configuration endpoints for the CLI and the console
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde_json::{json, to_value, Value};
use tracing::info;

use pierre_core::admin::models::ValidatedAdminToken;
use pierre_core::errors::AppResult;
use pierre_services::admin_settings::{get_auto_approval_settings, set_auto_approval};
use pierre_services::signup_policy::{
    ceiling_count, hourly_count, reset_ceiling_count, resolve_signup_policy, set_signup_policy,
    SignupPolicyUpdate,
};

use super::api_keys::json_response;
use super::types::{
    AdminResponse, AutoApprovalResponse, SignupSettingsResponse, UpdateAutoApprovalRequest,
    UpdateSignupSettingsRequest,
};
use super::users::deny_without_manage_users;
use crate::audit::AuditDetail;
use crate::context::AdminApiContext;

/// What the sign-up settings mean, returned with every read and write.
const SIGNUP_DESCRIPTION: &str = "open is the kill switch for every self-serve sign-up \
     (the register form, the messaging link page, in-chat sign-up, a first Google sign-in). \
     daily_limit caps the accounts created in any 24 hours (0 sets no ceiling); \
     counted is how many it counts since counted_since, which a reset moves to now. \
     hourly_limit caps the accounts strangers open in any hour (0 sets no ceiling), \
     counted_last_hour being how many it counts; a signup code is held to neither ceiling. \
     activate_on_verified_email lets a self-registered account activate itself by \
     confirming its email address; it needs the bot check (turnstile_configured), and \
     activation_needs_human_check says it is on and waiting for one. \
     While open is false a waiting self-registered account stays pending even once its \
     address is confirmed, unless an admin approves it or allowed its address; after \
     open is true again it activates at its next sign-in if a rule still admits it.";

/// What the setting means, returned with every read and write.
const AUTO_APPROVAL_DESCRIPTION: &str = "When enabled, all new registrations are auto-approved. \
     When disabled, only emails from auto_approve_domains are auto-approved, once confirmed.";

/// Refuse a caller that may not read or change these settings. Each applies to
/// every tenant's sign-ups, so past `ManageUsers` the credential must reach the
/// whole platform, as an admin's console session, a device login and a
/// super-admin token do ([`ValidatedAdminToken::require_global_scope`]).
///
/// # Errors
/// What the scope rule refuses.
fn deny_outside_the_platform(admin_token: &ValidatedAdminToken) -> AppResult<Option<Response>> {
    if let Some(denied) = deny_without_manage_users(admin_token) {
        return Ok(Some(denied.into_response()));
    }
    admin_token.require_global_scope()?;
    Ok(None)
}

/// Handle getting the effective auto-approval setting.
///
/// `AUTO_APPROVE_USERS` in the environment outranks the stored row, so the
/// value reported is the one registration actually applies, with
/// `overridden_by_env` telling a client the toggle cannot change it.
pub(crate) async fn handle_get_auto_approval(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
) -> AppResult<impl IntoResponse> {
    if let Some(denied) = deny_outside_the_platform(&admin_token)? {
        return Ok(denied);
    }

    info!(
        "Getting auto-approval setting by token: {}",
        admin_token.token_id
    );

    let settings = get_auto_approval_settings(&context.database, &context.app_behavior).await?;

    Ok(json_response(
        AdminResponse {
            success: true,
            message: "Auto-approval setting retrieved".to_owned(),
            data: to_value(AutoApprovalResponse {
                enabled: settings.enabled,
                auto_approve_domains: settings.auto_approve_domains,
                overridden_by_env: settings.overridden_by_env,
                description: AUTO_APPROVAL_DESCRIPTION.to_owned(),
            })
            .ok(),
        },
        StatusCode::OK,
    )
    .into_response())
}

/// Handle setting auto-approval.
///
/// The response reports the effective value read back after the write, not the
/// requested one: with `AUTO_APPROVE_USERS` set the write persists and changes
/// nothing, and echoing the request would report a change that did not happen.
pub(crate) async fn handle_set_auto_approval(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Json(request): Json<UpdateAutoApprovalRequest>,
) -> AppResult<impl IntoResponse> {
    if let Some(denied) = deny_outside_the_platform(&admin_token)? {
        return Ok(denied);
    }

    let before = get_auto_approval_settings(&context.database, &context.app_behavior).await?;
    set_auto_approval(&context.database, request.enabled).await?;
    let effective = get_auto_approval_settings(&context.database, &context.app_behavior).await?;
    let audit = AuditDetail::new(
        "settings.auto_approval.update",
        format!(
            "Auto-approval {} → {}",
            on_off(before.enabled),
            on_off(effective.enabled)
        ),
    )
    .change(
        json!({ "enabled": before.enabled }),
        json!({ "enabled": effective.enabled, "requested": request.enabled,
                "overridden_by_env": effective.overridden_by_env }),
    );

    info!(
        requested = request.enabled,
        effective = effective.enabled,
        overridden_by_env = effective.overridden_by_env,
        token_id = %admin_token.token_id,
        "Auto-approval setting updated"
    );

    let message = if effective.overridden_by_env {
        "Auto-approval is controlled by the AUTO_APPROVE_USERS environment variable; \
         the stored setting was saved but has no effect while that override is set."
            .to_owned()
    } else {
        format!(
            "Auto-approval has been {}",
            if effective.enabled {
                "enabled"
            } else {
                "disabled"
            }
        )
    };

    Ok(audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message,
                data: to_value(AutoApprovalResponse {
                    enabled: effective.enabled,
                    auto_approve_domains: effective.auto_approve_domains,
                    overridden_by_env: effective.overridden_by_env,
                    description: AUTO_APPROVAL_DESCRIPTION.to_owned(),
                })
                .ok(),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}

/// The sign-up settings in force, with the count each ceiling meets.
async fn signup_settings(context: &AdminApiContext) -> AppResult<SignupSettingsResponse> {
    let policy = resolve_signup_policy(&context.database, context.human_check_configured).await;
    let count = ceiling_count(&context.database, &context.repos).await?;
    let last_hour = hourly_count(&context.database, &context.repos).await?;
    Ok(SignupSettingsResponse {
        open: policy.open,
        daily_limit: policy.daily_limit,
        hourly_limit: policy.hourly_limit,
        activate_on_verified_email: policy.activate_on_verified_email,
        activation_needs_human_check: policy.activation_needs_human_check,
        counted: count.counted,
        counted_last_hour: last_hour.counted,
        counted_since: count.since,
        turnstile_configured: context.human_check_configured,
        description: SIGNUP_DESCRIPTION.to_owned(),
    })
}

/// "on" or "off", for a trail sentence.
const fn on_off(enabled: bool) -> &'static str {
    if enabled {
        "on"
    } else {
        "off"
    }
}

/// The admin-set sign-up values, as the trail stores them.
fn signup_policy_json(settings: &SignupSettingsResponse) -> Value {
    json!({
        "open": settings.open,
        "daily_limit": settings.daily_limit,
        "hourly_limit": settings.hourly_limit,
        "activate_on_verified_email": settings.activate_on_verified_email,
    })
}

/// One sentence naming each sign-up value that changed, or that none did.
fn signup_change_summary(
    before: &SignupSettingsResponse,
    after: &SignupSettingsResponse,
) -> String {
    let mut changes = Vec::new();
    if before.open != after.open {
        changes.push(format!(
            "sign-up {} → {}",
            on_off(before.open),
            on_off(after.open)
        ));
    }
    if before.daily_limit != after.daily_limit {
        changes.push(format!(
            "daily limit {} → {}",
            before.daily_limit, after.daily_limit
        ));
    }
    if before.hourly_limit != after.hourly_limit {
        changes.push(format!(
            "hourly limit {} → {}",
            before.hourly_limit, after.hourly_limit
        ));
    }
    if before.activate_on_verified_email != after.activate_on_verified_email {
        changes.push(format!(
            "activate on verified email {} → {}",
            on_off(before.activate_on_verified_email),
            on_off(after.activate_on_verified_email)
        ));
    }
    if changes.is_empty() {
        "Saved the sign-up settings unchanged".to_owned()
    } else {
        format!("Sign-up settings: {}", changes.join(", "))
    }
}

/// Handle getting the self-serve sign-up settings (carnet#1063).
pub(crate) async fn handle_get_signup_settings(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
) -> AppResult<impl IntoResponse> {
    if let Some(denied) = deny_outside_the_platform(&admin_token)? {
        return Ok(denied);
    }
    let settings = signup_settings(&context).await?;
    Ok(json_response(
        AdminResponse {
            success: true,
            message: "Sign-up settings retrieved".to_owned(),
            data: to_value(settings).ok(),
        },
        StatusCode::OK,
    )
    .into_response())
}

/// Handle changing the self-serve sign-up settings: the kill switch, the
/// 24-hour and hourly ceilings, activation on a verified email. Fields the request leaves
/// out keep their stored values; the response reads them all back.
pub(crate) async fn handle_set_signup_settings(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Json(request): Json<UpdateSignupSettingsRequest>,
) -> AppResult<impl IntoResponse> {
    if let Some(denied) = deny_outside_the_platform(&admin_token)? {
        return Ok(denied);
    }
    let before = signup_settings(&context).await?;
    set_signup_policy(
        &context.database,
        SignupPolicyUpdate {
            open: request.open,
            daily_limit: request.daily_limit,
            hourly_limit: request.hourly_limit,
            activate_on_verified_email: request.activate_on_verified_email,
        },
        context.human_check_configured,
    )
    .await?;
    let settings = signup_settings(&context).await?;
    let self_activation = settings.activate_on_verified_email;
    info!(
        open = settings.open,
        daily_limit = settings.daily_limit,
        hourly_limit = settings.hourly_limit,
        self_activation,
        token_id = %admin_token.token_id,
        "Sign-up settings updated"
    );
    let audit = AuditDetail::new(
        "settings.signup.update",
        signup_change_summary(&before, &settings),
    )
    .change(signup_policy_json(&before), signup_policy_json(&settings));
    Ok(audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message: "Sign-up settings updated".to_owned(),
                data: to_value(settings).ok(),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}

/// Handle resetting both ceilings' counts to zero now, leaving the limits
/// as they are (carnet#1131). The response reads the settings back.
pub(crate) async fn handle_reset_signup_count(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
) -> AppResult<impl IntoResponse> {
    if let Some(denied) = deny_outside_the_platform(&admin_token)? {
        return Ok(denied);
    }
    reset_ceiling_count(&context.database, admin_token.operator_user_id).await?;
    let settings = signup_settings(&context).await?;
    info!(token_id = %admin_token.token_id, "Sign-up counts reset");
    let audit = AuditDetail::new(
        "settings.signup.reset_count",
        "Reset the sign-up counts to 0",
    );
    Ok(audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message: "Sign-up counts reset".to_owned(),
                data: to_value(settings).ok(),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}
