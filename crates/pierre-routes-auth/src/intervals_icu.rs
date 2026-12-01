// ABOUTME: Intervals.icu API-key link routes — validate athlete_id + API key live, then persist
// ABOUTME: The key is stored as a ConnectionType::Manual connection; the OAuth link runs through the shared OAuth routes

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Intervals.icu link routes
//!
//! An athlete links Intervals.icu through the Dravr OAuth app (the shared
//! `/api/oauth/*` routes), or by pasting their athlete id + personal API key
//! (HTTP Basic `API_KEY:<api key>`) and `POST`ing them here. The handler
//! validates the pair against the live API before persisting: the API key is
//! stored encrypted in the access-token column, the athlete id plaintext in
//! `user_oauth_tokens.provider_user_id`, and a `Manual` provider connection is
//! registered so the resolver treats it like any other connected backend.
//!
//! Once a key is stored, its roster is read off the request: a key whose
//! account coaches active athletes files its owner's coach-access request
//! for an admin to decide, and never grants coach access itself.

use secrecy::{ExposeSecret, SecretString};
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth::INTERVALS_ICU;
use pierre_core::errors::AppError;
use pierre_core::models::{
    Athlete, ConnectionType, PhysiologicalSex, SportType, TenantId, UserOAuthToken,
    UserPhysiologicalProfile, API_KEY_TOKEN_TYPE,
};
use pierre_database::RepositoryRegistry;
use pierre_providers::{CredentialKind, OAuth2Credentials};
use pierre_runtime_context::require_tenant_in;
use pierre_services::coach_access::email_admins;
use pierre_services::coach_access_evidence::probe_intervals_icu_roster;
use pierre_services::delegated_connections::{forget_coach_roster, supersede_delegated_link};
use pierre_services::import_tombstones::{provider_account_tombstone, refuse_provider_account};
use pierre_services::oauth_flow::OAuthService;
use pierre_services::provider_connected::{self, ConnectVia, ProviderConnected};
use pierre_services::provider_revocation::{self, DisconnectReason, RevocationOutcome};
use serde::Deserialize;
use tracing::{info, warn};
use uuid::Uuid;

#[cfg(feature = "health-sync")]
use crate::connect_follow_up::{queue_connect_follow_up, ConnectFollowUp, ConnectedBy};
use crate::AuthRoutesContext;

/// Request body for linking an Intervals.icu account.
#[derive(Debug, Deserialize)]
pub(crate) struct IntervalsIcuLinkRequest {
    /// Athlete id (e.g. `i123456`) — addresses the athlete-scoped API path.
    /// It is *not* the HTTP Basic username; Intervals.icu wants the literal
    /// string `API_KEY` there.
    pub athlete_id: String,
    /// Personal API key from the athlete's Intervals.icu settings — the password.
    pub api_key: SecretString,
}

/// Why an Intervals.icu link attempt did not go through.
///
/// The JSON route answers with the [`AppError`] each kind converts into; the
/// hosted connect form words each kind from the catalogue, in the athlete's
/// locale, rather than showing that English text.
#[derive(Debug)]
pub enum IntervalsLinkError {
    /// The athlete id field was empty.
    MissingAthleteId,
    /// The API key field was empty.
    MissingApiKey,
    /// This build cannot create the Intervals.icu provider; the reason.
    Unavailable(String),
    /// Intervals.icu did not accept the athlete id + API key; its reason.
    Rejected(String),
    /// Setting the credentials or storing the link failed.
    Storage(AppError),
    /// The athlete id belonged to a deleted account: its tombstone's refusal,
    /// which names the tombstone to clear.
    Tombstoned(AppError),
}

impl From<AppError> for IntervalsLinkError {
    fn from(error: AppError) -> Self {
        Self::Storage(error)
    }
}

impl From<IntervalsLinkError> for AppError {
    fn from(error: IntervalsLinkError) -> Self {
        match error {
            IntervalsLinkError::MissingAthleteId => Self::invalid_input("athlete_id is required"),
            IntervalsLinkError::MissingApiKey => Self::invalid_input("api_key is required"),
            IntervalsLinkError::Unavailable(reason) => {
                Self::invalid_input(format!("Intervals.icu provider unavailable: {reason}"))
            }
            // A rejection is about the athlete id + API key in *this request
            // body*, not about the caller's Dravr session — so it must not be
            // `auth_invalid`. That code maps to HTTP 401, and the shared
            // api-client response interceptor treats any 401 as a dead
            // session: it clears stored auth and signs the user out. A
            // mistyped API key would log the athlete out of Dravr.
            // `invalid_input` maps to 400, which is what a bad field in a
            // request body deserves.
            IntervalsLinkError::Rejected(reason) => Self::invalid_input(format!(
                "Intervals.icu rejected those credentials — check the athlete id and API key ({reason})"
            )),
            IntervalsLinkError::Storage(error) | IntervalsLinkError::Tombstoned(error) => error,
        }
    }
}

