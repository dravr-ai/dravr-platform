// ABOUTME: Webhook ingress handler for multi-channel messaging gateway
// ABOUTME: HTTP wiring layer that delegates business logic to services::messaging_ingress
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Extension;
use axum::Json;
use dravr_canot::channel::MessagingChannel;
use pierre_core::constant_time::matches_configured_secret;
use pierre_core::models::messaging::{
    ChannelType, InboundReaction, IncomingMessage, SenderIdentityChange,
};
use pierre_core::models::TenantId;
use pierre_database::backends::MessagingRepository;
use pierre_middleware::redaction::mask_recipient;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{json, Value};
use std::str::FromStr;
use std::sync::Arc;
use tracing::{debug, error, field, info, warn, Span};

use crate::mcp::resources::ServerContext;
use crate::services::channel_bot::{config_discord_key, is_platform_scope};
use crate::services::messaging_ingress;
use crate::services::messaging_ingress::reactions;
use crate::services::messaging_ingress::window_failure::{
    self, WindowFailure, WHATSAPP_REENGAGEMENT_REQUIRED,
};
use pierre_core::errors::AppError;
use pierre_services::channel_adapters::ChannelAdapterFactory;

/// Result of tenant-aware webhook verification
struct WebhookVerification {
    /// Resolved tenant from the matching channel config
    tenant_id: TenantId,
    /// Channel type resolved from URL path
    channel_type: ChannelType,
    /// Adapter constructed from the matching config
    adapter: Arc<dyn MessagingChannel>,
    /// Parsed inbound messages
    messages: Vec<IncomingMessage>,
    /// Emoji reactions parsed from the same verified body. Always empty for a
    /// channel whose descriptor delivers none.
    reactions: Vec<InboundReaction>,
    /// Users the platform now names by another identifier, parsed from the
    /// same verified body. Always empty for a channel that announces none.
    identity_changes: Vec<SenderIdentityChange>,
}

/// Query parameters for Meta webhook verification (GET request)
///
/// Meta platforms (Messenger, `WhatsApp`) send a GET request with these params
/// when you configure the webhook URL in the App Dashboard. The server must
/// validate `hub.verify_token` and echo back `hub.challenge` as plain text.
#[derive(Debug, Deserialize)]
pub struct MetaVerifyQuery {
    /// Must be `"subscribe"`
    #[serde(rename = "hub.mode")]
    pub mode: String,
    /// Random string that must be echoed back as the response body
    #[serde(rename = "hub.challenge")]
    pub challenge: String,
    /// Token configured in the Meta App Dashboard — must match our stored verify token
    #[serde(rename = "hub.verify_token")]
    pub verify_token: SecretString,
}

/// The channel a webhook path segment names, whatever its letter case.
fn webhook_channel(segment: &str) -> Result<ChannelType, AppError> {
    ChannelType::from_str(segment)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {segment}")))
}

