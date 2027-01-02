// ABOUTME: The browser page an admin approves a `pierre-cli auth login` on: signed in through the hosted login, code typed, passkey confirmed
// ABOUTME: Shows where the login was started, binds the passkey ceremony to its user code, and records the approving admin
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Device login approval (RFC 8628 §3.3)
//!
//! | Route | Does |
//! |---|---|
//! | `GET /admin/device` | the form the admin types the code into |
//! | `POST /admin/device/review` | who started that login, and the decision |
//! | `POST /admin/device/approval/options` | a passkey ceremony bound to `device:{user_code}` |
//! | `POST /admin/device/approve-web` | approves with the proof, or denies |
//!
//! The admin signs in on the hosted login page, as Dravr's web app does, so
//! a password, Google and Apple all reach this page; a browser with no
//! session is sent there and comes back. That sign-in's code is never
//! redeemed: its verifier is dropped, and the session it leaves is what this
//! page reads.
//!
//! An approval takes an active admin's session, the form's synchronizer
//! token and a passkey assertion made for that one code. The code is typed,
//! never read from the URL: a link somebody sends cannot carry the login it
//! would approve. `POST /admin/device/approve`, behind a super-admin token,
//! is the way in while no admin holds a usable passkey.

use std::collections::HashMap;
use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Form, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_tronc::dates::Timestamp;
use pierre_auth::oauth2_client::PkceParams;
use pierre_auth::oauth2_server::authorization_details::athlete_zone;
use pierre_auth::oauth2_server::first_party::{DEVICE_APPROVAL_PATH, WEB_CLIENT_ID};
use pierre_auth::oauth2_server::models::OAuth2Error;
use pierre_auth::passkeys::PasskeyError;
use pierre_core::admin::models::DEVICE_CLI_TOKEN_DAYS;
use pierre_core::html::{escape_html_attribute, HOSTED_PAGE_CSS};
use pierre_core::models::{DeviceAuthorization, User};
use serde::Deserialize;
use serde_json::json;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::federated_login::no_store;
use super::passkey_approval::{
    confirm_passkey_proof, local_time, FIELD_PASSKEY_CEREMONY, FIELD_PASSKEY_RESPONSE,
};
use super::{OAuth2Context, OAuth2Routes};
use crate::oauth2_rate_limited::page_refusal;
use crate::passkey_enrol::CSRF_HEADER;

/// Where the code form posts: the review of the login it names.
const REVIEW_PATH: &str = "/admin/device/review";

/// Where the page's script asks for the passkey ceremony.
const OPTIONS_PATH: &str = "/admin/device/approval/options";

/// Where the decision form posts.
const DECIDE_PATH: &str = "/admin/device/approve-web";

/// What the binding of a ceremony approving a device login starts with. Its
/// own prefix: no proof made for a consent screen approves a login, nor one
/// made here a consent screen.
const BINDING_PREFIX: &str = "device:";

/// The status of a login nobody has decided.
const STATUS_PENDING: &str = "pending";

/// Letters and digits of a user code, written in two halves.
const USER_CODE_CHARS: usize = 8;

/// The routes an admin approves a CLI login through.
#[derive(Debug)]
pub struct DeviceApprovalRoutes;

impl DeviceApprovalRoutes {
    /// The approval page and its three posts, over the consent flow's
    /// context.
    pub fn routes(context: OAuth2Context) -> Router {
        Router::new()
            .route("/admin/device", get(handle_page))
            .route("/admin/device/review", post(handle_review))
            .route("/admin/device/approval/options", post(handle_options))
            .route("/admin/device/approve-web", post(handle_decision))
            .with_state(context)
    }
}

/// Why a step of the approval was refused.
#[derive(Debug)]
enum Refusal {
    /// The browser holds no session
    SignedOut,
    /// The session is not an active admin's
    NotAnAdmin,
    /// The post carries no token of this admin's page
    StaleForm,
    /// No login holds that code
    UnknownCode,
    /// The login was approved or denied before
    Decided,
    /// The login's code has expired
    Expired,
    /// The admin holds no passkey that may approve, the reason as the
    /// ceremony gave it
    NoUsablePasskey,
    /// The passkey did not confirm this login
    NotConfirmed,
    /// Passkeys are off on this server
    PasskeysOff,
    /// Something the server needed could not be read or written
    Unavailable,
}

