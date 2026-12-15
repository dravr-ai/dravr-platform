// ABOUTME: The legal gate on the pages a chat link opens: the connect picker and its pages, the hosted sign-in and the import page
// ABOUTME: An owing account is refused there as its chat is, the link left unspent; an account that accepted is served (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The legal gate on a chat's link pages (stage 2)
//!
//! A chat hands its linked athlete links that act for them without a
//! session: the connect picker, the hosted provider sign-in page and its
//! calls, the hosted import page. Each is admitted as the athlete's channel link is: an
//! account that owes the Terms is refused there, in words written for a page,
//! and the connect link it opened is not spent, so it opens once the
//! athlete has accepted.

use std::sync::Arc;

use axum::http::StatusCode;
use axum::Router;
use pierre_contremaitre::hosted_strings::KEY_HOSTED_ERROR_LEGAL_REQUIRED;
use pierre_core::constants::oauth_providers::STRAVA_ARCHIVE;
use pierre_core::html::escape_html_attribute;
use pierre_core::models::{LegalRequirement, TenantId, SUPPORTED_LOCALES};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::provider_link_token::{
    mint_connect_link_token, mint_import_link_token, mint_link_token, verify_link_token,
    MintProviderLinkTokenArgs, CONNECT_PROVIDER, HOSTED_SIGNIN_PATH,
};
use pierre_routes_auth::AuthRoutes;
use pierre_test_support::account::accept_current_terms;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::archive_import_test::{call, imports_serving, seed_athlete, strava_export};
use crate::common;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::hosted_signin::{
    connect_session, embedded_page_token, hosted_signin_session, opened_connect_page,
};
use crate::legal_gate::{accepting_athlete, gate_under, owing_athlete, NOTICE_OPEN, NOTICE_OVER};

/// Where the hosted import page's script follows the Strava export import.
const CURRENT: &str = "/providers/connect/import/strava_archive/current";

/// The connect link-token a chat sends the athlete `user_id` of `tenant`.
fn connect_link(resources: &ServerContext, user_id: Uuid, tenant: TenantId) -> String {
    mint_connect_link_token(
        user_id,
        tenant.as_uuid(),
        "telegram",
        None,
        &resources.auth.admin_jwt_secret,
    )
    .expect("a connect token")
}

/// The import link-token the hosted import page holds for that athlete.
fn import_link(resources: &ServerContext, user_id: Uuid, tenant: TenantId) -> String {
    let connect = connect_link(resources, user_id, tenant);
    let claims = verify_link_token(&connect, &resources.auth.admin_jwt_secret, CONNECT_PROVIDER)
        .expect("the connect token verifies");
    mint_import_link_token(&claims, STRAVA_ARCHIVE, &resources.auth.admin_jwt_secret)
        .expect("an import token")
}

/// Whether `html` tells the athlete, in some language, to message the bot
/// for the Terms: the page's own refusal line, not the chat's.
fn shows_the_terms_line(resources: &ServerContext, html: &str) -> bool {
    SUPPORTED_LOCALES.iter().any(|locale| {
        let line = resources
            .mcp
            .messaging_strings_registry
            .get(KEY_HOSTED_ERROR_LEGAL_REQUIRED, locale);
        html.contains(&escape_html_attribute(&line))
    })
}

#[tokio::test]
async fn the_connect_picker_refuses_an_owing_account_and_keeps_its_link() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "picker").await;
    let link = connect_link(&resources, athlete.user.id, athlete.tenant_id);
    let routes = || AuthRoutes::routes(resources.auth_routes_context());
    let open = || {
        AxumTestRequest::get(&format!(
            "/providers/connect?token={}",
            urlencoding::encode(&link)
        ))
        .header("accept-language", "en")
    };

    let refused = open().send(routes()).await;
    assert_ne!(
        refused.status(),
        303,
        "bug: an owing account's connect link opened a session"
    );
    let page = refused.text();
    assert!(
        shows_the_terms_line(&resources, &page),
        "bug: the picker tells an owing account to accept the Terms: {page}"
    );
    assert!(
        !page.contains("id=\"phase-credentials\"") && !page.contains("token: \""),
        "bug: the picker rendered for an owing account: {page}"
    );

    // The refusal spent nothing: once accepted, the same link opens.
    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let opened = open().send(routes()).await;
    assert_eq!(
        opened.status(),
        303,
        "bug: the link refused for the Terms opens once they are accepted: {}",
        opened.text()
    );
}

