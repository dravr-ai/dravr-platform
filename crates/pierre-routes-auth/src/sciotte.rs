// ABOUTME: Session-read provider routes for credential-based login and session management
// ABOUTME: Collects credentials via Pierre's UI, drives login on the dedicated sign-in service
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use secrecy::{ExposeSecret, SecretString};
use std::fmt::{self, Display};
use std::time::Duration;

use crate::sciotte_terms::require_provider_terms;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use dravr_sciotte::models::AuthSession;
use pierre_cache::{Cache, CacheKey, CacheResource};
use pierre_core::constants::oauth_providers::SCIOTTE_TRAININGPEAKS;
use pierre_core::models::TenantId;
use pierre_providers::backend_resolver;
use pierre_providers::registry::global_registry;
use pierre_providers::sciotte_provider::SciotteTarget;
use pierre_services::provider_connected::{self, ConnectVia, ProviderConnected};
use pierre_services::signed_in_session::{persist_sciotte_session, StoredSession};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};
use uuid::Uuid;

use dravr_sciotte::client::SciotteClient;
use dravr_sciotte::wire::{LoginMethod, LoginOutcome, LOGIN_CHALLENGE};
use pierre_providers::sciotte_error::{
    is_login_cancelled, is_login_challenge, is_login_flow_lost, shed_retry_after_secs, to_app_error,
};

use crate::connect_failure::{report_credential_failed, SignInFailure};
#[cfg(feature = "health-sync")]
use crate::connect_follow_up::queue_sign_in_follow_up;
use crate::sciotte_caller::{authenticate, emit_provider_linked_webhook, LinkContext};
use crate::sciotte_cancel::{
    login_cancelled_refusal, refuse_cancelled_attempt, refuse_cancelled_outcome, StepAttempt,
};
pub(crate) use crate::sciotte_login_step::LoginStep;
use crate::sciotte_prefetch::spawn_activity_prefetch;
use crate::sciotte_rejection::{log_sign_in_succeeded, sign_in_refused};
use crate::sciotte_session_reuse::{stored_session_use, StoredSessionUse};
use crate::sciotte_takeover::takeover_required;
use crate::sign_in_follow_up::forget_refusals;
use crate::sign_in_grant::{connected_response, replace_dead_grant};
use crate::trainingpeaks_account::spawn_login_probe;
use crate::AuthRoutesContext;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::redaction::redact_url;
use pierre_middleware::provider_link_token::CONNECT_PROVIDER;

/// The parked remote-login state the platform remembers between the initial
/// login call and its OTP/2FA continuations. The heavy state — parked browser +
/// permit — lives on the service; the platform keeps only this so a
/// continuation can name the right server-side flow *and* alert admins with
/// the right platform on a system failure.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RemoteFlowState {
    /// Service-minted id that names the parked browser. It is the only binding
    /// between the caller and the login *they* started, so every continuation
    /// carries it: the service refuses a continuation without one
    /// (`flow_id_required`), and resumes whichever browser the id names — so an
    /// id that is not the caller's own would persist another athlete's session
    /// under the caller's account.
    pub(crate) flow_id: String,
    /// Backend provider name (`sciotte`, `sciotte_garmin`,
    /// `sciotte_trainingpeaks`, `sciotte_coros`) carried from the login
    /// request. A *system* failure on an OTP/2FA continuation needs it for the
    /// admin alert + friendly copy, because the outcome only reports the
    /// provider on success — never on the intermediate steps or on an `Err`.
    provider: String,
}

/// How long a remembered flow stays usable.
///
/// Mirrors the pending-login window on the service — one window
/// since the session-read satellite's 0.24.0, `DRAVR_SCIOTTE_PENDING_LOGIN_TTL`, 30 minutes
/// by default (carnet#979). It is the cache entry's TTL, so once the
/// service's reaper has released that browser the entry is gone on its own —
/// the id names nothing, and the continuation is refused with actionable copy
/// instead of being answered with the service's `no_pending_login` 404.
pub const REMOTE_FLOW_TTL_SECS: u64 = 1800;

/// Provider namespace of the cache key a parked flow is filed under.
///
/// The *family*, never the backend variant: which backend the flow belongs to
/// (`sciotte`, `sciotte_garmin`, `sciotte_trainingpeaks`, `sciotte_coros`) is
/// what the entry stores, so a continuation — which does not know it yet —
/// could not use it to find the entry.
pub(crate) const REMOTE_FLOW_KEY_PROVIDER: &str = "sciotte";

/// User-facing copy when a continuation arrives with no live flow of the
/// caller's own. `InvalidInput` renders verbatim (see
/// `AppError::sanitized_message`), and both login UIs put the user back on the
/// credential screen from their error phase, so the copy names the one action
/// that works.
const NO_PENDING_LOGIN_MESSAGE: &str =
    "This sign-in is no longer active. Please start the sign-in again.";

/// `details.reason` of that refusal: what tells a login UI the sign-in lapsed
/// rather than failed, without reading the message.
///
/// The hosted login pages word every failure in the athlete's own language,
/// so they act on this and never print [`NO_PENDING_LOGIN_MESSAGE`].
pub const LOGIN_FLOW_EXPIRED_REASON: &str = "login_flow_expired";

/// `details.reason` of the refusal a sign-in the provider stopped at a
/// challenge (a captcha) gets.
///
/// It is the service's own marker, so the login UIs select on the one word
/// the wire already carries. The hosted login pages word that refusal in the
/// athlete's own language from it, and never print the message.
pub const LOGIN_CHALLENGE_REASON: &str = LOGIN_CHALLENGE;

