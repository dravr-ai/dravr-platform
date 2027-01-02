// ABOUTME: The hosted accept page of the OAuth sign-in: an account created since the gate that owes the terms, privacy and 16+ acceptance meets it before any code
// ABOUTME: Its own page and form, so the consent screen's text and version are untouched; the form proves its synchronizer token (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The legal interstitial of `/oauth2/authorize`.
//!
//! Signed in, and before the request is answered with a code or a consent
//! screen, an account that owes an acceptance of the Terms of Service and
//! the Privacy Policy
//! ([`pierre_database::repositories::LegalAcceptanceRepository::outstanding_legal`])
//! is shown this page instead,
//! whichever client asked: Dravr's own apps included. The iOS app and every
//! MCP client sign in through here, so it is where an account they create
//! (or one whose acceptance is out of date) accepts. An account that existed
//! before the gate ([`AccountOrigin::Existing`]) is never held here: it goes
//! on to the code or the consent screen while it owes (`ChefFamille`,
//! 2026-12-14).
//!
//! The form posts to `/oauth2/legal-accept` with the authorization request's
//! fields and a synchronizer token bound to the signed-in account, as the
//! consent form does: a page on another origin cannot read the token, so it
//! cannot post an acceptance in the person's name. It also carries the
//! versions the page showed: a page rendered before a version moved is shown
//! again with the current ones. The acceptance is
//! recorded from `hosted_gate`, then the browser is sent back to
//! `/oauth2/authorize` with the same request, which now proceeds.
//!
//! The page is not the consent screen: the consent screen's version is a
//! digest of its own catalogue lines, and a line added to it would re-ask
//! every grant.

use std::collections::HashMap;
use std::net::IpAddr;

use axum::{
    extract::{Form, State},
    http::HeaderMap,
    response::{Html, IntoResponse, Redirect, Response},
};
use pierre_auth::oauth2_server::first_party::{MOBILE_CLIENT_ID, WEB_CLIENT_ID};
use pierre_auth::oauth2_server::models::{AuthorizeRequest, OAuth2Error};
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_LEGAL_ACCEPT_INTRO, KEY_HOSTED_LEGAL_ACCEPT_LABEL, KEY_HOSTED_LEGAL_ACCEPT_PRIVACY,
    KEY_HOSTED_LEGAL_ACCEPT_REQUIRED, KEY_HOSTED_LEGAL_ACCEPT_SUBMIT,
    KEY_HOSTED_LEGAL_ACCEPT_TERMS, KEY_HOSTED_LEGAL_ACCEPT_TITLE,
    KEY_HOSTED_LEGAL_ACCEPT_UPDATED_INTRO,
};
use pierre_core::html::{escape_html_attribute, with_hosted_page_css};
use pierre_core::models::{
    AccountOrigin, LegalAcceptanceInput, LegalAcceptanceSource, LegalAcceptanceSurface, LegalStatus,
};
use pierre_middleware::PeerAddress;
use pierre_services::legal_acceptance::record_legal_acceptance;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::consent::CONSENT_EXPIRED;
use super::consent_text::ConsentText;
use super::{OAuth2Context, OAuth2Routes};
use crate::authorize_redirect::rejection_response;

/// The accept page's template, embedded at compile time.
const OAUTH_LEGAL_ACCEPT_TEMPLATE: &str = include_str!("../../templates/oauth_legal_accept.html");

/// The refusal when the account's acceptance could not be read or recorded.
pub(super) const LEGAL_UNAVAILABLE: &str =
    "Your agreement to the Terms and Privacy Policy could not be checked or saved; try again";

/// The client an acceptance on this page is recorded as given in: the iOS
/// app, the web app, or an MCP or A2A client for anyone else.
fn legal_surface(client_id: &str) -> LegalAcceptanceSurface {
    match client_id {
        MOBILE_CLIENT_ID => LegalAcceptanceSurface::Ios,
        WEB_CLIENT_ID => LegalAcceptanceSurface::Web,
        _ => LegalAcceptanceSurface::McpClient,
    }
}

