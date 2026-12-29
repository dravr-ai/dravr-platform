// ABOUTME: Opens a connect link once: burns the connect token and hands the browser a connect session in a cookie
// ABOUTME: The hosted connect pages re-render from that cookie, so no URL the picker builds carries a token
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The hosted connect pages' session (carnet#1881).
//!
//! A connect link-token reaches the athlete in a URL: the picker link, or a
//! chat-sent OAuth start. Its first open burns it and exchanges it for a
//! connect session ([`mint_connect_session_token`]), which the browser keeps
//! in an `HttpOnly`, `SameSite=Lax` cookie and the page keeps in its body.
//! A page opened with the token redirects to the same page without it, so
//! the address bar and the history never hold a live bearer.
//!
//! Each session has a cookie of its own, named by its page id (the burned
//! link's `jti`, which the session keeps), and every page URL carries that id
//! as `?p=`: a page id is no credential, only which of the browser's cookies
//! the page reads. A cross-site page that opens its own link in the athlete's
//! browser adds a cookie beside the athlete's and replaces none, so it can
//! never put its session under a page the athlete opened (session fixation).
//!
//! - A refresh, the return from a provider's OAuth consent, and the Back
//!   links of the Intervals.icu and import pages re-open the picker from the
//!   cookie.
//! - The link opened again in the same browser resumes that browser's
//!   session; in any other browser it is refused as already opened.
//! - A page that takes a credential or starts a connect is shown only to the
//!   holder of the account the session names ([`admit_owner`]): whoever else a
//!   link reached is asked to sign in to that account (carnet#2197).
//! - Every state-changing call carries the session in its body or its
//!   `Authorization` header, never the cookie, so a cross-site page that
//!   rides the cookie can only render a page it cannot read.

use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use pierre_auth::security::cookies::{
    get_cookie_value, host_cookie_name, SameSitePolicy, SecureCookieConfig,
};
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_ERROR_INVALID_LINK, KEY_HOSTED_ERROR_LINK_ALREADY_OPENED,
    KEY_HOSTED_ERROR_LOAD_FAILED, KEY_HOSTED_ERROR_MALFORMED_LINK,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_middleware::provider_link_token::{
    mint_connect_session_token, verify_connect_session_token, verify_link_token,
    ProviderLinkTokenClaims, CONNECT_PROVIDER,
};
use pierre_services::user_status_gate::admission_refusal_key;
use secrecy::{ExposeSecret, SecretString};
use tracing::{debug, warn};
use uuid::Uuid;

use dravr_tronc::dates::Timestamp;

use crate::connect_hosted_templates::render_connect_error_page;
use crate::hosted_page::{locale_for_claims, PageStrings};
use crate::owner_proof::{cookies_secure, masked_email, page_for_owner};
use crate::short_link::preferred_locale;
use crate::AuthRoutesContext;

/// Prefix of a connect session cookie's name, which ends in the session's
/// page id, before the `__Host-` prefix an HTTPS deployment gives it.
const CONNECT_SESSION_COOKIE: &str = "dravr_connect";

/// A verified connect session: its claims, and the token the page carries.
#[derive(Debug)]
pub(crate) struct ConnectSession {
    /// The claims the connect link-token named, carried over unchanged.
    pub claims: ProviderLinkTokenClaims,
    /// The signed session token: a bearer, which `Debug` never prints.
    pub token: SecretString,
}

impl ConnectSession {
    /// The page this session belongs to: the id every page URL carries as
    /// `?p=`, to read this session's cookie by.
    pub(crate) fn page_id(&self) -> &str {
        &self.claims.jti
    }

    /// `path` with this session's page id as its query (`path?p=…`).
    pub(crate) fn page_url(&self, path: &str) -> String {
        format!("{path}?p={}", urlencoding::encode(self.page_id()))
    }
}

/// A connect link opened: the session it resumed or minted, and the cookie
/// that stores a minted one.
#[derive(Debug)]
pub(crate) struct OpenedLink {
    /// The session the page goes on with.
    pub session: ConnectSession,
    /// The `Set-Cookie` value for a session this open minted; `None` when
    /// it resumed this browser's own.
    pub set_cookie: Option<String>,
}

/// Why a connect link did not open: the catalogue key of the page shown
/// instead, and the link's claims when its signature verified, so that page
/// can read in the athlete's locale.
#[derive(Debug)]
pub(crate) struct RefusedLink {
    /// The catalogue key of the refusal page.
    pub message_key: &'static str,
    /// The verified claims, for a link refused after verification.
    pub claims: Option<Box<ProviderLinkTokenClaims>>,
}