/// Handle Meta webhook verification (GET request)
///
/// Meta sends `GET /webhook?hub.mode=subscribe&hub.verify_token=TOKEN&hub.challenge=CHALLENGE`
/// when configuring the webhook URL. We validate the verify token against the channel's
/// stored `verify_token` and echo `hub.challenge` back as plain text to confirm ownership.
/// A channel with no stored `verify_token` refuses the handshake: its `webhook_secret`
/// signs inbound payloads and never stands in for the token.
///
/// Supports both Messenger and `WhatsApp` channels.
///
/// # Errors
/// Returns an error when `hub.mode` isn't `subscribe`, the path names no
/// channel, no channel config exists for it, none of them stores a verify
/// token, or the presented verify token matches none of them.
pub async fn verify_webhook(
    State(resources): State<Arc<ServerContext>>,
    Path(channel): Path<String>,
    Query(query): Query<MetaVerifyQuery>,
) -> Result<impl IntoResponse, AppError> {
    if query.mode != "subscribe" {
        return Err(AppError::invalid_input(format!(
            "Expected hub.mode=subscribe, got: {}",
            query.mode
        )));
    }

    let channel = webhook_channel(&channel)?.to_string();
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let configs = db.get_configs_by_channel_type(&channel).await?;

    if configs.is_empty() {
        return Err(AppError::auth_invalid(format!(
            "No active channel configuration for {channel}"
        )));
    }

    // Only a stored verify token is ever compared. The channel's
    // `webhook_secret` is the Meta app secret, the HMAC key every inbound
    // payload is signed with, and `hub.verify_token` travels in the URL: it
    // never stands in for a missing verify token. A stored token that is blank
    // matches nothing, a request carrying no token included
    // (`matches_configured_secret`).
    let stored_tokens: Vec<&str> = configs
        .iter()
        .filter_map(|config| config.get("verify_token").and_then(Value::as_str))
        .collect();

    if stored_tokens.is_empty() {
        warn!(
            channel = %channel,
            configs = configs.len(),
            "Meta webhook verification refused: no verify_token is configured for this channel"
        );
        return Err(AppError::auth_invalid(format!(
            "No webhook verify token is configured for {channel}"
        )));
    }

    let token_matches = stored_tokens.iter().any(|expected| {
        matches_configured_secret(
            expected.as_bytes(),
            query.verify_token.expose_secret().as_bytes(),
        )
    });

    if !token_matches {
        warn!(
            channel = %channel,
            "Meta webhook verification failed: verify_token mismatch"
        );
        return Err(AppError::auth_invalid(
            "Webhook verify token does not match",
        ));
    }

    info!(
        channel = %channel,
        "Meta webhook verification successful"
    );

    // Echo challenge as plain text (Meta requires exactly this)
    Ok((StatusCode::OK, query.challenge))
}

