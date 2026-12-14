// ABOUTME: What a grant must still hold before it mints: its resource server, its tenant membership, its live consent grant
// ABOUTME: A grant bound to one resource server never mints for another; a tenant the user left ends the grant; each user's redemptions are metered before one is spent
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use tracing::{error, warn};
use uuid::Uuid;

use super::details::granted_details;
use super::OAuth2AuthorizationServer;
use crate::activity;
use crate::dpop::{BEARER_SCHEME, DPOP_SCHEME};
use crate::oauth2_server::authorization_details::{GrantDocument, AGENT_WRITE_SCOPE};
use crate::oauth2_server::models::{OAuth2Error, OAuth2RefreshToken};
use crate::oauth2_server::resource::{token_audience, ResourceServers};
use crate::oauth2_server::step_up_echo::StepUpEcho;
use crate::rate_limiting::OAuth2Endpoint;
use crate::user_status::Credential;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::User;

/// The `error_description` of a refresh refused for want of a legal acceptance.
///
/// Its account has no acceptance of the Terms of Service and the Privacy
/// Policy in force (carnet#1081): `invalid_grant`, so the client sends the
/// athlete through authorization again, where the hosted accept page asks.
pub const TERMS_NOT_ACCEPTED_DESCRIPTION: &str = "The athlete must accept Dravr's current Terms of Service and Privacy Policy; authorize this application again";

/// The refusal of a refresh whose account has no legal acceptance in force.
fn terms_not_accepted() -> OAuth2Error {
    OAuth2Error::invalid_grant(TERMS_NOT_ACCEPTED_DESCRIPTION)
}

/// Whether `refusal` is a refresh refused for want of a legal acceptance.
pub(super) fn is_terms_not_accepted(refusal: &OAuth2Error) -> bool {
    refusal.error == "invalid_grant"
        && refusal.error_description.as_deref() == Some(TERMS_NOT_ACCEPTED_DESCRIPTION)
}

/// The `error_description` of a refresh whose account or legal acceptance
/// could not be read: a `temporarily_unavailable` that says nothing about the
/// grant, so its client keeps the tokens it holds and retries.
const LEGAL_READ_FAILED_DESCRIPTION: &str = "Failed to read the legal acceptance";

/// The refusal of a renewal whose account or legal acceptance could not be
/// read: `temporarily_unavailable` (503), as
/// [`OAuth2AuthorizationServer::admit_grant_user`]
/// answers a limiter it cannot count with.
///
/// Not `server_error`: the MCP TypeScript SDK treats a `server_error` on
/// refresh as a dead refresh and starts a new authorization, which would
/// send the athlete through consent again over an outage, while it re-throws
/// `temporarily_unavailable` with the tokens kept.
pub(super) fn legal_read_failed() -> OAuth2Error {
    OAuth2Error::temporarily_unavailable(LEGAL_READ_FAILED_DESCRIPTION)
}

/// Whether `refusal` is a renewal whose account or legal acceptance could not
/// be read ([`legal_read_failed`]).
pub(super) fn is_legal_read_failure(refusal: &OAuth2Error) -> bool {
    refusal.error == "temporarily_unavailable"
        && refusal.error_description.as_deref() == Some(LEGAL_READ_FAILED_DESCRIPTION)
}

/// Whose consent, to which client and in which tenant, a token rides on.
#[derive(Debug, Clone)]
pub struct TokenGrant {
    /// The athlete who consented
    pub user_id: Uuid,
    /// The tenant the consent was given in
    pub tenant_id: String,
    /// The client it was given to
    pub client_id: String,
    /// The scope the token carries, space-delimited
    pub scope: String,
}

/// The `token_type` a token response names: `DPoP` for a token bound to the
/// key `dpop_jkt` names (RFC 9449 §5), `Bearer` otherwise.
pub(super) const fn token_type(dpop_jkt: Option<&str>) -> &'static str {
    if dpop_jkt.is_some() {
        DPOP_SCHEME
    } else {
        BEARER_SCHEME
    }
}

/// Whether a grant bound to `bound` may mint for a request whose verified
/// proof was signed by `presented`: always for an unbound grant, and only with
/// a proof by the bound key otherwise.
fn dpop_binding_holds(bound: Option<&str>, presented: Option<&str>) -> Result<(), OAuth2Error> {
    match (bound, presented) {
        (None, _) => Ok(()),
        (Some(_), None) => Err(OAuth2Error::invalid_dpop_proof(
            "This grant is bound to a DPoP key; a DPoP proof signed by it is required",
        )),
        (Some(bound), Some(presented)) if bound == presented => Ok(()),
        (Some(_), Some(_)) => Err(OAuth2Error::invalid_dpop_proof(
            "The DPoP proof is not signed by the key this grant is bound to",
        )),
    }
}

