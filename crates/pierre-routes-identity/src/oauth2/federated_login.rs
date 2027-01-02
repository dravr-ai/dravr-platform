// ABOUTME: What the hosted login page's Google and Apple sign-ins share: the sealed browser-bound transaction and the sign-in's end
// ABOUTME: One account path (the federated rules, the authorization session, the return to /oauth2/authorize) for both providers
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The hosted login page signs athletes in with Google and with Apple. Both
//! go the same way around the provider:
//!
//! - the start checks the pending authorization request
//!   ([`OAuth2Routes::checked_sign_in_request`]), seals the sign-in's secrets
//!   and the request into a short-lived cookie bound to this browser
//!   ([`TransactionCookie`]), and sends the athlete to the provider
//!   ([`OAuth2Routes::redirect_to_provider`]);
//! - the callback opens that cookie against the `state` the provider
//!   returned ([`OAuth2Routes::opened_transaction`]) — a callback carrying
//!   another sign-in's `state` is refused before the provider is called —
//!   and, once the identity is proven, signs the athlete in by the account
//!   rules the web app follows and returns to `/oauth2/authorize` for the
//!   sealed request, rebuilt here, never read from the callback
//!   ([`OAuth2Routes::complete_sign_in`]).
//!
//! What differs per provider is the cookie (Google returns with a top-level
//! GET, which a `SameSite=Lax` cookie rides; Apple with a cross-site form
//! POST, which only a `SameSite=None` one does), and the words of a refusal
//! ([`Provider`]).

use std::collections::HashMap;
use std::net::IpAddr;

use axum::{
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use dravr_tronc::dates::Timestamp;
use pierre_auth::oauth2_server::first_party::is_first_party;
use pierre_auth::oauth2_server::models::{AuthorizeRequest, OAuth2Error};
use pierre_auth::oidc_rp::is_error_code;
use pierre_auth::security::cookies::{
    get_cookie_value, host_cookie_name, SameSitePolicy, SecureCookieConfig,
};
use pierre_core::constant_time::secrets_equal;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_database::backends::shared::keyring::SealDomain;
use pierre_database::database::repositories::SecurityRepository;
use pierre_middleware::redaction::mask_email;
use pierre_services::auth::FederatedIdentity;
use pierre_services::signup_guards::is_human_check_refused;
use pierre_services::signup_policy::{self, SIGNUP_PAUSED};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use super::consent_text::ConsentText;
use super::{OAuth2Context, OAuth2Routes};
use crate::authorize_redirect::rejection_response;

/// Largest sealed transaction set as a cookie: browsers drop a cookie past
/// 4096 bytes, name and attributes included
const MAX_SEALED_TRANSACTION_BYTES: usize = 3800;

/// The refusal shown for any sign-in Google or the account rules turned
/// down; the reason stays in the log
pub(super) const GOOGLE_SIGN_IN_REFUSED: &str =
    "Google sign-in could not be completed for this account.";

/// The refusal shown for a Google callback this browser did not start, or
/// started too long ago
pub(super) const GOOGLE_TRANSACTION_REFUSED: &str =
    "This Google sign-in expired or was started in another browser. Start again from the app you are connecting.";

/// The refusal shown for any sign-in Apple or the account rules turned down
pub(super) const APPLE_SIGN_IN_REFUSED: &str =
    "Apple sign-in could not be completed for this account.";

/// The refusal shown for an Apple callback this browser did not start, or
/// started too long ago
pub(super) const APPLE_TRANSACTION_REFUSED: &str =
    "This Apple sign-in expired or was started in another browser. Start again from the app you are connecting.";

/// The identity provider a hosted sign-in goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Provider {
    /// "Continue with Google"
    Google,
    /// "Continue with Apple"
    Apple,
}