/// The hosted sign-in page the chat link `link` opens.
async fn open_sign_in(resources: &ServerContext, link: &str) -> (u16, String) {
    let response = AxumTestRequest::get(&format!(
        "{HOSTED_SIGNIN_PATH}?token={}",
        urlencoding::encode(link)
    ))
    .send(AuthRoutes::routes(resources.auth_routes_context()))
    .await;
    (response.status(), response.text())
}

#[tokio::test]
async fn the_hosted_sign_in_page_refuses_an_owing_account_and_keeps_its_link() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "signin-page").await;
    let link = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id: athlete.user.id,
            tenant_id: athlete.tenant_id.as_uuid(),
            provider: "sciotte",
            target: "garmin",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
    .expect("a sign-in link");
    let (status, page) = open_sign_in(&resources, &link).await;
    assert_eq!(status, 200, "the refusal is a rendered page: {page}");
    assert!(
        shows_the_terms_line(&resources, &page),
        "bug: the sign-in page tells an owing account to accept the Terms: {page}"
    );
    assert!(
        !page.contains("token: \""),
        "bug: the sign-in page minted a session for an owing account: {page}"
    );

    // The refusal spent nothing: once accepted, the same link opens the form.
    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let (status, page) = open_sign_in(&resources, &link).await;
    assert_eq!(status, 200, "the sign-in page renders: {page}");
    assert!(
        !embedded_page_token(&page).is_empty(),
        "bug: the link refused for the Terms opens once they are accepted"
    );
}

