// ABOUTME: Lets a connect go on only in a browser whose holder has signed in to the Dravr account that started it
// ABOUTME: A browser that has not signs in on the hosted login page first, and the connect resumes where it stopped
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Whose browser goes on with a connect (carnet#2197).
//!
//! A connect names the Dravr account that started it, and the provider's
//! answer names the account that approved it. Nothing in either says the same
//! person did both. A browser therefore goes on with a connect only when it
//! shows it belongs to that Dravr account, one of two ways:
//!
//! - its web session is signed in as the account;
//! - its holder signed in to the account on Dravr's hosted login page, from
//!   the page this module shows. The iPhone app's sign-in sheet, a link opened
//!   from a chat and an MCP client's browser arrive with no session, and go on
//!   this way.
//!
//! The sign-in is the web app's own (`dravr-web`, authorization code and
//! PKCE), returning to [`OWNER_CALLBACK_PATH`] instead of the app. It gives the
//! browser no web session, only a sealed cookie that proves the account for
//! [`PROOF_TTL_SECS`], or until its password changes.
//!
//! - `prompt=login` makes the login page ask, whatever session the browser
//!   holds on it.
//! - The sign-in's `state` and verifier live only in a sealed cookie of the
//!   browser that opened the page, so a sign-in begun elsewhere proves
//!   nothing here.
//! - Where the browser resumes is sealed in the same cookie, never read from
//!   the request.
//!
//! Showing the page spends nothing: a held callback's state stays live and
//! its code is not sent to the provider. The page has to name the account, so
//! it does by a masked address.

use std::collections::HashMap;
use std::fmt;

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use dravr_tronc::dates::Timestamp;
use pierre_auth::oauth2_client::PkceParams;
use pierre_auth::oauth2_server::first_party::{OWNER_CALLBACK_PATH, WEB_CLIENT_ID};
use pierre_auth::security::cookies::{
    auth_cookie_name, get_cookie_value, host_cookie_name, SameSitePolicy, SecureCookieConfig,
};
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_CONNECT_OWNER_BODY, KEY_HOSTED_CONNECT_OWNER_CANCEL,
    KEY_HOSTED_CONNECT_OWNER_LAPSED_BODY, KEY_HOSTED_CONNECT_OWNER_LAPSED_TITLE,
    KEY_HOSTED_CONNECT_OWNER_OTHER_ACCOUNT, KEY_HOSTED_CONNECT_OWNER_PASSWORD_HINT,
    KEY_HOSTED_CONNECT_OWNER_SET_PASSWORD, KEY_HOSTED_CONNECT_OWNER_SIGN_IN,
    KEY_HOSTED_CONNECT_OWNER_TITLE,
};
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_core::constant_time::secrets_equal;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::html::{escape_html_attribute, oauth_error_page, with_hosted_page_css};
use pierre_core::models::{OAuthClientState, User};
use pierre_database::backends::shared::keyring::SealDomain;
use pierre_middleware::redaction::mask_email_for_display;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::short_link::preferred_locale;
use crate::token_grant::authorization_server;
use crate::AuthRoutesContext;

/// The page that asks for the sign-in, embedded at compile time.
const SIGN_IN_TEMPLATE: &str = include_str!("../templates/owner_sign_in.html");

/// The button that gives a held callback up, posted to where it would resume.
const CANCEL_FORM: &str = r#"<form method="post" action="{{ACTION}}">
            <button type="submit" class="btn btn-tertiary btn-block">{{T_CANCEL}}</button>
        </form>"#;

/// The web app's page that emails a link to choose a password.
const SET_PASSWORD_PATH: &str = "/forgot-password";

/// How long a sign-in may take, setting a password included.
const SIGN_IN_TTL_SECS: i64 = 60 * 60;

/// How long a sign-in proves the account: the connect it was made for, and a
/// retry when the provider's answer lapsed meanwhile.
const PROOF_TTL_SECS: i64 = 60 * 60;

/// The largest sealed value set as a cookie. The nginx in front of this server
/// reads a response's whole header into one buffer, 4096 bytes by default, and
/// answers 502 when it does not fit: this leaves about 1000 bytes for the
/// cookie's name and attributes and every other header.
const MAX_SEALED_BYTES: usize = 3000;

/// The `error` a declined connect finishes its callback with, as a provider
/// names a declined consent.
const DECLINED: &str = "access_denied";

