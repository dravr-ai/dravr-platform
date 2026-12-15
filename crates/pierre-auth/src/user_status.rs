// ABOUTME: Account admission gate — Pending/Suspended blocked, then a credential refused while its account has no legal acceptance in force
// ABOUTME: Shared by HTTP/JWT middleware, the OAuth refresh grant and messaging ingress so policy lives in one place
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Account admission
//!
//! Centralizes what an authenticated caller's account must be before any
//! user-action runs. Without a shared gate, an unapproved account could chat
//! freely via a messaging channel (which bypasses JWT middleware) while being
//! blocked on the HTTP API.
//!
//! Callers map the returned [`AppError`] to their transport's reply: HTTP
//! middleware bubbles it up to the standard error envelope, messaging ingress
//! looks the error code up via a transport-specific string registry. Keeping
//! the policy in one place means flipping `Pending → Active` in the admin
//! console takes effect instantly across every transport.
//!
//! ## Behavior
//!
//! [`admit_account`] runs, in order:
//!
//! - [`UserStatus::Active`] — passes the status check.
//! - [`UserStatus::Suspended`] — [`AppError::account_suspended`] (`ErrorCode::AccountSuspended`).
//! - [`UserStatus::Pending`] — [`AppError::account_pending`] (`ErrorCode::AccountPending`).
//! - The legal gate ([`LegalGate`], carnet#1081): a credential the gate
//!   covers ([`Credential::legal_gated`]) whose account has no acceptance of
//!   the Terms of Service and the Privacy Policy in force
//!   ([`pierre_core::models::LegalStatus::blocking`]) —
//!   [`AppError::legal_acceptance_required`] (`ErrorCode::LegalAcceptanceRequired`).
//!
//! The legal gate covers a credential kind only once the surface it serves
//! can show the accept screen or name where to accept: the third-party
//! credentials, whose client re-authorizes through the hosted accept page or
//! is told where to accept, and Dravr's own sessions, whose web and iOS apps
//! keep the session and answer the 403 with their accept screen. A session
//! on a route an owing account must still reach, and an admin's support
//! session, pass ([`Credential::ExemptSession`]). Gating another kind is one
//! arm of [`Credential::legal_gated`].
//!
//! Renewing a grant reads the account's status before what it owes, as
//! admission does: a pending or suspended account is never sent to
//! re-authorize, which `/oauth2/authorize` refuses it (carnet#1884). That
//! is [`LegalGate::refuses_account`].

use std::fmt;
use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{LegalRequirement, User, UserStatus};
use pierre_database::repositories::LegalAcceptanceRepository;
use serde_json::Value;
use uuid::Uuid;

/// The `details` key a legal refusal carries, `true`, when its credential's
/// client re-authorizes to accept ([`Credential::reauthorizes`]): the MCP
/// transport answers it with a `401 invalid_token` instead of a 403.
pub const REAUTHORIZE_DETAIL: &str = "reauthorize";

/// Enforce the global account-status policy.
///
/// Returns `Ok(())` for active accounts and a structured [`AppError`] for
/// pending or suspended accounts so callers can surface a transport-appropriate
/// response (HTTP error envelope, translated messaging string, …).
///
/// # Errors
///
/// - [`AppError::account_pending`] — account is awaiting admin approval.
/// - [`AppError::account_suspended`] — account has been suspended.
pub fn enforce_user_status(status: UserStatus) -> AppResult<()> {
    match status {
        UserStatus::Active => Ok(()),
        UserStatus::Pending => Err(AppError::account_pending(
            "Your account is pending admin approval",
        )),
        UserStatus::Suspended => Err(AppError::account_suspended(
            "Your account has been suspended",
        )),
    }
}

/// The credential a request presents for an account, as the legal gate
/// tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credential {
    /// A first-party session: Dravr's own web or iOS app, its cookie or its
    /// bearer.
    Session,
    /// A first-party session the legal gate lets through.
    ///
    /// On a route an account owing the acceptance must still reach (reading
    /// its session, its data rights, its language, taking something back,
    /// leaving), or an admin's support session, which cannot accept for the
    /// athlete.
    ExemptSession,
    /// A delegated OAuth access token a third-party client presents to
    /// `/mcp`.
    McpGrant,
    /// A delegated OAuth access token an agent presents to `/a2a`, or an A2A
    /// client's `client_credentials` token, which acts as the user who
    /// registered the client.
    A2aGrant,
    /// A personal MCP token (`pmcp_`) an athlete minted for an MCP client.
    McpToken,
    /// An API key.
    ApiKey,
    /// A messaging channel link.
    ChannelLink,
    /// An OAuth refresh token a third-party client exchanges.
    RefreshGrant,
    /// An agent-write token at its own endpoint.
    AgentWrite,
}

