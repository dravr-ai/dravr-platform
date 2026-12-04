// ABOUTME: A failed sign-in on a hosted page goes on to the sign-in extension, then the provider's OAuth (carnet#1617)
// ABOUTME: Pins both pages' extension script and store listings, the OAuth fallback they offer, and the starts that authorize a dead grant

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The hosted pages' fallback after a failed sign-in (carnet#1617).
//
// This `//!` precedes the module-level `#![cfg]` so the docs survive a build
// without the features.
//
// The hosted connect picker and the hosted sign-in (every chat reconnect
// link and every dead grant's OAuth start lands there) sign in with the
// account first. A failure offers the Dravr sign-in extension where the
// browser can run one, then the provider's OAuth where the card may fall
// back to it. That OAuth start says the sign-in failed (`sign_in_blocked`),
// so a dead grant is authorized instead of being sent back into the sign-in
// that failed (carnet#1667). The page scripts themselves run in
// `frontend/src/__tests__/hostedLoginCodeStep.test.ts`.
#![cfg(all(feature = "provider-garmin", feature = "health-sync"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::garmin_sign_in_test::{
    athlete, hold_grant, server_with_garmin_oauth, spawn_switchable_session_reader,
    SessionReaderSwitch,
};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::hosted_signin::{connect_session, embedded_page_token};

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::models::TenantId;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::provider_link_token::{
    mint_connect_link_token, mint_link_token, MintProviderLinkTokenArgs, HOSTED_SIGNIN_PATH,
};
use pierre_routes_auth::AuthRoutes;
use uuid::Uuid;

/// The Chrome Web Store listing every hosted page links the extension to.
const CHROME_STORE_URL: &str =
    "https://chromewebstore.google.com/detail/lojodaiaekobcgimklegldlgdijncofm";

/// Flag the athlete's Garmin grant dead, as a refused refresh does.
async fn kill_grant(resources: &Arc<ServerContext>, user_id: Uuid, tenant: TenantId) {
    resources
        .common
        .repos
        .provider_connections
        .mark_needs_reauth(
            user_id,
            tenant,
            oauth_providers::GARMIN,
            Some("refresh_refused"),
            Timestamp::now(),
        )
        .await
        .unwrap();
}

/// A chat link to the hosted sign-in of `target` for the athlete.
fn sign_in_link(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
    target: &str,
) -> String {
    mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant.as_uuid(),
            provider: "sciotte",
            target,
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
    .unwrap()
}

/// The hosted sign-in page the chat link `link` opens.
async fn sign_in_page(resources: &Arc<ServerContext>, link: &str) -> String {
    let resp = AxumTestRequest::get(&format!(
        "{HOSTED_SIGNIN_PATH}?token={}",
        urlencoding::encode(link)
    ))
    .send(AuthRoutes::routes(resources.auth_routes_context()))
    .await;
    assert_eq!(resp.status(), 200, "the hosted sign-in renders");
    resp.text()
}

/// The hosted sign-in's OAuth fallback, started with `token` as its session.
async fn sign_in_oauth_start(
    resources: &Arc<ServerContext>,
    token: &str,
) -> (u16, Option<String>, String) {
    let form = vec![("token", token.to_owned()), ("locale", "en".to_owned())];
    let resp = AxumTestRequest::post("/api/providers/signin/oauth-init")
        .form(&form)
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    (
        resp.status(),
        resp.header("location").map(str::to_owned),
        resp.text(),
    )
}

/// Both hosted pages carry the script that reaches the sign-in extension and
/// the store it installs from, whatever the card.
#[tokio::test]
async fn both_hosted_pages_carry_the_extension_script_and_its_store_listings() {
    let (reader, _calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server_with_garmin_oauth(&reader).await;
    let (user_id, _user, tenant, _token) = athlete(&resources).await;

    let sign_in = sign_in_page(
        &resources,
        &sign_in_link(&resources, user_id, tenant, "coros"),
    )
    .await;
    let link = mint_connect_link_token(
        user_id,
        tenant.as_uuid(),
        "telegram",
        None,
        &resources.auth.admin_jwt_secret,
    )
    .unwrap();
    let picker = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&link)
    ))
    .send_opening_link(AuthRoutes::routes(resources.auth_routes_context()))
    .await
    .text();

    for (name, page) in [("sign-in", &sign_in), ("picker", &picker)] {
        assert!(
            page.contains("window.DravrSigninExtension") && page.contains("'dravr-signin'"),
            "bug: the {name} page cannot reach the extension"
        );
        assert!(
            page.contains(CHROME_STORE_URL),
            "bug: the {name} page does not say where the extension installs from"
        );
        assert!(
            page.contains(r#"id="phase-extension""#),
            "bug: the {name} page has no extension step"
        );
        assert!(
            !page.contains("{{"),
            "bug: the {name} page leaves a slot unfilled"
        );
    }
}