/// `details.reason` of a sign-in that could not complete for a reason that is
/// not the athlete's credentials: the service failed, timed out, or shed the
/// login past its retries.
///
/// A login UI whose card puts the account sign-in first with an OAuth seat
/// free falls back to the provider's OAuth on it (carnet#1477); wrong
/// credentials answer `status: failed` instead and never fall back.
pub const SIGN_IN_UNAVAILABLE_REASON: &str = "sign_in_unavailable";

/// `reason` of an `otp_required` answer to a refused or incomplete code.
///
/// The same sign-in takes another code; the login UIs word the message
/// themselves, never in the provider's own prose.
pub const CODE_REJECTED_REASON: &str = "code_rejected";

/// Cache key naming one athlete's parked session sign-in flow.
///
/// [`CacheKey`] carries the tenant alongside the user, so an entry is only ever
/// reachable by a continuation from the same `(tenant, user)` pair.
fn remote_flow_key(tenant_id: Uuid, user_id: Uuid) -> CacheKey {
    CacheKey::new(
        TenantId::from_uuid(tenant_id),
        user_id,
        REMOTE_FLOW_KEY_PROVIDER.to_owned(),
        CacheResource::SciotteLoginFlow,
    )
}

/// Remember a user's remote login flow for the parked flow's own lifetime.
///
/// The registry is the shared cache, not process-local state: a 2FA
/// continuation can arrive minutes after the login, Cloud Run runs the API on
/// up to three pods with no session affinity, and a revision deploy or a pod
/// restart lands mid-wait — so an entry written while serving the login has to
/// be readable by whichever pod serves the continuation. `pierre_cache` falls
/// back to an in-memory backend when `REDIS_URL` is unset or the `redis`
/// feature is off; that degrades to single-pod behaviour, which is right for
/// local runs and tests and never less safe, because a flow that cannot be
/// recalled is refused rather than resumed blindly.
pub async fn remember_remote_flow(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
    flow_id: String,
    provider: &str,
) {
    remember_remote_flow_for(
        cache,
        tenant_id,
        user_id,
        flow_id,
        provider,
        Duration::from_secs(REMOTE_FLOW_TTL_SECS),
    )
    .await;
}

/// Remember a user's remote login flow for an explicit lifetime.
///
/// Production passes the parked flow's own [`REMOTE_FLOW_TTL_SECS`]; the TTL is
/// what ages the entry out, so it is the whole of the expiry policy.
pub async fn remember_remote_flow_for(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
    flow_id: String,
    provider: &str,
    ttl: Duration,
) {
    let state = RemoteFlowState {
        flow_id,
        provider: provider.to_owned(),
    };
    if let Err(e) = cache
        .set(&remote_flow_key(tenant_id, user_id), &state, ttl)
        .await
    {
        warn!(
            %user_id,
            provider = %provider,
            error = %e,
            "Failed to remember the session sign-in flow — the continuation will be refused"
        );
    }
}

