// ABOUTME: Upstream grant revocation, signed-in session drop + provider-data purge for the disconnect chokepoint
// ABOUTME: Never blocks local deletion, and reports whether the provider confirmed the revocation

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What "disconnect" owes the provider, split out of `oauth_flow`.
//!
//! It also owes the provider the same when a reconnect moves an athlete from
//! one Strava shared-pool app to another: `strava_reconnect` revokes each
//! grant the new token supersedes through [`revoke_stored_grant`], under the
//! app that issued it, so the athlete is not counted against two applications.
//!
//! The chokepoint stays a thin orchestrator; this module revokes the grant
//! upstream (Strava API Policy §2.1 makes consent withdrawal an obligation,
//! and every other OAuth provider's athlete expects the same "this app no
//! longer has my data") and deletes every row the provider contributed —
//! sleep, recovery, body metrics, time-series points, cached activities and
//! the sync state describing them (Strava §7.4's deletion clock, WHOOP API
//! Terms §4 on revocation — immediate is stronger than either ceiling and
//! simpler than a sweeper).

use std::sync::Arc;

use dravr_sciotte::client::{ClientError, SessionRemoval};
use dravr_sciotte::models::AuthSession;
use dravr_tronc::dates::{Elapsed, Timestamp};
use futures_util::future::join_all;
use pierre_auth::oauth2_client::OAuth2Config;
use pierre_core::constants::oauth_providers;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::http_client::{api_client, SharedHttpError};
use pierre_core::models::{
    DelegationEndReason, ProviderAccountRole, TenantId, UserOAuthToken, API_KEY_TOKEN_TYPE,
};
use pierre_database::repositories::PurgeReason;
use pierre_database::RepositoryRegistry;
use pierre_groups::delegation::DelegationStore;
use pierre_providers::backend_resolver::{backend_pair_for, is_mirror_backend};
use pierre_providers::sciotte_provider::SciotteReads;
use pierre_providers::utils::{refresh_oauth_token, RefreshRequest};
use pierre_runtime_context::DataContext;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::coach_platform::coach_platform;
use crate::delegated_connections::forget_coach_roster;
use crate::garmin_push::API_SOURCE_MARKER;
use crate::oauth_flow::OAuthService;
use crate::trainingpeaks_accounts::revoke_roster_for_coach_connection;

/// Who asked for a provider to be disconnected, as the `provider.disconnected`
/// notify event reports it.
///
/// The event used to read the same whoever acted, so an athlete leaving, an
/// admin cleaning up and the seat-reclaim sweeper freeing a seat were one
/// indistinguishable count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectReason {
    /// The athlete disconnected, from the app, the chat tool loop or `/mcp`.
    Athlete,
    /// An admin disconnected them, or removed their account.
    Admin,
    /// The seat-reclaim sweeper freed the Strava seat of an idle athlete.
    SeatReclaim,
    /// The provider told us the athlete withdrew the grant on its side (a
    /// deauthorization notice): there is nothing left to revoke upstream, and
    /// what the provider contributed is deleted.
    ProviderRevoked,
    /// A newer connect of the same push-only provider account, from another
    /// Dravr account or tenant, took the grant over (carnet#1969). Nothing is
    /// revoked upstream: the provider registers one Dravr connection per
    /// athlete, so its deregistration would end the newer one too.
    TakenOver,
}

impl DisconnectReason {
    /// The `reason` field value the notify event carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Athlete => "athlete",
            Self::Admin => "admin",
            Self::SeatReclaim => "seat_reclaim",
            Self::ProviderRevoked => "provider_revoked",
            Self::TakenOver => "taken_over",
        }
    }

    /// Why the provider's data was deleted, as the purge's attestation row
    /// records it.
    #[must_use]
    pub const fn purge_reason(self) -> PurgeReason {
        match self {
            Self::Athlete => PurgeReason::AthleteDisconnect,
            Self::Admin => PurgeReason::AdminDisconnect,
            Self::SeatReclaim => PurgeReason::SeatReclaim,
            Self::ProviderRevoked => PurgeReason::ProviderRevoked,
            Self::TakenOver => PurgeReason::TakenOver,
        }
    }
}