/// Refuse to rotate a refresh family bound to a `DPoP` key without a proof by
/// that key (RFC 9449 §5). `grant` is the presented token's row, read before
/// rotation; `None` (unknown or revoked) is left to the rotation to refuse.
///
/// # Errors
/// `invalid_dpop_proof` when the proof is missing or signed by another key.
pub(super) fn require_refresh_dpop_binding(
    grant: Option<&OAuth2RefreshToken>,
    dpop_jkt: Option<&str>,
) -> Result<(), OAuth2Error> {
    let bound = grant.and_then(|grant| grant.dpop_jkt.as_deref());
    dpop_binding_holds(bound, dpop_jkt).inspect_err(|_| {
        warn!("Refresh refused: the family is DPoP-bound and the proof is missing or mismatched");
    })
}

impl OAuth2AuthorizationServer {
    /// Refuse to redeem a code bound to a `DPoP` key (RFC 9449 §10) without a
    /// proof by that key, before the code is spent: the client holding the
    /// key can still redeem it. A code that no longer matches (spent,
    /// expired, another client's) is left to the exchange to refuse.
    ///
    /// # Errors
    /// `invalid_dpop_proof` when the proof is missing or signed by another
    /// key; `server_error` when the code cannot be read.
    pub(super) async fn require_code_dpop_binding(
        &self,
        code: &str,
        client_id: &str,
        redirect_uri: &str,
        dpop_jkt: Option<&str>,
    ) -> Result<(), OAuth2Error> {
        let live = self
            .oauth2_server
            .peek_auth_code(code, client_id, redirect_uri, Timestamp::now())
            .await
            .map_err(|e| {
                error!(client_id, error = %e, "Could not read the authorization code's DPoP binding");
                OAuth2Error::server_error("Failed to read the authorization code")
            })?;
        let bound = live.as_ref().and_then(|live| live.dpop_jkt.as_deref());
        dpop_binding_holds(bound, dpop_jkt).inspect_err(|_| {
            warn!(client_id, "Code exchange refused: the code is DPoP-bound and the proof is missing or mismatched");
        })
    }

    /// The audience of a token minted from a grant bound to `granted`, when
    /// the request names `requested`: [`token_audience`] over the platform's
    /// MCP and A2A identifiers and the satellites'.
    ///
    /// # Errors
    /// As [`token_audience`].
    pub(super) fn audience(
        &self,
        requested: Option<&str>,
        granted: Option<&str>,
    ) -> Result<Option<String>, OAuth2Error> {
        let platform: Vec<&str> = self.resources.iter().map(String::as_str).collect();
        let a2a: Vec<&str> = self.a2a_resources.iter().map(String::as_str).collect();
        let agent_write: Vec<&str> = self
            .agent_write_resources
            .iter()
            .map(String::as_str)
            .collect();
        let satellites: Vec<&str> = self.satellites.iter().map(String::as_str).collect();
        token_audience(
            &ResourceServers {
                platform: &platform,
                a2a: &a2a,
                agent_write: &agent_write,
                satellites: &satellites,
            },
            requested,
            granted,
        )
    }

    /// The delegated grant a live access token this server minted rides on.
    /// `None` for anything else: a token that does not verify or has expired, a
    /// first-party session ([`Claims::is_session`](crate::auth::Claims::is_session),
    /// never a token an application holds, however wide its grant), a
    /// client-credentials token.
    #[must_use]
    pub fn delegated_grant_of_access_token(&self, token: &str) -> Option<TokenGrant> {
        let claims = self
            .auth_manager
            .validate_resource_token(token, &self.jwks_manager, &self.served())
            .ok()?;
        if claims.is_session() || claims.client_credentials_client().is_some() {
            return None;
        }
        Some(TokenGrant {
            user_id: Uuid::parse_str(&claims.sub).ok()?,
            tenant_id: claims.active_tenant_id?,
            client_id: claims.client_id?,
            scope: claims.scope,
        })
    }

