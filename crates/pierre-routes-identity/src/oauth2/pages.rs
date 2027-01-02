// ABOUTME: Server-rendered pages of the OAuth 2.0 authorization flow — login, consent and error
// ABOUTME: Fills the embedded hosted-page templates with HTML-escaped request values
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;
use std::fmt;

use axum::{
    http::StatusCode,
    response::{Html, IntoResponse, Response},
};
use pierre_auth::oauth2_server::{
    authorization_details::AGENT_WRITE_SCOPE,
    endpoints::{without_admin, OAuth2AuthorizationServer},
    models::{AuthorizeRequest, OAuth2Error},
};
use pierre_contremaitre::consent_strings::{
    KEY_CONSENT_ALLOW, KEY_CONSENT_DENY, KEY_CONSENT_FIRST_PARTY_ONLY, KEY_CONSENT_LEAD,
    KEY_CONSENT_PRIVACY_POLICY, KEY_CONSENT_RETURNS_TO, KEY_CONSENT_REVOKE_ANYTIME,
    KEY_CONSENT_ROLE_COACH, KEY_CONSENT_SCOPES_TITLE, KEY_CONSENT_SIGNED_IN_AS, KEY_CONSENT_TERMS,
    KEY_CONSENT_TITLE, KEY_CONSENT_USE_ANOTHER_ACCOUNT, KEY_ERROR_TITLE, KEY_ERROR_TRY_AGAIN,
};
use pierre_core::html::{escape_html_attribute, oauth_error_page, with_hosted_page_css};
use url::Url;

use super::admin_access::admin_access_box;
use super::consent_copy::{
    client_label, client_span, express_consent_line, health_line, named_list, outside_quebec_line,
    step_up_express_line, trust_line, ClientTrust,
};
use super::consent_text::ConsentText;
use super::login_text::{LoginPageLabels, LoginText};
use super::passkey_approval::PasskeyGate;
use super::picker::GrantChoice;
use super::OAuth2Routes;
use crate::oauth2_rate_limited::with_wait;

/// Parameters for generating OAuth login HTML
#[derive(Clone, Copy)]
pub struct LoginHtmlParams<'a> {
    /// OAuth client identifier
    pub client_id: &'a str,
    /// OAuth redirect URI after authorization
    pub redirect_uri: &'a str,
    /// OAuth response type (typically "code")
    pub response_type: &'a str,
    /// OAuth state parameter for CSRF protection
    pub state: &'a str,
    /// OAuth scope for requested permissions
    pub scope: &'a str,
    /// PKCE code challenge
    pub code_challenge: &'a str,
    /// PKCE code challenge method (e.g., "S256")
    pub code_challenge_method: &'a str,
    /// RFC 8707 resource the authorization is for (empty when none was named)
    pub resource: &'a str,
    /// RFC 9449 §10 `dpop_jkt` the code is to be bound to (empty when none)
    pub dpop_jkt: &'a str,
    /// RFC 9126 `request_uri` of a pushed request, carried in place of the
    /// parameters (empty for a request sent in the query)
    pub request_uri: &'a str,
    /// RFC 9396 `authorization_details` of a request sent in the query
    /// (empty for none, and for a pushed request)
    pub authorization_details: &'a str,
    /// Default email to pre-fill in login form (dev/test only)
    pub default_email: &'a str,
    /// Default password to pre-fill in login form (dev/test only)
    pub default_password: &'a str,
    /// Where "Continue with Google" starts the Google sign-in for this
    /// request; `None` hides the button (Google sign-in is not configured,
    /// or the page names no request to return to)
    pub google_start_url: Option<&'a str>,
    /// Where "Continue with Apple" starts the Apple sign-in for this
    /// request; `None` hides the button (Sign in with Apple is not
    /// configured, or the page names no request)
    pub apple_start_url: Option<&'a str>,
    /// The form's text in the athlete's language
    pub labels: &'a LoginPageLabels,
    /// Why the page asks before a step-up, as markup
    /// (`OAuth2Routes::step_up_sign_in_reason`); `None` on any other sign-in
    pub step_up_reason: Option<&'a str>,
}

