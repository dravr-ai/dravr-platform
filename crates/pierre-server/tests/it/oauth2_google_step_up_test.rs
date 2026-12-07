// ABOUTME: A Google sign-in satisfies a step-up only on Google's own recent auth_time, never on the callback's clock
// ABOUTME: Drives the hosted Google sign-in for a one-off question, an agent-write grant and an ordinary request against a local Google

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! A step-up (a one-off question, an agent-write grant) needs a sign-in on
//! Dravr's hosted page at most five minutes old, read from the sign-in
//! token's `auth_time`. The Google sign-in used to stamp that with the time
//! its callback ran, so an account signed in to Google weeks ago passed for a
//! fresh sign-in with one click on the account chooser.
//!
//! Google documents no `max_age` and no `prompt=login`, and says it does not
//! support re-authentication requests; it names `auth_time` when the sign-in asks for it with a
//! `claims` request. A request needing a fresh sign-in asks, and its callback
//! refuses a token naming no `auth_time` or an older one. Every Google
//! session records Google's time or none, never the callback's.

use std::net::SocketAddr;

use axum::extract::connect_info::MockConnectInfo;
use pierre_auth::oauth2_server::step_up_scope::{STEP_UP_PRESET_SCOPE, STEP_UP_STREAM_SCOPE};
use pierre_contremaitre::consent_strings::STEP_UP_SCREEN_KEYS;
use pierre_core::models::STEP_UP_MAX_AGE_SECS;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_test_support::dpop::A;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::agent_write_grant_test::{word_agent_write_in, write_detail};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::google_oidc::GoogleIdClaims;
use crate::helpers::google_token::now_secs;
use crate::oauth2_google_login_test::{
    authorize_query, fresh_code, query_param, refused_without_session, session, started, Fixture,
    Started, SESSION,
};

/// The `claims` request (OIDC Core §5.5) a fresh-sign-in start sends Google,
/// as it goes on the wire.
const AUTH_TIME_CLAIMS_REQUEST: &str = r#"{"id_token":{"auth_time":{"essential":true}}}"#;

/// What the callback says to a fresh-sign-in request Google gave no proof for.
const NOT_FRESH: &str = "Google did not confirm one";

/// Three weeks, in seconds: a Google session left signed in.
const WEEKS_AGO: u64 = 21 * 24 * 3600;

