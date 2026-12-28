// ABOUTME: Channel linking API handlers for OAuth/deep-link account verification
// ABOUTME: Maps authenticated Pierre users to messaging channel identities (Telegram, Slack, etc.)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::extract::{Form, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::{Extension, Json};
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::http::oauth_client;
use pierre_core::errors::messaging::MessagingError;
use pierre_core::models::messaging::{ChannelType, LinkingMethod, LINK_CODE_TTL_MINUTES};
use pierre_core::models::{TenantId, UserStatus};
use pierre_database::backends::{
    CreateChannelLinkParams, CreateLinkStateParams, MessagingRepository, TenantRepository,
};
use pierre_services::channel_adapters::ChannelAdapterFactory;
use rand::Rng;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use tracing::{error, info, warn};
use uuid::Uuid;

/// The hosted success page's way back to the chat (carnet#2061)
pub(crate) mod chat_return;
mod destination;
mod link_account;
mod oauth_link;

use super::templates;
use crate::mcp::resources::ServerContext;
use crate::services::ops_slack::SLACK_API_ORIGIN;
use destination::build_linking_url;
pub(crate) use destination::can_complete_a_link;
pub(crate) use destination::telegram_add_to_group_url;
use link_account::{accept_owed_terms, resolve_user_from_form};
use oauth_link::{complete_oauth_link, pending_oauth_link, require_starter, signed_in_account};
use pierre_auth::auth::AuthResult;
use pierre_core::errors::AppError;
use pierre_middleware::provider_link_token::{
    mint_chat_link_confirm_token, verify_chat_link_confirm_token,
};
use pierre_middleware::{extract_auth_from_headers, extract_auth_owing_terms, PeerAddress};
use pierre_runtime_context::{resolve_tenant, tenant::require, TenantMode};

/// What the link pages say of a code that no longer links anything
const LINK_EXPIRED: &str = "This link has expired or is invalid. Please send a new message to the bot to get a fresh link.";

/// What the link pages say when the server, not the reader, is at fault
const LINK_FAULT: &str = "An error occurred. Please try again.";

/// Length of the cryptographically random linking code
const LINK_CODE_LENGTH: usize = 32;

/// Characters used for generating linking codes (URL-safe alphanumeric)
const CODE_CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Query parameters for channel linking callback
#[derive(Deserialize)]
pub(crate) struct LinkCallbackQuery {
    /// State parameter containing the linking verification code
    pub state: Option<String>,
    /// Authorization code from an OAuth provider, exchanged for the user's id.
    /// The query never names the channel identity or its display name: only
    /// the provider may vouch for either (see [`link_callback`]).
    pub code: Option<String>,
}

