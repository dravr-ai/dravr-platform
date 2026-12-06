// ABOUTME: POST /webhooks/resend: an unsubscribe through a What's New email's link turns that person's email off (carnet#2017)
// ABOUTME: Svix-signed with RESEND_WEBHOOK_SECRET or refused with 401; idempotent, and 200 for every event it does not act on

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Resend's webhook.
//!
//! Resend signs every delivery with Svix: the route verifies the signature
//! against `RESEND_WEBHOOK_SECRET` over the body exactly as received, and
//! refuses with 401 when the secret is unset or nothing matches.
//!
//! The one event it acts on is `contact.updated` with `unsubscribed: true`:
//! the person behind the address clicked an email's unsubscribe link. Their
//! What's New email is set to `off` through the same write Settings uses, so
//! the consent receipt says it came from the unsubscribe link, by email. An
//! address no account holds, or one whose email is already off, changes
//! nothing and records nothing, so a redelivered event is harmless. Every
//! other event answers 200 and does nothing.
//!
//! The write is followed by the contact sync every change of the choice runs,
//! which deletes the contact: Resend keeps no one whose email is off. Resend
//! reports that delete as `contact.deleted`, which this route ignores.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use dravr_tronc::dates::Timestamp;
use dravr_tronc::notifications::{
    verify_resend_webhook, ResendContactEventData, ResendWebhookEvent, ResendWebhookHeaders,
    CONTACT_UPDATED_EVENT,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ProductUpdateConsentSource, ProductUpdateEmailFrequency, ProductUpdateSurface,
};
use pierre_services::product_update_contacts::sync_contact;
use secrecy::ExposeSecret;
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;

/// `POST /webhooks/resend`.
///
/// # Errors
/// 401 when the signature is not verified; 400 for a verified body that is
/// not an event; a database error when the person's choice cannot be read or
/// stored, which Resend retries.
pub(crate) async fn receive(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<StatusCode> {
    let Some(secret) = resources.common.config.webhooks.resend_secret.as_ref() else {
        warn!("Resend webhook refused: RESEND_WEBHOOK_SECRET is not set");
        return Err(unverified());
    };
    let svix = ResendWebhookHeaders::from_header_map(&headers).map_err(|e| {
        warn!(error = %e, "Resend webhook refused");
        unverified()
    })?;
    verify_resend_webhook(secret.expose_secret(), &svix, &body, Timestamp::now()).map_err(|e| {
        warn!(error = %e, "Resend webhook refused");
        unverified()
    })?;
    let event: ResendWebhookEvent = serde_json::from_slice(&body)
        .map_err(|_| AppError::invalid_input("Resend webhook body is not an event"))?;
    if event.event_type != CONTACT_UPDATED_EVENT {
        return Ok(StatusCode::OK);
    }
    let contact: ResendContactEventData = serde_json::from_value(event.data)
        .map_err(|_| AppError::invalid_input("Resend contact event has no contact"))?;
    if contact.unsubscribed {
        unsubscribe(&resources, &contact.email).await?;
    }
    Ok(StatusCode::OK)
}

/// Turn off the What's New email of the account `email` names, recording
/// that the unsubscribe link did it; nothing for an address no account holds
/// or an email already off.
///
/// The receipt names the tenant the account's sessions open in, or, for an
/// account whose tenants are all inactive or ownerless, the first its rows
/// reach: an unsubscribe is honoured whatever state its tenant is in, since a
/// choice left on would put the contact back in its segment at the next sync.
async fn unsubscribe(resources: &ServerContext, email: &str) -> AppResult<()> {
    let repos = &resources.common.repos;
    let Some(user) = repos.users.get_by_email(email).await? else {
        return Ok(());
    };
    let choice = repos.product_updates.get(user.id).await?;
    if choice.email_frequency == ProductUpdateEmailFrequency::Off {
        return Ok(());
    }
    let mut tenant = repos.tenants.first_for_user(user.id).await?;
    if tenant.is_none() {
        let reached = repos.tenants.list_membership_tenant_ids(user.id).await?;
        tenant = reached.first().copied();
    }
    let Some(tenant) = tenant else {
        warn!(user_id = %user.id, "Resend unsubscribe for an account no tenant holds; not recorded");
        return Ok(());
    };
    repos
        .product_updates
        .set(
            user.id,
            tenant,
            ProductUpdateEmailFrequency::Off,
            ProductUpdateConsentSource::UnsubscribeLink,
            ProductUpdateSurface::Email,
            &user.locale,
        )
        .await?;
    info!(user_id = %user.id, "What's New email turned off from an unsubscribe link");
    sync_contact(&resources.common.config, repos, user.id).await;
    Ok(())
}

/// The refusal of a delivery whose signature was not verified.
fn unverified() -> AppError {
    AppError::auth_invalid("Resend webhook signature not verified")
}