/// A dead grant's chat reconnect lands on the hosted sign-in, which may fall
/// back to the provider's OAuth: its start authorizes the dead grant rather
/// than sending it back to the sign-in that failed, and returns to the
/// sign-in's success page.
#[tokio::test]
async fn the_hosted_sign_in_of_a_dead_grant_falls_back_to_its_oauth() {
    let (reader, _calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server_with_garmin_oauth(&reader).await;
    let (user_id, _user, tenant, _token) = athlete(&resources).await;
    hold_grant(&resources, user_id, tenant).await;
    kill_grant(&resources, user_id, tenant).await;

    let page = sign_in_page(
        &resources,
        &sign_in_link(&resources, user_id, tenant, "garmin"),
    )
    .await;
    assert!(
        page.contains("oauthFallback: true"),
        "bug: a dead grant's hosted sign-in offers no OAuth fallback"
    );

    let session = embedded_page_token(&page).to_owned();
    let (status, location, body) = sign_in_oauth_start(&resources, &session).await;
    assert_eq!(status, 302, "bug: the fallback did not start: {body}");
    let location = location.unwrap_or_default();
    assert!(
        location.contains("/oauth2Confirm") && location.contains("client_id="),
        "bug: the fallback is not Garmin's authorization: {location}"
    );
    assert!(
        !location.contains(HOSTED_SIGNIN_PATH),
        "bug: the fallback was sent back to the sign-in that failed: {location}"
    );
}

/// A provider with no OAuth Pierre can call has no fallback: the page offers
/// none and the start is refused. A live grant whose history is still to
/// copy has nothing to fall back to either.
#[tokio::test]
async fn a_sign_in_with_nothing_to_fall_back_to_offers_no_oauth() {
    let (reader, _calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server_with_garmin_oauth(&reader).await;
    let (user_id, _user, tenant, _token) = athlete(&resources).await;

    let page = sign_in_page(
        &resources,
        &sign_in_link(&resources, user_id, tenant, "coros"),
    )
    .await;
    assert!(
        page.contains("oauthFallback: false"),
        "bug: a COROS sign-in offers an OAuth fallback"
    );
    let (status, location, body) =
        sign_in_oauth_start(&resources, embedded_page_token(&page)).await;
    assert_eq!(
        status, 400,
        "bug: a COROS sign-in started an OAuth: {location:?} {body}"
    );

    hold_grant(&resources, user_id, tenant).await;
    let page = sign_in_page(
        &resources,
        &sign_in_link(&resources, user_id, tenant, "garmin"),
    )
    .await;
    assert!(
        page.contains("oauthFallback: false"),
        "bug: a live grant's history sign-in falls back to its OAuth"
    );
}

/// The start is authorized by the page's sign-in session alone: the chat's
/// link-token, burned by the page, and anything else start nothing.
#[tokio::test]
async fn only_the_pages_sign_in_session_starts_its_oauth() {
    let (reader, _calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server_with_garmin_oauth(&reader).await;
    let (user_id, _user, tenant, _token) = athlete(&resources).await;
    let link = sign_in_link(&resources, user_id, tenant, "garmin");

    for (name, token) in [("the link-token", link.as_str()), ("no session", "")] {
        let (status, location, body) = sign_in_oauth_start(&resources, token).await;
        assert_eq!(
            status, 401,
            "bug: {name} started an OAuth: {location:?} {body}"
        );
    }
}

/// An OAuth the hosted sign-in fell back to that did not connect comes back
/// to the error page, never to a page that says it connected.
#[tokio::test]
async fn an_oauth_that_did_not_connect_comes_back_to_the_error_page() {
    let (reader, _calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server_with_garmin_oauth(&reader).await;
    let success = |query: &'static str| {
        AxumTestRequest::get(&format!("/providers/signin/success?{query}"))
            .send(AuthRoutes::routes(resources.auth_routes_context()))
    };

    let refused = success("channel=telegram&target=garmin&locale=en&provider=garmin&success=false")
        .await
        .text();
    assert!(
        refused.contains("Garmin didn"),
        "bug: a refused OAuth does not say Garmin did not connect: {refused}"
    );
    let connected =
        success("channel=telegram&target=garmin&locale=en&provider=garmin&success=true")
            .await
            .text();
    assert!(
        connected.contains("Garmin connected"),
        "bug: a connected OAuth does not say so: {connected}"
    );
}

/// The picker's fallback start says the sign-in failed, so it authorizes a
/// dead grant; a start that does not say so still turns into the hosted
/// sign-in (carnet#1494, carnet#1667).
#[tokio::test]
async fn the_pickers_fallback_start_authorizes_a_dead_grant() {
    let (reader, _calls) = spawn_switchable_session_reader(SessionReaderSwitch::default()).await;
    let resources = server_with_garmin_oauth(&reader).await;
    let (user_id, _user, tenant, _token) = athlete(&resources).await;
    hold_grant(&resources, user_id, tenant).await;
    kill_grant(&resources, user_id, tenant).await;
    let secret = resources.auth.admin_jwt_secret.to_string();
    let link =
        mint_connect_link_token(user_id, tenant.as_uuid(), "telegram", None, &secret).unwrap();
    let session = connect_session(&link, &secret);

    let start = |blocked: bool| {
        let mut form = vec![
            ("token", session.clone()),
            ("provider", oauth_providers::GARMIN.to_owned()),
        ];
        if blocked {
            form.push(("sign_in_blocked", "true".to_owned()));
        }
        AxumTestRequest::post("/api/providers/connect/oauth-init")
            .form(&form)
            .send(AuthRoutes::routes(resources.auth_routes_context()))
    };

    let resp = start(false).await;
    assert_eq!(resp.status(), 302, "{}", resp.text());
    assert!(
        resp.header("location")
            .unwrap_or_default()
            .contains(HOSTED_SIGNIN_PATH),
        "bug: a start that is no fallback authorizes a dead grant: {:?}",
        resp.header("location")
    );

    let resp = start(true).await;
    assert_eq!(resp.status(), 302, "{}", resp.text());
    let location = resp.header("location").unwrap_or_default().to_owned();
    assert!(
        location.contains("client_id=") && !location.contains(HOSTED_SIGNIN_PATH),
        "bug: the picker's fallback was sent back to the sign-in that failed: {location}"
    );
}