/// What happened to a backend's grant at the provider when it was withdrawn.
///
/// Local deletion never waits on this, so it is reported rather than enforced:
/// an admin who asked for a seat to be freed needs to know whether the
/// provider confirmed it, and "the rows are gone" is not that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "reason", rename_all = "snake_case")]
pub enum RevocationOutcome {
    /// The provider answered the revocation with success.
    Revoked,
    /// There was no upstream grant to withdraw: the backend holds none (an
    /// API key, a signed-in session) or no token was stored for it.
    NoGrant,
    /// A grant may still be authorized at the provider: the revocation was
    /// refused, never reached it, or could not be built. The reason names
    /// which, and never carries token material.
    Unconfirmed(String),
}

impl RevocationOutcome {
    /// The outcome of withdrawing several backends of one provider together
    /// (a coalesced pair): unconfirmed if any is, else revoked if any grant
    /// was, else nothing to withdraw.
    #[must_use]
    pub fn combine(outcomes: Vec<Self>) -> Self {
        let mut combined = Self::NoGrant;
        for outcome in outcomes {
            let replaces = match (&combined, &outcome) {
                (Self::Unconfirmed(_), _) | (_, Self::NoGrant) => false,
                (_, Self::Unconfirmed(_) | Self::Revoked) => true,
            };
            if replaces {
                combined = outcome;
            }
        }
        combined
    }
}

/// The wire shape a backend expects "this app no longer has my data" in.
///
/// Endpoints come from where each provider's other endpoints already live:
/// `pierre-config` for Strava and Garmin (`*_REVOKE_URL` env), the
/// provider registry's default config for WHOOP and Terra
/// (`PIERRE_<PROVIDER>_REVOKE_URL` env).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevocationShape {
    /// RFC 7009 token revocation (Strava): `POST` with the client
    /// credentials as HTTP Basic auth, the stored refresh token (else the
    /// access token) as the `token` form param — revoking either kills the
    /// whole grant — and its `token_type_hint`.
    TokenRevocation {
        /// The provider's revocation endpoint.
        revoke_url: String,
    },
    /// Per-user deregistration (WHOOP `DELETE /v2/user/access`, Garmin
    /// Health API `DELETE /user/registration`, Wahoo
    /// `DELETE /v1/permissions`): the user's access token as
    /// `Bearer`. Only a live access token is accepted, so an expired one is
    /// refreshed at `token_url` first; the refreshed token is spent and never
    /// persisted, because the row is deleted right after.
    BearerDeregistration {
        /// The provider's deregistration endpoint.
        revoke_url: String,
        /// The provider's token endpoint, for the refresh an expired access
        /// token needs before it can deregister.
        token_url: String,
    },
    /// Terra `DELETE /auth/deauthenticateUser?user_id=…`: authenticated with
    /// the developer credentials as `dev-id` + `x-api-key` headers. The
    /// stored access token *is* the Terra user id (the contract
    /// `TerraProvider::set_credentials` reads it by).
    DeveloperKeyDeregistration {
        /// The provider's deauthentication endpoint.
        revoke_url: String,
    },
}

/// The revocation a backend takes, or `None` for a backend that holds no
/// upstream grant this service can withdraw.
///
/// `intervals_icu` deregisters an OAuth grant like WHOOP does; a row holding
/// the API key an athlete pasted instead is no grant, and
/// [`revoke_with_shape`] reports it as [`RevocationOutcome::NoGrant`].
/// `sciotte`, `sciotte_garmin` and `sciotte_trainingpeaks` are signed-in
/// sessions: the credential is a browser cookie jar, and there is nothing
/// upstream to revoke either. The session-read service's copy of that jar is
/// dropped by [`drop_service_session`] instead.
///
/// LIMITATION(registre#509): `revocation_shape` returns `None` for `coros`
/// because the COROS provider's OAuth endpoints are placeholders and no COROS
/// credentials are issued, so `POST /oauth2/deauthorize` is not called and a
/// COROS disconnect stays local-delete-only.
#[must_use]
pub fn revocation_shape(service: &OAuthService, backend: &str) -> Option<RevocationShape> {
    match backend {
        oauth_providers::STRAVA => {
            let (revoke_url, _) = registry_endpoints(&service.data, backend)?;
            Some(RevocationShape::TokenRevocation { revoke_url })
        }
        // Wahoo's `DELETE /v1/permissions` withdraws every scope the athlete
        // granted, and with the portal's cleanup flags on it also removes the
        // workouts and plans Dravr scheduled on their account.
        oauth_providers::GARMIN
        | oauth_providers::WHOOP
        | oauth_providers::INTERVALS_ICU
        | oauth_providers::WAHOO => {
            let (revoke_url, token_url) = registry_endpoints(&service.data, backend)?;
            Some(RevocationShape::BearerDeregistration {
                revoke_url,
                token_url,
            })
        }
        oauth_providers::TERRA => {
            let (revoke_url, _) = registry_endpoints(&service.data, backend)?;
            Some(RevocationShape::DeveloperKeyDeregistration { revoke_url })
        }
        _ => None,
    }
}