/// One kind of sealed cookie: only this server writes it, and reads it back.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SealedCookie {
    /// Its name, before the `__Host-` prefix HTTPS gives it.
    base_name: &'static str,
    /// What it is sealed under, so no other sealed value opens as one.
    aad: &'static str,
}

/// The sign-in under way in this browser.
const SIGN_IN_COOKIE: SealedCookie = SealedCookie::new("dravr_owner_signin", "owner_proof.sign_in");

/// The account this browser's holder has signed in to.
const PROOF_COOKIE: SealedCookie = SealedCookie::new("dravr_owner", "owner_proof.proof");

impl SealedCookie {
    /// The cookie set as `base_name`, sealed under `aad`.
    pub(crate) const fn new(base_name: &'static str, aad: &'static str) -> Self {
        Self { base_name, aad }
    }

    /// The name the cookie is set and read under on this deployment.
    fn name(self, resources: &AuthRoutesContext) -> String {
        host_cookie_name(self.base_name, cookies_secure(resources))
    }

    /// The `Set-Cookie` value holding `value` for `max_age_secs`.
    fn header(self, resources: &AuthRoutesContext, value: String, max_age_secs: i64) -> String {
        SecureCookieConfig {
            name: self.name(resources),
            value,
            max_age_secs,
            http_only: true,
            secure: cookies_secure(resources),
            // A provider and the login page both return with a top-level GET.
            same_site: SameSitePolicy::Lax,
            path: "/".to_owned(),
        }
        .build()
    }

    /// The `Set-Cookie` value holding `content` sealed, for `max_age_secs`.
    ///
    /// # Errors
    ///
    /// Returns an error when `content` cannot be sealed, or seals to more than
    /// [`MAX_SEALED_BYTES`].
    pub(crate) fn seal(
        self,
        resources: &AuthRoutesContext,
        content: &impl Serialize,
        max_age_secs: i64,
    ) -> AppResult<String> {
        let json = serde_json::to_string(content)
            .map_err(|e| AppError::internal(format!("{} cookie: {e}", self.base_name)))?;
        let sealed = resources.repos.security.encrypt_data_with_aad(
            SealDomain::SignInTransaction,
            &json,
            self.aad,
        )?;
        if sealed.len() > MAX_SEALED_BYTES {
            return Err(AppError::invalid_input(format!(
                "The {} cookie would be {} bytes, more than a response header has room for",
                self.base_name,
                sealed.len()
            )));
        }
        Ok(self.header(resources, sealed, max_age_secs))
    }

    /// What the browser holds as this cookie, `None` unless this server
    /// sealed it.
    pub(crate) fn open<T: DeserializeOwned>(
        self,
        resources: &AuthRoutesContext,
        headers: &HeaderMap,
    ) -> Option<T> {
        let sealed = get_cookie_value(headers, &self.name(resources))?;
        let json = resources
            .repos
            .security
            .decrypt_data_with_aad(SealDomain::SignInTransaction, &sealed, self.aad)
            .ok()?;
        serde_json::from_str(&json).ok()
    }

    /// The `Set-Cookie` value that forgets this cookie.
    fn clear(self, resources: &AuthRoutesContext) -> String {
        self.header(resources, String::new(), 0)
    }
}

/// Whether this deployment serves HTTPS, so its cookies take `Secure` and the
/// `__Host-` prefix.
pub(crate) fn cookies_secure(resources: &AuthRoutesContext) -> bool {
    resources.config.base_url.starts_with("https://")
}

/// The sealed content of [`PROOF_COOKIE`].
#[derive(Serialize, Deserialize)]
struct Proof {
    /// The account signed in to.
    user_id: Uuid,
    /// [`password_fingerprint`] of the account when it was signed in to: a
    /// password changed or reset since ends the proof.
    password_fingerprint: String,
    /// Unix seconds after which it proves nothing.
    expires_at: i64,
}

/// The sealed content of [`SIGN_IN_COOKIE`]. No `Debug`: it holds secrets.
#[derive(Serialize, Deserialize)]
struct SignIn {
    /// The `state` the login page must return.
    state: String,
    /// The PKCE verifier its code is redeemed with.
    code_verifier: String,
    /// The account the connect belongs to.
    owner: Uuid,
    /// Unix seconds after which the sign-in is over.
    expires_at: i64,
    /// Where the browser goes on.
    resume: Resume,
}