/// Why a connect link stayed closed in this browser.
pub(crate) enum ClosedLink {
    /// Nobody opens it here, for this reason.
    Refused(RefusedLink),
    /// The sign-in its account's holder goes on from ([`admit_owner`]).
    AwaitsOwner(Box<Response>),
}

impl From<RefusedLink> for ClosedLink {
    fn from(refused: RefusedLink) -> Self {
        Self::Refused(refused)
    }
}

/// The name the connect session cookie of page `page_id` is set and read
/// under.
fn cookie_name(page_id: &str, secure: bool) -> String {
    host_cookie_name(&format!("{CONNECT_SESSION_COOKIE}_{page_id}"), secure)
}

/// The `Set-Cookie` value that stores `session` until it expires.
fn set_cookie(resources: &AuthRoutesContext, session: &ConnectSession) -> String {
    let secure = cookies_secure(resources);
    SecureCookieConfig {
        name: cookie_name(session.page_id(), secure),
        value: session.token.expose_secret().to_owned(),
        max_age_secs: (session.claims.exp - Timestamp::now().epoch_seconds()).max(0),
        http_only: true,
        secure,
        same_site: SameSitePolicy::Lax,
        path: "/".to_owned(),
    }
    .build()
}

/// Verify a connect session token a form body or a page carried.
///
/// # Errors
///
/// [`pierre_core::errors::AppError::auth_invalid`] when it is not a live
/// connect session token.
pub(crate) fn session_from_token(
    resources: &AuthRoutesContext,
    token: &str,
) -> AppResult<ConnectSession> {
    let claims = verify_connect_session_token(token, &resources.admin_jwt_secret)?;
    Ok(ConnectSession {
        claims,
        token: SecretString::from(token.to_owned()),
    })
}

/// This browser's connect session for page `page_id`, from that page's
/// cookie, when one is live and names that page.
pub(crate) fn session_from_cookie(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    page_id: &str,
) -> Option<ConnectSession> {
    // A page id is a uuid: anything else names no cookie this server set.
    Uuid::parse_str(page_id).ok()?;
    let token = get_cookie_value(headers, &cookie_name(page_id, cookies_secure(resources)))?;
    session_from_token(resources, &token)
        .inspect_err(|e| debug!(error = %e, "Connect session cookie is not a live session"))
        .ok()
        .filter(|session| session.page_id() == page_id)
}

/// Admit the athlete a hosted page's link or session names, `user_id`,
/// through the gate their chat is held to
/// ([`pierre_middleware::auth::McpAuthMiddleware::admit_link_token_holder`]):
/// its status, then the Terms (carnet#1081).
///
/// # Errors
/// The catalogue key of the page shown instead: the status or Terms refusal
/// in the words [`admission_refusal_key`] names, or an invalid link
/// for an account that is gone or cannot be read.
pub(crate) async fn admit_link_holder(
    resources: &AuthRoutesContext,
    user_id: Uuid,
) -> Result<(), &'static str> {
    resources
        .auth_middleware
        .admit_link_token_holder(user_id)
        .await
        .map(|_| ())
        .map_err(|e| {
            warn!(user_id = %user_id, error = %e, "Hosted page refused: the link's account is not admitted");
            admission_refusal_key(e.code).unwrap_or(KEY_HOSTED_ERROR_INVALID_LINK)
        })
}

/// [`admit_link_holder`] for the athlete `claims` names.
///
/// # Errors
/// As [`admit_link_holder`], and a malformed link when `claims` names no
/// account id.
pub(crate) async fn admit_claims_holder(
    resources: &AuthRoutesContext,
    claims: &ProviderLinkTokenClaims,
) -> Result<(), &'static str> {
    let user_id = Uuid::parse_str(&claims.sub).map_err(|_| KEY_HOSTED_ERROR_MALFORMED_LINK)?;
    admit_link_holder(resources, user_id).await
}

/// The path and query of `uri`, the page a browser asked this server for:
/// never the host the request named.
pub(crate) fn asked_for(uri: &Uri) -> String {
    uri.path_and_query()
        .map_or_else(|| uri.path().to_owned(), ToString::to_string)
}