/// The registry's `(revoke_url, token_url)` for a backend, or `None` — with
/// the reason logged — when the build did not register it or it declares no
/// revocation endpoint.
///
/// The registry holds each provider's defaults with the deployment's
/// `PIERRE_<P>_REVOKE_URL` and `_TOKEN_URL` overrides applied, the same
/// endpoints its token exchanges and refreshes use, so a disconnect revokes
/// where the grant was made.
fn registry_endpoints(data: &DataContext, backend: &str) -> Option<(String, String)> {
    let Some(config) = data.provider_registry().default_config(backend) else {
        debug!(
            backend = %backend,
            "Backend is not registered in this build; nothing to revoke upstream"
        );
        return None;
    };
    let Some(revoke_url) = config.revoke_url.clone() else {
        warn!(
            backend = %backend,
            "Backend registered without a revocation endpoint; local deletion proceeds"
        );
        return None;
    };
    Some((revoke_url, config.token_url.clone()))
}

/// The disconnect chokepoint's revocation step.
///
/// Reads the stored token, then revokes it as [`revoke_stored_grant`] does.
pub async fn revoke_for_disconnect(
    service: &OAuthService,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) -> RevocationOutcome {
    let Some(shape) = revocation_shape(service, backend) else {
        debug!(
            user_id = %user_id,
            backend = %backend,
            "Backend holds no upstream grant to revoke; local deletion is the whole disconnect"
        );
        return RevocationOutcome::NoGrant;
    };
    let token = match stored_token(&service.data, user_id, tenant_id, backend).await {
        Ok(Some(token)) => token,
        Ok(None) => return RevocationOutcome::NoGrant,
        Err(outcome) => return outcome,
    };
    revoke_with_shape(service, &shape, token, user_id, tenant_id, backend).await
}

/// Revoke the grant a stored token row holds, under the client that issued it.
///
/// Resolves the client credentials through the service: the pool app the
/// token names when it names one, so a pool-app token revokes under its own
/// client whether or not that app still takes new athletes and whatever user
/// or tenant credentials were configured since; else the user→tenant→env
/// chain that minted the grant. Then spends the token against the provider.
pub async fn revoke_stored_grant(
    service: &OAuthService,
    token: UserOAuthToken,
    tenant_id: TenantId,
) -> RevocationOutcome {
    let backend = token.provider.clone();
    let user_id = token.user_id;
    let Some(shape) = revocation_shape(service, &backend) else {
        return RevocationOutcome::NoGrant;
    };
    revoke_with_shape(service, &shape, token, user_id, tenant_id, &backend).await
}

/// Resolve the issuing client's credentials and send the revocation.
async fn revoke_with_shape(
    service: &OAuthService,
    shape: &RevocationShape,
    token: UserOAuthToken,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) -> RevocationOutcome {
    // An API key the athlete pasted (intervals.icu) is no grant this app
    // holds: the athlete revokes the key in their own settings, and deleting
    // it here is the whole disconnect.
    if token.token_type == API_KEY_TOKEN_TYPE {
        return RevocationOutcome::NoGrant;
    }
    let creds = match service
        .create_oauth_config_with_user(
            backend,
            user_id,
            Some(tenant_id.as_uuid()),
            token.oauth_app_client_id.as_deref(),
        )
        .await
    {
        Ok((creds, _)) => creds,
        Err(e) => {
            warn!(
                user_id = %user_id,
                backend = %backend,
                error = %e,
                "No OAuth client credentials for upstream revocation; local deletion proceeds"
            );
            return RevocationOutcome::Unconfirmed(
                "no OAuth client credentials to revoke with".to_owned(),
            );
        }
    };
    revoke_upstream_grant(shape, &creds, token, user_id, tenant_id, backend).await
}