/// Where a browser goes on once it is proven.
#[derive(Clone, Serialize, Deserialize)]
enum Resume {
    /// A page of this server, by its path and query.
    Page(String),
    /// A provider callback, kept out of every URL and page.
    Callback(HeldCallback),
}

impl Resume {
    /// The path the browser is sent to.
    fn path(&self) -> &str {
        match self {
            Self::Page(path) => path,
            Self::Callback(held) => &held.resume_path,
        }
    }
}

/// A callback whose code has not been exchanged.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldCallback {
    /// The provider or chat app the state was stored under.
    pub provider: String,
    /// The callback's `state`.
    pub state: String,
    /// The callback's authorization code.
    pub code: String,
    /// The permissions granted, when the callback names them.
    pub scope: Option<String>,
    /// The path that finishes it (`GET`) or gives it up (`POST`).
    pub resume_path: String,
}

impl fmt::Debug for HeldCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeldCallback")
            .field("provider", &self.provider)
            .field("state", &"[REDACTED]")
            .field("code", &"[REDACTED]")
            .field("scope", &self.scope)
            .field("resume_path", &self.resume_path)
            .finish()
    }
}

impl HeldCallback {
    /// The query the provider sent, to finish the callback with.
    #[must_use]
    pub fn into_params(self) -> HashMap<String, String> {
        let scope = self.scope.map(|scope| ("scope".to_owned(), scope));
        [
            ("state".to_owned(), self.state),
            ("code".to_owned(), self.code),
        ]
        .into_iter()
        .chain(scope)
        .collect()
    }

    /// The query of a declined authorization, to give the callback up with.
    #[must_use]
    pub fn into_declined_params(self) -> HashMap<String, String> {
        HashMap::from([
            ("state".to_owned(), self.state),
            ("error".to_owned(), DECLINED.to_owned()),
        ])
    }
}

/// The page to answer a provider's callback with instead of finishing it, or
/// `None` when this browser may finish it ([`hold_unless_owner`]).
///
/// A state that is unknown, spent or expired is `None`: redeeming it refuses
/// it, in the caller's own words.
///
/// # Errors
///
/// Returns an error when the state cannot be read, and as
/// [`hold_unless_owner`] does. The caller stores nothing on any of them.
pub async fn hold_for_owner(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    held: HeldCallback,
) -> AppResult<Option<Response>> {
    match live_state(resources, &held)
        .await?
        .and_then(|row| row.user_id)
    {
        Some(owner) => hold_unless_owner(resources, headers, owner, held).await,
        None => Ok(None),
    }
}

/// The connect `held` answers, while it can still be finished.
async fn live_state(
    resources: &AuthRoutesContext,
    held: &HeldCallback,
) -> AppResult<Option<OAuthClientState>> {
    resources
        .repos
        .oauth_client_state
        .find_live_oauth_client_state(&held.state, &held.provider, Timestamp::now())
        .await
}

/// The page to answer the callback `held` with, which `owner` started, or
/// `None` when this browser is `owner`'s and may finish it.
///
/// # Errors
///
/// Returns an error when an account or the session cannot be checked, when the
/// session is an admin's support session, and when the page cannot be made.
/// The caller stores nothing on any of them.
pub async fn hold_unless_owner(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    owner: Uuid,
    held: HeldCallback,
) -> AppResult<Option<Response>> {
    if has_proved(resources, headers, owner).await? {
        return Ok(None);
    }
    let reader = signed_in_account(resources, headers).await?;
    if reader == Some(owner) {
        return Ok(None);
    }
    info!(
        provider = %held.provider,
        signed_in_elsewhere = reader.is_some(),
        "Holding a connect until its account signs in"
    );
    sign_in_page(resources, headers, owner, reader, Resume::Callback(held))
        .await
        .map(Some)
}

/// The page to answer with instead of a page that connects something to
/// `owner`, or `None` when this browser is `owner`'s. Once signed in, the
/// browser goes on at `path`, a path and query of this server.
///
/// A session of another account is not a refusal here: the link says whose
/// page it is, and the reader may hold both accounts.
///
/// # Errors
///
/// Returns an error as [`is_owners_browser`] does, and when the page cannot be
/// made. The caller shows no page on either.
#[cfg(feature = "provider-sciotte")]
pub(crate) async fn page_for_owner(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    owner: Uuid,
    path: String,
) -> AppResult<Option<Response>> {
    if is_owners_browser(resources, headers, owner).await? {
        return Ok(None);
    }
    sign_in_page(resources, headers, owner, None, Resume::Page(path))
        .await
        .map(Some)
}

