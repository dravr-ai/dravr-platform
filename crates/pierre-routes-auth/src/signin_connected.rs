// ABOUTME: Whether a hosted sign-in's provider is connected now, for a page that comes back to the foreground
// ABOUTME: An OAuth that finished in another browser leaves the chat's page on its failure until it asks
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Whether a hosted page's provider connected since it opened (carnet#2061).
//!
//! A chat's sign-in page offers the provider's OAuth after a failed sign-in.
//! On a phone that OAuth can leave the chat's in-app browser: the provider's
//! own app takes the consent and returns to the default browser, where the
//! connection succeeds. The page left in the chat never hears of it and keeps
//! showing the failure (carnet#2061). When it comes back to the foreground it
//! asks here, with its own sign-in session, and shows the connection.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppError;
use pierre_core::models::{ConnectionType, TenantId};
use pierre_providers::backend_resolver;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::sciotte_caller::try_verify_link_token_from_headers;
use crate::AuthRoutesContext;

/// Body of `POST /api/providers/signin/connected`.
#[derive(Debug, Deserialize)]
pub(crate) struct SigninConnectedRequest {
    /// The provider the page signs in to, as its cards and link name it
    /// (`garmin`, `sciotte_garmin`, `strava`).
    pub target: String,
}

/// Answer of `POST /api/providers/signin/connected`.
#[derive(Debug, Serialize)]
pub(crate) struct SigninConnectedResponse {
    /// The caller has a working connection of their own to `target`.
    pub connected: bool,
}

/// POST `/api/providers/signin/connected`: has the caller's `target` been
/// connected since their page opened, through either backend that serves it?
///
/// Only a hosted page's own sign-in session asks, and only the caller's own,
/// working connection made after that session was minted counts: a coach's
/// delegated link, one waiting for a reconnect, or a session saved before the
/// page opened is not the sign-in this page made. A reconnect stamps the
/// connection's `connected_at`, so it counts as soon as it lands.
///
/// # Errors
///
/// A `401` without a hosted page's sign-in session; the admission gate's
/// refusal for an account that is pending, suspended or owes the Terms; the
/// repository's error when the caller's connections cannot be read.
pub(crate) async fn handle_signin_connected(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<SigninConnectedRequest>,
) -> Result<Response, AppError> {
    let claims = try_verify_link_token_from_headers(&resources, &headers)
        .ok_or_else(|| AppError::auth_invalid("This sign-in is no longer active"))?;
    let user_id = Uuid::parse_str(&claims.sub)
        .map_err(|_| AppError::auth_invalid("Sign-in session has invalid user_id in sub claim"))?;
    let tenant_id = Uuid::parse_str(&claims.tid).map_err(|_| {
        AppError::auth_invalid("Sign-in session has invalid tenant_id in tid claim")
    })?;
    // Held to the gate the athlete's channel link is (carnet#1081).
    resources
        .auth_middleware
        .admit_link_token_holder(user_id)
        .await?;
    let page_opened = Timestamp::from_epoch_seconds(claims.iat)?;
    let backends = backend_resolver::serving_backends(&request.target);
    let connected = resources
        .repos
        .provider_connections
        .get_for_user(user_id, Some(TenantId::from_uuid(tenant_id)))
        .await?
        .iter()
        .any(|c| {
            c.connection_type != ConnectionType::Delegated
                && !c.status.requires_reauth()
                && c.connected_at >= page_opened
                && backends.contains(&c.provider)
        });
    Ok(Json(SigninConnectedResponse { connected }).into_response())
}
