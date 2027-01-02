// ABOUTME: The provider disconnect chokepoint of OAuthService: which backends a disconnect clears, and the clear under its lock
// ABOUTME: A grant its provider reported withdrawn is cleared only while it is still the one held

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_providers::backend_resolver;
use pierre_runtime_context::DataContext;
use tracing::{debug, error, info, warn};

use super::OAuthService;
use crate::provider_revocation::{self, DisconnectReason};

/// The grant a provider reported withdrawn, as the report knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WithdrawnGrant {
    /// The stored token row the provider was asked about: its id, and when
    /// it was last written. A reconnect writes a new id, a refresh a new
    /// time.
    Token {
        /// The row's id.
        id: String,
        /// When the row was last written.
        updated_at: Timestamp,
    },
    /// A grant whose token an earlier disconnect deleted before it stopped
    /// part way: its connection row stands, with no token.
    Cleared,
    /// Whatever grant was held at this time.
    HeldAt(Timestamp),
}

/// The backends a disconnect of `provider` for `reason` clears.
///
/// The athlete's own disconnect and an admin's clear the whole coalesced
/// pair, not just the resolved backend: the card the user acted on may be
/// served by either half, and the clients name it differently, so the
/// pairing belongs here rather than in each of them (see `backend_pair_for`
/// for why resolution alone is not enough).
///
/// A seat reclaim, the provider's own revocation and a takeover withdraw one
/// grant, not the athlete's whole connection, so they clear the backend they
/// name and nothing beside it: the athlete's sign-in session of the same
/// provider keeps serving them (carnet#1494). Each still deletes what that
/// grant contributed, as the provider's terms require.
fn disconnected_backends(provider: &str, reason: DisconnectReason) -> Vec<String> {
    match reason {
        DisconnectReason::Athlete | DisconnectReason::Admin => {
            backend_resolver::backend_pair_for(provider)
        }
        DisconnectReason::SeatReclaim
        | DisconnectReason::ProviderRevoked
        | DisconnectReason::TakenOver => {
            vec![provider.to_owned()]
        }
    }
}

impl OAuthService {
    /// Disconnect OAuth provider for user
    ///
    /// The domain chokepoint for provider disconnects: every surface (REST
    /// route, chat tool loop, `/mcp` + SSE carve-out) funnels here, so the
    /// backend resolution, the lockstep deletes and the `provider.disconnected`
    /// notify event cannot drift apart per transport; `reason` says on that
    /// event who asked. Returns what the provider said about the grant, which
    /// never blocks the local deletion.
    ///
    /// Safe to repeat: a pair none of whose backends is still held
    /// (`provider_revocation::backend_held`) is left alone, with no
    /// revocation, purge or event, and answers
    /// [`RevocationOutcome::NoGrant`](provider_revocation::RevocationOutcome::NoGrant).
    /// A disconnect that failed part way leaves a connection row standing, so
    /// its retry clears the pair again. Disconnects of one pair arriving at
    /// once are serialised by its clear lock, on every instance
    /// ([`lock_clear`](pierre_database::repositories::ProviderConnectionRepository::lock_clear)):
    /// one clears and emits, the others wait and find nothing held.
    ///
    /// # Errors
    /// Returns error if provider is unsupported or disconnection fails
    pub async fn disconnect_provider(
        &self,
        user_id: uuid::Uuid,
        provider: &str,
        active_tenant_id: Option<uuid::Uuid>,
        reason: DisconnectReason,
    ) -> AppResult<provider_revocation::RevocationOutcome> {
        self.validate_provider(provider)?;

        // The tenant the caller resolved for the request; this service selects none.
        let tenant_id = active_tenant_id.map(TenantId::from_uuid).ok_or_else(|| {
            AppError::auth_invalid("No active tenant in session — cannot disconnect provider")
        })?;
        self.clear_provider(user_id, provider, tenant_id, reason, None)
            .await
    }

    /// Disconnect a grant its provider reported withdrawn
    /// ([`DisconnectReason::ProviderRevoked`]), only while `grant` is still
    /// the one held.
    ///
    /// The report is about one grant, and the athlete can connect again
    /// between the withdrawal and this call: a connection made since is left
    /// as it is, with what it contributed, and answers
    /// [`RevocationOutcome::NoGrant`](provider_revocation::RevocationOutcome::NoGrant).
    /// The grant is read again under the clear lock.
    ///
    /// # Errors
    /// As [`Self::disconnect_provider`], and when the grant held now cannot
    /// be read.
    pub async fn disconnect_withdrawn_grant(
        &self,
        user_id: uuid::Uuid,
        provider: &str,
        tenant_id: TenantId,
        grant: &WithdrawnGrant,
    ) -> AppResult<provider_revocation::RevocationOutcome> {
        self.validate_provider(provider)?;
        self.clear_provider(
            user_id,
            provider,
            tenant_id,
            DisconnectReason::ProviderRevoked,
            Some(grant),
        )
        .await
    }