impl fmt::Debug for LoginHtmlParams<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginHtmlParams")
            .field("client_id", &self.client_id)
            .field("redirect_uri", &self.redirect_uri)
            .field("response_type", &self.response_type)
            .field("state", &"[REDACTED]")
            .field("scope", &self.scope)
            .field("code_challenge", &self.code_challenge)
            .field("code_challenge_method", &self.code_challenge_method)
            .field("resource", &self.resource)
            .field("dpop_jkt", &self.dpop_jkt)
            .field("request_uri", &"[REDACTED]")
            .field("authorization_details", &self.authorization_details)
            .field("default_email", &self.default_email)
            .field("default_password", &"[REDACTED]")
            .field(
                "google_start_url",
                &self.google_start_url.map(|_| "[REDACTED]"),
            )
            .field(
                "apple_start_url",
                &self.apple_start_url.map(|_| "[REDACTED]"),
            )
            .field("labels", &self.labels)
            .field("step_up_reason", &self.step_up_reason)
            .finish()
    }
}

/// Parameters for rendering the OAuth consent page.
#[derive(Clone, Copy)]
pub struct ConsentHtmlParams<'a> {
    /// OAuth client identifier requesting access
    pub client_id: &'a str,
    /// OAuth redirect URI after authorization
    pub redirect_uri: &'a str,
    /// OAuth response type (typically "code")
    pub response_type: &'a str,
    /// OAuth state parameter for CSRF protection
    pub state: &'a str,
    /// OAuth scope being consented to
    pub scope: &'a str,
    /// PKCE code challenge
    pub code_challenge: &'a str,
    /// PKCE code challenge method (e.g., "S256")
    pub code_challenge_method: &'a str,
    /// RFC 8707 resource the authorization is for (empty when none was named)
    pub resource: &'a str,
    /// RFC 9449 §10 `dpop_jkt` the code is to be bound to (empty when none)
    pub dpop_jkt: &'a str,
    /// RFC 9126 `request_uri` of a pushed request, which the submission
    /// resolves again (empty for a request sent in the query)
    pub request_uri: &'a str,
    /// Synchronizer token the consent submission is checked against
    pub csrf_token: &'a str,
    /// The name the client registered, else its client id
    pub client_label: &'a str,
    /// The account the athlete is signed in as
    pub account_email: &'a str,
    /// The login page for this request, to sign in as another account
    pub switch_account_url: &'a str,
    /// The services whose terms keep their data inside Dravr, which the
    /// screen tells the athlete the client will not receive; none hides
    /// the line
    pub first_party_only_sources: &'a [&'a str],
    /// The page's text in the reader's language
    pub text: &'a ConsentText<'a>,
    /// The role lines the signed-in user is shown (carnet#1511)
    pub role: ConsentRole,
    /// What the screen offers to grant, with the review digest of each
    /// choice; `None` renders neither a choice nor a digest
    pub grant_choice: Option<&'a GrantChoice>,
}

/// Who a consent screen is rendered for, and what it offers them to grant.
#[derive(Debug, Clone, Copy)]
pub(super) struct ConsentReader<'a> {
    /// The account the athlete is signed in as
    pub(super) account_email: &'a str,
    /// The role lines they are shown
    pub(super) role: ConsentRole,
    /// What the screen offers them to grant
    pub(super) grant_choice: &'a GrantChoice,
}

/// Which role lines the consent screen shows the signed-in user: what their
/// role adds to what the client is offered (carnet#1511). An athlete is shown
/// none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConsentRole {
    /// A human coach who leads an active group, by the one coach rule.
    pub coach: bool,
    /// An admin, on a request Admin access may be granted on (bound to the
    /// platform's own resource): offered the unticked Admin access box, with
    /// the admin line inside it.
    pub admin: bool,
}

