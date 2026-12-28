// ABOUTME: Decides whether an OAuth callback may store its grant for the Dravr account that started the connect
// ABOUTME: The starter's signed-in browser passes; a browser with no session is asked first; another account's is refused
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Whose browser finishes a connect (carnet#2197).
//!
//! A connect's `state` names the Dravr account that started it, and the
//! provider's `code` names the account that approved it. Nothing in either
//! says the same person did both, so [`hold_for_starter`] decides before the
//! code is exchanged:
//!
//! - a browser signed in to Dravr as the starter finishes the connect;
//! - a browser with no Dravr session is shown which Dravr account the
//!   connection goes to, and finishes only once that is confirmed. The iPhone
//!   app's sign-in sheet, a link opened from a chat and an MCP client all
//!   arrive this way;
//! - a browser signed in to Dravr as another account is refused, and told how
//!   to go on when both accounts are the reader's.
//!
//! Holding a callback spends nothing: the state stays live, the code is not
//! sent to the provider, and no grant is stored. The confirmation asks the
//! reader; it cannot verify the answer.

use std::collections::HashMap;
use std::fmt;

use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use dravr_tronc::dates::Timestamp;
use pierre_auth::security::cookies::{auth_cookie_name, get_cookie_value};
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_CONNECT_CONFIRM_BODY, KEY_HOSTED_CONNECT_CONFIRM_CANCEL,
    KEY_HOSTED_CONNECT_CONFIRM_CONNECT, KEY_HOSTED_CONNECT_CONFIRM_OTHER_ACCOUNT,
    KEY_HOSTED_CONNECT_CONFIRM_TITLE, KEY_HOSTED_ERROR_HEADING,
};
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_core::errors::AppError;
use pierre_core::html::{escape_html_attribute, oauth_error_page, with_hosted_page_css};
use pierre_middleware::redaction::mask_email_for_display;
use serde::Deserialize;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::short_link::preferred_locale;
use crate::AuthRoutesContext;

/// The confirmation page, embedded at compile time.
const CONFIRM_TEMPLATE: &str = include_str!("../templates/connect_confirm.html");

/// Where a fitness provider's confirmation is posted.
pub const CONNECT_CONFIRM_PATH: &str = "/api/oauth/connect/confirm";

/// What the page's connect button sends as its `decision`.
const DECISION_CONNECT: &str = "connect";

/// The `error` a declined confirmation finishes the callback with, as a
/// provider names a declined consent.
const DECLINED: &str = "access_denied";

/// A callback whose code has not been exchanged.
pub struct PendingConnect<'a> {
    /// The provider the state was stored under.
    pub provider: &'a str,
    /// The provider's name, as the page writes it.
    pub label: &'a str,
    /// The callback's `state`.
    pub state: &'a str,
    /// The callback's authorization code.
    pub code: &'a str,
    /// The path the confirmation is posted to.
    pub confirm_path: &'a str,
    /// Whether the reader has confirmed already.
    pub confirmed: bool,
}

impl fmt::Debug for PendingConnect<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingConnect")
            .field("provider", &self.provider)
            .field("label", &self.label)
            .field("state", &"[REDACTED]")
            .field("code", &"[REDACTED]")
            .field("confirm_path", &self.confirm_path)
            .field("confirmed", &self.confirmed)
            .finish()
    }
}

/// The form the confirmation page posts.
#[derive(Deserialize)]
pub struct ConnectConfirmForm {
    /// The provider the state was stored under.
    pub provider: String,
    state: String,
    code: String,
    decision: String,
}

impl fmt::Debug for ConnectConfirmForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectConfirmForm")
            .field("provider", &self.provider)
            .field("state", &"[REDACTED]")
            .field("code", &"[REDACTED]")
            .field("decision", &self.decision)
            .finish()
    }
}

impl ConnectConfirmForm {
    /// The callback query this answer stands for: the provider's own when the
    /// reader confirmed, a declined authorization otherwise.
    #[must_use]
    pub fn into_callback_params(self) -> HashMap<String, String> {
        let answer = if self.decision == DECISION_CONNECT {
            ("code".to_owned(), self.code)
        } else {
            ("error".to_owned(), DECLINED.to_owned())
        };
        HashMap::from([("state".to_owned(), self.state), answer])
    }
}

/// The page to answer a callback with instead of finishing it, or `None` when
/// it may finish.
///
/// A state that is unknown, spent or expired is `None`: redeeming it refuses
/// it, in the caller's own words.
///
/// # Errors
///
/// Returns an error when the state or an account cannot be read, when the
/// session is an admin's support session, and when the catalogue lacks the
/// page's words. The caller stores nothing on any of them.
pub async fn hold_for_starter(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    pending: &PendingConnect<'_>,
) -> Result<Option<Response>, AppError> {
    let live = resources
        .repos
        .oauth_client_state
        .find_live_oauth_client_state(pending.state, pending.provider, Timestamp::now())
        .await?;
    let Some(starter) = live.and_then(|row| row.user_id) else {
        return Ok(None);
    };
    let page = Page {
        strings: &resources.messaging_strings,
        locale: preferred_locale(headers),
    };
    match signed_in_account(resources, headers).await? {
        Some(account) if account == starter => Ok(None),
        Some(account) => {
            warn!(
                provider = pending.provider,
                "Refused a connect finished in a browser signed in as another account"
            );
            let reader = masked_email(resources, account).await?;
            let owner = masked_email(resources, starter).await?;
            page.other_account(&reader, &owner).map(Some)
        }
        None if pending.confirmed => Ok(None),
        None => {
            info!(
                provider = pending.provider,
                "Asking which account a connect goes to before finishing it"
            );
            let owner = masked_email(resources, starter).await?;
            page.confirm(pending, &owner).map(Some)
        }
    }
}

