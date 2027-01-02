// ABOUTME: Hosted session sign-in page for channel-initiated provider connection
// ABOUTME: Serves an HTML page that runs the full session sign-in state machine
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Hosted session sign-in for channel-initiated flows.
//!
//! This module implements the two public-facing pages the user sees when a
//! chat channel (Slack, Discord, Telegram, ...) hands them a login URL:
//!
//! - `GET /providers/signin?token=...` — renders the login page. The token
//!   query parameter is a provider link-token the messaging pipeline or the
//!   backfill notifier minted in-process. A browser that is not signed in to
//!   the account it names signs in first ([`crate::owner_proof`]), the link
//!   left unspent. The load burns it and embeds the sign-in session token it
//!   is exchanged for, so the page's client-side JS can call the existing
//!   `/api/providers/sciotte/*` API with
//!   `Authorization: Bearer <session>` while the burned link signs in to nothing.
//! - `GET /providers/signin/success` — confirmation page, auto-closes and can
//!   deep-link back to the originating channel. An OAuth the page fell back
//!   to returns here, and one that did not connect shows the error page.
//! - `POST /api/providers/signin/oauth-init` — the page's OAuth fallback: a
//!   form POST carrying the page's sign-in session, never in a URL.
//!
//! A failed sign-in on the page offers the Dravr sign-in extension where the
//! browser can run one (run it, or add it from its store), or says how to use
//! it on a computer where it cannot (carnet#2192), then the provider's OAuth
//! where the provider has one and a seat is free, with the retry kept
//! (carnet#1617). That OAuth start says the sign-in failed
//! (`sign_in_blocked`), so a dead grant is authorized instead of being sent
//! back here. This page is where every chat reconnect link and every dead
//! grant's OAuth start lands, so none of them dead-ends on a failed sign-in.
//!
//! The paths name no backend, since the athlete reads them in the address bar
//! (see [`pierre_middleware::provider_link_token::HOSTED_SIGNIN_PATH`]). The
//! earlier `/providers/sciotte/login` path is routed to the same login page
//! so links already sent keep opening. A link that cannot be served answers
//! with the error page in place.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, Uri};
use axum::response::{Html, IntoResponse, Response};
use axum::Form;
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_ERROR_INVALID_LINK, KEY_HOSTED_ERROR_LINK_ALREADY_OPENED,
    KEY_HOSTED_ERROR_MISSING_TOKEN, KEY_HOSTED_PICKER_OAUTH_RETRY,
};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::errors::AppError;
use pierre_providers::registry::global_registry;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use tracing::{info, warn};
use uuid::Uuid;

use crate::chat_return::{chat_return_signature, chat_url_for};
use crate::connect_hosted::{oauth_fallback, start_hosted_oauth, HostedOAuthStart};
use crate::connect_session::{admit_claims_holder, admit_owner, asked_for};
use crate::hosted_page::{locale_for_claims, success_page_locale, PageStrings};
use crate::oauth::compute_providers_status;
use crate::sciotte_hosted_templates;
use crate::short_link::preferred_locale;
use crate::AuthRoutesContext;
use pierre_core::constants::oauth_providers::offered_at_connect;
use pierre_middleware::provider_link_token::{
    mint_signin_session_token, verify_link_token, verify_signin_session_token,
    ProviderLinkTokenClaims,
};
use pierre_providers::backend_resolver;
use pierre_providers::sciotte_provider::SciotteTarget;
use pierre_services::provider_notice::asks_for_notice;

/// Default target platform when the caller does not specify one
const DEFAULT_TARGET: &str = "strava";

/// The provider a hosted-login link-token is minted for.
const LOGIN_TOKEN_PROVIDER: &str = "sciotte";

/// Query parameters for the hosted login page
#[derive(Debug, Deserialize)]
pub(crate) struct HostedLoginQuery {
    /// The signed link-token that authorizes this page to call
    /// `/api/providers/sciotte/*` on behalf of a user
    pub token: Option<SecretString>,
}

/// Query parameters for the hosted success page
#[derive(Debug, Deserialize)]
pub(crate) struct HostedSuccessQuery {
    /// Optional channel slug so the success page can show channel-specific
    /// follow-up text (e.g. "Return to Slack")
    pub channel: Option<String>,
    /// Target platform shown on the success page ("strava" / "garmin")
    pub target: Option<String>,
    /// The locale the login page was written in, so this page reads in it too.
    ///
    /// Absent or unsupported, the page follows the browser's `Accept-Language`.
    pub locale: Option<String>,
    /// `"false"` when the OAuth the page fell back to returns here without
    /// connecting; absent after a sign-in, and `"true"` after an OAuth that
    /// connected.
    pub success: Option<String>,
    /// The tenant whose bot the page's way back to the chat opens
    /// (carnet#2061); absent, the page offers no button.
    pub tenant: Option<String>,
    /// The server's signature over `tenant` and `channel`
    /// ([`crate::chat_return::chat_return_signature`]); without it, or with
    /// a wrong one, the page offers no button.
    pub chat_sig: Option<String>,
}