impl Refusal {
    /// The status, the title, and what to do about it.
    const fn answer(&self) -> (StatusCode, &'static str, &'static str) {
        match self {
            Self::SignedOut => (
                StatusCode::UNAUTHORIZED,
                "Sign in first",
                "Your session has ended. Sign in, then enter the code again.",
            ),
            Self::NotAnAdmin => (
                StatusCode::FORBIDDEN,
                "Admins only",
                "Only an active admin approves a CLI login, and this browser is signed in to another account.",
            ),
            Self::StaleForm => (
                StatusCode::FORBIDDEN,
                "This page has expired",
                "Enter the code again to go on.",
            ),
            Self::UnknownCode => (
                StatusCode::NOT_FOUND,
                "Login request not found",
                "No login is waiting under that code. Check it against the CLI, or start a new login there.",
            ),
            Self::Decided => (
                StatusCode::CONFLICT,
                "Already decided",
                "This login was already approved or denied. Start a new one from the CLI if you still need it.",
            ),
            Self::Expired => (
                StatusCode::GONE,
                "Code expired",
                "This code has expired. Start a new login from the CLI.",
            ),
            Self::NoUsablePasskey => (
                StatusCode::FORBIDDEN,
                "No passkey to confirm with",
                "Your account has no passkey that may approve a login. Enter the code again to see what to do.",
            ),
            Self::NotConfirmed => (
                StatusCode::FORBIDDEN,
                "Not confirmed",
                "Your passkey did not confirm this login, and nothing was approved. Enter the code again to retry.",
            ),
            Self::PasskeysOff => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Passkeys are off",
                "This server has passkeys off, so this page approves nothing. Use pierre-cli auth approve with a super-admin token.",
            ),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Temporarily unavailable",
                "The server could not check this login. Try again in a minute.",
            ),
        }
    }

    /// The reason the log names; `None` for a fault of the server's, which
    /// its own line reports.
    const fn reason(&self) -> Option<&'static str> {
        match self {
            Self::SignedOut => Some("no signed-in session"),
            Self::NotAnAdmin => Some("not an active admin"),
            Self::StaleForm => Some("not the page's token"),
            Self::UnknownCode => Some("no such login"),
            Self::Decided => Some("already decided"),
            Self::Expired => Some("code expired"),
            Self::NoUsablePasskey => Some("no usable passkey"),
            Self::NotConfirmed => Some("passkey did not confirm"),
            Self::PasskeysOff => Some("passkeys are off"),
            Self::Unavailable => None,
        }
    }

    /// Log the refusal. `abuse_signal` is what the alert policy counts; the
    /// line names no address, account or code.
    fn log(&self) {
        if let Some(reason) = self.reason() {
            warn!(
                abuse_signal = "admin_device_refused",
                reason, "Admin device approval refused"
            );
        }
    }

    /// The refusal as a page, with the way on.
    fn into_page(self, context: &OAuth2Context) -> Response {
        self.log();
        let (status, title, message) = self.answer();
        let (href, label) = match self {
            Self::SignedOut => (sign_in_url(context, false), "Sign in"),
            Self::NotAnAdmin => (sign_in_url(context, true), "Sign in with another account"),
            _ => (DEVICE_APPROVAL_PATH.to_owned(), "Enter a code"),
        };
        page(
            status,
            title,
            &format!(
                "<p>{}</p><a class=\"btn btn-secondary btn-block\" href=\"{}\">{label}</a>",
                escape_html_attribute(message),
                escape_html_attribute(&href),
            ),
        )
    }

    /// The refusal as the page's script reads it.
    fn into_json(self) -> Response {
        self.log();
        let (status, _, message) = self.answer();
        no_store((status, Json(json!({ "error_description": message }))).into_response())
    }
}