    /// Refuse a grant whose tenant `user_id` no longer belongs to.
    ///
    /// A grant is authorized in one tenant, and every token it mints acts in
    /// that tenant: the platform's `/mcp` takes the token's
    /// `active_tenant_id`, and a satellite, which holds no tenant data, takes
    /// it on trust. A grant outlives the membership it was authorized under
    /// (its refresh token is good for days), so membership is confirmed at
    /// every mint. Without the tenant there is nothing the athlete consented
    /// to act in, so no token is minted at all.
    ///
    /// # Errors
    /// `invalid_grant` when the membership is gone; `server_error` when it
    /// cannot be read, which never mints a token either.
    pub(super) async fn require_grant_tenant(
        &self,
        user_id: Uuid,
        tenant_id: &str,
    ) -> Result<(), OAuth2Error> {
        if self.still_member(user_id, tenant_id).await? {
            Ok(())
        } else {
            Err(left_tenant(user_id))
        }
    }

    /// Whether `user_id` still belongs to `tenant_id`.
    async fn still_member(&self, user_id: Uuid, tenant_id: &str) -> Result<bool, OAuth2Error> {
        let tenants = self.tenants.list_for_user(user_id).await.map_err(|e| {
            error!(user_id = %user_id, error = %e, "Could not read the user's tenants to mint a token");
            OAuth2Error::server_error("Failed to confirm the grant's tenant")
        })?;
        Ok(tenants
            .iter()
            .any(|tenant| tenant.id.to_string() == tenant_id))
    }

    /// Check a refresh before its token is rotated away: the requested
    /// resource must be the grant's resource server, the grant's tenant
    /// must still be the user's, the consent grant it names must still
    /// stand ([`Self::require_live_client_grant`]), and an active account
    /// renewing a grant its client re-authorizes for must have a legal
    /// acceptance in force ([`Self::require_legal_acceptance`]).
    /// A tenant the user left revokes the token's whole family, so the grant
    /// cannot be retried; an acceptance owed revokes nothing, so the family
    /// refreshes again once the athlete accepted.
    ///
    /// A token that is unknown, spent or expired passes here and is refused by
    /// the rotation, which reads it under the client's id. The grant it read
    /// comes back, `None` when the token is unknown or spent, with the
    /// details its consent grant was approved for.
    ///
    /// # Errors
    /// `invalid_target` for a resource outside the grant's resource server,
    /// `invalid_grant` for a tenant the user left, a consent grant revoked
    /// or expired, or an acceptance owed ([`TERMS_NOT_ACCEPTED_DESCRIPTION`]);
    /// `temporarily_unavailable` when the account or its acceptance cannot be
    /// read ([`legal_read_failed`]); `server_error` when the token, the
    /// membership, the consent grant or the revocation cannot be read or
    /// written.
    pub(super) async fn check_refresh_grant(
        &self,
        presented: &str,
        requested: Option<&str>,
    ) -> Result<(Option<OAuth2RefreshToken>, Option<GrantDocument>), OAuth2Error> {
        let grant = self
            .oauth2_server
            .get_refresh_token_by_value(presented)
            .await
            .map_err(|e| {
                error!(error = %e, "Could not read the refresh token's grant");
                OAuth2Error::server_error("Failed to read the refresh token")
            })?;
        let Some(grant) = grant.filter(|grant| !grant.revoked) else {
            return Ok((None, None));
        };
        self.audience(requested, grant.resource.as_deref())?;
        if self.still_member(grant.user_id, &grant.tenant_id).await? {
            let details = self
                .require_live_client_grant(
                    grant.user_id,
                    &grant.tenant_id,
                    &grant.client_id,
                    grant.client_grant_id.as_deref(),
                )
                .await?;
            self.require_legal_acceptance(grant.user_id, grant.resource.as_deref())
                .await?;
            return Ok((Some(grant), details));
        }
        self.oauth2_server
            .revoke_refresh_token_family(presented)
            .await
            .map_err(|e| {
                error!(error = %e, "Could not revoke a grant whose tenant was left");
                OAuth2Error::server_error("Failed to revoke the refresh token")
            })?;
        Err(left_tenant(grant.user_id))
    }

