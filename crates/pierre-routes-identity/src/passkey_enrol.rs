// ABOUTME: The hosted add-a-passkey page an emailed link opens, its ceremony script, and the POSTs that check the link and register
// ABOUTME: The token rides the URL fragment and POST bodies only, never a query; it is checked freely and redeemed when the registration finishes

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Passkey enrolment pages (carnet#1849).
//!
//! The emailed link is `/oauth2/passkey/enrol#token=…`. A fragment never
//! reaches a server, so the token is in no request line, no access log and
//! no referrer, as the verification email's link does it.
//!
//! - `GET /oauth2/passkey/enrol` shows the page, which carries no token: a
//!   name field and an "Add passkey" button, hidden until the link checks.
//!   A query string is ignored.
//! - `GET /oauth2/assets/passkey.js` is the page's ceremony script, served
//!   from this origin so the CSP's `'self'` admits it without a nonce. It
//!   reads the token from `location.hash` and clears it from the address bar.
//! - `POST /oauth2/passkey/enrol/check` checks the link without spending it
//!   (a wrong verifier costs an attempt) and answers the page's synchronizer
//!   token, minted for the link's account, and what the link is for.
//! - `POST /oauth2/passkey/enrol/options` checks the link again and starts
//!   the registration.
//! - `POST /oauth2/passkey/enrol` redeems the link (single use, the shared
//!   attempt cap, a constant-time compare) and finishes the registration;
//!   the passkey is held 24 h, and a recovery link replaces the others.
//!
//! No session is needed: the link is the authorization. The last two POSTs
//! also carry the synchronizer token in `X-CSRF-Token`, which ties them to a
//! check of the same link, as the consent form's token does; where a web-app
//! session cookie also rides, the API's CSRF layer checks the same header
//! against it. The check itself carries no such token (none exists yet), so
//! its exact path is exempt from that layer: the link token in its body is
//! what a forging page cannot hold.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_tronc::dates::Timestamp;
use pierre_auth::security::csrf::CsrfTokenManager;
use pierre_contremaitre::passkey_strings::{
    KEY_PASSKEY_ENROL_ADD, KEY_PASSKEY_ENROL_BACK_TO_SETTINGS, KEY_PASSKEY_ENROL_DONE_BODY,
    KEY_PASSKEY_ENROL_DONE_TITLE, KEY_PASSKEY_ENROL_FAILED, KEY_PASSKEY_ENROL_HOLD_NOTE,
    KEY_PASSKEY_ENROL_INTRO, KEY_PASSKEY_ENROL_INTRO_RECOVER, KEY_PASSKEY_ENROL_LINK_INVALID_BODY,
    KEY_PASSKEY_ENROL_LINK_INVALID_TITLE, KEY_PASSKEY_ENROL_NAME_LABEL, KEY_PASSKEY_ENROL_TITLE,
    KEY_PASSKEY_ENROL_UNAVAILABLE, KEY_PASSKEY_ENROL_UNSUPPORTED, KEY_PASSKEY_ENROL_WORKING,
};
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::html::{escape_html_attribute, HOSTED_PAGE_CSS};
use pierre_core::models::locale_from_accept_language;
use pierre_services::passkey_enrolment::{OpenedLink, PasskeyEnrolment};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::json;
use tracing::{error, warn};

/// The page an emailed link opens.
const ENROL_TEMPLATE: &str = include_str!("../templates/passkey_enrol.html");

/// The page shown when passkeys are off on this server.
const ERROR_TEMPLATE: &str = include_str!("../templates/passkey_enrol_error.html");

/// The page's ceremony script.
const PASSKEY_SCRIPT: &str = include_str!("../assets/passkey.js");

/// The header every passkey POST of the hosted pages carries its
/// synchronizer token in: this page's options and finish, and the consent
/// screen's approval options.
pub(crate) const CSRF_HEADER: &str = "x-csrf-token";

/// What the passkey enrolment pages need.
#[derive(Clone, Debug)]
pub struct PasskeyEnrolContext {
    /// Enrolment by emailed link; `None` where passkeys are off, and every
    /// route answers that they are not available. Shared with the server's
    /// other passkey routes and every request task
    pub enrolment: Option<Arc<PasskeyEnrolment>>,
    /// Mints and checks the page's synchronizer token; the server's one
    /// manager, shared with the consent screen and every request task
    pub csrf_manager: Arc<CsrfTokenManager>,
    /// The catalogue the page speaks from; the server's one registry,
    /// shared read-only by every request task
    pub strings: Arc<MessagingStringsRegistry>,
}

/// The passkey enrolment routes.
#[derive(Debug)]
pub struct PasskeyEnrolRoutes;

impl PasskeyEnrolRoutes {
    /// The page, its script and its three POSTs, with `context` as state.
    ///
    /// The paths are literals because the route scanner reads only literal
    /// paths. The page and check paths spell the service's `ENROL_PAGE_PATH`
    /// and `ENROL_CHECK_PATH`, which the emailed link and the script use. The
    /// passkey enrolment suite requests each path as written here.
    pub fn routes(context: PasskeyEnrolContext) -> Router {
        Router::new()
            .route(
                "/oauth2/passkey/enrol",
                get(handle_page).post(handle_finish),
            )
            .route("/oauth2/passkey/enrol/check", post(handle_check))
            .route("/oauth2/passkey/enrol/options", post(handle_options))
            .route("/oauth2/assets/passkey.js", get(handle_script))
            .with_state(context)
    }
}

/// Body of the check and options POSTs.
#[derive(Debug, Deserialize)]
struct LinkRequest {
    /// The link's token, read from the URL fragment by the page's script
    token: SecretString,
}

/// Body of `POST /oauth2/passkey/enrol`.
#[derive(Debug, Deserialize)]
struct FinishRequest {
    /// The link's token
    token: SecretString,
    /// The ceremony the options answered with
    ceremony_id: String,
    /// The browser's `PublicKeyCredential`, as JSON
    response: serde_json::Value,
    /// The name the athlete typed
    name: String,
}

/// `GET /oauth2/passkey/enrol`: the page, in the browser's language. It
/// carries no token and reads no query; the script checks the link.
async fn handle_page(State(context): State<PasskeyEnrolContext>, headers: HeaderMap) -> Response {
    let locale = locale_from_accept_language(
        headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|value| value.to_str().ok()),
    );
    let Some(enrolment) = context.enrolment.as_deref() else {
        let page = unavailable_html(&context.strings, locale);
        return private((StatusCode::SERVICE_UNAVAILABLE, Html(page)).into_response());
    };
    let page = enrol_page(&context.strings, locale, enrolment.settings_url());
    private((StatusCode::OK, Html(page)).into_response())
}