/// The passkey refusal `error` is: a store that failed is the server's
/// fault, anything else the admin's to act on.
const fn passkey_refusal(error: &PasskeyError) -> Refusal {
    match error {
        PasskeyError::Store(_) => Refusal::Unavailable,
        PasskeyError::NoPasskey | PasskeyError::OnlyHeldPasskeys { .. } => Refusal::NoUsablePasskey,
        _ => Refusal::NotConfirmed,
    }
}

/// A page in the hosted-page shell, kept out of every cache.
fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let title = escape_html_attribute(title);
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<meta name=\"color-scheme\" content=\"light dark\">\
<title>{title}</title><style>{HOSTED_PAGE_CSS}</style></head><body><main class=\"card\">\
<div class=\"lockup\" role=\"img\" aria-label=\"Dravr\"></div><h1>{title}</h1>{body}</main></body></html>"
    );
    no_store((status, Html(html)).into_response())
}

/// The page of a request the rate limiter refused.
fn throttled(error: &OAuth2Error) -> Response {
    page(
        error.http_status(),
        "Wait a moment",
        "<p>This page cannot answer right now. Wait a minute, then try again.</p>",
    )
}

/// The hosted sign-in that returns to the approval page, on the issuer's
/// origin where passkeys are registered; `fresh` asks for the account again
/// whatever session the browser holds.
fn sign_in_url(context: &OAuth2Context, fresh: bool) -> String {
    let issuer = context.config.issuer_url.trim_end_matches('/');
    let pkce = PkceParams::generate();
    let return_uri = format!("{issuer}{DEVICE_APPROVAL_PATH}");
    format!(
        "{issuer}/oauth2/authorize?response_type=code&client_id={WEB_CLIENT_ID}{}\
         &redirect_uri={}&code_challenge={}&code_challenge_method={}&state={}",
        if fresh { "&prompt=login" } else { "" },
        urlencoding::encode(&return_uri),
        urlencoding::encode(&pkce.code_challenge),
        urlencoding::encode(&pkce.code_challenge_method),
        Uuid::new_v4().simple(),
    )
}

/// `typed` as the CLI prints a code, or `None` when it cannot be one. Case,
/// spaces and the hyphen are the reader's to get wrong.
fn read_user_code(typed: &str) -> Option<String> {
    let code: String = typed
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .take(USER_CODE_CHARS + 1)
        .collect();
    if code.len() != USER_CODE_CHARS {
        return None;
    }
    let (first, second) = code.split_at(USER_CODE_CHARS / 2);
    Some(format!("{first}-{second}"))
}

/// The binding a ceremony approving the login `user_code` is started and
/// finished under, so a proof made for one login approves no other.
fn device_binding(user_code: &str) -> String {
    format!("{BINDING_PREFIX}{user_code}")
}

/// The active admin whose session `headers` carry.
async fn admin(context: &OAuth2Context, headers: &HeaderMap) -> Result<User, Refusal> {
    // A session that could not be read is the server's fault, which that read
    // logs: the admin is never told to sign in again for it.
    let (session, _) = OAuth2Routes::extract_authenticated_user(headers, context)
        .await
        .map_err(|_| Refusal::Unavailable)?;
    let Some(user_id) = session else {
        return Err(Refusal::SignedOut);
    };
    // SECURITY: Global lookup — an admin is not a tenant member.
    match context.users.get_global(user_id).await {
        Ok(Some(user)) if user.is_active_admin() => Ok(user),
        Ok(_) => Err(Refusal::NotAnAdmin),
        Err(e) => {
            error!(user_id = %user_id, error = %e, "Device approval could not read the account");
            Err(Refusal::Unavailable)
        }
    }
}

/// The active admin posting a page of theirs: [`admin`], with the
/// synchronizer token that page carried.
async fn posting_admin(
    context: &OAuth2Context,
    headers: &HeaderMap,
    csrf_token: &str,
) -> Result<User, Refusal> {
    let admin = admin(context, headers).await?;
    context
        .csrf_manager
        .validate_token(csrf_token, admin.id)
        .map_err(|_| Refusal::StaleForm)?;
    Ok(admin)
}