/// Whether this browser is `owner`'s: its holder signed in to the account
/// here, or its web session is the account's own. An admin's support session
/// is not.
///
/// # Errors
///
/// Returns an error when the account or the session cannot be checked: the
/// answer is unknown then, not no.
#[cfg(feature = "provider-sciotte")]
pub(crate) async fn is_owners_browser(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    owner: Uuid,
) -> AppResult<bool> {
    if has_proved(resources, headers, owner).await? {
        return Ok(true);
    }
    match signed_in_account(resources, headers).await {
        Ok(reader) => Ok(reader == Some(owner)),
        Err(e) if leaves_unknown(&e) => Err(e),
        Err(_) => Ok(false),
    }
}

/// The callback this browser holds for `resume_path`, still to be finished or
/// given up; `None` when it holds none or held it too long.
#[must_use]
pub fn held_callback(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    resume_path: &str,
) -> Option<HeldCallback> {
    let sign_in: SignIn = SIGN_IN_COOKIE.open(resources, headers)?;
    match sign_in.resume {
        Resume::Callback(held)
            if held.resume_path == resume_path && is_live(sign_in.expires_at) =>
        {
            Some(held)
        }
        Resume::Callback(_) | Resume::Page(_) => None,
    }
}

/// [`held_callback`], when its connect can still be finished.
///
/// A sign-in may outlast the connect it was asked for, whose state lives
/// minutes. The provider's code lapses about as fast, so the connect starts
/// again rather than being given longer.
///
/// # Errors
///
/// Returns an error when the state cannot be read.
pub async fn resumable_callback(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    resume_path: &str,
) -> AppResult<Option<HeldCallback>> {
    let Some(held) = held_callback(resources, headers, resume_path) else {
        return Ok(None);
    };
    let live = live_state(resources, &held).await?.is_some();
    Ok(live.then_some(held))
}

/// `response`, forgetting the callback this browser held for `resume_path`
/// unless `response` holds it again.
///
/// One held for another path stays: it belongs to a connect begun since, which
/// `response` does not answer.
#[must_use]
pub fn release_callback(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    resume_path: &str,
    mut response: Response,
) -> Response {
    if held_callback(resources, headers, resume_path).is_none() {
        return response;
    }
    let holds_again = format!("{}=", SIGN_IN_COOKIE.name(resources));
    let held = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .any(|cookie| cookie.as_bytes().starts_with(holds_again.as_bytes()));
    if !held {
        append_cookie(response.headers_mut(), &SIGN_IN_COOKIE.clear(resources));
    }
    response
}

/// Forget the account this browser proved, when it signs out of Dravr.
pub(crate) fn clear_proof(resources: &AuthRoutesContext, headers: &mut HeaderMap) {
    append_cookie(headers, &PROOF_COOKIE.clear(resources));
}

/// The page for a browser whose sign-in or connect is over, or was never begun
/// in it: it says to start the connect again.
///
/// # Errors
///
/// Returns an error when the catalogue lacks the page's words.
pub fn lapsed_page(resources: &AuthRoutesContext, headers: &HeaderMap) -> AppResult<Response> {
    let text = PageText::of(resources, headers);
    let html = oauth_error_page(
        text.locale,
        &text.render(KEY_HOSTED_CONNECT_OWNER_LAPSED_TITLE, &[])?,
        &text.render(KEY_HOSTED_CONNECT_OWNER_LAPSED_BODY, &[])?,
    );
    Ok(uncached(StatusCode::BAD_REQUEST, html))
}