/// Revoke the user's grant at the provider.
///
/// Builds the request the backend's [`RevocationShape`] calls for from the
/// client credentials and the stored token, sends it once, and reports the
/// outcome. The token value itself is never logged.
pub async fn revoke_upstream_grant(
    shape: &RevocationShape,
    creds: &OAuth2Config,
    token: UserOAuthToken,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) -> RevocationOutcome {
    let result = match shape {
        RevocationShape::TokenRevocation { revoke_url } => {
            let Some((revoke_token, hint)) = revocation_material(token, user_id, backend) else {
                return RevocationOutcome::Unconfirmed(
                    "the stored token row carries no token material".to_owned(),
                );
            };
            let form = [
                ("token", revoke_token.expose_secret()),
                ("token_type_hint", hint),
            ];
            api_client()
                .post(revoke_url)
                .basic_auth(&creds.client_id, Some(creds.client_secret.expose_secret()))
                .form(&form)
                .send()
                .await
        }
        RevocationShape::BearerDeregistration {
            revoke_url,
            token_url,
        } => {
            let Some(access_token) =
                live_access_token(token, token_url, creds, user_id, backend).await
            else {
                return RevocationOutcome::Unconfirmed(
                    "no live access token to deregister with".to_owned(),
                );
            };
            api_client()
                .delete(revoke_url)
                .bearer_auth(access_token.expose_secret())
                .send()
                .await
        }
        RevocationShape::DeveloperKeyDeregistration { revoke_url } => {
            if token.access_token.expose_secret().is_empty() {
                warn!(
                    user_id = %user_id,
                    backend = %backend,
                    "Stored token row carries no provider user id; nothing to deauthenticate upstream"
                );
                return RevocationOutcome::Unconfirmed(
                    "the stored token row carries no provider user id".to_owned(),
                );
            }
            api_client()
                .delete(revoke_url)
                .header("dev-id", &creds.client_id)
                .header("x-api-key", creds.client_secret.expose_secret())
                .query(&[("user_id", token.access_token.expose_secret())])
                .send()
                .await
        }
    };
    revocation_outcome(result, user_id, tenant_id, backend)
}

/// Drop the signed-in session a disconnected mirror backend's row names from
/// every session-read service's memory (`DELETE /auth/sessions/{id}`).
///
/// The platform is the session-of-record and deletes its row next, but a
/// service keeps its own copy of the provider cookies until the session idles
/// out, so a disconnect asks it to drop them now. Every read service is
/// asked, not only the one the session names: a sign-in that ran on the first
/// read service, or a change in their number, can leave a copy on another
/// (carnet#1504). Every service is asked at once and answers on its own; one
/// that fails never stops the others. Like the upstream revocation this is
/// best-effort: a service that is unreachable or refuses never blocks the
/// local deletion, and its idle lifetime drops the session then. A service
/// that no longer holds the session is the state asked for.
///
/// The session id is the key to those cookies on the service, so no log line
/// here carries it. A backend that is not a session-read mirror, or a user holding
/// no row for it, has nothing to drop, and neither has a server started with
/// no service configured (`reads` is `None`).
pub async fn drop_service_session(
    repos: &RepositoryRegistry,
    reads: Option<&SciotteReads>,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) {
    if !is_mirror_backend(backend) {
        return;
    }
    let Some(session_id) = stored_session_id(repos, user_id, tenant_id, backend).await else {
        return;
    };
    let Some(reads) = reads else {
        debug!(
            user_id = %user_id,
            backend = %backend,
            "Session-read service not configured; no signed-in session held there to drop"
        );
        return;
    };
    // Concurrently: a read service scaled to zero cold-starts to answer, and
    // the disconnect waits on the slowest one rather than on their sum.
    let removals = join_all(
        reads
            .all()
            .iter()
            .map(|remote| remote.delete_session(&session_id)),
    )
    .await;
    for (service, removal) in removals.iter().enumerate() {
        log_session_removal(removal, service, user_id, tenant_id, backend);
    }
}