/// Handle an inbound webhook from a messaging channel
///
/// Flow:
/// 1. Verify signature and resolve tenant (synchronous, fast)
/// 2. Persist inbound messages (synchronous, fast)
/// 3. Return HTTP 200 immediately
/// 4. Spawn background tasks for LLM dispatch + outbound response
///
/// The `#[instrument]` span is the root span for every messaging turn —
/// `dispatch_and_respond` and the chat pipeline inherit it via
/// `in_current_span` on the spawned task, so structured fields
/// (`channel`, `tenant_id`, `message_count`) propagate to every log line
/// emitted while the turn is in flight.
///
/// # Errors
/// Returns an error when the path names no channel, the webhook signature
/// verifies against no channel config (or matches several workspaces and
/// nothing says which one it is for) or the payload can't be parsed.
#[tracing::instrument(
    skip_all,
    fields(
        channel = %channel,
        tenant_id = field::Empty,
        message_count = field::Empty,
    )
)]
pub async fn handle_webhook(
    State(resources): State<Arc<ServerContext>>,
    Extension(adapters): Extension<Arc<dyn ChannelAdapterFactory>>,
    Path(channel): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, AppError> {
    let channel = webhook_channel(&channel)?.to_string();

    // Slack retries webhooks after 3 seconds with X-Slack-Retry-Num header.
    // DB idempotency prevents duplicates, but rejecting retries early avoids
    // redundant signature verification and DB lookups.
    if channel == "slack" && headers.get("x-slack-retry-num").is_some() {
        let retry_num = headers
            .get("x-slack-retry-num")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("?");
        debug!(retry_num, "Acknowledging Slack retry without reprocessing");
        return Ok((
            StatusCode::OK,
            Json(json!({ "status": "ok", "slack_retry_acknowledged": true })),
        ));
    }

    // Slack url_verification must be handled before signature verification.
    // Slack sends this challenge when the admin first configures the Events URL,
    // potentially before the channel config is saved in Pierre's DB.
    if channel == "slack" {
        if let Some(handshake) = detect_handshake_response(&channel, &body) {
            return Ok((StatusCode::OK, Json(handshake)));
        }
    }

    ingest(&resources, adapters.as_ref(), &channel, &headers, &body).await
}

/// Verify `body` against `channel`'s tenant configs, persist the messages it
/// carries, apply its reactions and hand each turn to the runner — everything
/// a webhook does once its channel's own preliminaries are answered.
///
/// The Slack interactivity endpoint ingests a tapped button standing for the
/// athlete's own words here too (carnet#829): canot reads a `block_actions`
/// payload as the message its `action_id` spells, so the tap reaches the
/// athlete's turn exactly as the message would.
///
/// # Errors
///
/// Returns the verification refusal when no tenant's config verifies the
/// body, or several do and nothing says which one it is for, and the parse
/// error when it carries no payload the channel's adapter reads.
pub(crate) async fn ingest(
    resources: &Arc<ServerContext>,
    adapters: &dyn ChannelAdapterFactory,
    channel: &str,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let verification = parse_and_verify(resources, adapters, channel, headers, body).await?;

    // Populate the parent span so downstream log lines (including those
    // emitted from the spawned dispatch task via `in_current_span`) carry
    // these identifiers without each callee needing to repeat them.
    let span = Span::current();
    span.record("tenant_id", field::display(&verification.tenant_id));
    span.record("message_count", verification.messages.len());

    info!(
        channel = %channel,
        tenant_id = %verification.tenant_id,
        message_count = verification.messages.len(),
        "Processed inbound webhook"
    );

    // Surface Meta `WhatsApp` delivery-status callbacks (sent/delivered/read/failed).
    // These arrive under `value.statuses[]`, which the channel adapter's `receive`
    // drops (it parses only inbound messages), so a FAILED async push — a
    // backfill-ready notice or reconnect nudge that Meta accepted but never
    // delivered — was previously invisible (a silent `message_count=0` webhook).
    // A proactive notice Meta failed for its closed 24-hour window (131047) is
    // written into the athlete's conversation instead (carnet#1672).
    for status in log_whatsapp_delivery_statuses(channel, body) {
        if let Some(failure) = status.window_failure() {
            window_failure::redeliver_in_app(resources, verification.tenant_id, failure).await;
        }
    }

    // An athlete the platform now names by another identifier is moved onto
    // it first, so a message under the new id in this same body finds their
    // link (carnet#1688).
    messaging_ingress::apply_identity_changes(
        resources,
        verification.tenant_id,
        channel,
        &verification.identity_changes,
    )
    .await;

    // Persist messages synchronously and collect pending dispatches for background processing
    let (stored_count, pending_dispatches) = messaging_ingress::persist_inbound(
        resources,
        channel,
        verification.tenant_id,
        verification.channel_type,
        &verification.adapter,
        &verification.messages,
        adapters.status_api_base().as_deref(),
    )
    .await;

    let message_count = verification.messages.len();

    // Handle platform-specific handshake responses (Slack url_verification, Discord PING)
    if verification.messages.is_empty() {
        if let Some(handshake) = detect_handshake_response(channel, body) {
            return Ok((StatusCode::OK, Json(handshake)));
        }
    }

    // Reactions are rated against messages already sent, so they resolve
    // against the database this webhook just read — no LLM turn, no reply.
    // Applied before the dispatch spawn so a payload carrying only reactions
    // finishes its work inside the request.
    if !verification.reactions.is_empty() {
        reactions::apply_reactions(resources, verification.tenant_id, &verification.reactions)
            .await;
    }

    // Each turn is recorded and handed to the runner before the 200 below
    // lands: in-process it is claimed and spawned through `common.turns`, on
    // GCP it is enqueued on Cloud Tasks and runs inside the request Cloud
    // Tasks delivers — a request Cloud Run waits for, which a detached task
    // never was (registre#126). The webhook's own span rides along so every
    // log line of the turn carries the same `turn_id`, `channel` and
    // `tenant_id` fields.
    for dispatch in pending_dispatches {
        messaging_ingress::start_turn(resources, dispatch).await;
    }

    Ok((
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "messages_received": message_count,
            "messages_stored": stored_count
        })),
    ))
}

