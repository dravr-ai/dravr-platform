// ABOUTME: Admits an authenticated account through pierre_auth's admission gate: its status, then the legal gate for the credential presented
// ABOUTME: Split from auth.rs; names which credential a request carries and keeps a legal refusal counted as activity (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_auth::auth::Claims;
use pierre_auth::user_status::{admit_account, Credential};
use pierre_core::errors::{AppResult, ErrorCode};
use pierre_core::models::User;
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

/// The credential a valid JWT is under `policy`: a first-party session, or a
/// delegated grant at the door it was presented to.
///
/// A delegated grant never passes a path that reads no scope, and a session
/// never passes a scoped one ([`super::policy_admits`]), so the session arm
/// is the only one a direct path reaches.
pub(super) fn credential_of(claims: &Claims, policy: GrantPolicy<'_>) -> Credential {
    match policy {
        _ if claims.is_session() => Credential::Session,
        GrantPolicy::DirectOnly => Credential::Session,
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
}