/// The undecided login `typed` names.
async fn pending_login(
    context: &OAuth2Context,
    typed: &str,
) -> Result<DeviceAuthorization, Refusal> {
    let code = read_user_code(typed).ok_or(Refusal::UnknownCode)?;
    let login = context
        .oauth2_server
        .get_device_authorization_by_user_code(&code)
        .await
        .map_err(|e| {
            error!(error = %e, "Device approval could not read the login");
            Refusal::Unavailable
        })?
        .ok_or(Refusal::UnknownCode)?;
    if login.status != STATUS_PENDING {
        return Err(Refusal::Decided);
    }
    if login.expires_at <= Timestamp::now().epoch_seconds() {
        return Err(Refusal::Expired);
    }
    Ok(login)
}

/// A fresh synchronizer token for `admin`'s next post.
fn form_token(context: &OAuth2Context, admin: &User) -> Result<String, Refusal> {
    context.csrf_manager.generate_token(admin.id).map_err(|e| {
        error!(error = %e, "Failed to mint the device approval form's token");
        Refusal::Unavailable
    })
}

/// The posted field `name`, empty when absent.
fn field<'a>(form: &'a HashMap<String, String>, name: &str) -> &'a str {
    form.get(name).map_or("", String::as_str)
}

/// `GET /admin/device`: the form the admin types the code into. A browser
/// with no session signs in first. Nothing in the query fills the form: the
/// sign-in's return is dropped from the address bar, its refusal is said.
async fn handle_page(
    State(context): State<OAuth2Context>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if let Some(refused) = page_refusal(&context.rate_limiter, addr, &headers, throttled).await {
        return no_store(refused);
    }
    if query.contains_key("code") {
        return no_store(Redirect::to(DEVICE_APPROVAL_PATH).into_response());
    }
    let admin = match admin(&context, &headers).await {
        Ok(admin) => admin,
        // A sign-in that came back refused is said, not started again.
        Err(Refusal::SignedOut) if !query.contains_key("error") => {
            return no_store(Redirect::to(&sign_in_url(&context, false)).into_response());
        }
        Err(refusal) => return refusal.into_page(&context),
    };
    match form_token(&context, &admin) {
        Ok(token) => page(StatusCode::OK, "Approve CLI sign-in", &code_form(&token)),
        Err(refusal) => refusal.into_page(&context),
    }
}

/// The form the code is typed into.
fn code_form(csrf_token: &str) -> String {
    format!(
        "<p class=\"lead\">Enter the code <code>pierre-cli auth login</code> shows in your terminal.</p>\
<form method=\"post\" action=\"{REVIEW_PATH}\">\
<input type=\"hidden\" name=\"csrf_token\" value=\"{}\">\
<div class=\"field\"><label for=\"user_code\">Code</label>\
<input id=\"user_code\" name=\"user_code\" type=\"text\" autocomplete=\"off\" autocapitalize=\"characters\" \
spellcheck=\"false\" maxlength=\"16\" required></div>\
<div class=\"actions\"><button class=\"btn btn-primary btn-block\" type=\"submit\">Continue</button></div></form>",
        escape_html_attribute(csrf_token),
    )
}

/// `POST /admin/device/review`: where the login the typed code names was
/// started, and the decision.
async fn handle_review(
    State(context): State<OAuth2Context>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if let Some(refused) = page_refusal(&context.rate_limiter, addr, &headers, throttled).await {
        return no_store(refused);
    }
    review(&context, &headers, &form)
        .await
        .unwrap_or_else(|refusal| refusal.into_page(&context))
}

async fn review(
    context: &OAuth2Context,
    headers: &HeaderMap,
    form: &HashMap<String, String>,
) -> Result<Response, Refusal> {
    let admin = posting_admin(context, headers, field(form, "csrf_token")).await?;
    let login = pending_login(context, field(form, "user_code")).await?;
    let confirmation = confirmation(context, &admin).await?;
    let token = form_token(context, &admin)?;
    Ok(page(
        StatusCode::OK,
        "Approve this login?",
        &decision_form(&login, &admin, &token, &confirmation),
    ))
}