impl Provider {
    /// The provider's name, as log lines and refusals say it.
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Google => "Google",
            Self::Apple => "Apple",
        }
    }

    /// The refusal of a sign-in the provider or the account rules turned down.
    pub(super) const fn refused(self) -> &'static str {
        match self {
            Self::Google => GOOGLE_SIGN_IN_REFUSED,
            Self::Apple => APPLE_SIGN_IN_REFUSED,
        }
    }

    /// The refusal of a callback this browser did not start, or too long ago.
    pub(super) const fn transaction_refused(self) -> &'static str {
        match self {
            Self::Google => GOOGLE_TRANSACTION_REFUSED,
            Self::Apple => APPLE_TRANSACTION_REFUSED,
        }
    }
}

/// One sign-in between the start and the callback, sealed into the cookie.
#[derive(Serialize, Deserialize)]
pub(super) struct SignInTransaction {
    /// The `state` the provider must return
    pub(super) state: String,
    /// The `nonce` the ID token must carry
    pub(super) nonce: String,
    /// The PKCE verifier the code exchange proves; Google's sign-in has one,
    /// Apple's flow supports none
    #[serde(default)]
    pub(super) code_verifier: Option<String>,
    /// Unix seconds after which the transaction is refused
    pub(super) expires_at: i64,
    /// The authorization request the athlete returns to
    pub(super) request: AuthorizeRequest,
}

impl SignInTransaction {
    /// A transaction for `request`, live for `ttl_secs` from now.
    pub(super) fn new(
        state: String,
        nonce: String,
        code_verifier: Option<String>,
        ttl_secs: u64,
        request: AuthorizeRequest,
    ) -> Self {
        Self {
            state,
            nonce,
            code_verifier,
            expires_at: Timestamp::now()
                .epoch_seconds()
                .saturating_add(i64::try_from(ttl_secs).unwrap_or(i64::MAX)),
            request,
        }
    }
}

/// What the callback's transaction cookie turned out to hold.
pub(super) enum OpenedTransaction {
    /// A live transaction for this callback's `state`
    Live(Box<SignInTransaction>),
    /// A transaction this browser holds, past its lifetime
    Expired,
    /// None this server sealed, or another sign-in's
    Refused,
}

/// The browser-bound cookie one provider's sign-in transaction rides.
#[derive(Clone, Copy, Debug)]
pub(super) struct TransactionCookie {
    /// The cookie's name, before the `__Host-` prefix an HTTPS issuer gives it
    pub(super) base_name: &'static str,
    /// Additional authenticated data the transaction is sealed under, so no
    /// other sealed value of this server — another provider's transaction
    /// included — opens as one
    pub(super) aad: &'static str,
    /// Whether the provider returns with a cross-site POST, which only a
    /// `SameSite=None` cookie rides; `Lax` otherwise
    pub(super) cross_site_post: bool,
    /// The provider, for log lines and refusals
    pub(super) provider: Provider,
}

impl TransactionCookie {
    /// Seal `transaction` for the cookie.
    pub(super) fn seal(
        &self,
        security: &dyn SecurityRepository,
        transaction: &SignInTransaction,
    ) -> AppResult<String> {
        let json = serde_json::to_string(transaction).map_err(|e| {
            AppError::internal(format!("{} sign-in transaction: {e}", self.provider.name()))
        })?;
        security.encrypt_data_with_aad(SealDomain::SignInTransaction, &json, self.aad)
    }

    /// Open the transaction cookie `headers` carry, and judge it against the
    /// callback's `state`.
    fn open(
        &self,
        security: &dyn SecurityRepository,
        headers: &HeaderMap,
        secure: bool,
        state: Option<&str>,
    ) -> OpenedTransaction {
        let Some(sealed) = get_cookie_value(headers, &host_cookie_name(self.base_name, secure))
        else {
            return OpenedTransaction::Refused;
        };
        let Some(transaction) = security
            .decrypt_data_with_aad(SealDomain::SignInTransaction, &sealed, self.aad)
            .ok()
            .and_then(|json| serde_json::from_str::<SignInTransaction>(&json).ok())
        else {
            return OpenedTransaction::Refused;
        };
        if transaction.expires_at <= Timestamp::now().epoch_seconds() {
            return OpenedTransaction::Expired;
        }
        if !state.is_some_and(|s| secrets_equal(s.as_bytes(), transaction.state.as_bytes())) {
            return OpenedTransaction::Refused;
        }
        OpenedTransaction::Live(Box::new(transaction))
    }

