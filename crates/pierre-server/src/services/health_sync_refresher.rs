// ABOUTME: AuthService-backed credential refresher for the health-sync scheduler
// ABOUTME: Bridges enforme's CredentialStore refresh path to the platform OAuth flow
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use dravr_enforme::error::{EnformeError, EnformeResult};
use dravr_enforme::models::connection::ProviderCredentials;
use dravr_enforme::RequestGateHandle;
use pierre_core::models::{TenantId, UserOAuthToken};
use pierre_providers::request_budget::RequestBudget;
use pierre_services::delegated_connections::DelegationServices;
use pierre_services::delegated_wellness::{delegated_wellness_credentials, DelegatedWellness};
use pierre_services::health_sync::{request_gate, SyncCredentialRefresher};
use pierre_tool_runtime::capture_sweep::FLAG_REASON;
use pierre_tool_runtime::protocol::auth::{OAuthError, TokenData};
use pierre_tool_runtime::protocol::reauth_notice::notify_needs_reauth;
use pierre_tool_runtime::protocol::AuthService;
use pierre_tool_runtime::runtime::ToolRuntime;
use secrecy::ExposeSecret;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;

/// `AuthService`-backed implementation of enforme's credential-refresh bridge.
///
/// Routes scheduled-sync credential reads through the same token path live
/// tool calls use: `get_valid_token` refreshes near-expiry tokens, persists
/// the result, and maintains provider-connection status. Holds a
/// `Weak<ServerContext>` — the storage this installs into lives inside the
/// context's sync orchestrator, so a strong handle would create a DI-graph
/// cycle (mirrors the platform post handle).
#[derive(Debug)]
pub struct AuthServiceCredentialRefresher {
    /// Composition-root handle, upgraded per call.
    runtime: Weak<ServerContext>,
}

impl AuthServiceCredentialRefresher {
    /// Build an `AuthService` from the still-alive server context.
    fn auth_service(&self) -> EnformeResult<AuthService> {
        let ctx = self.runtime.upgrade().ok_or_else(|| {
            EnformeError::store("server context dropped; cannot refresh credentials")
        })?;
        Ok(AuthService::new(ctx))
    }
}

/// Map the tool-runtime token shape onto enforme's credential model, carrying
/// `request_gate`, the signing app's budget every request is admitted against.
fn token_to_credentials(
    user_id: Uuid,
    token: TokenData,
    request_gate: Option<RequestGateHandle>,
) -> ProviderCredentials {
    let scopes = if token.scopes.is_empty() {
        Vec::new()
    } else {
        token.scopes.split(' ').map(String::from).collect()
    };
    let refresh_token = if token.refresh_token.expose_secret().is_empty() {
        None
    } else {
        Some(token.refresh_token)
    };
    ProviderCredentials {
        access_token: token.access_token.expose_secret().to_owned(),
        refresh_token: refresh_token.map(|s| s.expose_secret().to_owned()),
        expires_at: token.expires_at,
        scopes,
        user_id: user_id.to_string(),
        provider: token.provider,
        provider_user_id: token.provider_user_id,
        kind: token.kind,
        request_gate,
    }
}

/// `token` as enforme credentials, gated by the request budget it is counted
/// in.
async fn gated_credentials(
    auth: &AuthService,
    user_id: Uuid,
    tenant_id: &str,
    provider: &str,
    token: TokenData,
) -> ProviderCredentials {
    let budget = auth
        .request_budget_for(provider, &token, user_id, tenant_id)
        .await;
    token_to_credentials(user_id, token, budget.map(request_gate))
}

/// The enforme error a failed token read or refresh is: a refresh the
/// provider did not complete is that provider's transient failure, and
/// anything else is the store's (`what` names the operation).
fn credential_error(provider: &str, what: &str, error: &OAuthError) -> EnformeError {
    match error {
        OAuthError::RefreshUnavailable(_) => EnformeError::provider(provider, error.to_string()),
        _ => EnformeError::store(format!("{what}: {error}")),
    }
}

