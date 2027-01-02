// ABOUTME: Browser-facing approval page for the RFC 8628 device flow — the gcloud-style zero-token bootstrap
// ABOUTME: The admin signs in as an admin (email/password) in the browser to approve a pending CLI login
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Browser approval surface for `pierre-cli auth login`.
//!
//! Unlike the token-gated `POST /admin/device/approve` (a headless/CI fallback),
//! this is the primary, gcloud-style path: the admin opens
//! `GET /admin/device?user_code=XXXX` and approves by signing in **as an
//! admin** (email/password, verified directly against the API host). No
//! pre-existing token is needed — the browser sign-in *is* the authorization.
//!
//! Approval is **credential-gated** (re-auth per approval, sudo-style) rather
//! than ambient-session-gated. Because the request carries the password in its
//! body, a cross-site attacker cannot forge it, so `POST
//! /admin/device/approve-web` is CSRF-exempt (see `CSRF_EXEMPT_PATHS`) and needs
//! no session cookie, CSRF header, or JavaScript.

use secrecy::SecretString;
use std::fmt;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::header::{RETRY_AFTER, SET_COOKIE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::Form;
use dravr_tronc::dates::Timestamp;
use serde::Deserialize;
use tracing::{error, info};

use pierre_auth::oauth2_server::{
    known_device_cookie_name, known_device_set_cookie, SignInAttempt,
};
use pierre_auth::password::verify_password_at_constant_cost;
use pierre_auth::security::cookies::get_cookie_value;
use pierre_core::html::{escape_html_attribute, HOSTED_PAGE_CSS};
use pierre_core::models::User;
use pierre_middleware::PeerAddress;

use super::device_auth::log_refused_approval;
use crate::context::AdminApiContext;

/// Query string of the approval page: the `user_code` the CLI is polling for.
#[derive(Deserialize)]
pub struct DevicePageQuery {
    /// The short device `user_code`, carried through to the approval form.
    pub user_code: Option<String>,
}

impl fmt::Debug for DevicePageQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevicePageQuery")
            .field("user_code", &"[REDACTED]")
            .finish()
    }
}

/// The sign-in-and-approve form submitted by the admin.
#[derive(Deserialize)]
pub struct DeviceApproveForm {
    /// Admin email (must resolve to an admin to approve).
    pub email: String,
    /// Admin password.
    pub password: String,
    /// The `user_code` being approved or denied.
    pub user_code: String,
    /// `approve` (default) or `deny`.
    pub action: Option<String>,
}

impl fmt::Debug for DeviceApproveForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceApproveForm")
            .field("email", &self.email)
            .field("password", &"[REDACTED]")
            .field("user_code", &"[REDACTED]")
            .field("action", &self.action)
            .finish()
    }
}

/// What a refused sign-in reads, whatever was wrong with it.
const REFUSED: &str =
    "That sign-in was not accepted. Use the email and password of an active admin account.";

