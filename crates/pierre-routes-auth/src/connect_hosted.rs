// ABOUTME: Hosted connect picker for channel-initiated provider connection (OAuth + session sign-in)
// ABOUTME: Generalizes the hosted session sign-in bridge into a provider picker authed by a connect link-token
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Channel-initiated hosted **connect picker**.
//!
//! The platform's own messaging pipeline mints a generic connect link-token
//! ([`pierre_middleware::provider_link_token::mint_connect_link_token`]) and
//! hands the user a `/providers/connect?token=...` URL. This page:
//!
//! 1. Opens the link once ([`crate::connect_session`]), in a browser whose
//!    holder is signed in to the athlete's account: any other is asked to sign
//!    in first, the link left unspent (carnet#2197). The first open burns the
//!    connect token, stores a connect session in an `HttpOnly` cookie and
//!    redirects to `/providers/connect` with no token. A refresh, the return
//!    from a provider's consent and the Back links re-render from that
//!    cookie, so the athlete can try one provider, fail, and try another
//!    while a copy of the link opens nothing (carnet#1881).
//! 2. Renders the provider cards, computed from the SAME
//!    [`crate::oauth::compute_providers_status`] the web/mobile onboarding uses,
//!    so a card signs in with the account first by the admin's default order
//!    and is OAuth-first only under the OAuth-first order while seats remain.
//!    Any failed sign-in offers the Dravr sign-in extension where the browser
//!    can run one, or says how to use it on a computer where it cannot
//!    (carnet#2192), then the provider's OAuth while a seat is free, with a
//!    retry kept (carnet#1617). A refused grant goes back to the picker with a
//!    retry, Strava's with its credential fallback.
//! 3. Routes the user's choice to the session sign-in credential state machine
//!    (`/api/providers/sciotte/*`, with the session as its bearer), the
//!    session-authed OAuth start (a form POST to
//!    `/api/providers/connect/oauth-init`), or — for Intervals.icu,
//!    which an athlete authorizes and a coach links with an API key — the
//!    hosted Intervals.icu page (`/providers/connect/intervals_icu`,
//!    [`crate::connect_hosted_intervals`]), which offers both.
//! 4. Under a card whose provider's own export this server imports through
//!    the hosted import page, offers "Have an export? Import it": that page
//!    (`/providers/connect/import?source=…`, [`crate::connect_hosted_import`]),
//!    opened from the same session. After a grant whose history is not in
//!    (Garmin), the page asks how to bring it in: sign in once, import the
//!    export, or not now.
//!
//! Every page is written in the locale of the athlete the session names
//! ([`crate::hosted_page`]), from the dravr-contremaitre catalogue. A page
//! with no verifiable session follows the browser's `Accept-Language`.
//!
//! Passwords and OAuth consent happen here over TLS — never in the chat
//! transcript. Identity (`user_id` + `tenant_id`) comes from the signed token,
//! so the resulting connection is stored under the user's own tenant.

use secrecy::{ExposeSecret, SecretString};
use std::fmt::Display;

use crate::sciotte_hosted_templates::{exposure_notice, ExposureNotice};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use axum::Form;
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_ERROR_LINK_ALREADY_OPENED, KEY_HOSTED_ERROR_LOAD_FAILED,
    KEY_HOSTED_ERROR_MALFORMED_LINK, KEY_HOSTED_ERROR_MISSING_TOKEN,
    KEY_HOSTED_ERROR_NOTICE_REQUIRED, KEY_HOSTED_ERROR_OAUTH_START_FAILED,
};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};
use urlencoding::encode;

use pierre_auth::dto::auth::{HistoryState, ProviderStatus};
use pierre_core::constants::oauth::INTERVALS_ICU;
use pierre_core::errors::AppError;
use pierre_core::models::TenantId;
use pierre_middleware::provider_link_token::ProviderLinkTokenClaims;
use pierre_providers::backend_resolver;
use pierre_providers::sciotte_provider::SciotteTarget;
use pierre_services::oauth_flow::{AuthUrlOptions, OAuthService};
use uuid::Uuid;

use crate::card_seats::require_garmin_seat;
use crate::chat_return::{chat_return_signature, chat_url_for};
use crate::connect_hosted_import::hosted_import_source;
use crate::connect_hosted_templates;
use crate::connect_session::{
    admit_claims_holder, admit_link_holder, admit_owner, asked_for, open_connect_link,
    redirect_without_token, session_from_cookie, session_from_token, with_session_cookie,
    ClosedLink, ConnectSession, RefusedLink,
};
use crate::dead_grant::dead_grant_sign_in_url;
use crate::hosted_page::{locale_for_claims, locale_for_reader, success_page_locale, PageStrings};
use crate::oauth::compute_providers_status;
use crate::oauth_start::{query_consents, require_oauth_start_notice};
use crate::short_link::preferred_locale;
use crate::AuthRoutesContext;