#[async_trait]
impl SyncCredentialRefresher for AuthServiceCredentialRefresher {
    async fn valid_credentials(
        &self,
        user_id: Uuid,
        tenant_id: &str,
        provider: &str,
    ) -> EnformeResult<Option<ProviderCredentials>> {
        let auth = self.auth_service()?;
        let token = auth
            .get_valid_token(user_id, provider, Some(tenant_id))
            .await
            .map_err(|e| credential_error(provider, "OAuth token lookup failed", &e))?;
        match token {
            Some(t) => Ok(Some(
                gated_credentials(&auth, user_id, tenant_id, provider, t).await,
            )),
            None => Ok(None),
        }
    }

    async fn force_refresh(
        &self,
        user_id: Uuid,
        tenant_id: &str,
        provider: &str,
    ) -> EnformeResult<Option<ProviderCredentials>> {
        let auth = self.auth_service()?;
        let token = auth
            .force_refresh_token(user_id, tenant_id, provider)
            .await
            .map_err(|e| credential_error(provider, "OAuth token refresh failed", &e))?;
        match token {
            Some(t) => Ok(Some(
                gated_credentials(&auth, user_id, tenant_id, provider, t).await,
            )),
            None => Ok(None),
        }
    }

    async fn session_refused(&self, token: &UserOAuthToken) {
        let Some(ctx) = self.runtime.upgrade() else {
            warn!(provider = %token.provider, "server context dropped; the refused session is not flagged");
            return;
        };
        let flipped = match ctx
            .common
            .repos
            .provider_connections
            .mark_needs_reauth_if_token_current(token, FLAG_REASON)
            .await
        {
            Ok(flipped) => flipped,
            Err(e) => {
                warn!(user_id = %token.user_id, provider = %token.provider, error = %e, "Failed to flag the refused session for a reconnect");
                return;
            }
        };
        if !flipped {
            info!(user_id = %token.user_id, provider = %token.provider, "Refused session left as it was: already flagged, or reconnected since the sync read it");
            return;
        }
        let Ok(tenant) = TenantId::parse_str(&token.tenant_id) else {
            warn!(user_id = %token.user_id, provider = %token.provider, "the refused session's row carries an unparseable tenant; no reconnect notice");
            return;
        };
        let runtime: Arc<dyn ToolRuntime> = ctx;
        notify_needs_reauth(&runtime, token.user_id, tenant, &token.provider).await;
    }

    async fn request_budget(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
    ) -> Option<RequestBudget> {
        let auth = self.auth_service().ok()?;
        auth.stored_request_budget(provider, user_id, tenant_id)
            .await
    }

    async fn delegated_credentials(
        &self,
        member: Uuid,
        provider: &str,
    ) -> EnformeResult<Option<DelegatedWellness>> {
        let ctx = self.runtime.upgrade().ok_or_else(|| {
            EnformeError::store("server context dropped; cannot read delegated credentials")
        })?;
        #[cfg(feature = "client-notifications")]
        let notifications = ctx.common.notification_service.as_ref();
        #[cfg(not(feature = "client-notifications"))]
        let notifications = None;
        let services = DelegationServices {
            repos: &ctx.common.repos,
            registry: &ctx.fitness.provider_registry,
            cache: &ctx.common.cache,
            notifications,
            purge: &ctx.common.provider_purge,
        };
        Ok(delegated_wellness_credentials(services, member, provider).await)
    }
}

/// Install the `AuthService`-backed refresher on the health-sync storage now
/// that the composition-root `Arc<ServerContext>` exists.
///
/// The storage is built pre-Arc inside `ServerContext::new` (the refresh path
/// needs the runtime, which does not exist yet at that point), so the bridge
/// is plumbed in here — mirroring the SSE protocol-factory install. Runs well
/// before the first scheduled sync tick (the scheduler sleeps a full jittered
/// poll interval before its first cycle).
pub fn install_health_sync_refresher(resources: &Arc<ServerContext>) {
    let Some(storage) = resources.fitness.sync_storage.as_ref() else {
        return;
    };
    storage.set_credential_refresher(Arc::new(AuthServiceCredentialRefresher {
        runtime: Arc::downgrade(resources),
    }));
    info!("Health-sync credential refresher installed (AuthService-backed)");
}