    /// Refuse a refresh of a grant bound to `resource` while `user_id` has no
    /// legal acceptance in force ([`Self::refuses_renewal`]).
    ///
    /// The refusal is noted as activity, as the middleware's is: the client
    /// keeps asking while the person is sent to accept.
    ///
    /// # Errors
    /// `invalid_grant` naming [`TERMS_NOT_ACCEPTED_DESCRIPTION`]; nothing is
    /// rotated or revoked. `temporarily_unavailable` when the account or the
    /// acceptance cannot be read ([`legal_read_failed`]).
    pub(super) async fn require_legal_acceptance(
        &self,
        user_id: Uuid,
        resource: Option<&str>,
    ) -> Result<(), OAuth2Error> {
        let read_failed = |e: AppError| {
            error!(%user_id, error = %e, "Could not read the legal acceptance a refresh needs");
            legal_read_failed()
        };
        // SECURITY: Global lookup — a refresh carries no tenant context yet
        let Some(user) = self.users.get_global(user_id).await.map_err(read_failed)? else {
            // An account that is gone owes nothing; the tenant check, which
            // finds no membership, refuses its grant.
            return Ok(());
        };
        if self
            .refuses_renewal(&user, resource, Credential::RefreshGrant)
            .await
            .map_err(read_failed)?
        {
            warn!(%user_id, "Refresh refused: the account has no legal acceptance in force; it must authorize again");
            return Err(terms_not_accepted());
        }
        Ok(())
    }

    /// Whether the legal gate refuses to renew `user`'s grant bound to
    /// `resource`, presented as `credential`.
    ///
    /// A refusal is noted as activity.
    ///
    /// Status first ([`LegalGate::refuses_account`](crate::user_status::LegalGate::refuses_account)):
    /// a pending or suspended account is never sent to re-authorize, which
    /// `/oauth2/authorize` refuses it (carnet#1884). A grant bound to the A2A
    /// resource renews regardless: its agent cannot show the accept page, and
    /// `/a2a` refuses its calls naming where to accept, so once the person
    /// accepts on the web it works again without re-authorizing. So does one
    /// bound to the agent-write resource, whose door the legal gate does not
    /// cover ([`Credential::AgentWrite`]): refusing its renewal would strand a
    /// grant nothing else refuses.
    ///
    /// # Errors
    /// Returns an error when the acceptance cannot be read.
    pub(super) async fn refuses_renewal(
        &self,
        user: &User,
        resource: Option<&str>,
        credential: Credential,
    ) -> AppResult<bool> {
        let a2a_bound =
            resource.is_some_and(|resource| self.a2a_resources.iter().any(|a2a| a2a == resource));
        if a2a_bound || self.is_agent_write_resource(resource) {
            return Ok(false);
        }
        let refused = self.legal_gate.refuses_account(user, credential).await?;
        if refused {
            activity::note_activity(&*self.users, user).await;
        }
        Ok(refused)
    }

    /// Refuse to mint under a consent grant that no longer stands: revoked,
    /// past its expiry, or not the athlete's grant to `client_id` in
    /// `tenant_id`. A code or refresh token that names no grant (one minted
    /// before grants were named, or one no consent governs) mints as before.
    ///
    /// Read from the repository, never the resource servers' cached standing:
    /// a mint happens once an hour per connection, and a token it mints lives
    /// an hour. The details the grant was approved for come back, which the
    /// token response echoes (RFC 9396 §7); `None` for a plain grant.
    ///
    /// # Errors
    /// `invalid_grant` for a grant that no longer stands, so the client sends
    /// the athlete through consent again; `server_error` when it, or the
    /// details it stored, cannot be read.
    pub(super) async fn require_live_client_grant(
        &self,
        user_id: Uuid,
        tenant_id: &str,
        client_id: &str,
        client_grant_id: Option<&str>,
    ) -> Result<Option<GrantDocument>, OAuth2Error> {
        let Some(client_grant_id) = client_grant_id else {
            return Ok(None);
        };
        let grant = self
            .oauth2_server
            .get_client_grant(client_grant_id, &user_id.to_string(), tenant_id)
            .await
            .map_err(|e| {
                error!(%user_id, client_id, error = %e, "Could not read the consent grant a token is minted under");
                OAuth2Error::server_error("Failed to read the consent grant")
            })?;
        if let Some(grant) =
            grant.filter(|grant| grant.client_id == client_id && grant.is_live_at(Timestamp::now()))
        {
            return granted_details(Some(&grant));
        }
        warn!(%user_id, client_id, client_grant_id, "Grant refused: its consent was revoked or has expired");
        Err(OAuth2Error::invalid_grant(
            "The athlete's consent to this application was revoked or has expired; authorize it again",
        ))
    }

