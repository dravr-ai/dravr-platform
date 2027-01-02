// ABOUTME: Channel configuration CRUD handlers for messaging gateway
// ABOUTME: Manages per-tenant channel configs with JWT-authenticated endpoints
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use dravr_canot::channels::descriptor_for;
use pierre_core::constant_time::is_unset_secret;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::TenantId;
use pierre_database::backends::{MessagingRepository, TenantRepository, UpsertChannelConfigParams};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::str::FromStr;
use std::sync::Arc;
use uuid::Uuid;

use super::linking::can_complete_a_link;
use crate::mcp::resources::ServerContext;
use crate::services::channel_bot::{config_discord_key, discord_public_key};
use pierre_auth::auth::AuthResult;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_middleware::extract_auth_from_headers;
use pierre_runtime_context::{resolve_tenant, tenant::require, TenantMode};

/// Request body for upserting a channel configuration
#[derive(Debug, Deserialize)]
pub(super) struct UpsertChannelConfigBody {
    /// Whether this channel is enabled for the tenant
    pub enabled: bool,
    /// Channel-specific credentials (API key, bot token, signing secret, etc.)
    pub credentials: serde_json::Value,
    /// Webhook URL override (if different from default)
    pub webhook_url: Option<String>,
}

/// Response body for a channel configuration
#[derive(Debug, Serialize)]
pub(super) struct ChannelConfigResponse {
    /// Channel type identifier
    pub channel: String,
    /// Whether this channel is enabled
    pub enabled: bool,
    /// Whether the channel has credentials configured
    pub has_credentials: bool,
    /// Webhook URL for this channel
    pub webhook_url: Option<String>,
}

/// Resolve tenant via the canonical resolver. Verifies membership when
/// `active_tenant_id` is claimed; errors if the user has no tenants.
/// No user-id fallback.
async fn resolve_tenant_id(
    auth: &AuthResult,
    resources: &Arc<ServerContext>,
) -> Result<TenantId, AppError> {
    require(resolve_tenant(resources, auth, TenantMode::Required).await?)
}

/// Gate tenant messaging-credential access to the tenant owner or an admin.
///
/// Channel configs hold per-tenant secrets (bot tokens, API secrets, webhook /
/// verify tokens). Reading, writing, or deleting them is an admin action, so
/// a plain tenant member must be denied. Mirrors the tenant-scoped owner/admin
/// gate on LLM credential writes (`routes-admin/llm_settings.rs`) and the
/// `require_admin` gate on fitness tenant-config save/delete
/// (`config/routes/fitness.rs`).
///
/// In single-tenant mode the tenant id equals the user id, so ownership is
/// implicit and no role lookup is needed.
///
/// # Errors
///
/// Returns `AppError` when the tenant-role lookup fails, or `PermissionDenied`
/// when the user is neither the tenant owner nor an admin.
async fn require_tenant_owner_or_admin(
    user_id: Uuid,
    tenant_id: TenantId,
    resources: &Arc<ServerContext>,
) -> Result<(), AppError> {
    // Single-tenant mode: tenant_id == user_id, the user is the implicit owner.
    if tenant_id.as_uuid() == user_id {
        return Ok(());
    }

    let tenants: &dyn TenantRepository = resources.common.repos.tenants.as_ref();
    let role = tenants
        .get_user_role(user_id, tenant_id)
        .await
        .map_err(|e| AppError::database(format!("Failed to check tenant role: {e}")))?;

    let is_owner_or_admin = role
        .as_deref()
        .is_some_and(|r| r == "owner" || r == "admin");

    is_owner_or_admin.ok_or_else(|| {
        AppError::new(
            ErrorCode::PermissionDenied,
            "Only tenant owners or administrators can manage messaging channel configuration",
        )
    })
}

/// List all channel configurations for the authenticated tenant
pub(super) async fn list_channel_configs(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let tenant_id = resolve_tenant_id(&auth, &resources).await?;
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();

    let configs = db.list_channel_configs(tenant_id).await?;

    Ok((
        StatusCode::OK,
        Json(json!({
            "tenant_id": tenant_id,
            "channels": configs
        })),
    ))
}

