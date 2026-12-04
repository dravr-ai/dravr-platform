// ABOUTME: A push-only provider's connect takes the athlete's account over from every other Dravr holder
// ABOUTME: The older holders' grants are cleared in Dravr only: the provider's deregistration would end the new one

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The newest connect of a push-only provider account wins (carnet#1969).
//!
//! A push-only provider (Garmin) delivers an athlete's data to one place.
//! Each push names the provider-side user, and the push is routed only when
//! exactly one stored token carries that user
//! ([`resolve_webhook_owner`](crate::webhook_owner::resolve_webhook_owner)).
//! Two Dravr accounts holding the same Garmin account, or one person holding
//! it in two tenants, would leave every push for that athlete with two
//! holders: each would be dropped, Garmin never resends one, and both cards
//! would still read as connected.
//!
//! So a connect that has just stored its token clears every other holder of
//! the same provider user. It goes through the disconnect chokepoint with
//! [`DisconnectReason::TakenOver`]: the older connection's token, its
//! connection row and the data its grant contributed are deleted. Nothing is
//! sent to the provider, because the provider's deregistration would also end
//! the registration the new connect holds.
//!
//! A provider that is not push-only is left alone. Its reads fetch the
//! athlete's data on request, so a second holder loses no data there.

use pierre_auth::oauth2_client::OAuth2Token;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use tracing::info;
use uuid::Uuid;

use crate::oauth_flow::OAuthService;
use crate::provider_revocation::DisconnectReason;

impl OAuthService {
    /// Clear every holder of `token`'s provider-side user whose token is older
    /// than this connect's own `(user_id, tenant_id)`, when `provider` is
    /// push-only.
    ///
    /// The holders come newest token first. One listed before this connect's
    /// own token was stored after it, by a connect of the same account racing
    /// this one: that newer connect takes over from this one, never the
    /// reverse, so two connects at once never clear each other.
    ///
    /// A token stored without its provider-side id has nothing to take over:
    /// that happens when the exchange's read of the owner id failed.
    ///
    /// # Errors
    ///
    /// Returns a database error when the holders cannot be read or an older
    /// holder's disconnect fails. The connect then reports the failure rather
    /// than leave the athlete's pushes going nowhere, and a retried connect
    /// clears whatever is left.
    pub(crate) async fn take_over_push_grant(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        provider: &str,
        token: &OAuth2Token,
    ) -> AppResult<()> {
        if !self.data.provider_registry().is_push_only(provider) {
            return Ok(());
        }
        let Some(provider_user_id) = token.provider_user_id.as_deref() else {
            return Ok(());
        };
        let holders = self
            .data
            .repos()
            .oauth_tokens
            .list_users_by_provider_user_id(provider, provider_user_id)
            .await?;
        let mut past_own_token = false;
        for (holder, holder_tenant) in holders {
            let holder_tenant = TenantId::parse_str(&holder_tenant).map_err(|e| {
                AppError::internal(format!(
                    "a stored {provider} token carries a malformed tenant: {e}"
                ))
            })?;
            if !past_own_token {
                past_own_token = holder == user_id && holder_tenant == tenant_id;
                continue;
            }
            let outcome = self
                .disconnect_provider(
                    holder,
                    provider,
                    Some(holder_tenant.as_uuid()),
                    DisconnectReason::TakenOver,
                )
                .await?;
            info!(
                user_id = %user_id,
                tenant_id = %tenant_id,
                previous_user_id = %holder,
                previous_tenant_id = %holder_tenant,
                provider = %provider,
                outcome = ?outcome,
                "push-only provider account taken over: the older holder's connection is cleared, nothing revoked at the provider"
            );
        }
        Ok(())
    }
}