/// Whether the admin can confirm an approval, as the review shows it.
enum Confirmation {
    /// A passkey of theirs may approve now
    Ready,
    /// None may, and the markup says what to do
    Missing(String),
}

/// Whether one of `admin`'s passkeys may approve now.
async fn confirmation(context: &OAuth2Context, admin: &User) -> Result<Confirmation, Refusal> {
    let Some(approvals) = context.passkeys.as_ref() else {
        return Ok(Confirmation::Missing(alert(
            "Approving a login needs a passkey, and this server has passkeys off. \
             Use pierre-cli auth approve with a super-admin token.",
        )));
    };
    let settings = format!(
        "<a class=\"btn btn-secondary btn-block\" href=\"{}\">Open passkeys in Settings</a>",
        escape_html_attribute(&approvals.settings_url)
    );
    match approvals
        .service
        .approval_ready(admin.id, Timestamp::now())
        .await
    {
        Ok(()) => Ok(Confirmation::Ready),
        Err(PasskeyError::NoPasskey) => Ok(Confirmation::Missing(format!(
            "{}{settings}",
            alert(
                "Approving a login needs a passkey, and your account has none. \
                 Add one in Settings; it can approve a login 24 hours later."
            )
        ))),
        Err(PasskeyError::OnlyHeldPasskeys { approves_after }) => {
            let zone = athlete_zone(admin.timezone.as_deref());
            Ok(Confirmation::Missing(format!(
                "{}{settings}",
                alert(&format!(
                    "Your passkey is new. It can approve a login from {}.",
                    local_time(approves_after, &zone)
                ))
            )))
        }
        Err(e) => {
            error!(user_id = %admin.id, error = %e, "An admin's passkeys could not be read");
            Err(Refusal::Unavailable)
        }
    }
}

/// An error line of a page.
fn alert(message: &str) -> String {
    format!(
        "<p class=\"alert alert-error\" role=\"alert\">{}</p>",
        escape_html_attribute(message)
    )
}

/// The review of `login`: who started it, and Approve where `confirmation`
/// allows one. Deny is always there.
fn decision_form(
    login: &DeviceAuthorization,
    admin: &User,
    csrf_token: &str,
    confirmation: &Confirmation,
) -> String {
    let started = Timestamp::from_epoch_seconds(login.created_at).map_or_else(
        |_| "not recorded".to_owned(),
        |at| local_time(at, &athlete_zone(admin.timezone.as_deref())),
    );
    let shown = |value: Option<&str>| escape_html_attribute(value.unwrap_or("not recorded"));
    let (gate, approve) = match confirmation {
        Confirmation::Ready => (
            passkey_fields(),
            "<button class=\"btn btn-primary btn-block\" name=\"decision\" value=\"approve\" type=\"submit\">Approve with a passkey</button>",
        ),
        Confirmation::Missing(what_to_do) => (what_to_do.clone(), ""),
    };
    format!(
        "<div class=\"user-code\">{code}</div>\
<p>Program: <strong class=\"client\">{agent}</strong></p>\
<p>Address: <strong class=\"client\">{address}</strong></p>\
<p class=\"lead\">Started: <strong>{started}</strong></p>\
<div class=\"callout\"><p class=\"callout-title\">Did you start this login?</p>\
Approve only a login you started yourself. It acts as <span class=\"client\">{email}</span>, with every admin power, for {DEVICE_CLI_TOKEN_DAYS} days.</div>\
<form method=\"post\" action=\"{DECIDE_PATH}\">\
<input type=\"hidden\" name=\"csrf_token\" value=\"{csrf}\">\
<input type=\"hidden\" name=\"user_code\" value=\"{code}\">\
{gate}<div class=\"actions\">{approve}\
<button class=\"btn btn-secondary btn-block\" name=\"decision\" value=\"deny\" type=\"submit\">Deny</button>\
</div></form>",
        code = escape_html_attribute(&login.user_code),
        agent = shown(login.client_agent.as_deref()),
        address = shown(login.client_address.as_deref()),
        started = escape_html_attribute(&started),
        email = escape_html_attribute(&admin.email),
        csrf = escape_html_attribute(csrf_token),
    )
}