/// Catalogue cards the connect picker does not offer: the synthetic providers
/// are out of the messaging connect scope. A raw card a mirror covers
/// (`strava`, `garmin`) is never served by the catalogue.
const HIDDEN_FROM_PICKER: &[&str] = &["synthetic", "synthetic_sleep"];

/// Query parameters for the hosted connect page.
#[derive(Debug, Deserialize)]
pub(crate) struct ConnectPageQuery {
    /// The signed connect link-token of a first open, which the page burns
    /// and redirects away from. Absent, the page opens from the session
    /// cookie of page `p`.
    pub token: Option<SecretString>,
    /// The page id: which of the browser's connect session cookies the page
    /// reads ([`crate::connect_session`]). No credential.
    pub p: Option<String>,
    /// The provider an OAuth round trip comes back from.
    pub provider: Option<String>,
    /// Whether that round trip connected it (`"true"`).
    pub success: Option<String>,
    /// The provider's refusal, when it did not.
    pub error: Option<String>,
    /// The chat the picker was opened from, for the success page an OAuth
    /// round trip shows in a browser holding no session (carnet#2061).
    pub channel: Option<String>,
    /// The tenant whose bot that success page's way back to the chat opens.
    pub tenant: Option<String>,
    /// The server's signature over `tenant` and `channel`
    /// ([`crate::chat_return::chat_return_signature`]).
    pub chat_sig: Option<String>,
}

impl ConnectPageQuery {
    /// The OAuth result parameters, as query pairs to keep across the
    /// redirect that drops the token (`&…` each, or empty).
    fn oauth_result_query(&self) -> String {
        [
            ("provider", &self.provider),
            ("success", &self.success),
            ("error", &self.error),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.as_ref().map(|v| format!("&{key}={}", encode(v))))
        .collect()
    }
}

/// Query parameters of a chat-sent OAuth start
/// (`oauth-init/{provider}?token=…`).
#[derive(Debug, Deserialize)]
pub(crate) struct ConnectOAuthInitQuery {
    /// The connect link-token the chat link carries, burned on this open.
    pub token: Option<SecretString>,
    /// The athlete ticked the provider's notice on the picker (WHOOP's owner
    /// authorization) before this start.
    #[serde(default)]
    pub tos_consent: bool,
    /// The offered consents the athlete ticked on the picker (Garmin's AI use
    /// and workout transfer), comma-separated.
    #[serde(default)]
    pub consents: Option<String>,
}

/// The picker's OAuth start: a form POST to `/api/providers/connect/oauth-init`
/// carrying the connect session in its body, never in a URL.
#[derive(Debug, Deserialize)]
pub(crate) struct ConnectOAuthStartForm {
    /// The connect session the picker page carries.
    #[serde(default)]
    pub token: Option<SecretString>,
    /// The provider whose authorization starts.
    #[serde(default)]
    pub provider: String,
    /// The athlete ticked the provider's notice on the picker.
    #[serde(default)]
    pub tos_consent: bool,
    /// The offered consents the athlete ticked, comma-separated.
    #[serde(default)]
    pub consents: Option<String>,
    /// The athlete's sign-in for this provider failed on the picker, so this
    /// start is its fallback: it authorizes even a dead grant instead of
    /// turning it back into that sign-in (carnet#1667).
    #[serde(default)]
    pub sign_in_blocked: bool,
}

/// Query parameters for the connect success page.
#[derive(Debug, Deserialize)]
pub(crate) struct ConnectSuccessQuery {
    /// Originating channel slug (for "return to {channel}" copy).
    pub channel: Option<String>,
    /// Provider/target label shown on the success page.
    pub target: Option<String>,
    /// The locale the picker was written in, so this page reads in the same
    /// language. Absent or unsupported, the page follows the browser's
    /// `Accept-Language`.
    pub locale: Option<String>,
    /// The tenant whose bot the page's way back to the chat opens
    /// (carnet#2061); absent, the page offers no button.
    pub tenant: Option<String>,
    /// The server's signature over `tenant` and `channel`
    /// ([`crate::chat_return::chat_return_signature`]); without it, or with
    /// a wrong one, the page offers no button.
    pub chat_sig: Option<String>,
}

/// The card kind whose click opens the credential form. The page script
/// branches only on `"oauth"` and `"api_key"` and runs the credential form for
/// any other kind, so the value is free to name no backend: it ships to the
/// athlete's browser in the page source.
const CREDENTIALS_KIND: &str = "credentials";

