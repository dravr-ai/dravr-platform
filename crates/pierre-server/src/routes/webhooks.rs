// ABOUTME: Webhook endpoints for provider push events (WHOOP, Strava, Wahoo, Garmin) — validate, resolve the owner, sync
// ABOUTME: Strava: a write fetches and scans new runs, a delete evicts the row, a deauthorization disconnects; WHOOP syncs
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// The owner sync a push starts, queued as a Cloud Tasks delivery.
pub(super) mod owner_sync;

use std::collections::HashMap;
use std::future::ready;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
#[cfg(feature = "provider-wahoo")]
use axum::routing::post;
use axum::{Json, Router};
use dravr_enforme::error::EnformeError;
use dravr_enforme::SyncOrchestrator;
use dravr_tronc::dates::Timestamp;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};
use uuid::Uuid;

use pierre_core::constant_time::matches_configured_secret;
use pierre_core::constants::oauth_providers;
use pierre_core::models::{Activity, TenantId};
use pierre_providers::backend_resolver::{activity_origin, backend_pair_for};
use pierre_providers::core::ActivityQueryParams;
use pierre_services::oauth_flow::OAuthService;
use pierre_services::owed_deletion;
use pierre_services::personal_bests::is_measured_sport;
use pierre_services::provider_revocation::DisconnectReason;
use pierre_services::sync_failure_notice::{health_sync_failure_is_told, sync_pass_landed};
use pierre_services::user_removal::ProviderDisconnector;
use pierre_services::webhook_owner::{resolve_webhook_owner, WebhookOwner, WebhookTarget};
use pierre_tool_runtime::activity_fetch::read_exact_backend;
use pierre_tool_runtime::runtime::ToolRuntime;

use crate::mcp::resources::ServerContext;
#[cfg(feature = "provider-garmin")]
use crate::routes::garmin_webhook;
use crate::routes::strava_webhook_gate::{subscription_refusal, STRAVA_OWNER_FETCH_GATE};
#[cfg(feature = "provider-wahoo")]
use crate::routes::wahoo_webhook::wahoo_event;
use crate::services::grant_withdrawal::GrantWithdrawal;
use crate::services::personal_best_seed::exact_provider;
use owner_sync::OwnerSync;

/// The header carrying the time WHOOP signed a payload at, which names the
/// owner sync it queues.
const WHOOP_SIGNATURE_TIMESTAMP_HEADER: &str = "x-whoop-signature-timestamp";

/// How far before the announced event a Strava webhook-triggered fetch reads.
///
/// Strava's payload carries only ids and the event time; the activity itself
/// can have been recorded days earlier (a watch that uploads late, a manual
/// entry backdated to the ride), so the window opens well before the event
/// rather than at it. A week bounds the read while still covering every
/// realistic upload delay.
const STRAVA_WEBHOOK_LOOKBACK_DAYS: i64 = 7;

/// Cap on rows a Strava webhook-triggered fetch reads.
///
/// The window is one week, and a busy week is tens of activities, never
/// hundreds; the cap only guards against an unbounded read.
const STRAVA_WEBHOOK_FETCH_LIMIT: usize = 50;

/// Webhook routes for provider push notifications.
///
/// WHOOP pushes a signed event per changed record; Strava pushes an id-only
/// event per activity change; Wahoo posts a workout summary. Each route
/// answers the provider at once and starts the owner's sync through
/// [`owner_sync::start`]: a Cloud Tasks delivery that runs it inside a
/// request of its own, or, with no queue, the drain-tracked spawner.
#[derive(Debug)]
pub struct WebhookRoutes;