/// `GET /api/oauth/owner/callback`: the login page returned with a code.
///
/// The browser goes on when the account it signed in to is the connect's. A
/// sign-in to another account proves nothing and spends nothing.
///
/// # Errors
///
/// Returns an error when an account cannot be read or a page cannot be made.
pub(crate) async fn handle_owner_callback(
    State(resources): State<AuthRoutesContext>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let under_way = SIGN_IN_COOKIE
        .open::<SignIn>(&resources, &headers)
        .filter(|sign_in| is_live(sign_in.expires_at))
        .filter(|sign_in| {
            params
                .get("state")
                .is_some_and(|state| secrets_equal(state.as_bytes(), sign_in.state.as_bytes()))
        });
    let (Some(sign_in), Some(code)) = (under_way, params.get("code")) else {
        warn!("Refused a sign-in this browser did not begin, or that lapsed");
        return lapsed_page(&resources, &headers);
    };
    let redeemed = match authorization_server(&resources)
        .redeem_first_party_code(
            WEB_CLIENT_ID,
            code,
            &return_uri(&resources),
            Some(&sign_in.code_verifier),
        )
        .await
    {
        Ok(redeemed) => redeemed,
        Err(e) => {
            warn!(error = %e.error, "Refused a sign-in whose code did not redeem");
            return lapsed_page(&resources, &headers);
        }
    };
    if redeemed.user_id != sign_in.owner {
        warn!("Refused a connect to an account other than the one signed in to");
        return sign_in_page(
            &resources,
            &headers,
            sign_in.owner,
            Some(redeemed.user_id),
            sign_in.resume,
        )
        .await;
    }

    prove(&resources, &sign_in).await
}

/// Send the browser on where `sign_in` resumes, holding the proof that its
/// holder signed in to the owner.
async fn prove(resources: &AuthRoutesContext, sign_in: &SignIn) -> Result<Response, AppError> {
    let user = account(resources, sign_in.owner).await?;
    let proof = Proof {
        user_id: sign_in.owner,
        password_fingerprint: password_fingerprint(&user),
        expires_at: expiry(PROOF_TTL_SECS),
    };
    let location = HeaderValue::from_str(sign_in.resume.path())
        .map_err(|e| AppError::internal(format!("The path to resume at: {e}")))?;
    let mut response = StatusCode::SEE_OTHER.into_response();
    let answer = response.headers_mut();
    answer.insert(header::LOCATION, location);
    answer.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    append_cookie(
        answer,
        &PROOF_COOKIE.seal(resources, &proof, PROOF_TTL_SECS)?,
    );
    // A held callback is read from the cookie at the next step.
    if matches!(sign_in.resume, Resume::Page(_)) {
        append_cookie(answer, &SIGN_IN_COOKIE.clear(resources));
    }
    Ok(response)
}

/// `user_id`'s email as a page may show it to whoever is reading.
///
/// # Errors
///
/// Returns an error when the account cannot be read.
pub(crate) async fn masked_email(
    resources: &AuthRoutesContext,
    user_id: Uuid,
) -> AppResult<String> {
    let user = account(resources, user_id).await?;
    Ok(mask_email_for_display(&user.email))
}

/// The account `user_id` names.
async fn account(resources: &AuthRoutesContext, user_id: Uuid) -> AppResult<User> {
    // SECURITY: Global lookup — the id is this server's own, off a sealed
    // state or cookie or a signed link, and only the account's masked address
    // leaves this module.
    resources
        .repos
        .users
        .get_global(user_id)
        .await?
        .ok_or_else(|| AppError::not_found("account"))
}

/// What tells the password `user` has now from every one before or after it.
fn password_fingerprint(user: &User) -> String {
    hex::encode(Sha256::digest(user.password_hash.as_bytes()))
}

/// Whether this browser's holder signed in to `owner` on
/// [`handle_owner_callback`], with the password the account still has.
async fn has_proved(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    owner: Uuid,
) -> AppResult<bool> {
    let proof = PROOF_COOKIE
        .open::<Proof>(resources, headers)
        .filter(|proof| proof.user_id == owner && is_live(proof.expires_at));
    let Some(proof) = proof else {
        return Ok(false);
    };
    let user = account(resources, owner).await?;
    Ok(proof.password_fingerprint == password_fingerprint(&user))
}

/// The account the browser's web session is signed in as, `None` when it
/// carries none that authenticates.
///
/// # Errors
///
/// Returns an error for an admin's support session or an API key, and when the
/// session could not be checked ([`leaves_unknown`]).
async fn signed_in_account(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
) -> AppResult<Option<Uuid>> {
    if get_cookie_value(headers, &auth_cookie_name()).is_none() {
        return Ok(None);
    }
    match resources
        .auth_middleware
        .authenticate_request_with_headers(headers)
        .await
    {
        Ok(auth) => {
            // The grant outlives an admin's support session (carnet#1634), and
            // an API key is no browser its holder signed in to.
            auth.require_own_session_for(
                resources.repos.admin_audit.as_ref(),
                "finish a provider's OAuth connection",
            )
            .await?;
            Ok(Some(auth.user_id))
        }
        Err(e) if leaves_unknown(&e) => Err(e),
        Err(e) => {
            debug!(error = %e, "The browser's session does not authenticate");
            Ok(None)
        }
    }
}