impl fmt::Debug for ConsentHtmlParams<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsentHtmlParams")
            .field("client_id", &self.client_id)
            .field("redirect_uri", &self.redirect_uri)
            .field("response_type", &self.response_type)
            .field("state", &"[REDACTED]")
            .field("scope", &self.scope)
            .field("code_challenge", &self.code_challenge)
            .field("code_challenge_method", &self.code_challenge_method)
            .field("resource", &self.resource)
            .field("dpop_jkt", &self.dpop_jkt)
            .field("request_uri", &"[REDACTED]")
            .field("csrf_token", &"[REDACTED]")
            .field("client_label", &self.client_label)
            .field("account_email", &self.account_email)
            .field("switch_account_url", &"[REDACTED]")
            .field("first_party_only_sources", &self.first_party_only_sources)
            .field("text", &self.text)
            .field("grant_choice", &self.grant_choice)
            .finish()
    }
}

/// The scope the browser may send back, in the consent form and in its
/// switch-account link: what the screen shows, less
/// [`AGENT_WRITE_SCOPE`]. The authorization server puts that scope on an
/// agent-write request itself and refuses it from a client
/// (`step_up_scope::split`), so a form echoing it would turn every
/// agent-write Allow or Deny from a browser into `invalid_scope`; the submit
/// derives it again from the request's agent-write detail.
fn echoed_scope(displayed: &str) -> String {
    displayed
        .split_whitespace()
        .filter(|scope| *scope != AGENT_WRITE_SCOPE)
        .collect::<Vec<_>>()
        .join(" ")
}

impl OAuth2Routes {
    /// The error page in `text`'s language, saying `description`, which is
    /// already markup.
    fn error_page_html(description: &str, text: &ConsentText<'_>) -> String {
        oauth_error_page(text.lang(), &text.html(KEY_ERROR_TITLE, &[]), description)
    }

    /// The error page with no particular error to name.
    pub(super) fn generic_error_html(text: &ConsentText<'_>) -> String {
        Self::error_page_html(&text.html(KEY_ERROR_TRY_AGAIN, &[]), text)
    }

    /// OAuth login page template embedded at compile-time
    /// Loaded with `include_str`!() to avoid blocking filesystem IO at runtime
    const OAUTH_LOGIN_TEMPLATE: &'static str = include_str!("../../templates/oauth_login.html");

    /// OAuth consent page template embedded at compile-time
    pub(super) const OAUTH_CONSENT_TEMPLATE: &'static str =
        include_str!("../../templates/oauth_consent.html");

    /// The consent form's Allow button; `{{T_ALLOW}}` is filled with its
    /// label. Left out while a passkey confirmation Allow needs cannot be
    /// given (carnet#1849).
    const APPROVE_BUTTON: &'static str = r#"<button type="submit" name="decision" value="approve" class="btn btn-primary btn-block">{{T_ALLOW}}</button>"#;

    /// The divider above the login page's provider buttons
    const FEDERATED_DIVIDER: &'static str = r#"<p class="fineprint">{{T_OR}}</p>"#;

    /// The "Continue with Google" button of the login page; `{{GOOGLE_START_URL}}`
    /// is filled with the escaped start URL
    const GOOGLE_SIGN_IN_BUTTON: &'static str =
        r#"<a class="btn btn-secondary btn-block" href="{{GOOGLE_START_URL}}">{{T_GOOGLE}}</a>"#;

    /// The "Continue with Apple" button of the login page, Apple's logo
    /// artwork inlined; `{{APPLE_START_URL}}` is filled with the escaped
    /// start URL
    const APPLE_SIGN_IN_BUTTON: &'static str =
        include_str!("../../templates/oauth_login_apple_button.html");

    /// The login form's field carrying a step-up's mark through a failed
    /// password and back.
    const STEP_UP_FIELD: &'static str = r#"<input type="hidden" name="step_up" value="1">"#;

    /// OAuth login error template embedded at compile-time
    /// Loaded with `include_str`!() to avoid blocking filesystem IO at runtime
    const OAUTH_LOGIN_ERROR_TEMPLATE: &'static str =
        include_str!("../../templates/oauth_login_error.html");