impl WebhookRoutes {
    /// Mount webhook routes for all supported providers.
    ///
    /// The verification handlers do no async work, so they are plain
    /// functions wrapped in [`ready`]. Where Cloud Tasks delivers, the
    /// owner-sync deliveries are mounted beside the pushes.
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        let router = Router::new()
            .route(
                "/webhooks/whoop",
                get(|query: Query<HashMap<String, String>>| {
                    ready(Self::whoop_verification(&query))
                })
                .post(Self::handle_whoop_event),
            )
            .route(
                "/webhooks/strava",
                get(
                    |State(resources): State<Arc<ServerContext>>,
                     query: Query<HashMap<String, String>>| {
                        ready(Self::strava_verification(
                            &query,
                            resources
                                .common
                                .config
                                .webhooks
                                .strava_verify_token
                                .as_ref()
                                .map(ExposeSecret::expose_secret),
                        ))
                    },
                )
                .post(
                    |State(resources): State<Arc<ServerContext>>, body: Bytes| async move {
                        Self::strava_event(&resources, &body).await
                    },
                ),
            );
        // Wahoo posts workout summaries to a sub-path: the billing router
        // claims the single segment `/webhooks/{provider}`. The developer
        // portal's `webhook_url` names this path.
        #[cfg(feature = "provider-wahoo")]
        let router = router.route(
            "/webhooks/wahoo/workouts",
            post(
                |State(resources): State<Arc<ServerContext>>, body: Bytes| async move {
                    wahoo_event(&resources, &body).await
                },
            ),
        );
        // Garmin posts every summary type to its own sub-path, under the
        // path token its developer portal is configured with.
        #[cfg(feature = "provider-garmin")]
        let router = router.merge(garmin_webhook::routes(&resources));
        router
            .merge(owner_sync::routes(&resources))
            .with_state(resources)
    }

    /// WHOOP webhook verification challenge (GET).
    ///
    /// WHOOP sends a GET with a `challenge` query parameter to verify the
    /// endpoint; echoing it back proves ownership.
    fn whoop_verification(query: &HashMap<String, String>) -> (StatusCode, String) {
        let challenge = query.get("challenge").cloned().unwrap_or_default();
        (StatusCode::OK, challenge)
    }

    /// WHOOP webhook event handler (POST).
    ///
    /// The orchestrator's WHOOP provider verifies the `x-whoop-signature`
    /// HMAC of the `x-whoop-signature-timestamp` and the body, keyed with
    /// the WHOOP app's client secret (`webhooks.whoop_secret`, read from
    /// `WHOOP_WEBHOOK_SECRET` at startup), refuses a
    /// timestamp outside its replay window, and parses the body into events.
    /// Each event names the WHOOP-side user id; that id is mapped to the one
    /// platform user whose WHOOP token carries it (captured at token exchange
    /// and on refresh), and that user's health sync is started through
    /// [`owner_sync::start`]. Several events for one user in a payload run one
    /// sync.
    ///
    /// A body that fails validation is refused with 401 and nothing is
    /// synced; an unparseable one with 400; a missing secret with 503.
    ///
    /// A `WHOOP_WEBHOOK_SECRET` that is set but blank is a missing secret,
    /// refused here before the orchestrator runs: a signature under the
    /// empty key is one anyone can make.
    async fn handle_whoop_event(
        State(resources): State<Arc<ServerContext>>,
        headers: HeaderMap,
        body: Bytes,
    ) -> StatusCode {
        info!(
            provider = "whoop",
            body_len = body.len(),
            has_signature = headers.contains_key("x-whoop-signature"),
            "Received WHOOP webhook event"
        );

        let orchestrator = match whoop_orchestrator(&resources) {
            Ok(orchestrator) => orchestrator,
            Err(status) => return status,
        };

        let events = match orchestrator.handle_webhook("whoop", &headers, &body).await {
            Ok(events) => events,
            Err(e) => {
                warn!(error = %e, "WHOOP webhook refused; nothing synced");
                return whoop_refusal_status(&e);
            }
        };

        // The orchestrator verified this header under the signature.
        let sent_at = headers
            .get(WHOOP_SIGNATURE_TIMESTAMP_HEADER)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        for sync in OwnerSync::whoop(&events, sent_at) {
            owner_sync::start(&resources, sync).await;
        }

        StatusCode::OK
    }

    // ========================================================================
    // Strava webhooks
    // ========================================================================

    /// Strava webhook subscription validation callback (GET).
    ///
    /// Strava sends a GET with `hub.mode`, `hub.challenge`, and `hub.verify_token`
    /// to validate the endpoint. Must respond within 15 seconds with the challenge.
    /// Only ONE subscription is allowed per Strava app (not per-user); the
    /// `pierre-cli strava-webhook subscribe` command registers it with the
    /// same `STRAVA_WEBHOOK_VERIFY_TOKEN` this handler checks.
    fn strava_verification(
        query: &HashMap<String, String>,
        expected_token: Option<&str>,
    ) -> (StatusCode, Json<serde_json::Value>) {
        let mode = query.get("hub.mode").cloned().unwrap_or_default();
        let challenge = query.get("hub.challenge").cloned().unwrap_or_default();
        let verify_token = query.get("hub.verify_token").cloned().unwrap_or_default();

        // Validate the verify token against our configured secret. An unset
        // or blank token refuses every handshake (`matches_configured_secret`):
        // an empty expected value would otherwise let anyone register a
        // subscription against this route.
        let token_matches = expected_token.is_some_and(|expected| {
            matches_configured_secret(expected.as_bytes(), verify_token.as_bytes())
        });

        if mode != "subscribe" || !token_matches {
            warn!(
                mode = %mode,
                "Strava webhook verification failed: invalid mode or verify_token"
            );
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({"error": "verification failed"})),
            );
        }

        info!("Strava webhook subscription verified");

        // Strava expects: {"hub.challenge": "<challenge_value>"}
        (
            StatusCode::OK,
            Json(serde_json::json!({"hub.challenge": challenge})),
        )
    }

    /// Strava webhook event handler (POST).
    ///
    /// Strava pushes event notifications with minimal payload:
    /// `{ "object_type": "activity", "object_id": 123, "aspect_type": "create",
    ///    "owner_id": 456, "subscription_id": 789, "event_time": 1234567890 }`
    ///
    /// The payload only carries ids. For an activity create or update, the
    /// owner is resolved from the Strava athlete id and their recent
    /// activities are fetched through the platform's OAuth activity path by
    /// the sync [`owner_sync::start`] starts (see [`sync_strava_owner`]),
    /// inside a Cloud Tasks delivery of its own where turns run on Cloud
    /// Tasks; the fetch writes
    /// through to the activity cache with the freshness mark. A delete
    /// evicts the activity's cached row ([`evict_deleted_strava_activity`])
    /// and fetches nothing. An athlete event whose `updates` carry
    /// `"authorized": "false"` means the athlete revoked Dravr on Strava's
    /// side: they are disconnected and their Strava data purged
    /// ([`disconnect_deauthorized_strava_owner`]). Other athlete events are
    /// acknowledged and left alone.
    ///
    /// The eviction and the purge are awaited before the event is answered.
    /// A delete whose owner could not be looked up, or whose erasure failed,
    /// is answered 503, so Strava pushes it again (up to three attempts in
    /// all) and the next attempt finishes it; one that names no owner here
    /// is answered 200.
    /// Strava never resends an event it got a 200 for, so work left to run
    /// after the answer — where a Cloud Run instance with `cpu_idle` has no
    /// CPU for it and may be reaped — would leave a deleted ride cached, or
    /// data the athlete withdrew, for good (carnet#1352).
    ///
    /// An event whose `subscription_id` is not one this deployment
    /// registered is refused with 403, and every event with 503 while
    /// `STRAVA_WEBHOOK_SUBSCRIPTION_ID` is unset (see `strava_webhook_gate`).
    async fn strava_event(resources: &Arc<ServerContext>, body: &[u8]) -> StatusCode {
        let event: StravaWebhookEvent = match serde_json::from_slice(body) {
            Ok(e) => e,
            Err(e) => {
                warn!(error = %e, "Failed to parse Strava webhook payload");
                return StatusCode::BAD_REQUEST;
            }
        };

        info!(
            object_type = %event.object_type,
            object_id = %event.object_id,
            aspect_type = %event.aspect_type,
            owner_id = %event.owner_id,
            subscription_id = %event.subscription_id,
            event_time = %event.event_time,
            "Received Strava webhook event"
        );

        // Strava does not sign events: the registered subscription id is the
        // one thing a genuine event carries that a forger must guess.
        if let Some(refusal) = subscription_refusal(
            event.subscription_id,
            &resources.common.config.webhooks.strava_subscription_ids,
        ) {
            return refusal;
        }

        if event.is_deauthorization() {
            disconnect_deauthorized_strava_owner(resources, &event).await;
            return StatusCode::OK;
        }
        if event.is_activity_delete() {
            return match evict_deleted_strava_activity(resources, &event).await {
                ErasureOutcome::Done => StatusCode::OK,
                // Strava pushes an event again, up to three attempts in all,
                // when it is not answered 200: the next attempt erases what
                // this one could not.
                ErasureOutcome::Failed => StatusCode::SERVICE_UNAVAILABLE,
            };
        }
        if !event.is_activity_write() {
            return StatusCode::OK;
        }

        owner_sync::start(resources, OwnerSync::strava(event)).await;
        StatusCode::OK
    }
}

