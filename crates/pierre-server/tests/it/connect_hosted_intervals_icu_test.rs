// ABOUTME: Integration tests for the hosted Intervals.icu page a chat's connect picker opens: authorization and API-key form
// ABOUTME: Pins the picker card, the authorization offered only with a client, token gating, live validation, storage, key hygiene
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "provider-intervals-icu")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! The hosted connect picker a chat's `/connect` opens offers Intervals.icu,
//! and its card leads to the hosted Intervals.icu page, authorized by the
//! picker's connect session. While the server's Intervals.icu app resolves, the page
//! leads with the athlete's authorization and keeps the athlete id + API key
//! form a coach links with; without one, the form is all it offers. The POST
//! validates the pair against Intervals.icu — stubbed on loopback, as
//! `intervals_icu_link_route_test` does — through the same linking path the
//! web Settings form uses, then redirects to the shared success page.

use crate::common;
use crate::common::{offline_provider_config, offline_provider_registry};
use crate::helpers;
use secrecy::ExposeSecret;

use std::net::SocketAddr;
use std::sync::Arc;

use crate::helpers::starter_browser::owners_routes;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::StatusCode;
use axum::Router;
use helpers::axum_test::AxumTestRequest;
use helpers::hosted_signin::{
    chat_return_signature, connect_page_id, connect_session, connect_session_cookie,
    hidden_form_token, opened_connect_page,
};
use helpers::notify_capture::capture_logs;
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_config::environment::ServerConfig;
use pierre_core::constants::oauth::{NoticeKind, GARMIN, INTERVALS_ICU};
use pierre_core::models::{ConnectionType, TenantId, UserOAuthToken};
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::provider_link_token::{
    mint_connect_link_token, mint_link_token, verify_connect_session_token,
    MintProviderLinkTokenArgs,
};
use pierre_services::provider_notice::consent_state;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// A key no other string in a page or log line could contain by accident.
const SECRET_KEY: &str = "sk-intervals-7f3a9c2e41d8";

/// The form page and its POST target.
const FORM_PATH: &str = "/providers/connect/intervals_icu";

/// The client id the server's Intervals.icu app is configured with, when a
/// test configures one.
const SERVER_CLIENT_ID: &str = "icu_hosted_client";

