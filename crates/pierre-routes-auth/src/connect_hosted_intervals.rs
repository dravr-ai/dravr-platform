// ABOUTME: Hosted Intervals.icu page reached from the chat connect picker, authed by its connect session
// ABOUTME: GET offers the authorization and the API-key form; POST validates a key live, stores it, and redirects
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Channel-initiated hosted **Intervals.icu connect page**.
//!
//! Intervals.icu links two ways: an athlete authorizes Dravr (OAuth), and a
//! coach pastes their athlete id + personal API key, the only credential that
//! reads the athletes they coach. The picker's card opens this page, which
//! offers both:
//!
//! 1. `GET /providers/connect/intervals_icu` opens from the picker's connect
//!    session cookie ([`crate::connect_session`]), which outlives a mistyped
//!    key, and renders the page: the authorization first, a form POST of the
//!    session to the picker's OAuth start, while a client resolves for this
//!    athlete (`authorizing_client_resolves`); then the two key fields, with
//!    the session in a hidden field. With no client the key form is all the
//!    page offers. The boxes the athlete ticked on the picker (`?consents=`,
//!    comma-separated) ride both forms in a hidden `consents` field.
//! 2. `POST /providers/connect/intervals_icu` (form-encoded `token`, the
//!    session, `athlete_id`, `api_key`, `consents`) verifies the session
//!    again, then records the ticked boxes and links the account
//!    through [`link_intervals_icu_account`] — the same validation and
//!    encrypted per-tenant storage the web/mobile Settings form reaches through
//!    `POST /api/providers/intervals_icu/link-credentials`. On success it
//!    303-redirects to the shared connect success page; on a rejected pair it
//!    re-renders the form with the reason, keeping the athlete id and never the
//!    key.
//!
//! The form, its labels and every reason it shows are written in the locale
//! of the athlete the session names, from the dravr-contremaitre catalogue —
//! the same keys the web and mobile Intervals.icu dialog reads for the field
//! names and for where to find them.
//!
//! Identity (`user_id` + `tenant_id`) comes from the signed session, never
//! from the form fields. The session is also what makes the POST unforgeable cross-site: an
//! HTML form cannot send the `X-CSRF-Token` header, so the path is listed in
//! `pierre_middleware::csrf`'s exemptions, as the OAuth consent form is.

use secrecy::ExposeSecret;
use std::fmt;

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use axum::Form;
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_ERROR_INVALID_LINK, KEY_HOSTED_ERROR_LINK_ALREADY_OPENED,
    KEY_HOSTED_ERROR_MALFORMED_LINK, KEY_HOSTED_ERROR_MISSING_TOKEN,
    KEY_HOSTED_INTERVALS_API_KEY_REQUIRED, KEY_HOSTED_INTERVALS_ATHLETE_ID_REQUIRED,
    KEY_HOSTED_INTERVALS_REJECTED, KEY_HOSTED_INTERVALS_SAVE_FAILED,
    KEY_HOSTED_INTERVALS_TOMBSTONED, KEY_HOSTED_INTERVALS_UNAVAILABLE,
};
use pierre_core::constants::oauth::{offered_at_connect, INTERVALS_ICU};
use pierre_core::errors::AppError;
use pierre_middleware::provider_link_token::ProviderLinkTokenClaims;
use serde::Deserialize;
use tracing::{error, info, warn};
use urlencoding::encode;
use uuid::Uuid;

use crate::chat_return::chat_return_signature;
use crate::connect_hosted_templates::{self, IntervalsIcuPage};
use crate::connect_session::{
    admit_link_holder, admit_owner, asked_for, session_from_cookie, session_from_token,
};
use crate::hosted_page::{locale_for_reader, PageStrings};
use crate::intervals_icu::{link_intervals_icu_account, IntervalsLinkError};
use crate::oauth::authorizing_client_resolves;
use crate::oauth_start::query_consents;
use crate::short_link::preferred_locale;
use crate::AuthRoutesContext;

