// ABOUTME: The passkey confirmation an admin gives for a console action that yields a super-admin credential
// ABOUTME: Binds an assertion to one action and its exact parameters; single use, past the passkey's hold, by the same active admin

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Admin step-up
//!
//! A console session opens the admin console, and is not enough for what
//! hands out a credential holding every power. Those actions
//! ([`AdminAction`]) each take a passkey assertion made for that one
//! request:
//!
//! 1. The console posts the action it is about to ask for to
//!    `POST /api/admin/step-up/options`, and [`AdminStepUp::start`] opens a
//!    ceremony bound to it.
//! 2. The browser answers with a passkey, and the console sends the action
//!    itself with the proof ([`PasskeyProof`]) in its body.
//! 3. The action's handler rebuilds the [`AdminAction`] from the request it
//!    is serving and calls [`AdminStepUp::confirm`] before it writes: a proof
//!    made for another action, or for the same one with another parameter,
//!    does not verify.
//!
//! The ceremonies are [`PasskeyService`]'s, the ones a step-up approval and a
//! passkey removal run: one proof is spent by one attempt, and a passkey
//! still on its 24-hour hold confirms nothing. Both calls read the admin's
//! account again, since a session outlives a suspension.
//!
//! A refusal is a `403` whose `details.reason` tells the console what to say:
//! [`REASON_REQUIRED`], [`REASON_NO_PASSKEY`], [`REASON_ON_HOLD`] (with
//! `approves_after`) or [`REASON_NOT_CONFIRMED`]. It is never a `401`, which
//! would sign the web app out. Neither a challenge nor a browser's response
//! is logged.

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_auth::passkeys::{
    PasskeyChallenge, PasskeyError, PasskeyService, RequestChallengeResponse,
};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_database::RepositoryRegistry;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tracing::{info, warn};
use uuid::Uuid;

/// `details.reason` when the request carried no proof and the admin holds a
/// passkey that can give one.
pub const REASON_REQUIRED: &str = "passkey_required";

/// `details.reason` when the admin holds no passkey at all.
pub const REASON_NO_PASSKEY: &str = "no_passkey";

/// `details.reason` when every passkey the admin holds is still on hold;
/// `details.approves_after` says when the first hold ends.
pub const REASON_ON_HOLD: &str = "passkey_on_hold";

/// `details.reason` when the proof did not verify for this action.
pub const REASON_NOT_CONFIRMED: &str = "passkey_not_confirmed";

/// What an admin action's binding starts with. Every kind of ceremony has a
/// prefix of its own, so a proof made for another kind never equals one.
const BINDING_PREFIX: &str = "admin:";

/// A console action that yields a super-admin credential, with every
/// parameter that decides what it yields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AdminAction {
    /// Mint a super-admin token
    CreateToken {
        /// Name of the service the token is for
        service_name: String,
        /// What the service is
        #[serde(default)]
        service_description: Option<String>,
        /// The permissions the request names
        #[serde(default)]
        permissions: Option<Vec<String>>,
        /// The lifetime the request names, in days
        #[serde(default)]
        expires_in_days: Option<u64>,
    },
    /// Replace a super-admin token with a new one
    RotateToken {
        /// The token replaced
        token_id: String,
        /// The lifetime the request names for the replacement, in days
        #[serde(default)]
        expires_in_days: Option<u64>,
    },
    /// Give an account the admin role
    PromoteUser {
        /// The account promoted
        user_id: Uuid,
    },
    /// Issue a password reset for an admin's account, which signs its holder
    /// in as that admin
    ResetAdminPassword {
        /// The admin whose password is reset
        user_id: Uuid,
    },
    /// Make an account that holds the admin role active again
    ReinstateAdmin {
        /// The admin approved
        user_id: Uuid,
    },
}

impl AdminAction {
    /// The action's name, as the log and the audit trail carry it.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::CreateToken { .. } => "create_token",
            Self::RotateToken { .. } => "rotate_token",
            Self::PromoteUser { .. } => "promote_user",
            Self::ResetAdminPassword { .. } => "reset_admin_password",
            Self::ReinstateAdmin { .. } => "reinstate_admin",
        }
    }

    /// The binding a ceremony confirming this action is started and finished
    /// under: a digest of the action and all its parameters, so the stored
    /// binding has one length and names nothing.
    fn binding(&self) -> AppResult<String> {
        let canonical = serde_json::to_vec(self)
            .map_err(|e| AppError::internal(format!("Admin action not serialized: {e}")))?;
        Ok(format!("{BINDING_PREFIX}{:x}", Sha256::digest(canonical)))
    }
}