/// Admit the browser asking for `path`, a hosted page that connects something
/// to `user_id`, once it is that account's: its masked address, which the page
/// names above anything it asks for.
///
/// # Errors
/// The page to answer with instead, boxed so the `Err` side stays small: the
/// sign-in to that account, which returns to `path`
/// ([`crate::owner_proof`]), or a link-error page in `strings`' locale when
/// the account cannot be read.
pub(crate) async fn admit_owner(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    path: String,
    strings: &PageStrings<'_>,
    user_id: Uuid,
) -> Result<String, Box<Response>> {
    let failed = |e: AppError| {
        warn!(user_id = %user_id, error = %e, "Hosted page refused: could not tell whose browser it is");
        Box::new(
            Html(render_connect_error_page(
                strings,
                KEY_HOSTED_ERROR_LOAD_FAILED,
            ))
            .into_response(),
        )
    };
    match page_for_owner(resources, headers, user_id, path).await {
        Ok(None) => masked_email(resources, user_id).await.map_err(failed),
        Ok(Some(sign_in)) => Err(Box::new(sign_in)),
        Err(e) => Err(failed(e)),
    }
}

/// Open the connect link `token` of the page at `path`: verify it, admit the
/// athlete it names ([`admit_link_holder`]) and this browser as theirs
/// ([`admit_owner`]), exchange it for a connect session, and burn it.
///
/// A link already burned resumes this browser's own session when the cookie
/// names the same athlete, tenant and channel; anywhere else it is refused.
/// A link whose athlete is refused is not spent: it opens once they may be
/// served. Neither is one that reached somebody else.
pub(crate) async fn open_connect_link(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    path: String,
    token: &str,
) -> Result<OpenedLink, ClosedLink> {
    let claims =
        verify_link_token(token, &resources.admin_jwt_secret, CONNECT_PROVIDER).map_err(|e| {
            warn!(error = %e, "Rejected a hosted connect link: invalid link-token");
            RefusedLink {
                message_key: KEY_HOSTED_ERROR_INVALID_LINK,
                claims: None,
            }
        })?;

    let refused = |message_key: &'static str| RefusedLink {
        message_key,
        claims: Some(Box::new(claims.clone())),
    };
    admit_claims_holder(resources, &claims)
        .await
        .map_err(refused)?;
    let user_id =
        Uuid::parse_str(&claims.sub).map_err(|_| refused(KEY_HOSTED_ERROR_MALFORMED_LINK))?;

    // Minted before the burn, so a link that cannot be exchanged is not
    // spent by the failed open.
    let minted = mint_connect_session_token(&claims, &resources.admin_jwt_secret).map_err(|e| {
        warn!(user_id = %claims.sub, error = %e, "Hosted connect link not exchangeable for a session");
        refused(KEY_HOSTED_ERROR_INVALID_LINK)
    })?;

    let strings = PageStrings::new(
        &resources.messaging_strings,
        locale_for_claims(resources, &claims)
            .await
            .unwrap_or_else(|| preferred_locale(headers).to_owned()),
    );
    admit_owner(resources, headers, path, &strings, user_id)
        .await
        .map_err(ClosedLink::AwaitsOwner)?;

    // SECURITY: burn the jti on the first open, so a copy of the link (a
    // forwarded message, a browser history) opens nothing (carnet#1881).
    if let Err(e) = resources.nonce_store.burn(&claims.jti).await {
        if let Some(session) = session_from_cookie(resources, headers, &claims.jti)
            .filter(|session| same_link_holder(&session.claims, &claims))
        {
            debug!(user_id = %claims.sub, "Hosted connect link opened again: resuming this browser's session");
            return Ok(OpenedLink {
                session,
                set_cookie: None,
            });
        }
        warn!(jti = %claims.jti, user_id = %claims.sub, channel = %claims.channel, error = %e, "Hosted connect link already opened elsewhere");
        return Err(refused(KEY_HOSTED_ERROR_LINK_ALREADY_OPENED).into());
    }

    let session = ConnectSession {
        claims,
        token: SecretString::from(minted),
    };
    let cookie = set_cookie(resources, &session);
    Ok(OpenedLink {
        session,
        set_cookie: Some(cookie),
    })
}

/// Whether a session and a link name the same athlete, tenant and channel.
fn same_link_holder(session: &ProviderLinkTokenClaims, link: &ProviderLinkTokenClaims) -> bool {
    session.sub == link.sub && session.tid == link.tid && session.channel == link.channel
}

/// `response` storing the session cookie `set_cookie`, when there is one.
pub(crate) fn with_session_cookie(mut response: Response, set_cookie: Option<String>) -> Response {
    if let Some(value) = set_cookie.and_then(|cookie| HeaderValue::from_str(&cookie).ok()) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// The redirect that takes a page opened with its link-token to `location`,
/// the same page without it, storing the session the open minted.
pub(crate) fn redirect_without_token(location: &str, opened: OpenedLink) -> Response {
    let response = (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, location.to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
    )
        .into_response();
    with_session_cookie(response, opened.set_cookie)
}