/// The sign-in session the hosted page mints for `user_id` of `tenant`.
fn signin_session(resources: &ServerContext, user_id: Uuid, tenant: TenantId) -> String {
    hosted_signin_session(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant.as_uuid(),
            provider: "sciotte",
            target: "garmin",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
}

/// The hosted sign-in's call with the session its page minted, for `user_id`.
async fn sign_in(resources: &ServerContext, user_id: Uuid, tenant: TenantId) -> (u16, Value) {
    let session = signin_session(resources, user_id, tenant);
    let response = AxumTestRequest::post("/api/providers/sciotte/login")
        .header("authorization", &format!("Bearer {session}"))
        .json(&json!({
            "email": "athlete@example.com",
            "password": "secret",
            "target": "garmin",
            "tos_consent": true,
        }))
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    (response.status(), response.json())
}

#[tokio::test]
async fn the_hosted_sign_in_refuses_an_owing_account_and_serves_an_accepted_one() {
    let resources = common::create_test_server_resources().await.unwrap();

    let owing = owing_athlete(&resources, "signin-owing").await;
    let (status, body) = sign_in(&resources, owing.user.id, owing.tenant_id).await;
    assert_eq!(status, 403, "bug: an owing account signed in: {body}");
    assert_eq!(
        body["code"], "LegalAcceptanceRequired",
        "bug: the hosted sign-in refuses an owing account for the Terms: {body}"
    );

    let accepted = accepting_athlete(&resources, "signin-accepted").await;
    let (status, body) = sign_in(&resources, accepted.user.id, accepted.tenant_id).await;
    assert_ne!(status, 401, "the page's session reaches the route: {body}");
    assert_ne!(
        body["code"], "LegalAcceptanceRequired",
        "bug: an account that accepted was refused for the Terms: {body}"
    );
}

/// What the sign-in page asks when it comes back to the foreground, for
/// `user_id`, with the session its page minted.
async fn ask_connected(resources: &ServerContext, user_id: Uuid, tenant: TenantId) -> (u16, Value) {
    let session = signin_session(resources, user_id, tenant);
    let response = AxumTestRequest::post("/api/providers/signin/connected")
        .header("authorization", &format!("Bearer {session}"))
        .json(&json!({ "target": "garmin" }))
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    (response.status(), response.json())
}

#[tokio::test]
async fn the_sign_in_pages_connected_check_refuses_an_owing_account_and_serves_an_accepted_one() {
    let resources = common::create_test_server_resources().await.unwrap();

    let owing = owing_athlete(&resources, "connected-owing").await;
    let (status, body) = ask_connected(&resources, owing.user.id, owing.tenant_id).await;
    assert_eq!(
        status, 403,
        "bug: an owing account read its connections: {body}"
    );
    assert_eq!(
        body["code"], "LegalAcceptanceRequired",
        "bug: the connected check refuses an owing account for the Terms: {body}"
    );

    let accepted = accepting_athlete(&resources, "connected-accepted").await;
    let (status, body) = ask_connected(&resources, accepted.user.id, accepted.tenant_id).await;
    assert_eq!(
        status, 200,
        "bug: an account that accepted reads whether it is connected: {body}"
    );
}

#[tokio::test]
async fn the_hosted_import_page_refuses_an_owing_account_and_serves_an_accepted_one() {
    let (imports, _) = imports_serving(strava_export());
    let resources = common::create_test_server_resources_with_archive_imports(imports)
        .await
        .expect("a server context");

    let accepted = seed_athlete(&resources, "import-accepted").await;
    let token = import_link(&resources, accepted.user_id, accepted.tenant);
    let (status, body) = call(&resources, "GET", CURRENT, &token, None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: an account that accepted follows its import: {body}"
    );

    let owing = owing_athlete(&resources, "import-owing").await;
    let token = import_link(&resources, owing.user.id, owing.tenant_id);
    let (status, body) = call(&resources, "GET", CURRENT, &token, None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "bug: an owing account's import link was served: {body}"
    );
    assert_eq!(
        body["code"], "LegalAcceptanceRequired",
        "bug: the import page refuses an owing account for the Terms: {body}"
    );
}

/// A server whose Strava OAuth app is configured, on the loopback origin the
/// redirect allowlist accepts: the server an OAuth start reaches Strava on
/// (`hosted_connect_oauth_state_test`).
async fn strava_server() -> Arc<ServerContext> {
    let mut config = common::test_server_config();
    "http://localhost:8081".clone_into(&mut config.base_url);
    common::create_test_server_resources_with_config(config)
        .await
        .unwrap()
}

/// The picker's OAuth start, posted with the connect session `session`.
async fn connect_oauth_start(
    resources: &ServerContext,
    session: &str,
) -> (u16, Option<String>, String) {
    let response = AxumTestRequest::post("/api/providers/connect/oauth-init")
        .form(&[("token", session), ("provider", "strava")])
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    (
        response.status(),
        response.header("location").map(str::to_owned),
        response.text(),
    )
}

#[tokio::test]
async fn the_pickers_oauth_start_refuses_an_owing_account_and_starts_once_accepted() {
    let resources = strava_server().await;
    let athlete = owing_athlete(&resources, "connect-start").await;
    let link = connect_link(&resources, athlete.user.id, athlete.tenant_id);
    let session = connect_session(&link, &resources.auth.admin_jwt_secret);

    let (status, location, page) = connect_oauth_start(&resources, &session).await;
    assert_eq!(status, 200, "the refusal is a rendered page: {page}");
    assert_eq!(
        location, None,
        "bug: an owing account's OAuth start redirected"
    );
    assert!(
        shows_the_terms_line(&resources, &page),
        "bug: the OAuth start tells an owing account to accept the Terms: {page}"
    );

    // The refusal spent nothing: once accepted, the same session starts.
    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let (status, location, page) = connect_oauth_start(&resources, &session).await;
    assert_eq!(
        status, 302,
        "bug: the session refused for the Terms starts once they are accepted: {page}"
    );
    assert!(
        location
            .as_deref()
            .is_some_and(|to| to.contains("client_id=")),
        "the start reaches Strava's authorization: {location:?}"
    );
}

/// The hosted sign-in's OAuth fallback, posted with the sign-in session
/// `session` its page minted.
async fn sign_in_oauth_start(
    resources: &ServerContext,
    session: &str,
) -> (u16, Option<String>, String) {
    let response = AxumTestRequest::post("/api/providers/signin/oauth-init")
        .form(&[("token", session), ("locale", "en")])
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    (
        response.status(),
        response.header("location").map(str::to_owned),
        response.text(),
    )
}

#[tokio::test]
async fn the_sign_ins_oauth_start_refuses_an_owing_account_and_starts_once_accepted() {
    let resources = strava_server().await;
    let athlete = owing_athlete(&resources, "signin-start").await;
    // The session the sign-in page mints for a Strava sign-in.
    let session = hosted_signin_session(
        &MintProviderLinkTokenArgs {
            user_id: athlete.user.id,
            tenant_id: athlete.tenant_id.as_uuid(),
            provider: "sciotte",
            target: "strava",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    );

    let (status, location, page) = sign_in_oauth_start(&resources, &session).await;
    assert_eq!(status, 200, "the refusal is a rendered page: {page}");
    assert_eq!(
        location, None,
        "bug: an owing account's sign-in fallback redirected"
    );
    assert!(
        shows_the_terms_line(&resources, &page),
        "bug: the sign-in fallback tells an owing account to accept the Terms: {page}"
    );

    // The refusal spent nothing: once accepted, the same session starts.
    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let (status, location, page) = sign_in_oauth_start(&resources, &session).await;
    assert_eq!(
        status, 302,
        "bug: an account that accepted starts the sign-in's fallback: {page}"
    );
    assert!(
        location
            .as_deref()
            .is_some_and(|to| to.contains("client_id=")),
        "the fallback reaches Strava's authorization: {location:?}"
    );
}

/// The hosted page at `url` as the browser holding `cookie` opens it.
async fn open_page(resources: &ServerContext, url: &str, cookie: &str) -> (u16, String) {
    let response = AxumTestRequest::get(url)
        .header("cookie", cookie)
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    (response.status(), response.text())
}

/// The hosted Intervals.icu page and its POST target.
#[cfg(feature = "provider-intervals-icu")]
const INTERVALS_PAGE: &str = "/providers/connect/intervals_icu";

/// The Intervals.icu form posted with the connect session `session` and a
/// blank key: the form's own check refuses it before Intervals.icu is
/// called, so an admitted account reads that refusal and no test reaches the
/// network.
#[cfg(feature = "provider-intervals-icu")]
async fn submit_blank_key(resources: &ServerContext, session: &str) -> (u16, String) {
    let response = AxumTestRequest::post(INTERVALS_PAGE)
        .form(&[
            ("token", session),
            ("athlete_id", "i123456"),
            ("api_key", "   "),
        ])
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    (response.status(), response.text())
}

#[cfg(feature = "provider-intervals-icu")]
#[tokio::test]
async fn the_intervals_page_refuses_an_owing_account_and_serves_it_once_accepted() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "intervals-page").await;
    let link = connect_link(&resources, athlete.user.id, athlete.tenant_id);
    let (url, cookie) =
        opened_connect_page(INTERVALS_PAGE, &link, &resources.auth.admin_jwt_secret);

    let (status, page) = open_page(&resources, &url, &cookie).await;
    assert_eq!(status, 200, "the refusal is a rendered page: {page}");
    assert!(
        shows_the_terms_line(&resources, &page),
        "bug: the Intervals.icu page tells an owing account to accept the Terms: {page}"
    );
    assert!(
        !page.contains(r#"name="api_key""#),
        "bug: the Intervals.icu form rendered for an owing account: {page}"
    );

    // The refusal spent nothing: once accepted, the same session opens the form.
    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let (status, page) = open_page(&resources, &url, &cookie).await;
    assert_eq!(status, 200, "the form renders: {page}");
    assert!(
        page.contains(r#"name="api_key""#),
        "bug: the page refused for the Terms opens once they are accepted: {page}"
    );
}

#[cfg(feature = "provider-intervals-icu")]
#[tokio::test]
async fn the_intervals_submit_refuses_an_owing_account_before_reading_its_key() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "intervals-submit").await;
    let link = connect_link(&resources, athlete.user.id, athlete.tenant_id);
    let session = connect_session(&link, &resources.auth.admin_jwt_secret);

    let (status, page) = submit_blank_key(&resources, &session).await;
    assert_eq!(
        status, 401,
        "bug: an owing account's Intervals.icu submit was read: {page}"
    );
    assert!(
        shows_the_terms_line(&resources, &page),
        "bug: the submit tells an owing account to accept the Terms: {page}"
    );

    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let (status, page) = submit_blank_key(&resources, &session).await;
    assert_eq!(
        status, 400,
        "bug: an account that accepted reaches the form's own check: {page}"
    );
    assert!(
        !shows_the_terms_line(&resources, &page),
        "bug: an account that accepted was refused for the Terms: {page}"
    );
}