/// Whether `error` says nothing about whose session it was: the account is
/// over its request budget, or this server failed. Reading either as nobody
/// signed in would ask the account's own holder to sign in again.
fn leaves_unknown(error: &AppError) -> bool {
    error.code == ErrorCode::RateLimitExceeded || error.is_server_fault()
}

/// The page asking the browser to sign in as `owner`, with a sign-in begun
/// for it. `reader` is another account the browser is signed in as, which
/// makes the answer a refusal.
async fn sign_in_page(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    owner: Uuid,
    reader: Option<Uuid>,
    resume: Resume,
) -> AppResult<Response> {
    let text = PageText::of(resources, headers);
    let owner_email = masked_email(resources, owner).await?;
    let (status, body) = match reader {
        None => (
            StatusCode::OK,
            text.render(KEY_HOSTED_CONNECT_OWNER_BODY, &[&owner_email])?,
        ),
        Some(reader) => {
            let reader_email = masked_email(resources, reader).await?;
            (
                StatusCode::FORBIDDEN,
                text.render(
                    KEY_HOSTED_CONNECT_OWNER_OTHER_ACCOUNT,
                    &[&reader_email, &owner_email],
                )?,
            )
        }
    };

    let pkce = PkceParams::generate();
    let state = Uuid::new_v4().simple().to_string();
    let sign_in_url = authorize_url(resources, &pkce, &state, text.locale);
    let cancel_form = match &resume {
        Resume::Page(_) => String::new(),
        Resume::Callback(held) => CANCEL_FORM
            .replace("{{ACTION}}", &escape_html_attribute(&held.resume_path))
            .replace(
                "{{T_CANCEL}}",
                &text.render(KEY_HOSTED_CONNECT_OWNER_CANCEL, &[])?,
            ),
    };
    let cookie = SIGN_IN_COOKIE.seal(
        resources,
        &SignIn {
            state,
            code_verifier: pkce.code_verifier,
            owner,
            expires_at: expiry(SIGN_IN_TTL_SECS),
            resume,
        },
        SIGN_IN_TTL_SECS,
    )?;

    let html = with_hosted_page_css(SIGN_IN_TEMPLATE)
        .replace("{{LANG}}", text.locale)
        .replace(
            "{{T_TITLE}}",
            &text.render(KEY_HOSTED_CONNECT_OWNER_TITLE, &[])?,
        )
        .replace("{{T_BODY}}", &body)
        .replace(
            "{{T_SIGN_IN}}",
            &text.render(KEY_HOSTED_CONNECT_OWNER_SIGN_IN, &[])?,
        )
        .replace(
            "{{T_PASSWORD_HINT}}",
            &text.render(KEY_HOSTED_CONNECT_OWNER_PASSWORD_HINT, &[])?,
        )
        .replace(
            "{{T_SET_PASSWORD}}",
            &text.render(KEY_HOSTED_CONNECT_OWNER_SET_PASSWORD, &[])?,
        )
        .replace("{{SIGN_IN_URL}}", &escape_html_attribute(&sign_in_url))
        .replace(
            "{{SET_PASSWORD_URL}}",
            &escape_html_attribute(&set_password_url(resources)),
        )
        .replace("{{CANCEL_FORM}}", &cancel_form);
    let mut response = uncached(status, html);
    append_cookie(response.headers_mut(), &cookie);
    Ok(response)
}

/// Where the login page returns the code: this server's own origin, never the
/// host a request names.
fn return_uri(resources: &AuthRoutesContext) -> String {
    format!(
        "{}{OWNER_CALLBACK_PATH}",
        resources.config.base_url.trim_end_matches('/')
    )
}

