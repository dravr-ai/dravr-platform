// ABOUTME: POST /webhooks/resend: an unsubscribe turns the What's New email off, a weekly-topic opt-out moves it to launches
// ABOUTME: Svix-signed with RESEND_WEBHOOK_SECRET or refused with 401; idempotent, and 200 for every event it does not act on

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Resend's webhook.
//!
//! Resend signs every delivery with Svix: the route verifies the signature
//! against `RESEND_WEBHOOK_SECRET` over the body exactly as received, and
//! refuses with 401 when the secret is unset or nothing matches.
//!
//! It acts on two events; every other answers 200 and does nothing.
//!
//! - `contact.updated` with `unsubscribed: true`: the person behind the
//!   address unsubscribed from everything. Their What's New email is set to
//!   `off`, with a consent receipt saying it came from the unsubscribe link,
//!   by email, unless they made a choice after the event (see below).
//! - `contact.topics.updated` (carnet#2042): the contact's topic
//!   subscriptions changed, as the event's payload says. A weekly reader who
//!   opted out of the weekly topic did so on Resend's preferences page,
//!   which only that same unsubscribe link opens: their email moves to
//!   launches, recorded as from the unsubscribe link, by email. Deliveries
//!   arrive late, twice, or after a sync rewrote the contact, so the move is
//!   decided from the payload and the event's time, never from what Resend
//!   holds now, and stored only while the choice is still weekly and no
//!   choice the person made is later than the event (by more than the two
//!   clocks' tolerance, `NARROWING_CLOCK_MARGIN_SECONDS`), with its receipt
//!   dated when the person acted. A topic opted in from Resend, which no
//!   reader can do since the topic is private, is put back in line by a
//!   sync, and nothing is recorded: consent is never widened from Resend.
//!
//! Both narrowings are ordered the same way: stored only while no choice
//! the person made is later than the event, so a late or retried delivery
//! never overrides a later choice. An event whose time cannot be read is
//! taken as made now, so it narrows: where the order cannot be told, the
//! email is narrowed, never widened.
//!
//! Every event acted on ends in the contact sync every change of the choice
//! runs, which writes the contact from the choice as it then stands: a stale
//! event leaves the later choice and puts the contact back in line with it.
//! An account no tenant holds can record no receipt; the sync keeps it no
//! contact. An address no account holds changes nothing.
//! Resend reports a sync as `contact.deleted` and `contact.created`, which
//! this route ignores; a contact created with its topics raises no topic
//! event.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use dravr_tronc::dates::Timestamp;
use dravr_tronc::notifications::{
    verify_resend_webhook, ResendContactEventData, ResendContactTopicsEventData,
    ResendTopicSubscription, ResendWebhookEvent, ResendWebhookHeaders,
    CONTACT_TOPICS_UPDATED_EVENT, CONTACT_UPDATED_EVENT,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{ProductUpdateEmailFrequency, User};
use pierre_services::product_update_contacts::{
    consent_tenant, sync_contact, sync_contact_through, ProductUpdateContacts,
};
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
    match event.event_type.as_str() {
        CONTACT_UPDATED_EVENT => {
            let contact: ResendContactEventData = serde_json::from_value(event.data)
                .map_err(|_| AppError::invalid_input("Resend contact event has no contact"))?;
            if contact.unsubscribed {
                unsubscribe(&resources, &event.created_at, &contact.email).await?;
            }
        }
        CONTACT_TOPICS_UPDATED_EVENT => {
            let topics: ResendContactTopicsEventData = serde_json::from_value(event.data)
                .map_err(|_| AppError::invalid_input("Resend topics event has no contact"))?;
            follow_weekly_topic(&resources, &event.created_at, &topics).await?;
        }
        _ => {}
    }
    Ok(StatusCode::OK)
}

/// How many times an unsubscribe reads the choice and tries to narrow it
/// to off, when the choice moved between the read and the write.
const NARROW_TRIES: usize = 3;