/// Detect platform-specific handshake payloads that require a non-generic response
///
/// Slack `url_verification`: must echo the `challenge` value back.
/// Discord PING (interaction type 1): must respond with `{"type": 1}` (PONG).
fn detect_handshake_response(channel: &str, body: &Bytes) -> Option<Value> {
    let payload: Value = serde_json::from_slice(body).ok()?;

    match channel {
        "slack" => {
            if payload.get("type").and_then(Value::as_str) == Some("url_verification") {
                let challenge = payload.get("challenge")?.as_str()?;
                info!(
                    channel = "slack",
                    "Responding to Slack url_verification challenge"
                );
                return Some(json!({ "challenge": challenge }));
            }
            None
        }
        "discord" => {
            if payload.get("type").and_then(Value::as_u64) == Some(1) {
                info!(channel = "discord", "Responding to Discord PING with PONG");
                return Some(json!({ "type": 1 }));
            }
            None
        }
        _ => None,
    }
}

/// A Meta `WhatsApp` delivery-status callback (`sent` / `delivered` / `read` /
/// `failed`).
///
/// Meta posts these to the same webhook as inbound messages but under
/// `value.statuses[]` rather than `value.messages[]`, so the channel adapter's
/// `receive` — which only extracts inbound user messages — silently drops them.
/// Surfacing them makes a failed async push (backfill-ready notice, reconnect
/// nudge) VISIBLE instead of a `message_count=0` no-op webhook, and lets a
/// proactive notice Meta refused for its closed window reach the app
/// ([`Self::window_failure`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsappDeliveryStatus {
    /// `sent` | `delivered` | `read` | `failed`.
    pub status: String,
    /// The recipient's `WhatsApp` id — the phone number (`recipient_id`), or
    /// the business-scoped user id (`recipient_user_id`) when Meta omits the
    /// phone number for a reply sent to a BSUID. Masked at log time.
    pub recipient_id: String,
    /// Meta's `wamid` for the message this status refers to.
    pub message_id: String,
    /// Meta error code, present only when `status == "failed"` (e.g. `131047`
    /// re-engagement / out-of-24h-window).
    pub error_code: Option<i64>,
    /// Human-readable Meta error title, present only on `failed`.
    pub error_title: Option<String>,
}

impl WhatsappDeliveryStatus {
    /// The failure this status reports when it is Meta's refusal of a
    /// free-form message sent outside the recipient's 24-hour window
    /// ([`WHATSAPP_REENGAGEMENT_REQUIRED`]); `None` for any other status or
    /// error.
    #[must_use]
    pub(crate) fn window_failure(&self) -> Option<WindowFailure<'_>> {
        (self.status == "failed" && self.error_code == Some(WHATSAPP_REENGAGEMENT_REQUIRED)).then(
            || WindowFailure {
                recipient_id: &self.recipient_id,
                message_id: &self.message_id,
            },
        )
    }
}