#[tokio::test]
async fn the_import_page_refuses_an_owing_account_and_serves_it_once_accepted() {
    let (imports, _) = imports_serving(strava_export());
    let resources = common::create_test_server_resources_with_archive_imports(imports)
        .await
        .expect("a server context");
    let athlete = owing_athlete(&resources, "import-page").await;
    let link = connect_link(&resources, athlete.user.id, athlete.tenant_id);
    let (url, cookie) = opened_connect_page(
        "/providers/connect/import",
        &link,
        &resources.auth.admin_jwt_secret,
    );

    let (status, page) = open_page(&resources, &url, &cookie).await;
    assert_eq!(status, 200, "the refusal is a rendered page: {page}");
    assert!(
        shows_the_terms_line(&resources, &page),
        "bug: the import page tells an owing account to accept the Terms: {page}"
    );
    assert!(
        !page.contains("token: \""),
        "bug: the import page minted an import token for an owing account: {page}"
    );

    accept_current_terms(&resources.common.repos, athlete.user.id)
        .await
        .unwrap();
    let (status, page) = open_page(&resources, &url, &cookie).await;
    assert_eq!(status, 200, "the import page renders: {page}");
    assert!(
        page.contains("source: \"strava_archive\"") && page.contains("token: \""),
        "bug: the page refused for the Terms opens once they are accepted: {page}"
    );
}