/// Resolve the authenticated `user_id` + active `tenant_id` from request headers.
async fn authenticate(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    connecting: Option<&str>,
) -> Result<(Uuid, Uuid), AppError> {
    let auth_result = resources
        .auth_middleware
        .authenticate_request_with_headers(headers)
        .await?;
    // A link outlives an admin's support session; an unlink does not
    // (carnet#1634).
    if let Some(action) = connecting {
        auth_result
            .refuse_impersonation(resources.repos.admin_audit.as_ref(), action)
            .await?;
    }
    let tenants = resources.repos.tenants.as_ref();
    let tenant = require_tenant_in(tenants, &auth_result).await?;
    Ok((auth_result.user_id, tenant.as_uuid()))
}

/// `POST /api/providers/intervals_icu/link-credentials`
///
/// Validates the athlete id + API key against the live Intervals.icu API (a
/// `GET /api/v1/athlete/{id}` round-trip) before persisting, so a bad key is
/// rejected at link time rather than on the first data fetch.
///
/// The key link stays beside the Dravr OAuth app: a coach's own key reads
/// every athlete they coach, which an OAuth grant never reaches past the
/// athlete who granted it.
///
/// # Errors
///
/// Returns [`AppError`] when the request is unauthenticated, the body is
/// missing fields, the provider is unavailable (feature not compiled in), or
/// Intervals.icu rejects the credentials.
pub(crate) async fn handle_intervals_icu_link(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<IntervalsIcuLinkRequest>,
) -> Result<Response, AppError> {
    let (user_id, tenant_id) =
        authenticate(&resources, &headers, Some("link Intervals.icu")).await?;
    let athlete = link_intervals_icu_account(
        &resources,
        user_id,
        tenant_id,
        &request.athlete_id,
        request.api_key.expose_secret(),
    )
    .await?;

    Ok(Json(serde_json::json!({
        "status": "connected",
        "provider": INTERVALS_ICU,
        "athlete": {
            "id": athlete.id,
            "name": athlete.firstname,
        }
    }))
    .into_response())
}

/// The authorized (OAuth) Intervals.icu token a pasted key is about to replace.
async fn replaced_oauth_grant(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant: TenantId,
) -> Result<Option<UserOAuthToken>, AppError> {
    Ok(resources
        .repos
        .oauth_tokens
        .get_token(user_id, tenant, INTERVALS_ICU)
        .await?
        .filter(|stored| stored.token_type != API_KEY_TOKEN_TYPE))
}

/// Withdraw a replaced grant at Intervals.icu. Best effort: the key is already
/// linked, so a refusal is logged and never undoes it.
async fn revoke_replaced_grant(
    resources: &AuthRoutesContext,
    grant: UserOAuthToken,
    tenant: TenantId,
) {
    let user_id = grant.user_id;
    let service = OAuthService::new(resources.data.clone(), resources.config.clone());
    if let RevocationOutcome::Unconfirmed(reason) =
        provider_revocation::revoke_stored_grant(&service, grant, tenant).await
    {
        warn!(
            user_id = %user_id,
            reason = %reason,
            "Intervals.icu grant replaced by an API key could not be revoked upstream"
        );
    }
}

