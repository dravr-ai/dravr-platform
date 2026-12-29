// ABOUTME: The disconnect chokepoint for a withdrawn OAuth grant, telling a grant-only athlete to sign in again
// ABOUTME: Wraps OAuthService for the seat reclaimer and a provider's report of a withdrawn grant (carnet#1494)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A grant withdrawn without the athlete asking.
//!
//! A seat reclaim and the provider's own revocation clear the one grant they
//! name and keep the athlete's sign-in session of the same provider
//! (`OAuthService::disconnect_provider`). An athlete that grant served alone
//! is then left with nothing, so they are told once, through the hosted
//! sign-in link every reconnect carries
//! ([`notify_grant_withdrawn`]). The notice is claimed on the grant's own
//! connection row and sent before the disconnect deletes that row: a
//! withdrawal that fails part way has already told the athlete, and a
//! redelivered, retried or concurrent event finds the claim taken, or the
//! row gone, and sends nothing.
//!
//! A provider's report is about one grant ([`WithdrawnGrant`]): once the
//! athlete has connected again, [`GrantWithdrawal::withdraw`] leaves the
//! newer grant connected, and tells them nothing.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use pierre_services::oauth_flow::{OAuthService, WithdrawnGrant};
use pierre_services::provider_revocation::{DisconnectReason, RevocationOutcome};
use pierre_services::user_removal::ProviderDisconnector;
use tracing::info;
use uuid::Uuid;

use super::reauth_notice::notify_grant_withdrawn;
use crate::runtime::ToolRuntime;

/// [`OAuthService`]'s disconnect, followed by the reconnect notice of a
/// grant-only athlete whose grant a seat reclaim or a revocation withdrew.
pub struct GrantWithdrawal {
    service: OAuthService,
    runtime: Arc<dyn ToolRuntime>,
}

impl fmt::Debug for GrantWithdrawal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrantWithdrawal").finish_non_exhaustive()
    }
}

impl GrantWithdrawal {
    /// The chokepoint over `service`, sending its notices through `runtime`.
    #[must_use]
    pub const fn new(service: OAuthService, runtime: Arc<dyn ToolRuntime>) -> Self {
        Self { service, runtime }
    }

    /// Withdraw `grant`, which `provider` reported withdrawn on its side,
    /// from `user_id` in `tenant_id`: the notice, then the disconnect with
    /// [`DisconnectReason::ProviderRevoked`]. Does nothing, and answers
    /// [`RevocationOutcome::NoGrant`], once another grant is the one held.
    ///
    /// # Errors
    /// Returns an error when the grant held now cannot be read, or the
    /// disconnect fails part way: calling it again finishes it.
    pub async fn withdraw(
        &self,
        user_id: Uuid,
        provider: &str,
        tenant_id: TenantId,
        grant: &WithdrawnGrant,
    ) -> AppResult<RevocationOutcome> {
        // Before the notice, which an athlete who connected again is not
        // owed; the disconnect reads it once more under the clear lock.
        if !self
            .service
            .holds_withdrawn_grant(user_id, tenant_id, provider, grant)
            .await?
        {
            info!(
                user_id = %user_id,
                provider = %provider,
                "The withdrawn grant is no longer the one held; nothing is disconnected"
            );
            return Ok(RevocationOutcome::NoGrant);
        }
        self.tell(
            user_id,
            provider,
            tenant_id,
            DisconnectReason::ProviderRevoked,
        )
        .await;
        self.service
            .disconnect_withdrawn_grant(user_id, provider, tenant_id, grant)
            .await
    }

    /// Tell the athlete the grant served alone to sign in again.
    ///
    /// Before the delete: the notice is claimed on the grant's connection
    /// row, which the disconnect removes, and sent on the won claim, so a
    /// disconnect that fails part way has already told the athlete.
    async fn tell(
        &self,
        user_id: Uuid,
        provider: &str,
        tenant_id: TenantId,
        reason: DisconnectReason,
    ) {
        let notice = notify_grant_withdrawn(&self.runtime, user_id, tenant_id, provider).await;
        info!(
            user_id = %user_id,
            provider = %provider,
            reason = reason.as_str(),
            told = notice.claimed,
            chat_channels = notice.chat_channels,
            "Grant withdrawn: the reconnect notice beside its session, if any"
        );
    }
}

/// Whether `reason` withdraws a grant without the athlete asking, so the
/// athlete it served alone is owed a reconnect.
const fn withdraws_without_asking(reason: DisconnectReason) -> bool {
    matches!(
        reason,
        DisconnectReason::SeatReclaim | DisconnectReason::ProviderRevoked
    )
}

#[async_trait]
impl ProviderDisconnector for GrantWithdrawal {
    async fn disconnect(
        &self,
        user_id: Uuid,
        provider: &str,
        tenant_id: TenantId,
        reason: DisconnectReason,
    ) -> AppResult<RevocationOutcome> {
        if withdraws_without_asking(reason) {
            self.tell(user_id, provider, tenant_id, reason).await;
        }
        self.service
            .disconnect(user_id, provider, tenant_id, reason)
            .await
    }

    async fn withdraw_upstream(
        &self,
        user_id: Uuid,
        provider: &str,
        tenant_id: TenantId,
    ) -> RevocationOutcome {
        self.service
            .withdraw_upstream(user_id, provider, tenant_id)
            .await
    }

    fn supports(&self, provider: &str) -> bool {
        self.service.supports(provider)
    }
}