/// A messaging channel the tenant has configured and a user can connect to — with
/// no credentials exposed. Backs the onboarding channel-picker (step 3).
#[derive(Debug, Serialize)]
pub(super) struct AvailableChannel {
    /// Channel id (`telegram`, `whatsapp`, `slack`, `discord`, `messenger`).
    pub channel: String,
    /// User-facing name.
    pub display_name: String,
    /// Linking method: `deep_link` (QR / tap) or `oauth` (redirect).
    pub method: String,
    /// Whether to pre-select this channel (Telegram is the most complete).
    pub recommended: bool,
}

/// Every messaging channel, in picker order (recommended first).
const ALL_CHANNELS: [ChannelType; 5] = [
    ChannelType::Telegram,
    ChannelType::WhatsApp,
    ChannelType::Slack,
    ChannelType::Discord,
    ChannelType::Messenger,
];

/// The channels a person in `tenant_id` can link, in picker order.
///
/// Each channel's config is the one that serves the tenant, per
/// `MessagingRepository::resolve_channel_config`: the tenant's own bot when it
/// configured one, otherwise the deployment's platform-scope bot. An athlete in
/// a personal tenant is offered the deployment bot the same way an admin is.
/// Reads only each config's `is_active` flag and the presence of its linking
/// credentials — never a credential's value. The one rule behind the picker
/// (`GET /api/messaging/channels/available`) and Getting started's chat-app
/// row, so the row is listed exactly when the sheet it opens has an app.
///
/// # Errors
///
/// Propagates a channel-config read error.
pub(crate) async fn connectable_channels(
    db: &dyn MessagingRepository,
    tenant_id: TenantId,
) -> AppResult<Vec<ChannelType>> {
    let mut connectable = Vec::new();
    for channel in ALL_CHANNELS {
        let channel_str = channel.to_string();
        // Connectable = a config serves this tenant and is not explicitly
        // disabled. The config JSON carries the stored flag as `is_active` (the
        // write side maps the request's `enabled` onto it); we read ONLY that
        // scalar flag — never any secret field. A tenant's own disabled config
        // withholds the channel: its admin turned it off.
        let Some(config) = db.resolve_channel_config(tenant_id, &channel_str).await? else {
            continue;
        };
        let is_active = config
            .get("is_active")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        if !is_active {
            continue;
        }
        // Connectable also means the link can actually COMPLETE, for every
        // channel and not just the OAuth ones. This used to check OAuth alone,
        // on the reasoning that deep-link channels are covered by their own
        // refuse-to-guess checks at URL-build time — but those run *after* the
        // athlete taps, so a Telegram config with no `bot_token` was advertised
        // in the picker and then failed on init. That is the same
        // advertised-but-broken surface the Messenger 400 was, moved one screen
        // later. `can_complete_a_link` reads the very keys the URL builder
        // needs, so the picker offers a channel only when the link can finish.
        if !can_complete_a_link(channel, &config) {
            continue;
        }
        // A channel whose adapter this build did not compile can take no
        // turn, so it is not offered; `client-messaging` compiles every one.
        if descriptor_for(channel).is_none() {
            continue;
        }
        connectable.push(channel);
    }
    Ok(connectable)
}

/// GET /api/messaging/channels/available
///
/// Secret-free list of channels the caller can connect to, for the chat-app
/// sheet and Settings, as [`connectable_channels`] decides them — never
/// credentials, unlike `list_channel_configs`, which is the admin surface.
/// Requires a valid session.
///
/// # Errors
///
/// Returns `AppError` when authentication fails, no tenant can be resolved, or a
/// channel-config read errors.
pub(super) async fn list_available_channels(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let tenant_id = resolve_tenant_id(&auth, &resources).await?;
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();

    let available: Vec<AvailableChannel> = connectable_channels(db, tenant_id)
        .await?
        .into_iter()
        .filter_map(|channel| {
            let descriptor = descriptor_for(channel)?;
            Some(AvailableChannel {
                channel: channel.to_string(),
                display_name: descriptor.display_name().to_owned(),
                method: channel.linking_method().to_string(),
                recommended: channel == ChannelType::Telegram,
            })
        })
        .collect();

    Ok((StatusCode::OK, Json(available)))
}