/// The user's remembered remote flow state, when the cache still holds one.
///
/// Expiry is the entry's TTL, matching the service's parked-flow
/// lifetime: past it the id names a browser the reaper has already released, so
/// the entry is gone and counts as no entry at all — sending its id would
/// resume nothing and surface the service's `no_pending_login` 404 as a
/// platform failure. A cache read that *fails* is treated the same way, since
/// refusing a continuation the platform cannot bind is the safe direction.
pub(crate) async fn recall_remote_flow(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Option<RemoteFlowState> {
    match cache
        .get::<RemoteFlowState>(&remote_flow_key(tenant_id, user_id))
        .await
    {
        Ok(state) => state,
        Err(e) => {
            warn!(
                %user_id,
                error = %e,
                "Failed to read the remembered session sign-in flow — treating it as absent"
            );
            None
        }
    }
}

/// The `flow_id` + backend provider of the caller's own parked flow, or a
/// client error naming the recovery.
///
/// The id is the whole of the caller-to-flow binding: `submit-otp` /
/// `select-2fa` authenticate the caller, but the service resumes
/// whichever parked browser the id names, and `remote_login_to_response` then
/// persists that session under the caller's `user_id`/`tenant_id`. The id is
/// therefore only ever the caller's own remembered one; a caller with no live
/// entry is refused here, before any call (the service itself refuses a
/// continuation that names no flow).
///
/// # Errors
///
/// Returns [`AppError::invalid_input`] when the caller has no live flow —
/// they never started a login, or they let the flow lapse.
pub async fn require_remote_flow(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<(String, String), AppError> {
    let Some(flow) = recall_remote_flow(cache, tenant_id, user_id).await else {
        warn!(
            %user_id,
            "Sign-in continuation has no live flow for this caller — refusing before any \
             call to the service"
        );
        return Err(login_flow_expired());
    };
    Ok((flow.flow_id, flow.provider))
}

/// The refusal of a code step whose sign-in is no longer live: the platform
/// holds no flow for the caller, or the service no longer holds the browser
/// the flow named. Both login UIs send the athlete back to the credential
/// screen on [`LOGIN_FLOW_EXPIRED_REASON`].
fn login_flow_expired() -> AppError {
    let mut refusal = AppError::invalid_input(NO_PENDING_LOGIN_MESSAGE);
    refusal.details = Some(Box::new(
        serde_json::json!({ "reason": LOGIN_FLOW_EXPIRED_REASON }),
    ));
    refusal
}

/// The answer to a code step the service failed: a lapsed sign-in when the
/// service no longer holds its browser, and otherwise the system-failure path.
///
/// The sign-in service scales to zero between sign-ins, so the instance that
/// parked a browser can be gone by the time the athlete types the code
/// (carnet#1504). That is a sign-in to start again, not an admin alert. A
/// shed keeps the flow for the retry its `Retry-After` invites; every other
/// failure ends the attempt, and both login UIs send the athlete back to the
/// credential screen, so the flow is forgotten and the next login does not
/// inherit an id the service reaps.
async fn continuation_failure(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant_id: Uuid,
    provider: &str,
    step: &str,
    error: &AppError,
) -> Result<Response, AppError> {
    if is_login_flow_lost(error) {
        forget_remote_flow(&resources.cache, tenant_id, user_id).await;
        report_credential_failed(user_id, tenant_id, provider, SignInFailure::Unavailable);
        return Err(login_flow_expired());
    }
    match login_failure_response(user_id, tenant_id, provider, step, error) {
        Ok(shed) => Ok(shed),
        Err(failure) => {
            forget_remote_flow(&resources.cache, tenant_id, user_id).await;
            Err(failure)
        }
    }
}

/// Drop the user's remembered remote flow state (the attempt is over, whether
/// it authenticated, was rejected, errored, or was superseded by a new login).
pub async fn forget_remote_flow(cache: &Cache, tenant_id: Uuid, user_id: Uuid) {
    if let Err(e) = cache.invalidate(&remote_flow_key(tenant_id, user_id)).await {
        warn!(
            %user_id,
            error = %e,
            "Failed to drop the remembered session sign-in flow"
        );
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct SciotteLoginRequest {
    pub email: String,
    pub password: SecretString,
    /// How to sign in: the provider's own form (`email`, the default when the
    /// body names none), `google` or `apple`. Any other value is refused when
    /// the body is read, before a browser is ever started.
    #[serde(default)]
    pub method: LoginMethod,
    /// Target platform: "strava" (default), "garmin", "trainingpeaks" or "coros"
    #[serde(default = "default_target")]
    pub target: String,
    /// The user ticked the TrainingPeaks or COROS exposure notice on this
    /// attempt. Read only for a TrainingPeaks or COROS login, and only while
    /// the account has not already accepted the current notice.
    #[serde(default)]
    pub tos_consent: bool,
    /// The consents the connect offers without requiring them that the
    /// athlete ticked: Garmin's AI use and workout transfer at a Garmin
    /// sign-in (carnet#1157, carnet#1390), Garmin's AI use alone at a Strava
    /// or TrainingPeaks sign-in (carnet#1953). See [`record_connect_consents`].
    #[serde(default)]
    pub consents: Vec<String>,
    /// The sign-in window's attempt id, which a cancel names
    /// (`POST /api/providers/sciotte/cancel`); see [`crate::sciotte_cancel`].
    #[serde(default)]
    pub attempt_id: Option<String>,
}

fn default_target() -> String {
    "strava".to_owned()
}

#[derive(Debug, Deserialize)]
pub(crate) struct SciotteSelectTwoFactorRequest {
    pub option_id: String,
    /// The sign-in window's attempt id, which a cancel names
    /// (`POST /api/providers/sciotte/cancel`); see [`crate::sciotte_cancel`].
    #[serde(default)]
    pub attempt_id: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct SciotteOtpRequest {
    pub code: String,
    /// The sign-in window's attempt id, which a cancel names
    /// (`POST /api/providers/sciotte/cancel`); see [`crate::sciotte_cancel`].
    #[serde(default)]
    pub attempt_id: Option<String>,
}

impl fmt::Debug for SciotteOtpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SciotteOtpRequest")
            .field("code", &"[REDACTED]")
            .field("attempt_id", &self.attempt_id)
            .finish()
    }
}

/// Announce an established signed-in session
/// ([`provider_connected::announce`]): the `provider.connected` event under
/// the user-facing provider name
/// ("strava"/"garmin"/"trainingpeaks"/"coros"), so the connect/disconnect
/// pair is measured on the same axis as the OAuth surface, with `backend`
/// naming the session-read cohort; and the connect entry in the athlete's log.
/// Only an athlete's own sign-in announces: an admin's session clone does not.
async fn notify_sciotte_connected(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant_id: Uuid,
    backend: &str,
) {
    provider_connected::announce(
        resources.data.connect_log(),
        ProviderConnected {
            user_id,
            tenant_id: TenantId::from_uuid(tenant_id),
            backend,
            via: ConnectVia::SignIn,
        },
    )
    .await;
}

/// Store a successful signed-in session in Pierre's encrypted DB and register the
/// connection.
///
/// After storing, settles the refusals before this sign-in
/// ([`forget_refusals`]), raises `provider.connected`, warms the account's
/// data from the session (see [`warm_from_session`]) and answers `connected`
/// ([`connected_response`]). A session that is not stored settles nothing.
pub(crate) async fn store_sciotte_session(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant_id: Uuid,
    session: &AuthSession,
    provider_name: &str,
) -> Result<Response, AppError> {
    let stored = persist_sciotte_session(
        &resources.repos,
        resources.data.provider_purge()?,
        &resources.cache,
        user_id,
        TenantId::from_uuid(tenant_id),
        session,
        provider_name,
    )
    .await?;
    // Stored, so the refusals before this sign-in, whichever way it ran, are
    // behind the athlete: their follow-up must not page if the athlete
    // disconnects before it is due.
    forget_refusals(&resources.cache, tenant_id, user_id, provider_name).await;

    notify_sciotte_connected(resources, user_id, tenant_id, provider_name).await;
    replace_dead_grant(
        resources,
        user_id,
        TenantId::from_uuid(tenant_id),
        provider_name,
    )
    .await;
    warm_from_session(
        resources,
        user_id,
        tenant_id,
        session,
        &stored,
        provider_name,
    );

    Ok(connected_response(provider_name, false))
}

/// Start what a freshly stored session owes the account: an activity
/// pre-fetch so the agent can serve data immediately, then the health
/// backfill. A `TrainingPeaks` session is first probed for its account role,
/// which decides whether there is a calendar to prefetch at all. A session
/// the provider rotates on those reads is written back over `stored`'s row.
///
/// A session signed in beside a grant is the provider's primary source
/// (carnet#1494) and is warmed like any other: its own reads bring its
/// history in, and nothing retires it. Once those reads let go of the
/// session, the connection is reported, and its history walked (carnet#1482).
///
/// The pre-fetch is registered before anything else reads the session: it is
/// the one read every other reader of the session waits on (carnet#736),
/// the landing screen's list read included. The sign-in answers without
/// waiting on it. With the health sync, its completion queues everything
/// after it — the backfill or the landing, the first post, the connection's
/// report — as one [`crate::connect_follow_up::ConnectFollowUp`], run inside
/// a request of its own (carnet#1352). That delivery may reach another
/// instance, which cannot see this one's pre-fetch; queued after it, it never
/// reads the session beside it, and it carries whether the pre-fetch landed
/// activities instead of reading again. Without the health sync none of that
/// follows.
pub(crate) fn warm_from_session(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant_id: Uuid,
    session: &AuthSession,
    stored: &StoredSession,
    provider_name: &str,
) {
    // Pre-fetch activities so the cache is warm when the user chats. A
    // TrainingPeaks coach account has no calendar of its own, so its
    // role is read first and decides whether there is anything to prefetch.
    // Registered before anything else reads the session: a list read that
    // arrives meanwhile (the onboarding proposal) waits for this one instead
    // of reading the fresh session beside it (carnet#736).
    let prefetch = if provider_name == SCIOTTE_TRAININGPEAKS {
        spawn_login_probe(resources, user_id, tenant_id, session, stored)
    } else {
        spawn_activity_prefetch(resources, user_id, tenant_id, provider_name, stored)
    };

    // The session also feeds the health sync (Garmin's and COROS's nights,
    // resting heart rate, HRV, body metrics): its window is read by the
    // follow-up, queued once the pre-fetch has finished with the session, so
    // the two never hold two of the service's browsers at once.
    #[cfg(feature = "health-sync")]
    queue_sign_in_follow_up(
        &resources.connect_follow_ups,
        user_id,
        provider_name,
        prefetch,
    );
    // Without the health sync a session is never backfilled and no connection
    // is reported: nothing waits on the pre-fetch, and nothing is queued.
    #[cfg(not(feature = "health-sync"))]
    drop(prefetch);
}

/// Keep the flow a code step names.
///
/// A refused code leaves the service's browser parked under the same id, on
/// the age it already had; the held entry ages with it, so writing it again
/// would outlive the browser it names. Any other code step (or a refusal
/// naming a flow not held) is remembered.
async fn hold_code_step(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant_id: Uuid,
    step: LoginStep<'_>,
    flow_id: String,
    refused: bool,
) {
    let held = matches!(step, LoginStep::Continuation { flow_id: named, .. } if named == flow_id);
    if refused && held {
        info!(
            user_id = %user_id,
            provider = %step.provider(),
            "Sign-in code refused by the provider; the flow stays pending"
        );
    } else {
        remember_remote_flow(
            &resources.cache,
            tenant_id,
            user_id,
            flow_id,
            step.provider(),
        )
        .await;
    }
}

/// Map a [`LoginOutcome`] from the dedicated sign-in service to an HTTP
/// response.
///
/// The service holds the interactive browser state across the multi-step 2FA
/// flow (keyed by `flow_id`), so the platform parks nothing. On success the
/// full session is exported from the service and persisted, keeping the
/// platform session-of-record (ADR-021).
pub(crate) async fn remote_login_to_response(
    outcome: LoginOutcome,
    remote: &SciotteClient,
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant_id: Uuid,
    step: LoginStep<'_>,
    link_context: Option<&LinkContext>,
) -> Result<Response, AppError> {
    let provider = step.provider();
    match outcome {
        LoginOutcome::Authenticated {
            session_id,
            provider,
            ..
        } => {
            let signed_in = SignedIn {
                session_id: &session_id,
                provider: &provider,
                user_id,
                tenant_id,
                attempt_id: step.attempt_id(),
            };
            let stored = store_signed_in(signed_in, remote, resources, link_context).await;
            // Signed in at the provider, then not kept: the athlete is still
            // at connect.
            if stored.is_err() {
                report_credential_failed(
                    user_id,
                    tenant_id,
                    step.provider(),
                    SignInFailure::System,
                );
            }
            stored
        }
        LoginOutcome::OtpRequired {
            flow_id, rejected, ..
        } => {
            let refused = rejected.is_some();
            hold_code_step(resources, user_id, tenant_id, step, flow_id, refused).await;
            let body = if refused {
                serde_json::json!({"status": "otp_required", "reason": CODE_REJECTED_REASON})
            } else {
                serde_json::json!({"status": "otp_required"})
            };
            Ok(Json(body).into_response())
        }
        LoginOutcome::TwoFactorChoice {
            options, flow_id, ..
        } => {
            remember_remote_flow(&resources.cache, tenant_id, user_id, flow_id, provider).await;
            Ok(
                Json(serde_json::json!({"status": "two_factor_choice", "options": options}))
                    .into_response(),
            )
        }
        LoginOutcome::NumberMatch {
            number, flow_id, ..
        } => {
            remember_remote_flow(&resources.cache, tenant_id, user_id, flow_id, provider).await;
            Ok(Json(serde_json::json!({
                "status": "number_match",
                "number": number,
            }))
            .into_response())
        }
        LoginOutcome::Failed { reason } => {
            forget_remote_flow(&resources.cache, tenant_id, user_id).await;
            let follow_ups = resources.sign_in_follow_ups.as_ref();
            sign_in_refused(
                &resources.cache,
                follow_ups,
                step,
                (user_id, tenant_id),
                &reason,
            )
            .await;
            report_credential_failed(user_id, tenant_id, provider, SignInFailure::TurnedDown);
            Ok(Json(serde_json::json!({"status": "failed", "error": reason})).into_response())
        }
        LoginOutcome::TakeoverRequired { flow_id, .. } => {
            takeover_required(resources, user_id, tenant_id, step, flow_id, link_context).await
        }
        // A login step this platform does not know: nothing of it is kept.
        _ => {
            forget_remote_flow(&resources.cache, tenant_id, user_id).await;
            report_credential_failed(user_id, tenant_id, provider, SignInFailure::System);
            Err(AppError::internal("unsupported session sign-in step"))
        }
    }
}

/// A sign-in the service authenticated.
struct SignedIn<'a> {
    session_id: &'a str,
    provider: &'a str,
    user_id: Uuid,
    tenant_id: Uuid,
    attempt_id: &'a str,
}

/// Export the session the service authenticated, store it, and post back to
/// the channel the sign-in came from.
///
/// The service reports the provider the session authenticates against
/// ("strava"/"garmin"/"trainingpeaks"/"coros"); it is mapped to the backend
/// name the platform persists under. The platform never has to remember the
/// provider across the multi-step 2FA flow — only the `flow_id` string.
async fn store_signed_in(
    signed_in: SignedIn<'_>,
    remote: &SciotteClient,
    resources: &AuthRoutesContext,
    link_context: Option<&LinkContext>,
) -> Result<Response, AppError> {
    let SignedIn {
        session_id,
        provider,
        user_id,
        tenant_id,
        attempt_id,
    } = signed_in;
    forget_remote_flow(&resources.cache, tenant_id, user_id).await;
    let provider_name = SciotteTarget::from_target_param(provider).provider_name();
    log_sign_in_succeeded(
        &resources.cache,
        user_id,
        tenant_id,
        provider_name,
        attempt_id,
    )
    .await;
    let session = remote
        .export_session(session_id)
        .await
        .map_err(to_app_error)?;
    if !resources
        .provider_registry
        .sciotte_sign_in_copy_serves_reads(session_id)
    {
        drop_signed_in_copy(remote, session_id, user_id).await;
    }
    let connected =
        store_sciotte_session(resources, user_id, tenant_id, &session, provider_name).await?;
    // Announced once the session is stored, so the bot never confirms a
    // connection whose store failed.
    if let Some(link) = link_context {
        emit_provider_linked_webhook(user_id, tenant_id, provider_name, link).await;
    }
    Ok(connected)
}

/// Drop the session the sign-in's service still holds once the platform has
/// its copy, when no read of the session meets that copy.
///
/// Reads import the stored session on the read service the session's id
/// picks, so a copy on a sign-in service of its own, or on a read service the
/// session does not name, would only linger there, provider cookies included,
/// until its idle lifetime ran out (carnet#1504). When the sign-in ran on the
/// read service the session names, the copy is the one the next reads use, so
/// it stays. A failed drop is logged and never fails the sign-in: the copy
/// still lapses with the idle lifetime.
async fn drop_signed_in_copy(remote: &SciotteClient, session_id: &str, user_id: Uuid) {
    if let Err(e) = remote.delete_session(session_id).await {
        warn!(
            %user_id,
            error = %e,
            "Could not drop the signed-in session from the sign-in service; it lapses with its idle lifetime"
        );
    }
}

/// Log + alert a session sign-in *system* failure and build the user-facing error.
///
/// A *system* failure is an `Err` from the dedicated sign-in service (transport
/// fault, service 5xx, browser-launch failure), as opposed to a
/// `LoginOutcome::Failed` credential rejection (a *user* failure surfaced
/// in `remote_login_to_response`). `stage` names where in the flow it failed
/// (`credential_login` / `two_factor` / `otp`).
///
/// Splits the failure between two audiences so neither is served the wrong
/// thing:
/// * **Admins** — the full technical reason is logged at `error!`, which
///   `dravr-tronc` forwards to the `#dev-dravr-errors` Slack channel next to
///   the other server-fault alerts (a browser-launch failure blocks *every*
///   credential login on the revision, so it belongs there, not the
///   `#dravr-events` firehose the `sync.failed` business event lands in). The
///   reason names the last page reached (service v0.7.12); `redact_url`
///   scrubs any embedded `user:pass@` credentials before it leaves the
///   process. The catalogued `sync.failed` notify event is still emitted so
///   the `PostHog` analytics signal is preserved, and `provider.connect_failed`
///   classes it `system` beside every other sign-in failure.
/// * **The end user** — gets a friendly, generic message carrying no browser
///   stderr, internal paths, or stack detail. `InvalidInput` exposes the
///   message verbatim (see `AppError::sanitized_message`), so the friendly
///   copy is exactly what the login modal / hosted login page render.
pub fn report_login_system_failure<E: Display>(
    user_id: Uuid,
    tenant_id: Uuid,
    provider: &str,
    stage: &str,
    error: &E,
) -> AppError {
    let reason = redact_url(&error.to_string());
    error!(
        user_id = %user_id,
        provider = %provider,
        stage = %stage,
        reason = %reason,
        "Session sign-in failed (system error)"
    );
    info!(
        target: "notify",
        event = "sync.failed",
        user_id = %user_id,
        tenant_id = %tenant_id,
        provider = %provider,
        trigger = %stage,
        reason = %reason,
        "session sign-in failed"
    );
    report_credential_failed(user_id, tenant_id, provider, SignInFailure::System);
    let mut refusal = AppError::invalid_input(friendly_login_failure_message(provider));
    refusal.details = Some(Box::new(
        serde_json::json!({ "reason": SIGN_IN_UNAVAILABLE_REASON }),
    ));
    refusal
}

/// Friendly, provider-aware copy shown to the user on a session sign-in *system* failure.
///
/// Deliberately carries no technical detail — the actionable specifics live in
/// the `error!` log + `#dev-dravr-errors` Slack alert emitted by
/// `report_login_system_failure`.
#[must_use]
pub fn friendly_login_failure_message(provider: &str) -> String {
    let display = backend_resolver::brand_name(&global_registry(), provider)
        .unwrap_or("your fitness account");
    format!(
        "We couldn't sign you in to {display} right now. \
         This is usually temporary — please try again in a few minutes."
    )
}

/// Friendly, provider-aware copy shown to the user when the provider stopped a
/// sign-in at a challenge (a captcha) the sign-in service could not answer.
///
/// The English fallback of `hosted.common.signInChallenged`; the hosted login
/// pages show the catalogue's copy in the athlete's locale instead.
#[must_use]
pub fn friendly_login_challenge_message(provider: &str) -> String {
    let display = backend_resolver::brand_name(&global_registry(), provider)
        .unwrap_or("Your fitness account");
    format!(
        "{display} asked for an extra security check we can't complete automatically \
         right now. Please try again in a little while."
    )
}

/// The athlete-facing refusal of a sign-in the provider stopped at a
/// challenge: the friendly copy, verbatim under `InvalidInput` (see
/// `AppError::sanitized_message`), and [`LOGIN_CHALLENGE_REASON`] under
/// `details.reason` for the login UIs to select on.
///
/// A `4xx` on purpose: `response_failure_log_middleware` records a `5xx` that
/// carries no `Retry-After` at `ERROR`, which pages admins, and the service
/// names no wait for a challenge.
fn login_challenge_refusal(provider: &str) -> AppError {
    let mut refusal = AppError::invalid_input(friendly_login_challenge_message(provider));
    refusal.details = Some(Box::new(
        serde_json::json!({ "reason": LOGIN_CHALLENGE_REASON }),
    ));
    refusal
}

/// Turn an `Err` from the dedicated sign-in service into what the athlete gets
/// back: a retryable shed response, the cancel or challenge refusal, or the
/// admin-alerting system failure.
///
/// A load-shed is the service's designed answer to a saturated Chrome budget
/// (`503` + `Retry-After`), so it is deliberately routed *around*
/// [`report_login_system_failure`]. That path emits an `error!` — which
/// `dravr-tronc` forwards to the `#dev-dravr-errors` Slack channel — plus a
/// `sync.failed` business event, and both would fire once per shed request at
/// exactly the moment the service is busiest, turning healthy backpressure into
/// an admin page storm.
///
/// A sign-in the provider stopped at a human check raises no such alert
/// either: only the athlete can answer it, and the athlete is told so in
/// [`friendly_login_challenge_message`]'s words. Unlike
/// a shed it ends the attempt — the service stopped the login — so it is an
/// `Err`, which the continuation handlers answer by dropping the flow.
///
/// A step its own caller cancelled (the sign-in window closed and asked the
/// service to stop it) raises none as well: it is a quiet `409`
/// ([`login_cancelled_refusal`]), since nobody waits on the answer. It is an
/// `Err` too, so the continuation handlers drop the flow it ended.
///
/// Everything else still alerts.
///
/// A challenge and a shed each report `provider.connect_failed` (classed
/// `challenge` and `unavailable`) and a cancel reports nothing: the notify
/// routing collapses one athlete's retries, so a busy service costs one ping
/// per athlete rather than one per request.
///
/// # Errors
///
/// Returns the cancel refusal for a cancelled step, the challenge refusal for
/// a challenge, and the system-failure
/// [`AppError`] (already logged + alerted) for any other error that is not a
/// shed.
pub fn login_failure_response(
    user_id: Uuid,
    tenant_id: Uuid,
    provider: &str,
    stage: &str,
    error: &AppError,
) -> Result<Response, AppError> {
    // The window that sent the step closed and cancelled it: nobody reads
    // the answer, and there is nothing to alert on.
    if is_login_cancelled(error) {
        info!(%user_id, provider = %provider, stage = %stage, "Session sign-in step cancelled by its caller");
        return Err(login_cancelled_refusal());
    }
    if is_login_challenge(error) {
        warn!(
            %user_id,
            provider = %provider,
            stage = %stage,
            "Session sign-in stopped at a provider challenge — the athlete's to retry, not a \
             system failure"
        );
        report_credential_failed(user_id, tenant_id, provider, SignInFailure::Challenge);
        return Err(login_challenge_refusal(provider));
    }
    let Some(retry_after_secs) = shed_retry_after_secs(error) else {
        return Err(report_login_system_failure(
            user_id, tenant_id, provider, stage, error,
        ));
    };
    warn!(
        %user_id,
        provider = %provider,
        stage = %stage,
        retry_after_secs,
        "Session sign-in shed by service backpressure — retryable, not a system failure"
    );
    report_credential_failed(user_id, tenant_id, provider, SignInFailure::Unavailable);
    Ok(shed_response(provider, retry_after_secs))
}

/// The athlete-facing answer to a sign-in service load-shed: the service's own
/// `503` status, the wait it computed both as a `Retry-After` header and in
/// `details` (one value, attached once, which `impl IntoResponse for AppError`
/// renders as the header), and the same friendly copy a login failure carries.
///
/// [`ErrorCode::ExternalRateLimited`] is the code that renders as `503` *and*
/// whose message `AppError::sanitized_message` passes through verbatim, so the
/// login modal shows the copy rather than a canned description. The header is
/// also what `response_failure_log_middleware` keys on to record the `503` at
/// `WARN` instead of `ERROR`, so the shed leaves one backpressure line in the
/// logs and nothing in the ops channel.
fn shed_response(provider: &str, retry_after_secs: u64) -> Response {
    let mut shed = AppError::new(
        ErrorCode::ExternalRateLimited,
        friendly_login_failure_message(provider),
    );
    shed.details = Some(Box::new(
        serde_json::json!({ "reason": SIGN_IN_UNAVAILABLE_REASON }),
    ));
    shed.with_retry_after(retry_after_secs).into_response()
}

/// Credential-based login via the dedicated sign-in service (ADR-021)
pub(crate) async fn handle_sciotte_login(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<SciotteLoginRequest>,
) -> Result<Response, AppError> {
    let (user_id, tenant_id, link_context) =
        authenticate(&resources, &headers, Some("sign in to a provider")).await?;
    let attempt = StepAttempt::of_step(tenant_id, user_id, request.attempt_id.as_deref())?;
    refuse_cancelled_attempt(&resources.cache, attempt.as_ref()).await?;

    // A provider-specific link-token signs in only to the platform it was
    // minted for — it must not accept another platform's notice or store a
    // session under it. The connect picker's token leaves the choice to the
    // page, so it carries no platform of its own.
    if let Some(link) = link_context.as_ref() {
        let minted_for = SciotteTarget::from_target_param(&link.target).provider_name();
        let requested = SciotteTarget::from_target_param(&request.target).provider_name();
        if link.target != CONNECT_PROVIDER && minted_for != requested {
            return Err(AppError::new(
                ErrorCode::PermissionDenied,
                "This login link is for another provider; ask for a fresh link for this one",
            ));
        }
    }

    if request.email.is_empty() || request.password.expose_secret().is_empty() {
        return Err(AppError::invalid_input("Email and password are required"));
    }

    let target = &request.target;
    // Before anything else can happen with these credentials: a login to a
    // provider with an exposure notice is refused until the account accepted it.
    require_provider_terms(
        &resources,
        user_id,
        tenant_id,
        SciotteTarget::from_target_param(target),
        request.tos_consent,
        &request.consents,
    )
    .await?;
    let backend = SciotteTarget::from_target_param(target).provider_name();

    // This login supersedes whatever the user left parked: the service mints a
    // fresh flow_id for it, and an id inherited from an abandoned 2FA would
    // name a flow the service has already reaped.
    forget_remote_flow(&resources.cache, tenant_id, user_id).await;

    let provider = backend;

    // Session short-circuit: a stored signed-in session written within the reuse
    // window answers a double tap or a refresh-after-connect without a second
    // login; anything older is replaced by signing in with these credentials.
    // One the platform has observed dead (its expiry is past, or a refused
    // read flagged this caller's connection to the provider `needs_reauth` or
    // `revoked`) seeds the login browser with its cookies so the sign-in
    // continues from the athlete's own earlier session on that device; one
    // not observed dead is never sent, since its live cookies could sign in to the account a coach is
    // switching away from. The lookups are by this caller's (user, tenant,
    // provider), so no other athlete's session or connection can seed it.
    let prior_session = match stored_session_use(&resources, user_id, tenant_id, provider).await? {
        StoredSessionUse::Reused => {
            return Ok(connected_response(provider, true));
        }
        StoredSessionUse::SignIn { prior_session } => prior_session,
    };

    // ADR-021: the login runs on the dedicated sign-in service
    // (there is no in-process fallback since the Phase 4 cutover), apart from
    // the read service because the parked browser lives in one instance's
    // memory (carnet#1504). The service owns the Chrome budget and the
    // interactive 2FA parking; the platform stays
    // session-of-record (it exports + persists the session, keyed by flow_id).
    // A transport/service fault (not a credential rejection, which comes back
    // as `Failed`, nor a load-shed, which comes back as retryable backpressure)
    // is a *system* failure: alert admins + emit `sync.failed`.
    let remote = resources.provider_registry.require_sciotte_login_client()?;
    info!(
        user_id = %user_id,
        target = %target,
        with_prior_session = prior_session.is_some(),
        "Starting session credential login (remote service)"
    );
    let result = remote
        .login_with_credentials_keyed(
            &request.email,
            request.password.expose_secret(),
            request.method,
            SciotteTarget::from_target_param(target).service_provider_name(),
            prior_session.as_ref(),
            (
                attempt.as_ref().map(StepAttempt::cancel_key),
                // A window that can cancel its attempt takes a robot check
                // over; one that cannot answers the challenge as a refusal.
                attempt.is_some(),
            ),
        )
        .await;
    refuse_cancelled_outcome(&resources.cache, remote, attempt.as_ref(), None).await?;
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(e) => {
            return login_failure_response(
                user_id,
                tenant_id,
                provider,
                "credential_login",
                &to_app_error(e),
            );
        }
    };
    remote_login_to_response(
        outcome,
        remote,
        &resources,
        user_id,
        tenant_id,
        LoginStep::Login {
            provider,
            attempt: attempt.as_ref(),
            method: request.method,
            account: &request.email,
        },
        link_context.as_ref(),
    )
    .await
}

/// Select a 2FA method for a pending login
pub(crate) async fn handle_sciotte_select_2fa(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<SciotteSelectTwoFactorRequest>,
) -> Result<Response, AppError> {
    let (user_id, tenant_id, link_context) = authenticate(
        &resources,
        &headers,
        Some("choose a provider sign-in's second factor"),
    )
    .await?;
    let attempt = StepAttempt::of_step(tenant_id, user_id, request.attempt_id.as_deref())?;
    refuse_cancelled_attempt(&resources.cache, attempt.as_ref()).await?;

    // ADR-021: the parked browser lives on the dedicated service; resume the
    // flow by its server-minted flow_id, which is also the only thing tying
    // that browser to this caller (see `require_remote_flow`). The remembered
    // provider names the platform for a *system* failure alert.
    let (flow_id, provider) = require_remote_flow(&resources.cache, tenant_id, user_id).await?;
    let remote = resources.provider_registry.require_sciotte_login_client()?;
    info!(user_id = %user_id, option = %request.option_id, "Selecting session sign-in 2FA method (remote service)");
    let result = remote
        .select_2fa_keyed(
            &request.option_id,
            &flow_id,
            attempt.as_ref().map(StepAttempt::cancel_key),
        )
        .await;
    refuse_cancelled_outcome(&resources.cache, remote, attempt.as_ref(), Some(&flow_id)).await?;
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(e) => {
            return continuation_failure(
                &resources,
                user_id,
                tenant_id,
                &provider,
                "two_factor",
                &to_app_error(e),
            )
            .await;
        }
    };
    remote_login_to_response(
        outcome,
        remote,
        &resources,
        user_id,
        tenant_id,
        LoginStep::Continuation {
            provider: &provider,
            attempt: attempt.as_ref(),
            flow_id: &flow_id,
        },
        link_context.as_ref(),
    )
    .await
}

