// ABOUTME: Completes a Slack/Discord OAuth link only for the Dravr account that started it
// ABOUTME: The provider's redirect completes it in a browser that is that account's; any other signs in to it first
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Binding an OAuth link to the account that started it (carnet#1580).
//!
//! The link code in `state` names the Dravr account; the provider's `code`
//! names the channel identity. Without a third check, anyone holding someone
//! else's authorize URL completes it: the account that started the link sends
//! the URL to another person, that person approves on Slack or Discord, and
//! their channel identity is linked to the sender, whose account then answers
//! their DMs. So a link completes only in a browser that is the starter's
//! ([`pierre_routes_auth::owner_proof`]): its web session is theirs (the
//! callback is on the web app's origin), or its holder signs in to their
//! account first, and the link then resumes at [`RESUME_PATH`].
//!
//! Every refusal happens before the provider is called and leaves the link
//! state unconsumed.

use std::str::FromStr;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use pierre_core::errors::AppError;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::TenantId;
use pierre_database::backends::{CreateChannelLinkParams, MessagingRepository};
use pierre_routes_auth::owner_proof::{
    held_callback, hold_unless_owner, lapsed_page, release_callback, HeldCallback,
};
use pierre_services::channel_adapters::ChannelAdapterFactory;
use serde_json::{json, Value};
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::{exchange_oauth_identity, LinkCallbackQuery};
use crate::mcp::resources::ServerContext;

/// Where a held link callback goes on, or is given up.
const RESUME_PATH: &str = "/api/messaging/link/resume";

/// A live OAuth link state, read without consuming it.
struct PendingOAuthLink {
    /// The tenant the state, and the link, are stored under.
    pub tenant_id: TenantId,
    /// The account that started the link.
    pub starter: Uuid,
}

/// Read the live link state `state_code` names, for `channel`.
///
/// # Errors
///
/// Refuses an unknown, used or expired code, a code started for another
/// channel, and a state with no starting account.
async fn pending_oauth_link(
    db: &dyn MessagingRepository,
    state_code: &str,
    channel: &str,
) -> Result<PendingOAuthLink, AppError> {
    let preview = db
        .get_link_state(state_code)
        .await?
        .ok_or_else(|| AppError::invalid_input("Link code is invalid or expired"))?;

    let tenant_id = preview["tenant_id"]
        .as_str()
        .ok_or_else(|| AppError::internal("Link state missing tenant_id"))
        .and_then(|raw| {
            TenantId::parse_str(raw)
                .map_err(|_| AppError::internal("Link state has invalid tenant_id"))
        })?;

    // The URL channel must match the state's, so a code cannot be replayed
    // through another channel's callback.
    let stored_channel = preview["channel_type"].as_str().unwrap_or_default();
    if stored_channel != channel {
        warn!(
            url_channel = %channel,
            stored_channel = %stored_channel,
            "Channel mismatch between URL and link state"
        );
        return Err(AppError::invalid_input(format!(
            "Channel mismatch: link was created for {stored_channel}, not {channel}"
        )));
    }

    // Only an OAuth link is finished by a provider's code.
    if preview["method"].as_str() != Some("oauth") {
        return Err(AppError::invalid_input(
            "Link code was not started as an OAuth link",
        ));
    }

    let starter = preview["user_id"]
        .as_str()
        .and_then(|raw| Uuid::parse_str(raw).ok())
        .ok_or_else(|| AppError::invalid_input("Link state has no associated user"))?;

    Ok(PendingOAuthLink { tenant_id, starter })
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
/// The link completes only for the account that started it (carnet#1580): any
/// other browser is answered with the sign-in to that account.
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
    answer_callback(&resources, adapters.as_ref(), &channel, query, &headers).await
}

/// GET /api/messaging/link/resume
///
/// The sign-in is done: finish the callback this browser holds. A link that
/// lapsed meanwhile cannot be: the page says to start it again.
pub(crate) async fn link_resume(
    State(resources): State<Arc<ServerContext>>,
    Extension(adapters): Extension<Arc<dyn ChannelAdapterFactory>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let auth = resources.auth_routes_context();
    let Some(held) = held_callback(&auth, &headers, RESUME_PATH) else {
        return lapsed_page(&auth, &headers);
    };
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    if db.get_link_state(&held.state).await?.is_none() {
        return Ok(release_callback(
            &auth,
            &headers,
            RESUME_PATH,
            lapsed_page(&auth, &headers)?,
        ));
    }
    let query = LinkCallbackQuery {
        state: Some(held.state),
        code: Some(held.code),
    };
    let response = answer_callback(
        &resources,
        adapters.as_ref(),
        &held.provider,
        query,
        &headers,
    )
    .await
    .unwrap_or_else(IntoResponse::into_response);
    Ok(release_callback(&auth, &headers, RESUME_PATH, response))
}

/// POST /api/messaging/link/resume
///
/// The reader gave the callback this browser holds up: its link code is
/// spent, and nothing is linked.
pub(crate) async fn link_decline(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let auth = resources.auth_routes_context();
    if let Some(held) = held_callback(&auth, &headers, RESUME_PATH) {
        let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
        match pending_oauth_link(db, &held.state, &held.provider).await {
            Ok(pending) => {
                db.consume_link_state(&held.state, pending.tenant_id)
                    .await?;
            }
            // Unread is not over: the reader is told it failed, and may try again.
            Err(e) if e.is_server_fault() => return Err(e),
            Err(e) => debug!(error = %e, "The link given up was already over"),
        }
    }
    Ok(release_callback(
        &auth,
        &headers,
        RESUME_PATH,
        lapsed_page(&auth, &headers)?,
    ))
}

/// Finish the callback `query` carries for `channel`, or answer with the page
/// that holds it.
async fn answer_callback(
    resources: &Arc<ServerContext>,
    adapters: &dyn ChannelAdapterFactory,
    channel: &str,
    query: LinkCallbackQuery,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    // Validate channel type early (reject unknown channels before DB operations)
    ChannelType::from_str(channel)
        .map_err(|_| AppError::invalid_input(format!("Unknown messaging channel: {channel}")))?;
    let state = query
        .state
        .ok_or_else(|| AppError::invalid_input("Missing state parameter with linking code"))?;
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let pending = pending_oauth_link(db, &state, channel).await?;
    let code = query.code.ok_or_else(|| {
        AppError::invalid_input("Callback carried no OAuth code, so there is no identity to link.")
    })?;

    let held = HeldCallback {
        provider: channel.to_owned(),
        state: state.clone(),
        code: code.clone(),
        scope: None,
        resume_path: RESUME_PATH.to_owned(),
    };
    let auth = resources.auth_routes_context();
    if let Some(page) = hold_unless_owner(&auth, headers, pending.starter, held).await? {
        return Ok(page);
    }
    let linked = complete_oauth_link(resources, adapters, channel, &state, &code, &pending).await?;
    Ok((StatusCode::OK, Json(linked)).into_response())
}

/// Exchange the provider's code, consume the link state and store the link.
///
/// The caller has already established that the account completing the link is
/// the one that started it.
///
/// # Errors
///
/// Returns `AppError` when the provider refuses the code, the state was
/// consumed meanwhile, or the link cannot be stored.
async fn complete_oauth_link(
    resources: &Arc<ServerContext>,
    adapters: &dyn ChannelAdapterFactory,
    channel: &str,
    state_code: &str,
    oauth_code: &str,
    pending: &PendingOAuthLink,
) -> Result<Value, AppError> {
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let identity =
        exchange_oauth_identity(resources, adapters, channel, pending.tenant_id, oauth_code)
            .await?;
    let channel_user_id = identity.id.as_str();

    // Atomically consume the link state with tenant_id guard
    db.consume_link_state(state_code, pending.tenant_id).await?;

    let user_id = pending.starter.to_string();
    let link_id = Uuid::new_v4().to_string();
    let link_params = CreateChannelLinkParams {
        id: &link_id,
        tenant_id: pending.tenant_id,
        user_id: &user_id,
        channel_type: channel,
        channel_user_id,
        display_name: identity.display_name.as_deref(),
    };
    db.create_channel_link(&link_params).await?;

    info!(
        channel = %channel,
        user_id = %user_id,
        channel_user_id = %channel_user_id,
        "Channel linked successfully"
    );

    Ok(json!({
        "status": "linked",
        "channel": channel,
        "channel_user_id": channel_user_id,
    }))
}