/// Parse Meta `WhatsApp` `value.statuses[]` delivery receipts from a raw webhook
/// body. Returns an empty vec for inbound-message webhooks, non-`WhatsApp`
/// payloads, or unparseable bodies.
#[must_use]
pub fn parse_whatsapp_delivery_statuses(body: &[u8]) -> Vec<WhatsappDeliveryStatus> {
    let Ok(payload) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in payload
        .get("entry")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for change in entry
            .get("changes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(statuses) = change.pointer("/value/statuses").and_then(Value::as_array) else {
                continue;
            };
            for s in statuses {
                let err = s
                    .get("errors")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first());
                out.push(WhatsappDeliveryStatus {
                    status: s
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    recipient_id: s
                        .get("recipient_id")
                        .or_else(|| s.get("recipient_user_id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    message_id: s
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    error_code: err.and_then(|e| e.get("code")).and_then(Value::as_i64),
                    error_title: err
                        .and_then(|e| e.get("title"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                });
            }
        }
    }
    out
}

/// Log Meta `WhatsApp` delivery-status callbacks so a FAILED async push (one Meta
/// accepted but never delivered) is observable instead of silent, and hand
/// them back for what follows. Empty for non-`WhatsApp` channels and
/// inbound-message webhooks.
fn log_whatsapp_delivery_statuses(channel: &str, body: &Bytes) -> Vec<WhatsappDeliveryStatus> {
    if channel != "whatsapp" {
        return Vec::new();
    }
    // Re-parses the raw body: the upstream parse lives inside the channel
    // adapter's `receive` (which yields only inbound messages, not the raw
    // `Value`) and the handshake probe runs only for Slack/Discord, so no
    // already-parsed body `Value` is available at this call site to reuse.
    let statuses = parse_whatsapp_delivery_statuses(body);
    for s in &statuses {
        let recipient = mask_recipient(&s.recipient_id);
        if s.status == "failed" {
            warn!(
                channel = "whatsapp",
                recipient = %recipient,
                message_id = %s.message_id,
                error_code = s.error_code.unwrap_or_default(),
                error = s.error_title.as_deref().unwrap_or(""),
                "WhatsApp delivery FAILED — an outbound message (async push/reply) did not reach the user"
            );
        } else {
            debug!(
                channel = "whatsapp",
                recipient = %recipient,
                message_id = %s.message_id,
                status = %s.status,
                "WhatsApp delivery status"
            );
        }
    }
    statuses
}

/// Resolve tenant by matching webhook signature against DB channel configs
///
/// Queries all active configs for the channel type, constructs a temporary adapter
/// for each, and tries signature verification. [`resolve_workspace`] says which
/// of the configs that verified the body is for.
async fn parse_and_verify(
    resources: &ServerContext,
    adapters: &dyn ChannelAdapterFactory,
    channel: &str,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<WebhookVerification, AppError> {
    let channel_type = webhook_channel(channel)?;

    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let configs = db.get_configs_by_channel_type(channel).await?;

    if configs.is_empty() {
        return Err(AppError::auth_invalid(format!(
            "No active channel configuration for {channel}"
        )));
    }

    let matches = collect_verified_matches(
        adapters,
        channel_type,
        &configs,
        &resources.common.config.webhooks.slack_allowed_bot_ids,
        headers,
        body,
    )?;
    if matches.is_empty() {
        warn!(
            channel = %channel_type,
            config_count = configs.len(),
            "No matching channel configuration for webhook signature"
        );
        return Err(AppError::auth_invalid("No matching channel configuration"));
    }
    let VerifiedMatch {
        tenant_id, adapter, ..
    } = resolve_workspace(db, channel_type, matches, body).await?;

    let messages = adapter.receive(headers, body).await.map_err(|e| {
        warn!(channel = %channel_type, error = %e, "Failed to parse inbound webhook");
        AppError::invalid_input(format!("Invalid webhook payload: {e}"))
    })?;

    let reactions = parse_reactions(channel_type, adapter.as_ref(), headers, body).await;
    let identity_changes =
        parse_identity_changes(channel_type, adapter.as_ref(), headers, body).await;

    Ok(WebhookVerification {
        tenant_id,
        channel_type,
        adapter,
        messages,
        reactions,
        identity_changes,
    })
}

/// Parse the sender identity changes the same verified body announces.
///
/// A platform that regenerates the identifier it names a user by (`WhatsApp`
/// on a phone-number change) says so in an event canot keeps out of the
/// message stream. A payload the parser rejects is logged and treated as
/// announcing none: its messages must still be delivered.
async fn parse_identity_changes(
    channel_type: ChannelType,
    adapter: &dyn MessagingChannel,
    headers: &HeaderMap,
    body: &Bytes,
) -> Vec<SenderIdentityChange> {
    match adapter.receive_identity_changes(headers, body).await {
        Ok(changes) => changes,
        Err(e) => {
            warn!(channel = %channel_type, error = %e, "Failed to parse sender identity changes");
            Vec::new()
        }
    }
}

/// Parse emoji reactions out of the same verified body `receive` just read.
///
/// Reactions are feedback on a message already delivered, not new
/// conversational input, so canot surfaces them on their own call. Channels
/// whose webhook API carries no reaction event are skipped by asking their
/// descriptor, never by matching a channel name — a Meta payload therefore
/// never reaches the reaction mapper at all.
///
/// A payload the reaction parser rejects is logged and treated as carrying no
/// reactions: the messages in the same body have already been parsed and must
/// still be delivered.
async fn parse_reactions(
    channel_type: ChannelType,
    adapter: &dyn MessagingChannel,
    headers: &HeaderMap,
    body: &Bytes,
) -> Vec<InboundReaction> {
    if !reactions::channel_delivers_reactions(channel_type) {
        return Vec::new();
    }
    match adapter.receive_reactions(headers, body).await {
        Ok(reactions) => reactions,
        Err(e) => {
            warn!(channel = %channel_type, error = %e, "Failed to parse inbound reactions");
            Vec::new()
        }
    }
}

/// A stored config whose signing secret verified the webhook.
struct VerifiedMatch<'config> {
    /// The tenant that owns the config.
    tenant_id: TenantId,
    /// The adapter built from it, whose signature check passed.
    adapter: Arc<dyn MessagingChannel>,
    /// The config itself.
    config: &'config Value,
}

/// The one workspace a verified webhook is for.
///
/// # Errors
///
/// Fails closed when [`choose_match`] cannot tell, or when the workspace it
/// names holds the deployment's own Discord key: routing the body to either
/// could hand one workspace another's messages.
async fn resolve_workspace<'config>(
    db: &dyn MessagingRepository,
    channel_type: ChannelType,
    matches: Vec<VerifiedMatch<'config>>,
    body: &Bytes,
) -> Result<VerifiedMatch<'config>, AppError> {
    let match_count = matches.len();
    if let Some(chosen) = choose_match(channel_type, matches, body) {
        if !holds_the_platforms_discord_key(db, channel_type, &chosen).await? {
            return Ok(chosen);
        }
    }
    error!(
        channel = %channel_type,
        match_count,
        "Webhook signature verified for a channel identity several workspaces hold; rejecting"
    );
    Err(AppError::auth_invalid(
        "Ambiguous channel configuration: identity claimed by multiple tenants",
    ))
}