/// The hosted sign-in's OAuth fallback: a form POST to
/// `/api/providers/signin/oauth-init` carrying the page's sign-in session in
/// its body, never in a URL.
#[derive(Debug, Deserialize)]
pub(crate) struct SigninOAuthStartForm {
    /// The sign-in session the page carries.
    #[serde(default)]
    pub token: Option<SecretString>,
    /// The athlete ticked the provider's notice on the page.
    #[serde(default)]
    pub tos_consent: bool,
    /// The offered consents the athlete ticked, comma-separated.
    #[serde(default)]
    pub consents: Option<String>,
    /// The page's locale, so the page the consent returns to reads in it.
    #[serde(default)]
    pub locale: Option<String>,
}

/// The locale of the athlete `claims` names, or the browser's when the
/// subject is not a user id.
async fn claims_locale(
    resources: &AuthRoutesContext,
    claims: &ProviderLinkTokenClaims,
    headers: &HeaderMap,
) -> String {
    locale_for_claims(resources, claims)
        .await
        .unwrap_or_else(|| preferred_locale(headers).to_owned())
}

/// Validate the link-token, admit the athlete it names
/// ([`admit_claims_holder`]), exchange it for the page's sign-in session and
/// burn its nonce, returning the verified claims, the session token and the
/// masked address of the account, whose holder this browser is
/// ([`admit_owner`]); `uri` is the page asked for.
///
/// The session is minted before the burn, so a token that cannot be
/// exchanged (a connect token, which keeps its own picker) is refused with
/// its nonce left alone. The rejection is the rendered error page, boxed so
/// the `Err` side stays small.
async fn validate_and_burn_link_token(
    resources: &AuthRoutesContext,
    token: &str,
    headers: &HeaderMap,
    uri: &Uri,
) -> Result<(ProviderLinkTokenClaims, String, String), Box<Response>> {
    let claims = verify_link_token(token, &resources.admin_jwt_secret, LOGIN_TOKEN_PROVIDER)
        .map_err(|e| {
            warn!(error = %e, "Rejected hosted-login page: invalid link-token");
            // No verified user to ask: the browser's language.
            Box::new(render_error_response(
                resources,
                preferred_locale(headers),
                KEY_HOSTED_ERROR_INVALID_LINK,
            ))
        })?;

    // The page stands in for the athlete's chat: an account its channel link
    // would refuse is refused here, its link left unspent (carnet#1081).
    let strings = PageStrings::new(
        &resources.messaging_strings,
        claims_locale(resources, &claims, headers).await,
    );
    if let Err(message_key) = admit_claims_holder(resources, &claims).await {
        return Err(Box::new(render_error_response(
            resources,
            strings.locale(),
            message_key,
        )));
    }
    let Ok(user_id) = Uuid::parse_str(&claims.sub) else {
        return Err(Box::new(render_error_response(
            resources,
            strings.locale(),
            KEY_HOSTED_ERROR_INVALID_LINK,
        )));
    };

    let session = match mint_signin_session_token(&claims, &resources.admin_jwt_secret) {
        Ok(session) => session,
        Err(e) => {
            warn!(error = %e, "Hosted-login page: link not exchangeable for a sign-in session");
            return Err(Box::new(render_error_response(
                resources,
                strings.locale(),
                KEY_HOSTED_ERROR_INVALID_LINK,
            )));
        }
    };

    // Before the link is spent, so one that reached somebody else still opens
    // for the athlete it was sent to.
    let account = admit_owner(resources, headers, asked_for(uri), &strings, user_id).await?;

    // SECURITY: Burn the jti on the first page load so the URL can't be replayed.
    // The sign-in calls carry the session token this load mints, never the
    // link-token, so a copy of the URL signs in to nothing (carnet#1874).
    if let Err(e) = resources.nonce_store.burn(&claims.jti).await {
        warn!(jti = %claims.jti, error = %e, "Hosted-login page: link already consumed");
        return Err(Box::new(render_error_response(
            resources,
            strings.locale(),
            KEY_HOSTED_ERROR_LINK_ALREADY_OPENED,
        )));
    }

    Ok((claims, session, account))
}

