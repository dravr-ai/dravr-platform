// ABOUTME: "Continue with Apple" on the hosted OAuth login page — to Apple's sign-in and back, by form POST, to consent
// ABOUTME: Inert unless configured on an HTTPS issuer; the transaction cookie is SameSite=None so Apple's cross-site POST carries it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Server-side Sign in with Apple for the authorization server.
//!
//! `GET /oauth2/login/apple?<authorize params>` checks the pending
//! authorization request, begins a Sign in with Apple, seals the sign-in's
//! `state`, `nonce` and the request into a short-lived cookie bound to this
//! browser, and sends the athlete to Apple. Asking for the name and email
//! obliges `response_mode=form_post`, so Apple returns with a cross-site
//! `POST /oauth2/login/apple/callback`: a `SameSite=Lax` cookie is not sent
//! on it, so the transaction cookie is `SameSite=None; Secure`. The callback
//! is exempt from the API's CSRF header check for the same reason; what
//! authorizes it is that sealed, browser-bound transaction and its `state`,
//! which a forging page cannot hold.
//!
//! The callback exchanges the code over the back channel and verifies the ID
//! token that answer carries; an `id_token` in the form is never read. It
//! signs the athlete in by the account rules the web app follows — the Apple
//! account id first, then a proven email — recording Apple's refresh token,
//! sealed, so deleting the account revokes it at Apple. The athlete's name
//! arrives once, in the form's `user` field, and only names a new account.
//!
//! Apple names no `auth_time` and documents no way to ask for a fresh
//! sign-in, so a request that needs one (a step-up, an agent-write grant) is
//! refused before the athlete is sent to Apple.
//!
//! Unconfigured — no Services ID and key, or an issuer that is not HTTPS,
//! where Apple returns to no redirect and a `SameSite=None` cookie cannot be
//! set — both routes answer 404 and the login page shows no button.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, Form, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use pierre_auth::apple_oidc::{
    apple_callback_url, parse_user_field, AppleIdentity, AppleOidcClient, AppleTokens,
    APPLE_PROVIDER, APPLE_SIGN_IN_TTL,
};
use pierre_auth::oauth2_server::models::OAuth2Error;
use pierre_core::errors::AppResult;
use pierre_database::database::repositories::SecurityRepository;
use pierre_services::auth::{FederatedIdentity, ProviderSubject, SignupSource};
use tracing::{debug, warn};

use super::consent_text::ConsentText;
use super::federated_login::{
    append_cookie, no_store, Provider, SignInTransaction, TransactionCookie,
};
use super::step_up::asks_fresh_sign_in;
use super::{OAuth2Context, OAuth2Routes};
use crate::authorize_redirect::rejection_response;
use crate::oauth2_rate_limited::page_refusal;

/// The browser-bound cookie an Apple sign-in rides: `SameSite=None`, since
/// Apple returns with a cross-site form POST. Its own AAD, so a Google
/// transaction never opens as an Apple one.
const APPLE_TRANSACTION: TransactionCookie = TransactionCookie {
    base_name: "pierre_apple_sign_in",
    aad: "oauth2:apple-sign-in:v1",
    cross_site_post: true,
    provider: Provider::Apple,
};

/// The error Apple returns when the athlete cancels on its page.
const APPLE_CANCELLED: &str = "user_cancelled_authorize";

/// The refusal of a fresh-sign-in request on the Apple path: Apple confirms
/// no sign-in time, so the page names the way that works.
///
/// LIMITATION(registre#2047): `APPLE_SIGN_IN_NOT_FRESH` — Apple's ID token has no `auth_time` and Apple honours neither `max_age` nor `prompt=login`, so an Apple-only account cannot satisfy a fresh-sign-in requirement.
pub(super) const APPLE_SIGN_IN_NOT_FRESH: &str =
    "Approving this needs a sign-in within the last five minutes, which Apple cannot confirm. Sign in with your Dravr password instead, then try again.";