/// Log what the session-read service said about a session drop: a removal at
/// INFO, a session it no longer held at DEBUG, a failure at WARN, never an
/// error, since the local deletion proceeds regardless.
fn log_session_removal(
    removal: &Result<SessionRemoval, ClientError>,
    service: usize,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) {
    match removal {
        Ok(SessionRemoval::Removed) => info!(
            sciotte_service = service,
            user_id = %user_id,
            tenant_id = %tenant_id,
            backend = %backend,
            "Dropped the signed-in session from the session-read service"
        ),
        Ok(SessionRemoval::AlreadyGone) => debug!(
            sciotte_service = service,
            user_id = %user_id,
            backend = %backend,
            "The session-read service no longer held the signed-in session"
        ),
        Err(e) => warn!(
            sciotte_service = service,
            user_id = %user_id,
            backend = %backend,
            error = %e,
            "Could not drop the signed-in session on the session-read service; its idle lifetime drops it"
        ),
    }
}

/// The session id a stored signed-in-session row names, or `None` — logged at
/// WARN when a row exists but cannot be read or parsed — when there is none
/// to drop. The id itself is never logged.
async fn stored_session_id(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) -> Option<String> {
    let token = match repos
        .oauth_tokens
        .get_token(user_id, tenant_id, backend)
        .await
    {
        Ok(token) => token?,
        Err(e) => {
            warn!(
                user_id = %user_id,
                backend = %backend,
                error = %e,
                "Could not read the stored signed-in session to drop it on the session-read service; its idle lifetime drops it"
            );
            return None;
        }
    };
    let Ok(session) = serde_json::from_str::<AuthSession>(token.access_token.expose_secret())
    else {
        warn!(
            user_id = %user_id,
            backend = %backend,
            "Stored signed-in session does not parse; no session id to drop on the session-read service"
        );
        return None;
    };
    Some(session.session_id)
}

/// Delete every row `backend` contributed for the user under `tenant_id`.
///
/// That is their sleep, recovery and body metrics, time-series points, cached
/// activities and the sync state describing them, in one transaction, then
/// the activity store's records of the provider ([`DataContext::provider_purge`]).
///
/// Health rows have no retention pruning to fall back on, so a purge that
/// fails is an error the disconnect reports rather than a warning it
/// swallows. The token row is gone by then but the connection row is not:
/// [`clear_backend`] removes it only once the purge and every step after it
/// succeeded, so a retried disconnect still finds the provider held and runs
/// the purge again. The purge records `reason` on its attestation row.
///
/// The Garmin API (`garmin`) shares its provider key for wellness with the
/// connection using usr/pwd from Dravr, whose health sync stores Garmin's
/// sleep, recovery and body rows under `garmin` too. Clearing the API
/// therefore deletes its activities and only the wellness filed under its
/// own data source (`garmin_push::API_SOURCE_MARKER`): the
/// history the usr/pwd connection collected stays with that connection.
///
/// # Errors
/// Returns a database error when the purge fails; nothing was deleted then.
pub async fn purge_provider_data(
    data: &DataContext,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
    reason: PurgeReason,
) -> AppResult<()> {
    let provider_data = data.provider_purge()?;
    let purge = if backend == oauth_providers::GARMIN {
        provider_data
            .purge_user_provider_source_data(
                user_id,
                &tenant_id,
                backend,
                API_SOURCE_MARKER,
                reason,
            )
            .await?
    } else {
        provider_data
            .purge_user_provider_data(user_id, &tenant_id, backend, reason)
            .await?
    };
    info!(
        user_id = %user_id,
        tenant_id = %tenant_id,
        backend = %backend,
        reason = reason.as_str(),
        removed = purge.total(),
        rows_removed = ?purge.rows_removed,
        "Deleted the provider's data on disconnect"
    );
    Ok(())
}

/// The stored token row a revocation spends: `Ok(None)` — logged — when
/// there is none, and the unconfirmed outcome when the row exists but cannot
/// be read, since a grant may stand behind it.
async fn stored_token(
    data: &DataContext,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) -> Result<Option<UserOAuthToken>, RevocationOutcome> {
    match data
        .repos()
        .oauth_tokens
        .get_token(user_id, tenant_id, backend)
        .await
    {
        Ok(Some(token)) => Ok(Some(token)),
        Ok(None) => {
            debug!(
                user_id = %user_id,
                backend = %backend,
                "No stored token at disconnect; nothing to revoke upstream"
            );
            Ok(None)
        }
        Err(e) => {
            warn!(
                user_id = %user_id,
                backend = %backend,
                error = %e,
                "Could not read stored token for upstream revocation; local deletion proceeds"
            );
            Err(RevocationOutcome::Unconfirmed(
                "the stored token could not be read".to_owned(),
            ))
        }
    }
}

