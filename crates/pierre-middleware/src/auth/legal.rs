// ABOUTME: Admits an authenticated account through pierre_auth's admission gate: its status, then the legal gate for the credential presented
// ABOUTME: Names which credential a request carries, and keeps a legal refusal counted as activity (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_auth::auth::Claims;
use pierre_auth::user_status::{admit_account, Credential};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{User, UserStatus};
use tracing::warn;
use uuid::Uuid;

use super::{GrantPolicy, McpAuthMiddleware};

/// The delegated-access endpoint a scoped request is addressed to.
///
/// The legal gate tells them apart: a grant refused at `/mcp` is sent to
/// re-authorize through the hosted accept page, one refused at A2A is told
/// where to accept, since an agent cannot show that page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopedDoor {
    /// The MCP transport, `/mcp`.
    Mcp,
    /// The A2A endpoints.
    A2a,
}

/// The credential a valid JWT is under `policy`.
///
/// A first-party session, exempt from the legal gate on a route an owing
/// account must still reach or as an admin's support session, or a delegated
/// grant at the door it was presented to.
///
/// A delegated grant never passes a path that reads no scope, and a session
/// never passes a scoped one ([`super::policy_admits`]), so the session arms
/// are the only ones a direct path reaches. The support session is the
/// admin's, already found live ([`McpAuthMiddleware::live_impersonation`]):
/// the athlete it acts for accepts for themselves, never the admin for them.
pub(super) fn credential_of(claims: &Claims, policy: GrantPolicy<'_>) -> Credential {
    let session = claims.is_session();
    match policy {
        _ if session && claims.impersonation_session_id.is_some() => Credential::ExemptSession,
        GrantPolicy::DirectOwingTerms if session => Credential::ExemptSession,
        GrantPolicy::DirectOnly
        | GrantPolicy::DirectOwingTerms
        | GrantPolicy::DirectAwaitingApproval => Credential::Session,
        _ if session => Credential::Session,
        GrantPolicy::ScopesEnforced {
            door: ScopedDoor::Mcp,
            ..
        } => Credential::McpGrant,
        GrantPolicy::ScopesEnforced {
            door: ScopedDoor::A2a,
            ..
        } => Credential::A2aGrant,
    }
}

impl McpAuthMiddleware {
    /// Admit `user`, presenting `credential`, through the admission gate
    /// ([`admit_account`]): its status, then the legal gate.
    ///
    /// An account the legal gate refuses is still using Dravr: its client
    /// keeps calling while the person is sent to accept. The request is noted
    /// as activity, so the Strava seat reclaimer never reads that loop as an
    /// athlete who left.
    pub(super) async fn admit_owner(&self, user: &User, credential: Credential) -> AppResult<()> {
        let admitted =
            admit_account(user, credential, &self.legal_gate, &self.legal_accept_url).await;
        if let Err(e) = &admitted {
            if e.code == ErrorCode::LegalAcceptanceRequired {
                self.note_activity(user).await;
            }
            warn!(
                user_id = %user.id,
                status = ?user.user_status,
                credential = ?credential,
                error = %e,
                "Access denied by the account admission gate"
            );
        }
        admitted
    }