    /// Render HTML error page for OAuth errors shown in browser: 429 for
    /// `too_many_requests`, 503 for `temporarily_unavailable`, else 400, with
    /// the error's wait as `Retry-After` when it names one
    pub(crate) fn render_oauth_error_response(
        error: &OAuth2Error,
        text: &ConsentText<'_>,
    ) -> Response {
        // The description an OAuth error carries is written for the person
        // reading it (RFC 6749 §5.2), never a server's internal detail.
        let html = Self::error_page_html(&text.refusal(error), text);

        with_wait(
            (error.http_status(), Html(html)).into_response(),
            error.retry_after,
        )
    }

    /// Render the consent screen for a not-yet-granted authorization request,
    /// naming the client, where it returns the athlete, and the account the
    /// athlete is signed in as.
    pub(super) fn render_consent_page(
        request: &AuthorizeRequest,
        csrf_token: &str,
        client_name: Option<&str>,
        first_party_only_sources: &[&str],
        text: &ConsentText<'_>,
        reader: ConsentReader<'_>,
    ) -> Response {
        let ConsentReader {
            account_email,
            role,
            grant_choice,
        } = reader;
        let client_label = client_label(client_name, &request.client_id);
        // The link starts the same request over on the sign-in page, so it
        // carries the scope the browser may send back, as the form does.
        let returned = AuthorizeRequest {
            scope: request
                .scope
                .as_deref()
                .map(echoed_scope)
                .filter(|scope| !scope.is_empty()),
            ..request.clone()
        };
        let switch_account_url = Self::authorize_params_url("/oauth2/login", &returned);
        let html = Self::generate_consent_html(ConsentHtmlParams {
            client_id: &request.client_id,
            redirect_uri: &request.redirect_uri,
            response_type: &request.response_type,
            state: request.state.as_deref().unwrap_or_default(),
            scope: request.scope.as_deref().unwrap_or_default(),
            code_challenge: request.code_challenge.as_deref().unwrap_or_default(),
            code_challenge_method: request.code_challenge_method.as_deref().unwrap_or_default(),
            resource: request.resource.as_deref().unwrap_or_default(),
            dpop_jkt: request.dpop_jkt.as_deref().unwrap_or_default(),
            request_uri: request.request_uri.as_deref().unwrap_or_default(),
            csrf_token,
            client_label,
            account_email,
            switch_account_url: &switch_account_url,
            first_party_only_sources,
            text,
            role,
            grant_choice: Some(grant_choice),
        });
        Html(html).into_response()
    }

    /// The login page's provider buttons under one divider: Apple's, then
    /// Google's, each only when its start URL is given. Apple's also needs
    /// its title in the page's language: the button is never drawn blank.
    fn federated_sign_in_html(params: &LoginHtmlParams<'_>) -> String {
        let labels = params.labels;
        let apple = params
            .apple_start_url
            .filter(|_| !labels.apple.trim().is_empty())
            .map(|url| {
                Self::APPLE_SIGN_IN_BUTTON
                    .lines()
                    .filter(|line| !line.starts_with("<!--"))
                    .collect::<String>()
                    .replace("{{APPLE_START_URL}}", &escape_html_attribute(url))
                    .replace("{{T_APPLE}}", &escape_html_attribute(&labels.apple))
            });
        let google = params.google_start_url.map(|url| {
            Self::GOOGLE_SIGN_IN_BUTTON
                .replace("{{GOOGLE_START_URL}}", &escape_html_attribute(url))
                .replace("{{T_GOOGLE}}", &escape_html_attribute(&labels.google))
        });
        let buttons: Vec<String> = apple.into_iter().chain(google).collect();
        if buttons.is_empty() {
            return String::new();
        }
        format!(
            "{}\n        {}",
            Self::FEDERATED_DIVIDER.replace("{{T_OR}}", &escape_html_attribute(&labels.or)),
            buttons.join("\n        ")
        )
    }