/// One-shot loopback stub standing in for Intervals.icu. Answers a single
/// request with `status_line` + `body` and returns the captured request head.
async fn stub_once(status_line: &'static str, body: &'static str) -> (String, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut head = Vec::new();
        let mut buf = [0_u8; 1024];
        loop {
            let n = socket.read(&mut buf).await.expect("read request");
            if n == 0 {
                break;
            }
            head.extend_from_slice(&buf[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let response = format!(
            "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket
            .write_all(response.as_bytes())
            .await
            .expect("write response");
        socket.flush().await.expect("flush response");
        String::from_utf8_lossy(&head).into_owned()
    });
    (format!("http://{addr}"), handle)
}

struct Fixture {
    resources: Arc<ServerContext>,
    router: Router,
    user_id: Uuid,
    tenant_id: TenantId,
}

/// The auth router with Intervals.icu pointed at `base_url`, and a user with
/// a tenant for the connect token to name.
async fn setup(base_url: &str) -> Fixture {
    setup_over(base_url, common::test_server_config()).await
}

/// [`setup`] with the server's own Intervals.icu app holding these credentials.
async fn setup_with_app(base_url: &str, client_id: &str, client_secret: &str) -> Fixture {
    setup_over(
        base_url,
        common::test_server_config_with_app(INTERVALS_ICU, client_id, client_secret),
    )
    .await
}

async fn setup_over(base_url: &str, config: ServerConfig) -> Fixture {
    let resources = common::create_test_server_resources_with_config(config)
        .await
        .unwrap();
    let (user_id, _) = common::create_test_user(&resources.agent.database)
        .await
        .unwrap();
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .expect("list tenants")
        .first()
        .expect("user has a tenant")
        .id;
    // These tests pin the pages against their English text; an athlete's own
    // language is `connect_hosted_locale_test`'s subject.
    resources
        .common
        .repos
        .users
        .update_locale(user_id, "en")
        .await
        .expect("store the athlete's locale");

    let mut config = offline_provider_config(INTERVALS_ICU).unwrap();
    base_url.clone_into(&mut config.api_base_url);
    let mut registry = offline_provider_registry();
    registry.set_default_config(INTERVALS_ICU, config);
    let mut context = resources.auth_routes_context();
    context.provider_registry = Arc::new(registry);

    Fixture {
        router: owners_routes(context),
        resources,
        user_id,
        tenant_id,
    }
}

fn connect_token(fixture: &Fixture) -> String {
    mint_connect_link_token(
        fixture.user_id,
        fixture.tenant_id.as_uuid(),
        "telegram",
        None,
        &fixture.resources.auth.admin_jwt_secret,
    )
    .expect("mint connect token")
}

/// The connect session the picker exchanges a fresh connect link for: what
/// the form posts in its hidden field.
fn session_token(fixture: &Fixture) -> String {
    connect_session(
        &connect_token(fixture),
        &fixture.resources.auth.admin_jwt_secret,
    )
}

/// A GET of the form from the browser that opened the connect link `link`:
/// the picker page's id in the URL, its session in the cookie.
fn form_request(fixture: &Fixture, link: &str) -> AxumTestRequest {
    let (url, cookie) =
        opened_connect_page(FORM_PATH, link, &fixture.resources.auth.admin_jwt_secret);
    AxumTestRequest::get(&url).header("cookie", &cookie)
}

/// The cards the picker page embeds, as the page's script reads them.
fn picker_cards(body: &str) -> Vec<serde_json::Value> {
    let start = body.find("providers: ").expect("the page embeds its cards") + "providers: ".len();
    let json = &body[start..];
    let end = json.find(",\n").expect("the card list ends its line");
    serde_json::from_str(&json[..end]).expect("the embedded cards are JSON")
}

async fn stored_token(fixture: &Fixture) -> Option<UserOAuthToken> {
    fixture
        .resources
        .common
        .repos
        .oauth_tokens
        .get_token(fixture.user_id, fixture.tenant_id, INTERVALS_ICU)
        .await
        .expect("read the stored token")
}

async fn intervals_connections(fixture: &Fixture) -> Vec<ConnectionType> {
    fixture
        .resources
        .common
        .repos
        .provider_connections
        .get_for_user(fixture.user_id, Some(fixture.tenant_id))
        .await
        .expect("read connections")
        .into_iter()
        .filter(|c| c.provider == INTERVALS_ICU)
        .map(|c| c.connection_type)
        .collect()
}

// ============================================================================
// The picker offers Intervals.icu
// ============================================================================

#[tokio::test]
async fn picker_offers_intervals_icu_as_an_api_key_card() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", "{}").await;
    let fixture = setup(&base_url).await;
    let token = connect_token(&fixture);

    let resp = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&token)
    ))
    .send_opening_link(fixture.router.clone())
    .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text();

    let cards = picker_cards(&body);
    let card = cards
        .iter()
        .find(|c| c["provider"] == INTERVALS_ICU)
        .unwrap_or_else(|| panic!("the picker offers Intervals.icu: {cards:?}"));
    assert_eq!(card["kind"], "api_key");
    assert_eq!(card["target"], INTERVALS_ICU);
    assert_eq!(card["connected"], false);
    assert_eq!(card["display_name"], "Intervals.icu");
    // The card carries its own destination, and that destination is the form.
    let destination = card["form_url"]
        .as_str()
        .unwrap_or_else(|| panic!("an api_key card names its hosted form: {card}"));
    assert!(
        destination.starts_with(&format!("{FORM_PATH}?p=")) && !destination.contains("token="),
        "the card's URL names its picker page and carries no token: {destination}"
    );
    // The form, from a browser holding a picker session's cookie.
    let session = connect_session(
        &connect_token(&fixture),
        &fixture.resources.auth.admin_jwt_secret,
    );
    let form = AxumTestRequest::get(&format!(
        "{FORM_PATH}?p={}",
        connect_page_id(&session, &fixture.resources.auth.admin_jwt_secret)
    ))
    .header(
        "cookie",
        &connect_session_cookie(&session, &fixture.resources.auth.admin_jwt_secret),
    )
    .send(fixture.router.clone())
    .await;
    assert_eq!(form.status(), 200);
    let form = form.text();
    assert!(
        form.contains(r#"name="athlete_id""#) && form.contains(r#"name="api_key""#),
        "the card's destination is the athlete id + API key form: {form}"
    );
    // Only a card with a hosted form of its own carries one.
    for other in cards.iter().filter(|c| c["provider"] != INTERVALS_ICU) {
        assert!(other.get("form_url").is_none(), "{other}");
    }
    stub.abort();
}