/// GET `/providers/signin?token=...` (and the earlier `/providers/sciotte/login`)
///
/// Renders the hosted session sign-in page in the locale of the athlete the
/// link-token names. Validates the link-token up-front so a user with an
/// invalid/expired link sees the error page instead of a broken-looking form.
pub(crate) async fn handle_sciotte_hosted_login_page(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<HostedLoginQuery>,
) -> Response {
    let Some(token) = query.token.as_ref().map(ExposeSecret::expose_secret) else {
        return render_error_response(
            &resources,
            preferred_locale(&headers),
            KEY_HOSTED_ERROR_MISSING_TOKEN,
        );
    };

    let (claims, session, account) =
        match validate_and_burn_link_token(&resources, token, &headers, &uri).await {
            Ok(validated) => validated,
            Err(resp) => return *resp,
        };

    // Target is clamped server-side at mint time; re-validate on render in case of tampering.
    let target = backend_resolver::reconnect_target(&claims.tgt).unwrap_or(DEFAULT_TARGET);

    let locale = claims_locale(&resources, &claims, &headers).await;
    info!(
        user_id = %claims.sub,
        channel = %claims.channel,
        target = %target,
        locale = %locale,
        "Rendered hosted session sign-in page"
    );

    // A provider whose exposure notice is in force for this account asks for
    // it until the account has accepted its current version. An unreadable
    // acceptance asks again: the login refuses without it. Ids the token
    // cannot name leave the page to the login, which re-checks with its own,
    // and offer every box: asking twice costs a tap, never asking costs the
    // consent.
    let backend = SciotteTarget::from_target_param(target).provider_name();
    let ids = (Uuid::parse_str(&claims.sub), Uuid::parse_str(&claims.tid));
    let strings = PageStrings::new(&resources.messaging_strings, locale);
    let (consent_required, offer) = match ids {
        (Ok(user_id), Ok(tenant_id)) => (
            asks_for_notice(&resources.repos, tenant_id, user_id, backend).await,
            card_offer(&resources, user_id, tenant_id, strings.locale(), backend).await,
        ),
        _ => (
            false,
            CardOffer {
                consents: every_offered_box(backend),
                oauth_fallback: false,
            },
        ),
    };

    Html(sciotte_hosted_templates::render_login_page(
        &strings,
        &sciotte_hosted_templates::LoginPage {
            account: &account,
            link_token: &session,
            target,
            channel: &claims.channel,
            tenant: &claims.tid,
            chat_sig: &chat_return_signature(
                &resources.admin_jwt_secret,
                &claims.tid,
                &claims.channel,
            ),
            consent_required,
            consents: &offer.consents,
            oauth_fallback: offer.oauth_fallback,
        },
    ))
    .into_response()
}

/// What the athlete's card for the page's provider offers the sign-in.
struct CardOffer {
    /// The boxes a sign-in still offers, by key.
    consents: Vec<String>,
    /// A failed sign-in may fall back to the provider's OAuth
    /// ([`oauth_fallback`]).
    oauth_fallback: bool,
}

/// What a sign-in to `backend` still offers the athlete.
///
/// The `connect_consents` of the athlete's card for `backend`, as
/// `/api/providers` serves it, so the page and the app ask the same boxes:
/// none for a connected card (a reconnect asks nothing) or once every consent
/// it offers is given (carnet#1953); and whether the card's failed sign-in
/// falls back to its OAuth, by the picker's own rule. Cards that cannot be
/// read offer every box the connect offers and no OAuth.
async fn card_offer(
    resources: &AuthRoutesContext,
    user_id: Uuid,
    tenant_id: Uuid,
    locale: &str,
    backend: &str,
) -> CardOffer {
    match compute_providers_status(resources, user_id, Some(tenant_id), locale).await {
        Ok(status) => status
            .providers
            .into_iter()
            .find(|card| card.provider == backend)
            .map_or_else(
                || CardOffer {
                    consents: Vec::new(),
                    oauth_fallback: false,
                },
                |card| CardOffer {
                    oauth_fallback: oauth_fallback(&card),
                    consents: card.connect_consents.map_or_default(|offer| offer.keys),
                },
            ),
        Err(e) => {
            warn!(
                user_id = %user_id,
                backend,
                error = %e,
                "Hosted sign-in: could not read the athlete's cards; offering every box"
            );
            CardOffer {
                consents: every_offered_box(backend),
                oauth_fallback: false,
            }
        }
    }
}