/// An admin's passkey assertion, as an action's request carries it.
#[derive(Debug, Clone, Deserialize)]
pub struct PasskeyProof {
    /// The ceremony the options answered with
    pub ceremony_id: String,
    /// The browser's `PublicKeyCredential`, as JSON
    pub response: Value,
}

/// The body of an action whose parameters are all in its path.
#[derive(Debug, Default, Deserialize)]
pub struct ConfirmedRequest {
    /// The confirmation; read only when the action needs one
    #[serde(default)]
    pub passkey: Option<PasskeyProof>,
}

/// Starts and checks the passkey confirmations of admin actions.
#[derive(Debug, Clone)]
pub struct AdminStepUp {
    repos: Arc<RepositoryRegistry>,
    passkeys: Option<Arc<PasskeyService>>,
}

impl AdminStepUp {
    /// Confirmations over `passkeys`, this server's ceremonies. With `None`,
    /// where passkeys are off, every action is refused.
    #[must_use]
    pub const fn new(
        repos: Arc<RepositoryRegistry>,
        passkeys: Option<Arc<PasskeyService>>,
    ) -> Self {
        Self { repos, passkeys }
    }

    /// Open the ceremony that confirms `action` for the admin `admin_id`.
    ///
    /// # Errors
    /// Permission denied when the account is no longer an active admin, or
    /// holds no passkey past its hold; unavailable where passkeys are off;
    /// the store's error.
    pub async fn start(
        &self,
        admin_id: Uuid,
        action: &AdminAction,
        now: Timestamp,
    ) -> AppResult<PasskeyChallenge<RequestChallengeResponse>> {
        let passkeys = self.ready_for(admin_id, action).await?;
        passkeys
            .start_approval(admin_id, &action.binding()?, now)
            .await
            .map_err(|error| refusal(error, admin_id, action))
    }

    /// Check `proof` confirms `action`, as the request being served has it,
    /// for the admin `admin_id`. The proof is spent whatever the outcome.
    ///
    /// # Errors
    /// Permission denied when the account is no longer an active admin, when
    /// there is no proof, and when it does not verify for this action;
    /// unavailable where passkeys are off; the store's error.
    pub async fn confirm(
        &self,
        admin_id: Uuid,
        action: &AdminAction,
        proof: Option<&PasskeyProof>,
        now: Timestamp,
    ) -> AppResult<()> {
        let passkeys = self.ready_for(admin_id, action).await?;
        let Some(proof) = proof else {
            return Err(match passkeys.approval_ready(admin_id, now).await {
                Ok(()) => {
                    warn!(user_id = %admin_id, action = action.name(), "Admin action refused: no passkey confirmation");
                    with_reason(
                        AppError::new(
                            ErrorCode::PermissionDenied,
                            "Confirm this with your passkey",
                        ),
                        REASON_REQUIRED,
                    )
                }
                Err(error) => refusal(error, admin_id, action),
            });
        };
        passkeys
            .finish_approval(
                admin_id,
                &proof.ceremony_id,
                &action.binding()?,
                &proof.response.to_string(),
                now,
            )
            .await
            .map_err(|error| refusal(error, admin_id, action))?;
        info!(user_id = %admin_id, action = action.name(), "Admin action confirmed with a passkey");
        Ok(())
    }

    /// The ceremonies, once `admin_id` is read as an active admin.
    async fn ready_for(
        &self,
        admin_id: Uuid,
        action: &AdminAction,
    ) -> AppResult<&Arc<PasskeyService>> {
        // SECURITY: Global lookup — the admin's own account, in no tenant
        let admin = self.repos.users.get_global(admin_id).await?;
        if !admin.is_some_and(|account| account.is_active_admin()) {
            warn!(user_id = %admin_id, action = action.name(), "Admin action refused: not an active admin");
            return Err(AppError::new(
                ErrorCode::PermissionDenied,
                "Only an active admin can do this",
            ));
        }
        self.passkeys.as_ref().ok_or_else(|| {
            warn!(user_id = %admin_id, action = action.name(), "Admin action refused: passkeys are off on this server");
            AppError::resource_unavailable("Passkeys are not available on this server")
        })
    }
}

