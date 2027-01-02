// ABOUTME: Which rule lets an account in without an admin deciding, and whether it waits for a proven address first
// ABOUTME: AUTO_APPROVE_USERS admits at once; an allowed address, an allowed domain and open sign-up admit once the address is proven
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The approval rules every door reads, at creation, at sign-in and when an
//! address is confirmed.
//!
//! An allow names an address and a domain rule names a company, so each means
//! the person who holds the inbox: the account they admit stays Pending until
//! the address is proven (the confirmation link, a chat code, a Google or
//! Apple sign-in that verified it). `AUTO_APPROVE_USERS` admits everyone by
//! definition and asks for no proof; it is the local development and test
//! posture.
//!
//! While the sign-up switch is closed only an admin's own allow still
//! admits: every other rule waits with the accounts it would let in
//! ([`crate::signup_policy`]).

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{PreApprovedEmail, UserStatus};
use tracing::{debug, warn};
use uuid::Uuid;

use super::AuthService;
use crate::admin_settings::get_auto_approval_settings;
use crate::import_tombstones::email_held;
use crate::signup_policy::{admits_waiting_accounts, resolve_signup_policy};

/// A new account's status, when it was approved and by whom.
pub(super) type Standing = (UserStatus, Option<Timestamp>, Option<Uuid>);

/// What the rules say to an address. `approved_by` is the admin who allowed
/// it, when one did and their account still exists; a rule that is policy
/// rather than a person leaves it `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Admission {
    /// Active at once, whoever holds the address
    AtOnce {
        /// The admin who allowed the address
        approved_by: Option<Uuid>,
    },
    /// Active once the address is proven
    OnceProven {
        /// The admin who allowed the address
        approved_by: Option<Uuid>,
    },
    /// No rule admits it: an admin decides
    Review,
}

impl Admission {
    /// Whether proving the address is all the account waits on.
    pub(super) const fn waits_for_proof(self) -> bool {
        matches!(self, Self::OnceProven { .. })
    }

    /// Whether this admits an account now, its address `proven` or not.
    pub(super) const fn admits(self, proven: bool) -> bool {
        match self {
            Self::AtOnce { .. } => true,
            Self::OnceProven { .. } => proven,
            Self::Review => false,
        }
    }

    /// The admin an account this admits is approved by, when one allowed it.
    pub(super) const fn approved_by(self) -> Option<Uuid> {
        match self {
            Self::AtOnce { approved_by } | Self::OnceProven { approved_by } => approved_by,
            Self::Review => None,
        }
    }

    /// The standing a new account starts with, its address `proven` or not.
    pub(super) fn standing(self, proven: bool) -> Standing {
        if self.admits(proven) {
            (
                UserStatus::Active,
                Some(Timestamp::now()),
                self.approved_by(),
            )
        } else {
            (UserStatus::Pending, None, None)
        }
    }
}

impl AuthService {
    /// What the rules say to `email`. An address a deleted account's
    /// tombstone holds is admitted by none: it waits for an admin or an
    /// explicit clear.
    ///
    /// # Errors
    /// Returns an error if the stored auto-approval setting cannot be read.
    pub(super) async fn admission_for(&self, email: &str) -> AppResult<Admission> {
        if email_held(self.data.repos(), email).await {
            return Ok(Admission::Review);
        }
        self.admission_by_rule(email).await
    }

    /// [`Self::admission_for`], a tombstone left out: what a sign-up form may
    /// be told, which says nothing about an account that used to exist.
    ///
    /// # Errors
    /// Returns an error if the stored auto-approval setting cannot be read.
    pub(super) async fn admission_by_rule(&self, email: &str) -> AppResult<Admission> {
        let database = self.data.database();
        let open = admits_waiting_accounts(database).await;
        let allow = self.pre_approval_for(email).await;
        let approved_by = self
            .existing_admin(allow.as_ref().and_then(|entry| entry.allowed_by))
            .await;
        // Read whatever the switch says: an unreadable setting refuses the
        // registration rather than guessing what it waits on.
        if self.is_auto_approval_enabled().await? && open {
            return Ok(Admission::AtOnce { approved_by });
        }
        if allow.is_some() {
            return Ok(Admission::OnceProven { approved_by });
        }
        let admitted = open
            && (self.domain_is_allowed(email)
                || resolve_signup_policy(database, self.safeguards.human_check.is_some())
                    .await
                    .activate_on_verified_email);
        Ok(if admitted {
            Admission::OnceProven { approved_by: None }
        } else {
            Admission::Review
        })
    }