/// Submit OTP code for a pending login
pub(crate) async fn handle_sciotte_submit_otp(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<SciotteOtpRequest>,
) -> Result<Response, AppError> {
    let (user_id, tenant_id, link_context) =
        authenticate(&resources, &headers, Some("submit a provider sign-in code")).await?;
    let attempt = StepAttempt::of_step(tenant_id, user_id, request.attempt_id.as_deref())?;
    refuse_cancelled_attempt(&resources.cache, attempt.as_ref()).await?;

    if request.code.is_empty() {
        return Err(AppError::invalid_input("Verification code is required"));
    }

    // ADR-021: the parked browser lives on the dedicated service, which
    // continues the login and reports the provider on success. The platform
    // holds only the flow_id + provider — no parked browser, no permit. The
    // flow_id is what binds that browser to this caller (see
    // `require_remote_flow`); the provider names the platform for a *system*
    // failure alert.
    let (flow_id, provider) = require_remote_flow(&resources.cache, tenant_id, user_id).await?;
    let remote = resources.provider_registry.require_sciotte_login_client()?;
    info!(user_id = %user_id, "Submitting session sign-in OTP (remote service)");
    let result = remote
        .submit_otp_keyed(
            &request.code,
            &flow_id,
            attempt.as_ref().map(StepAttempt::cancel_key),
        )
        .await;
    refuse_cancelled_outcome(&resources.cache, remote, attempt.as_ref(), Some(&flow_id)).await?;
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(e) => {
            return continuation_failure(
                &resources,
                user_id,
                tenant_id,
                &provider,
                "otp",
                &to_app_error(e),
            )
            .await;
        }
    };
    remote_login_to_response(
        outcome,
        remote,
        &resources,
        user_id,
        tenant_id,
        LoginStep::Continuation {
            provider: &provider,
            attempt: attempt.as_ref(),
            flow_id: &flow_id,
        },
        link_context.as_ref(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sciotte_otp_request_debug_hides_code() {
        let sentinel = "sentinel-otp-4b7d";
        let request = SciotteOtpRequest {
            code: sentinel.to_owned(),
            attempt_id: None,
        };
        let printed = format!("{request:?}");
        assert!(!printed.contains(sentinel), "{printed}");
        assert!(printed.contains("SciotteOtpRequest"), "{printed}");
    }
}