/// What `passkey.js` reads and fills on Approve.
fn passkey_fields() -> String {
    format!(
        "<div id=\"passkey-approval\" class=\"passkey-approval\" data-options-path=\"{OPTIONS_PATH}\" \
data-working=\"Waiting for your passkey.\" \
data-failed=\"Your passkey did not confirm this login. Try again.\" \
data-unsupported=\"This browser cannot use passkeys. Open this page in one that can.\">\
<input type=\"hidden\" name=\"{FIELD_PASSKEY_CEREMONY}\" value=\"\">\
<input type=\"hidden\" name=\"{FIELD_PASSKEY_RESPONSE}\" value=\"\">\
<p id=\"passkey-status\" role=\"status\" hidden></p>\
<script src=\"/oauth2/assets/passkey.js\" defer></script></div>"
    )
}

/// Body of `POST /admin/device/approval/options`.
#[derive(Deserialize)]
struct OptionsRequest {
    /// The code of the login being approved
    user_code: String,
}

/// `POST /admin/device/approval/options`: start the assertion that approves
/// one login, bound to its code. The page's synchronizer token rides in
/// `X-CSRF-Token`.
async fn handle_options(
    State(context): State<OAuth2Context>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<OptionsRequest>,
) -> Response {
    if let Some(refused) = page_refusal(&context.rate_limiter, addr, &headers, throttled).await {
        return no_store(refused);
    }
    options(&context, &headers, &request.user_code)
        .await
        .unwrap_or_else(Refusal::into_json)
}

