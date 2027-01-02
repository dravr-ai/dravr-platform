// ABOUTME: Signs an athlete straight in after a self-registration that left the account active (carnet#1147)
// ABOUTME: Mints the first-party authorization code the app redeems at /oauth/token, and the register response carrying it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Sign-in at registration.
//!
//! An athlete whose account is created active has just chosen the password,
//! so sending them to the hosted login page to type it again is a step with
//! nothing behind it. The app attaches the authorization request it would
//! have sent `/oauth2/authorize` ([`RegistrationSignIn`]); the registration
//! mints the code that request would have earned, through the same
//! authorization server and its checks (first-party redirect allowlist,
//! mandatory S256 PKCE, state), and the app redeems it at `/oauth/token` with
//! its verifier. No session is set here: the route is CSRF-exempt, and the
//! code is worthless without the verifier the app never sent.
//!
//! A refused sign-in never fails the registration — the account exists — so
//! the response just carries no code and the app falls back to its sign-in
//! screen.

use std::fmt;

use pierre_auth::dto::auth::{RegisterResponse, RegistrationActivation};
use pierre_auth::oauth2_server::first_party::is_first_party;
use pierre_auth::oauth2_server::models::AuthorizeRequest;
use pierre_core::models::UserStatus;
use pierre_core::redaction::redact_url;
use serde::Serialize;
use tracing::warn;
use uuid::Uuid;

use crate::signup_guards::RegistrationSignIn;
use crate::token_grant::authorization_server;
use crate::AuthRoutesContext;

/// `POST /api/auth/register`'s answer.
///
/// One that waits on something ([`Self::waiting`]) is the same whether the
/// registration opened an account or the address already had one, so it names
/// no account. One created active names it, and carries the code the app
/// redeems to be signed in when one was minted.
#[derive(Serialize)]
pub(crate) struct PublicRegisterResponse {
    /// The account, present only when it is active
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// The address registered, as the account signs in with it
    pub email: String,
    /// `active`, or `pending` while the registration waits on something
    pub user_status: UserStatus,
    /// Display name, if the form supplied one
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// What the registration waits on, for a client to word in its own language
    pub activation: RegistrationActivation,
    /// The same in an English sentence
    pub message: &'static str,
    /// The single-use authorization code, present only when the account is
    /// active and the app's sign-in request was accepted
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_in_code: Option<String>,
}

impl PublicRegisterResponse {
    /// The answer to a registration that created an active account.
    pub(crate) fn active(registration: &RegisterResponse, sign_in_code: Option<String>) -> Self {
        Self {
            user_id: Some(registration.user_id.clone()),
            email: registration.email.clone(),
            user_status: registration.user_status,
            display_name: registration.display_name.clone(),
            activation: registration.activation,
            message: registration.activation.message(),
            sign_in_code,
        }
    }

    /// The answer to a registration for `email` that waits on `activation`.
    pub(crate) const fn waiting(
        email: String,
        display_name: Option<String>,
        activation: RegistrationActivation,
    ) -> Self {
        Self {
            user_id: None,
            email,
            user_status: UserStatus::Pending,
            display_name,
            activation,
            message: activation.message(),
            sign_in_code: None,
        }
    }
}

/// The code is a credential until it is redeemed, so a `{:?}` of the
/// response prints that one was minted, never the code itself.
impl fmt::Debug for PublicRegisterResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PublicRegisterResponse")
            .field("user_id", &self.user_id)
            .field("user_status", &self.user_status)
            .field("activation", &self.activation)
            .field(
                "sign_in_code",
                &self.sign_in_code.as_ref().map(|_| "[REDACTED]"),
            )
            .finish_non_exhaustive()
    }
}

/// The code that signs the registered athlete in, when the registration
/// earned one: the account came out active (as the registration decided it,
/// never re-read), the app asked, the account's acceptance of the Terms and
/// the Privacy Policy is stored, and the app is one of Dravr's own.
pub(crate) async fn registration_sign_in_code(
    resources: &AuthRoutesContext,
    registration: &RegisterResponse,
    sign_in: Option<&RegistrationSignIn>,
) -> Option<String> {
    if registration.activation != RegistrationActivation::Active {
        return None;
    }
    let sign_in = sign_in?;
    if !is_first_party(&sign_in.client_id) {
        warn!(
            client_id = %sign_in.client_id,
            "Registration sign-in refused: not a first-party client"
        );
        return None;
    }
    let Ok(user_id) = Uuid::parse_str(&registration.user_id) else {
        warn!("Registration sign-in skipped: the registered user id is not a UUID");
        return None;
    };
    if !legal_accepted(resources, user_id).await {
        return None;
    }
    mint_code(resources, user_id, sign_in).await
}

/// Whether `user_id`'s acceptance of the Terms and the Privacy Policy is
/// stored. One the form never sent, or one whose write failed, leaves them
/// unaccepted: no code, so the app signs in through the hosted login, whose
/// accept page asks before a code is issued (carnet#1081). Read from the
/// store, never from the request, so only what was recorded counts.
async fn legal_accepted(resources: &AuthRoutesContext, user_id: Uuid) -> bool {
    match resources
        .data
        .repos()
        .legal_acceptances
        .outstanding_legal(user_id)
        .await
    {
        Ok(None) => true,
        Ok(Some(_)) => {
            warn!(%user_id, "Registration sign-in skipped: no stored legal acceptance");
            false
        }
        Err(e) => {
            warn!(%user_id, error = %e, "Registration sign-in skipped: the legal acceptance could not be read");
            false
        }
    }
}

/// Mint the code through the authorization server the code will be redeemed
/// against, so its every check applies.
async fn mint_code(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    sign_in: &RegistrationSignIn,
) -> Option<String> {
    let request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: sign_in.client_id.clone(),
        redirect_uri: sign_in.redirect_uri.clone(),
        scope: None,
        state: sign_in.state.clone(),
        code_challenge: Some(sign_in.code_challenge.clone()),
        code_challenge_method: sign_in.code_challenge_method.clone(),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };
    match authorization_server(resources)
        .authorize(request, Some(user_id), None)
        .await
    {
        Ok(authorized) => Some(authorized.code),
        Err(refusal) => {
            warn!(
                client_id = %sign_in.client_id,
                redirect_uri = %redact_url(&sign_in.redirect_uri),
                error = %refusal.error,
                "Registration sign-in refused; the account stays registered"
            );
            None
        }
    }
}