/// Query parameters for the hosted Intervals.icu page.
#[derive(Debug, Deserialize)]
pub(crate) struct IntervalsPageQuery {
    /// The picker page id: which of the browser's connect session cookies
    /// the page reads. No credential.
    pub p: Option<String>,
    /// The boxes the athlete ticked on the picker's consents phase,
    /// comma-separated.
    #[serde(default)]
    pub consents: Option<String>,
}

/// The form the hosted Intervals.icu page posts.
#[derive(Deserialize)]
pub(crate) struct IntervalsIcuConnectForm {
    /// The connect session the page carries in its hidden field.
    #[serde(default)]
    pub token: String,
    /// Athlete id (e.g. `i123456`).
    #[serde(default)]
    pub athlete_id: String,
    /// Personal API key — secret, never logged nor rendered back.
    #[serde(default)]
    pub api_key: String,
    /// The offered consents the athlete ticked on the picker, comma-separated
    /// ([`pierre_services::provider_notice::record_connect_consents`]).
    #[serde(default)]
    pub consents: Option<String>,
}

impl fmt::Debug for IntervalsIcuConnectForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntervalsIcuConnectForm")
            .field("athlete_id", &self.athlete_id)
            .field("api_key", &"<redacted>")
            .field("consents", &self.consents)
            .finish_non_exhaustive()
    }
}

/// The ticked boxes a page carries forward, from the comma-separated
/// `consents` it was given: only those a connect to Intervals.icu offers. The
/// page writes back nothing else; the submit still refuses a key a crafted
/// form sends ([`link_intervals_icu_account`]).
fn offered_consents(consents: Option<&str>) -> Vec<String> {
    query_consents(consents)
        .into_iter()
        .filter(|key| offered_at_connect(INTERVALS_ICU).any(|offered| offered == key))
        .collect()
}

/// The user and tenant a verified connect token names.
struct ConnectIdentity {
    user_id: Uuid,
    tenant_id: Uuid,
    channel: String,
    /// The picker page the session belongs to, which the Back link returns to.
    page_id: String,
}

impl ConnectIdentity {
    /// The locale this athlete reads on the channel the link was sent to.
    async fn locale(&self, resources: &AuthRoutesContext) -> String {
        locale_for_reader(resources, self.user_id, Some(self.tenant_id), &self.channel).await
    }

    /// Whether the page offers this athlete the Intervals.icu authorization:
    /// an OAuth start would find a client to run under. A failed read offers
    /// only the key form, which needs no client.
    async fn offers_authorize(&self, resources: &AuthRoutesContext) -> bool {
        authorizing_client_resolves(resources, self.user_id, self.tenant_id, INTERVALS_ICU)
            .await
            .unwrap_or_else(|e| {
                warn!(
                    user_id = %self.user_id,
                    error = %e,
                    "Hosted Intervals.icu page: could not resolve the OAuth client, offering the API key only"
                );
                false
            })
    }
}

/// Verify a connect session token and read its identity, or the catalogue
/// key of the message the athlete is shown instead.
fn connect_identity(
    resources: &AuthRoutesContext,
    token: &str,
) -> Result<ConnectIdentity, &'static str> {
    if token.is_empty() {
        return Err(KEY_HOSTED_ERROR_MISSING_TOKEN);
    }
    let claims = session_from_token(resources, token)
        .map_err(|e| {
            warn!(error = %e, "Rejected hosted Intervals.icu form: no live connect session");
            KEY_HOSTED_ERROR_INVALID_LINK
        })?
        .claims;
    identity_of(&claims)
}

/// The identity a verified connect session names, or the catalogue key of a
/// malformed one.
fn identity_of(claims: &ProviderLinkTokenClaims) -> Result<ConnectIdentity, &'static str> {
    let (Ok(user_id), Ok(tenant_id)) = (Uuid::parse_str(&claims.sub), Uuid::parse_str(&claims.tid))
    else {
        return Err(KEY_HOSTED_ERROR_MALFORMED_LINK);
    };
    Ok(ConnectIdentity {
        user_id,
        tenant_id,
        channel: claims.channel.clone(),
        page_id: claims.jti.clone(),
    })
}