/// One selectable card on the hosted picker. Serialized into the page so its JS
/// can route a click to the OAuth or session sign-in sub-flow, or to the card's own
/// hosted form.
#[derive(Debug, Serialize)]
struct ConnectProviderCard {
    /// Provider id passed to `oauth-init` (OAuth kind) or used for routing.
    provider: String,
    /// User-facing label (e.g. "Strava", "Garmin", "WHOOP").
    display_name: String,
    /// The line under the label, in the user's locale, as `/api/providers`
    /// serves it.
    description: String,
    /// Already connected — the card is shown disabled, unless its history
    /// is still to bring in. A sign-in card whose serving connection needs a
    /// reconnect reads as not connected, so picking it signs in again: the
    /// hosted sign-in is how a dead session or a dead grant reconnects
    /// (carnet#1494).
    connected: bool,
    /// Where the card's past workouts stand, as `/api/providers` serves its
    /// `history.state`: `needed` and `incomplete` keep a connected card
    /// pickable when `history_sign_in`, which opens that sign-in, and a grant
    /// the page just came back from opens it at once when `needed`;
    /// `importing` shows the card disabled while the copy runs (carnet#1472).
    history_state: HistoryState,
    /// The card's usr/pwd login copies its history once: the one-time
    /// sign-in a card whose history is still to bring in opens.
    history_sign_in: bool,
    /// The hosted import page for the provider's own export, by its source,
    /// where this server imports it there. It opens from the session cookie.
    #[serde(skip_serializing_if = "Option::is_none")]
    archive_url: Option<String>,
    /// "oauth" (full-page redirect to consent), [`CREDENTIALS_KIND`] (the
    /// credential form: the athlete's own username and password) or
    /// "`api_key`" (the hosted Intervals.icu API-key form). The Intervals.icu
    /// card is "oauth" while its authorization is offered, and opens its
    /// hosted page either way.
    kind: &'static str,
    /// Session sign-in target ("strava" / "garmin" / "trainingpeaks" / "coros"), or
    /// `intervals_icu` for the Intervals.icu card whichever its kind; empty
    /// for the other OAuth cards.
    target: String,
    /// The page must show the provider's notice, with a required checkbox,
    /// before the credentials form (TrainingPeaks and COROS) or before the
    /// OAuth redirect (WHOOP), until accepted.
    consent_required: bool,
    /// The provider's notice in the user's locale, which the page fills its
    /// notice block with when the card is picked. Absent for a provider with
    /// none.
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<ExposureNotice>,
    /// Where picking the card navigates, for a card whose flow is a hosted
    /// page of its own (the Intervals.icu page, with its authorization and
    /// its API-key form): a same-origin path, opened from the session cookie.
    /// Absent for the other OAuth cards and the session sign-in cards, whose flows the
    /// picker page runs itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    form_url: Option<String>,
    /// What the provider's own login asks for: `"username"` (TrainingPeaks),
    /// `"email_or_username"` (Garmin) or `"email"`. Read by the page for
    /// session sign-in cards only.
    login_identifier: &'static str,
    /// The card's account sign-in, to connect or to reconnect, goes first
    /// while an OAuth seat is free (the admin's sign-in-first connect order):
    /// a failed sign-in offers the provider's OAuth for `target` after the
    /// sign-in extension step, so no browser dead-ends (carnet#1477,
    /// carnet#1617). Where no extension can run, the page says why the
    /// sign-in failed and how to use the extension on a computer
    /// (carnet#2192), and offers the OAuth beside the retry.
    oauth_fallback: bool,
    /// The boxes a connect to this card still offers without requiring them,
    /// by key, as `/api/providers` serves its `connect_consents`: Garmin's AI
    /// use and workout transfer (carnet#1157, carnet#1390), or Garmin's AI
    /// use alone at a card relaying Garmin recordings (carnet#1953), less any
    /// consent the athlete has given. Empty for a connected card. The page
    /// shows them unticked before the card's OAuth start, credentials or
    /// hosted form, and sends the ticked ones with it.
    consents: Vec<String>,
    /// The boxes are about the Garmin recordings the card's service relays,
    /// so the page shows the block worded for that service (its `target`).
    consents_as_relay: bool,
}

/// A card's served `connect_consents`: the keys still offered (empty when
/// none), and whether they are worded for the card's relay.
fn served_consents(p: &ProviderStatus) -> (Vec<String>, bool) {
    p.connect_consents
        .as_ref()
        .map_or_default(|offer| (offer.keys.clone(), offer.as_relay))
}

