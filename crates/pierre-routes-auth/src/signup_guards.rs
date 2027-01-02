// ABOUTME: What the public register form sends, and the client address its guards are keyed on
// ABOUTME: Plus GET /api/auth/signup-config, which tells the form whether sign-up is open and which widget to render

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The register form's side of a stranger's sign-up (carnet#1063). The guards
//! it passes live in `pierre_services::signup_guards`, which every door that
//! opens an account shares.

use secrecy::SecretString;
use std::fmt;
use std::net::IpAddr;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use pierre_auth::dto::auth::{RegisterRequest, SignupAttribution};
use pierre_auth::oauth2_server::rate_limiting::OAuth2RateLimiter;
use pierre_core::models::LegalRequirement;
use pierre_middleware::PeerAddress;
use pierre_services::signup_policy::{admits_signup_codes, signup_refusal};
use serde::{Deserialize, Serialize};

use crate::AuthRoutesContext;

/// `POST /api/auth/register`'s body: the account, plus the token the form's
/// Turnstile widget minted. The token stays out of [`RegisterRequest`], which
/// the doors without a browser form (the link page, in-chat sign-up) share.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PublicRegisterRequest {
    /// The account to create
    #[serde(flatten)]
    pub account: RegisterRequest,
    /// The Turnstile token, required when the bot check is configured
    #[serde(default)]
    pub turnstile_token: Option<SecretString>,
    /// A signup code that approves the account (carnet#1128). Like the
    /// Turnstile token it stays out of [`RegisterRequest`], so the doors
    /// without a form field for it are unchanged.
    #[serde(default)]
    pub signup_code: Option<SecretString>,
    /// The code a `/groups/join/<code>` link carried (carnet#1648). It never
    /// refuses the sign-up: a live member invite is held against the new
    /// account, which joins the group once it is active.
    #[serde(default)]
    pub group_invite_code: Option<SecretString>,
    /// What the app needs to be signed straight in when the account comes
    /// out active (carnet#1147). Absent, the registration answers as it
    /// always has.
    #[serde(default)]
    pub sign_in: Option<RegistrationSignIn>,
    /// Campaign tags the visitor arrived with, for the `user.signed_up` event.
    #[serde(flatten)]
    pub attribution: SignupAttribution,
}

/// The authorization request an app attaches to its registration: the same
/// fields it would send `/oauth2/authorize`, so an account created active is
/// issued the code the hosted login would have issued, bound to the app's
/// PKCE challenge, and redeemed at `/oauth/token` the same way.
#[derive(Clone, Deserialize)]
pub(crate) struct RegistrationSignIn {
    /// The first-party app (`dravr-web`, `dravr-mobile`)
    pub client_id: String,
    /// The callback the code is bound to, as `/oauth/token` will be told
    pub redirect_uri: String,
    /// The S256 challenge of the verifier the app keeps
    pub code_challenge: String,
    /// The challenge method; only `S256` is accepted
    #[serde(default)]
    pub code_challenge_method: Option<String>,
    /// The app's opaque `state`
    #[serde(default)]
    pub state: Option<String>,
}

impl fmt::Debug for RegistrationSignIn {
    /// `state` is the app's anti-forgery value, so it prints redacted, as
    /// `AuthorizeRequest`'s does.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistrationSignIn")
            .field("client_id", &self.client_id)
            .field("redirect_uri", &self.redirect_uri)
            .field("code_challenge", &self.code_challenge)
            .field("code_challenge_method", &self.code_challenge_method)
            .field("state", &self.state.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// `GET /api/auth/signup-config`: what the register form needs before it is
/// shown.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SignupConfigResponse {
    /// Whether a sign-up would be admitted right now: the kill switch is open
    /// and neither ceiling is reached
    pub open: bool,
    /// Whether one carrying a signup code would be: the kill switch is open,
    /// whatever the ceilings say
    pub open_with_code: bool,
    /// The Turnstile site key the form renders its widget with; `None` when
    /// the bot check is not configured
    pub turnstile_site_key: Option<String>,
    /// The Terms and Privacy versions, links and minimum age the form's
    /// required box shows and sends back (carnet#1081): the form has no
    /// session to read them from.
    pub legal: LegalRequirement,
}

/// The client a request from `peer` carrying `headers` came from, through the
/// trusted proxies; `None` on a router served without `ConnectInfo`.
pub(crate) fn client_address(
    limiter: &OAuth2RateLimiter,
    peer: PeerAddress,
    headers: &HeaderMap,
) -> Option<IpAddr> {
    peer.0.map(|ip| limiter.client_address(ip, headers))
}

/// Tell the register form whether sign-up is open, which widget to render
/// and what its legal box shows.
///
/// `open` is the admin's bounds as a sign-up would meet them now
/// ([`signup_refusal`], the decision the sign-up itself takes), and
/// `open_with_code` as one carrying a signup code would
/// ([`admits_signup_codes`]).
pub(crate) async fn handle_signup_config(
    State(resources): State<AuthRoutesContext>,
) -> Json<SignupConfigResponse> {
    let open = signup_refusal(resources.data.database(), &resources.repos)
        .await
        .is_none();
    Json(SignupConfigResponse {
        open,
        open_with_code: admits_signup_codes(resources.data.database()).await,
        turnstile_site_key: resources
            .human_check
            .as_ref()
            .map(|check| check.site_key().to_owned()),
        legal: LegalRequirement::CURRENT,
    })
}