/// Validate an athlete id + API key against the live Intervals.icu API, then
/// persist them for `user_id` in `tenant_id` and register the connection.
///
/// The one linking path behind both the session-authed web/mobile route
/// ([`handle_intervals_icu_link`]) and the link-token-authed hosted connect
/// form ([`crate::connect_hosted_intervals`]): the API key is stored encrypted
/// in the access-token column, the athlete id plaintext in
/// `provider_user_id`, and a `Manual` provider connection is registered so the
/// resolver treats it like any other connected backend. The connect is then
/// announced like every other ([`provider_connected::announce`]).
///
/// # Errors
///
/// Returns [`IntervalsLinkError`] when a field is empty, the provider is
/// unavailable (feature not compiled in), Intervals.icu rejects the
/// credentials, or the token or connection cannot be stored.
pub(crate) async fn link_intervals_icu_account(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant_id: Uuid,
    athlete_id: &str,
    api_key: &str,
) -> Result<Athlete, IntervalsLinkError> {
    let athlete_id = athlete_id.trim().to_owned();
    let api_key = api_key.trim().to_owned();
    if athlete_id.is_empty() {
        return Err(IntervalsLinkError::MissingAthleteId);
    }
    if api_key.is_empty() {
        return Err(IntervalsLinkError::MissingApiKey);
    }

    // Validate the credentials live before persisting them.
    let provider = resources
        .provider_registry
        .create_provider(INTERVALS_ICU)
        .map_err(|e| IntervalsLinkError::Unavailable(e.to_string()))?;
    provider
        .set_credentials(OAuth2Credentials {
            client_id: athlete_id.clone(),
            client_secret: SecretString::default(),
            access_token: Some(SecretString::from(api_key.clone())),
            refresh_token: None,
            expires_at: None,
            scopes: vec![],
            kind: CredentialKind::ApiKey,
            request_budget: None,
        })
        .await?;
    let athlete = provider
        .get_athlete()
        .await
        .map_err(|e| IntervalsLinkError::Rejected(e.to_string()))?;

    // The key just proved this athlete id is the caller's; one that belonged
    // to a deleted account stays refused until its tombstone is cleared.
    let tombstones = resources.repos.import_tombstones.as_ref();
    if let Some(tombstone) =
        provider_account_tombstone(tombstones, INTERVALS_ICU, &athlete_id).await?
    {
        let refusal = refuse_provider_account(tombstones, user_id, INTERVALS_ICU, &tombstone);
        return Err(IntervalsLinkError::Tombstoned(refusal.await));
    }

    let now = Timestamp::now();
    let token = UserOAuthToken {
        id: Uuid::new_v4().to_string(),
        user_id,
        tenant_id: tenant_id.to_string(),
        provider: INTERVALS_ICU.to_owned(),
        // The API key is the HTTP Basic password — encrypted at rest.
        // (The Basic username is the constant `API_KEY`, not this athlete id.)
        access_token: SecretString::from(api_key),
        refresh_token: None,
        token_type: API_KEY_TOKEN_TYPE.to_owned(),
        expires_at: None,
        scope: None,
        // The athlete id addresses the athlete-scoped API path — not secret,
        // stored plaintext.
        provider_user_id: Some(athlete_id),
        oauth_app_client_id: None,
        created_at: now,
        updated_at: now,
    };
    let tenant = TenantId::from_uuid(tenant_id);
    // The athlete's own key takes the place of a link their group coach read
    // them through.
    supersede_delegated_link(
        &resources.repos,
        resources.data.provider_purge()?,
        user_id,
        tenant,
        INTERVALS_ICU,
    )
    .await?;
    // An authorized (OAuth) link this key replaces keeps a live grant at
    // Intervals.icu once its row is overwritten: read it before the upsert so
    // it can be withdrawn after.
    let replaced_grant = replaced_oauth_grant(resources, user_id, tenant).await?;
    resources.repos.oauth_tokens.upsert_token(&token).await?;
    if let Some(grant) = replaced_grant {
        revoke_replaced_grant(resources, grant, tenant).await;
    }
    // A roster read through the key this one replaces may name another
    // account's athletes.
    forget_coach_roster(&resources.cache, user_id, tenant, INTERVALS_ICU).await;

    resources
        .repos
        .provider_connections
        .register_connection(
            user_id,
            tenant,
            INTERVALS_ICU,
            &ConnectionType::Manual,
            None,
        )
        .await
        .map_err(|e| AppError::internal(format!("Failed to register connection: {e}")))?;

    info!(user_id = %user_id, "Intervals.icu account linked");
    provider_connected::announce(
        resources.data.connect_log(),
        ProviderConnected {
            user_id,
            tenant_id: tenant,
            backend: INTERVALS_ICU,
            via: ConnectVia::ApiKey,
        },
    )
    .await;

    // The athlete profile just read carries the athlete's sex when they
    // state one on Intervals.icu.
    record_reported_sex(&resources.repos, tenant, user_id, athlete.sex).await;

    // The wellness feed syncs like any health source; read its last month now
    // rather than at the next scheduled pass, inside a request of its own
    // (carnet#1352).
    #[cfg(feature = "health-sync")]
    queue_connect_follow_up(
        resources.connect_follow_ups.as_ref(),
        ConnectFollowUp::now(user_id, INTERVALS_ICU, ConnectedBy::ApiKey),
    )
    .await;
    spawn_coach_access_probe(resources, user_id, tenant);

    Ok(athlete)
}

