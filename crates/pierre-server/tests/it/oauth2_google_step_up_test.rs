// ABOUTME: A Google sign-in reaches a step-up's or agent-write's consent screen like any other, and is never asked for auth_time
// ABOUTME: The consent screen then asks for a passkey (carnet#1849); without one it offers no Allow and an approval is refused

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! A step-up (a one-off question) or an agent-write grant is confirmed by a
//! passkey on the consent screen (carnet#1849): a Google sign-in reaches that
//! screen like any other, Google is never asked for `auth_time` (no `claims`
//! request, and `prompt` stays `select_account`), and the screen asks for the passkey before
//! Allow, which no sign-in, however fresh, replaces.

use regex::Regex;
use std::net::SocketAddr;

use axum::extract::connect_info::MockConnectInfo;
use pierre_auth::oauth2_server::step_up_scope::{STEP_UP_PRESET_SCOPE, STEP_UP_STREAM_SCOPE};
use pierre_contremaitre::consent_strings::STEP_UP_SCREEN_KEYS;
use pierre_core::models::SUPPORTED_LOCALES;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_test_support::dpop::A;
use serde_json::json;
use sha2::{Digest, Sha256};
use url::{form_urlencoded, Url};

use crate::agent_write_grant_test::{word_agent_write_in, write_detail};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::consent_form::hidden_field;
use crate::helpers::google_oidc::GoogleIdClaims;
use crate::helpers::passkey::word_passkey_lines;
use crate::oauth2_google_login_test::{
    authorize_query, fresh_code, query_param, session, started, Fixture, Started, SESSION,
};

/// The server's own router, Google sign-in configured, with the step-up
/// screen and the passkey lines worded so a one-off question is resolved.
fn step_up_app(f: &Fixture) -> axum::Router {
    let strings = &f.resources.mcp.messaging_strings_registry;
    for key in STEP_UP_SCREEN_KEYS {
        let line = "a step-up line".to_owned();
        let sha = format!("{:x}", Sha256::digest(line.as_bytes()));
        strings.update(key, "en", line, sha);
    }
    word_passkey_lines(&f.resources, &SUPPORTED_LOCALES);
    ProviderToolRouter::build_http_app(&f.resources)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_849))))
}

/// The pending authorization of a one-off question about the athlete's labs.
fn one_off_query(f: &Fixture) -> String {
    let scope = format!("{STEP_UP_PRESET_SCOPE} {STEP_UP_STREAM_SCOPE}labs.summary");
    format!(
        "{}&scope={}",
        authorize_query(&f.client_id),
        urlencoding::encode(&scope)
    )
}

/// The pending authorization of a binding A agent-write grant: the detail
/// alone, bound to the agent-write resource and to `DPoP` key `A`.
fn agent_write_query(f: &Fixture) -> String {
    let resource = f
        .resources
        .common
        .config
        .oauth2_server
        .agent_write_resource_url();
    format!(
        "{}&authorization_details={}&resource={}&dpop_jkt={}",
        authorize_query(&f.client_id),
        urlencoding::encode(&json!([write_detail("dpop")]).to_string()),
        urlencoding::encode(&resource),
        urlencoding::encode(&A.thumbprint().unwrap()),
    )
}

/// `GET /oauth2/login/google` for `query` on `app`.
async fn start(app: &axum::Router, query: &str) -> Started {
    started(
        &AxumTestRequest::get(&format!("/oauth2/login/google?{query}"))
            .send(app.clone())
            .await,
    )
}

/// Google answers `started` with a token for `email`, and the browser
/// returns to the callback.
async fn come_back(
    f: &Fixture,
    app: &axum::Router,
    started: &Started,
    sub: &str,
    email: &str,
) -> AxumTestResponse {
    f.google.set_id_token(
        &f.signer
            .mint(&GoogleIdClaims::issued(sub, email, &started.nonce)),
    );
    AxumTestRequest::get(&format!(
        "/oauth2/login/google/callback?state={}&code={}",
        urlencoding::encode(&started.state),
        fresh_code()
    ))
    .header("cookie", &started.cookie)
    .send(app.clone())
    .await
}

/// The `Cookie` header of the session `signed_in` set.
fn session_cookie(signed_in: &AxumTestResponse) -> String {
    format!(
        "{SESSION}={}",
        session(signed_in).expect("a session cookie")
    )
}

/// `GET /oauth2/authorize` for `query` under the session `signed_in` set.
async fn authorize_under(
    app: &axum::Router,
    query: &str,
    signed_in: &AxumTestResponse,
) -> AxumTestResponse {
    AxumTestRequest::get(&format!("/oauth2/authorize?{query}"))
        .header("cookie", &session_cookie(signed_in))
        .send(app.clone())
        .await
}