impl fmt::Debug for LinkCallbackQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkCallbackQuery")
            .field("state", &self.state.as_ref().map(|_| "[REDACTED]"))
            .field("code", &self.code.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// Response body for a channel link initiation
#[derive(Serialize)]
pub(crate) struct LinkInitResponse {
    /// Channel type
    pub channel: String,
    /// Linking method used
    pub method: String,
    /// Verification code (for deep link channels)
    pub code: Option<String>,
    /// Linking URL the user should visit/send
    pub linking_url: String,
    /// Expiration timestamp
    pub expires_at: String,
    /// Inline SVG QR code encoding `linking_url` (deep-link channels only, for the
    /// desktop→phone handoff). `None` for OAuth channels or on render failure.
    pub qr_svg: Option<String>,
}

impl fmt::Debug for LinkInitResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkInitResponse")
            .field("channel", &self.channel)
            .field("method", &self.method)
            .field("code", &self.code.as_ref().map(|_| "[REDACTED]"))
            // The deep link embeds the code, and the QR encodes that link.
            .field("linking_url", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .field("qr_svg", &self.qr_svg.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// Response body for a linked channel
#[derive(Debug, Serialize)]
pub(crate) struct ChannelLinkResponse {
    /// Channel type
    pub channel: String,
    /// Channel-specific user identifier
    pub channel_user_id: String,
    /// Display name from the platform
    pub display_name: Option<String>,
    /// When the link was established
    pub linked_at: String,
}

/// Resolve tenant via the canonical resolver. Verifies membership when
/// `active_tenant_id` is claimed; errors if the user has no tenants.
/// No user-id fallback.
pub(crate) async fn resolve_tenant_id(
    auth: &AuthResult,
    resources: &Arc<ServerContext>,
) -> Result<TenantId, AppError> {
    require(resolve_tenant(resources, auth, TenantMode::Required).await?)
}

/// Whether a tenant's channel config is live: a disabled one is no bot,
/// since the webhook only routes to active configs. A config that does not
/// say is active.
fn channel_config_is_active(config: &Value) -> bool {
    config
        .get("is_active")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Generate a cryptographically random linking code
pub(crate) fn generate_link_code() -> String {
    let mut rng = rand::rng();
    (0..LINK_CODE_LENGTH)
        .map(|_| {
            let idx = rng.random_range(0..CODE_CHARSET.len());
            CODE_CHARSET[idx] as char
        })
        .collect()
}

/// Render a QR code for a deep-link URL as an inline SVG string, or `None` on
/// failure. Only deep-link channels (Telegram / `WhatsApp`) get a QR — it bridges the
/// desktop→phone gap when the user onboards on a laptop but runs the chat app only
/// on their phone. Failure is non-fatal: the tappable `linking_url` still works.
pub(crate) fn qr_svg_for(url: &str) -> Option<String> {
    use qrcode::render::svg;
    use qrcode::QrCode;
    let code = QrCode::new(url.as_bytes()).ok()?;
    Some(
        code.render::<svg::Color<'_>>()
            .min_dimensions(220, 220)
            .quiet_zone(true)
            .build(),
    )
}

/// POST /api/messaging/link/init/:channel
///
/// Initiates channel linking by generating a verification code and returning
/// a platform-specific linking URL. Requires JWT authentication.
///
/// The bot is the one that serves the caller's tenant, per
/// `MessagingRepository::resolve_channel_config` — the tenant's own when it
/// configured one, otherwise the deployment's platform-scope bot. The link
/// state is written under the tenant that OWNS that config, not the caller's:
/// the webhook resolves its tenant from the same config row and consumes the
/// code with `consume_link_state(code, bot_tenant)`, so a state stored anywhere
/// else is a code the bot can never redeem.
pub(crate) async fn init_channel_link(
    State(resources): State<Arc<ServerContext>>,
    Extension(adapters): Extension<Arc<dyn ChannelAdapterFactory>>,
    Path(channel): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let auth = extract_auth_from_headers(&headers, &resources).await?;
    // A linked chat keeps acting as the athlete after the support session ends.
    auth.refuse_impersonation(
        resources.common.repos.admin_audit.as_ref(),
        "link a messaging channel",
    )
    .await?;
    let caller_tenant_id = resolve_tenant_id(&auth, &resources).await?;
    let user_id = auth.user_id.to_string();

    let channel_type = ChannelType::from_str(&channel)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {channel}")))?;

    let method = channel_type.linking_method();
    let code = generate_link_code();
    let expires_at = Timestamp::now() + Elapsed::minutes(LINK_CODE_TTL_MINUTES);
    let id = Uuid::new_v4().to_string();

    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();

    // The bot this link goes through. A disabled config is refused as absent:
    // the webhook only routes to active configs, so its bot could never
    // redeem the code.
    let config = db
        .resolve_channel_config(caller_tenant_id, &channel)
        .await?
        .filter(channel_config_is_active)
        .ok_or_else(|| {
            AppError::invalid_input(format!(
                "No {channel_type} bot is available for your account, so there is \
                 nothing to link to. Choose a channel from the available list."
            ))
        })?;
    let bot_tenant_id = config
        .get("tenant_id")
        .and_then(Value::as_str)
        .and_then(|raw| TenantId::parse_str(raw).ok())
        .ok_or_else(|| AppError::internal("Channel config carries no valid tenant_id"))?;

    // Build the URL before storing the code, so a config that cannot produce
    // one leaves no redeemable state behind.
    let linking_url = build_linking_url(
        channel_type,
        &code,
        &config,
        &resources.common.config.base_url,
        resources
            .common
            .config
            .external_services
            .meta_graph_api_base
            .as_deref(),
        adapters.as_ref(),
    )
    .await?;

    let params = CreateLinkStateParams {
        id: &id,
        tenant_id: bot_tenant_id,
        user_id: Some(&user_id),
        channel_type: &channel,
        code: &code,
        method: &method.to_string(),
        channel_user_id: None,
        sender_name: None,
        expires_at: &expires_at.to_rfc3339(),
    };
    db.create_link_state(&params).await?;
    let expires_at_str = expires_at.to_rfc3339();

    info!(
        channel = %channel,
        method = %method,
        user_id = %user_id,
        "Initiated channel linking"
    );

    // QR only for deep-link channels — OAuth flows redirect in the same browser.
    let qr_svg = match method {
        LinkingMethod::DeepLink => qr_svg_for(&linking_url),
        LinkingMethod::OAuth => None,
    };

    let response = LinkInitResponse {
        channel: channel_type.to_string(),
        method: method.to_string(),
        code: match method {
            LinkingMethod::DeepLink => Some(code),
            LinkingMethod::OAuth => None,
        },
        linking_url,
        expires_at: expires_at_str,
        qr_svg,
    };

    Ok((StatusCode::OK, Json(json!(response))))
}

/// GET /api/messaging/link/callback/:channel
///
/// The provider's redirect after an OAuth link's authorize step.
///
/// The identity comes only from the provider's code exchange. The link code
/// proves which Dravr account is linking, never which channel identity: an
/// id taken from the query string would let any holder of their own code bind
/// someone else's Slack or Discord id to their account, and every later DM
/// from that id would then run as theirs (carnet#1577).
///
/// The link completes only for the account that started it (carnet#1580): in
/// a browser signed in as that account. See [`oauth_link`].
///
/// The link state is checked before the provider is called, so a stale,
/// unknown, cross-channel or foreign code costs no exchange.
pub(crate) async fn link_callback(
    State(resources): State<Arc<ServerContext>>,
    Extension(adapters): Extension<Arc<dyn ChannelAdapterFactory>>,
    Path(channel): Path<String>,
    Query(query): Query<LinkCallbackQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    // Validate channel type early (reject unknown channels before DB operations)
    ChannelType::from_str(&channel)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {channel}")))?;

    let state_code = query
        .state
        .as_deref()
        .ok_or_else(|| AppError::invalid_input("Missing state parameter with linking code"))?;

    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let pending = pending_oauth_link(db, state_code, &channel).await?;

    let oauth_code = query.code.as_deref().ok_or_else(|| {
        AppError::invalid_input("Callback carried no OAuth code, so there is no identity to link.")
    })?;
    require_starter(signed_in_account(&resources, &headers).await?, &pending)?;

    let linked = complete_oauth_link(
        &resources,
        adapters.as_ref(),
        &channel,
        state_code,
        oauth_code,
        &pending,
    )
    .await?;
    Ok((StatusCode::OK, Json(linked)).into_response())
}

/// GET /api/messaging/links
///
/// Lists all linked channels for the authenticated user.
///
/// Authorized by `user_id = auth.user_id` across tenants, not by the caller's
/// tenant: a link made through the deployment bot is stored under the bot's
/// tenant (ingress looks the sender up with `get_channel_link(bot_tenant, ..)`),
/// while the athlete lives in their own. Each row names the person it belongs
/// to and the id comes from the verified session, so only the caller's own
/// links are ever returned.
///
/// Reached by an account that owes the legal acceptance (carnet#1081): it
/// names the channels the exempt unlink takes.
pub(crate) async fn list_channel_links(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let auth = extract_auth_owing_terms(&headers, &resources).await?;
    let tenant_id = resolve_tenant_id(&auth, &resources).await?;
    let user_id = auth.user_id.to_string();

    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let links = db.list_channel_links_for_user(&user_id).await?;

    let response: Vec<ChannelLinkResponse> = links
        .iter()
        .map(|link| ChannelLinkResponse {
            channel: link["channel_type"].as_str().unwrap_or_default().to_owned(),
            channel_user_id: link["channel_user_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            display_name: link["display_name"].as_str().map(String::from),
            linked_at: link["linked_at"].as_str().unwrap_or_default().to_owned(),
        })
        .collect();

    Ok((
        StatusCode::OK,
        Json(json!({
            "tenant_id": tenant_id,
            "links": response
        })),
    ))
}

/// DELETE /api/messaging/links/:channel
///
/// Unlinks a channel for the authenticated user.
/// Reached by an account that owes the legal acceptance (carnet#1081).
///
/// Authorized the way [`list_channel_links`] is: by `user_id = auth.user_id`,
/// across the tenants that hold the caller's links. Every link of this channel
/// that names the caller is removed, each under the tenant that stores it —
/// the athlete asked to be unlinked from the channel, not from one bot's copy.
/// Another user's rows are never reachable: the lookup is keyed on the
/// session's own user id.
pub(crate) async fn delete_channel_link(
    State(resources): State<Arc<ServerContext>>,
    Path(channel): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let auth = extract_auth_owing_terms(&headers, &resources).await?;
    let user_id = auth.user_id.to_string();

    let channel_type = ChannelType::from_str(&channel)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {channel}")))?;

    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let mut deleted = false;
    for link in db.list_channel_links_for_user(&user_id).await? {
        if link.get("channel_type").and_then(Value::as_str) != Some(channel.as_str()) {
            continue;
        }
        let tenant_id = link
            .get("tenant_id")
            .and_then(Value::as_str)
            .and_then(|raw| TenantId::parse_str(raw).ok())
            .ok_or_else(|| AppError::internal("Channel link carries no valid tenant_id"))?;
        deleted |= db
            .delete_channel_link(tenant_id, &user_id, &channel)
            .await?;
    }

    if !deleted {
        return Err(MessagingError::ChannelNotLinked {
            channel: channel_type.to_string(),
        }
        .into());
    }

    info!(
        channel = %channel,
        user_id = %user_id,
        "Channel unlinked"
    );

    Ok((
        StatusCode::OK,
        Json(json!({
            "status": "unlinked",
            "channel": channel_type.to_string()
        })),
    ))
}

// ════════════════════════════════════════════════════════════════
// Webhook-Initiated Channel Linking (HTML pages, no auth required)
// ════════════════════════════════════════════════════════════════

/// Form data submitted from the channel link login/register page
#[derive(Deserialize)]
pub(crate) struct ChannelLinkAuthForm {
    /// The link code from the hidden form field
    pub code: String,
    /// Email address
    pub email: String,
    /// Password
    pub password: SecretString,
    /// "login" or "register"
    pub action: String,
    /// Display name (only for registration)
    pub display_name: Option<String>,
    /// The form's legal box: `yes` when the Terms, the Privacy Policy and
    /// the 16+ confirmation were ticked. Required for registration, and for a
    /// sign-in whose active account owes the acceptance
    #[serde(default)]
    pub legal_accept: Option<String>,
    /// The Terms of Service version the page showed
    #[serde(default)]
    pub terms_version: Option<String>,
    /// The Privacy Policy version the page showed
    #[serde(default)]
    pub privacy_version: Option<String>,
}

impl fmt::Debug for ChannelLinkAuthForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelLinkAuthForm")
            .field("code", &"[REDACTED]")
            .field("email", &self.email)
            .field("password", &self.password)
            .field("action", &self.action)
            .field("display_name", &self.display_name)
            .field("legal_accept", &self.legal_accept)
            .field("terms_version", &self.terms_version)
            .field("privacy_version", &self.privacy_version)
            .finish()
    }
}

/// GET /messaging/link/:code
///
/// Renders the login/register page for a webhook-initiated channel link.
/// Public endpoint, no authentication required.
pub(crate) async fn channel_link_page(
    State(resources): State<Arc<ServerContext>>,
    Path(code): Path<String>,
) -> impl IntoResponse {
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();

    let Some(link_state) = db.get_link_state(&code).await.ok().flatten() else {
        return templates::render_link_error_page(LINK_EXPIRED).into_response();
    };

    let channel = link_state["channel_type"].as_str().unwrap_or("messaging");
    let sender_name = link_state["sender_name"].as_str();

    templates::render_link_login_page(
        &resources.mcp.messaging_strings_registry,
        channel,
        sender_name,
        &code,
        None,
    )
    .into_response()
}

/// POST /messaging/link/auth
///
/// Handles login or registration from the channel link page.
/// On success, renders the page that names the chat account and asks before
/// linking it ([`channel_link_confirm`]); nothing is linked yet.
/// On failure, re-renders the login page with an error message.
pub(crate) async fn channel_link_auth(
    State(resources): State<Arc<ServerContext>>,
    peer: PeerAddress,
    headers: HeaderMap,
    Form(form): Form<ChannelLinkAuthForm>,
) -> impl IntoResponse {
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();

    // Validate the link code is still valid
    let Some(link_state) = db.get_link_state(&form.code).await.ok().flatten() else {
        return templates::render_link_error_page(LINK_EXPIRED).into_response();
    };

    let channel = link_state["channel_type"]
        .as_str()
        .unwrap_or("messaging")
        .to_owned();
    let sender_name = link_state["sender_name"].as_str();
    let channel_user_id = link_state["channel_user_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let tenant_id_str = link_state["tenant_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let Ok(tenant_id) = TenantId::parse_str(&tenant_id_str) else {
        return templates::render_link_error_page("Internal error: invalid tenant").into_response();
    };

    // Authenticate or register
    let limiter = &resources.auth.oauth2_rate_limiter;
    let client = peer.0.map(|peer| limiter.client_address(peer, &headers));
    let resolved = resolve_user_from_form(&resources, &form, client).await;
    let (user_id, user_status) = match resolved {
        Ok(resolved) => resolved,
        Err(msg) => {
            return templates::render_link_login_page(
                &resources.mcp.messaging_strings_registry,
                &channel,
                sender_name,
                &form.code,
                Some(&msg),
            )
            .into_response();
        }
    };

    // For login (existing user), verify the bot that issued this code serves
    // them (see `bot_serves_user`), then take the Terms they owe. For
    // register (new user), skip — they were just created with the box
    // recorded, and have no tenants yet.
    if form.action != "register" {
        let serves = match bot_serves_user(&resources, user_id, tenant_id, &channel).await {
            Ok(serves) => serves,
            Err(e) => {
                error!(error = %e, "Failed to check the bot's reach during link auth");
                return templates::render_link_error_page(LINK_FAULT).into_response();
            }
        };

        if !serves {
            warn!(
                user_id = %user_id,
                tenant_id = %tenant_id,
                "Channel's bot does not serve this user"
            );
            return templates::render_link_login_page(
                &resources.mcp.messaging_strings_registry,
                &channel,
                sender_name,
                &form.code,
                Some("Cannot link to this channel. Your account does not belong to this organization."),
            )
            .into_response();
        }

        // An active account that owes the Terms ticks the box here, and it
        // is recorded before the link is made (carnet#1081).
        if let Err(msg) = accept_owed_terms(&resources, &form, user_id, user_status).await {
            return templates::render_link_login_page(
                &resources.mcp.messaging_strings_registry,
                &channel,
                sender_name,
                &form.code,
                Some(&msg),
            )
            .into_response();
        }
    }

    // Signing in links nothing: whoever sent this link chose the chat account
    // it names, so the athlete is shown that account and asked first.
    confirm_page(
        &resources,
        user_id,
        &form,
        &channel,
        &channel_user_id,
        sender_name,
    )
}

/// The page asking a signed-in athlete whether the chat account is theirs.
fn confirm_page(
    resources: &ServerContext,
    user_id: Uuid,
    form: &ChannelLinkAuthForm,
    channel: &str,
    channel_user_id: &str,
    sender_name: Option<&str>,
) -> Response {
    match mint_chat_link_confirm_token(user_id, &form.code, &resources.auth.admin_jwt_secret) {
        Ok(token) => uncached(templates::render_link_confirm_page(
            channel,
            sender_name,
            channel_user_id,
            &form.email,
            &token,
        )),
        Err(e) => {
            error!(error = %e, "Failed to mint the link page's confirmation");
            templates::render_link_error_page(LINK_FAULT).into_response()
        }
    }
}

/// `page`, kept out of every cache: it carries a live token.
fn uncached(page: Html<String>) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], page).into_response()
}

/// The confirmation the link page posts once the athlete has signed in
#[derive(Deserialize)]
pub(crate) struct ChannelLinkConfirmForm {
    /// Who signed in, and for which link code, signed by [`channel_link_auth`]
    token: String,
}

impl fmt::Debug for ChannelLinkConfirmForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelLinkConfirmForm")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// POST /messaging/link/confirm
///
/// Links the chat account a link code names to the Dravr account that signed
/// in for it, once the athlete has confirmed both. The account comes from the
/// signed token alone, and the code is spent by the link.
pub(crate) async fn channel_link_confirm(
    State(resources): State<Arc<ServerContext>>,
    Form(form): Form<ChannelLinkConfirmForm>,
) -> Response {
    match confirm_link(&resources, &form.token).await {
        Ok((channel, status)) => {
            templates::render_link_success_page(&channel, status).into_response()
        }
        Err(refusal) => templates::render_link_error_page(refusal).into_response(),
    }
}

/// Make the link a confirmation token names, returning its channel and the
/// account's status. A link that is not made returns the error page's text.
async fn confirm_link(
    resources: &ServerContext,
    token: &str,
) -> Result<(String, UserStatus), &'static str> {
    let (user_id, code) = verify_chat_link_confirm_token(token, &resources.auth.admin_jwt_secret)
        .map_err(|e| {
        warn!(error = %e, "Refused a chat link confirmation");
        LINK_EXPIRED
    })?;
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let link_state = db
        .get_link_state(&code)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to read the link state of a confirmation");
            LINK_FAULT
        })?
        .ok_or(LINK_EXPIRED)?;
    let field = |name: &str| link_state[name].as_str().ok_or(LINK_FAULT);
    let channel = field("channel_type")?;
    let channel_user_id = field("channel_user_id")?;
    let tenant_id = TenantId::parse_str(field("tenant_id")?).map_err(|_| LINK_FAULT)?;
    let status = resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to read the account of a link confirmation");
            LINK_FAULT
        })?
        .ok_or(LINK_EXPIRED)?
        .user_status;
    complete_link_and_respond(
        db,
        &code,
        user_id,
        tenant_id,
        channel,
        channel_user_id,
        link_state["sender_name"].as_str(),
    )
    .await?;
    Ok((channel.to_owned(), status))
}