impl Credential {
    /// Whether the legal gate refuses this credential while its account has
    /// no acceptance in force.
    ///
    /// The third-party credentials, whose client can send the person to
    /// accept: an MCP client re-authorizes through the hosted accept page; an
    /// A2A agent's, a key's or a personal token's refusal names the web app,
    /// where the person accepts and the same credential works again. Dravr's
    /// own sessions too: the web and iOS apps keep the session on the 403 and
    /// show their accept screen. A channel link too: a direct message gets a
    /// card linking to the hosted accept page, a group a line asking for a
    /// direct message. An exempt session and agent-write pass: an exempt
    /// route is how an owing account accepts, reads its rights, takes
    /// something back or leaves, and agent-write has no way to send a refused
    /// person to accept, so a refusal there would strand them.
    #[must_use]
    pub const fn legal_gated(self) -> bool {
        match self {
            Self::Session
            | Self::McpGrant
            | Self::A2aGrant
            | Self::McpToken
            | Self::ApiKey
            | Self::RefreshGrant
            | Self::ChannelLink => true,
            Self::ExemptSession | Self::AgentWrite => false,
        }
    }

    /// Whether a refusal of this credential sends its client back through
    /// authorization, where the hosted accept page waits: a delegated grant,
    /// whose client re-authorizes on a `401 invalid_token`, from `/mcp` or
    /// the refresh. An A2A agent, a key or a personal token is told where to
    /// accept instead: none of their clients can show the accept page.
    #[must_use]
    pub const fn reauthorizes(self) -> bool {
        matches!(self, Self::McpGrant | Self::RefreshGrant)
    }
}

/// The legal gate: whether an account has an acceptance of the Terms of
/// Service and the Privacy Policy in force, read once per admission.
///
/// No cache: the read is one primary-key lookup, and a cached answer would
/// keep refusing an athlete who just accepted on another replica.
#[derive(Clone)]
pub struct LegalGate {
    acceptances: Arc<dyn LegalAcceptanceRepository>,
    required: LegalRequirement,
}

impl fmt::Debug for LegalGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LegalGate")
            .field("required", &self.required)
            .finish_non_exhaustive()
    }
}

impl LegalGate {
    /// The gate under the current requirement, reading `acceptances`.
    #[must_use]
    pub fn new(acceptances: Arc<dyn LegalAcceptanceRepository>) -> Self {
        Self {
            acceptances,
            required: LegalRequirement::CURRENT,
        }
    }

    /// The gate under `required` instead of the current requirement: a bump
    /// and its notice window, for a test that cannot wait for one.
    #[must_use]
    pub const fn with_requirement(mut self, required: LegalRequirement) -> Self {
        self.required = required;
        self
    }

    /// Whether `user`'s `credential` is refused for want of an acceptance in
    /// force, its status read first.
    ///
    /// `false` without a read for an account that is not active.
    ///
    /// A pending or suspended account is refused for its status where it is
    /// served ([`admit_account`]), and `/oauth2/authorize` refuses it, so a
    /// renewal must never send it to re-authorize for the Terms: its client
    /// would drop the grant it keeps once reinstated (carnet#1884).
    ///
    /// # Errors
    /// Returns an error when the acceptance cannot be read.
    pub async fn refuses_account(&self, user: &User, credential: Credential) -> AppResult<bool> {
        if user.user_status != UserStatus::Active {
            return Ok(false);
        }
        self.refuses(user.id, credential).await
    }

    /// Refuse `user`'s first-party session an action that waits for the
    /// acceptance in force, whatever the account's approval status: what a
    /// Pending account does from the waiting screen to join a group, which
    /// [`admit_account`] never reaches (carnet#1081).
    ///
    /// # Errors
    /// [`AppError::legal_acceptance_required`] naming `accept_url` while the
    /// account has no acceptance in force, and an error when the acceptance
    /// cannot be read.
    pub async fn admit_session_whatever_status(
        &self,
        user: &User,
        accept_url: &str,
    ) -> AppResult<()> {
        if self.refuses(user.id, Credential::Session).await? {
            return Err(self.refusal(Credential::Session, accept_url));
        }
        Ok(())
    }