/// `POST /oauth2/passkey/enrol/check`: what the link opens, without
/// spending it, and the synchronizer token the next two POSTs carry.
async fn handle_check(
    State(context): State<PasskeyEnrolContext>,
    Json(request): Json<LinkRequest>,
) -> Result<Response, AppError> {
    let enrolment = available(&context)?;
    let opened = enrolment.open(request.token.expose_secret()).await?;
    let csrf_token = context
        .csrf_manager
        .generate_token(opened.user.id)
        .inspect_err(|e| {
            error!(user_id = %opened.user.id, error = %e, "Passkey page token could not be minted");
        })?;
    Ok(private(
        Json(json!({
            "csrf_token": csrf_token,
            "purpose": opened.purpose.as_str(),
        }))
        .into_response(),
    ))
}

/// `POST /oauth2/passkey/enrol/options`: check the link and the page's
/// token, then start the registration.
async fn handle_options(
    State(context): State<PasskeyEnrolContext>,
    headers: HeaderMap,
    Json(request): Json<LinkRequest>,
) -> Result<Response, AppError> {
    let enrolment = available(&context)?;
    let opened = checked_link(&context, enrolment, &headers, &request.token).await?;
    let challenge = enrolment.start(&opened, Timestamp::now()).await?;
    Ok(private(Json(challenge).into_response()))
}

/// `POST /oauth2/passkey/enrol`: check the page's token, then redeem the
/// link and finish the registration.
async fn handle_finish(
    State(context): State<PasskeyEnrolContext>,
    headers: HeaderMap,
    Json(request): Json<FinishRequest>,
) -> Result<Response, AppError> {
    let enrolment = available(&context)?;
    checked_link(&context, enrolment, &headers, &request.token).await?;
    let enrolled = enrolment
        .finish(
            request.token.expose_secret(),
            &request.ceremony_id,
            &request.response.to_string(),
            &request.name,
            Timestamp::now(),
        )
        .await?;
    Ok(private(
        Json(json!({
            "status": "added",
            "passkey_id": enrolled.passkey_id,
            "approves_after": enrolled.approves_after.to_rfc3339(),
        }))
        .into_response(),
    ))
}

/// `GET /oauth2/assets/passkey.js`: the ceremony script.
async fn handle_script() -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/javascript; charset=utf-8"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        PASSKEY_SCRIPT,
    )
        .into_response()
}

/// The enrolment service, or the refusal a server without passkeys answers.
fn available(context: &PasskeyEnrolContext) -> AppResult<&PasskeyEnrolment> {
    context.enrolment.as_deref().ok_or_else(|| {
        AppError::new(
            ErrorCode::ResourceUnavailable,
            "Passkeys are not available on this server",
        )
    })
}