/// Whether the bot that issued a link code — the config `channel` holds under
/// `bot_tenant_id`, the tenant the link state and the link itself are stored
/// under — may link `user_id`.
///
/// A bot serves the members of the tenant that owns it, and every user whose
/// own tenant it serves per `MessagingRepository::resolve_channel_config`: the
/// tenant's own config for the channel when it has one, otherwise the
/// deployment's platform-scope bot. That is the rule Settings offers channels
/// and issues codes by, so an athlete in a personal tenant links through the
/// deployment bot here exactly as through the in-chat OTP flow — the link is
/// stored under the bot's tenant and names the athlete. A bot a tenant keeps
/// to itself serves no one outside that tenant.
async fn bot_serves_user(
    resources: &ServerContext,
    user_id: Uuid,
    bot_tenant_id: TenantId,
    channel: &str,
) -> Result<bool, AppError> {
    let tenants: &dyn TenantRepository = resources.common.repos.tenants.as_ref();
    if tenants
        .get_user_role(user_id, bot_tenant_id)
        .await?
        .is_some()
    {
        return Ok(true);
    }
    let messaging: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    for tenant in tenants.list_for_user(user_id).await? {
        let serving = messaging.resolve_channel_config(tenant.id, channel).await?;
        let serving_tenant = serving
            .as_ref()
            .and_then(|config| config.get("tenant_id"))
            .and_then(Value::as_str)
            .and_then(|raw| TenantId::parse_str(raw).ok());
        if serving_tenant == Some(bot_tenant_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Complete the link state and create the permanent channel link, or return
/// the words the error page says why it could not be made in
async fn complete_link_and_respond(
    db: &dyn MessagingRepository,
    code: &str,
    user_id: Uuid,
    tenant_id: TenantId,
    channel: &str,
    channel_user_id: &str,
    sender_name: Option<&str>,
) -> Result<(), &'static str> {
    let user_id_str = user_id.to_string();

    // Complete the link state (set user_id, mark used)
    if let Err(e) = db.complete_link_state(code, &user_id_str).await {
        warn!(error = %e, user_id = %user_id_str, channel = %channel, "Failed to complete link state");
        return Err("This link has already been used or has expired. Please request a new link.");
    }

    // Create the permanent channel link
    let link_id = Uuid::new_v4().to_string();
    let link_params = CreateChannelLinkParams {
        id: &link_id,
        tenant_id,
        user_id: &user_id_str,
        channel_type: channel,
        channel_user_id,
        display_name: sender_name,
    };

    if let Err(e) = db.create_channel_link(&link_params).await {
        warn!(error = %e, "Failed to create channel link after auth");
        return Err("This channel identity is already linked to an account.");
    }

    info!(
        channel = %channel,
        user_id = %user_id_str,
        channel_user_id = %channel_user_id,
        "Channel linked via webhook-initiated auth flow"
    );

    Ok(())
}

/// Exchange an OAuth authorization code for the sender's id on that platform.
///
/// The provider is the only party that knows who just authorised, so this is
/// the callback's only source of the channel identity.
///
/// Identity only: the token is used once to read the id and never stored. We are
/// not acting on the user's behalf on Slack or Discord, so keeping a credential
/// that would let us would be holding risk with no purpose.
///
/// # Errors
///
/// Returns `AppError` when the channel is not an OAuth channel, its credentials
/// are missing, or the provider rejects the exchange. The message never carries
/// the provider's raw body — a rejected exchange can echo the client secret back.
async fn exchange_oauth_identity(
    resources: &Arc<ServerContext>,
    adapters: &dyn ChannelAdapterFactory,
    channel: &str,
    tenant_id: TenantId,
    oauth_code: &str,
) -> Result<ProviderIdentity, AppError> {
    let channel_type = ChannelType::from_str(channel)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {channel}")))?;

    // `tenant_id` comes from the link state our own `state` code keys, which
    // the caller has already resolved. The provider's `oauth_code` is not a
    // key we issued: a link state looked up by it never matches, so it would
    // reject every OAuth link as "invalid or expired".
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let config = db
        .get_channel_config(tenant_id, channel)
        .await?
        .ok_or_else(|| AppError::internal("Channel is not configured"))?;

    let client_id = config
        .get("api_key")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::internal("Channel has no OAuth client id"))?;
    let client_secret = config
        .get("api_secret")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::internal("Channel has no OAuth client secret"))?;

    let base_url = &resources.common.config.base_url;
    let redirect_uri = format!("{base_url}/api/messaging/link/callback/{channel_type}");

    // The production factory names no origin, so the exchange goes to the
    // provider's own host. A test context's names one of its own, so a
    // route-driven test never posts its fixture client secret to the real
    // one (carnet#1615).
    let api_origin = adapters.destination_api_base(channel_type);
    let (token_url, identity_url) = oauth_endpoints(channel_type, api_origin.as_deref())?;

    exchange_code_for_identity(
        &token_url,
        &identity_url,
        client_id,
        client_secret,
        oauth_code,
        &redirect_uri,
        channel,
    )
    .await
}