/// Sign in with Apple on the hosted login page, as the routes hold it.
#[derive(Clone)]
pub struct AppleSignIn {
    /// Shared so Apple's signing-key cache survives across sign-ins
    pub oidc: Arc<AppleOidcClient>,
    /// AES-256-GCM sealing of the browser-bound transaction cookie
    pub security: Arc<dyn SecurityRepository>,
}

impl fmt::Debug for AppleSignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppleSignIn")
            .field("oidc", &self.oidc)
            .finish_non_exhaustive()
    }
}

impl OAuth2Routes {
    /// Sign in with Apple when it can run here: configured, on an HTTPS issuer.
    pub(super) fn apple_sign_in(context: &OAuth2Context) -> Option<&AppleSignIn> {
        context
            .apple_sign_in
            .as_ref()
            .filter(|_| Self::cookies_secure(context))
    }

    /// `GET /oauth2/login/apple`: begin a Sign in with Apple for the pending
    /// authorization request the query carries.
    pub(super) async fn handle_apple_login_start(
        State(context): State<OAuth2Context>,
        ConnectInfo(addr): ConnectInfo<SocketAddr>,
        headers: HeaderMap,
        Query(params): Query<HashMap<String, String>>,
    ) -> Response {
        let text = ConsentText::for_browser(&context.strings, &headers);
        let render = |error: &OAuth2Error| Self::render_oauth_error_response(error, &text);
        if let Some(refused) = page_refusal(&context.rate_limiter, addr, &headers, render).await {
            return no_store(refused);
        }
        let Some(apple) = Self::apple_sign_in(&context) else {
            return no_store(Self::apple_unavailable(&text));
        };
        let (request, checked) = match Self::checked_sign_in_request(&context, params, &text).await
        {
            Ok(checked) => checked,
            Err(refusal) => return *refusal,
        };
        if asks_fresh_sign_in(&checked) {
            warn!(
                "Apple sign-in refused for a fresh-sign-in request: Apple confirms no sign-in time"
            );
            return no_store(Self::render_oauth_error_response(
                &OAuth2Error::access_denied(APPLE_SIGN_IN_NOT_FRESH),
                &text,
            ));
        }

        let redirect_uri = apple_callback_url(&context.config.issuer_url);
        let start = match apple.oidc.begin(&redirect_uri) {
            Ok(start) => start,
            Err(e) => return no_store(Self::federated_refusal(Provider::Apple, &e, &text)),
        };
        let transaction = SignInTransaction::new(
            start.state,
            start.nonce,
            None,
            APPLE_SIGN_IN_TTL.as_secs(),
            request,
        );
        Self::redirect_to_provider(
            &context,
            apple.security.as_ref(),
            APPLE_TRANSACTION,
            &transaction,
            APPLE_SIGN_IN_TTL.as_secs(),
            &start.authorization_url,
            &text,
        )
    }

    /// `POST /oauth2/login/apple/callback`: finish the Sign in with Apple
    /// this browser began, and return to the authorization request it carried.
    pub(super) async fn handle_apple_login_callback(
        State(context): State<OAuth2Context>,
        ConnectInfo(addr): ConnectInfo<SocketAddr>,
        headers: HeaderMap,
        Form(form): Form<HashMap<String, String>>,
    ) -> Response {
        let text = ConsentText::for_browser(&context.strings, &headers);
        let render = |error: &OAuth2Error| Self::render_oauth_error_response(error, &text);
        if let Some(refused) = page_refusal(&context.rate_limiter, addr, &headers, render).await {
            return no_store(refused);
        }
        let Some(apple) = Self::apple_sign_in(&context) else {
            return no_store(Self::apple_unavailable(&text));
        };
        let transaction = match Self::opened_transaction(
            &context,
            apple.security.as_ref(),
            APPLE_TRANSACTION,
            &headers,
            form.get("state").map(String::as_str),
            &text,
        ) {
            Ok(transaction) => transaction,
            Err(refusal) => return *refusal,
        };

        // The transaction is spent from here on, whatever the outcome.
        let mut response =
            Self::finish_apple_sign_in(&context, apple, &form, &transaction, &text, &headers).await;
        append_cookie(&mut response, &APPLE_TRANSACTION.clear(&context));
        no_store(response)
    }