/// Which of the configs that verified a webhook it is for, or `None` when
/// nothing says.
///
/// The deployment's own bot comes first: a workspace that stored the same
/// credential takes nothing from it. `matches` keeps the repository's order,
/// so between two platform-scope configs (an `ADMIN_EMAIL` change can leave
/// two) the most recently seeded wins, as everywhere else.
///
/// Between workspaces, only Discord names the recipient in the signed body:
/// its `webhook_secret` is a public key anyone can store, and `application_id`
/// says whose interaction it is. That is read to separate several matches and
/// never held against a single one, whose stored application id may be
/// mistyped.
fn choose_match<'config>(
    channel_type: ChannelType,
    mut matches: Vec<VerifiedMatch<'config>>,
    body: &Bytes,
) -> Option<VerifiedMatch<'config>> {
    if let Some(platform) = matches
        .iter()
        .position(|verified| is_platform_scope(verified.config))
    {
        return Some(matches.swap_remove(platform));
    }
    if matches.len() > 1 && channel_type == ChannelType::Discord {
        let payload: Value = serde_json::from_slice(body).ok()?;
        let application_id = payload.get("application_id").and_then(Value::as_str)?;
        matches.retain(|verified| {
            verified
                .config
                .get("account_id")
                .and_then(Value::as_str)
                .is_some_and(|stored| stored.trim() == application_id)
        });
    }
    if matches.len() == 1 {
        matches.pop()
    } else {
        None
    }
}

/// Whether `chosen` is a workspace's Discord config holding the key of a
/// platform-scope config that verified nothing itself, being switched off or
/// too incomplete to build an adapter. The application is the deployment's,
/// so its interactions are no workspace's.
async fn holds_the_platforms_discord_key(
    db: &dyn MessagingRepository,
    channel_type: ChannelType,
    chosen: &VerifiedMatch<'_>,
) -> Result<bool, AppError> {
    if channel_type != ChannelType::Discord || is_platform_scope(chosen.config) {
        return Ok(false);
    }
    let key = config_discord_key(chosen.config);
    Ok(db
        .list_competing_channel_configs(chosen.tenant_id, &channel_type.to_string())
        .await?
        .iter()
        .any(|other| is_platform_scope(other) && config_discord_key(other) == key))
}