/// Get a specific channel configuration
pub(super) async fn get_channel_config(
    State(resources): State<Arc<ServerContext>>,
    Path(channel): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let tenant_id = resolve_tenant_id(&auth, &resources).await?;
    require_tenant_owner_or_admin(auth.user_id, tenant_id, &resources).await?;

    let channel_type = ChannelType::from_str(&channel)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {channel}")))?;

    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let channel_str = channel_type.to_string();
    let config = db.get_channel_config(tenant_id, &channel_str).await?;

    Ok((
        StatusCode::OK,
        Json(json!({
            "tenant_id": tenant_id,
            "config": config
        })),
    ))
}

/// Whether another workspace already holds the external identity `params`
/// carries: its phone number, page, bot token or application id, or on
/// Discord its public key.
///
/// The key verifies every interaction Discord posts for the application, so
/// it belongs to one workspace exactly as a bot token does. It is sealed at
/// rest and hex-encoded, so the stored keys are read and compared by their
/// bytes. The other channels' `webhook_secret` is a secret only its owner
/// knows, and answering that it is taken would confirm a guess: it is not
/// compared.
async fn identity_taken(
    db: &dyn MessagingRepository,
    channel_type: ChannelType,
    params: &UpsertChannelConfigParams<'_>,
) -> AppResult<bool> {
    if db
        .channel_identity_claimed_by_other_tenant(
            params.tenant_id,
            params.channel_type,
            params.phone_number,
            params.account_id,
            params.bot_token,
        )
        .await?
    {
        return Ok(true);
    }
    if channel_type != ChannelType::Discord {
        return Ok(false);
    }
    let Some(key) = params.webhook_secret.and_then(discord_public_key) else {
        return Ok(false);
    };
    Ok(db
        .list_competing_channel_configs(params.tenant_id, params.channel_type)
        .await?
        .iter()
        .any(|config| config_discord_key(config) == Some(key)))
}