impl OAuth2Routes {
    /// The accept page, when `user_id` owes an acceptance; `None` when the
    /// authorization may proceed. An account that existed before the gate
    /// proceeds while it owes one: it is asked, never held (`ChefFamille`,
    /// 2026-12-14). An acceptance that cannot be read refuses the request
    /// rather than let a code out unchecked.
    pub(super) async fn legal_interstitial(
        context: &OAuth2Context,
        request: &AuthorizeRequest,
        user_id: Uuid,
        headers: &HeaderMap,
    ) -> Option<Response> {
        let repos = context.database.repositories();
        let status = match repos.legal_acceptances.legal_status(user_id).await {
            Ok(status) if !status.outstanding || status.origin == AccountOrigin::Existing => {
                return None
            }
            Ok(status) => status,
            Err(e) => {
                error!(%user_id, "OAuth authorization could not read the legal acceptance: {e}");
                let text = Self::reader_text(context, headers).await;
                return Some(Self::render_oauth_error_response(
                    &OAuth2Error::server_error(LEGAL_UNAVAILABLE),
                    &text,
                ));
            }
        };
        Some(
            Self::render_legal_accept_page(context, request, user_id, &status, headers, false)
                .await,
        )
    }

    /// Render the accept page for `request`, with the form's synchronizer
    /// token bound to `user_id`; `missing_tick` says the form came back
    /// without its box ticked.
    async fn render_legal_accept_page(
        context: &OAuth2Context,
        request: &AuthorizeRequest,
        user_id: Uuid,
        status: &LegalStatus,
        headers: &HeaderMap,
        missing_tick: bool,
    ) -> Response {
        let text = Self::reader_text(context, headers).await;
        let csrf_token = match context.csrf_manager.generate_token(user_id) {
            Ok(token) => token,
            Err(e) => {
                error!(%user_id, "Failed to mint the legal accept form token: {e}");
                return Self::render_oauth_error_response(
                    &OAuth2Error::server_error(LEGAL_UNAVAILABLE),
                    &text,
                );
            }
        };
        Html(legal_accept_html(
            request,
            &csrf_token,
            status,
            &text,
            missing_tick,
        ))
        .into_response()
    }

    /// Handle the accept page's submission (POST /oauth2/legal-accept).
    ///
    /// The form must come from the page this server rendered for the
    /// signed-in account (its synchronizer token), with its box ticked.
    /// The acceptance is recorded from `hosted_gate`, in the client the
    /// request names, and the browser goes back to `/oauth2/authorize` with
    /// the same request, which then proceeds as it would have.
    pub(super) async fn handle_legal_accept_submit(
        State(context): State<OAuth2Context>,
        peer: PeerAddress,
        headers: HeaderMap,
        Form(form): Form<HashMap<String, String>>,
    ) -> Response {
        let client = Self::client_of(&context, peer, &headers);
        let verified = Self::verified_legal_form(&context, client, &headers, &form).await;
        let (request, user_id) = match verified {
            Ok(verified) => verified,
            Err(response) => return *response,
        };
        if form
            .get("legal_accept")
            .is_none_or(|ticked| ticked != "yes")
        {
            return Self::reask_legal(&context, &request, user_id, &headers, true).await;
        }
        // The versions the page showed: a page rendered before a version
        // moved is shown again with the current ones, never recorded as
        // their acceptance.
        let shown = |field: &str| form.get(field).cloned().unwrap_or_default();
        let text = Self::reader_text(&context, &headers).await;
        let input = LegalAcceptanceInput {
            terms_version: shown("terms_version"),
            privacy_version: shown("privacy_version"),
            age_16_plus: true,
            locale: Some(text.lang().to_owned()),
        };
        if !input.names_current_versions() {
            return Self::reask_legal(&context, &request, user_id, &headers, false).await;
        }
        Self::record_hosted_acceptance(&context, &request, user_id, &input, &text).await
    }