/// Whether a card's sign-in falls back to its provider's OAuth: a card that
/// connects (not connected) or reconnects (connected, needing a reconnect)
/// and recommends the sign-in (`mirror`) with seats still free, which a
/// reconnect always does and a new connection does under the sign-in-first
/// order. A connected card copying its history has nothing to fall back to.
/// The hosted sign-in page reads the same rule.
pub(crate) fn oauth_fallback(p: &ProviderStatus) -> bool {
    (!p.connected || p.needs_reauth)
        && p.recommended_backend.as_deref() == Some("mirror")
        && p.seats_left.is_some_and(|left| left > 0)
}

/// Map the provider catalogue into the picker's cards, applying the web
/// onboarding OAuth-first decision tree. `strings` words each card's notice
/// and description in the page's locale.
async fn build_connect_providers(
    resources: &AuthRoutesContext,
    strings: &PageStrings<'_>,
    user_id: Uuid,
    tenant_id: Option<Uuid>,
    session: &ConnectSession,
) -> Result<Vec<ConnectProviderCard>, AppError> {
    let status = compute_providers_status(resources, user_id, tenant_id, strings.locale()).await?;
    let history = |p: &ProviderStatus| CardHistory {
        state: p.history.state,
        sign_in: p.history.sign_in_target.is_some() && p.history.state == HistoryState::Needed,
        archive_url: p
            .history
            .archive_source
            .as_deref()
            .and_then(|source| hosted_import_url(resources, session, source)),
    };

    // The `sciotte` card already counts a native Strava OAuth grant as
    // connected (`card_is_connected`), so a user connected either way never
    // sees "Strava — Authorize" and a needless re-consent.
    let mut cards = Vec::new();

    for p in status.providers {
        let provider_name = p.provider.clone();
        if HIDDEN_FROM_PICKER.contains(&provider_name.as_str()) {
            continue;
        }
        let (consents, consents_as_relay) = served_consents(&p);
        match provider_name.as_str() {
            // Strava card: the account sign-in, or its OAuth while shared-app
            // seats remain under the admin's OAuth-first order
            // (`recommended_backend`). Mirrors ProviderConnectionCards /
            // OnboardingConnectScreen.
            "sciotte" => {
                let oauth_first = p.recommended_backend.as_deref() == Some("oauth");
                let history = history(&p);
                let fallback = oauth_fallback(&p);
                cards.push(ConnectProviderCard {
                    provider: if oauth_first {
                        "strava".to_owned()
                    } else {
                        "sciotte".to_owned()
                    },
                    display_name: p.display_name,
                    description: p.description,
                    connected: p.connected && !p.needs_reauth,
                    history_state: history.state,
                    history_sign_in: history.sign_in,
                    archive_url: history.archive_url,
                    kind: if oauth_first {
                        "oauth"
                    } else {
                        CREDENTIALS_KIND
                    },
                    target: "strava".to_owned(),
                    consent_required: p.consent_required,
                    notice: exposure_notice(strings, "strava"),
                    form_url: None,
                    login_identifier: "email",
                    oauth_fallback: fallback,
                    consents,
                    consents_as_relay,
                });
            }
            // Garmin: the Strava card's decision, against the Developer
            // Program client's seats (carnet#1155). TrainingPeaks and COROS: always
            // the credential flow — neither has an OAuth backend Pierre can
            // call. The login identifier stays the credential form's, which
            // the page opens for the same target when the OAuth start fails.
            "sciotte_garmin" | "sciotte_trainingpeaks" | "sciotte_coros" => {
                if let Some(target) = backend_resolver::hosted_login_target(&provider_name) {
                    let oauth_first = p.recommended_backend.as_deref() == Some("oauth");
                    let history = history(&p);
                    let fallback = oauth_fallback(&p);
                    cards.push(ConnectProviderCard {
                        provider: if oauth_first {
                            target.to_owned()
                        } else {
                            provider_name.clone()
                        },
                        display_name: p.display_name,
                        description: p.description,
                        connected: p.connected && !p.needs_reauth,
                        history_state: history.state,
                        history_sign_in: history.sign_in,
                        archive_url: history.archive_url,
                        kind: if oauth_first {
                            "oauth"
                        } else {
                            CREDENTIALS_KIND
                        },
                        target: target.to_owned(),
                        consent_required: p.consent_required,
                        notice: exposure_notice(strings, target),
                        form_url: None,
                        login_identifier: SciotteTarget::from_target_param(target)
                            .login_identifier()
                            .as_str(),
                        oauth_fallback: fallback,
                        consents,
                        consents_as_relay,
                    });
                }
            }
            // Intervals.icu: its hosted page offers the athlete's
            // authorization while a client resolves for it, and keeps the
            // API-key form a coach links with. With no client, the key form
            // is the only way in and the card says so.
            INTERVALS_ICU => cards.push(ConnectProviderCard {
                kind: if p.requires_oauth && !p.own_app_required {
                    "oauth"
                } else {
                    "api_key"
                },
                provider: p.provider,
                display_name: p.display_name,
                description: p.description,
                connected: p.connected,
                history_state: p.history.state,
                history_sign_in: false,
                archive_url: None,
                target: INTERVALS_ICU.to_owned(),
                consent_required: false,
                notice: None,
                form_url: Some(session.page_url(&format!("/providers/connect/{INTERVALS_ICU}"))),
                login_identifier: "email",
                oauth_fallback: false,
                consents,
                consents_as_relay,
            }),
            // Any remaining OAuth provider (WHOOP, and future keepers).
            _ if p.requires_oauth => cards.push(ConnectProviderCard {
                history_state: p.history.state,
                history_sign_in: false,
                archive_url: history(&p).archive_url,
                provider: p.provider,
                display_name: p.display_name,
                description: p.description,
                connected: p.connected,
                kind: "oauth",
                target: String::new(),
                consent_required: p.consent_required,
                notice: exposure_notice(strings, &provider_name),
                form_url: None,
                login_identifier: "email",
                oauth_fallback: false,
                consents,
                consents_as_relay,
            }),
            // Neither OAuth nor session sign-in (e.g. synthetic): not offered in chat.
            _ => {}
        }
    }
    Ok(cards)
}