/// Allow posted on the consent screen `page`, its form as rendered and no
/// passkey confirmation, under the session `signed_in` set.
async fn allow_without_passkey(
    app: &axum::Router,
    (query, page): (&str, &str),
    signed_in: &AxumTestResponse,
) -> AxumTestResponse {
    // The authorize request's own parameters, as the consent form re-posts
    // them, then the screen's hidden fields over them.
    let mut form: Vec<(String, String)> = form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let hidden: Vec<(&str, String)> = [
        "client_id",
        "redirect_uri",
        "response_type",
        "state",
        "scope",
        "code_challenge",
        "code_challenge_method",
        "resource",
        "dpop_jkt",
        "request_uri",
        "csrf_token",
        "authorization_details",
        "review_digest",
        "agent_write_digest",
    ]
    .into_iter()
    .filter_map(|name| hidden_field(page, name).map(|value| (name, value)))
    .collect();
    for (name, value) in hidden {
        form.retain(|(k, _)| k != name);
        form.push((name.to_owned(), value));
    }
    // What a real Allow sends: every box the screen renders ticked.
    let ticked = Regex::new(r#"<input type="checkbox" name="([^"]+)" value="([^"]*)" checked"#)
        .expect("a valid pattern");
    let boxes: Vec<(String, String)> = ticked
        .captures_iter(page)
        .map(|found| (found[1].to_owned(), found[2].to_owned()))
        .collect();
    form.push(("decision".to_owned(), "approve".to_owned()));
    let mut form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    form.extend(boxes.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    AxumTestRequest::post("/oauth2/consent")
        .header("cookie", &session_cookie(signed_in))
        .form(&form)
        .send(app.clone())
        .await
}

/// A redirect's query parameter `name`.
fn redirect_param(response: &AxumTestResponse, name: &str) -> String {
    let location = response
        .header("location")
        .unwrap_or_else(|| panic!("a redirect: {}", response.body_text()));
    Url::parse(location)
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == name)
        .map_or_default(|(_, value)| value.into_owned())
}

/// What `query`'s consent screen shows an athlete Google signed in with no
/// passkey, then what Allow answers: the screen asks for a passkey, offers
/// no Allow and links to adding one, and an Allow posted anyway is refused
/// with the add path.
async fn consent_asks_a_passkey(app: &axum::Router, query: &str, signed_in: &AxumTestResponse) {
    let screen = authorize_under(app, query, signed_in).await;
    assert_eq!(
        screen.status(),
        200,
        "bug: a Google session did not reach the consent screen: {:?}",
        screen.header("location")
    );
    let page = screen.body_text();
    assert!(
        page.contains("passkey-missing")
            && page.contains("your account has none yet")
            && page.contains("#settings/account"),
        "bug: the screen does not say a passkey is needed and where to add one: {page}"
    );
    assert!(
        !page.contains(r#"value="approve""#),
        "bug: the screen offers Allow without a passkey: {page}"
    );
    let refused = allow_without_passkey(app, (query, &page), signed_in).await;
    assert_eq!(refused.status(), 303, "{}", refused.body_text());
    assert_eq!(
        redirect_param(&refused, "error"),
        "access_denied",
        "bug: refused for something else: {} (the screen's hidden scope: {:?})",
        redirect_param(&refused, "error_description"),
        hidden_field(&page, "scope")
    );
    let description = redirect_param(&refused, "error_description");
    assert!(
        description.starts_with("passkey_required: your account has no passkey")
            && description.contains("#settings/account"),
        "bug: the refusal does not say to add a passkey: {description}"
    );
}

#[tokio::test]
async fn google_is_asked_for_no_auth_time_whatever_the_request() {
    let f = Fixture::with_passkeys().await;
    word_agent_write_in(&f.resources.mcp.messaging_strings_registry, &["en"]);
    let app = step_up_app(&f);

    for (case, query) in [
        ("a one-off question", one_off_query(&f)),
        ("an agent-write grant", agent_write_query(&f)),
        ("an ordinary request", authorize_query(&f.client_id)),
    ] {
        let started = start(&app, &query).await;
        assert_eq!(
            query_param(&started.location, "claims"),
            None,
            "bug: {case}: Google was asked for auth_time: {}",
            started.location
        );
        assert_eq!(
            query_param(&started.location, "prompt").as_deref(),
            Some("select_account"),
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_google_sign_in_reaches_the_step_up_consent_which_asks_a_passkey() {
    let f = Fixture::with_passkeys().await;
    f.allow("stepup.athlete@gmail.com").await;
    let app = step_up_app(&f);
    let one_off = one_off_query(&f);

    let started = start(&app, &one_off).await;
    let callback = come_back(
        &f,
        &app,
        &started,
        "108000000000000000849",
        "stepup.athlete@gmail.com",
    )
    .await;
    assert_eq!(
        callback.status(),
        303,
        "bug: the Google callback did not redirect a signed-in athlete: {}",
        callback.body_text()
    );
    assert!(
        callback
            .header("location")
            .is_some_and(|location| location.starts_with("/oauth2/authorize?")),
        "bug: a Google sign-in did not go on to the request: {:?}",
        callback.header("location")
    );
    // A new Google account meets the accept page first; accepted.
    f.accept_current_terms("stepup.athlete@gmail.com").await;
    consent_asks_a_passkey(&app, &one_off, &callback).await;
}

/// An agent-write grant needs a passkey like a step-up does: a Google
/// sign-in reaches its consent screen, which asks for one.
#[tokio::test]
async fn an_agent_write_grant_through_google_reaches_a_consent_that_asks_a_passkey() {
    let f = Fixture::with_passkeys().await;
    f.allow("writer.athlete@gmail.com").await;
    word_agent_write_in(&f.resources.mcp.messaging_strings_registry, &["en"]);
    let app = step_up_app(&f);
    let query = agent_write_query(&f);

    let started = start(&app, &query).await;
    let callback = come_back(
        &f,
        &app,
        &started,
        "108000000000000000853",
        "writer.athlete@gmail.com",
    )
    .await;
    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    // A new Google account meets the accept page first; accepted.
    f.accept_current_terms("writer.athlete@gmail.com").await;
    consent_asks_a_passkey(&app, &query, &callback).await;
}