    /// The authorization request a submitted accept form carries and the
    /// signed-in account it was rendered for, or the response that refuses
    /// it: a request that does not parse or names an unverified client, a
    /// lapsed session (back through login), or a synchronizer token that is
    /// not this account's.
    async fn verified_legal_form(
        context: &OAuth2Context,
        client: Option<IpAddr>,
        headers: &HeaderMap,
        form: &HashMap<String, String>,
    ) -> Result<(AuthorizeRequest, Uuid), Box<Response>> {
        // A pushed request (RFC 9126) is read again from the store, as the
        // consent form's is.
        let request = match Self::resolve_authorize_params(context, form.clone())
            .await
            .and_then(|resolved| Self::parse_authorize_request(&resolved.params))
        {
            Ok(request) => request,
            Err(error) => {
                let text = Self::reader_text(context, headers).await;
                return Err(Box::new(Self::render_oauth_error_response(&error, &text)));
            }
        };
        // Only a verified client is ever named in the receipt or carried on.
        if let Err(rejection) = Self::authorization_server(context)
            .for_client(client)
            .check_authorize_request(&request)
            .await
        {
            let text = Self::reader_text(context, headers).await;
            return Err(Box::new(rejection_response(
                &context.config.issuer_url,
                rejection,
                &request,
                &text,
            )));
        }

        let (user_id, _) = Self::extract_authenticated_user(headers, context)
            .await
            .map_err(|error| {
                let text = ConsentText::for_browser(&context.strings, headers);
                Box::new(Self::render_oauth_error_response(&error, &text))
            })?;
        let Some(user_id) = user_id else {
            // Session lapsed between render and submit: restart through login.
            return Err(Box::new(
                Redirect::to(&Self::build_login_url_with_oauth_params(&request)).into_response(),
            ));
        };

        let form_token = form.get("csrf_token").map_or("", String::as_str);
        if let Err(e) = context.csrf_manager.validate_token(form_token, user_id) {
            warn!(%user_id, "Legal acceptance refused: {e}");
            let text = Self::reader_text(context, headers).await;
            return Err(Box::new(Self::render_oauth_error_response(
                &OAuth2Error::access_denied(CONSENT_EXPIRED),
                &text,
            )));
        }
        Ok((request, user_id))
    }

    /// The accept page again, with the versions in force: saying the box must
    /// be ticked (`missing_tick`) for a form that came back without it, or
    /// afresh for a form that showed versions no longer current.
    async fn reask_legal(
        context: &OAuth2Context,
        request: &AuthorizeRequest,
        user_id: Uuid,
        headers: &HeaderMap,
        missing_tick: bool,
    ) -> Response {
        match context
            .database
            .repositories()
            .legal_acceptances
            .legal_status(user_id)
            .await
        {
            Ok(status) => {
                Self::render_legal_accept_page(
                    context,
                    request,
                    user_id,
                    &status,
                    headers,
                    missing_tick,
                )
                .await
            }
            Err(e) => {
                error!(%user_id, "Legal accept page could not read the acceptance: {e}");
                let text = Self::reader_text(context, headers).await;
                Self::render_oauth_error_response(
                    &OAuth2Error::server_error(LEGAL_UNAVAILABLE),
                    &text,
                )
            }
        }
    }

    /// Record the ticked box (`input`, the versions the page showed) from
    /// `hosted_gate` in the client `request` names, sync the account's What's
    /// New contact, which the Terms held (carnet#1081), and send the browser
    /// back to `/oauth2/authorize` with it.
    async fn record_hosted_acceptance(
        context: &OAuth2Context,
        request: &AuthorizeRequest,
        user_id: Uuid,
        input: &LegalAcceptanceInput,
        text: &ConsentText<'_>,
    ) -> Response {
        let surface = legal_surface(&request.client_id);
        if let Err(e) = record_legal_acceptance(
            context.database.repositories(),
            user_id,
            input,
            LegalAcceptanceSource::HostedGate,
            surface,
        )
        .await
        {
            error!(%user_id, "Legal acceptance on the hosted page not recorded: {e}");
            return Self::render_oauth_error_response(
                &OAuth2Error::server_error(LEGAL_UNAVAILABLE),
                text,
            );
        }
        info!(%user_id, surface = surface.as_str(), "Legal acceptance recorded on the hosted sign-in page");
        context
            .accounts
            .sync_contact_after_acceptance(user_id)
            .await;
        Redirect::to(&Self::authorize_params_url("/oauth2/authorize", request)).into_response()
    }
}