    /// Whether what Dravr does on its own initiative about `user_id` is held.
    ///
    /// Held for want of an acceptance in force: its proactive chat posts and
    /// a coach's reads of its data (carnet#1081, phase C). The same
    /// `blocking` the credential gate refuses on, so an account created
    /// before the gate is never held.
    ///
    /// # Errors
    /// Returns an error when the acceptance cannot be read: a send path lets
    /// the send go (`pierre_services::legal_acceptance::send_held`), a read
    /// path refuses.
    pub async fn holds(&self, user_id: Uuid) -> AppResult<bool> {
        Ok(self
            .acceptances
            .legal_status_under(user_id, self.required, Timestamp::now())
            .await?
            .blocking)
    }

    /// Whether `credential`, acting for `user_id`, is refused for want of an
    /// acceptance in force. `false` without a read for a credential the gate
    /// does not cover.
    ///
    /// # Errors
    /// Returns an error when the acceptance cannot be read.
    async fn refuses(&self, user_id: Uuid, credential: Credential) -> AppResult<bool> {
        if !credential.legal_gated() {
            return Ok(false);
        }
        self.holds(user_id).await
    }

    /// The refusal of `credential` for an account with no acceptance in
    /// force, naming `accept_url` where the person accepts. A credential
    /// whose client re-authorizes carries `details.reauthorize`, which the
    /// MCP transport answers with a `401 invalid_token` challenge.
    #[must_use]
    fn refusal(&self, credential: Credential, accept_url: &str) -> AppError {
        let mut refusal = AppError::legal_acceptance_required(self.required, accept_url);
        if credential.reauthorizes() {
            if let Some(details) = refusal
                .details
                .as_deref_mut()
                .and_then(|details| details.as_object_mut())
            {
                details.insert(REAUTHORIZE_DETAIL.to_owned(), Value::Bool(true));
            }
        }
        refusal
    }
}