/// Turn off the What's New email of the account `email` names, then sync its contact.
///
/// The unsubscribe was made at `created_at`, and the receipt records that
/// the unsubscribe link did it. Nothing for an address no account holds or
/// an email already off.
///
/// # Errors
/// A database error, which Resend retries.
async fn unsubscribe(resources: &ServerContext, created_at: &str, email: &str) -> AppResult<()> {
    let repos = &resources.common.repos;
    let Some(user) = repos.users.get_by_email(email).await? else {
        return Ok(());
    };
    let Some(tenant) = consent_tenant(repos, user.id).await? else {
        warn!(user_id = %user.id, "Resend unsubscribe for an account no tenant holds; not recorded, and the account keeps no contact");
        sync_contact(&resources.common.config, repos, user.id).await;
        return Ok(());
    };
    let made_at = made_at(created_at);
    for _ in 0..NARROW_TRIES {
        let from = repos.product_updates.get(user.id).await?.email_frequency;
        if from == ProductUpdateEmailFrequency::Off {
            return Ok(());
        }
        let moved = repos
            .product_updates
            .narrow_from_unsubscribe_link(
                user.id,
                tenant,
                from,
                ProductUpdateEmailFrequency::Off,
                &user.locale,
                made_at,
            )
            .await?;
        if moved.is_some() {
            info!(user_id = %user.id, "What's New email turned off from an unsubscribe link");
            break;
        }
    }
    sync_contact(&resources.common.config, repos, user.id).await;
    Ok(())
}

/// When Resend created an event, from its `created_at`. A time that cannot
/// be read is taken as now, so the event still narrows the choice: left
/// unstored, the next sync would undo the person's opt-out.
fn made_at(created_at: &str) -> Timestamp {
    Timestamp::parse_from_rfc3339(created_at)
        .or_else(|_| Timestamp::parse_with_offset(created_at).map(|(at, _)| at))
        .unwrap_or_else(|_| {
            warn!("Resend event with an unreadable time; taken as made now");
            Timestamp::now()
        })
}

/// Follow a change of the weekly topic that Resend reports for `topics.email`.
///
/// The event was created at `created_at`. An opt-out narrows a weekly
/// reader to launches; an opt-in only puts the contact back in line with the
/// choice. Nothing for a deployment that keeps no contacts, an event that
/// does not name the weekly topic, or an address no account holds.
///
/// # Errors
/// A database error, which Resend retries.
async fn follow_weekly_topic(
    resources: &ServerContext,
    created_at: &str,
    topics: &ResendContactTopicsEventData,
) -> AppResult<()> {
    let config = &resources.common.config;
    let Some(contacts) = ProductUpdateContacts::from_config(config) else {
        return Ok(());
    };
    let Some(weekly_topic) = config.product_updates_email.weekly_topic.as_deref() else {
        return Ok(());
    };
    let Some(weekly) = topics.topics.iter().find(|topic| topic.id == weekly_topic) else {
        return Ok(());
    };
    let repos = &resources.common.repos;
    let Some(user) = repos.users.get_by_email(&topics.email).await? else {
        return Ok(());
    };
    if weekly.subscription == ResendTopicSubscription::OptOut {
        return narrow_to_launches(resources, &contacts, &user, created_at).await;
    }
    warn!(user_id = %user.id, "What's New weekly topic opted in from Resend; synced back to the stored choice");
    sync_contact_through(Some(&contacts), repos, user.id).await;
    Ok(())
}

/// Move `user`'s weekly email to launches for a weekly topic opt-out made at
/// `created_at`, then sync their contact from the choice as it then stands.
///
/// # Errors
/// A database error, which Resend retries.
async fn narrow_to_launches(
    resources: &ServerContext,
    contacts: &ProductUpdateContacts,
    user: &User,
    created_at: &str,
) -> AppResult<()> {
    let repos = &resources.common.repos;
    let made_at = made_at(created_at);
    if let Some(tenant) = consent_tenant(repos, user.id).await? {
        let moved = repos
            .product_updates
            .narrow_from_unsubscribe_link(
                user.id,
                tenant,
                ProductUpdateEmailFrequency::Weekly,
                ProductUpdateEmailFrequency::Launches,
                &user.locale,
                made_at,
            )
            .await?;
        if moved.is_some() {
            info!(user_id = %user.id, "What's New email moved to launches from the weekly topic's opt-out");
        }
    } else {
        warn!(user_id = %user.id, "Resend weekly topic opt-out for an account no tenant holds; not recorded, and the account keeps no contact");
    }
    sync_contact_through(Some(contacts), repos, user.id).await;
    Ok(())
}

/// The refusal of a delivery whose signature was not verified.
fn unverified() -> AppError {
    AppError::auth_invalid("Resend webhook signature not verified")
}