/// What a picker card carries of its provider card's `history`.
struct CardHistory {
    state: HistoryState,
    sign_in: bool,
    archive_url: Option<String>,
}

/// The hosted import page for `source` when this server imports that
/// source there ([`hosted_import_source`]); else `None`.
fn hosted_import_url(
    resources: &AuthRoutesContext,
    session: &ConnectSession,
    source: &str,
) -> Option<String> {
    let source = hosted_import_source(resources, source)?;
    Some(format!(
        "{}&source={}",
        session.page_url("/providers/connect/import"),
        encode(source)
    ))
}

/// The link-error page in `locale`, worded by the catalogue's `message_key`.
fn error_page(resources: &AuthRoutesContext, locale: &str, message_key: &str) -> Response {
    let strings = PageStrings::new(&resources.messaging_strings, locale);
    Html(connect_hosted_templates::render_connect_error_page(
        &strings,
        message_key,
    ))
    .into_response()
}

/// The page a refused connect link shows: worded in the athlete's locale
/// when the link verified, else in the browser's.
pub(crate) async fn refused_link_page(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    refused: RefusedLink,
) -> Response {
    let locale = match refused.claims.as_ref() {
        Some(claims) => locale_for_claims(resources, claims).await,
        None => None,
    }
    .unwrap_or_else(|| preferred_locale(headers).to_owned());
    error_page(resources, &locale, refused.message_key)
}

/// GET `/providers/connect` — the hosted provider picker.
///
/// Opened with `?token=` (the chat link), it burns the connect token and
/// redirects to itself without it, storing the session cookie; opened
/// without one, it renders from that cookie. An OAuth round trip that comes
/// back to a browser holding no session (the provider's app handed the
/// return to another browser) still shows its success: the connection is
/// stored by the callback, whichever browser it returns to.
pub(crate) async fn handle_connect_hosted_page(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<ConnectPageQuery>,
) -> Response {
    if let Some(token) = query.token.as_ref().map(ExposeSecret::expose_secret) {
        return match open_connect_link(&resources, &headers, asked_for(&uri), token).await {
            Ok(opened) => {
                let location = format!(
                    "{}{}",
                    opened.session.page_url("/providers/connect"),
                    query.oauth_result_query()
                );
                redirect_without_token(&location, opened)
            }
            Err(ClosedLink::AwaitsOwner(sign_in)) => *sign_in,
            Err(ClosedLink::Refused(refused)) => {
                refused_link_page(&resources, &headers, refused).await
            }
        };
    }

    let session = query
        .p
        .as_deref()
        .and_then(|page_id| session_from_cookie(&resources, &headers, page_id));
    let Some(session) = session else {
        if query.success.as_deref() == Some("true") {
            let strings =
                PageStrings::new(&resources.messaging_strings, preferred_locale(&headers));
            let channel = query.channel.as_deref().unwrap_or("");
            let chat_url = chat_url_for(
                resources.chat_return.as_deref(),
                &resources.admin_jwt_secret,
                query.tenant.as_deref(),
                query.chat_sig.as_deref(),
                channel,
            )
            .await;
            return Html(connect_hosted_templates::render_connect_success_page(
                &strings,
                channel,
                query.provider.as_deref().unwrap_or(""),
                chat_url.as_deref(),
            ))
            .into_response();
        }
        // A page id with no session behind it in this browser: the link was
        // opened in another browser, or its session ended.
        let message_key = if query.p.is_some() {
            KEY_HOSTED_ERROR_LINK_ALREADY_OPENED
        } else {
            KEY_HOSTED_ERROR_MISSING_TOKEN
        };
        return error_page(&resources, preferred_locale(&headers), message_key);
    };
    render_picker(&resources, &headers, asked_for(&uri), &session).await
}