/// The hosted sign-in, asking again whatever session the browser holds there.
fn authorize_url(
    resources: &AuthRoutesContext,
    pkce: &PkceParams,
    state: &str,
    locale: &str,
) -> String {
    format!(
        "{}/oauth2/authorize?response_type=code&client_id={WEB_CLIENT_ID}&prompt=login\
         &redirect_uri={}&code_challenge={}&code_challenge_method={}&state={}&ui_locales={}",
        resources
            .config
            .oauth2_server
            .issuer_url
            .trim_end_matches('/'),
        urlencoding::encode(&return_uri(resources)),
        urlencoding::encode(&pkce.code_challenge),
        urlencoding::encode(&pkce.code_challenge_method),
        urlencoding::encode(state),
        urlencoding::encode(locale),
    )
}

/// Where an account with no password it knows gets one: the web app's page
/// that emails a link. An account made from a chat has none.
fn set_password_url(resources: &AuthRoutesContext) -> String {
    let web_app = resources
        .config
        .frontend_url
        .as_deref()
        .unwrap_or(&resources.config.base_url);
    format!("{}{SET_PASSWORD_PATH}", web_app.trim_end_matches('/'))
}

/// Unix seconds `ttl_secs` from now.
pub(crate) fn expiry(ttl_secs: i64) -> i64 {
    Timestamp::now().epoch_seconds().saturating_add(ttl_secs)
}

/// Whether a sealed value expiring at `expires_at` still stands.
pub(crate) fn is_live(expires_at: i64) -> bool {
    expires_at > Timestamp::now().epoch_seconds()
}

/// Append `cookie`, a `Set-Cookie` value, beside any already set.
fn append_cookie(headers: &mut HeaderMap, cookie: &str) {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        headers.append(header::SET_COOKIE, value);
    }
}

/// The pages' words, in the language the browser asks for: the reader may not
/// be the athlete whose preference is stored.
struct PageText<'a> {
    strings: &'a MessagingStringsRegistry,
    locale: &'static str,
}

impl<'a> PageText<'a> {
    fn of(resources: &'a AuthRoutesContext, headers: &HeaderMap) -> Self {
        Self {
            strings: &resources.messaging_strings,
            locale: preferred_locale(headers),
        }
    }

    /// The text of `key` with its slots filled, escaped. A text the catalogue
    /// lacks is an error: a page that does not say what it asks is not shown.
    fn render(&self, key: &str, args: &[&str]) -> AppResult<String> {
        let text = self.strings.render(key, self.locale, args);
        if text.trim().is_empty() {
            return Err(AppError::internal(format!(
                "The string catalogue has no text for {key}"
            )));
        }
        Ok(escape_html_attribute(&text))
    }
}

/// `html`, kept out of every cache: the page belongs to one sign-in.
fn uncached(status: StatusCode, html: String) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held() -> HeldCallback {
        HeldCallback {
            provider: "strava".to_owned(),
            state: "sentinel-state-7f3a".to_owned(),
            code: "sentinel-code-7f3a".to_owned(),
            scope: Some("read".to_owned()),
            resume_path: "/api/oauth/connect/resume".to_owned(),
        }
    }

    #[test]
    fn only_a_resumed_callback_carries_its_code_on() {
        let resumed = held().into_params();
        assert_eq!(
            resumed.get("code").map(String::as_str),
            Some("sentinel-code-7f3a"),
            "bug: a resumed callback drops its code"
        );
        let declined = held().into_declined_params();
        assert!(
            !declined.contains_key("code"),
            "bug: a declined callback still carries its code"
        );
        assert_eq!(
            declined.get("error").map(String::as_str),
            Some(DECLINED),
            "bug: a declined callback is not reported as declined"
        );
    }

    #[test]
    fn only_a_refused_session_is_read_as_nobody_signed_in() {
        for unknown in [
            AppError::new(ErrorCode::RateLimitExceeded, "over budget"),
            AppError::internal("a fault"),
            AppError::database("a fault"),
        ] {
            assert!(
                leaves_unknown(&unknown),
                "bug: {unknown} is read as nobody signed in"
            );
        }
        for refused in [
            AppError::auth_invalid("a spent session"),
            AppError::not_found("the session's account"),
        ] {
            assert!(
                !leaves_unknown(&refused),
                "bug: {refused} keeps its holder from signing in"
            );
        }
    }

    #[test]
    fn a_held_callback_does_not_print_its_state_or_code() {
        let printed = format!("{:?}", held());
        assert!(!printed.contains("sentinel"), "{printed}");
    }
}