/// The link-error page for a token that names no user, in the browser's
/// language.
fn link_error_page(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    message_key: &str,
) -> String {
    let strings = PageStrings::new(&resources.messaging_strings, preferred_locale(headers));
    connect_hosted_templates::render_connect_error_page(&strings, message_key)
}

/// GET `/providers/connect/intervals_icu` — the authorization and the
/// API-key form, opened from the connect session cookie of the picker page
/// `?p=` names.
pub(crate) async fn handle_intervals_icu_form_page(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<IntervalsPageQuery>,
) -> Response {
    let session = query
        .p
        .as_deref()
        .and_then(|page_id| session_from_cookie(&resources, &headers, page_id));
    let Some(session) = session else {
        let message_key = if query.p.is_some() {
            KEY_HOSTED_ERROR_LINK_ALREADY_OPENED
        } else {
            KEY_HOSTED_ERROR_MISSING_TOKEN
        };
        return Html(link_error_page(&resources, &headers, message_key)).into_response();
    };
    let admitted = match identity_of(&session.claims) {
        Ok(identity) => admit_link_holder(&resources, identity.user_id)
            .await
            .map(|()| identity),
        Err(message_key) => Err(message_key),
    };
    match admitted {
        Ok(identity) => {
            let strings = PageStrings::new(
                &resources.messaging_strings,
                identity.locale(&resources).await,
            );
            let account = match admit_owner(
                &resources,
                &headers,
                asked_for(&uri),
                &strings,
                identity.user_id,
            )
            .await
            {
                Ok(account) => account,
                Err(page) => return *page,
            };
            let offers_authorize = identity.offers_authorize(&resources).await;
            info!(
                user_id = %identity.user_id,
                channel = %identity.channel,
                locale = strings.locale(),
                offers_authorize,
                "Rendered hosted Intervals.icu connect form"
            );
            let consents = offered_consents(query.consents.as_deref());
            let page = IntervalsIcuPage {
                account: &account,
                link_token: session.token.expose_secret(),
                page_id: &identity.page_id,
                channel: &identity.channel,
                consents: &consents,
            };
            (
                [(header::CACHE_CONTROL, "no-store")],
                Html(connect_hosted_templates::render_intervals_icu_form(
                    &strings,
                    &page,
                    offers_authorize,
                    "",
                    "",
                )),
            )
                .into_response()
        }
        Err(message_key) => {
            Html(link_error_page(&resources, &headers, message_key)).into_response()
        }
    }
}