/// Admit `user`, presenting `credential`, to be served: the account-status
/// policy ([`enforce_user_status`]), then the legal gate.
///
/// The account's status is named before what it owes: a state an acceptance
/// cannot lift comes first.
///
/// # Errors
///
/// - [`AppError::account_suspended`] / [`AppError::account_pending`] — as
///   [`enforce_user_status`].
/// - [`AppError::legal_acceptance_required`] — a gated credential whose
///   account has no acceptance in force, naming `accept_url`.
/// - A database error when the acceptance cannot be read.
pub async fn admit_account(
    user: &User,
    credential: Credential,
    gate: &LegalGate,
    accept_url: &str,
) -> AppResult<()> {
    enforce_user_status(user.user_status)?;
    if gate.refuses(user.id, credential).await? {
        return Err(gate.refusal(credential, accept_url));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use pierre_core::constants::legal::{
        LegalVersions, PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION,
    };
    use pierre_core::errors::ErrorCode;
    use pierre_core::models::{
        AccountOrigin, LegalAcceptance, LegalAcceptanceSource, LegalAcceptanceSurface,
    };
    use pierre_database::repositories::LegalStanding;

    use super::*;

    /// An acceptance store answering one standing for every account, or
    /// failing every read when it holds none: the database gone.
    struct Standing(Option<LegalStanding>);

    #[async_trait]
    impl LegalAcceptanceRepository for Standing {
        async fn get_legal_standing(&self, _user_id: Uuid) -> AppResult<LegalStanding> {
            self.0
                .clone()
                .ok_or_else(|| AppError::database("legal_acceptances is unreachable"))
        }

        async fn record_legal_acceptance(
            &self,
            _user_id: Uuid,
            _terms_version: &str,
            _privacy_version: &str,
            _source: LegalAcceptanceSource,
            _surface: LegalAcceptanceSurface,
            _locale: Option<&str>,
        ) -> AppResult<LegalAcceptance> {
            Err(AppError::database("the stand-in records nothing"))
        }
    }

    /// The gate over an account of `origin` whose standing acceptance is the
    /// current versions when `accepted`, none otherwise.
    fn gate(origin: AccountOrigin, accepted: bool) -> LegalGate {
        let accepted = accepted.then(|| LegalAcceptance {
            terms_version: TERMS_ACCEPTANCE_VERSION.to_owned(),
            privacy_version: PRIVACY_ACCEPTANCE_VERSION.to_owned(),
            accepted_at: Timestamp::now(),
        });
        LegalGate::new(Arc::new(Standing(Some(LegalStanding { accepted, origin }))))
    }

    /// A requirement bumped past the current versions, which become the
    /// previous pair, blocking from `effective_at`.
    const fn bumped(effective_at: &'static str) -> LegalRequirement {
        LegalRequirement {
            terms_version: "2099-01-01",
            privacy_version: "2099-01-02",
            effective_at,
            previous: Some(LegalVersions {
                terms_version: TERMS_ACCEPTANCE_VERSION,
                privacy_version: PRIVACY_ACCEPTANCE_VERSION,
            }),
            ..LegalRequirement::CURRENT
        }
    }

    #[tokio::test]
    async fn only_a_new_account_with_no_acceptance_in_force_is_held() {
        let id = Uuid::new_v4();
        assert_eq!(
            gate(AccountOrigin::New, false).holds(id).await.ok(),
            Some(true),
            "bug: a new account that never accepted must be held"
        );
        assert_eq!(
            gate(AccountOrigin::Existing, false).holds(id).await.ok(),
            Some(false),
            "bug: an account created before the gate is asked, never held"
        );
        assert_eq!(
            gate(AccountOrigin::New, true).holds(id).await.ok(),
            Some(false),
            "bug: a new account that accepted the current versions must not be held"
        );
    }

    #[tokio::test]
    async fn a_bump_holds_a_new_account_only_once_its_notice_ran_out() {
        let id = Uuid::new_v4();
        assert_eq!(
            gate(AccountOrigin::New, true)
                .with_requirement(bumped("2999-01-01"))
                .holds(id)
                .await
                .ok(),
            Some(false),
            "bug: the previous versions are in force while the notice runs"
        );
        assert_eq!(
            gate(AccountOrigin::New, true)
                .with_requirement(bumped("2000-01-01"))
                .holds(id)
                .await
                .ok(),
            Some(true),
            "bug: once the notice ran out, only the new versions are in force"
        );
        assert_eq!(
            gate(AccountOrigin::Existing, true)
                .with_requirement(bumped("2000-01-01"))
                .holds(id)
                .await
                .ok(),
            Some(false),
            "bug: an account created before the gate is never held, bump or not"
        );
    }

    #[tokio::test]
    async fn an_unreadable_acceptance_is_an_error_never_an_answer() {
        let held = LegalGate::new(Arc::new(Standing(None)))
            .holds(Uuid::new_v4())
            .await;
        assert!(
            held.is_err(),
            "bug: an unreadable acceptance must reach the caller, which decides: {held:?}"
        );
    }

    #[test]
    fn each_status_is_named_as_itself() {
        assert_eq!(
            enforce_user_status(UserStatus::Suspended).map_err(|e| e.code),
            Err(ErrorCode::AccountSuspended),
            "bug: a suspension must be named as one"
        );
        assert_eq!(
            enforce_user_status(UserStatus::Pending).map_err(|e| e.code),
            Err(ErrorCode::AccountPending),
            "bug: a pending account must be named as one"
        );
        assert!(
            enforce_user_status(UserStatus::Active).is_ok(),
            "bug: an active account must pass the status check"
        );
    }

    #[test]
    fn sessions_third_party_credentials_and_channel_links_are_gated() {
        for gated in [
            Credential::Session,
            Credential::McpGrant,
            Credential::A2aGrant,
            Credential::McpToken,
            Credential::ApiKey,
            Credential::RefreshGrant,
            Credential::ChannelLink,
        ] {
            assert!(gated.legal_gated(), "bug: {gated:?} must be gated");
        }
        for open in [Credential::ExemptSession, Credential::AgentWrite] {
            assert!(
                !open.legal_gated(),
                "bug: {open:?} must pass the legal gate"
            );
        }
    }

    #[test]
    fn only_a_delegated_grant_is_sent_to_reauthorize() {
        for delegated in [Credential::McpGrant, Credential::RefreshGrant] {
            assert!(
                delegated.reauthorizes(),
                "bug: {delegated:?} re-authorizes through the hosted accept page"
            );
        }
        for told in [
            Credential::Session,
            Credential::A2aGrant,
            Credential::McpToken,
            Credential::ApiKey,
        ] {
            assert!(
                !told.reauthorizes(),
                "bug: {told:?} has no authorization to go back to"
            );
        }
    }
}