    /// Generate OAuth login page HTML
    #[must_use]
    pub fn generate_login_html(params: LoginHtmlParams<'_>) -> String {
        // Use embedded template - zero filesystem IO, guaranteed to exist at compile-time
        // The form echoes the scope the client asked for, verbatim: an empty
        // one stays empty, so the authorization server narrows its default to
        // the client's registration instead of reading the default as a request
        // the client made (a read-only client would then be refused).
        let echoed_scope = params.scope;
        let labels = params.labels;
        let federated_sign_in = Self::federated_sign_in_html(&params);

        with_hosted_page_css(Self::OAUTH_LOGIN_TEMPLATE)
            .replace("{{LANG}}", &escape_html_attribute(&labels.lang))
            .replace("{{T_SIGN_IN}}", &escape_html_attribute(&labels.sign_in))
            .replace("{{T_EMAIL}}", &escape_html_attribute(&labels.email))
            .replace(
                "{{T_PASSWORD}}",
                &escape_html_attribute(&labels.password_label),
            )
            .replace(
                "{{T_PRIVACY_POLICY}}",
                &escape_html_attribute(&labels.privacy_policy),
            )
            .replace("{{T_TERMS}}", &escape_html_attribute(&labels.terms))
            .replace("{{CLIENT_ID}}", &escape_html_attribute(params.client_id))
            .replace(
                "{{REDIRECT_URI}}",
                &escape_html_attribute(params.redirect_uri),
            )
            .replace(
                "{{RESPONSE_TYPE}}",
                &escape_html_attribute(params.response_type),
            )
            .replace("{{STATE}}", &escape_html_attribute(params.state))
            .replace("{{SCOPE}}", &escape_html_attribute(echoed_scope))
            .replace(
                "{{CODE_CHALLENGE}}",
                &escape_html_attribute(params.code_challenge),
            )
            .replace(
                "{{CODE_CHALLENGE_METHOD}}",
                &escape_html_attribute(params.code_challenge_method),
            )
            .replace("{{RESOURCE}}", &escape_html_attribute(params.resource))
            .replace("{{DPOP_JKT}}", &escape_html_attribute(params.dpop_jkt))
            .replace(
                "{{REQUEST_URI}}",
                &escape_html_attribute(params.request_uri),
            )
            .replace(
                "{{DEFAULT_EMAIL}}",
                &escape_html_attribute(params.default_email),
            )
            .replace(
                "{{DEFAULT_PASSWORD}}",
                &escape_html_attribute(params.default_password),
            )
            .replace("{{FEDERATED_SIGN_IN}}", &federated_sign_in)
            // The reason is shown, and the form carries the mark back on a
            // failed password, only for a sign-in a step-up asked for.
            .replace(
                "{{STEP_UP_REASON}}",
                &params.step_up_reason.map_or_else(String::new, |reason| {
                    format!(r#"<p class="disclosure">{reason}</p>"#)
                }),
            )
            .replace(
                "{{STEP_UP_FIELD}}",
                if params.step_up_reason.is_some() {
                    Self::STEP_UP_FIELD
                } else {
                    ""
                },
            )
            // Last: the client's own text, so nothing in it is expanded.
            .replace(
                "{{AUTHORIZATION_DETAILS}}",
                &escape_html_attribute(params.authorization_details),
            )
    }

    /// Render the OAuth consent page for a client requesting access.
    #[must_use]
    pub fn generate_consent_html(params: ConsentHtmlParams<'_>) -> String {
        Self::consent_html_from(Self::OAUTH_CONSENT_TEMPLATE, &params)
    }

    /// Render the consent page `template` lays out for `params`.
    pub(super) fn consent_html_from(template: &str, params: &ConsentHtmlParams<'_>) -> String {
        let text = params.text;
        // `admin` is never a scope the screen lists or the form echoes: it is
        // the Admin access box, offered to an admin alone.
        let requested = without_admin(Some(params.scope)).unwrap_or_default();
        let displayed_scope = if requested.is_empty() {
            OAuth2AuthorizationServer::default_scope_display()
        } else {
            requested
        };
        // Each scope becomes a list item; its text is HTML-escaped before the
        // (literal) <li> markup is substituted into the template.
        // A preset grant's screen lists the data it shares, so its lines
        // name no injuries and no activity places the preset never reads.
        let preset = params.grant_choice.is_some_and(GrantChoice::is_preset);
        // An agent-write request alone reads nothing: its screen lists no
        // scope, only its write section.
        let reads_nothing = params.grant_choice.is_some_and(GrantChoice::reads_nothing);
        let scope_items: String = if reads_nothing {
            String::new()
        } else {
            displayed_scope
                .split_whitespace()
                .map(|scope| text.scope_item(scope, preset))
                .collect()
        };
        let scopes_title = if reads_nothing {
            String::new()
        } else {
            text.html(KEY_CONSENT_SCOPES_TITLE, &[])
        };

        let trust = ClientTrust::of(params.client_id, params.redirect_uri);
        // A step-up names in its express consent the streams it lists; every
        // other screen keeps the line its kind of grant reads.
        let express_line = params
            .grant_choice
            .and_then(|choice| choice.step_up_streams(text))
            .and_then(|streams| step_up_express_line(params.client_label, &streams, text))
            .unwrap_or_else(|| express_consent_line(params.client_label, preset, text));

        let client = client_span(params.client_label);
        let admin_box = if params.role.admin {
            admin_access_box(&client, params.client_id, params.redirect_uri, text)
        } else {
            String::new()
        };
        // The picker places the Admin access box beside Everything; a
        // request's own details never show it.
        let grant_choice = params.grant_choice.map_or_else(String::new, |choice| {
            choice.render(&admin_box, &client, text)
        });
        let admin_box = if params
            .grant_choice
            .is_some_and(GrantChoice::places_admin_box)
        {
            String::new()
        } else {
            admin_box
        };

        // A step-up or agent-write approval is confirmed with a passkey:
        // the screen says whether the athlete can, and offers Allow only
        // when they can.
        let passkey_gate = params.grant_choice.and_then(GrantChoice::passkey_gate);
        let passkey_approval = passkey_gate.map_or_default(|gate| gate.render(text));
        let approve_button = if passkey_gate.is_none_or(PasskeyGate::offers_approve) {
            Self::APPROVE_BUTTON
        } else {
            ""
        };

        // The catalogue's lines go in first, so a request value that spells a
        // placeholder is never expanded into one of them.
        with_hosted_page_css(template)
            .replace("{{APPROVE_BUTTON}}", approve_button)
            .replace("{{PASSKEY_APPROVAL}}", &passkey_approval)
            .replace("{{LANG}}", text.lang())
            .replace("{{T_TITLE}}", &text.html(KEY_CONSENT_TITLE, &[]))
            .replace("{{T_SCOPES_TITLE}}", &scopes_title)
            .replace("{{T_ALLOW}}", &text.html(KEY_CONSENT_ALLOW, &[]))
            .replace("{{T_DENY}}", &text.html(KEY_CONSENT_DENY, &[]))
            .replace(
                "{{T_USE_ANOTHER_ACCOUNT}}",
                &text.html(KEY_CONSENT_USE_ANOTHER_ACCOUNT, &[]),
            )
            .replace(
                "{{T_REVOKE_ANYTIME}}",
                &text.html(KEY_CONSENT_REVOKE_ANYTIME, &[]),
            )
            .replace(
                "{{T_PRIVACY_POLICY}}",
                &text.html(KEY_CONSENT_PRIVACY_POLICY, &[]),
            )
            .replace("{{T_TERMS}}", &text.html(KEY_CONSENT_TERMS, &[]))
            .replace("{{T_LEAD}}", &text.html(KEY_CONSENT_LEAD, &[&client]))
            .replace(
                "{{T_RETURNS_TO}}",
                &text.html(
                    KEY_CONSENT_RETURNS_TO,
                    &[&escape_html_attribute(&redirect_host(params.redirect_uri))],
                ),
            )
            .replace(
                "{{T_SIGNED_IN_AS}}",
                &text.html(
                    KEY_CONSENT_SIGNED_IN_AS,
                    &[&escape_html_attribute(params.account_email)],
                ),
            )
            .replace("{{TRUST_LINE}}", &trust_line(&trust, text))
            .replace(
                "{{HEALTH_LINE}}",
                &health_line(params.client_label, preset, text),
            )
            .replace(
                "{{OUTSIDE_QUEBEC_LINE}}",
                &outside_quebec_line(&trust, params.client_label, text),
            )
            .replace("{{EXPRESS_CONSENT_LINE}}", &express_line)
            .replace("{{ADMIN_ACCESS}}", &admin_box)
            .replace("{{CLIENT_ID}}", &escape_html_attribute(params.client_id))
            .replace(
                "{{REDIRECT_URI}}",
                &escape_html_attribute(params.redirect_uri),
            )
            .replace(
                "{{RESPONSE_TYPE}}",
                &escape_html_attribute(params.response_type),
            )
            .replace("{{STATE}}", &escape_html_attribute(params.state))
            .replace(
                "{{SCOPE}}",
                &escape_html_attribute(&echoed_scope(&displayed_scope)),
            )
            .replace(
                "{{CODE_CHALLENGE}}",
                &escape_html_attribute(params.code_challenge),
            )
            .replace(
                "{{CODE_CHALLENGE_METHOD}}",
                &escape_html_attribute(params.code_challenge_method),
            )
            .replace("{{RESOURCE}}", &escape_html_attribute(params.resource))
            .replace("{{DPOP_JKT}}", &escape_html_attribute(params.dpop_jkt))
            .replace(
                "{{REQUEST_URI}}",
                &escape_html_attribute(params.request_uri),
            )
            .replace("{{CSRF_TOKEN}}", &escape_html_attribute(params.csrf_token))
            .replace(
                "{{SWITCH_ACCOUNT_URL}}",
                &escape_html_attribute(params.switch_account_url),
            )
            .replace("{{SCOPE_ITEMS}}", &scope_items)
            .replace(
                "{{FIRST_PARTY_ONLY_LINE}}",
                &format!(
                    "{}{}",
                    role_lines(params.role, &client, text),
                    first_party_only_line(params.first_party_only_sources, &client, text)
                ),
            )
            // Last: it quotes the client's own words, so no placeholder they
            // spell is expanded.
            .replace("{{GRANT_CHOICE}}", &grant_choice)
    }

    /// Render the page a refused hosted sign-in answers with, in the
    /// athlete's language: `message` says why, and the retry link carries the
    /// form's OAuth parameters back to the login.
    pub(super) fn login_failure_response(
        form: &HashMap<String, String>,
        text: &LoginText<'_>,
        message: &str,
        status: StatusCode,
    ) -> Response {
        // Use embedded template - zero filesystem IO, guaranteed to exist at compile-time
        // Values go into an <a href> URL attribute — URL-encode for URL
        // correctness, then HTML-escape for attribute safety (XSS prevention)
        let labels = text.labels();
        let error_html = with_hosted_page_css(Self::OAUTH_LOGIN_ERROR_TEMPLATE)
            .replace("{{LANG}}", &escape_html_attribute(&labels.lang))
            .replace("{{T_FAILED}}", &escape_html_attribute(&text.failed()))
            .replace("{{T_BACK}}", &escape_html_attribute(&text.back()))
            .replace("{{ERROR_MESSAGE}}", &escape_html_attribute(message))
            .replace(
                "{{CLIENT_ID}}",
                &escape_html_attribute(
                    urlencoding::encode(form.get("client_id").map_or("", |v| v)).as_ref(),
                ),
            )
            .replace(
                "{{REDIRECT_URI}}",
                &escape_html_attribute(
                    urlencoding::encode(form.get("redirect_uri").map_or("", |v| v)).as_ref(),
                ),
            )
            .replace(
                "{{RESPONSE_TYPE}}",
                &escape_html_attribute(
                    urlencoding::encode(form.get("response_type").map_or("", |v| v)).as_ref(),
                ),
            )
            .replace(
                "{{STATE}}",
                &escape_html_attribute(
                    urlencoding::encode(form.get("state").map_or("", |v| v)).as_ref(),
                ),
            )
            .replace(
                "{{SCOPE}}",
                &escape_html_attribute(
                    urlencoding::encode(form.get("scope").map_or("", |v| v)).as_ref(),
                ),
            )
            .replace(
                "{{CODE_CHALLENGE}}",
                &escape_html_attribute(
                    urlencoding::encode(form.get("code_challenge").map_or("", |v| v)).as_ref(),
                ),
            )
            .replace(
                "{{CODE_CHALLENGE_METHOD}}",
                &escape_html_attribute(
                    urlencoding::encode(form.get("code_challenge_method").map_or("", |v| v))
                        .as_ref(),
                ),
            )
            .replace(
                "{{RESOURCE}}",
                &escape_html_attribute(
                    urlencoding::encode(form.get("resource").map_or("", |v| v)).as_ref(),
                ),
            )
            .replace(
                "{{DPOP_JKT}}",
                &escape_html_attribute(
                    urlencoding::encode(form.get("dpop_jkt").map_or("", |v| v)).as_ref(),
                ),
            )
            // The retry carries what the request names besides: a pushed
            // request's request_uri (RFC 9126), a request's own
            // authorization_details (RFC 9396), without which a one-off
            // question would come back as a plain request, and a step-up's
            // mark, so the page says again why it asks.
            .replace(
                "{{OPTIONAL_PARAMS}}",
                &escape_html_attribute(
                    &["request_uri", "authorization_details", "step_up"]
                        .into_iter()
                        .filter_map(|name| {
                            form.get(name)
                                .filter(|v| !v.is_empty())
                                .map(|v| format!("&{name}={}", urlencoding::encode(v)))
                        })
                        .collect::<String>(),
                ),
            );

        (status, Html(error_html)).into_response()
    }
}

/// The line `role` adds to the disclosures, naming `client`, which is already
/// markup: the coach line. The admin line is inside the Admin access box,
/// since it says what ticking the box gives.
fn role_lines(role: ConsentRole, client: &str, text: &ConsentText<'_>) -> String {
    if !role.coach {
        return String::new();
    }
    format!(
        r#"<p class="disclosure">{}</p>"#,
        text.html(KEY_CONSENT_ROLE_COACH, &[client])
    )
}

/// The consent screen's line naming the services whose data stays inside
/// Dravr and so never reaches the `client`, which is already markup; empty
/// when `sources` names none.
pub(super) fn first_party_only_line(
    sources: &[&str],
    client: &str,
    text: &ConsentText<'_>,
) -> String {
    let escaped: Vec<String> = sources
        .iter()
        .map(|source| escape_html_attribute(source))
        .collect();
    let Some(named) = named_list(&escaped, text) else {
        return String::new();
    };
    format!(
        r#"<p class="disclosure">{}</p>"#,
        text.html(KEY_CONSENT_FIRST_PARTY_ONLY, &[&named, client]),
    )
}

/// The host `redirect_uri` returns to, as the consent screen names it: the
/// host (and port, when one is named) the browser will actually go to, read
/// by the same WHATWG URL rules browsers apply, so a `\` or a user-info
/// part cannot make the screen name one host while the browser goes to
/// another. A URI with no host (`urn:ietf:wg:oauth:2.0:oob`) is shown whole.
pub(super) fn redirect_host(redirect_uri: &str) -> String {
    Url::parse(redirect_uri)
        .ok()
        .and_then(|url| {
            let host = url.host_str()?.to_owned();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or_else(|| redirect_uri.to_owned())
}