    /// The disconnect both entry points share; `only` names the grant the
    /// disconnect is held to, when it is held to one.
    async fn clear_provider(
        &self,
        user_id: uuid::Uuid,
        provider: &str,
        tenant_id: TenantId,
        reason: DisconnectReason,
        only: Option<&WithdrawnGrant>,
    ) -> AppResult<provider_revocation::RevocationOutcome> {
        debug!(
            "Processing OAuth provider disconnect for user {} provider {}",
            user_id, provider
        );

        let user_facing = backend_resolver::user_facing_name(provider).to_owned();
        let backends = disconnected_backends(provider, reason);

        // A pair with no backend held has nothing to clear: a repeat press, or
        // a provider never connected. Clearing it again would re-run the
        // revocation and the purge and count a second `provider.disconnected`
        // (carnet#1838). Read without the lock, so a repeat takes none.
        let (held, _) = self.split_held(user_id, tenant_id, &backends).await?;
        if held.is_empty() {
            debug!(
                user_id = %user_id,
                tenant_id = %tenant_id,
                provider = %user_facing,
                reason = reason.as_str(),
                "Disconnect found no backend of the provider held; nothing to clear"
            );
            return Ok(provider_revocation::RevocationOutcome::NoGrant);
        }

        let Some(outcomes) = self
            .clear_if_held(user_id, tenant_id, provider, &backends, reason, only)
            .await?
        else {
            return Ok(provider_revocation::RevocationOutcome::NoGrant);
        };

        // notify: provider revoked. Emitted here rather than on any transport
        // so chat/MCP disconnects count the same as REST ones, and carries
        // user_id/tenant_id inline (the user-facing provider name, not the
        // mirror backend) because the messaging ingress span has neither and
        // the PostHog sink drops events it cannot attribute.
        info!(
            target: "notify",
            event = "provider.disconnected",
            provider = %user_facing,
            user_id = %user_id,
            tenant_id = %tenant_id,
            reason = reason.as_str(),
            "user disconnected fitness provider"
        );

        Ok(provider_revocation::RevocationOutcome::combine(outcomes))
    }

    /// Clear the pair under its clear lock, or `None` when none of
    /// `backends` is held any more (a concurrent disconnect cleared it).
    ///
    /// The lock is held across the second read of what is held and the
    /// clear, on every instance: a disconnect racing this one waits, then
    /// reads nothing held. `None` too when `only` names a grant that is no
    /// longer the one held: a newer connection stands.
    async fn clear_if_held(
        &self,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        requested: &str,
        backends: &[String],
        reason: DisconnectReason,
        only: Option<&WithdrawnGrant>,
    ) -> AppResult<Option<Vec<provider_revocation::RevocationOutcome>>> {
        let user_facing = backend_resolver::user_facing_name(requested);
        let lock = self
            .data
            .repos()
            .provider_connections
            .lock_clear(user_id, tenant_id, user_facing)
            .await?;
        let (held, rowless) = self.split_held(user_id, tenant_id, backends).await?;
        if held.is_empty() {
            drop(lock);
            debug!(
                user_id = %user_id,
                tenant_id = %tenant_id,
                provider = %user_facing,
                reason = reason.as_str(),
                "Disconnect waited behind a concurrent one that cleared the provider; nothing to clear"
            );
            return Ok(None);
        }
        if let Some(grant) = only {
            if !self
                .holds_withdrawn_grant(user_id, tenant_id, requested, grant)
                .await?
            {
                drop(lock);
                info!(
                    user_id = %user_id,
                    tenant_id = %tenant_id,
                    provider = %user_facing,
                    reason = reason.as_str(),
                    "The withdrawn grant is no longer the one held; the newer connection stands"
                );
                return Ok(None);
            }
        }
        // The backends the user does not hold are cleared first, for the rows
        // filed under their key: should one of their purges fail, the held
        // backends' connection rows still stand, so the retry runs again.
        let outcomes = self
            .clear_in_order(user_id, tenant_id, rowless.into_iter().chain(held), reason)
            .await?;
        Self::refuse_survivors(
            &self.data,
            user_id,
            tenant_id,
            requested,
            user_facing,
            backends,
        )
        .await?;
        drop(lock);
        Ok(Some(outcomes))
    }