/// The server's own router, Google sign-in configured, with the step-up
/// screen worded so a one-off question is resolved.
fn step_up_app(f: &Fixture) -> axum::Router {
    let strings = &f.resources.mcp.messaging_strings_registry;
    for key in STEP_UP_SCREEN_KEYS {
        let line = "a step-up line".to_owned();
        let sha = format!("{:x}", Sha256::digest(line.as_bytes()));
        strings.update(key, "en", line, sha);
    }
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

/// Google answers `started` with a token for `email` naming `auth_time`, and
/// the browser returns to the callback.
async fn come_back(
    f: &Fixture,
    app: &axum::Router,
    started: &Started,
    sub: &str,
    email: &str,
    auth_time: Option<u64>,
) -> AxumTestResponse {
    f.google.set_id_token(&f.signer.mint(&GoogleIdClaims {
        auth_time,
        ..GoogleIdClaims::issued(sub, email, &started.nonce)
    }));
    AxumTestRequest::get(&format!(
        "/oauth2/login/google/callback?state={}&code={}",
        urlencoding::encode(&started.state),
        fresh_code()
    ))
    .header("cookie", &started.cookie)
    .send(app.clone())
    .await
}

/// The `auth_time` the session a response sets records.
fn session_auth_time(f: &Fixture, response: &AxumTestResponse) -> Option<i64> {
    let jwt = session(response).expect("a session cookie");
    f.resources
        .auth
        .auth_manager
        .validate_authorization_session_token(&jwt, &f.resources.auth.jwks_manager)
        .unwrap()
        .auth_time
}

/// `GET /oauth2/authorize` for `query` under the session `signed_in` set.
async fn authorize_under(
    app: &axum::Router,
    query: &str,
    signed_in: &AxumTestResponse,
) -> AxumTestResponse {
    let jwt = session(signed_in).expect("a session cookie");
    AxumTestRequest::get(&format!("/oauth2/authorize?{query}"))
        .header("cookie", &format!("{SESSION}={jwt}"))
        .send(app.clone())
        .await
}

/// Whether `response` sends the athlete to the hosted sign-in.
fn sends_to_sign_in(response: &AxumTestResponse) -> bool {
    response.status() == 303
        && response
            .header("location")
            .is_some_and(|location| location.starts_with("/oauth2/login"))
}

fn secs(at: u64) -> i64 {
    i64::try_from(at).unwrap()
}

#[tokio::test]
async fn a_step_up_asks_google_for_auth_time_and_an_ordinary_sign_in_does_not() {
    let f = Fixture::new().await;
    let app = step_up_app(&f);

    let step_up = start(&app, &one_off_query(&f)).await;
    assert_eq!(
        query_param(&step_up.location, "claims").as_deref(),
        Some(AUTH_TIME_CLAIMS_REQUEST),
        "{}",
        step_up.location
    );
    assert_eq!(
        query_param(&step_up.location, "prompt").as_deref(),
        Some("select_account")
    );

    let ordinary = start(&app, &authorize_query(&f.client_id)).await;
    assert_eq!(query_param(&ordinary.location, "claims"), None);
    assert_eq!(
        query_param(&ordinary.location, "prompt").as_deref(),
        Some("select_account")
    );
}

#[tokio::test]
async fn a_google_session_weeks_old_or_of_unknown_age_does_not_satisfy_a_step_up() {
    let f = Fixture::new().await;
    f.allow("stale.athlete@gmail.com").await;
    let app = step_up_app(&f);

    for (case, auth_time) in [
        ("weeks old", Some(now_secs() - WEEKS_AGO)),
        (
            "just past the window",
            Some(now_secs() - u64::try_from(STEP_UP_MAX_AGE_SECS).unwrap() - 30),
        ),
        ("no auth_time named", None),
        ("an hour ahead", Some(now_secs() + 3600)),
    ] {
        let started = start(&app, &one_off_query(&f)).await;
        let callback = come_back(
            &f,
            &app,
            &started,
            "108000000000000000849",
            "stale.athlete@gmail.com",
            auth_time,
        )
        .await;
        refused_without_session(&callback);
        assert!(
            callback.body_text().contains(NOT_FRESH),
            "{case}: {}",
            callback.body_text()
        );
    }
}

#[tokio::test]
async fn a_google_sign_in_inside_the_window_satisfies_a_step_up_at_googles_time() {
    let f = Fixture::new().await;
    f.allow("fresh.athlete@gmail.com").await;
    let app = step_up_app(&f);

    let signed_in_at = now_secs() - 30;
    let started = start(&app, &one_off_query(&f)).await;
    let callback = come_back(
        &f,
        &app,
        &started,
        "108000000000000000850",
        "fresh.athlete@gmail.com",
        Some(signed_in_at),
    )
    .await;

    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    assert!(callback
        .header("location")
        .unwrap()
        .starts_with("/oauth2/authorize?"));
    assert_eq!(
        session_auth_time(&f, &callback),
        Some(secs(signed_in_at)),
        "the session records when Google authenticated, not the callback"
    );
}

#[tokio::test]
async fn an_ordinary_google_sign_in_never_records_the_callbacks_time() {
    let f = Fixture::new().await;
    f.allow("ordinary.athlete@gmail.com").await;
    let app = step_up_app(&f);

    // Google named no auth_time: the session records no sign-in time, so a
    // later step-up sends the athlete to sign in again.
    let started = start(&app, &authorize_query(&f.client_id)).await;
    let callback = come_back(
        &f,
        &app,
        &started,
        "108000000000000000851",
        "ordinary.athlete@gmail.com",
        None,
    )
    .await;
    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    assert_eq!(session_auth_time(&f, &callback), None);

    // Google named a weeks-old one: the session records exactly that.
    let weeks_ago = now_secs() - WEEKS_AGO;
    let started = start(&app, &authorize_query(&f.client_id)).await;
    let callback = come_back(
        &f,
        &app,
        &started,
        "108000000000000000851",
        "ordinary.athlete@gmail.com",
        Some(weeks_ago),
    )
    .await;
    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    assert_eq!(session_auth_time(&f, &callback), Some(secs(weeks_ago)));
}

/// The session an ordinary Google sign-in mints (no `auth_time`, or Google's
/// weeks-old one) is a real sign-in, but never a fresh one: carried on to a
/// one-off question it is sent to sign in again, while a Google sign-in
/// inside the window goes on to the request.
#[tokio::test]
async fn an_ordinary_google_session_signs_in_again_before_a_one_off_question() {
    let f = Fixture::new().await;
    f.allow("returning.athlete@gmail.com").await;
    let app = step_up_app(&f);
    let one_off = one_off_query(&f);

    for (case, auth_time) in [
        ("no auth_time named", None),
        ("weeks old", Some(now_secs() - WEEKS_AGO)),
    ] {
        let started = start(&app, &authorize_query(&f.client_id)).await;
        let callback = come_back(
            &f,
            &app,
            &started,
            "108000000000000000852",
            "returning.athlete@gmail.com",
            auth_time,
        )
        .await;
        assert_eq!(callback.status(), 303, "{case}: {}", callback.body_text());
        let answer = authorize_under(&app, &one_off, &callback).await;
        assert!(
            sends_to_sign_in(&answer),
            "bug: {case}: an ordinary Google session reached the one-off question: {} {:?}",
            answer.status(),
            answer.header("location")
        );
    }

    let started = start(&app, &one_off).await;
    let callback = come_back(
        &f,
        &app,
        &started,
        "108000000000000000852",
        "returning.athlete@gmail.com",
        Some(now_secs() - 30),
    )
    .await;
    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    let answer = authorize_under(&app, &one_off, &callback).await;
    assert!(
        !sends_to_sign_in(&answer),
        "premise: a Google sign-in inside the window was sent to sign in again: {:?}",
        answer.header("location")
    );
}

/// An agent-write grant needs a fresh sign-in like a step-up does: started
/// with Google it asks for `auth_time`, a Google sign-in of unknown age or
/// weeks old is refused at the callback, and one inside the window goes on
/// to the request.
#[tokio::test]
async fn an_agent_write_grant_through_google_needs_a_fresh_sign_in() {
    let f = Fixture::new().await;
    f.allow("writer.athlete@gmail.com").await;
    word_agent_write_in(&f.resources.mcp.messaging_strings_registry, &["en"]);
    let app = step_up_app(&f);
    let query = agent_write_query(&f);

    let started = start(&app, &query).await;
    assert_eq!(
        query_param(&started.location, "claims").as_deref(),
        Some(AUTH_TIME_CLAIMS_REQUEST),
        "bug: an agent-write start did not ask Google for auth_time: {}",
        started.location
    );

    for (case, auth_time) in [
        ("no auth_time named", None),
        ("weeks old", Some(now_secs() - WEEKS_AGO)),
    ] {
        let started = start(&app, &query).await;
        let callback = come_back(
            &f,
            &app,
            &started,
            "108000000000000000853",
            "writer.athlete@gmail.com",
            auth_time,
        )
        .await;
        refused_without_session(&callback);
        assert!(
            callback.body_text().contains(NOT_FRESH),
            "bug: {case}: an agent-write grant took a Google sign-in that is not fresh: {}",
            callback.body_text()
        );
    }

    let started = start(&app, &query).await;
    let callback = come_back(
        &f,
        &app,
        &started,
        "108000000000000000853",
        "writer.athlete@gmail.com",
        Some(now_secs() - 30),
    )
    .await;
    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    assert!(
        callback
            .header("location")
            .is_some_and(|location| location.starts_with("/oauth2/authorize?")),
        "premise: a fresh Google sign-in goes on to the agent-write request: {:?}",
        callback.header("location")
    );
}