/// The picker at `path` for `session`, its cards drawn from the athlete's
/// connections.
async fn render_picker(
    resources: &AuthRoutesContext,
    headers: &HeaderMap,
    path: String,
    session: &ConnectSession,
) -> Response {
    let claims = &session.claims;
    let Ok(user_id) = Uuid::parse_str(&claims.sub) else {
        return error_page(
            resources,
            preferred_locale(headers),
            KEY_HOSTED_ERROR_MALFORMED_LINK,
        );
    };

    // The session names the link's tenant; one it cannot parse asks for no
    // notice, as a session without a tenant does.
    let tenant_id = Uuid::parse_str(&claims.tid).ok();

    // The page is written in the stored locale of the athlete the session
    // names, on the channel it names — resolved, never read from the request.
    let locale = locale_for_reader(resources, user_id, tenant_id, &claims.channel).await;
    let strings = PageStrings::new(&resources.messaging_strings, locale);
    // A session outlives a status change or a Terms bump: the picker is
    // drawn only for an athlete who may still be served (carnet#1081).
    if let Err(message_key) = admit_link_holder(resources, user_id).await {
        return error_page(resources, strings.locale(), message_key);
    }
    let account = match admit_owner(resources, headers, path, &strings, user_id).await {
        Ok(account) => account,
        Err(page) => return *page,
    };
    let cards = build_connect_providers(resources, &strings, user_id, tenant_id, session)
        .await
        .and_then(|cards| {
            let json = serde_json::to_value(&cards)
                .map_err(|e| AppError::internal(format!("provider cards are not JSON: {e}")))?;
            Ok((cards.len(), json))
        });
    let (card_count, providers) = match cards {
        Ok(cards) => cards,
        Err(e) => {
            warn!(user_id = %user_id, error = %e, "Could not read the user's connections for the hosted connect picker");
            return error_page(resources, strings.locale(), KEY_HOSTED_ERROR_LOAD_FAILED);
        }
    };

    info!(
        user_id = %claims.sub,
        channel = %claims.channel,
        providers = card_count,
        locale = strings.locale(),
        "Rendered hosted connect picker"
    );

    (
        [(header::CACHE_CONTROL, "no-store")],
        Html(connect_hosted_templates::render_connect_page(
            &strings,
            &account,
            session.token.expose_secret(),
            &claims.channel,
            (
                &claims.tid,
                &chat_return_signature(&resources.admin_jwt_secret, &claims.tid, &claims.channel),
            ),
            &providers,
        )),
    )
        .into_response()
}

/// GET `/api/providers/connect/oauth-init/{provider}?token=...` — a
/// chat-sent OAuth start (the reconnect notice's link).
///
/// The open burns the connect token and stores the session cookie, as the
/// picker's first open does, so the provider's consent returns to a picker
/// that renders from it. The same link opened again in the same browser
/// resumes that session.
pub(crate) async fn handle_connect_oauth_init(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    uri: Uri,
    Path(provider): Path<String>,
    Query(query): Query<ConnectOAuthInitQuery>,
) -> Response {
    let Some(token) = query.token.as_ref().map(ExposeSecret::expose_secret) else {
        return AppError::auth_invalid("Missing connect token").into_response();
    };
    let opened = match open_connect_link(&resources, &headers, asked_for(&uri), token).await {
        Ok(opened) => opened,
        Err(ClosedLink::AwaitsOwner(sign_in)) => return *sign_in,
        Err(ClosedLink::Refused(refused)) => {
            let mut page = refused_link_page(&resources, &headers, refused).await;
            *page.status_mut() = StatusCode::UNAUTHORIZED;
            return page;
        }
    };
    let claims = &opened.session.claims;
    let response = start_hosted_oauth(
        &resources,
        claims,
        HostedOAuthStart {
            provider: &provider,
            tos_consent: query.tos_consent,
            consents: query.consents.as_deref(),
            sign_in_blocked: false,
            return_url: picker_return_url(&resources, claims),
            back_without_seat: true,
        },
    )
    .await;
    with_session_cookie(response, opened.set_cookie)
}