/// What a sign-in on the approval page came to.
enum SignIn {
    /// The password is an active admin's
    Admin(Box<User>),
    /// It is not; the reason is for the log alone
    Refused(&'static str),
    /// The accounts could not be read
    Unavailable,
}

/// Check email + password for an active admin's.
///
/// An address no account holds, an account with no password, a wrong password
/// and the right password of an account that is no active admin all come back
/// refused after the same lookup and the same bcrypt work, and each keeps its
/// hit in the sign-in windows the attempt was counted in before this check
/// (carnet#804, carnet#908). An active admin's password and a failed lookup
/// (not the caller's guess) give it back.
async fn authenticate(
    context: &AdminApiContext,
    attempt: SignInAttempt,
    email: &str,
    password: &str,
) -> SignIn {
    let limiter = &context.sign_in_limiter;
    let user = match context.repos.users.get_by_email(email).await {
        Ok(user) => user,
        Err(e) => {
            error!(error = %e, "Device approval sign-in could not complete: user lookup failed");
            limiter.refund_sign_in(attempt).await;
            return SignIn::Unavailable;
        }
    };
    let stored = user.as_ref().map(|user| user.password_hash.clone());
    // A fault inside the verifier is logged there; it answers false here.
    let verified = verify_password_at_constant_cost(SecretString::from(password), stored)
        .await
        .unwrap_or(false);
    match user.filter(|_| verified) {
        // An admin in good standing: a suspended or pending admin still holds
        // its password, and must not mint a token with it.
        Some(user) if user.is_active_admin() => {
            limiter.refund_sign_in(attempt).await;
            SignIn::Admin(Box::new(user))
        }
        Some(_) => SignIn::Refused("not an active admin"),
        None => SignIn::Refused("credentials not recognized"),
    }
}

/// The 503 page for a sign-in the server could not check.
fn unavailable(user_code: &str) -> Response {
    let page = render_form(
        user_code,
        Some("Sign-in is temporarily unavailable. Try again in a minute."),
    );
    (StatusCode::SERVICE_UNAVAILABLE, Html(page)).into_response()
}

/// Keep only the device `user_code` alphabet so it is safe in HTML and queries.
/// Values come from a fixed alphabet upstream; this is defence in depth.
fn sanitize_user_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(16)
        .collect()
}

/// `GET /admin/device?user_code=XXXX` — the sign-in-and-approve page.
pub async fn handle_device_page(Query(query): Query<DevicePageQuery>) -> Html<String> {
    let user_code = sanitize_user_code(query.user_code.as_deref().unwrap_or_default());
    Html(render_form(&user_code, None))
}

/// `POST /admin/device/approve-web` — sign in as an admin and approve/deny.
///
/// LIMITATION(registre#2161): `handle_device_approve_web` takes a password only — no Google sign-in.
/// An admin whose account holds `FEDERATED_ONLY_PASSWORD_HASH` has no password that verifies.
pub async fn handle_device_approve_web(
    State(context): State<Arc<AdminApiContext>>,
    peer: PeerAddress,
    headers: HeaderMap,
    Form(form): Form<DeviceApproveForm>,
) -> Response {
    let user_code = sanitize_user_code(&form.user_code);

    // The attempt is counted in the sign-in windows before the password is
    // checked (carnet#804, carnet#908): this page signs in an admin, the
    // account most worth guessing. A browser that signed in to the account
    // before is metered on its own, out of strangers' reach (carnet#1088).
    let limiter = &context.sign_in_limiter;
    let client = peer.0.map(|peer| limiter.client_address(peer, &headers));
    let secure = context.base_url.starts_with("https://");
    let known_device = get_cookie_value(&headers, &known_device_cookie_name(secure));
    let attempt = match limiter
        .begin_sign_in(client, &form.email, known_device.as_deref())
        .await
    {
        Ok(attempt) => attempt,
        Err(e) => {
            error!(error = %e, "Device approval sign-in limiter could not count the attempt");
            return unavailable(&user_code);
        }
    };
    if let Some(retry_after) = attempt.retry_after() {
        log_refused_approval("too many attempts");
        let page = render_form(
            &user_code,
            Some("Too many sign-in attempts. Wait, then try again."),
        );
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(RETRY_AFTER, retry_after.to_string())],
            Html(page),
        )
            .into_response();
    }
    let user = match authenticate(&context, attempt, &form.email, &form.password).await {
        SignIn::Admin(user) => user,
        SignIn::Refused(reason) => {
            log_refused_approval(reason);
            let page = render_form(&user_code, Some(REFUSED));
            return (StatusCode::UNAUTHORIZED, Html(page)).into_response();
        }
        SignIn::Unavailable => return unavailable(&user_code),
    };
    // The password verified, so this browser is known to the account from now
    let known_device = known_device_set_cookie(limiter.issue_known_device(&form.email), secure);
    let page = resolve_approval(&context, &user, &user_code, &form).await;
    ([(SET_COOKIE, known_device)], page).into_response()
}