async fn options(
    context: &OAuth2Context,
    headers: &HeaderMap,
    user_code: &str,
) -> Result<Response, Refusal> {
    let csrf_token = headers
        .get(CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let admin = posting_admin(context, headers, csrf_token).await?;
    let login = pending_login(context, user_code).await?;
    let approvals = context.passkeys.as_ref().ok_or(Refusal::PasskeysOff)?;
    let challenge = approvals
        .service
        .start_approval(
            admin.id,
            &device_binding(&login.user_code),
            Timestamp::now(),
        )
        .await
        .map_err(|e| {
            if let PasskeyError::Store(fault) = &e {
                error!(error = %fault, "A device approval's passkey ceremony could not start");
            }
            passkey_refusal(&e)
        })?;
    Ok(no_store(Json(challenge).into_response()))
}

/// `POST /admin/device/approve-web`: approve the login with the passkey
/// proof made for it, or deny it.
async fn handle_decision(
    State(context): State<OAuth2Context>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if let Some(refused) = page_refusal(&context.rate_limiter, addr, &headers, throttled).await {
        return no_store(refused);
    }
    decide(&context, &headers, &form)
        .await
        .unwrap_or_else(|refusal| refusal.into_page(&context))
}

async fn decide(
    context: &OAuth2Context,
    headers: &HeaderMap,
    form: &HashMap<String, String>,
) -> Result<Response, Refusal> {
    let admin = posting_admin(context, headers, field(form, "csrf_token")).await?;
    let login = pending_login(context, field(form, "user_code")).await?;
    // Only the page's own Approve approves: anything else denies.
    let approves = field(form, "decision") == "approve";
    let written = if approves {
        confirm(context, &admin, &login, form).await?;
        context
            .oauth2_server
            .approve_device_authorization(&login.user_code, &admin.id.to_string())
            .await
    } else {
        context
            .oauth2_server
            .deny_device_authorization(&login.user_code)
            .await
    };
    match written {
        Ok(true) => {}
        // Decided by someone else since it was read.
        Ok(false) => return Err(Refusal::Decided),
        Err(e) => {
            error!(error = %e, "A device login's decision could not be stored");
            return Err(Refusal::Unavailable);
        }
    }
    info!(approver_id = %admin.id, approved = approves, "Device login decided in the browser");
    let (title, message) = if approves {
        (
            "Login approved",
            "<p>The CLI can now finish signing in. You can close this tab.</p>",
        )
    } else {
        (
            "Login denied",
            "<p>The CLI login was denied. You can close this tab.</p>",
        )
    };
    Ok(page(StatusCode::OK, title, message))
}

/// Check the passkey proof `form` carries, made by `admin` for `login`.
async fn confirm(
    context: &OAuth2Context,
    admin: &User,
    login: &DeviceAuthorization,
    form: &HashMap<String, String>,
) -> Result<(), Refusal> {
    let approvals = context.passkeys.as_ref().ok_or(Refusal::PasskeysOff)?;
    let ceremony_id = field(form, FIELD_PASSKEY_CEREMONY);
    let response = field(form, FIELD_PASSKEY_RESPONSE);
    if ceremony_id.is_empty() || response.is_empty() {
        return Err(Refusal::NotConfirmed);
    }
    confirm_passkey_proof(
        approvals,
        &device_binding(&login.user_code),
        ceremony_id,
        response,
        admin.id,
    )
    .await
    .map(|_| ())
    .map_err(|e| passkey_refusal(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login() -> DeviceAuthorization {
        DeviceAuthorization {
            device_code_hash: "hash".to_owned(),
            user_code: "WDJB-MJHT".to_owned(),
            status: STATUS_PENDING.to_owned(),
            approved_by: None,
            created_at: 1_798_000_000,
            expires_at: 1_798_000_600,
            client_address: Some("198.51.100.4".to_owned()),
            client_agent: Some("<b>cli</b>".to_owned()),
        }
    }

    #[test]
    fn a_typed_code_is_read_however_it_is_spaced() {
        for typed in ["WDJB-MJHT", "wdjbmjht", " wdjb mjht ", "WDJB–MJHT"] {
            assert_eq!(
                read_user_code(typed).as_deref(),
                Some("WDJB-MJHT"),
                "{typed:?} is the code"
            );
        }
        for typed in ["", "WDJB-MJH", "WDJB-MJHTT", "<script>"] {
            assert_eq!(read_user_code(typed), None, "{typed:?} is no code");
        }
    }

    #[test]
    fn the_review_shows_who_started_the_login_escaped() {
        let admin = User::new("admin@dravr.ai".to_owned(), String::new(), None);
        let ready = decision_form(&login(), &admin, "token", &Confirmation::Ready);
        for shown in [
            "198.51.100.4",
            "&lt;b&gt;cli&lt;/b&gt;",
            "admin@dravr.ai",
            "value=\"approve\"",
            "value=\"deny\"",
        ] {
            assert!(ready.contains(shown), "the review shows {shown}: {ready}");
        }
        assert!(!ready.contains("<b>cli"), "the program is escaped: {ready}");
        for wraps in ["198.51.100.4", "&lt;b&gt;cli", "admin@dravr.ai"] {
            assert!(
                ready.contains(&format!("class=\"client\">{wraps}")),
                "a value of any length breaks inside a phone's width: {ready}"
            );
        }
        let missing = decision_form(
            &login(),
            &admin,
            "token",
            &Confirmation::Missing(alert("no passkey")),
        );
        assert!(
            !missing.contains("value=\"approve\"") && !missing.contains("passkey.js"),
            "no passkey, no Approve: {missing}"
        );
        assert!(
            missing.contains("value=\"deny\""),
            "Deny needs no passkey: {missing}"
        );
    }

    /// The browser script and this page agree on the names they share; the
    /// script itself runs only in a browser.
    #[test]
    fn the_script_reads_what_the_page_carries() {
        let script = include_str!("../../assets/passkey.js");
        let fields = passkey_fields();
        assert!(
            fields.contains(&format!("data-options-path=\"{OPTIONS_PATH}\"")),
            "the page names its options path: {fields}"
        );
        for needle in ["data.optionsPath", "elements.user_code.value"] {
            assert!(script.contains(needle), "passkey.js reads {needle}");
        }
    }
}
