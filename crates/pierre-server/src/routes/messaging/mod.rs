// ABOUTME: Messaging gateway route module organizing webhook and config handlers
// ABOUTME: Provides MessagingRoutes with router wiring for multi-channel messaging
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Messaging gateway routes
//!
//! This module handles multi-channel messaging endpoints for webhook ingress
//! and channel configuration management. All config endpoints require JWT
//! authentication. Webhook endpoints use channel-specific signature verification.

mod config;
/// Connecting a web coaching group to a group chat: status, connect code, disconnect (carnet#1683).
mod group_connect;
pub(crate) mod linking;
/// Notification doors: each person's door per room, and the room's sheet (carnet#1860).
mod notification_doors;
/// The channels a tenant's people can link — Getting started's chat-app row reads it too.
pub(crate) use config::connectable_channels;
/// The OAuth code-for-identity exchange and its endpoint pairing.
///
/// Re-exported (rather than opening the whole module) so the integration suite
/// can drive the round trip against a local stub: the functions take their
/// endpoints as parameters precisely so this is verifiable without real Slack
/// and Discord apps.
pub use linking::{exchange_code_for_identity, oauth_endpoints, ProviderIdentity};
/// The request Cloud Tasks delivers to run one recorded turn (registre#126).
pub mod internal_turns;
/// Slack interactive action handlers.
///
/// The ops rooms' decisions (approve or reject a sign-up, grant or decline
/// coach access), messaging command callbacks and the athlete's taps.
/// Exposed for the ops-channel authorization unit tests.
pub mod slack_actions;
mod templates;
/// Inbound webhook ingress (signature verification, tenant resolution, dispatch)
/// and Meta `WhatsApp` delivery-status parsing. Exposed for the delivery-status
/// parser unit tests.
pub mod webhooks;

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{delete, get, post, put},
    Json, Router,
};
use secrecy::ExposeSecret;
use serde_json::json;
use std::sync::Arc;

use crate::mcp::resources::ServerContext;
#[cfg(feature = "protocol-rest")]
use crate::routes::coach_access_probe;
#[cfg(feature = "protocol-rest")]
use crate::routes::connect_follow_up;
use crate::routes::routines;
#[cfg(all(feature = "protocol-rest", feature = "provider-sciotte"))]
use crate::routes::sign_in_follow_up;
#[cfg(feature = "client-notifications")]
use crate::routes::unseen_reply;
use axum::Extension;
use pierre_core::errors::AppError;
use pierre_services::channel_adapters::ChannelAdapterFactory;

/// Mount the refused sign-in's follow-up (carnet#1837).
///
/// Cloud Tasks delivers it ten minutes after a provider refused a sign-in,
/// where turns run on Cloud Tasks.
///
/// The path is `sign_in_follow_up::FOLLOW_UP_PATH`, spelled out: the route
/// scan reads only literal paths.
#[cfg(all(feature = "protocol-rest", feature = "provider-sciotte"))]
fn mount_sign_in_follow_up(router: Router<Arc<ServerContext>>) -> Router<Arc<ServerContext>> {
    router.route(
        "/internal/sign-in/follow-up",
        post(sign_in_follow_up::deliver),
    )
}

/// A build without session sign-ins refuses none, so it mounts no follow-up.
#[cfg(not(all(feature = "protocol-rest", feature = "provider-sciotte")))]
fn mount_sign_in_follow_up(router: Router<Arc<ServerContext>>) -> Router<Arc<ServerContext>> {
    router
}

/// Mount a provider connect's follow-up (carnet#1352), delivered by Cloud
/// Tasks right after the connect answered.
///
/// The path is `connect_follow_up::CONNECT_FOLLOW_UP_PATH`, spelled out: the
/// route scan reads only literal paths.
#[cfg(feature = "protocol-rest")]
fn mount_connect_follow_up(router: Router<Arc<ServerContext>>) -> Router<Arc<ServerContext>> {
    router.route(
        "/internal/connect/follow-up",
        post(connect_follow_up::deliver),
    )
}