/// The token material an RFC 7009 revocation spends: the stored refresh
/// token when present (revoking it kills the whole grant), else the access
/// token, paired with its `token_type_hint`. `None` — logged — when the row
/// carries nothing usable.
fn revocation_material(
    token: UserOAuthToken,
    user_id: Uuid,
    backend: &str,
) -> Option<(SecretString, &'static str)> {
    let (revoke_token, hint) = match token
        .refresh_token
        .filter(|t| !t.expose_secret().is_empty())
    {
        Some(refresh) => (refresh, "refresh_token"),
        None => (token.access_token, "access_token"),
    };
    if revoke_token.expose_secret().is_empty() {
        warn!(
            user_id = %user_id,
            backend = %backend,
            "Stored token row carries no token material; nothing to revoke upstream"
        );
        return None;
    }
    Some((revoke_token, hint))
}

/// The access token a bearer-style deregistration spends: the stored one
/// while it is still live, else one freshly minted from the stored refresh
/// token at `token_url`. A token within a minute of expiry counts as expired
/// so the DELETE does not race the clock. `None` — logged — when neither
/// route yields a usable token.
async fn live_access_token(
    token: UserOAuthToken,
    token_url: &str,
    creds: &OAuth2Config,
    user_id: Uuid,
    backend: &str,
) -> Option<SecretString> {
    let expired = token
        .expires_at
        .is_some_and(|at| at <= Timestamp::now() + Elapsed::minutes(1));
    if !expired && !token.access_token.expose_secret().is_empty() {
        return Some(token.access_token);
    }
    let Some(refresh) = token
        .refresh_token
        .filter(|t| !t.expose_secret().is_empty())
    else {
        warn!(
            user_id = %user_id,
            backend = %backend,
            "Stored access token is expired and no refresh token is stored; nothing usable to deregister with"
        );
        return None;
    };
    match refresh_oauth_token(
        api_client(),
        &RefreshRequest {
            token_url,
            client_id: &creds.client_id,
            client_secret: creds.client_secret.expose_secret(),
            refresh_token: refresh.expose_secret(),
            provider_name: backend,
            extra_form: &[],
        },
    )
    .await
    {
        Ok(fresh) => {
            let fresh = fresh.access_token.filter(|t| !t.expose_secret().is_empty());
            if fresh.is_none() {
                warn!(
                    user_id = %user_id,
                    backend = %backend,
                    "Token refresh answered without an access token; nothing usable to deregister with"
                );
            }
            fresh
        }
        Err(e) => {
            warn!(
                user_id = %user_id,
                backend = %backend,
                error = %e,
                "Token refresh before deregistration failed; local deletion proceeds"
            );
            None
        }
    }
}

/// Classify and log the revocation attempt: success at INFO, every failure
/// shape at WARN — never an error, because local deletion proceeds
/// regardless; the caller reports the outcome instead. The reason names the
/// HTTP status or that the provider was unreachable, never the transport
/// error's text, which can carry the request URL.
fn revocation_outcome(
    result: Result<reqwest::Response, SharedHttpError>,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) -> RevocationOutcome {
    match result {
        Ok(response) if response.status().is_success() => {
            info!(
                user_id = %user_id,
                tenant_id = %tenant_id,
                backend = %backend,
                "Revoked the user's grant at the provider"
            );
            RevocationOutcome::Revoked
        }
        Ok(response) => {
            warn!(
                user_id = %user_id,
                backend = %backend,
                status = %response.status(),
                "Provider answered revocation with non-success; local deletion proceeds"
            );
            RevocationOutcome::Unconfirmed(format!(
                "the provider answered HTTP {}",
                response.status()
            ))
        }
        Err(e) => {
            warn!(
                user_id = %user_id,
                backend = %backend,
                error = %e,
                "Provider unreachable for revocation; local deletion proceeds"
            );
            RevocationOutcome::Unconfirmed("the provider could not be reached".to_owned())
        }
    }
}