    /// The cookie carrying `value` for `max_age_secs`; an empty value with no
    /// lifetime clears it.
    pub(super) fn build(
        &self,
        context: &OAuth2Context,
        value: String,
        max_age_secs: u64,
    ) -> String {
        let secure = OAuth2Routes::cookies_secure(context);
        let same_site = if self.cross_site_post && secure {
            SameSitePolicy::None
        } else {
            SameSitePolicy::Lax
        };
        SecureCookieConfig {
            name: host_cookie_name(self.base_name, secure),
            value,
            max_age_secs: i64::try_from(max_age_secs).unwrap_or(i64::MAX),
            http_only: true,
            secure,
            same_site,
            path: "/".to_owned(),
        }
        .build()
    }

    /// The cookie that clears this transaction.
    pub(super) fn clear(&self, context: &OAuth2Context) -> String {
        self.build(context, String::new(), 0)
    }
}

impl OAuth2Routes {
    /// Where the login page's button for `provider_path` (`google`, `apple`)
    /// starts that provider's sign-in for `request`, on the issuer's host.
    pub(super) fn sign_in_start_url(
        context: &OAuth2Context,
        provider_path: &str,
        request: &AuthorizeRequest,
    ) -> String {
        Self::authorize_params_url(
            &format!(
                "{}/oauth2/login/{provider_path}",
                context.config.issuer_url.trim_end_matches('/')
            ),
            request,
        )
    }

    /// The pending authorization request a sign-in start carries, checked:
    /// a pushed request (RFC 9126) is read from the store, and only a request
    /// this server would authorize is carried to the provider and back — an
    /// unknown client or unregistered `redirect_uri` is refused here, before
    /// the athlete signs in anywhere. The refusal page otherwise.
    pub(super) async fn checked_sign_in_request(
        context: &OAuth2Context,
        client: IpAddr,
        params: HashMap<String, String>,
        text: &ConsentText<'_>,
    ) -> Result<AuthorizeRequest, Box<Response>> {
        let request = match Self::resolve_authorize_params(context, params)
            .await
            .and_then(|resolved| Self::parse_authorize_request(&resolved.params))
        {
            Ok(request) => request,
            Err(error) => {
                return Err(Box::new(no_store(Self::render_oauth_error_response(
                    &error, text,
                ))))
            }
        };
        match Self::authorization_server(context)
            .for_client(Some(client))
            .check_authorize_request(&request)
            .await
        {
            Ok(_) => Ok(request),
            Err(rejection) => Err(Box::new(no_store(rejection_response(
                &context.config.issuer_url,
                rejection,
                &request,
                text,
            )))),
        }
    }

    /// Seal `transaction` into `cookie` and send the athlete to the
    /// provider's `authorization_url`.
    pub(super) fn redirect_to_provider(
        context: &OAuth2Context,
        security: &dyn SecurityRepository,
        cookie: TransactionCookie,
        transaction: &SignInTransaction,
        ttl_secs: u64,
        authorization_url: &str,
        text: &ConsentText<'_>,
    ) -> Response {
        let sealed = match cookie.seal(security, transaction) {
            Ok(sealed) => sealed,
            Err(e) => return no_store(Self::federated_refusal(cookie.provider, &e, text)),
        };
        if sealed.len() > MAX_SEALED_TRANSACTION_BYTES {
            warn!(
                sealed_bytes = sealed.len(),
                provider = cookie.provider.name(),
                "Sign-in refused: the authorization request is too large for its cookie"
            );
            return no_store(Self::render_oauth_error_response(
                &OAuth2Error::invalid_request("This sign-in request is too large"),
                text,
            ));
        }
        let mut response = StatusCode::SEE_OTHER.into_response();
        set_header(&mut response, header::LOCATION, authorization_url);
        append_cookie(&mut response, &cookie.build(context, sealed, ttl_secs));
        no_store(response)
    }