/// A build without the auth routes connects no provider, so it mounts no
/// follow-up.
#[cfg(not(feature = "protocol-rest"))]
fn mount_connect_follow_up(router: Router<Arc<ServerContext>>) -> Router<Arc<ServerContext>> {
    router
}

/// Mount an Intervals.icu key link's roster probe (carnet#1920), delivered by
/// Cloud Tasks right after the link answered.
///
/// The path is `coach_access_probe::COACH_ACCESS_PROBE_PATH`, spelled out: the
/// route scan reads only literal paths.
#[cfg(feature = "protocol-rest")]
fn mount_coach_access_probe(router: Router<Arc<ServerContext>>) -> Router<Arc<ServerContext>> {
    router.route(
        "/internal/intervals-icu/coach-access-probe",
        post(coach_access_probe::deliver),
    )
}

/// A build without the auth routes links no key, so it mounts no probe.
#[cfg(not(feature = "protocol-rest"))]
fn mount_coach_access_probe(router: Router<Arc<ServerContext>>) -> Router<Arc<ServerContext>> {
    router
}

/// Mount the unseen-reply check an in-app reply queues (carnet#1352).
///
/// The path is `unseen_reply::UNSEEN_REPLY_PATH`, spelled out: the route scan
/// reads only literal paths.
#[cfg(feature = "client-notifications")]
fn mount_unseen_reply(router: Router<Arc<ServerContext>>) -> Router<Arc<ServerContext>> {
    router.route("/internal/chat/unseen-reply", post(unseen_reply::deliver))
}

/// A build without notifications queues no unseen-reply check.
#[cfg(not(feature = "client-notifications"))]
fn mount_unseen_reply(router: Router<Arc<ServerContext>>) -> Router<Arc<ServerContext>> {
    router
}

/// Messaging gateway routes handler
#[derive(Debug)]
pub struct MessagingRoutes;