/// POST `/providers/connect/intervals_icu` — validate, store, and redirect.
pub(crate) async fn handle_intervals_icu_form_submit(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Form(form): Form<IntervalsIcuConnectForm>,
) -> Response {
    let admitted = match connect_identity(&resources, &form.token) {
        Ok(identity) => admit_link_holder(&resources, identity.user_id)
            .await
            .map(|()| identity),
        Err(message_key) => Err(message_key),
    };
    let identity = match admitted {
        Ok(identity) => identity,
        Err(message_key) => {
            return (
                StatusCode::UNAUTHORIZED,
                Html(link_error_page(&resources, &headers, message_key)),
            )
                .into_response();
        }
    };

    // The answer writes the form again, so it is held to what opened it: a
    // browser that is not the account's signs in, and starts from a fresh form.
    let strings = PageStrings::new(
        &resources.messaging_strings,
        identity.locale(&resources).await,
    );
    let form_page = format!(
        "/providers/connect/intervals_icu?p={}",
        encode(&identity.page_id)
    );
    let account =
        match admit_owner(&resources, &headers, form_page, &strings, identity.user_id).await {
            Ok(account) => account,
            Err(page) => return *page,
        };

    match link_intervals_icu_account(
        &resources,
        identity.user_id,
        identity.tenant_id,
        &form.athlete_id,
        &form.api_key,
        &query_consents(form.consents.as_deref()),
    )
    .await
    {
        Ok(_) => {
            info!(
                user_id = %identity.user_id,
                channel = %identity.channel,
                "Hosted connect: Intervals.icu linked"
            );
            // The athlete's locale rides along so the success page is written
            // in it too; the token never goes into a URL (carnet#1874).
            let location = format!(
                "/providers/connect/success?channel={}&target={}&locale={}&tenant={}&chat_sig={}",
                encode(&identity.channel),
                INTERVALS_ICU,
                encode(strings.locale()),
                identity.tenant_id,
                chat_return_signature(
                    &resources.admin_jwt_secret,
                    &identity.tenant_id.to_string(),
                    &identity.channel,
                ),
            );
            (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response()
        }
        Err(e) => refused_form(&resources, &strings, &account, &form, &identity, e).await,
    }
}

/// The catalogue key wording why a link attempt failed, and the error the
/// response takes its status from.
fn refusal(e: IntervalsLinkError) -> (&'static str, AppError) {
    let key = match &e {
        IntervalsLinkError::MissingAthleteId => KEY_HOSTED_INTERVALS_ATHLETE_ID_REQUIRED,
        IntervalsLinkError::MissingApiKey => KEY_HOSTED_INTERVALS_API_KEY_REQUIRED,
        IntervalsLinkError::Unavailable(_) => KEY_HOSTED_INTERVALS_UNAVAILABLE,
        // The account belonged to a deleted Dravr account: clearing that is
        // a signed-in choice the app offers, not one this link-token page can
        // make, so the page sends the athlete there.
        IntervalsLinkError::Tombstoned(_) => KEY_HOSTED_INTERVALS_TOMBSTONED,
        // A store that failed is the server's own fault; credentials the
        // provider would not take are the athlete's to fix, as a rejection is.
        IntervalsLinkError::Storage(error) if error.is_server_fault() => {
            KEY_HOSTED_INTERVALS_SAVE_FAILED
        }
        IntervalsLinkError::Rejected(_) | IntervalsLinkError::Storage(_) => {
            KEY_HOSTED_INTERVALS_REJECTED
        }
    };
    (key, e.into())
}

/// The form again, in the athlete's locale, with the reason a link attempt
/// failed and the athlete id refilled — never the key — at the status the
/// failure carries.
async fn refused_form(
    resources: &AuthRoutesContext,
    strings: &PageStrings<'_>,
    account: &str,
    form: &IntervalsIcuConnectForm,
    identity: &ConnectIdentity,
    e: IntervalsLinkError,
) -> Response {
    let (message_key, e) = refusal(e);
    if e.is_server_fault() {
        error!(user_id = %identity.user_id, error = %e, "Hosted connect: Intervals.icu link failed");
    } else {
        warn!(user_id = %identity.user_id, error = %e, "Hosted connect: Intervals.icu credentials refused");
    }
    let status = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
    let offers_authorize = identity.offers_authorize(resources).await;
    let consents = offered_consents(form.consents.as_deref());
    let page = IntervalsIcuPage {
        account,
        link_token: &form.token,
        page_id: &identity.page_id,
        channel: &identity.channel,
        consents: &consents,
    };
    (
        status,
        // The form embeds the session again: kept out of every cache, as its
        // first render is.
        [(header::CACHE_CONTROL, "no-store")],
        Html(connect_hosted_templates::render_intervals_icu_form(
            strings,
            &page,
            offers_authorize,
            form.athlete_id.trim(),
            &strings.get(message_key),
        )),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::errors::ErrorCode;

    #[test]
    fn a_tombstoned_account_is_worded_as_one_to_start_fresh_with_in_the_app() {
        let (key, error) = refusal(IntervalsLinkError::Tombstoned(AppError::new(
            ErrorCode::ResourceLocked,
            "tombstoned",
        )));
        assert_eq!(key, KEY_HOSTED_INTERVALS_TOMBSTONED);
        assert_eq!(error.http_status(), 409);
    }

    #[test]
    fn an_unavailable_provider_keeps_the_unavailable_wording() {
        let (key, _) = refusal(IntervalsLinkError::Unavailable("no client".to_owned()));
        assert_eq!(key, KEY_HOSTED_INTERVALS_UNAVAILABLE);
    }
}