    /// The live transaction a callback carrying `state` belongs to, or the
    /// refusal page: an expired transaction is cleared; one this browser did
    /// not start is left alone, since it may be another tab's sign-in, still
    /// in flight.
    pub(super) fn opened_transaction(
        context: &OAuth2Context,
        security: &dyn SecurityRepository,
        cookie: TransactionCookie,
        headers: &HeaderMap,
        state: Option<&str>,
        text: &ConsentText<'_>,
    ) -> Result<Box<SignInTransaction>, Box<Response>> {
        let provider = cookie.provider;
        let refusal = || {
            Self::render_oauth_error_response(
                &OAuth2Error::invalid_request(provider.transaction_refused()),
                text,
            )
        };
        match cookie.open(security, headers, Self::cookies_secure(context), state) {
            OpenedTransaction::Live(transaction) => Ok(transaction),
            OpenedTransaction::Expired => {
                warn!(
                    provider = provider.name(),
                    "Sign-in refused: the transaction expired"
                );
                let mut response = refusal();
                append_cookie(&mut response, &cookie.clear(context));
                Err(Box::new(no_store(response)))
            }
            OpenedTransaction::Refused => {
                warn!(
                    provider = provider.name(),
                    "Sign-in refused: no transaction of this browser matches the callback"
                );
                Err(Box::new(no_store(refusal())))
            }
        }
    }

    /// The answer to the provider returning `error` instead of a code: back
    /// to the login page when the athlete cancelled there (`cancelled` is the
    /// provider's code for it), a refusal page otherwise.
    pub(super) fn provider_error_answer(
        provider: Provider,
        error: &str,
        cancelled: &str,
        request: &AuthorizeRequest,
        text: &ConsentText<'_>,
    ) -> Response {
        if error == cancelled {
            info!(
                provider = provider.name(),
                "Sign-in cancelled by the athlete; back to the login page"
            );
            let mut response = StatusCode::SEE_OTHER.into_response();
            set_header(
                &mut response,
                header::LOCATION,
                &Self::build_login_url_with_oauth_params(request),
            );
            return response;
        }
        let code = if is_error_code(error) {
            error
        } else {
            "unrecognized"
        };
        warn!(
            error = code,
            provider = provider.name(),
            "Sign-in refused by the provider"
        );
        Self::render_oauth_error_response(&OAuth2Error::access_denied(provider.refused()), text)
    }