/// Create or update a channel configuration
pub(super) async fn upsert_channel_config(
    State(resources): State<Arc<ServerContext>>,
    Path(channel): Path<String>,
    headers: HeaderMap,
    Json(body): Json<UpsertChannelConfigBody>,
) -> Result<impl IntoResponse, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    // The bot's credentials keep receiving the tenant's messages after the
    // credential that stored them ends (carnet#1634).
    auth.require_own_session_for(
        resources.common.repos.admin_audit.as_ref(),
        "store a messaging bot's credentials",
    )
    .await?;
    let tenant_id = resolve_tenant_id(&auth, &resources).await?;
    require_tenant_owner_or_admin(auth.user_id, tenant_id, &resources).await?;

    let channel_type = ChannelType::from_str(&channel)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {channel}")))?;

    // Stored and compared under the channel's own spelling: a path typed in
    // another letter case names the same channel, and every reader looks the
    // row up by this one.
    let channel = channel_type.to_string();

    let id = Uuid::new_v4().to_string();
    let creds = &body.credentials;

    let api_key = creds.get("api_key").and_then(|v| v.as_str());
    let api_secret = creds.get("api_secret").and_then(|v| v.as_str());
    let webhook_secret = creds.get("webhook_secret").and_then(|v| v.as_str());
    let verify_token = creds.get("verify_token").and_then(|v| v.as_str());
    let account_id = creds.get("account_id").and_then(|v| v.as_str());
    let phone_number = creds.get("phone_number").and_then(|v| v.as_str());
    let bot_token = creds.get("bot_token").and_then(|v| v.as_str());

    // A blank verify token, or the infrastructure's placeholder, is no token
    // (`is_unset_secret`): stored, it would be the value Meta's subscription
    // handshake is checked against, and a request carrying the same blank would
    // present exactly that. Omit the field to configure no verify token.
    if verify_token.is_some_and(|token| is_unset_secret(token.as_bytes())) {
        return Err(AppError::invalid_input(
            "verify_token cannot be blank — omit it to configure no verify token",
        ));
    }

    // Meta's subscription handshake is checked against the stored verify
    // token alone, never the app secret (carnet#1873), and an upsert replaces
    // every column: a WhatsApp or Messenger config saved without one could
    // never pass the handshake again.
    if matches!(channel_type, ChannelType::WhatsApp | ChannelType::Messenger)
        && verify_token.is_none()
    {
        return Err(AppError::invalid_input(format!(
            "{channel} needs a verify_token: Meta's webhook subscription handshake is checked against it"
        )));
    }

    if channel_type == ChannelType::Discord
        && webhook_secret.is_some_and(|key| discord_public_key(key).is_none())
    {
        return Err(AppError::invalid_input(
            "webhook_secret must be the Discord application's public key: 32 bytes in hexadecimal",
        ));
    }

    // `bot_username` is NOT persisted: `messaging_channel_configs` has no such
    // column, so a value sent here would be silently dropped. Say so instead of
    // accepting it — a caller who believes they configured the Telegram handle
    // and did not is exactly how every link URL ended up pointing at a
    // third-party bot (see `linking.rs::telegram_bot_username`). The handle is
    // never configured anywhere: it is asked of Telegram with the stored
    // `bot_token`.
    if creds.get("bot_username").is_some() {
        return Err(AppError::invalid_input(
            "bot_username cannot be stored in channel credentials — there is no \
             column for it, so it would be silently discarded. Send bot_token \
             instead: the bot's username is resolved from it.",
        ));
    }

    let params = UpsertChannelConfigParams {
        id: &id,
        tenant_id,
        channel_type: &channel,
        api_key,
        api_secret,
        webhook_secret,
        verify_token,
        account_id,
        phone_number,
        bot_token,
        is_active: body.enabled,
    };

    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();

    // Reject registering an external identity (phone number, page, bot token or
    // Discord application) already held by another tenant. Two tenants sharing
    // the same identity makes both configs verify the same inbound webhook
    // signature. Only enabled configs participate in webhook
    // signature matching, so the guard is scoped to enabled requests.
    if body.enabled && identity_taken(db, channel_type, &params).await? {
        return Err(AppError::new(
            ErrorCode::ResourceAlreadyExists,
            format!(
                "This {channel} identity is already configured under another workspace; \
                 a phone number / page / bot token / application can belong to only one workspace"
            ),
        ));
    }

    db.upsert_channel_config(&params).await?;

    let has_credentials = api_key.is_some()
        || api_secret.is_some()
        || webhook_secret.is_some()
        || bot_token.is_some();

    let response = ChannelConfigResponse {
        channel,
        enabled: body.enabled,
        has_credentials,
        webhook_url: body.webhook_url,
    };

    Ok((
        StatusCode::OK,
        Json(json!({
            "tenant_id": tenant_id,
            "config": response,
            "action": "upserted"
        })),
    ))
}

/// Delete a channel configuration
pub(super) async fn delete_channel_config(
    State(resources): State<Arc<ServerContext>>,
    Path(channel): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    let tenant_id = resolve_tenant_id(&auth, &resources).await?;
    require_tenant_owner_or_admin(auth.user_id, tenant_id, &resources).await?;

    let channel_type = ChannelType::from_str(&channel)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {channel}")))?;

    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let channel = channel_type.to_string();
    let deleted = db.delete_channel_config(tenant_id, &channel).await?;

    let status = if deleted {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    };

    Ok((
        status,
        Json(json!({
            "tenant_id": tenant_id,
            "channel": channel,
            "action": if deleted { "deleted" } else { "not_found" }
        })),
    ))
}