/// Rows that survived a disconnect, as `"backend:token"` / `"backend:connection"`.
///
/// The disconnect chokepoint calls this after deleting so it can prove the
/// state actually changed before reporting success. A disconnect that returns
/// Ok while a grant survives is invisible to every signal we keep — the client
/// gets its 204, `provider.disconnected` fires, nothing is logged — so a
/// one-directional resolve that cleared only half a coalesced pair looked
/// exactly like a working disconnect from the outside.
///
/// An empty result is the normal case. A repeat click never reaches this
/// check: the chokepoint finds no backend of the pair held
/// (`backend_held`) and clears nothing.
pub async fn surviving_rows(
    data: &DataContext,
    user_id: Uuid,
    tenant_id: TenantId,
    backends: &[String],
) -> Vec<String> {
    let mut survivors = Vec::new();

    for backend in backends {
        if matches!(
            data.repos()
                .oauth_tokens
                .get_token(user_id, tenant_id, backend)
                .await,
            Ok(Some(_))
        ) {
            survivors.push(format!("{backend}:token"));
        }
    }

    if let Ok(connections) = data
        .repos()
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await
    {
        for backend in backends {
            if connections.iter().any(|c| &c.provider == backend) {
                survivors.push(format!("{backend}:connection"));
            }
        }
    }

    survivors
}

/// Whether the user still holds `backend` in `tenant_id`: a token row or a
/// connection row of any type (their own, or a delegated one).
///
/// [`clear_backend`] removes the connection row as its last write, so a
/// backend with neither row has finished its clear, or was never held. The
/// chokepoint clears a pair only while one of its backends is held, which is
/// what makes a repeated disconnect a no-op instead of a second revocation,
/// purge and `provider.disconnected` event.
///
/// A token row that exists but cannot be read counts as held, so a damaged
/// row is still cleared rather than taken for an absent one.
///
/// # Errors
/// Returns a database error when the connection rows cannot be read.
pub(crate) async fn backend_held(
    data: &DataContext,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) -> AppResult<bool> {
    match data
        .repos()
        .oauth_tokens
        .get_token(user_id, tenant_id, backend)
        .await
    {
        Ok(Some(_)) => return Ok(true),
        Ok(None) => {}
        Err(e) => {
            warn!(
                user_id = %user_id,
                backend = %backend,
                error = %e,
                "Could not read the stored token row; counting the backend as held so its clear runs"
            );
            return Ok(true);
        }
    }
    Ok(data
        .repos()
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await?
        .iter()
        .any(|c| c.provider == backend))
}

/// Withdraw every grant `provider` holds for `user_id` at the provider.
///
/// Nothing is deleted here: this is the revocation of each backend of the
/// coalesced pair in `tenant_id`, and the drop of its signed-in session, both
/// best-effort.
///
/// The account deletion calls this before its one transaction, which deletes
/// the rows (network calls never run inside a transaction). A backend the
/// user holds no row for withdraws nothing. Returns what the provider said,
/// combined across the pair.
pub async fn withdraw_upstream(
    service: &OAuthService,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) -> RevocationOutcome {
    let mut outcomes = Vec::new();
    for backend in backend_pair_for(provider) {
        outcomes.push(revoke_for_disconnect(service, user_id, tenant_id, &backend).await);
        drop_service_session(
            service.data.repos(),
            service.data.provider_registry().sciotte_reads(),
            user_id,
            tenant_id,
            &backend,
        )
        .await;
    }
    RevocationOutcome::combine(outcomes)
}