/// The auth routes, their link pages admitting athletes under `required`.
fn routes_under(resources: &ServerContext, required: LegalRequirement) -> Router {
    let mut context = resources.auth_routes_context();
    context.auth_middleware = Arc::new(gate_under(resources, required));
    AuthRoutes::routes(context)
}

/// A picker session opened before a Terms bump outlives it: once the bump's
/// notice runs out, the picker it re-renders from its cookie refuses the
/// account for the Terms, as its chat does.
#[tokio::test]
async fn a_picker_session_is_refused_once_a_terms_bump_blocks_its_account() {
    let resources = common::create_test_server_resources().await.unwrap();
    // Accepted the versions in force today, which the bump makes the previous pair.
    let athlete = accepting_athlete(&resources, "picker-bump").await;
    let link = connect_link(&resources, athlete.user.id, athlete.tenant_id);
    let (url, cookie) = opened_connect_page(
        "/providers/connect",
        &link,
        &resources.auth.admin_jwt_secret,
    );
    let open = |routes: Router| {
        AxumTestRequest::get(&url)
            .header("cookie", &cookie)
            .header("accept-language", "en")
            .send(routes)
    };

    let page = open(routes_under(&resources, NOTICE_OPEN)).await;
    assert_eq!(page.status(), 200);
    let page = page.text();
    assert!(
        page.contains("id=\"phase-credentials\"") && page.contains("token: \""),
        "inside the notice the picker renders from its cookie: {page}"
    );

    let page = open(routes_under(&resources, NOTICE_OVER)).await;
    assert_eq!(page.status(), 200, "the refusal is a rendered page");
    let page = page.text();
    assert!(
        shows_the_terms_line(&resources, &page),
        "bug: past the notice the picker tells the account to accept the Terms: {page}"
    );
    assert!(
        !page.contains("id=\"phase-credentials\"") && !page.contains("token: \""),
        "bug: past the notice the picker rendered for a blocked account: {page}"
    );
}