/// POST `/api/providers/connect/oauth-init` — the picker's OAuth start.
///
/// The connect session rides in the form body, never in a URL, and is what
/// authorizes the start: a cross-site form cannot hold it.
pub(crate) async fn handle_connect_oauth_start(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Form(form): Form<ConnectOAuthStartForm>,
) -> Response {
    let token = form.token.as_ref().map_or("", ExposeSecret::expose_secret);
    let session = match session_from_token(&resources, token) {
        Ok(session) => session,
        Err(e) => {
            warn!(error = %e, provider = %form.provider, "Hosted connect: OAuth start without a live session");
            return e.into_response();
        }
    };
    let claims = &session.claims;
    if let Err(message_key) = admit_claims_holder(&resources, claims).await {
        let refused = RefusedLink {
            message_key,
            claims: Some(Box::new(claims.clone())),
        };
        return refused_link_page(&resources, &headers, refused).await;
    }
    start_hosted_oauth(
        &resources,
        claims,
        HostedOAuthStart {
            provider: &form.provider,
            tos_consent: form.tos_consent,
            consents: form.consents.as_deref(),
            sign_in_blocked: form.sign_in_blocked,
            return_url: picker_return_url(&resources, claims),
            back_without_seat: true,
        },
    )
    .await
}

/// The picker a provider's consent returns to: THIS hosted picker rather
/// than the SPA. On success the picker shows its success page or the history
/// step, and on failure it offers the retry (Strava, its credential
/// fallback) — so a channel user is never stranded on the SPA's "Connection
/// Failed" page. The picker renders from the session cookie its page id
/// names, so the URL carries no token (carnet#1881), and a cookie another
/// site set beside it is never read; the callback validates it against the
/// redirect allowlist (same origin as `base_url`) before honoring it.
fn picker_return_url(resources: &AuthRoutesContext, claims: &ProviderLinkTokenClaims) -> String {
    format!(
        "{}/providers/connect?p={}&channel={}&tenant={}&chat_sig={}",
        resources.config.base_url.trim_end_matches('/'),
        encode(&claims.jti),
        encode(&claims.channel),
        encode(&claims.tid),
        chat_return_signature(&resources.admin_jwt_secret, &claims.tid, &claims.channel),
    )
}

/// One OAuth start from a hosted page: the picker's or the hosted sign-in's.
pub(crate) struct HostedOAuthStart<'a> {
    /// The provider whose authorization starts.
    pub provider: &'a str,
    /// The athlete ticked the provider's notice on the page.
    pub tos_consent: bool,
    /// The offered consents the athlete ticked, comma-separated.
    pub consents: Option<&'a str>,
    /// The athlete's sign-in failed on the page and this start is its
    /// fallback ([`dead_grant_sign_in_url`]).
    pub sign_in_blocked: bool,
    /// Where the provider's consent returns.
    pub return_url: String,
    /// A Garmin client with no seat left sends the browser back to
    /// `return_url` (the picker, which then offers the sign-in) rather than
    /// to the start-failed page.
    pub back_without_seat: bool,
}