/// Approve or deny `user_code` for the active admin `user`, whose password
/// verified.
async fn resolve_approval(
    context: &AdminApiContext,
    user: &User,
    user_code: &str,
    form: &DeviceApproveForm,
) -> Html<String> {
    let repo = context.repos.oauth2_server.as_ref();
    let record = match repo.get_device_authorization_by_user_code(user_code).await {
        Ok(Some(record)) => record,
        Ok(None) => {
            log_refused_approval("no such pending login");
            return Html(render_message(
                "Login request not found",
                "That code is unknown, has expired or has already been used. Start a new login from the CLI.",
            ));
        }
        Err(e) => {
            error!(error = %e, "Device login lookup failed");
            return Html(render_message(
                "Could not complete",
                "The login request could not be read. Try again in a moment.",
            ));
        }
    };
    if record.status != "pending" {
        log_refused_approval("already decided");
        return Html(render_message(
            "Already resolved",
            &format!("This login request is already {}.", record.status),
        ));
    }
    if record.expires_at <= Timestamp::now().epoch_seconds() {
        log_refused_approval("code expired");
        return Html(render_message(
            "Expired",
            "This code has expired. Start a new login from the CLI.",
        ));
    }

    let deny = form.action.as_deref() == Some("deny");
    let outcome = if deny {
        repo.deny_device_authorization(user_code).await
    } else {
        repo.approve_device_authorization(user_code, &user.id.to_string())
            .await
    };

    match outcome {
        Ok(true) => {
            info!(
                approver_id = %user.id,
                action = if deny { "deny" } else { "approve" },
                "Device login resolved via browser approval"
            );
            if deny {
                Html(render_message(
                    "Login denied",
                    "The CLI login request was denied. You can close this tab.",
                ))
            } else {
                Html(render_message(
                    "Login approved",
                    "The CLI can now finish signing in. You can close this tab.",
                ))
            }
        }
        _ => Html(render_message(
            "Could not complete",
            "The login request could not be updated. It may have expired — start a new one.",
        )),
    }
}

/// Wrap a page body in the hosted-page shell: the shared Boreal sheet, both
/// schemes, and the lockup at the top of the card.
fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<meta name=\"color-scheme\" content=\"light dark\">\
<title>{title}</title><style>{HOSTED_PAGE_CSS}</style></head><body><main class=\"card\">\
<div class=\"lockup\" role=\"img\" aria-label=\"Dravr\"></div>{body}</main></body></html>"
    )
}

fn render_form(user_code: &str, error: Option<&str>) -> String {
    let code = escape_html_attribute(user_code);
    let err = error.map_or_else(String::new, |e| {
        format!(
            "<p class=\"error-text\" role=\"alert\">{}</p>",
            escape_html_attribute(e)
        )
    });
    let body = format!(
        "<h1>Approve CLI sign-in</h1>\
<p class=\"lead\">Confirm the code shown by <code>pierre-cli auth login</code>, then sign in as an admin to approve.</p>\
<div class=\"user-code\">{code}</div>\
<form method=\"post\" action=\"/admin/device/approve-web\">\
<input type=\"hidden\" name=\"user_code\" value=\"{code}\">\
<div class=\"field\"><label for=\"email\">Email</label>\
<input id=\"email\" name=\"email\" type=\"email\" autocomplete=\"username\" required></div>\
<div class=\"field\"><label for=\"password\">Password</label>\
<input id=\"password\" name=\"password\" type=\"password\" autocomplete=\"current-password\" required></div>\
<div class=\"actions\">\
<button class=\"btn btn-primary btn-block\" name=\"action\" value=\"approve\" type=\"submit\">Sign in &amp; approve</button>\
<button class=\"btn btn-secondary btn-block\" name=\"action\" value=\"deny\" type=\"submit\">Deny</button>\
</div></form>{err}"
    );
    page("Approve CLI sign-in", &body)
}

fn render_message(title: &str, message: &str) -> String {
    let body = format!(
        "<h1>{}</h1><p>{}</p>",
        escape_html_attribute(title),
        escape_html_attribute(message)
    );
    page(title, &body)
}