/// Record the sex the linked Intervals.icu profile reports on the athlete's
/// physiological profile in `tenant`, only when that profile holds none
/// ([`UserPhysiologicalProfile::fill_reported_sex`]): a sex the athlete
/// stated is never replaced, and nothing is inferred.
///
/// Best-effort: a failed read or write costs the sex, never the link.
async fn record_reported_sex(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: Uuid,
    reported: Option<PhysiologicalSex>,
) {
    if reported.is_none() {
        return;
    }
    let profiles = repos.user_physiological_profile.as_ref();
    let existing = match profiles
        .get_user_physiological_profile(tenant, user_id)
        .await
    {
        Ok(existing) => existing,
        Err(e) => {
            warn!(user_id = %user_id, error = %e, "linked Intervals.icu: profile read failed; no sex recorded");
            return;
        }
    };
    // A first write has no stored sport to keep: `Run` is the column's own
    // default, as for set_physiology's first save.
    let mut profile =
        existing.unwrap_or_else(|| UserPhysiologicalProfile::new(user_id, SportType::Run));
    if !profile.fill_reported_sex(reported) {
        return;
    }
    if let Err(e) = profiles
        .upsert_user_physiological_profile(tenant, user_id, &profile)
        .await
    {
        warn!(user_id = %user_id, error = %e, "linked Intervals.icu: recording the reported sex failed");
    }
}

/// After a key is linked, read its roster off the request and file the
/// coach-access request it is evidence for
/// ([`probe_intervals_icu_roster`]), emailing every admin about a
/// request it opens as a tapped request does.
///
/// The link answers as soon as the key is stored: the roster read is a
/// second request to Intervals.icu, and a failed one only waits for the next
/// live roster read to file the request.
///
/// Left on a task past the response on purpose (carnet#1352): with CPU only
/// while a request is in flight it may stall or die with the instance, and
/// that is accepted as delayed, never lost — the next live roster read probes
/// again and files the same request.
fn spawn_coach_access_probe(resources: &AuthRoutesContext, user_id: Uuid, tenant: TenantId) {
    let repos = Arc::clone(&resources.repos);
    let purge = resources.data.provider_purge().map(Arc::clone);
    let registry = Arc::clone(&resources.provider_registry);
    let email = resources.email_service.clone();
    let config = Arc::clone(&resources.config);
    tokio::spawn(async move {
        let probed = async {
            probe_intervals_icu_roster(&repos, purge?.as_ref(), &registry, user_id, tenant).await
        };
        match probed.await {
            Ok(Some(filed)) => {
                email_admins(
                    &repos,
                    email.as_deref(),
                    config.frontend_url.as_deref(),
                    &filed.request,
                    filed.origin(),
                )
                .await;
            }
            Ok(None) => {}
            Err(e) => warn!(
                user_id = %user_id,
                error = %e,
                "Intervals.icu roster probe failed; the next live roster read files any coach access request"
            ),
        }
    });
}

/// `DELETE /api/providers/intervals_icu/disconnect`
///
/// Disconnects through the domain chokepoint every other provider uses, so an
/// OAuth link has its grant withdrawn at Intervals.icu, an API-key link has
/// its stored key deleted, and both emit the `provider.disconnected` event.
///
/// # Errors
///
/// Returns [`AppError`] when the request is unauthenticated or the delete fails.
pub(crate) async fn handle_intervals_icu_disconnect(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let (user_id, tenant_id) = authenticate(&resources, &headers, None).await?;

    OAuthService::new(resources.data.clone(), resources.config.clone())
        .disconnect_provider(
            user_id,
            INTERVALS_ICU,
            Some(tenant_id),
            DisconnectReason::Athlete,
        )
        .await?;

    info!(user_id = %user_id, "Intervals.icu account disconnected");

    Ok(StatusCode::NO_CONTENT.into_response())
}