    /// Whether global auto-approval is on (ignores the domain allow-list).
    ///
    /// [`get_auto_approval_settings`] owns the env > database > default
    /// precedence; a failed read of the stored row is the caller's error, so
    /// no account is created under a posture nobody chose.
    async fn is_auto_approval_enabled(&self) -> AppResult<bool> {
        let settings =
            get_auto_approval_settings(self.data.database(), &self.config.app_behavior).await?;
        Ok(settings.enabled)
    }

    /// Whether `email`'s domain is on the `AUTO_APPROVE_DOMAINS` allow-list.
    fn domain_is_allowed(&self, email: &str) -> bool {
        let Some((_, domain)) = email.rsplit_once('@') else {
            return false;
        };
        let domain = domain.to_lowercase();
        let allowed = self
            .config
            .app_behavior
            .auto_approve_domains
            .contains(&domain);
        if allowed {
            debug!(email_domain = %domain, "Domain on the sign-up allow-list");
        }
        allowed
    }

    /// Fetch the standing per-email pre-approval for `email`, if any.
    ///
    /// Lookup failures degrade to `None` with a warning: a broken allow-list
    /// read must leave registration in the safe posture (pending queue),
    /// never fail it.
    async fn pre_approval_for(&self, email: &str) -> Option<PreApprovedEmail> {
        match self.data.repos().pre_approved_emails.get(email).await {
            Ok(entry) => entry,
            Err(e) => {
                warn!("Pre-approved email lookup failed, treating as not allowed: {e}");
                None
            }
        }
    }

    /// `admin`, while that admin's account still exists.
    ///
    /// An allow and an invitation both outlive the account of the admin
    /// who recorded them (neither carries a foreign key onto `users`), but
    /// `users.approved_by` references `users(id)` on Postgres: attributing a
    /// new or promoted account to a deleted admin would fail the very
    /// approval the allow or invitation grants. A lookup failure degrades the
    /// same way, to an unattributed approval, never to a refused account.
    pub(super) async fn existing_admin(&self, admin: Option<Uuid>) -> Option<Uuid> {
        let id = admin?;
        match self.data.repos().users.get_global(id).await {
            Ok(user) => user.map(|_| id),
            Err(e) => {
                warn!(admin = %id, "Approving admin lookup failed, approval left unattributed: {e}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_open_rule_admits_an_unproven_address() {
        let admin = Some(Uuid::new_v4());
        let allowed = Admission::OnceProven { approved_by: admin };
        assert!(
            Admission::AtOnce { approved_by: admin }.admits(false),
            "auto-approval asks for no proof"
        );
        assert!(!allowed.admits(false), "an allow waits for the proof");
        assert!(allowed.admits(true), "a proven address is let in");
        assert_eq!(
            allowed.approved_by(),
            admin,
            "and under the admin who allowed it"
        );
        assert!(
            !Admission::Review.admits(true),
            "a proof alone admits nobody"
        );
    }

    #[test]
    fn an_account_not_admitted_yet_starts_pending_and_unattributed() {
        let admin = Some(Uuid::new_v4());
        assert_eq!(
            Admission::OnceProven { approved_by: admin }.standing(false),
            (UserStatus::Pending, None, None),
            "nothing says who will approve it before it is approved"
        );
        let (status, approved_at, approved_by) =
            Admission::OnceProven { approved_by: admin }.standing(true);
        assert_eq!(status, UserStatus::Active, "a proven address starts active");
        assert!(approved_at.is_some(), "and records when");
        assert_eq!(approved_by, admin, "and by whom");
    }
}