/// Start `start.provider`'s OAuth for the athlete `claims` names.
///
/// Recovers `user_id` + `tenant_id` from the claims (no app session cookie),
/// applies the provider's notice precondition (`tos_consent` carries the
/// acceptance the page took), mints the authorize URL via the shared
/// [`OAuthService`], and 302-redirects the browser to the provider's consent
/// screen. The provider's callback completes the exchange, in a browser that
/// signed in to that athlete's account ([`crate::owner_proof`]).
pub(crate) async fn start_hosted_oauth(
    resources: &AuthRoutesContext,
    claims: &ProviderLinkTokenClaims,
    start: HostedOAuthStart<'_>,
) -> Response {
    let HostedOAuthStart {
        provider,
        tos_consent,
        consents,
        sign_in_blocked,
        return_url,
        back_without_seat,
    } = start;
    let (Ok(user_id), Ok(tenant_uuid)) =
        (Uuid::parse_str(&claims.sub), Uuid::parse_str(&claims.tid))
    else {
        return AppError::auth_invalid("Connect token has malformed identity claims")
            .into_response();
    };
    let tenant_id = TenantId::from_uuid(tenant_uuid);

    // A dead grant reconnects through its hosted sign-in (carnet#1494),
    // however the page was reached, unless that sign-in is what just failed
    // (carnet#1667): then this start is its fallback.
    match dead_grant_sign_in_url(
        resources,
        user_id,
        tenant_id,
        provider,
        &claims.channel,
        sign_in_blocked,
    )
    .await
    {
        Ok(Some(sign_in)) => {
            return (StatusCode::FOUND, [(header::LOCATION, sign_in)]).into_response();
        }
        Ok(None) => {}
        Err(e) => return e.into_response(),
    }

    // The picker shows the provider's notice before this redirect; a start
    // without its acceptance goes back to the picker rather than on to the
    // provider.
    if let Err(e) = require_oauth_start_notice(
        resources,
        user_id,
        tenant_id,
        provider,
        tos_consent,
        &query_consents(consents),
    )
    .await
    {
        warn!(provider = %provider, user_id = %user_id, error = %e, "Hosted connect: OAuth start refused");
        let locale =
            locale_for_reader(resources, user_id, Some(tenant_uuid), &claims.channel).await;
        return error_page(resources, &locale, KEY_HOSTED_ERROR_NOTICE_REQUIRED);
    }

    if let Some(back) =
        back_to_picker_without_garmin_seat(resources, user_id, tenant_id, provider, &return_url)
            .await
    {
        if back_without_seat {
            return back;
        }
        let locale =
            locale_for_reader(resources, user_id, Some(tenant_uuid), &claims.channel).await;
        return error_page(resources, &locale, KEY_HOSTED_ERROR_OAUTH_START_FAILED);
    }

    let oauth_service = OAuthService::new(resources.data.clone(), resources.config.clone());

    match oauth_service
        .get_auth_url(
            user_id,
            tenant_id,
            provider,
            AuthUrlOptions {
                return_redirect: Some(&return_url),
            },
        )
        .await
    {
        Ok(auth_response) => {
            info!(provider = %provider, user_id = %user_id, "Hosted connect: OAuth URL issued");
            (
                StatusCode::FOUND,
                [(header::LOCATION, auth_response.authorization_url)],
            )
                .into_response()
        }
        Err(e) => {
            log_oauth_init_failure(provider, &user_id, &e);
            let locale =
                locale_for_reader(resources, user_id, Some(tenant_uuid), &claims.channel).await;
            error_page(resources, &locale, KEY_HOSTED_ERROR_OAUTH_START_FAILED)
        }
    }
}

/// The redirect back to the picker at `picker_url` when Garmin's client has
/// no seat left for this athlete, else `None`.
///
/// The client may have filled since the picker drew its card. Going back to
/// the picker, which now offers the usr/pwd connection on the same card,
/// replaces an OAuth flow Garmin would refuse.
async fn back_to_picker_without_garmin_seat(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    picker_url: &str,
) -> Option<Response> {
    let refused = require_garmin_seat(resources, user_id, tenant_id, provider)
        .await
        .err()?;
    info!(provider = %provider, user_id = %user_id, error = %refused, "Hosted connect: no Garmin seat, back to the picker");
    Some(
        (
            StatusCode::FOUND,
            [(header::LOCATION, picker_url.to_owned())],
        )
            .into_response(),
    )
}

/// Log a hosted-connect OAuth start that failed, at the level its cause
/// deserves.
///
/// `{provider}` is the caller's path segment: naming one that does not exist,
/// or has no OAuth, is refused, not a fault.
fn log_oauth_init_failure(provider: &str, user_id: &dyn Display, e: &AppError) {
    if e.is_server_fault() {
        error!(provider = %provider, user_id = %user_id, error = %e, "Hosted connect: OAuth init failed");
    } else {
        warn!(provider = %provider, user_id = %user_id, error = %e, "Hosted connect: OAuth init refused");
    }
}

/// GET `/providers/connect/success` — shown after a successful connection.
///
/// The picker and the Intervals.icu form send the page's locale along, so
/// this page reads in the same language.
pub(crate) async fn handle_connect_hosted_success_page(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Query(query): Query<ConnectSuccessQuery>,
) -> Response {
    let channel = query.channel.as_deref().unwrap_or("");
    let target = query.target.as_deref().unwrap_or("");
    let locale = success_page_locale(query.locale.as_deref(), &headers);
    let strings = PageStrings::new(&resources.messaging_strings, locale);
    let chat_url = chat_url_for(
        resources.chat_return.as_deref(),
        &resources.admin_jwt_secret,
        query.tenant.as_deref(),
        query.chat_sig.as_deref(),
        channel,
    )
    .await;
    Html(connect_hosted_templates::render_connect_success_page(
        &strings,
        channel,
        target,
        chat_url.as_deref(),
    ))
    .into_response()
}