    /// The account a JWT presented as `credential` acts for on a route an
    /// account still awaiting approval must reach
    /// ([`GrantPolicy::DirectAwaitingApproval`]): its plan, its checkout, its
    /// subscription.
    ///
    /// An active or suspended account meets the usual admission gate
    /// ([`Self::admit_owner`]), so a suspended one is refused as everywhere.
    /// A pending one is admitted by the legal gate in force for its session
    /// ([`pierre_auth::user_status::LegalGate::admit_session_whatever_status`]),
    /// or as an admin's support session, which the gate never asks to accept
    /// for the athlete and which the routes refuse every write.
    ///
    /// # Errors
    /// `NotFound` for a deleted account, `AccountSuspended` for a suspended
    /// one, the legal refusal for an account owing the acceptance, a
    /// database error when it cannot be read.
    pub(super) async fn standing_account_any_approval(
        &self,
        user_id: Uuid,
        credential: Credential,
    ) -> AppResult<User> {
        // SECURITY: Global lookup — JWT validation, no tenant context yet
        let user = self
            .repos
            .users
            .get_global(user_id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("User {user_id}")))?;
        if user.user_status != UserStatus::Pending {
            self.admit_owner(&user, credential).await?;
            return Ok(user);
        }
        if credential == Credential::ExemptSession {
            return Ok(user);
        }
        if let Err(e) = self.admit_session_legal(&user).await {
            // Still using Dravr while sent to accept, as admit_owner counts it.
            if e.code == ErrorCode::LegalAcceptanceRequired {
                self.note_activity(&user).await;
            }
            warn!(
                user_id = %user.id,
                status = ?user.user_status,
                credential = ?credential,
                error = %e,
                "Access denied to a pending account by the legal gate"
            );
            return Err(e);
        }
        Ok(user)
    }

    /// Admit the account an A2A client acts for: the user who registered it,
    /// whose `client_credentials` token speaks for them as a delegated A2A
    /// grant does ([`Credential::A2aGrant`]). Its status first, then the
    /// legal gate, naming where to accept.
    ///
    /// # Errors
    /// `NotFound` when the owner's account is gone, the admission gate's
    /// refusal for one that is pending, suspended or has no legal acceptance
    /// in force, a database error when it cannot be read.
    pub async fn admit_a2a_client_owner(&self, owner: Uuid) -> AppResult<User> {
        self.standing_account(owner, Credential::A2aGrant).await
    }

    /// Admit the athlete a hosted page's link-token, or the session it was
    /// exchanged for, acts for: the connect picker and its pages, the hosted
    /// sign-in, the hosted import page (carnet#1081).
    ///
    /// The token is minted for a chat's linked athlete and stands in for
    /// their channel link on a page, so it is admitted as one
    /// ([`Credential::ChannelLink`]): its status first, then the legal gate.
    /// A page refused here names nothing the chat cannot: the chat's own
    /// card is where an owing athlete accepts.
    ///
    /// # Errors
    /// `NotFound` when the account is gone, the admission gate's refusal for
    /// one that is pending, suspended or has no legal acceptance in force, a
    /// database error when it cannot be read.
    pub async fn admit_link_token_holder(&self, user_id: Uuid) -> AppResult<User> {
        self.standing_account(user_id, Credential::ChannelLink)
            .await
    }

    /// Refuse `user`'s first-party session, whatever its approval status, an
    /// action that waits for the acceptance in force: the waiting screen's
    /// routes, which verify the session without the status gate, joining a
    /// group or holding an invite (carnet#1081). The refusal is the one the
    /// gate answers everywhere else, naming where to accept.
    ///
    /// # Errors
    /// [`pierre_core::errors::AppError::legal_acceptance_required`] while the
    /// account has no acceptance in force, a database error when it cannot be
    /// read.
    pub async fn admit_session_legal(&self, user: &User) -> AppResult<()> {
        self.legal_gate
            .admit_session_whatever_status(user, &self.legal_accept_url)
            .await
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::constants::service_names::{MCP, PIERRE_MCP_SERVER};
    use pierre_core::permissions::scopes::OAuthScope;

    use super::*;

    /// A first-party session's claims (no client), an impersonation when
    /// `support` is set.
    fn session(support: bool) -> Claims {
        Claims {
            sub: Uuid::new_v4().to_string(),
            email: "athlete@example.com".to_owned(),
            iat: 0,
            exp: 0,
            iss: PIERRE_MCP_SERVER.to_owned(),
            jti: "jti-1".to_owned(),
            aud: MCP.to_owned(),
            active_tenant_id: None,
            impersonator_id: support.then(|| Uuid::new_v4().to_string()),
            impersonation_session_id: support.then(|| "support-1".to_owned()),
            scope: OAuthScope::render_granted(&OAuthScope::self_grant()),
            client_id: None,
            grant_id: None,
            client_grant_id: None,
            session_family: None,
            cnf: None,
        }
    }

    #[test]
    fn a_session_awaiting_approval_is_gated_and_a_support_session_is_exempt() {
        assert_eq!(
            credential_of(&session(false), GrantPolicy::DirectAwaitingApproval),
            Credential::Session,
            "bug: an account's own session skips the legal gate on the plan routes"
        );
        assert_eq!(
            credential_of(&session(true), GrantPolicy::DirectAwaitingApproval),
            Credential::ExemptSession,
            "bug: an admin's support session is asked to accept for the athlete"
        );
    }
}
