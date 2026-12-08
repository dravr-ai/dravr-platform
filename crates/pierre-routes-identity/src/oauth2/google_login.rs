// ABOUTME: "Continue with Google" on the hosted OAuth login page — straight to Google's account chooser and back to consent
// ABOUTME: The pending authorization and the sign-in's secrets ride a sealed, browser-bound cookie; the return is rebuilt from it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Server-side Google sign-in for the authorization server.
//!
//! `GET /oauth2/login/google?<authorize params>` checks the pending
//! authorization request, begins a Google `OpenID` Connect sign-in, seals the
//! sign-in's `state`, `nonce`, PKCE verifier and the request into a short-lived
//! cookie bound to this browser, and sends the athlete to Google's account
//! chooser. `GET /oauth2/login/google/callback` opens that cookie, checks the
//! `state` Google returned against it, exchanges the code, verifies the ID
//! token, signs the athlete in by the account rules the web app follows, sets
//! the session cookie and returns to `/oauth2/authorize` for the sealed
//! request — rebuilt here, never read from the callback's query, so the return
//! cannot be redirected elsewhere.
//!
//! The cookie is what makes a callback belong to the browser that started it
//! (login CSRF): a callback carrying another sign-in's `state` is refused
//! before Google is called. It is `SameSite=Lax`, since Google's redirect back
//! is a cross-site top-level navigation that `Strict` would not send it on.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, Query, State},
    http::HeaderMap,
    response::Response,
};
use dravr_tronc::dates::Timestamp;
use pierre_auth::google_oidc::{
    google_callback_url, GoogleIdentity, GoogleOidcClient, GOOGLE_PROVIDER, GOOGLE_SIGN_IN_TTL,
};
use pierre_auth::oauth2_server::models::OAuth2Error;
use pierre_core::errors::{AppError, AppResult};
use pierre_database::database::repositories::SecurityRepository;
use pierre_services::auth::{FederatedIdentity, ProviderSubject, SignupSource};
use tracing::warn;

use super::consent_text::ConsentText;
use super::federated_login::{
    append_cookie, no_store, Provider, SignInTransaction, TransactionCookie,
};
use super::step_up::{asks_fresh_sign_in, within_step_up_window};
use super::{OAuth2Context, OAuth2Routes};
use crate::authorize_redirect::rejection_response;
use crate::oauth2_rate_limited::page_refusal;

/// The browser-bound cookie a Google sign-in rides. `SameSite=Lax`: Google
/// returns with a top-level GET, which `Strict` would not send it on. The
/// AAD is the one cookies already in flight were sealed under.
const GOOGLE_TRANSACTION: TransactionCookie = TransactionCookie {
    base_name: "pierre_google_sign_in",
    aad: "oauth2:google-sign-in:v1",
    cross_site_post: false,
    provider: Provider::Google,
};

/// The refusal of a fresh-sign-in request Google gave no proof for.
///
/// A step-up or an agent-write grant came back from Google naming no
/// `auth_time`, or one older than
/// [`STEP_UP_MAX_AGE_SECS`](pierre_core::models::STEP_UP_MAX_AGE_SECS). Google does not
/// support re-authentication requests, so the page names the ways that work.
pub(super) const GOOGLE_SIGN_IN_NOT_FRESH: &str =
    "Approving this needs a sign-in within the last five minutes, and Google did not confirm one. Sign in with your Dravr password instead, or sign out of Google and back in, then try again.";

/// Google sign-in on the hosted login page, as the routes hold it.
#[derive(Clone)]
pub struct GoogleSignIn {
    /// Shared so Google's signing-key cache survives across sign-ins
    pub oidc: Arc<GoogleOidcClient>,
    /// AES-256-GCM sealing of the browser-bound transaction cookie
    pub security: Arc<dyn SecurityRepository>,
}

impl fmt::Debug for GoogleSignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleSignIn")
            .field("oidc", &self.oidc)
            .finish_non_exhaustive()
    }
}

impl OAuth2Routes {
    /// `GET /oauth2/login/google`: begin a Google sign-in for the pending
    /// authorization request the query carries.
    pub(super) async fn handle_google_login_start(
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
        let Some(google) = context.google_sign_in.as_ref() else {
            return no_store(Self::google_unavailable(&text));
        };
        let (request, checked) = match Self::checked_sign_in_request(&context, params, &text).await
        {
            Ok(checked) => checked,
            Err(refusal) => return *refusal,
        };

        // A request that needs a fresh sign-in asks Google when the athlete
        // last authenticated; the callback refuses it without that proof.
        let redirect_uri = google_callback_url(&context.config.issuer_url);
        let begun = if asks_fresh_sign_in(&checked) {
            google.oidc.begin_with_auth_time(&redirect_uri)
        } else {
            google.oidc.begin(&redirect_uri)
        };
        let start = match begun {
            Ok(start) => start,
            Err(e) => return no_store(Self::federated_refusal(Provider::Google, &e, &text)),
        };
        let transaction = SignInTransaction::new(
            start.state,
            start.nonce,
            Some(start.code_verifier),
            GOOGLE_SIGN_IN_TTL.as_secs(),
            request,
        );
        Self::redirect_to_provider(
            &context,
            google.security.as_ref(),
            GOOGLE_TRANSACTION,
            &transaction,
            GOOGLE_SIGN_IN_TTL.as_secs(),
            &start.authorization_url,
            &text,
        )
    }