/// Withdraw one backend completely: revoke upstream, then delete its rows.
///
/// A signed-in session is dropped from the session-read service instead of revoked.
/// The token and connection rows both go, and every row the provider
/// contributed is purged.
///
/// The two row types are separate sources of truth (`oauth_tokens` drives
/// `resolve_backend` + the signed-in session; `provider_connections` drives the
/// "connected" badge and coaching fetch enumeration), so an orphaned connection
/// row shows "Connected" for a dead session and routes the next fetch to a
/// backend with no token.
///
/// In order: revoke and drop the session (both spend the token row), delete
/// the token row, purge the provider's data, end the roster grant and the
/// delegated connections a coaching platform carried, then remove the
/// connection row last. The surviving connection row is therefore the mark
/// of a clear that did not finish: a failed purge or delegation step leaves
/// it, so `backend_held` still reports the backend held and a retried
/// disconnect runs every step again. The purge runs before the delegated
/// connections end because ending a member's link removes their delegated
/// connection row, which would otherwise take that mark away before the
/// purge had succeeded.
///
/// Clearing a backend the user does not hold revokes nothing and purges the
/// rows filed under its key, which is how the chokepoint clears the whole
/// coalesced pair once one backend of it is held: a session-read connection
/// files its wellness under the provider's own key (see
/// [`sync_backend`](pierre_providers::backend_resolver::sync_backend)).
///
/// Returns what the provider said about the grant. Upstream revocation never
/// blocks local deletion; the outcome is how a caller learns the grant may
/// still stand. When the provider itself reported the grant withdrawn
/// ([`DisconnectReason::ProviderRevoked`]), or a newer connect of the same
/// provider account took it over ([`DisconnectReason::TakenOver`]), nothing
/// is sent upstream and the outcome is [`RevocationOutcome::NoGrant`].
///
/// # Errors
/// Returns a database error if either delete or the provider data purge
/// fails.
pub async fn clear_backend(
    service: &OAuthService,
    data: &DataContext,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
    reason: DisconnectReason,
) -> AppResult<RevocationOutcome> {
    // Revoke BEFORE deleting — the stored token is the credential the
    // revocation call spends, and names the signed-in session to drop.
    let outcome = if matches!(
        reason,
        DisconnectReason::ProviderRevoked | DisconnectReason::TakenOver
    ) {
        RevocationOutcome::NoGrant
    } else {
        revoke_for_disconnect(service, user_id, tenant_id, backend).await
    };
    drop_service_session(
        data.repos(),
        data.provider_registry().sciotte_reads(),
        user_id,
        tenant_id,
        backend,
    )
    .await;

    data.repos()
        .oauth_tokens
        .delete_token(user_id, tenant_id, backend)
        .await
        .map_err(|e| AppError::database(format!("Failed to delete OAuth token: {e}")))?;

    // A TrainingPeaks coach connection is what earned `manages_roster`; read
    // its role before the row goes, so the grant goes with it.
    let was_coach = backend == oauth_providers::SCIOTTE_TRAININGPEAKS
        && data
            .repos()
            .provider_connections
            .get_for_user(user_id, Some(tenant_id))
            .await?
            .iter()
            .any(|c| c.provider == backend && c.account_role == Some(ProviderAccountRole::Coach));

    // Purge while the connection row (a member's delegated one included)
    // still marks the clear unfinished, so a failure here is retried.
    purge_provider_data(data, user_id, tenant_id, backend, reason.purge_reason()).await?;

    if was_coach {
        revoke_roster_for_coach_connection(data.repos(), user_id, tenant_id).await?;
    }
    if coach_platform(data.provider_registry(), backend).is_some() {
        end_delegated_connections(data, user_id, tenant_id, backend).await?;
        forget_coach_roster(data.cache(), user_id, tenant_id, backend).await;
    }

    // Last: removing the row is what says this backend's clear finished.
    data.repos()
        .provider_connections
        .remove_connection(user_id, tenant_id, backend)
        .await
        .map_err(|e| AppError::database(format!("Failed to remove provider connection: {e}")))?;
    Ok(outcome)
}

/// End the delegated connections a coaching platform's disconnect takes
/// away, whichever side of them the user is on.
///
/// A member who disconnects the platform ends the link their reads went
/// through, so the provider card's generic Disconnect is also how a member
/// unlinks. A coach who disconnects ends every link their session served,
/// since nothing is left to read those athletes through. Every disconnect
/// surface (the app, the chat tool loop, `/mcp`, an admin removing the
/// user) funnels through [`clear_backend`], so none of them can leave a link
/// pointing at a session that is gone.
async fn end_delegated_connections(
    data: &DataContext,
    user_id: Uuid,
    tenant_id: TenantId,
    backend: &str,
) -> AppResult<()> {
    let store = DelegationStore::new(data.repos(), Arc::clone(data.provider_purge()?));
    store
        .end_confirmed_for_member(
            user_id,
            tenant_id,
            backend,
            Some(user_id),
            DelegationEndReason::RevokedByMember,
        )
        .await?;
    store
        .end_for_coach(
            user_id,
            tenant_id,
            backend,
            Some(user_id),
            DelegationEndReason::CoachDisconnected,
        )
        .await?;
    Ok(())
}