/// The link `token` opens, once the synchronizer token in `headers` is
/// checked against the link's account.
async fn checked_link(
    context: &PasskeyEnrolContext,
    enrolment: &PasskeyEnrolment,
    headers: &HeaderMap,
    token: &SecretString,
) -> AppResult<OpenedLink> {
    let opened = enrolment.open(token.expose_secret()).await?;
    let csrf_token = headers
        .get(CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    context
        .csrf_manager
        .validate_token(csrf_token, opened.user.id)
        .inspect_err(|_| {
            warn!(user_id = %opened.user.id, "Passkey enrolment POST without the page's token");
        })?;
    Ok(opened)
}

/// `response`, never stored by a cache or sent on as a referrer: it serves,
/// or answers, a single-use link.
fn private(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

/// The page in `locale`. Both intros ride as data, and the script shows the
/// one the checked link is for.
fn enrol_page(strings: &MessagingStringsRegistry, locale: &str, settings_url: &str) -> String {
    let text = |key: &str| escape_html_attribute(&strings.get(key, locale));
    ENROL_TEMPLATE
        .replace("{{HOSTED_PAGE_CSS}}", HOSTED_PAGE_CSS)
        .replace("{{LANG}}", &escape_html_attribute(locale))
        .replace("{{T_TITLE}}", &text(KEY_PASSKEY_ENROL_TITLE))
        .replace("{{T_INTRO_ENROL}}", &text(KEY_PASSKEY_ENROL_INTRO))
        .replace(
            "{{T_INTRO_RECOVER}}",
            &text(KEY_PASSKEY_ENROL_INTRO_RECOVER),
        )
        .replace("{{T_HOLD_NOTE}}", &text(KEY_PASSKEY_ENROL_HOLD_NOTE))
        .replace("{{T_NAME_LABEL}}", &text(KEY_PASSKEY_ENROL_NAME_LABEL))
        .replace("{{T_ADD}}", &text(KEY_PASSKEY_ENROL_ADD))
        .replace("{{T_WORKING}}", &text(KEY_PASSKEY_ENROL_WORKING))
        .replace("{{T_FAILED}}", &text(KEY_PASSKEY_ENROL_FAILED))
        .replace("{{T_UNSUPPORTED}}", &text(KEY_PASSKEY_ENROL_UNSUPPORTED))
        .replace(
            "{{T_LINK_INVALID_TITLE}}",
            &text(KEY_PASSKEY_ENROL_LINK_INVALID_TITLE),
        )
        .replace(
            "{{T_LINK_INVALID_BODY}}",
            &text(KEY_PASSKEY_ENROL_LINK_INVALID_BODY),
        )
        .replace("{{T_DONE_TITLE}}", &text(KEY_PASSKEY_ENROL_DONE_TITLE))
        .replace("{{T_DONE_BODY}}", &text(KEY_PASSKEY_ENROL_DONE_BODY))
        .replace("{{T_SETTINGS}}", &text(KEY_PASSKEY_ENROL_BACK_TO_SETTINGS))
        .replace("{{SETTINGS_URL}}", &escape_html_attribute(settings_url))
}

/// The page a server without passkeys shows, in `locale`.
fn unavailable_html(strings: &MessagingStringsRegistry, locale: &str) -> String {
    let text = |key: &str| escape_html_attribute(&strings.get(key, locale));
    ERROR_TEMPLATE
        .replace("{{HOSTED_PAGE_CSS}}", HOSTED_PAGE_CSS)
        .replace("{{LANG}}", &escape_html_attribute(locale))
        .replace("{{T_TITLE}}", &text(KEY_PASSKEY_ENROL_LINK_INVALID_TITLE))
        .replace("{{T_BODY}}", &text(KEY_PASSKEY_ENROL_UNAVAILABLE))
        .replace("{{T_SETTINGS}}", &text(KEY_PASSKEY_ENROL_BACK_TO_SETTINGS))
        .replace("{{SETTINGS_URL}}", "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_pages_fill_every_placeholder_and_escape_the_way_out() {
        let strings = MessagingStringsRegistry::new();
        let page = enrol_page(
            &strings,
            "fr",
            "https://app.dravr.ai/#settings/account\"><x>",
        );
        assert!(!page.contains("{{"), "bug: a placeholder is left: {page}");
        assert!(
            page.contains(r#"<html lang="fr">"#),
            "bug: the page is not in the browser's language: {page}"
        );
        assert!(
            !page.contains("\"><x>"),
            "bug: the settings link is not escaped: {page}"
        );
        let unavailable = unavailable_html(&strings, "en");
        assert!(
            !unavailable.contains("{{"),
            "bug: a placeholder is left: {unavailable}"
        );
    }

    #[test]
    fn the_script_takes_the_token_from_the_fragment_and_clears_it() {
        // A parity check between two artefacts nothing in a Rust build joins:
        // the paths and header these routes serve and the browser script that
        // calls them, and the page that loads it. Running the script itself
        // takes a browser.
        for needle in [
            "location.hash",
            "history.replaceState",
            "/oauth2/passkey/enrol/check",
            "/oauth2/passkey/enrol/options",
            "'X-CSRF-Token'",
            "navigator.credentials.create",
        ] {
            assert!(
                PASSKEY_SCRIPT.contains(needle),
                "bug: passkey.js lacks {needle}"
            );
        }
        assert!(
            PASSKEY_SCRIPT
                .to_ascii_lowercase()
                .contains(&format!("'{CSRF_HEADER}'")),
            "bug: passkey.js sends the token in another header than {CSRF_HEADER}"
        );
        assert!(
            ENROL_TEMPLATE.contains("/oauth2/assets/passkey.js"),
            "bug: the enrol page does not load its script"
        );
        assert!(
            !ENROL_TEMPLATE.contains("TOKEN"),
            "bug: the page carries a token"
        );
    }
}