/// `error` with `reason` in its details, where the console reads it.
fn with_reason(mut error: AppError, reason: &str) -> AppError {
    error.details = Some(Box::new(json!({ "reason": reason })));
    error
}

/// What the admin is told when the ceremony refused with `error`.
fn refusal(error: PasskeyError, admin_id: Uuid, action: &AdminAction) -> AppError {
    // The reason names the check that failed, never the proof.
    warn!(user_id = %admin_id, action = action.name(), reason = %error, "Admin action not confirmed with a passkey");
    match error {
        PasskeyError::Store(e) => e,
        PasskeyError::NoPasskey => with_reason(
            AppError::new(
                ErrorCode::PermissionDenied,
                "This needs a passkey, and your account has none. Add one in Settings; it works here 24 hours later",
            ),
            REASON_NO_PASSKEY,
        ),
        PasskeyError::OnlyHeldPasskeys { approves_after } => {
            let approves_after = approves_after.to_rfc3339();
            let mut refused = AppError::new(
                ErrorCode::PermissionDenied,
                format!("Your new passkey can confirm this from {approves_after}"),
            );
            refused.details = Some(Box::new(json!({
                "reason": REASON_ON_HOLD,
                "approves_after": approves_after,
            })));
            refused
        }
        PasskeyError::CeremonyNotFound
        | PasskeyError::BindingMismatch
        | PasskeyError::InvalidName
        | PasskeyError::MalformedResponse
        | PasskeyError::Rejected
        | PasskeyError::PasskeyNotEligible => with_reason(
            AppError::new(
                ErrorCode::PermissionDenied,
                "Your passkey did not confirm this; try again",
            ),
            REASON_NOT_CONFIRMED,
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn token(name: &str, days: Option<u64>) -> AdminAction {
        AdminAction::CreateToken {
            service_name: name.to_owned(),
            service_description: None,
            permissions: None,
            expires_in_days: days,
        }
    }

    #[test]
    fn every_action_and_every_parameter_has_a_binding_of_its_own() {
        let account = Uuid::new_v4();
        let actions = [
            token("nightly", Some(30)),
            token("nightly", Some(31)),
            token("nightly", None),
            token("weekly", Some(30)),
            AdminAction::CreateToken {
                service_name: "nightly".to_owned(),
                service_description: Some("exports".to_owned()),
                permissions: None,
                expires_in_days: Some(30),
            },
            AdminAction::CreateToken {
                service_name: "nightly".to_owned(),
                service_description: None,
                permissions: Some(vec!["list_keys".to_owned()]),
                expires_in_days: Some(30),
            },
            AdminAction::RotateToken {
                token_id: "nightly".to_owned(),
                expires_in_days: Some(30),
            },
            AdminAction::RotateToken {
                token_id: "nightly".to_owned(),
                expires_in_days: None,
            },
            AdminAction::PromoteUser { user_id: account },
            AdminAction::PromoteUser {
                user_id: Uuid::new_v4(),
            },
            AdminAction::ResetAdminPassword { user_id: account },
            AdminAction::ReinstateAdmin { user_id: account },
        ];
        let bindings: HashSet<String> = actions.iter().map(|a| a.binding().unwrap()).collect();
        assert_eq!(
            bindings.len(),
            actions.len(),
            "two different actions share a binding"
        );
        for binding in &bindings {
            assert!(
                binding.starts_with(BINDING_PREFIX) && binding.len() == BINDING_PREFIX.len() + 64,
                "a binding is its prefix and a SHA-256 in hex: {binding}"
            );
        }
    }

    #[test]
    fn an_action_read_from_the_console_binds_as_the_one_the_handler_builds() {
        let posted: AdminAction = serde_json::from_value(json!({
            "action": "create_token",
            "service_name": "nightly",
            "expires_in_days": 30,
        }))
        .unwrap();
        assert_eq!(
            posted.binding().unwrap(),
            token("nightly", Some(30)).binding().unwrap(),
            "an absent field and an empty one are the same request"
        );
    }
}