/// Build adapters for each active config and return those whose signing secret
/// verifies the webhook, in the order they were read. Configs with missing
/// credentials are skipped.
fn collect_verified_matches<'config>(
    adapters: &dyn ChannelAdapterFactory,
    channel_type: ChannelType,
    configs: &'config [Value],
    allowed_bot_ids: &[String],
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Vec<VerifiedMatch<'config>>, AppError> {
    let mut matches: Vec<VerifiedMatch<'config>> = Vec::new();
    for config in configs {
        let enriched = enrich_slack_bot_allow_list(channel_type, config, allowed_bot_ids);
        let adapter_config = enriched.as_ref().unwrap_or(config);
        let adapter = match adapters.build(channel_type, adapter_config) {
            Ok(adapter) => adapter,
            Err(e) => {
                let tenant_id = config.get("tenant_id").and_then(Value::as_str);
                debug!(
                    channel = %channel_type,
                    tenant_id,
                    error = %e,
                    "Channel config builds no adapter, so it cannot verify this webhook"
                );
                continue;
            }
        };

        if adapter.verify_signature(headers, body).is_ok() {
            let tenant_id_str = config
                .get("tenant_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| AppError::internal("Channel config missing tenant_id"))?;
            let tenant_id = TenantId::parse_str(tenant_id_str).map_err(|_| {
                AppError::internal(format!(
                    "Channel config has invalid tenant_id: {tenant_id_str}"
                ))
            })?;
            matches.push(VerifiedMatch {
                tenant_id,
                adapter,
                config,
            });
        }
    }
    Ok(matches)
}

/// Inject `allowed_bot_ids` (`SLACK_ALLOWED_BOT_IDS`, read at startup into
/// the webhook config) into the Slack config value so canot's factory
/// exposes it on the transport.
///
/// When the list is non-empty, the listed bots bypass canot's default
/// bot-loop filter and their messages flow into the pipeline as real user
/// input. Intended for QA drivers and trusted integration bots only — see
/// `dravr-canot::channels::slack::SlackTransport::with_allowed_bot_ids` for
/// the security contract. Never list the workspace's own Pierre bot ID.
///
/// Returns `None` when the list is empty or the channel isn't Slack, leaving
/// the original config untouched. The caller should fall back to the original
/// config in that case.
fn enrich_slack_bot_allow_list(
    channel_type: ChannelType,
    config: &Value,
    ids: &[String],
) -> Option<Value> {
    if !matches!(channel_type, ChannelType::Slack) || ids.is_empty() {
        return None;
    }
    let mut cloned = config.clone();
    if let Value::Object(map) = &mut cloned {
        map.insert("allowed_bot_ids".to_owned(), json!(ids));
    }
    Some(cloned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The athlete's `WhatsApp` id the status bodies below name.
    const PHONE: &str = "15145550172";

    /// The statuses a Meta webhook reporting `status` (and `code`) for one
    /// message parses to.
    fn statuses(status: &str, code: Option<i64>) -> Vec<WhatsappDeliveryStatus> {
        let mut entry = json!({ "id": "wamid.x", "status": status, "recipient_id": PHONE });
        if let Some(code) = code {
            entry["errors"] = json!([{ "code": code, "title": "Re-engagement message" }]);
        }
        let body = json!({ "entry": [{ "changes": [{ "value": { "statuses": [entry] } }] }] });
        parse_whatsapp_delivery_statuses(body.to_string().as_bytes())
    }

    #[test]
    fn only_a_failed_131047_is_a_window_failure() {
        let failed = statuses("failed", Some(131_047));
        let window: Vec<(&str, &str)> = failed
            .iter()
            .filter_map(WhatsappDeliveryStatus::window_failure)
            .map(|failure| (failure.recipient_id, failure.message_id))
            .collect();
        assert_eq!(
            window,
            vec![(PHONE, "wamid.x")],
            "a failed 131047 names its recipient and message"
        );

        // Another failure (here: the number is not on WhatsApp) stays a warning.
        assert!(
            statuses("failed", Some(131_026))[0]
                .window_failure()
                .is_none(),
            "another error code is no window failure"
        );
        assert!(
            statuses("failed", None)[0].window_failure().is_none(),
            "a failure with no code is no window failure"
        );
        assert!(
            statuses("delivered", None)[0].window_failure().is_none(),
            "a delivered message is no failure"
        );
    }
}
