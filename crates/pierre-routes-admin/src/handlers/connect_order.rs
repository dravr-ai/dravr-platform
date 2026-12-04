// ABOUTME: Admin routes for the per-provider connect order: the account sign-in first (default) or the OAuth (kill switch)
// ABOUTME: Super-admin only, audited, every order read before a write; `pierre-cli settings connect-order` reaches them
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `GET` / `PUT /admin/settings/connect-order` (carnet#1472).
//!
//! The order decides which way a NEW connection of each provider with an
//! account sign-in goes first
//! ([`pierre_auth::connect_order`]); every replica reads it on the next
//! provider list, so a flip needs no deploy.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{extract::State, http::StatusCode, response::IntoResponse, Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::info;

use pierre_auth::connect_order::{
    order_is_adjustable, read_connect_order, set_connect_order, ConnectOrder,
    CONNECT_ORDER_PROVIDERS, DEFAULT_ORDER, RETIRED_EXTENSION_FIRST,
};
use pierre_core::admin::models::ValidatedAdminToken;
use pierre_core::errors::{AppError, AppResult};

use super::api_keys::json_response;
use super::strava_pool::deny_if_not_super_admin;
use super::types::AdminResponse;
use crate::audit::AuditDetail;
use crate::context::AdminApiContext;

/// What the connect order means, returned with every read and write.
const CONNECT_ORDER_DESCRIPTION: &str = "Which way a NEW connection of each provider goes first. \
     sign_in_first (the default): the account sign-in whatever the seats; any failed sign-in \
     offers the Dravr sign-in extension where the browser can run one, then the OAuth while a \
     seat is free, and the OAuth stays open to anyone who starts it. \
     oauth_first: the provider's OAuth while a seat is free, then the account sign-in. \
     Existing connections are never re-routed. A provider in sign_in_only has no OAuth: it \
     always signs in first, so its order is shown but cannot be set.";

/// Request to set one provider's connect order.
#[derive(Debug, Deserialize)]
pub struct UpdateConnectOrderRequest {
    /// The provider: one of `CONNECT_ORDER_PROVIDERS` (`strava`, `garmin`,
    /// `trainingpeaks`, `coros`)
    pub provider: String,
    /// `sign_in_first` or `oauth_first`; the retired `extension_first` is
    /// refused
    pub order: String,
}

/// Every provider's connect order.
#[derive(Debug, Serialize)]
pub struct ConnectOrderResponse {
    /// The order of each provider that carries one, by provider
    pub orders: BTreeMap<String, ConnectOrder>,
    /// The providers whose order changes nothing.
    ///
    /// They have no OAuth Pierre can call (`trainingpeaks`, `coros`): an admin
    /// client shows them grayed, and a write to their order is refused.
    pub sign_in_only: Vec<String>,
    /// What the orders do
    pub description: String,
}

/// The orders in force right now, or the store's error: a failed read is
/// never shown to the admin as the default.
async fn orders(context: &AdminApiContext) -> AppResult<ConnectOrderResponse> {
    let settings = context.repos.system_settings.as_ref();
    let mut orders = BTreeMap::new();
    for provider in CONNECT_ORDER_PROVIDERS {
        orders.insert(
            provider.to_owned(),
            read_connect_order(settings, provider).await?,
        );
    }
    Ok(ConnectOrderResponse {
        orders,
        sign_in_only: CONNECT_ORDER_PROVIDERS
            .into_iter()
            .filter(|provider| !order_is_adjustable(provider))
            .map(str::to_owned)
            .collect(),
        description: CONNECT_ORDER_DESCRIPTION.to_owned(),
    })
}

/// `GET /admin/settings/connect-order` — every provider's connect order.
///
/// # Errors
/// The store's error when an order cannot be read.
pub(crate) async fn handle_get_connect_order(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
) -> AppResult<impl IntoResponse> {
    if let Some(denied) = deny_if_not_super_admin(&admin_token) {
        return Ok(denied);
    }
    Ok(json_response(
        AdminResponse {
            success: true,
            message: "Connect order retrieved".to_owned(),
            data: serde_json::to_value(orders(&context).await?).ok(),
        },
        StatusCode::OK,
    )
    .into_response())
}

/// `PUT /admin/settings/connect-order` — set one provider's connect order,
/// and answer with every order now in force.
///
/// Every read happens before the write, so a write that lands is always
/// answered, and audited, as landed.
///
/// # Errors
/// An invalid-input error for an unknown provider or order, or a provider
/// whose order changes nothing ([`order_is_adjustable`]), and the store's
/// error when the orders in force cannot be read, all before anything is
/// written; the store's error when the write fails.
pub(crate) async fn handle_set_connect_order(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Json(request): Json<UpdateConnectOrderRequest>,
) -> AppResult<impl IntoResponse> {
    if let Some(denied) = deny_if_not_super_admin(&admin_token) {
        return Ok(denied);
    }
    if CONNECT_ORDER_PROVIDERS.contains(&request.provider.as_str())
        && !order_is_adjustable(&request.provider)
    {
        return Err(AppError::invalid_input(format!(
            "{} has no OAuth: it always signs in first, so its connect order cannot be set",
            request.provider
        )));
    }
    let order = ConnectOrder::parse_to_write(&request.order).ok_or_else(|| {
        if request.order.trim() == RETIRED_EXTENSION_FIRST {
            AppError::invalid_input(format!(
                "connect order '{RETIRED_EXTENSION_FIRST}' is retired: the account sign-in always \
                 goes first and offers the sign-in extension after a failure; expected \
                 sign_in_first or oauth_first"
            ))
        } else {
            AppError::invalid_input(format!(
                "unknown connect order '{}'; expected sign_in_first or oauth_first",
                request.order
            ))
        }
    })?;
    let mut after = orders(&context).await?;
    set_connect_order(
        context.repos.system_settings.as_ref(),
        &request.provider,
        order,
    )
    .await?;
    // The write refused any provider outside the map, so the key is there.
    let before = after
        .orders
        .insert(request.provider.clone(), order)
        .unwrap_or(DEFAULT_ORDER);
    info!(
        provider = %request.provider,
        before = before.as_str(),
        after = order.as_str(),
        token_id = %admin_token.token_id,
        "Connect order updated"
    );
    let audit = AuditDetail::new(
        "settings.connect_order.update",
        format!(
            "{} connect order {} → {}",
            request.provider,
            before.as_str(),
            order.as_str()
        ),
    )
    .change(
        json!({ "provider": request.provider, "order": before }),
        json!({ "provider": request.provider, "order": order }),
    );
    Ok(audit.attach(
        json_response(
            AdminResponse {
                success: true,
                message: format!("{} now connects {}", request.provider, order.as_str()),
                data: serde_json::to_value(after).ok(),
            },
            StatusCode::OK,
        )
        .into_response(),
    ))
}