/// With the server's app configured, the card is an authorization, its page
/// leads with the authorization start, and the coach's key form stays below
/// it as the page's second action. The start it links to reaches
/// Intervals.icu's own authorization page under the server's app.
#[tokio::test]
async fn with_a_client_the_page_leads_with_the_authorization_and_keeps_the_key_form() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", "{}").await;
    let fixture = setup_with_app(&base_url, SERVER_CLIENT_ID, "icu_hosted_secret").await;
    let token = connect_token(&fixture);

    let body = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&token)
    ))
    .send_opening_link(fixture.router.clone())
    .await
    .text();
    let cards = picker_cards(&body);
    let card = cards
        .iter()
        .find(|c| c["provider"] == INTERVALS_ICU)
        .expect("the picker offers Intervals.icu");
    assert_eq!(card["kind"], "oauth", "the card reads as an authorization");
    assert!(
        card["form_url"]
            .as_str()
            .is_some_and(|url| url.starts_with(&format!("{FORM_PATH}?p="))),
        "the card still opens the hosted page, where a coach finds the key form"
    );

    // The picker's open burned its link: the form opens from a fresh one.
    let page = form_request(&fixture, &connect_token(&fixture))
        .send(fixture.router.clone())
        .await;
    assert_eq!(page.status(), 200);
    let page = page.text();
    assert!(
        page.contains(r#"<div id="authorize">"#),
        "the authorization is shown: {page}"
    );
    assert!(
        page.contains(r#"<form method="post" action="/api/providers/connect/oauth-init">"#)
            && page.contains(r#"<input type="hidden" name="provider" value="intervals_icu">"#)
            && page.contains(r#"id="authorize-intervals""#),
        "the authorization posts the session to the picker's OAuth start: {page}"
    );
    assert!(
        !page.contains("token="),
        "no URL on the page carries a token: {page}"
    );
    let session = hidden_form_token(&page).to_owned();
    assert!(
        page.contains(r#"name="athlete_id""#) && page.contains(r#"name="api_key""#),
        "the coach's key form stays"
    );
    assert!(
        page.contains(r#"class="btn btn-secondary btn-block" id="submit-api-key""#),
        "the authorization is the page's one primary action"
    );
    assert!(!page.contains("{{"), "no placeholder survives the render");

    let resp = AxumTestRequest::post("/api/providers/connect/oauth-init")
        .form(&[("token", session.as_str()), ("provider", INTERVALS_ICU)])
        .send(fixture.router.clone())
        .await;
    assert_eq!(resp.status(), 302, "{}", resp.text());
    let location = resp
        .header("location")
        .expect("the start redirects")
        .to_owned();
    assert!(
        location.starts_with("https://intervals.icu/oauth/authorize?"),
        "the start reaches Intervals.icu's authorization page: {location}"
    );
    assert!(
        location.contains(&format!("client_id={SERVER_CLIENT_ID}")),
        "under the server's app: {location}"
    );
    stub.abort();
}

/// With no client to run under, the page is the key form alone and its
/// submit is the primary action: nothing offers an authorization that would
/// reach Intervals.icu with no app.
#[tokio::test]
async fn without_a_client_the_page_offers_only_the_key_form() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", "{}").await;
    let fixture = setup(&base_url).await;
    let token = connect_token(&fixture);

    let page = form_request(&fixture, &token)
        .send(fixture.router.clone())
        .await
        .text();

    assert!(
        page.contains(r#"<div id="authorize" hidden>"#),
        "the placeholder app offers no authorization: {page}"
    );
    assert!(
        page.contains(r#"class="btn btn-primary btn-block" id="submit-api-key""#),
        "the key form is the page's primary action"
    );
    stub.abort();
}

#[tokio::test]
async fn picker_shows_intervals_icu_connected_once_linked() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", "{}").await;
    let fixture = setup(&base_url).await;
    fixture
        .resources
        .common
        .repos
        .provider_connections
        .register_connection(
            fixture.user_id,
            fixture.tenant_id,
            INTERVALS_ICU,
            &ConnectionType::Manual,
            None,
        )
        .await
        .expect("register connection");
    let token = connect_token(&fixture);

    let body = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&token)
    ))
    .send_opening_link(fixture.router.clone())
    .await
    .text();
    let cards = picker_cards(&body);
    let card = cards
        .iter()
        .find(|c| c["provider"] == INTERVALS_ICU)
        .expect("the picker offers Intervals.icu");
    assert_eq!(card["connected"], true);
    stub.abort();
}

// ============================================================================
// GET /providers/connect/intervals_icu
// ============================================================================

#[tokio::test]
async fn form_page_renders_the_fields_for_a_valid_connect_token() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", "{}").await;
    let fixture = setup(&base_url).await;
    let token = connect_token(&fixture);

    let resp = form_request(&fixture, &token)
        .send(fixture.router.clone())
        .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text();

    assert!(body.contains(
        r#"<form id="api-key-form" method="post" action="/providers/connect/intervals_icu">"#
    ));
    assert!(body.contains(r#"name="athlete_id""#), "athlete id field");
    assert!(
        body.contains(r#"<input type="password" id="api_key" name="api_key""#),
        "the API key is a password field"
    );
    let hidden = hidden_form_token(&body);
    assert_ne!(
        hidden, token,
        "the form never carries the connect link-token"
    );
    verify_connect_session_token(hidden, &fixture.resources.auth.admin_jwt_secret)
        .expect("the form carries the connect session its open minted");
    assert!(
        body.contains("Linked from Telegram"),
        "the page names the chat"
    );
    assert!(
        body.contains(r#"class="alert alert-error" role="alert" hidden>"#),
        "no error banner shows on a fresh form"
    );
    assert!(
        body.contains("@media (prefers-color-scheme: dark)"),
        "the page draws with the shared Boreal sheet"
    );
    assert!(!body.contains("{{"), "no placeholder survives the render");
    stub.abort();
}

#[tokio::test]
async fn form_page_refuses_a_missing_token() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", "{}").await;
    let fixture = setup(&base_url).await;

    let body = AxumTestRequest::get(FORM_PATH)
        .header("accept-language", "en")
        .send(fixture.router.clone())
        .await
        .text();
    assert!(body.contains("This link is incomplete."), "{body}");
    assert!(
        !body.contains(r#"name="api_key""#),
        "no form without a token"
    );
    stub.abort();
}

#[tokio::test]
async fn form_page_refuses_a_cookie_that_holds_no_connect_session() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", "{}").await;
    let fixture = setup(&base_url).await;
    // A narrow per-provider token is refused as a forged one is: only the
    // connect scope opens this form.
    let narrow = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id: fixture.user_id,
            tenant_id: fixture.tenant_id.as_uuid(),
            provider: "sciotte",
            target: "strava",
            channel: "telegram",
            channel_thread: None,
        },
        &fixture.resources.auth.admin_jwt_secret,
    )
    .unwrap();

    // Under a page id, a cookie holding anything but that page's connect
    // session opens no form: a forged value, a narrow link, a raw connect link.
    let page_id = Uuid::new_v4();
    for token in [
        "not-a-jwt",
        narrow.as_str(),
        connect_token(&fixture).as_str(),
    ] {
        let body = AxumTestRequest::get(&format!("{FORM_PATH}?p={page_id}"))
            .header("cookie", &format!("dravr_connect_{page_id}={token}"))
            .header("accept-language", "en")
            .send(fixture.router.clone())
            .await
            .text();
        assert!(
            !body.contains(r#"name="api_key""#),
            "{token}: no form: {body}"
        );
        assert!(
            !body.contains(r#"name="token""#),
            "{token}: no session: {body}"
        );
    }
    stub.abort();
}

// ============================================================================
// POST /providers/connect/intervals_icu
// ============================================================================

#[tokio::test]
async fn posting_valid_credentials_links_the_account_and_redirects_to_success() {
    let (base_url, stub) = stub_once(
        "HTTP/1.1 200 OK",
        r#"{"id":"i123456","name":"Test Athlete"}"#,
    )
    .await;
    let fixture = setup(&base_url).await;
    let token = session_token(&fixture);

    let (logs, guard) = capture_logs();
    let resp = AxumTestRequest::post(FORM_PATH)
        .form(&[
            ("token", token.as_str()),
            ("athlete_id", " i123456 "),
            ("api_key", SECRET_KEY),
        ])
        .send(fixture.router.clone())
        .await;
    drop(guard);

    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    // The athlete's locale rides along, so the success page is written in it
    // too; the token goes into no URL (carnet#1874). The fixture stores the
    // athlete's locale as "en".
    let location = resp.header("location").expect("a redirect").to_owned();
    assert_eq!(
        location,
        format!(
            "/providers/connect/success?channel=telegram&target=intervals_icu&locale=en&tenant={}&chat_sig={}",
            fixture.tenant_id,
            chat_return_signature(
                &fixture.resources.auth.admin_jwt_secret,
                &fixture.tenant_id.to_string(),
                "telegram",
            ),
        ),
        "the redirect carries the athlete's stored locale, the tenant whose bot the page \
         opens (carnet#2061), and no token"
    );
    assert!(
        !location.contains(&*urlencoding::encode(&token)),
        "the connect session goes into no redirect URL: {location}"
    );
    let success = AxumTestRequest::get(&location)
        .send(fixture.router.clone())
        .await
        .text();
    assert!(
        success.contains("<h1>Intervals.icu connected</h1>"),
        "{success}"
    );

    // Validated live, with the athlete id in the path only.
    let head = stub.await.expect("stub task joins");
    assert!(
        head.starts_with("GET /api/v1/athlete/i123456 "),
        "athlete id addresses the path; got head: {head}"
    );

    // Stored under the token's own user and tenant, as the Settings form does.
    let stored = stored_token(&fixture).await.expect("the key is stored");
    assert_eq!(stored.access_token.expose_secret(), SECRET_KEY);
    assert_eq!(stored.provider_user_id.as_deref(), Some("i123456"));
    assert_eq!(stored.token_type, "api_key");
    assert_eq!(stored.tenant_id, fixture.tenant_id.to_string());
    assert_eq!(
        intervals_connections(&fixture).await,
        vec![ConnectionType::Manual]
    );

    let lines = logs.events();
    assert!(
        lines
            .iter()
            .any(|l| l.event == "Hosted connect: Intervals.icu linked"),
        "the link is logged"
    );
    for line in &lines {
        assert!(
            !line.event.contains(SECRET_KEY)
                && line.fields.values().all(|v| !v.contains(SECRET_KEY)),
            "the API key reached a log line: {line:?}"
        );
    }
}

/// carnet#1953: intervals.icu relays a Garmin watch's recordings, so the
/// picker asks the Garmin AI box before it opens this page. The ticked box
/// rides the page's URL; the page writes back only the boxes a connect to
/// Intervals.icu offers, in both of its forms, and the key form's submit
/// records them with the link.
#[tokio::test]
async fn the_boxes_ticked_on_the_picker_ride_both_forms_and_the_link_records_them() {
    let (base_url, stub) = stub_once(
        "HTTP/1.1 200 OK",
        r#"{"id":"i123456","name":"Test Athlete"}"#,
    )
    .await;
    let fixture = setup(&base_url).await;
    let (url, cookie) = opened_connect_page(
        &format!("{FORM_PATH}?consents=garmin,garmin_workout_transfer"),
        &connect_token(&fixture),
        &fixture.resources.auth.admin_jwt_secret,
    );
    let page = AxumTestRequest::get(&url)
        .header("cookie", &cookie)
        .send(fixture.router.clone())
        .await
        .text();
    assert_eq!(
        page.matches(r#"<input type="hidden" name="consents" value="garmin">"#)
            .count(),
        2,
        "bug: the authorization and the key form do not both carry the ticked box alone: {page}"
    );
    assert!(!page.contains("{{"), "no placeholder survives the render");
    let session = hidden_form_token(&page).to_owned();

    let resp = AxumTestRequest::post(FORM_PATH)
        .form(&[
            ("token", session.as_str()),
            ("athlete_id", "i123456"),
            ("api_key", SECRET_KEY),
            ("consents", GARMIN),
        ])
        .send(fixture.router.clone())
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER, "{}", resp.body_text());
    stub.await.expect("stub task joins");
    assert_eq!(
        consent_state(
            &fixture.resources.common.repos,
            fixture.tenant_id.as_uuid(),
            fixture.user_id,
            GARMIN,
            NoticeKind::AiConsent,
        )
        .await,
        Some(true),
        "bug: the Garmin AI box ticked on the picker was not recorded with the link"
    );
}

#[tokio::test]
async fn the_success_page_names_intervals_icu() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", "{}").await;
    let fixture = setup(&base_url).await;

    let body =
        AxumTestRequest::get("/providers/connect/success?channel=telegram&target=intervals_icu")
            .header("accept-language", "en")
            .send(fixture.router.clone())
            .await
            .text();
    assert!(body.contains("Intervals.icu connected"), "{body}");
    assert!(body.contains("return to Telegram"), "{body}");
    stub.abort();
}

#[tokio::test]
async fn posting_rejected_credentials_reshows_the_form_and_stores_nothing() {
    let (base_url, stub) = stub_once("HTTP/1.1 401 Unauthorized", "{}").await;
    let fixture = setup(&base_url).await;
    let token = session_token(&fixture);

    let (logs, guard) = capture_logs();
    let resp = AxumTestRequest::post(FORM_PATH)
        .form(&[
            ("token", token.as_str()),
            ("athlete_id", "i123456"),
            ("api_key", SECRET_KEY),
        ])
        .send(fixture.router.clone())
        .await;
    drop(guard);

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = resp.text();
    assert!(
        body.contains("Intervals.icu rejected those credentials"),
        "the page names the problem: {body}"
    );
    assert!(
        body.contains(r#"class="alert alert-error" role="alert">"#),
        "the error banner is shown"
    );
    assert!(
        body.contains(r#"name="athlete_id" value="i123456""#),
        "the athlete id is refilled"
    );
    assert!(
        body.contains(&format!(r#"name="token" value="{token}""#)),
        "the retry keeps the connect session"
    );
    assert!(
        !body.contains(SECRET_KEY),
        "the API key is never rendered back"
    );

    assert!(stored_token(&fixture).await.is_none(), "nothing is stored");
    assert_eq!(intervals_connections(&fixture).await, []);

    stub.await.expect("stub task joins");
    let lines = logs.events();
    assert!(
        lines
            .iter()
            .any(|l| l.event == "Hosted connect: Intervals.icu credentials refused"),
        "the refusal is logged"
    );
    for line in &lines {
        assert!(
            !line.event.contains(SECRET_KEY)
                && line.fields.values().all(|v| !v.contains(SECRET_KEY)),
            "the API key reached a log line: {line:?}"
        );
    }
}

#[tokio::test]
async fn posting_an_empty_api_key_is_refused_before_intervals_icu_is_called() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", r#"{"id":"i123456"}"#).await;
    let fixture = setup(&base_url).await;
    let token = session_token(&fixture);

    let resp = AxumTestRequest::post(FORM_PATH)
        .form(&[
            ("token", token.as_str()),
            ("athlete_id", "i123456"),
            ("api_key", "   "),
        ])
        .send(fixture.router.clone())
        .await;

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = resp.text();
    assert!(body.contains("Enter your API key."), "{body}");
    assert!(
        !body.contains("api_key is required"),
        "the JSON route's error text is not the page's: {body}"
    );
    assert!(stored_token(&fixture).await.is_none());
    assert!(!stub.is_finished(), "Intervals.icu is never called");
    stub.abort();
}

#[tokio::test]
async fn posting_with_a_bad_token_is_rejected_and_stores_nothing() {
    let (base_url, stub) = stub_once("HTTP/1.1 200 OK", r#"{"id":"i123456"}"#).await;
    let fixture = setup(&base_url).await;

    for token in ["", "not-a-jwt"] {
        let resp = AxumTestRequest::post(FORM_PATH)
            .form(&[
                ("token", token),
                ("athlete_id", "i123456"),
                ("api_key", SECRET_KEY),
            ])
            .header("accept-language", "en")
            .send(fixture.router.clone())
            .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "token {token:?}");
        let body = resp.text();
        assert!(
            body.contains("This link is incomplete.") || body.contains("invalid or has expired"),
            "token {token:?}: {body}"
        );
        assert!(!body.contains(SECRET_KEY));
    }

    assert!(stored_token(&fixture).await.is_none(), "nothing is stored");
    assert_eq!(intervals_connections(&fixture).await, []);
    assert!(!stub.is_finished(), "Intervals.icu is never called");
    stub.abort();
}

// ============================================================================
// Through the server's own router, CSRF layer included
// ============================================================================

/// An athlete signed in to the web app carries its session cookie to the
/// hosted form, and an HTML form cannot send `X-CSRF-Token`. The CSRF layer
/// lets the POST through — the connect session in its body is what
/// authorizes it — so the form's own handler answers: here it refuses an
/// empty key with the form again, where the CSRF layer would answer 401.
#[tokio::test]
async fn a_web_app_session_cookie_does_not_refuse_the_form_post() {
    common::init_server_config();
    let resources = common::create_test_server_resources().await.unwrap();
    let (user, session) = common::create_test_tenant(&resources, "intervals-csrf@example.test")
        .await
        .unwrap();
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user.id)
        .await
        .expect("list tenants")
        .first()
        .expect("user has a tenant")
        .id;
    resources
        .common
        .repos
        .users
        .update_locale(user.id, "en")
        .await
        .expect("store the athlete's locale");
    let token = mint_connect_link_token(
        user.id,
        tenant_id.as_uuid(),
        "telegram",
        None,
        &resources.auth.admin_jwt_secret,
    )
    .expect("mint connect token");
    let token = connect_session(&token, &resources.auth.admin_jwt_secret);
    // The web app's cookie: the one the CSRF layer demands a header for.
    let cookie = format!("{}={session}", auth_cookie_name());
    let app = ProviderToolRouter::build_http_app(&resources)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_645))));

    let resp = AxumTestRequest::post(FORM_PATH)
        .header("cookie", &cookie)
        .form(&[
            ("token", token.as_str()),
            ("athlete_id", "i123456"),
            ("api_key", "   "),
        ])
        .send(app)
        .await;

    let status = resp.status();
    let body = resp.text();
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "the form handler answers, not the CSRF layer: {body}"
    );
    assert!(body.contains("Enter your API key."), "{body}");
    assert!(
        body.contains(r#"name="athlete_id" value="i123456""#),
        "the form is shown again with the athlete id refilled: {body}"
    );
}