impl MessagingRoutes {
    /// Create all messaging routes, on the context's own adapter factory.
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        let adapters = Arc::clone(&resources.mcp.channel_adapters);
        Self::routes_with_adapters(resources, adapters)
    }

    /// The same router, built against a caller-supplied adapter factory.
    ///
    /// Production goes through [`Self::routes`], which supplies the factory
    /// the context was built with. This constructor exists so a test driving
    /// the real webhook route can read back the sends its own factory
    /// captured — see [`pierre_services::channel_adapters`] for why that
    /// matters.
    pub fn routes_with_adapters(
        resources: Arc<ServerContext>,
        adapters: Arc<dyn ChannelAdapterFactory>,
    ) -> Router {
        let router = Router::new()
            // Webhook ingress (per-channel signature verification)
            .route(
                "/api/messaging/webhook/{channel}",
                get(webhooks::verify_webhook).post(webhooks::handle_webhook),
            );
        // The turn-run route exists only where Cloud Tasks delivers turns;
        // everywhere else the runner is in-process and the path is absent.
        // So does the routine engine's wake (ADR-036): where turns run
        // in-process, the process is its own waker.
        let router = if resources.common.turn_runner.cloud_tasks().is_some() {
            let router = router
                .route(
                    "/internal/turns/{turn_id}/run",
                    post(internal_turns::run_turn),
                )
                // `routine_waker::WAKE_PATH`, spelled out: the route scan
                // reads only literal paths.
                .route("/internal/routines/wake", post(routines::wake));
            mount_unseen_reply(mount_coach_access_probe(mount_connect_follow_up(
                mount_sign_in_follow_up(router),
            )))
        } else {
            router
        };
        router
            // Channel configuration CRUD
            .route("/api/messaging/channels", get(config::list_channel_configs))
            // Secret-free connectable-channel list for the onboarding picker.
            // Static segment; matchit prioritises it over `/channels/{channel}`.
            .route(
                "/api/messaging/channels/available",
                get(config::list_available_channels),
            )
            .route(
                "/api/messaging/channels/{channel}",
                get(config::get_channel_config),
            )
            .route(
                "/api/messaging/channels/{channel}",
                put(config::upsert_channel_config),
            )
            .route(
                "/api/messaging/channels/{channel}",
                delete(config::delete_channel_config),
            )
            // Channel linking (OAuth/deep-link account verification)
            .route(
                "/api/messaging/link/init/{channel}",
                post(linking::init_channel_link),
            )
            .route(
                "/api/messaging/link/callback/{channel}",
                get(linking::link_callback),
            )
            .route(
                "/api/messaging/link/complete/{channel}",
                post(linking::complete_app_link),
            )
            // Connecting a group to a chat (carnet#1683). With the messaging
            // routes because every answer needs the channel side: the serving
            // bot, its add-to-group link, the poster.
            .route(
                "/api/groups/{group_id}/chat-connection",
                get(group_connect::get_chat_connection)
                    .post(group_connect::create_chat_connection)
                    .delete(group_connect::delete_chat_connection),
            )
            // Notification doors (carnet#1860): where each person is told
            // about a room — the app, its chat app, or both.
            // LIMITATION(registre#1897): /api/notifications/door has no client until the native room sheet lands
            // LIMITATION(registre#1897): /api/groups/{group_id}/notification-door has no client until the native room sheet lands
            // LIMITATION(registre#1897): /api/groups/{group_id}/notification-doors has no client until the native room sheet lands
            .route(
                "/api/notifications/door",
                get(notification_doors::get_personal_door)
                    .put(notification_doors::put_personal_door),
            )
            .route(
                "/api/groups/{group_id}/notification-door",
                get(notification_doors::get_group_door).put(notification_doors::put_group_door),
            )
            .route(
                "/api/groups/{group_id}/notification-doors",
                get(notification_doors::get_room_doors),
            )
            .route("/api/messaging/links", get(linking::list_channel_links))
            .route(
                "/api/messaging/links/{channel}",
                delete(linking::delete_channel_link),
            )
            // Webhook-initiated channel linking (HTML pages, public, no auth)
            .route("/messaging/link/{code}", get(linking::channel_link_page))
            .route("/messaging/link/auth", post(linking::channel_link_auth))
            // Slack interactive actions: ops approve/reject, command postbacks,
            // and buttons standing for the athlete's own words
            .route("/api/ops/slack/actions", post(handle_slack_ops_action))
            // Constructor-time injection: the one factory this router will
            // ever use, chosen by whoever built it.
            .layer(Extension(adapters))
            .with_state(resources)
    }
}

/// Axum handler for Slack interactive actions (button clicks)
///
/// Verifies HMAC-SHA256 signature using `SLACK_SIGNING_SECRET` before
/// delegating to the action handler. Returns 200 immediately on auth failure
/// to avoid Slack retries.
///
/// A `SLACK_SIGNING_SECRET` that is set but blank is answered as an unset one:
/// a request signed under the empty key is one anyone can forge.
async fn handle_slack_ops_action(
    State(resources): State<Arc<ServerContext>>,
    Extension(adapters): Extension<Arc<dyn ChannelAdapterFactory>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, AppError> {
    // Verify signature using the same signing secret as the messaging webhook
    let signing_secret = slack_actions::configured_signing_secret(&resources)
        .ok_or_else(|| AppError::internal("SLACK_SIGNING_SECRET not configured"))?;

    if let Err(e) =
        slack_actions::verify_slack_signature(signing_secret.expose_secret(), &headers, &body)
    {
        tracing::warn!(error = %e, "Slack ops action signature verification failed");
        // Return 200 to prevent Slack from retrying with invalid signature
        return Ok((
            StatusCode::OK,
            Json(json!({ "response_type": "ephemeral", "text": "Signature verification failed" })),
        )
            .into_response());
    }

    match slack_actions::handle_slack_action(&resources, adapters.as_ref(), &headers, &body).await {
        Ok(response) => Ok(response.into_response()),
        Err(e) => {
            tracing::warn!(error = %e, "Slack ops action failed");
            // Return user-friendly error as ephemeral Slack message
            Ok((
                StatusCode::OK,
                Json(
                    json!({ "response_type": "ephemeral", "text": format!("Action failed: {e}") }),
                ),
            )
                .into_response())
        }
    }
}