    /// `GET /oauth2/login/google/callback`: finish the Google sign-in this
    /// browser began, and return to the authorization request it carried.
    pub(super) async fn handle_google_login_callback(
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
        let Some(google) = context.google_sign_in.as_ref() else {
            return no_store(Self::google_unavailable(&text));
        };
        let transaction = match Self::opened_transaction(
            &context,
            google.security.as_ref(),
            GOOGLE_TRANSACTION,
            &headers,
            params.get("state").map(String::as_str),
            &text,
        ) {
            Ok(transaction) => transaction,
            Err(refusal) => return *refusal,
        };

        // The transaction is spent from here on, whatever the outcome.
        let mut response =
            Self::finish_google_sign_in(&context, google, &params, &transaction, &text, &headers)
                .await;
        append_cookie(&mut response, &GOOGLE_TRANSACTION.clear(&context));
        no_store(response)
    }

    /// The callback's answer for a live transaction: back to the login page
    /// when the athlete cancelled at Google, a refusal page, or the session
    /// cookie and the return to `/oauth2/authorize`.
    async fn finish_google_sign_in(
        context: &OAuth2Context,
        google: &GoogleSignIn,
        params: &HashMap<String, String>,
        transaction: &SignInTransaction,
        text: &ConsentText<'_>,
        headers: &HeaderMap,
    ) -> Response {
        let request = &transaction.request;
        if let Some(error) = params.get("error") {
            return Self::provider_error_answer(
                Provider::Google,
                error,
                "access_denied",
                request,
                text,
            );
        }
        let Some(code) = params.get("code").filter(|code| !code.is_empty()) else {
            return Self::render_oauth_error_response(
                &OAuth2Error::invalid_request("Google returned no authorization code"),
                text,
            );
        };

        // The client may have been deleted while the athlete was at Google.
        let checked = match Self::authorization_server(context)
            .check_authorize_request(request)
            .await
        {
            Ok(checked) => checked,
            Err(rejection) => {
                return rejection_response(&context.config.issuer_url, rejection, request, text);
            }
        };

        let redirect_uri = google_callback_url(&context.config.issuer_url);
        let identity =
            match Self::verified_google_identity(google, code, &redirect_uri, transaction).await {
                Ok(identity) => identity,
                Err(e) => return Self::federated_refusal(Provider::Google, &e, text),
            };

        // The session records when Google says the athlete authenticated,
        // never this callback's time: an account signed in to Google weeks
        // ago is not a fresh sign-in. A request that needs one is refused
        // here, before any account is touched, without Google's proof.
        let now = Timestamp::now().epoch_seconds();
        let auth_time = identity.authenticated_at(now);
        if asks_fresh_sign_in(&checked)
            && !auth_time.is_some_and(|at| within_step_up_window(at, now))
        {
            warn!(
                auth_time_named = auth_time.is_some(),
                "Google sign-in refused for a fresh-sign-in request: Google confirmed no sign-in in the step-up window"
            );
            return Self::render_oauth_error_response(
                &OAuth2Error::access_denied(GOOGLE_SIGN_IN_NOT_FRESH),
                text,
            );
        }

        let federated = FederatedIdentity {
            firebase_uid: None,
            subject: Some(ProviderSubject {
                provider: GOOGLE_PROVIDER,
                subject: &identity.subject,
            }),
            revocable_token: None,
            email: identity.email.clone(),
            email_verified: true,
            display_name: identity.name.as_deref(),
            provider: GOOGLE_PROVIDER,
            signup_source: SignupSource::Google,
            locale: None,
        };
        Self::complete_sign_in(
            context,
            Provider::Google,
            request,
            federated,
            auth_time,
            headers,
            text,
        )
        .await
    }

    /// Exchange the code over the back channel, proving the transaction's
    /// PKCE verifier, and verify the ID token it yields against this
    /// sign-in's nonce. A transaction with no verifier is not a Google one
    /// and is never exchanged without PKCE.
    async fn verified_google_identity(
        google: &GoogleSignIn,
        code: &str,
        redirect_uri: &str,
        transaction: &SignInTransaction,
    ) -> AppResult<GoogleIdentity> {
        let code_verifier = transaction.code_verifier.as_deref().ok_or_else(|| {
            AppError::auth_invalid("The Google sign-in transaction carries no PKCE verifier")
        })?;
        let id_token = google
            .oidc
            .exchange_code(code, code_verifier, redirect_uri)
            .await?;
        google
            .oidc
            .verify_id_token(&id_token, &transaction.nonce)
            .await
    }

    /// The page both routes answer when Google sign-in is not configured.
    fn google_unavailable(text: &ConsentText<'_>) -> Response {
        Self::render_oauth_error_response(
            &OAuth2Error::invalid_request("Google sign-in is not available on this server"),
            text,
        )
    }
}