    /// The live step-up child of grant `client_grant_id`, as the token
    /// response states it; `None` for a token naming no grant, or a grant
    /// with no live child. A child past its expiry is not live, consumed or
    /// not, as introspection and the resource server read it.
    ///
    /// # Errors
    /// `server_error` when the children, or the child's details, cannot be
    /// read.
    pub(super) async fn step_up_echo(
        &self,
        user_id: Uuid,
        tenant_id: &str,
        client_grant_id: Option<&str>,
    ) -> Result<Option<StepUpEcho>, OAuth2Error> {
        let Some(parent) = client_grant_id else {
            return Ok(None);
        };
        let failed = |e: AppError| {
            error!(%user_id, client_grant_id = parent, error = %e, "Could not read a grant's step-up child");
            OAuth2Error::server_error("Failed to read the consent grant")
        };
        let now = Timestamp::now();
        self.oauth2_server
            .list_live_child_grants(&user_id.to_string(), tenant_id)
            .await
            .map_err(failed)?
            .iter()
            .find(|child| {
                child.terms.parent_grant_id == parent
                    && child.grant.scope != AGENT_WRITE_SCOPE
                    && child.grant.is_live_at(now)
            })
            .map(StepUpEcho::of_child)
            .transpose()
            .map_err(failed)
    }

    /// Count a refresh in its user's window, before the token is rotated away.
    ///
    /// Only a grant the rotation would exchange for `client_id` counts, so a
    /// replayed or expired token cannot fill the window of the athlete it
    /// belonged to, nor can another client's request.
    ///
    /// # Errors
    /// As [`Self::admit_grant_user`].
    pub(super) async fn admit_refresh_user(
        &self,
        grant: Option<&OAuth2RefreshToken>,
        client_id: &str,
    ) -> Result<(), OAuth2Error> {
        let live = grant
            .filter(|grant| grant.client_id == client_id && grant.expires_at > Timestamp::now());
        match live {
            Some(grant) => {
                self.admit_grant_user(grant.user_id, client_id, "refresh_token")
                    .await
            }
            None => Ok(()),
        }
    }

    /// Count a code exchange in its user's window, before the code is spent:
    /// a refusal after the consume would leave the client a code it can never
    /// redeem, and the athlete to authorize again. Hence the extra read, on a
    /// path a client takes once per connection.
    ///
    /// # Errors
    /// As [`Self::admit_grant_user`]; `server_error` when the code cannot be read.
    pub(super) async fn admit_code_user(
        &self,
        code: &str,
        client_id: &str,
        redirect_uri: &str,
    ) -> Result<(), OAuth2Error> {
        if self.token_limiter.is_none() {
            return Ok(());
        }
        let live = self
            .oauth2_server
            .peek_auth_code(code, client_id, redirect_uri, Timestamp::now())
            .await
            .map_err(|e| {
                error!(client_id, error = %e, "Could not read the authorization code's user");
                OAuth2Error::server_error("Failed to read the authorization code")
            })?;
        match live {
            Some(live) => {
                self.admit_grant_user(live.user_id, client_id, "authorization_code")
                    .await
            }
            None => Ok(()),
        }
    }

    /// Count one redemption in `user_id`'s window, shared by every replica
    /// through the limiter's store.
    ///
    /// # Errors
    /// `too_many_requests` with its wait when the window is full;
    /// `temporarily_unavailable` when the limiter cannot count the redemption,
    /// which leaves the grant unspent for the client's retry.
    async fn admit_grant_user(
        &self,
        user_id: Uuid,
        client_id: &str,
        grant_type: &str,
    ) -> Result<(), OAuth2Error> {
        let Some(limiter) = &self.token_limiter else {
            return Ok(());
        };
        let status = limiter
            .check_account_rate_limit(OAuth2Endpoint::TokenUser, user_id)
            .await
            .map_err(|e| {
                error!(%user_id, client_id, error = %e, "OAuth2 rate limiter could not count a user's token request");
                OAuth2Error::temporarily_unavailable(
                    "Rate limiting is temporarily unavailable; retry later",
                )
            })?;
        if !status.is_limited {
            return Ok(());
        }
        warn!(
            %user_id,
            client_id,
            grant_type,
            retry_after = status.retry_after_seconds,
            limit = status.limit,
            "OAuth token request refused: per-user window full"
        );
        Err(OAuth2Error {
            retry_after: status.retry_after_seconds,
            ..OAuth2Error::too_many_requests("Rate limit exceeded")
        })
    }
}

/// The refusal of a grant whose tenant the user no longer belongs to.
fn left_tenant(user_id: Uuid) -> OAuth2Error {
    warn!(user_id = %user_id, "Grant refused: the user no longer belongs to its tenant");
    OAuth2Error::invalid_grant(
        "The athlete no longer belongs to the tenant this grant was authorized in",
    )
}
