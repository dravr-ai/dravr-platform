// ABOUTME: A Firebase ID token proven into the identity it signs in, before any account is read or written
// ABOUTME: And the sign-up guards every federated door holds a sign-in that opens an account to

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A Firebase sign-in in two steps: prove the token, then sign the person in
//! through [`AuthService::login_with_federated_identity`]. Between the two, the
//! route calls [`AuthService::admit_federated_sign_up`], as the hosted login
//! page does for Google and Apple: it runs the sign-up guards only for a
//! sign-in that opens an account, so an athlete who has one never meets them.

use std::net::IpAddr;

use pierre_auth::firebase::{FirebaseAuth, FirebaseClaims};
use pierre_auth::oauth2_server::rate_limiting::OAuth2RateLimiter;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::normalize_email;

use super::{AuthService, FederatedIdentity, SignupSource};
use crate::signup_guards::{meter_sign_up, pass_human_check};

/// A sign-in whose Firebase ID token was proven.
#[derive(Debug)]
pub struct FirebaseSignIn {
    claims: FirebaseClaims,
    /// The address the token carries, in its stored form: the account it
    /// names is found, or created, whatever casing the provider reports
    email: String,
}

impl FirebaseSignIn {
    /// Prove `id_token`.
    ///
    /// # Errors
    /// Returns an error when the token does not validate (one minted for a
    /// provider other than Google and Apple included) or carries no email.
    pub async fn prove(id_token: &str, firebase_auth: &FirebaseAuth) -> AppResult<Self> {
        let claims = firebase_auth.validate_token(id_token).await?;
        let email = claims
            .email
            .as_deref()
            .map(normalize_email)
            .ok_or_else(|| AppError::auth_invalid("Firebase token missing email claim"))?;
        Ok(Self { claims, email })
    }

    /// The identity the token proved, as the account rules read it.
    #[must_use]
    pub fn identity(&self) -> FederatedIdentity<'_> {
        FederatedIdentity {
            firebase_uid: Some(&self.claims.sub),
            subject: self.claims.provider_subject(),
            revocable_token: None,
            email: self.email.clone(),
            email_verified: self.claims.email_verified == Some(true),
            display_name: self.claims.name.as_deref(),
            provider: &self.claims.provider,
            signup_source: SignupSource::Firebase,
            locale: None,
        }
    }
}

impl AuthService {
    /// Hold a federated sign-in that opens an account to what the register
    /// form passes, in the same order (carnet#2224): the window of `client`'s
    /// address, the admin's bounds, then the bot check on `human_token`, the
    /// token the form's widget minted. A page with no widget passes none, so
    /// it opens no account where the check is configured. An identity that
    /// reaches an existing account meets none of them.
    ///
    /// # Errors
    ///
    /// The refusal of [`meter_sign_up`], [`Self::refuse_if_signup_paused`] or
    /// [`pass_human_check`], and the repository error when a read fails.
    pub async fn admit_federated_sign_up(
        &self,
        identity: &FederatedIdentity<'_>,
        limiter: &OAuth2RateLimiter,
        client: Option<IpAddr>,
        human_token: Option<&str>,
    ) -> AppResult<()> {
        if !self.opens_account(identity).await? {
            return Ok(());
        }
        meter_sign_up(limiter, client).await?;
        self.refuse_if_signup_paused().await?;
        pass_human_check(self.safeguards.human_check.as_deref(), human_token, client).await
    }

    /// The web app's create-account form, where a person a page without the
    /// bot check's widget cannot sign up is sent.
    #[must_use]
    pub fn create_account_url(&self) -> String {
        let web_app = self
            .config
            .frontend_url
            .as_deref()
            .unwrap_or(&self.config.base_url);
        format!("{}/register", web_app.trim_end_matches('/'))
    }

    /// Whether signing `identity` in opens an account: nothing is linked to
    /// it and no account holds its address.
    ///
    /// # Errors
    /// Returns the repository error when a read fails.
    async fn opens_account(&self, identity: &FederatedIdentity<'_>) -> AppResult<bool> {
        let (by_uid, by_subject) = self.linked_accounts(identity).await?;
        if by_uid.is_some() || by_subject.is_some() {
            return Ok(false);
        }
        let holder = self
            .data
            .repos()
            .users
            .get_by_email(&identity.email)
            .await?;
        Ok(holder.is_none())
    }
}