/// The provider whose OAuth a hosted sign-in of `target` falls back to:
/// Strava's or Garmin's; `None` for a provider with no OAuth Pierre can call.
fn oauth_provider_of(target: &str) -> Option<&'static str> {
    match backend_resolver::reconnect_target(target)? {
        oauth_providers::STRAVA => Some(oauth_providers::STRAVA),
        oauth_providers::GARMIN => Some(oauth_providers::GARMIN),
        _ => None,
    }
}

/// POST `/api/providers/signin/oauth-init` — the hosted sign-in's OAuth
/// fallback, once its sign-in and the extension failed.
///
/// The page's sign-in session rides in the form body and is what authorizes
/// the start: a cross-site form cannot hold it, and a link-token, burned by
/// the page, is refused. It starts the OAuth of the provider the session was
/// minted for, only one Pierre can call, as a sign-in fallback
/// (`sign_in_blocked`) so a dead grant is authorized rather than sent back to
/// the sign-in that failed. The consent returns to the sign-in's success
/// page, which says so when it did not connect.
pub(crate) async fn handle_signin_oauth_start(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Form(form): Form<SigninOAuthStartForm>,
) -> Response {
    let token = form.token.as_ref().map_or("", ExposeSecret::expose_secret);
    let claims =
        match verify_signin_session_token(token, &resources.admin_jwt_secret, LOGIN_TOKEN_PROVIDER)
        {
            Ok(claims) => claims,
            Err(e) => {
                warn!(error = %e, "Hosted sign-in: OAuth start without a live sign-in session");
                return AppError::auth_invalid("This sign-in is no longer active").into_response();
            }
        };
    if let Err(message_key) = admit_claims_holder(&resources, &claims).await {
        let locale = claims_locale(&resources, &claims, &headers).await;
        return render_error_response(&resources, &locale, message_key);
    }
    let Some(provider) = oauth_provider_of(&claims.tgt) else {
        return AppError::invalid_input("This provider connects only by signing in")
            .into_response();
    };
    let locale = success_page_locale(form.locale.as_deref(), &headers).to_owned();
    let return_url = format!(
        "{}/providers/signin/success?channel={}&target={}&locale={}&tenant={}&chat_sig={}",
        resources.config.base_url.trim_end_matches('/'),
        urlencoding::encode(&claims.channel),
        urlencoding::encode(provider),
        urlencoding::encode(&locale),
        urlencoding::encode(&claims.tid),
        chat_return_signature(&resources.admin_jwt_secret, &claims.tid, &claims.channel),
    );
    start_hosted_oauth(
        &resources,
        &claims,
        HostedOAuthStart {
            provider,
            tos_consent: form.tos_consent,
            consents: form.consents.as_deref(),
            sign_in_blocked: true,
            return_url,
            back_without_seat: false,
        },
    )
    .await
}

/// Every box a connect to `backend` offers, by key.
fn every_offered_box(backend: &str) -> Vec<String> {
    offered_at_connect(backend).map(str::to_owned).collect()
}

/// GET `/providers/signin/success`
pub(crate) async fn handle_sciotte_hosted_success_page(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Query(query): Query<HostedSuccessQuery>,
) -> Response {
    let channel = query.channel.as_deref().unwrap_or("");
    let target = query.target.as_deref().unwrap_or(DEFAULT_TARGET);
    let locale = success_page_locale(query.locale.as_deref(), &headers);
    let strings = PageStrings::new(&resources.messaging_strings, locale);
    // The OAuth the sign-in fell back to came back without connecting.
    if query.success.as_deref() == Some("false") {
        let brand = backend_resolver::brand_name(&global_registry(), target).unwrap_or(target);
        return Html(sciotte_hosted_templates::render_error_page(
            &strings,
            &strings.render(KEY_HOSTED_PICKER_OAUTH_RETRY, &[brand]),
        ))
        .into_response();
    }
    let chat_url = chat_url_for(
        resources.chat_return.as_deref(),
        &resources.admin_jwt_secret,
        query.tenant.as_deref(),
        query.chat_sig.as_deref(),
        channel,
    )
    .await;
    Html(sciotte_hosted_templates::render_success_page(
        &strings,
        channel,
        target,
        chat_url.as_deref(),
    ))
    .into_response()
}

/// The link-error page in `locale`, worded by the catalogue's `message_key`.
fn render_error_response(
    resources: &AuthRoutesContext,
    locale: &str,
    message_key: &str,
) -> Response {
    let strings = PageStrings::new(&resources.messaging_strings, locale);
    Html(sciotte_hosted_templates::render_error_page(
        &strings,
        &strings.get(message_key),
    ))
    .into_response()
}
