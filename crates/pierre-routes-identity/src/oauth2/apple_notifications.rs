// ABOUTME: Sign in with Apple's server-to-server notifications — Apple's signed word that an account withdrew or changed
// ABOUTME: A revoked consent or a deleted Apple Account unlinks that Apple account and drops its refresh token; the Dravr account stays
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `POST /oauth2/login/apple/notifications`, the endpoint registered on the
//! primary App ID for Apple's server-to-server notifications.
//!
//! Apple posts `{"payload": "<JWT>"}`. The JWT is checked by
//! [`AppleOidcClient::verify_notification`] — Apple's keys and issuer, as
//! the sign-in checks its ID token, an issue time, and as audience this
//! Services ID or the configured App ID — and then acted on:
//!
//! - `consent-revoked` and `account-delete`: Apple has already invalidated
//!   the authorization, so the link from that Apple account to its Dravr
//!   account goes, and the refresh token held on it with it. The Dravr
//!   account itself stays: the athlete may hold a password or another
//!   sign-in, and deleting an account is the athlete's own decision. An
//!   event issued before the link was made — a genuine notification
//!   replayed after the athlete signed in with Apple again — changes
//!   nothing.
//! - `email-disabled` and `email-enabled`: logged, with the address masked.
//!   Mail to a relay address whose forwarding is off is dropped by Apple.
//! - any other type: acknowledged, so Apple stops retrying it.
//!
//! Every outcome is idempotent: a second delivery of the same event finds
//! no link it may remove and answers the same 200. A payload that fails a
//! check, a missing issue time included, is 400; a failure on this side
//! (Apple's keys unreachable, the database) is 5xx, so Apple delivers it
//! again. The route is exempt from the API's CSRF header
//! check by its exact path: Apple's server sends no such header, and what
//! authorizes the call is Apple's signature.
//!
//! Unconfigured, the route answers 404, as the sign-in routes do.

use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use dravr_tronc::dates::Elapsed;
use pierre_auth::apple_oidc::{AppleAccountEvent, AppleNotification, APPLE_PROVIDER};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_middleware::redaction::mask_email;
use serde::Deserialize;
use serde_json::json;
use tracing::{debug, error, info, warn};

use super::{OAuth2Context, OAuth2Routes};

/// How finely Apple's `iat` names when a notification was issued: whole
/// seconds, so an event covers the whole second it names.
const ISSUE_TIME_RESOLUTION: Elapsed = Elapsed::seconds(1);

/// The body Apple posts.
#[derive(Deserialize)]
struct NotificationBody {
    payload: String,
}

/// A plain JSON answer with `status`: Apple reads only the status.
fn answer(status: StatusCode, outcome: &str) -> Response {
    (status, Json(json!({ "status": outcome }))).into_response()
}

impl OAuth2Routes {
    /// `POST /oauth2/login/apple/notifications`: act on one server-to-server
    /// notification Apple signed.
    pub(super) async fn handle_apple_notification(
        State(context): State<OAuth2Context>,
        body: Bytes,
    ) -> Response {
        let Some(apple) = Self::apple_sign_in(&context) else {
            return answer(StatusCode::NOT_FOUND, "not_available");
        };
        let Ok(body) = serde_json::from_slice::<NotificationBody>(&body) else {
            debug!("Apple notification body is not {{\"payload\": <JWT>}}");
            return answer(StatusCode::BAD_REQUEST, "malformed");
        };
        let notification = match apple.oidc.verify_notification(&body.payload).await {
            Ok(notification) => notification,
            Err(e) => return Self::notification_refusal(&e),
        };
        match Self::act_on_notification(&context, &notification).await {
            Ok(()) => answer(StatusCode::OK, "accepted"),
            Err(e) => {
                error!(
                    event_type = notification.event.as_str(),
                    error_code = ?e.code,
                    "Could not act on an Apple notification; Apple delivers it again"
                );
                answer(StatusCode::SERVICE_UNAVAILABLE, "retry")
            }
        }
    }

    /// A notification that was refused or could not be judged.
    ///
    /// 400 for one that failed a check, 503 when Apple's keys could not be
    /// read, so Apple tries again.
    fn notification_refusal(e: &AppError) -> Response {
        match e.code {
            ErrorCode::AuthInvalid | ErrorCode::AuthExpired | ErrorCode::AuthMalformed => {
                warn!(error_code = ?e.code, "Refused an Apple notification that failed its checks");
                answer(StatusCode::BAD_REQUEST, "invalid")
            }
            _ => {
                error!(error_code = ?e.code, "Could not verify an Apple notification");
                answer(StatusCode::SERVICE_UNAVAILABLE, "retry")
            }
        }
    }

    /// Do what `notification` asks: unlink the Apple account when its
    /// authorization ended, log an email change, acknowledge anything else.
    async fn act_on_notification(
        context: &OAuth2Context,
        notification: &AppleNotification,
    ) -> AppResult<()> {
        match &notification.event {
            AppleAccountEvent::ConsentRevoked | AppleAccountEvent::AccountDeleted => {
                Self::unlink_ended_authorization(context, notification).await?;
            }
            AppleAccountEvent::EmailDisabled | AppleAccountEvent::EmailEnabled => {
                log_forwarding_change(notification);
            }
            AppleAccountEvent::Other(_) => {
                info!(
                    provider = APPLE_PROVIDER,
                    event_type = notification.event.as_str(),
                    "Acknowledged an Apple notification this server does not act on"
                );
            }
        }
        Ok(())
    }

    /// Remove the link to the Apple account whose authorization ended, and
    /// its refresh token, when that link predates the notification.
    async fn unlink_ended_authorization(
        context: &OAuth2Context,
        notification: &AppleNotification,
    ) -> AppResult<()> {
        let event = notification.event.as_str();
        let linked_before = notification
            .issued_at
            .checked_add(ISSUE_TIME_RESOLUTION)
            .unwrap_or(notification.issued_at);
        let unlinked = context
            .database
            .repositories()
            .federated_identities
            .unlink_subject(APPLE_PROVIDER, &notification.subject, linked_before)
            .await?;
        if let Some(user_id) = unlinked {
            info!(
                user_id = %user_id,
                provider = APPLE_PROVIDER,
                event_type = event,
                "Apple ended an account's authorization; its Apple link and refresh token are removed, the account stays"
            );
        } else {
            debug!(
                provider = APPLE_PROVIDER,
                event_type = event,
                issued_at = %notification.issued_at,
                "Apple ended an authorization no link here predates; nothing changed"
            );
        }
        Ok(())
    }
}

/// Log a change to forwarding for an account's relay address, the address
/// masked.
fn log_forwarding_change(notification: &AppleNotification) {
    let masked_email = notification
        .email
        .as_deref()
        .map_or_else(String::new, mask_email);
    let private_relay = notification.is_private_email;
    info!(
        provider = APPLE_PROVIDER,
        event_type = notification.event.as_str(),
        email = %masked_email,
        private_relay,
        "Apple changed forwarding to an account's relay address"
    );
}