    /// The callback's answer for a live transaction: back to the login page
    /// when the athlete cancelled at Apple, a refusal page, or the session
    /// cookie and the return to `/oauth2/authorize`.
    async fn finish_apple_sign_in(
        context: &OAuth2Context,
        apple: &AppleSignIn,
        form: &HashMap<String, String>,
        transaction: &SignInTransaction,
        text: &ConsentText<'_>,
        headers: &HeaderMap,
    ) -> Response {
        let request = &transaction.request;
        if let Some(error) = form.get("error") {
            return Self::provider_error_answer(
                Provider::Apple,
                error,
                APPLE_CANCELLED,
                request,
                text,
            );
        }
        let Some(code) = form.get("code").filter(|code| !code.is_empty()) else {
            return Self::render_oauth_error_response(
                &OAuth2Error::invalid_request("Apple returned no authorization code"),
                text,
            );
        };

        // The client may have been deleted while the athlete was at Apple,
        // and a request that turned into one needing a fresh sign-in is
        // refused as at the start.
        let checked = match Self::authorization_server(context)
            .check_authorize_request(request)
            .await
        {
            Ok(checked) => checked,
            Err(rejection) => {
                return rejection_response(&context.config.issuer_url, rejection, request, text);
            }
        };
        if asks_fresh_sign_in(&checked) {
            return Self::render_oauth_error_response(
                &OAuth2Error::access_denied(APPLE_SIGN_IN_NOT_FRESH),
                text,
            );
        }

        let redirect_uri = apple_callback_url(&context.config.issuer_url);
        let (identity, tokens) =
            match Self::verified_apple_identity(apple, code, &redirect_uri, transaction).await {
                Ok(proven) => proven,
                Err(e) => return Self::federated_refusal(Provider::Apple, &e, text),
            };
        debug!(
            private_email = identity.is_private_email,
            refresh_token_issued = tokens.refresh_token.is_some(),
            "Apple proved the account"
        );

        // The name Apple posts on a first sign-in names a new account only.
        let display_name = form.get("user").and_then(|user| parse_user_field(user));
        let federated = FederatedIdentity {
            firebase_uid: None,
            subject: Some(ProviderSubject {
                provider: APPLE_PROVIDER,
                subject: &identity.subject,
            }),
            revocable_token: tokens.refresh_token.as_ref(),
            email: identity.email.clone(),
            email_verified: true,
            display_name: display_name.as_deref(),
            provider: APPLE_PROVIDER,
            signup_source: SignupSource::Apple,
            locale: None,
        };
        Self::complete_sign_in(
            context,
            Provider::Apple,
            request,
            federated,
            None,
            headers,
            text,
        )
        .await
    }

    /// Exchange the code over the back channel and verify the ID token it
    /// yields against this sign-in's nonce.
    async fn verified_apple_identity(
        apple: &AppleSignIn,
        code: &str,
        redirect_uri: &str,
        transaction: &SignInTransaction,
    ) -> AppResult<(AppleIdentity, AppleTokens)> {
        let tokens = apple.oidc.exchange_code(code, redirect_uri).await?;
        let identity = apple
            .oidc
            .verify_id_token(&tokens.id_token, &transaction.nonce)
            .await?;
        Ok((identity, tokens))
    }

    /// The page both routes answer when Sign in with Apple cannot run here:
    /// not found, as if the routes were not there.
    fn apple_unavailable(text: &ConsentText<'_>) -> Response {
        let mut response = Self::render_oauth_error_response(
            &OAuth2Error::invalid_request("Apple sign-in is not available on this server"),
            text,
        );
        *response.status_mut() = StatusCode::NOT_FOUND;
        response
    }
}