/// The accept page's markup for `request`, in `text`'s language.
///
/// The catalogue's lines go in first, so a request value that spells a
/// placeholder is never expanded into one of them; the request's own values
/// are escaped last.
fn legal_accept_html(
    request: &AuthorizeRequest,
    csrf_token: &str,
    status: &LegalStatus,
    text: &ConsentText<'_>,
    missing_tick: bool,
) -> String {
    let link = |url: &str, key: &str| {
        format!(
            r#"<a href="{}" target="_blank" rel="noopener">{}</a>"#,
            escape_html_attribute(url),
            text.html(key, &[])
        )
    };
    let terms = link(status.required.terms_url, KEY_HOSTED_LEGAL_ACCEPT_TERMS);
    let privacy = link(status.required.privacy_url, KEY_HOSTED_LEGAL_ACCEPT_PRIVACY);
    // An account that accepted older versions is told they changed.
    let intro = if status.accepted.is_some() {
        KEY_HOSTED_LEGAL_ACCEPT_UPDATED_INTRO
    } else {
        KEY_HOSTED_LEGAL_ACCEPT_INTRO
    };
    let error = if missing_tick {
        format!(
            r#"<div class="alert alert-error" role="alert">{}</div>"#,
            text.html(KEY_HOSTED_LEGAL_ACCEPT_REQUIRED, &[])
        )
    } else {
        String::new()
    };
    let field = |value: Option<&str>| escape_html_attribute(value.unwrap_or_default());
    with_hosted_page_css(OAUTH_LEGAL_ACCEPT_TEMPLATE)
        .replace("{{LANG}}", text.lang())
        .replace(
            "{{T_TITLE}}",
            &text.html(KEY_HOSTED_LEGAL_ACCEPT_TITLE, &[]),
        )
        .replace("{{T_INTRO}}", &text.html(intro, &[]))
        .replace(
            "{{T_LABEL}}",
            &text.html(KEY_HOSTED_LEGAL_ACCEPT_LABEL, &[&terms, &privacy]),
        )
        .replace(
            "{{T_SUBMIT}}",
            &text.html(KEY_HOSTED_LEGAL_ACCEPT_SUBMIT, &[]),
        )
        .replace("{{ERROR}}", &error)
        .replace("{{CSRF_TOKEN}}", &escape_html_attribute(csrf_token))
        .replace(
            "{{TERMS_VERSION}}",
            &escape_html_attribute(status.required.terms_version),
        )
        .replace(
            "{{PRIVACY_VERSION}}",
            &escape_html_attribute(status.required.privacy_version),
        )
        .replace("{{CLIENT_ID}}", &escape_html_attribute(&request.client_id))
        .replace(
            "{{REDIRECT_URI}}",
            &escape_html_attribute(&request.redirect_uri),
        )
        .replace(
            "{{RESPONSE_TYPE}}",
            &escape_html_attribute(&request.response_type),
        )
        .replace("{{STATE}}", &field(request.state.as_deref()))
        .replace("{{SCOPE}}", &field(request.scope.as_deref()))
        .replace(
            "{{CODE_CHALLENGE}}",
            &field(request.code_challenge.as_deref()),
        )
        .replace(
            "{{CODE_CHALLENGE_METHOD}}",
            &field(request.code_challenge_method.as_deref()),
        )
        .replace("{{RESOURCE}}", &field(request.resource.as_deref()))
        .replace("{{REQUEST_URI}}", &field(request.request_uri.as_deref()))
        // Last: the client's own text, so nothing in it is expanded.
        .replace(
            "{{AUTHORIZATION_DETAILS}}",
            &field(request.authorization_details.as_deref()),
        )
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::consent_strings::CONSENT_SCREEN_KEYS;

    use super::*;

    /// The accept page speaks only `hosted.legalAccept.*` lines, none of the
    /// consent screen's: the consent version is a digest of
    /// `CONSENT_SCREEN_KEYS`, and sharing a line would tie every grant's
    /// version to this page's copy.
    #[test]
    fn the_accept_page_shares_no_line_with_the_consent_screen() {
        for key in [
            KEY_HOSTED_LEGAL_ACCEPT_TITLE,
            KEY_HOSTED_LEGAL_ACCEPT_INTRO,
            KEY_HOSTED_LEGAL_ACCEPT_UPDATED_INTRO,
            KEY_HOSTED_LEGAL_ACCEPT_LABEL,
            KEY_HOSTED_LEGAL_ACCEPT_TERMS,
            KEY_HOSTED_LEGAL_ACCEPT_PRIVACY,
            KEY_HOSTED_LEGAL_ACCEPT_SUBMIT,
            KEY_HOSTED_LEGAL_ACCEPT_REQUIRED,
        ] {
            assert!(
                !CONSENT_SCREEN_KEYS.contains(&key),
                "bug: {key} is a consent-screen line; the accept page must not move the consent version"
            );
            assert!(
                key.starts_with("hosted.legalAccept."),
                "bug: {key} is not an accept-page line"
            );
        }
    }

    #[test]
    fn the_receipt_names_the_client_the_page_was_shown_in() {
        assert_eq!(
            legal_surface(MOBILE_CLIENT_ID),
            LegalAcceptanceSurface::Ios,
            "bug: the iOS app"
        );
        assert_eq!(
            legal_surface(WEB_CLIENT_ID),
            LegalAcceptanceSurface::Web,
            "bug: the web app"
        );
        assert_eq!(
            legal_surface("https://claude.ai/oauth/mcp-oauth-client-metadata"),
            LegalAcceptanceSurface::McpClient,
            "bug: any other client is an MCP client"
        );
    }
}