/// Discord's own origin, where an `OAuth2` link is exchanged.
const DISCORD_API_ORIGIN: &str = "https://discord.com";

/// The token and identity endpoints for an OAuth channel, on `api_origin`
/// when the caller names one and on the provider's own host otherwise.
///
/// The origin is what the server context's adapter factory answers for the
/// channel ([`ChannelAdapterFactory::destination_api_base`]): `None` from
/// the production factory, an origin of its own from a test context's. The
/// paths are the provider's either way.
///
/// # Errors
///
/// Returns `AppError` for a channel that does not link by OAuth.
pub fn oauth_endpoints(
    channel_type: ChannelType,
    api_origin: Option<&str>,
) -> Result<(String, String), AppError> {
    match channel_type {
        ChannelType::Slack => {
            let origin = api_origin.unwrap_or(SLACK_API_ORIGIN);
            Ok((
                format!("{origin}/api/openid.connect.token"),
                format!("{origin}/api/openid.connect.userInfo"),
            ))
        }
        ChannelType::Discord => {
            let origin = api_origin.unwrap_or(DISCORD_API_ORIGIN);
            Ok((
                format!("{origin}/api/oauth2/token"),
                format!("{origin}/api/users/@me"),
            ))
        }
        other => Err(AppError::invalid_input(format!(
            "{other} does not link by OAuth"
        ))),
    }
}