/// The orchestrator a WHOOP event is validated by, or the 503 the route
/// answers when it cannot verify one at all.
///
/// Both refusals come before the orchestrator runs: no orchestrator is
/// configured, or `WHOOP_WEBHOOK_SECRET` was unset or blank at startup
/// (`webhooks.whoop_secret`). The orchestrator's WHOOP provider keys its HMAC
/// with that same configured secret and holds none in this case, so the
/// refusal here answers 503 rather than the provider's validation error.
fn whoop_orchestrator(resources: &ServerContext) -> Result<Arc<SyncOrchestrator>, StatusCode> {
    let Some(orchestrator) = resources.fitness.sync_orchestrator.clone() else {
        warn!("WHOOP webhook received but sync orchestrator is not configured");
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    if resources.common.config.webhooks.whoop_secret.is_none() {
        warn!("WHOOP webhook refused: WHOOP_WEBHOOK_SECRET is unset or blank; nothing synced");
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(orchestrator)
}

/// The HTTP status a refused WHOOP webhook answers with.
///
/// A signature that does not verify is the caller's problem (401); a body
/// the provider cannot parse is malformed (400); a missing secret or an
/// unregistered provider is this server's configuration (503), which WHOOP
/// retries once it is fixed.
fn whoop_refusal_status(error: &EnformeError) -> StatusCode {
    match error {
        EnformeError::WebhookValidationFailed { .. } => StatusCode::UNAUTHORIZED,
        EnformeError::SerializationError { .. } => StatusCode::BAD_REQUEST,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

/// Resolve the platform user a Strava or WHOOP push event names.
///
/// The id is captured into `provider_user_id` when the token is stored, so it
/// resolves to exactly one `(user, tenant)`. These handlers sync with the
/// owner's own stored token, so only a direct token owner can be served: a
/// member that [`resolve_webhook_owner`] reaches through a coach's confirmed
/// link has no token of their own here, and the event is skipped and logged
/// rather than synced with a token that does not exist. An unknown owner is
/// skipped and logged too — a push event is never broadcast to every
/// connected user. A provider account that belonged to a deleted account is
/// refused by its tombstone, which the resolver logs without the
/// provider-side id.
///
/// A lookup that fails is logged and read as no owner here; a handler that
/// must tell the two apart reads [`lookup_owner`].
pub(super) async fn resolve_owner(
    resources: &ServerContext,
    provider: &str,
    provider_user_id: &str,
) -> Option<WebhookOwner> {
    lookup_owner(resources, provider, provider_user_id)
        .await
        .ok()
        .flatten()
}

/// [`resolve_owner`], with a lookup that failed (the store could not be
/// read) answered `Err`, logged, rather than taken for no owner.
async fn lookup_owner(
    resources: &ServerContext,
    provider: &str,
    provider_user_id: &str,
) -> Result<Option<WebhookOwner>, ()> {
    let owner =
        match resolve_webhook_owner(&resources.common.repos, provider, provider_user_id).await {
            Ok(WebhookTarget::Owner(owner)) => {
                if let Some(coach) = owner.read_through {
                    info!(
                        provider = %provider,
                        user_id = %owner.user_id,
                        link_id = %coach.link_id,
                        coach_user_id = %coach.coach_user_id,
                        "webhook names a member read through their coach's connection; this \
                         handler syncs with the owner's own token, so it is skipped"
                    );
                    return Ok(None);
                }
                Some(owner)
            }
            Ok(WebhookTarget::Tombstoned { .. }) => None,
            Ok(WebhookTarget::Nobody) => {
                warn!(
                    provider = %provider,
                    provider_user_id = %provider_user_id,
                    "webhook for an unknown provider user id — no linked user; skipping"
                );
                None
            }
            Err(e) => {
                error!(
                    provider = %provider,
                    provider_user_id = %provider_user_id,
                    error = %e,
                    "failed to resolve webhook owner to a user"
                );
                return Err(());
            }
        };
    Ok(owner)
}

/// Stamp the provider's `last_sync` for the owner: the sync happened now.
pub(super) async fn stamp_last_sync(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: &str,
    provider: &str,
) {
    let tenant = match TenantId::parse_str(tenant_id) {
        Ok(tenant) => tenant,
        Err(e) => {
            warn!(user_id = %user_id, provider = %provider, error = %e, "webhook owner carries an unparseable tenant id");
            return;
        }
    };
    if let Err(e) = resources
        .common
        .repos
        .oauth_tokens
        .update_provider_last_sync(user_id, tenant, provider, Timestamp::now())
        .await
    {
        warn!(user_id = %user_id, provider = %provider, error = %e, "failed to stamp last_sync after webhook sync");
    }
}

/// Report a webhook sync's outcome to the sync-failure notices: a landed sync
/// re-arms the notice, a failed one tells the athlete once.
pub(super) async fn report_sync(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: &str,
    provider: &str,
    landed: bool,
) {
    let Ok(tenant) = TenantId::parse_str(tenant_id) else {
        warn!(user_id = %user_id, provider = %provider, "webhook owner carries an unparseable tenant id");
        return;
    };
    let notices = resources.sync_failure_notices();
    if landed {
        notices.sync_landed(user_id, tenant, provider).await;
    } else {
        notices.sync_failed(user_id, tenant, provider).await;
    }
}

/// Fetch the recent activities of the user whose Strava athlete id a webhook
/// named.
///
/// Goes through [`read_exact_backend`]: it authenticates the Strava grant
/// itself (refreshing the token when needed), never the session the
/// athlete's reads serve first, so a webhook never starts a session read
/// (carnet#1494). It fetches the window that opens
/// [`STRAVA_WEBHOOK_LOOKBACK_DAYS`] before the event, and writes the rows
/// through to the activity cache with the freshness mark. A successful fetch
/// stamps `last_sync`; the athlete is notified only when the window held at
/// least one activity. The runs the window brought in that were never
/// measured are then scanned for personal records ([`scan_new_runs`]).
///
/// Fetches go through [`STRAVA_OWNER_FETCH_GATE`]: an event arriving within
/// the debounce window of the owner's last fetch waits for one trailing fetch
/// at the window's end, or folds into the one already pending. A trailing
/// fetch still waiting when the drain signal fires is dropped; the next sync
/// picks its activity up.
async fn sync_strava_owner(resources: &Arc<ServerContext>, event: &StravaWebhookEvent) {
    let owner_id = event.owner_id.to_string();
    let Some(WebhookOwner {
        user_id, tenant_id, ..
    }) = resolve_owner(resources, "strava", &owner_id).await
    else {
        return;
    };

    let drain = resources.common.turns.drain_token();
    if !STRAVA_OWNER_FETCH_GATE.wait_for_turn(user_id, drain).await {
        return;
    }

    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(resources);
    let params = ActivityQueryParams {
        after: Some(event.fetch_window_start()),
        before: None,
        limit: Some(STRAVA_WEBHOOK_FETCH_LIMIT),
        offset: None,
    };

    match read_exact_backend(&runtime, "strava", user_id, &tenant_id, &params).await {
        Ok(activities) => {
            land_strava_fetch(resources, event, user_id, &tenant_id, &activities).await;
        }
        Err(e) => {
            warn!(
                user_id = %user_id,
                strava_owner_id = %owner_id,
                error = %e,
                auth_required = e.provider_auth_required_provider().is_some(),
                "Strava webhook-triggered activity fetch failed"
            );
            // A dead credential is the disconnect notice's to tell about.
            if e.provider_auth_required_provider().is_none() {
                report_sync(resources, user_id, &tenant_id, "strava", false).await;
            }
        }
    }
}

/// Erase an activity the athlete deleted on Strava.
///
/// Nothing is fetched: the activity is gone. It is erased through the
/// activity store ([`LiveActivityStore::erase`]), which forgets its record,
/// remembers the deletion so no later read of Strava brings it back, and
/// stops serving it: its cached row, its samples and its gear attribution.
/// Kept, the row would stay on Home and in the coach's answers, and every
/// later refresh of its window that Strava answers empty — the athlete
/// deleted their only ride of the month — would be judged an empty answer
/// over cached rides and reported as a failed sync.
///
/// Every key Strava's runs are read under is erased: the grant's, and the
/// session's (`backend_pair_for`) when it holds its own copy of the run
/// under the same id. Left, that copy would still be served, and would keep
/// the personal best the run set, which goes with the run's last copy.
///
/// The pair of shoes the run was attributed to lets it go first, or hands it
/// to another provider's copy of the same workout; the row is evicted even
/// when that release fails, since a row kept past its deletion costs every
/// refresh of its window, where a kept attribution costs only the pair's
/// total.
///
/// Each key's erasure deletes its cached row and what is kept beside it in
/// one transaction, so a failed one leaves the copy served whole and is
/// answered [`ErasureOutcome::Failed`]: Strava then pushes the event again,
/// and the next attempt finds the copy and erases it. A session copy that
/// cannot be read is a failure too, never taken for no copy, and so is an
/// owner the store could not be read for, never taken for no owner (that
/// one is answered 200: nobody here holds the run). A grant's row that no
/// longer decodes is erased all the same: the deletion never needs it to.
///
/// [`LiveActivityStore::erase`]: pierre_services::live_activities::LiveActivityStore::erase
async fn evict_deleted_strava_activity(
    resources: &ServerContext,
    event: &StravaWebhookEvent,
) -> ErasureOutcome {
    let owner_id = event.owner_id.to_string();
    // An owner the store could not be read for is not "no owner": Strava
    // pushes the event again for the next attempt to find them.
    let Ok(owner) = lookup_owner(resources, "strava", &owner_id).await else {
        return ErasureOutcome::Failed;
    };
    let Some(WebhookOwner {
        user_id, tenant_id, ..
    }) = owner
    else {
        return ErasureOutcome::Done;
    };
    let Ok(tenant) = TenantId::parse_str(&tenant_id) else {
        warn!(user_id = %user_id, "webhook owner carries an unparseable tenant id");
        return ErasureOutcome::Done;
    };
    let activity_id = event.object_id.to_string();
    let mut outcome = ErasureOutcome::Done;
    for key in backend_pair_for(oauth_providers::STRAVA) {
        if erase_strava_copy(resources, user_id, tenant, &key, &activity_id).await
            == ErasureOutcome::Failed
        {
            outcome = ErasureOutcome::Failed;
        }
    }
    outcome
}

/// Erase the copy of Strava's activity `activity_id` cached under `key`.
///
/// The grant's own key is always erased; a mirror key only when it holds a
/// copy of that run ([`holds_strava_copy`]). A copy that could not be read
/// or erased answers [`ErasureOutcome::Failed`].
async fn erase_strava_copy(
    resources: &ServerContext,
    user_id: Uuid,
    tenant: TenantId,
    key: &str,
    activity_id: &str,
) -> ErasureOutcome {
    if key != oauth_providers::STRAVA {
        match holds_strava_copy(resources, user_id, tenant, key, activity_id).await {
            Ok(true) => {}
            Ok(false) => return ErasureOutcome::Done,
            Err(()) => {
                owe_unreadable_copy(resources, user_id, tenant, key, activity_id).await;
                return ErasureOutcome::Failed;
            }
        }
    }
    match resources
        .common
        .live_activities
        .erase(user_id, tenant, key, activity_id)
        .await
    {
        Ok(held) => {
            info!(
                user_id = %user_id,
                activity_id = %activity_id,
                source = %key,
                held,
                "Strava webhook: deleted activity erased"
            );
            ErasureOutcome::Done
        }
        Err(e) => {
            warn!(
                user_id = %user_id,
                activity_id = %activity_id,
                source = %key,
                error = %e,
                "Strava webhook: deleted activity could not be erased; Strava is asked to push it again"
            );
            ErasureOutcome::Failed
        }
    }
}

/// Whether a Strava delete was erased under every key that holds a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErasureOutcome {
    /// Every copy is erased, or there was none to erase: the event is done.
    Done,
    /// A copy could not be erased, or could not be read, or the owner could
    /// not be looked up: the event is answered so Strava pushes it again.
    Failed,
}

/// Owe the erase of the mirror key `key`'s copy of Strava's activity
/// `activity_id`, which could not be read: past Strava's redeliveries the
/// resume sweep reads the copy again and erases it once it reads as
/// Strava's (carnet#2034).
async fn owe_unreadable_copy(
    resources: &ServerContext,
    user_id: Uuid,
    tenant: TenantId,
    key: &str,
    activity_id: &str,
) {
    if let Err(e) = owed_deletion::record(
        &resources.common.repos,
        owed_deletion::ERASE_STRAVA_COPY,
        tenant,
        user_id,
        key,
        activity_id,
    )
    .await
    {
        warn!(user_id = %user_id, activity_id = %activity_id, source = %key, error = %e, "Strava webhook: an unreadable session copy's erase could not be owed; only Strava's redelivery re-runs it");
    }
}

/// Whether the mirror key `key` holds a cached copy of Strava's activity
/// `activity_id`: the session's read of the run the grant's copy is, under
/// the same id. The bare mirror stamp can carry another service's rows,
/// whose ids name nothing of Strava's, so a row read from elsewhere is left.
/// `Err` when the row cannot be read.
async fn holds_strava_copy(
    resources: &ServerContext,
    user_id: Uuid,
    tenant: TenantId,
    key: &str,
    activity_id: &str,
) -> Result<bool, ()> {
    match resources
        .common
        .repos
        .activity_cache
        .get_cached_activity(user_id, &tenant, key, activity_id)
        .await
    {
        Ok(cached) => Ok(cached.is_some_and(|activity| {
            activity_origin(activity.provider(), activity.source()) == oauth_providers::STRAVA
        })),
        Err(e) => {
            warn!(
                user_id = %user_id,
                activity_id = %activity_id,
                source = %key,
                error = %e,
                "Strava webhook: the session's copy of a deleted activity could not be read"
            );
            Err(())
        }
    }
}

/// Withdraw an athlete who revoked Dravr's access on Strava's side.
///
/// Strava's API agreement makes the athlete's consent withdrawal a deletion
/// obligation, and the deauthorization event is how Strava says it happened.
/// The owner's grant is disconnected through the same chokepoint as their
/// own disconnect, with [`DisconnectReason::ProviderRevoked`]: the grant is
/// already gone, so nothing is sent upstream, and its token, its connection
/// and every row Strava contributed are deleted, with the purge's attestation
/// row. Their sign-in session, if they hold one, keeps serving them; an
/// athlete the grant served alone is told to sign in again
/// ([`GrantWithdrawal`]). A failure is logged at ERROR, since it leaves data
/// the athlete withdrew.
async fn disconnect_deauthorized_strava_owner(
    resources: &Arc<ServerContext>,
    event: &StravaWebhookEvent,
) {
    let owner_id = event.owner_id.to_string();
    let Some(WebhookOwner {
        user_id, tenant_id, ..
    }) = resolve_owner(resources, "strava", &owner_id).await
    else {
        return;
    };
    let Ok(tenant) = TenantId::parse_str(&tenant_id) else {
        error!(
            user_id = %user_id,
            "Strava deauthorization: the webhook owner carries an unparseable tenant id; nothing was deleted"
        );
        return;
    };
    // The grant alone goes: a sign-in session of the athlete's keeps serving
    // them, and an athlete the grant served alone is told to sign in again
    // (carnet#1494).
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(resources);
    let withdrawal = GrantWithdrawal::new(
        OAuthService::new(resources.data(), Arc::clone(&resources.common.config)),
        runtime,
    );
    match withdrawal
        .disconnect(user_id, "strava", tenant, DisconnectReason::ProviderRevoked)
        .await
    {
        Ok(_) => info!(
            user_id = %user_id,
            tenant_id = %tenant,
            "Strava deauthorization: the athlete's Strava grant is disconnected and its data deleted"
        ),
        Err(e) => error!(
            user_id = %user_id,
            tenant_id = %tenant,
            error = %e,
            "Strava deauthorization: the disconnect failed; the athlete's Strava data may remain"
        ),
    }
}

/// Record what a webhook-triggered Strava fetch landed: stamp `last_sync`,
/// re-arm the sync-failure notice, then scan the new runs for personal
/// records.
async fn land_strava_fetch(
    resources: &Arc<ServerContext>,
    event: &StravaWebhookEvent,
    user_id: Uuid,
    tenant_id: &str,
    activities: &[Activity],
) {
    let fetched = activities.len();
    info!(
        user_id = %user_id,
        strava_owner_id = %event.owner_id,
        object_id = %event.object_id,
        aspect_type = %event.aspect_type,
        fetched,
        "Strava webhook-triggered activity fetch completed"
    );
    stamp_last_sync(resources, user_id, tenant_id, "strava").await;
    report_sync(resources, user_id, tenant_id, "strava", true).await;
    scan_new_runs(resources, user_id, tenant_id, activities).await;
}

/// Measure the runs a Strava fetch brought in that no earlier sync or history
/// walk measured, and — once the walk of the athlete's history is complete —
/// tell them about each all-time best one sets (`PersonalBests::scan_new_runs`:
/// one streams request per new run, once, from the shared Strava budget).
/// Best-effort: the fetch it follows has already landed, so a failure here is
/// logged and the unmeasured runs wait for the next sync.
async fn scan_new_runs(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: &str,
    activities: &[Activity],
) {
    if !activities
        .iter()
        .any(|activity| is_measured_sport(activity.sport_type()))
    {
        return;
    }
    let Ok(tenant) = TenantId::parse_str(tenant_id) else {
        warn!(user_id = %user_id, "webhook owner carries an unparseable tenant id; runs not scanned");
        return;
    };
    let Some(provider) =
        exact_provider(resources, oauth_providers::STRAVA, user_id, tenant_id).await
    else {
        return;
    };
    if let Err(e) = resources
        .personal_bests()
        .scan_new_runs(provider.as_ref(), user_id, tenant, activities)
        .await
    {
        warn!(user_id = %user_id, error = %e, "could not scan the fetched runs for best efforts");
    }
}

/// Run the health sync of the user whose WHOOP id a validated event named.
///
/// The orchestrator syncs every data type the WHOOP provider supplies from
/// the user's cursors, so one call picks up whatever the event announced.
/// New records are landed by [`land_whoop_records`]; a sync that found none,
/// failed, or could not sync a data type ([`sync_pass_landed`]) leaves
/// `last_sync` and the SSE stream alone. A sync that found none re-arms the
/// sync-failure notices; one that could not sync a data type is told to them
/// as a failure (carnet#2112), and one that failed as
/// [`report_whoop_sync_error`] says.
async fn sync_whoop_owner(
    resources: &Arc<ServerContext>,
    orchestrator: &SyncOrchestrator,
    provider_user_id: &str,
) {
    let Some(WebhookOwner {
        user_id, tenant_id, ..
    }) = resolve_owner(resources, "whoop", provider_user_id).await
    else {
        return;
    };

    match orchestrator.sync_user(&user_id.to_string(), "whoop").await {
        // A data type it could not sync: the records it did store stay, but
        // nothing is stamped or re-armed, as the scheduled pass does (carnet#2112).
        Ok(result) if !sync_pass_landed(&result) => {
            log_unlanded_whoop_sync(
                user_id,
                provider_user_id,
                result.records_created,
                result.records_errored,
            );
            report_sync(resources, user_id, &tenant_id, "whoop", false).await;
        }
        Ok(result) if result.records_created > 0 => {
            land_whoop_records(
                resources,
                user_id,
                &tenant_id,
                provider_user_id,
                result.records_created,
            )
            .await;
        }
        Ok(_) => {
            info!(
                user_id = %user_id,
                whoop_user_id = %provider_user_id,
                "WHOOP webhook-triggered sync found no new records"
            );
            report_sync(resources, user_id, &tenant_id, "whoop", true).await;
        }
        Err(e) => {
            report_whoop_sync_error(resources, user_id, &tenant_id, provider_user_id, &e).await;
        }
    }
}

/// Log a WHOOP webhook sync that ended without an error but could not sync
/// `data_types_failed` data types: it did not land, so `last_sync` is kept
/// and the athlete is told it failed.
fn log_unlanded_whoop_sync(
    user_id: Uuid,
    provider_user_id: &str,
    records_created: u32,
    data_types_failed: u32,
) {
    warn!(
        user_id = %user_id,
        whoop_user_id = %provider_user_id,
        records_created,
        data_types_failed,
        "WHOOP webhook-triggered sync did not land; last_sync is kept"
    );
}

/// Log a WHOOP webhook sync that ended on `error`, and tell the athlete when
/// it is a failure they are told of ([`health_sync_failure_is_told`]).
async fn report_whoop_sync_error(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: &str,
    provider_user_id: &str,
    error: &EnformeError,
) {
    warn!(
        user_id = %user_id,
        whoop_user_id = %provider_user_id,
        error = %error,
        "WHOOP webhook-triggered sync failed"
    );
    if health_sync_failure_is_told(error) {
        report_sync(resources, user_id, tenant_id, "whoop", false).await;
    }
}

/// Record that a WHOOP webhook sync created `records` for the owner: stamp
/// `last_sync` and re-arm the sync-failure notice.
async fn land_whoop_records(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: &str,
    provider_user_id: &str,
    records: u32,
) {
    info!(
        user_id = %user_id,
        whoop_user_id = %provider_user_id,
        records,
        "WHOOP webhook-triggered sync completed"
    );
    stamp_last_sync(resources, user_id, tenant_id, "whoop").await;
    report_sync(resources, user_id, tenant_id, "whoop", true).await;
}

/// Strava webhook event payload.
///
/// Strava sends minimal event data — only IDs and event type.
/// The activities themselves are fetched separately via the API.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct StravaWebhookEvent {
    /// Type of object: "activity" or "athlete"
    object_type: String,
    /// Strava resource ID (`activity_id` or `athlete_id`)
    object_id: u64,
    /// Event type: "create", "update", or "delete"
    aspect_type: String,
    /// Strava athlete ID who owns the object
    owner_id: u64,
    /// The subscription the event was delivered for; must be one of the
    /// server config's `webhooks.strava_subscription_ids`
    subscription_id: u64,
    /// Unix timestamp of the event
    event_time: u64,
    /// What changed. Strava sends `{"authorized": "false"}` on an athlete
    /// event when the athlete revokes the app; activity updates name the
    /// fields that changed.
    #[serde(default)]
    updates: HashMap<String, serde_json::Value>,
}

impl StravaWebhookEvent {
    /// Whether the event announces an activity that now exists on Strava.
    ///
    /// Only an activity create or update has something to fetch; a delete
    /// ([`Self::is_activity_delete`]) and every athlete event
    /// (deauthorization) do not.
    fn is_activity_write(&self) -> bool {
        self.object_type == "activity"
            && (self.aspect_type == "create" || self.aspect_type == "update")
    }

    /// Whether the event announces that the athlete revoked Dravr's access:
    /// an athlete event whose `updates` set `authorized` to false, which
    /// Strava sends as the string `"false"`.
    fn is_deauthorization(&self) -> bool {
        self.object_type == "athlete"
            && self.updates.get("authorized").is_some_and(|authorized| {
                authorized.as_str() == Some("false") || authorized.as_bool() == Some(false)
            })
    }

    /// Whether the event announces an activity the athlete deleted on Strava.
    fn is_activity_delete(&self) -> bool {
        self.object_type == "activity" && self.aspect_type == "delete"
    }

    /// The owner and the event, as they name the owner sync it queues: a
    /// resent event reads the same, an update of the same activity at
    /// another time does not.
    fn identity(&self) -> String {
        format!(
            "{}/{}/{}/{}/{}",
            self.owner_id, self.object_type, self.object_id, self.aspect_type, self.event_time
        )
    }

    /// Unix timestamp where the fetch window for this event opens.
    ///
    /// [`STRAVA_WEBHOOK_LOOKBACK_DAYS`] before the event time, so an
    /// activity uploaded late is still inside the window. An event time the
    /// clock cannot represent falls back to now.
    fn fetch_window_start(&self) -> i64 {
        let event_time =
            i64::try_from(self.event_time).unwrap_or_else(|_| Timestamp::now().epoch_seconds());
        event_time - STRAVA_WEBHOOK_LOOKBACK_DAYS * 86_400
    }
}