    /// Sign the proven `identity` in by the account rules the web app
    /// follows, set the session cookie, and return to `/oauth2/authorize`
    /// for `request`; the refusal page otherwise.
    ///
    /// An account born in a third party's flow reads its consent next, so a
    /// browser that names its languages starts it in the one that consent
    /// would be in. Dravr's own apps set theirs, and a request naming none
    /// says nothing about its reader.
    ///
    /// A sign-in from `client` that opens an account passes the sign-up
    /// guards first, as the web app's does (carnet#2224). This page renders
    /// no bot check, so where one is configured a newcomer goes to the web
    /// app's create-account form, which does.
    pub(super) async fn complete_sign_in(
        context: &OAuth2Context,
        provider: Provider,
        client: IpAddr,
        request: &AuthorizeRequest,
        identity: FederatedIdentity<'_>,
        headers: &HeaderMap,
        text: &ConsentText<'_>,
    ) -> Response {
        let new_account_locale = (!is_first_party(&request.client_id)
            && headers.contains_key(header::ACCEPT_LANGUAGE))
        .then(|| text.lang());
        let identity = FederatedIdentity {
            locale: new_account_locale,
            ..identity
        };
        let email = identity.email.clone();
        if let Err(e) = context
            .accounts
            .admit_federated_sign_up(&identity, &context.rate_limiter, Some(client), None)
            .await
        {
            if is_human_check_refused(&e) {
                info!(
                    provider = provider.name(),
                    "Newcomer sent to the create-account form, which has the bot check"
                );
                let mut response = StatusCode::SEE_OTHER.into_response();
                set_header(
                    &mut response,
                    header::LOCATION,
                    &context.accounts.create_account_url(),
                );
                return response;
            }
            return Self::federated_refusal(provider, &e, text);
        }
        let session = match context
            .accounts
            .login_with_federated_identity(identity)
            .await
        {
            Ok(login) => Self::authorization_session(context, &login).await,
            Err(e) => Err(e),
        };
        let token = match session {
            Ok(token) => token,
            Err(e) => return Self::federated_refusal(provider, &e, text),
        };

        info!(
            "User {} signed in with {} for OAuth, redirecting to authorization",
            mask_email(&email),
            provider.name()
        );
        let mut response = StatusCode::SEE_OTHER.into_response();
        set_header(
            &mut response,
            header::LOCATION,
            &Self::authorize_params_url("/oauth2/authorize", request),
        );
        append_cookie(&mut response, &Self::session_cookie(context, &token));
        response
    }

    /// The page for a sign-in that failed: a server fault is logged at
    /// ERROR and shown as such; a first sign-in the admin's sign-up bounds
    /// refused (kill switch closed, 24-hour ceiling reached) is told sign-up
    /// is paused, since nothing about the account is wrong; one past its
    /// address's sign-up window is told to wait; anything else is
    /// a refusal of this account, logged at WARN. No page carries the reason.
    pub(super) fn federated_refusal(
        provider: Provider,
        error: &AppError,
        text: &ConsentText<'_>,
    ) -> Response {
        let shown = if signup_policy::is_signup_paused(error)
            || error.code == ErrorCode::RateLimitExceeded
        {
            Self::sign_up_held(provider, error)
        } else if error.is_server_fault() {
            Self::sign_in_fault(provider, error)
        } else {
            warn!("{} sign-in refused: {error}", provider.name());
            OAuth2Error::access_denied(provider.refused())
        };
        Self::render_oauth_error_response(&shown, text)
    }

    /// What a newcomer reads when no account opens now: sign-up is paused,
    /// or their address opened too many and has a wait.
    fn sign_up_held(provider: Provider, error: &AppError) -> OAuth2Error {
        let name = provider.name();
        if signup_policy::is_signup_paused(error) {
            warn!("{name} sign-up refused: the admin's sign-up bounds admit no new account");
            return OAuth2Error::too_many_requests(SIGNUP_PAUSED);
        }
        warn!("{name} sign-up refused: too many from one address");
        let mut refusal = OAuth2Error::too_many_requests(&error.message);
        refusal.retry_after = error
            .retry_after_secs()
            .and_then(|secs| u32::try_from(secs).ok());
        refusal
    }

    /// What a person reads when a server fault stopped their sign-in.
    fn sign_in_fault(provider: Provider, error: &AppError) -> OAuth2Error {
        let name = provider.name();
        error!("{name} sign-in could not complete: {error}");
        if matches!(
            error.code,
            ErrorCode::ExternalServiceError | ErrorCode::ExternalServiceUnavailable
        ) {
            OAuth2Error::temporarily_unavailable(&format!(
                "{name} sign-in is unavailable right now"
            ))
        } else {
            OAuth2Error::server_error(&format!("{name} sign-in could not be completed"))
        }
    }
}

/// Set `name` to `value` on `response`; a value no header can carry is left out.
pub(super) fn set_header(response: &mut Response, name: header::HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
}

/// Add one more `Set-Cookie` to `response`.
pub(super) fn append_cookie(response: &mut Response, cookie: &str) {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

/// Keep `response` out of every cache: it carries a sign-in's cookie or
/// its outcome.
pub(super) fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