/// Who the provider says just authorised: their stable id on that platform and,
/// when the provider gives one, the name they go by there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderIdentity {
    /// Stable user id: Slack `OpenID` Connect `sub`, Discord `id`.
    pub id: String,
    /// Slack `name`; Discord `global_name`, else `username`.
    pub display_name: Option<String>,
}

/// Exchange an authorization code for the sender's identity against the given
/// endpoints.
///
/// Takes the endpoints as parameters rather than deriving them, which is what
/// makes the round trip testable: the production caller passes the real Slack or
/// Discord `URLs`, and a test passes a local stub speaking the same shapes. That
/// covers the parts most likely to be wrong — form encoding, bearer auth, the
/// `sub`-or-`id` extraction, and every failure branch — without needing real
/// OAuth apps.
///
/// # Errors
///
/// Returns `AppError` when the request fails, the response is not JSON, the
/// provider returns no `access_token`, or the identity carries no user id. The
/// message never includes the provider's body — a rejected exchange echoes back
/// parameters that include the client secret.
pub async fn exchange_code_for_identity(
    token_url: &str,
    identity_url: &str,
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
    channel: &str,
) -> Result<ProviderIdentity, AppError> {
    // The bounded OAuth client: a provider that stalls must not hold the
    // athlete's link request open with no end.
    let client = oauth_client()?;
    let token_response = client
        .post(token_url)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri),
        ])
        .send()
        .await
        .map_err(|e| {
            warn!(error = %e, channel = %channel, "OAuth token exchange request failed");
            AppError::internal("Could not complete the OAuth exchange")
        })?;

    let token_json: Value = token_response.json().await.map_err(|e| {
        warn!(error = %e, channel = %channel, "OAuth token response was not JSON");
        AppError::internal("Could not complete the OAuth exchange")
    })?;

    let access_token = token_json
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            // Deliberately not logging the body: a rejected exchange echoes back
            // parameters that can include the client secret.
            warn!(channel = %channel, "OAuth token response carried no access_token");
            AppError::internal("The OAuth provider rejected the exchange")
        })?;

    let identity: Value = client
        .get(identity_url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| {
            warn!(error = %e, channel = %channel, "identity lookup failed");
            AppError::internal("Could not read the account identity")
        })?
        .json()
        .await
        .map_err(|e| {
            warn!(error = %e, channel = %channel, "identity response was not JSON");
            AppError::internal("Could not read the account identity")
        })?;

    // Slack OIDC returns the stable user id as `sub`; Discord returns `id`.
    let id = identity
        .get("sub")
        .or_else(|| identity.get("id"))
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            warn!(channel = %channel, "identity response carried no user id");
            AppError::internal("Could not read the account identity")
        })?;

    // Slack OIDC names the user `name`; Discord's `global_name` is the display
    // name and may be null, with `username` always present.
    let display_name = ["name", "global_name", "username"]
        .iter()
        .find_map(|key| identity.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned);

    Ok(ProviderIdentity { id, display_name })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENTINEL: &str = "sentinel-link-secret-9c1e";

    #[test]
    fn link_callback_query_debug_hides_state_and_code() {
        let query = LinkCallbackQuery {
            state: Some(format!("{SENTINEL}-state")),
            code: Some(format!("{SENTINEL}-code")),
        };
        let printed = format!("{query:?}");
        assert!(!printed.contains(SENTINEL), "{printed}");
        assert!(printed.contains("LinkCallbackQuery"), "{printed}");
    }

    #[test]
    fn link_init_response_debug_hides_code_link_and_qr() {
        let response = LinkInitResponse {
            channel: "telegram".to_owned(),
            method: "deep_link".to_owned(),
            code: Some(SENTINEL.to_owned()),
            linking_url: format!("https://t.me/bot?start={SENTINEL}"),
            expires_at: "2026-01-01T00:00:00Z".to_owned(),
            qr_svg: Some(format!("<svg><desc>{SENTINEL}</desc></svg>")),
        };
        let printed = format!("{response:?}");
        assert!(!printed.contains(SENTINEL), "{printed}");
        assert!(printed.contains("LinkInitResponse"), "{printed}");
    }

    #[test]
    fn channel_link_auth_form_debug_hides_code_and_password() {
        let form = ChannelLinkAuthForm {
            code: format!("{SENTINEL}-code"),
            email: "athlete@example.com".to_owned(),
            password: SecretString::from(format!("{SENTINEL}-password")),
            action: "login".to_owned(),
            display_name: None,
            legal_accept: None,
            terms_version: None,
            privacy_version: None,
        };
        let printed = format!("{form:?}");
        assert!(!printed.contains(SENTINEL), "{printed}");
        assert!(printed.contains("ChannelLinkAuthForm"), "{printed}");
    }
}