    /// Whether what the user holds of `backend` in `tenant_id` is still
    /// `grant`, the one its provider reported withdrawn.
    ///
    /// # Errors
    /// Returns an error when the connection, or the token `grant` names, cannot
    /// be read.
    pub async fn holds_withdrawn_grant(
        &self,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        backend: &str,
        grant: &WithdrawnGrant,
    ) -> AppResult<bool> {
        let repos = self.data.repos();
        let stored = repos
            .oauth_tokens
            .get_token(user_id, tenant_id, backend)
            .await;
        let connected_at = repos
            .provider_connections
            .get_for_user(user_id, Some(tenant_id))
            .await?
            .into_iter()
            .find(|connection| connection.provider == backend)
            .map(|connection| connection.connected_at);
        Ok(match grant {
            WithdrawnGrant::Token { id, updated_at } => {
                stored?.is_some_and(|token| token.id == *id && token.updated_at == *updated_at)
            }
            WithdrawnGrant::Cleared => stored?.is_none() && connected_at.is_some(),
            WithdrawnGrant::HeldAt(at) => {
                // To the millisecond, the precision a stored push carries. A
                // reconnect rewrites the connection's time; a first connect
                // stores its token before its connection row.
                let held_then = |made: Timestamp| made.epoch_millis() <= at.epoch_millis();
                // A token row that cannot be read is cleared all the same, on
                // the connection's word.
                let token = stored.unwrap_or_else(|e| {
                    warn!(user_id = %user_id, provider = %backend, error = %e, "The stored token could not be read; its connection says which grant is held");
                    None
                });
                connected_at.is_none_or(held_then)
                    && token.is_none_or(|token| held_then(token.created_at))
            }
        })
    }

    /// Split `backends` into those the user still holds in `tenant_id` and
    /// those holding no row, in their order.
    async fn split_held<'a>(
        &self,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        backends: &'a [String],
    ) -> AppResult<(Vec<&'a String>, Vec<&'a String>)> {
        let mut held = Vec::with_capacity(backends.len());
        let mut rowless = Vec::with_capacity(backends.len());
        for backend in backends {
            if provider_revocation::backend_held(&self.data, user_id, tenant_id, backend).await? {
                held.push(backend);
            } else {
                rowless.push(backend);
            }
        }
        Ok((held, rowless))
    }

    /// Clear each of `backends` in the order given, stopping at the first
    /// that fails, and collect what each provider said about its grant.
    async fn clear_in_order<'a>(
        &self,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        backends: impl Iterator<Item = &'a String>,
        reason: DisconnectReason,
    ) -> AppResult<Vec<provider_revocation::RevocationOutcome>> {
        let mut outcomes = Vec::new();
        for backend in backends {
            outcomes.push(
                provider_revocation::clear_backend(
                    self, &self.data, user_id, tenant_id, backend, reason,
                )
                .await?,
            );
        }
        Ok(outcomes)
    }

    /// Refuse to report a disconnect whose backends still hold rows.
    ///
    /// The post-condition proves the state changed before success is reported
    /// (see `surviving_rows` for why a false success is invisible otherwise).
    /// Logged at ERROR, not WARN, because the alert policy filters
    /// `severity>=ERROR` — a WARN would reach nobody.
    async fn refuse_survivors(
        data: &DataContext,
        user_id: uuid::Uuid,
        tenant_id: TenantId,
        requested: &str,
        user_facing: &str,
        backends: &[String],
    ) -> AppResult<()> {
        let survivors =
            provider_revocation::surviving_rows(data, user_id, tenant_id, backends).await;
        if survivors.is_empty() {
            return Ok(());
        }
        error!(
            requested = %requested,
            user_facing = %user_facing,
            user_id = %user_id,
            tenant_id = %tenant_id,
            survivors = ?survivors,
            "disconnect deleted its backends but rows survived — refusing to report success the client would render as disconnected"
        );
        Err(AppError::internal(format!(
            "Disconnect of {user_facing} did not clear every stored credential"
        )))
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::constants::oauth::providers as oauth_providers;

    use super::{disconnected_backends, DisconnectReason};

    /// The athlete's disconnect clears the pair; a reclaim, a revocation or a
    /// takeover withdraws the grant it names and keeps the session
    /// (carnet#1494).
    #[test]
    fn only_the_athlete_or_an_admin_clears_the_whole_pair() {
        for reason in [DisconnectReason::Athlete, DisconnectReason::Admin] {
            assert_eq!(
                disconnected_backends(oauth_providers::STRAVA, reason),
                [oauth_providers::STRAVA, oauth_providers::SCIOTTE],
                "bug: a {reason:?} disconnect leaves half the card connected"
            );
        }
        for reason in [
            DisconnectReason::SeatReclaim,
            DisconnectReason::ProviderRevoked,
            DisconnectReason::TakenOver,
        ] {
            assert_eq!(
                disconnected_backends(oauth_providers::STRAVA, reason),
                [oauth_providers::STRAVA],
                "bug: a {reason:?} disconnect takes the athlete's session with the grant"
            );
        }
    }
}