/// The account the browser's Dravr session is signed in as, `None` when it
/// carries none that authenticates: the callback is then confirmed, never
/// finished unasked.
async fn signed_in_account(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
) -> Result<Option<Uuid>, AppError> {
    if get_cookie_value(headers, &auth_cookie_name()).is_none() {
        return Ok(None);
    }
    match resources
        .auth_middleware
        .authenticate_request_with_headers(headers)
        .await
    {
        Ok(auth) => {
            // The grant outlives an admin's support session (carnet#1634).
            auth.refuse_impersonation(
                resources.repos.admin_audit.as_ref(),
                "finish a provider's OAuth connection",
            )
            .await?;
            Ok(Some(auth.user_id))
        }
        Err(e) => {
            debug!(error = %e, "The callback's session does not authenticate");
            Ok(None)
        }
    }
}

/// `user_id`'s email as the page may show it to whoever is reading.
async fn masked_email(resources: &AuthRoutesContext, user_id: Uuid) -> Result<String, AppError> {
    let user = resources
        .repos
        .users
        .get_global(user_id)
        .await?
        .ok_or_else(|| AppError::not_found("account"))?;
    Ok(mask_email_for_display(&user.email))
}

/// The pages' words, in the language the browser asks for: the reader may not
/// be the athlete whose preference is stored.
struct Page<'a> {
    strings: &'a MessagingStringsRegistry,
    locale: &'static str,
}

impl Page<'_> {
    /// The text of `key` with its slots filled, escaped. A text the catalogue
    /// lacks is an error: a page that does not say what it asks is not shown.
    fn text(&self, key: &str, args: &[&str]) -> Result<String, AppError> {
        let text = self.strings.render(key, self.locale, args);
        if text.trim().is_empty() {
            return Err(AppError::internal(format!(
                "The string catalogue has no text for {key}"
            )));
        }
        Ok(escape_html_attribute(&text))
    }

    /// The page asking whether the connection goes to `owner`.
    fn confirm(&self, pending: &PendingConnect<'_>, owner: &str) -> Result<Response, AppError> {
        // Request values go in last, so one that spells a placeholder is
        // never expanded.
        let html = with_hosted_page_css(CONFIRM_TEMPLATE)
            .replace("{{LANG}}", self.locale)
            .replace("{{ACTION}}", pending.confirm_path)
            .replace(
                "{{T_TITLE}}",
                &self.text(KEY_HOSTED_CONNECT_CONFIRM_TITLE, &[pending.label])?,
            )
            .replace(
                "{{T_BODY}}",
                &self.text(KEY_HOSTED_CONNECT_CONFIRM_BODY, &[pending.label, owner])?,
            )
            .replace(
                "{{T_CONNECT}}",
                &self.text(KEY_HOSTED_CONNECT_CONFIRM_CONNECT, &[])?,
            )
            .replace(
                "{{T_CANCEL}}",
                &self.text(KEY_HOSTED_CONNECT_CONFIRM_CANCEL, &[])?,
            )
            .replace("{{PROVIDER}}", &escape_html_attribute(pending.provider))
            .replace("{{STATE}}", &escape_html_attribute(pending.state))
            .replace("{{CODE}}", &escape_html_attribute(pending.code));
        Ok(uncached(StatusCode::OK, html))
    }

    /// The page telling `reader` that the connection was started by `owner`.
    fn other_account(&self, reader: &str, owner: &str) -> Result<Response, AppError> {
        let html = oauth_error_page(
            self.locale,
            &self.text(KEY_HOSTED_ERROR_HEADING, &[])?,
            &self.text(KEY_HOSTED_CONNECT_CONFIRM_OTHER_ACCOUNT, &[reader, owner])?,
        );
        Ok(uncached(StatusCode::FORBIDDEN, html))
    }
}

/// `html`, kept out of every cache: the confirmation carries a live code.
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

    fn form(decision: &str) -> ConnectConfirmForm {
        ConnectConfirmForm {
            provider: "strava".to_owned(),
            state: "sentinel-state-7f3a".to_owned(),
            code: "sentinel-code-7f3a".to_owned(),
            decision: decision.to_owned(),
        }
    }

    #[test]
    fn only_the_connect_button_carries_the_code_on() {
        let params = form(DECISION_CONNECT).into_callback_params();
        assert_eq!(
            params.get("code").map(String::as_str),
            Some("sentinel-code-7f3a"),
            "bug: the connect button drops the code"
        );
        for other in ["cancel", "", "CONNECT"] {
            let params = form(other).into_callback_params();
            assert!(!params.contains_key("code"), "bug: {other:?} connects");
            assert_eq!(
                params.get("error").map(String::as_str),
                Some(DECLINED),
                "bug: {other:?} is not reported as declined"
            );
        }
    }

    #[test]
    fn neither_the_form_nor_the_pending_connect_prints_its_state_or_code() {
        let pending = PendingConnect {
            provider: "strava",
            label: "Strava",
            state: "sentinel-state-7f3a",
            code: "sentinel-code-7f3a",
            confirm_path: CONNECT_CONFIRM_PATH,
            confirmed: false,
        };
        for printed in [
            format!("{pending:?}"),
            format!("{:?}", form(DECISION_CONNECT)),
        ] {
            assert!(!printed.contains("sentinel"), "{printed}");
        }
    }
}
