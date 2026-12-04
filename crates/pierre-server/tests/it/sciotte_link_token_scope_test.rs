// ABOUTME: A hosted-login link-token reaches only the session sign-in flow, for the platform it was minted for
// ABOUTME: No route mints one over HTTP or connects/disconnects with one; a garmin token cannot sign in to TrainingPeaks

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! A provider link-token is a 24-hour bearer embedded in a chat message. It
//! used to also authenticate `POST /api/providers/sciotte/connect` (which
//! stored whatever session blob the caller sent as the user's session) and
//! `DELETE /api/providers/sciotte/disconnect`, neither of which any client
//! called, and an admin-authenticated mint route no service called either —
//! every live mint is in-process. Those three routes are gone. What remains is
//! the login flow, and a provider-specific token signs in only to its own
//! platform: a Garmin reconnect link cannot accept the TrainingPeaks notice or
//! store a TrainingPeaks session.

use crate::common;
use crate::helpers;

use common::{create_test_server_resources, create_test_user_with_email};
use helpers::axum_test::AxumTestRequest;
use helpers::hosted_signin::{
    connect_session, embedded_page_token, hidden_form_token, hosted_signin_session,
};
use pierre_middleware::provider_link_token::{
    mint_connect_link_token, mint_link_token, verify_connect_session_token,
    MintProviderLinkTokenArgs,
};
use pierre_routes_auth::AuthRoutes;
use serde_json::{json, Value};

const REFUSAL: &str = "This login link is for another provider; ask for a fresh link for this one";

#[tokio::test]
async fn no_route_mints_connects_or_disconnects_with_a_link_token() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, _) = create_test_user_with_email(&resources.agent.database, "scope@link.test")
        .await
        .unwrap();
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()[0]
        .id;
    let token = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant_id.as_uuid(),
            provider: "sciotte",
            target: "strava",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
    .unwrap();
    let bearer = format!("Bearer {token}");
    let routes = || AuthRoutes::routes(resources.auth_routes_context());

    let connect = AxumTestRequest::post("/api/providers/sciotte/connect")
        .header("authorization", &bearer)
        .json(&json!({ "session_id": "attacker-chosen-session" }))
        .send(routes())
        .await;
    assert_eq!(connect.status(), 404, "the connect route is gone");

    let disconnect = AxumTestRequest::delete("/api/providers/sciotte/disconnect")
        .header("authorization", &bearer)
        .send(routes())
        .await;
    assert_eq!(disconnect.status(), 404, "the disconnect route is gone");

    let mint = AxumTestRequest::post("/api/channels/provider/sciotte/link-token")
        .header("authorization", &bearer)
        .json(&json!({ "user_id": user_id, "tenant_id": tenant_id, "channel": "slack" }))
        .send(routes())
        .await;
    assert_eq!(mint.status(), 404, "no route mints a link-token");

    assert!(
        resources
            .common
            .repos
            .oauth_tokens
            .get_token(user_id, tenant_id, "sciotte")
            .await
            .unwrap()
            .is_none(),
        "no session was stored from a caller-supplied blob"
    );
}

#[tokio::test]
async fn a_provider_link_token_signs_in_only_to_its_own_platform() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, _) = create_test_user_with_email(&resources.agent.database, "tgt@link.test")
        .await
        .unwrap();
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()[0]
        .id;
    let garmin_session = hosted_signin_session(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant_id.as_uuid(),
            provider: "sciotte",
            target: "garmin",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    );

    let response = AxumTestRequest::post("/api/providers/sciotte/login")
        .header("authorization", &format!("Bearer {garmin_session}"))
        .json(&json!({
            "email": "athlete@example.com",
            "password": "secret",
            "target": "trainingpeaks",
            "tos_consent": true,
        }))
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    assert_eq!(response.status(), 403);
    let body: Value = response.json();
    assert_eq!(body["message"].as_str(), Some(REFUSAL), "{body}");

    // The connect picker's session carries no platform, so the page's choice
    // stands: it is not refused by the platform check.
    let connect_session = connect_session(
        &mint_connect_link_token(
            user_id,
            tenant_id.as_uuid(),
            "telegram",
            None,
            &resources.auth.admin_jwt_secret,
        )
        .unwrap(),
        &resources.auth.admin_jwt_secret,
    );
    let response = AxumTestRequest::post("/api/providers/sciotte/login")
        .header("authorization", &format!("Bearer {connect_session}"))
        .json(&json!({
            "email": "athlete@example.com",
            "password": "secret",
            "target": "garmin",
        }))
        .send(AuthRoutes::routes(resources.auth_routes_context()))
        .await;
    assert_ne!(
        response.status(),
        401,
        "the picker's session reaches the route"
    );
    let body: Value = response.json();
    assert_ne!(
        body["message"].as_str(),
        Some(REFUSAL),
        "a connect session chooses its platform on the page: {body}"
    );
}

/// A copy of a hosted sign-in link signs in to nothing (carnet#1874).
///
/// The page burns its link-token on load and signs in with the session token
/// that load minted, so a chat message, a browser history or a forwarded URL
/// reaches no sign-in route, before or after the page opened.
#[tokio::test]
async fn a_copied_link_token_signs_in_to_nothing() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, _) = create_test_user_with_email(&resources.agent.database, "copy@link.test")
        .await
        .unwrap();
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()[0]
        .id;
    let link = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id: tenant_id.as_uuid(),
            provider: "sciotte",
            target: "garmin",
            channel: "telegram",
            channel_thread: None,
        },
        &resources.auth.admin_jwt_secret,
    )
    .unwrap();
    let routes = || AuthRoutes::routes(resources.auth_routes_context());
    // A target the link does not name: a bearer the route accepts reaches
    // the platform check and is refused there, one it does not stops at auth.
    let login = |bearer: String| {
        AxumTestRequest::post("/api/providers/sciotte/login")
            .header("authorization", &format!("Bearer {bearer}"))
            .json(&json!({
                "email": "athlete@example.com",
                "password": "secret",
                "target": "trainingpeaks",
                "tos_consent": true,
            }))
    };

    let unopened = login(link.clone()).send(routes()).await;
    assert_eq!(
        unopened.status(),
        401,
        "an unopened link signs in to nothing"
    );

    let page = AxumTestRequest::get(&format!(
        "/providers/signin?token={}",
        urlencoding::encode(&link)
    ))
    .send(routes())
    .await;
    assert_eq!(page.status(), 200, "a fresh link opens the hosted page");
    let page = page.text();
    assert!(
        !page.contains(&link),
        "the page never embeds its link-token"
    );
    let session = embedded_page_token(&page).to_owned();
    assert!(
        !page.contains(&format!("token={}", urlencoding::encode(&session))),
        "the session token goes into no URL the page renders"
    );
    // The page's script builds its URLs at runtime, where no rendered literal
    // shows them, so the served template is scanned for every use of its
    // session: an `Authorization` header, or the OAuth fallback's POSTed form
    // body (carnet#1617), never a URL.
    assert_eq!(
        page.matches("CONFIG.token").count(),
        page.matches("'Bearer ' + CONFIG.token").count()
            + page.matches("token: CONFIG.token").count(),
        "the page's script sends its session only as a bearer or a form field, never in a URL"
    );
    assert!(
        !page.contains("token: CONFIG.token") || page.contains("form.method = 'post';"),
        "the form that carries the session is POSTed, so the session never reaches a URL"
    );

    let copied = login(link.clone()).send(routes()).await;
    assert_eq!(
        copied.status(),
        401,
        "a copy of the burned link signs in to nothing"
    );

    let reopened = AxumTestRequest::get(&format!(
        "/providers/signin?token={}",
        urlencoding::encode(&session)
    ))
    .send(routes())
    .await
    .text();
    assert!(
        !reopened.contains("id=\"phase-credentials\""),
        "the session token opens no page: {reopened}"
    );

    let signed_in = login(session).send(routes()).await;
    assert_eq!(
        signed_in.status(),
        403,
        "the page's session reaches the route"
    );
    let body: Value = signed_in.json();
    assert_eq!(body["message"].as_str(), Some(REFUSAL), "{body}");
}

/// A connect token opens no hosted sign-in page.
///
/// The picker keeps its own token and page: the token is not exchanged for a
/// sign-in session, so the page answers with the link error and no bearer.
#[tokio::test]
async fn a_connect_token_opens_no_hosted_sign_in_page() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, _) = create_test_user_with_email(&resources.agent.database, "picker@link.test")
        .await
        .unwrap();
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()[0]
        .id;
    let connect = mint_connect_link_token(
        user_id,
        tenant_id.as_uuid(),
        "telegram",
        None,
        &resources.auth.admin_jwt_secret,
    )
    .unwrap();

    let page = AxumTestRequest::get(&format!(
        "/providers/signin?token={}",
        urlencoding::encode(&connect)
    ))
    .send(AuthRoutes::routes(resources.auth_routes_context()))
    .await
    .text();
    assert!(
        !page.contains("id=\"phase-credentials\"") && !page.contains("token: \""),
        "a connect token renders the link error, with no bearer in it: {page}"
    );
}

/// A copy of a hosted connect link signs in to nothing (carnet#1881).
///
/// The picker's first open burns the connect token, stores a connect session
/// in an `HttpOnly` cookie and redirects to itself without the token. A
/// refresh re-opens from the cookie; the link opened again in a browser
/// without it opens nothing, and no sign-in route takes the link itself,
/// before or after the open.
#[tokio::test]
async fn a_copied_connect_link_signs_in_to_nothing() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, _) = create_test_user_with_email(&resources.agent.database, "copy@picker.test")
        .await
        .unwrap();
    let tenant_id = resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()[0]
        .id;
    let link = mint_connect_link_token(
        user_id,
        tenant_id.as_uuid(),
        "telegram",
        None,
        &resources.auth.admin_jwt_secret,
    )
    .unwrap();
    let routes = || AuthRoutes::routes(resources.auth_routes_context());
    let login = |bearer: &str| {
        AxumTestRequest::post("/api/providers/sciotte/login")
            .header("authorization", &format!("Bearer {bearer}"))
            .json(&json!({
                "email": "athlete@example.com",
                "password": "secret",
                "target": "garmin",
            }))
    };
    let open_link = || {
        AxumTestRequest::get(&format!(
            "/providers/connect?token={}",
            urlencoding::encode(&link)
        ))
        .header("accept-language", "en")
    };

    let unopened = login(&link).send(routes()).await;
    assert_eq!(
        unopened.status(),
        401,
        "an unopened link signs in to nothing"
    );

    // The first open: burned, exchanged, and redirected away from.
    let opened = open_link().send(routes()).await;
    assert_eq!(
        opened.status(),
        303,
        "the open redirects: {}",
        opened.text()
    );
    let location = opened.header("location").expect("a redirect").to_owned();
    assert!(
        location.starts_with("/providers/connect?p=") && !location.contains("token="),
        "the picker's address names its page and carries no token: {location}"
    );
    let set_cookie = opened
        .header_all("set-cookie")
        .into_iter()
        .find(|cookie| cookie.starts_with("dravr_connect_"))
        .expect("the open stores the connect session")
        .to_owned();
    assert!(
        set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Lax"),
        "the session cookie is out of the page's script and off cross-site posts: {set_cookie}"
    );
    let cookie = set_cookie.split(';').next().unwrap().to_owned();

    // A refresh re-opens from the cookie.
    let page = AxumTestRequest::get(&location)
        .header("cookie", &cookie)
        .send(routes())
        .await;
    assert_eq!(
        page.status(),
        200,
        "a refresh re-opens the picker from its cookie"
    );
    let page = page.text();
    assert!(
        page.contains("id=\"phase-credentials\""),
        "the picker renders: {page}"
    );
    assert!(
        !page.contains(&link),
        "the page never embeds its link-token"
    );
    assert!(
        !page.contains("token="),
        "no URL the page renders carries a token: {page}"
    );
    let session = embedded_page_token(&page).to_owned();
    assert!(
        cookie.ends_with(&format!("={session}")),
        "the page and its cookie hold one session"
    );
    // The script builds its URLs at runtime, so the served template is
    // scanned for every use of its session: a bearer header, or the OAuth
    // start's form body, never a URL.
    assert_eq!(
        page.matches("CONFIG.token").count(),
        page.matches("'Bearer ' + CONFIG.token").count()
            + page.matches("token: CONFIG.token").count(),
        "the page's script sends its session only as a bearer or a form field"
    );

    let copied = login(&link).send(routes()).await;
    assert_eq!(
        copied.status(),
        401,
        "a copy of the burned link signs in to nothing"
    );

    // The link again, in a browser that never opened it: nothing.
    let elsewhere = open_link().send(routes()).await;
    assert_ne!(
        elsewhere.status(),
        303,
        "a burned link opens no session elsewhere"
    );
    let elsewhere = elsewhere.text();
    assert!(
        !elsewhere.contains("id=\"phase-credentials\"") && !elsewhere.contains("token: \""),
        "a burned link opened elsewhere renders no picker and no bearer: {elsewhere}"
    );
    let chat_start = AxumTestRequest::get(&format!(
        "/api/providers/connect/oauth-init/strava?token={}",
        urlencoding::encode(&link)
    ))
    .send(routes())
    .await;
    assert_eq!(chat_start.status(), 401, "nor any OAuth start");

    // The link again, in the browser that opened it: that browser's session.
    let again = open_link().header("cookie", &cookie).send(routes()).await;
    assert_eq!(again.status(), 303, "the same browser resumes its session");
    assert!(
        again.header_all("set-cookie").is_empty(),
        "a resumed session mints no new one"
    );

    // The session itself opens no page as a link.
    let as_link = AxumTestRequest::get(&format!(
        "/providers/connect?token={}",
        urlencoding::encode(&session)
    ))
    .send(routes())
    .await;
    assert_ne!(as_link.status(), 303, "a session is no link");

    let signed_in = login(&session).send(routes()).await;
    assert_ne!(
        signed_in.status(),
        401,
        "the page's session reaches the route"
    );
}

/// A cross-site page cannot put its own connect session under a picker page
/// the athlete opened (carnet#1881).
///
/// It can open its own link in the athlete's browser, which stores the
/// attacker's session cookie there too. Each session's cookie is named by its
/// page, and the athlete's pages name theirs, so the athlete's picker, its
/// Intervals.icu page and its OAuth return still read the athlete's session:
/// a key typed there is never linked to the attacker's account.
#[tokio::test]
async fn a_planted_connect_session_never_takes_over_the_athletes_picker() {
    let resources = create_test_server_resources().await.unwrap();
    let secret = resources.auth.admin_jwt_secret.clone();
    let mut athletes = Vec::new();
    for email in ["athlete@fixation.test", "attacker@fixation.test"] {
        let (user_id, _) = create_test_user_with_email(&resources.agent.database, email)
            .await
            .unwrap();
        let tenant_id = resources
            .common
            .repos
            .tenants
            .list_for_user(user_id)
            .await
            .unwrap()[0]
            .id;
        athletes.push((user_id, tenant_id));
    }
    let routes = || AuthRoutes::routes(resources.auth_routes_context());
    // Open a fresh link for `who` in the browser: the page it lands on and
    // the cookie it stores.
    let open = |who: usize| {
        let (user_id, tenant_id) = athletes[who];
        let link = mint_connect_link_token(user_id, tenant_id.as_uuid(), "telegram", None, &secret)
            .unwrap();
        async move {
            let opened = AxumTestRequest::get(&format!(
                "/providers/connect?token={}",
                urlencoding::encode(&link)
            ))
            .send(routes())
            .await;
            assert_eq!(
                opened.status(),
                303,
                "a fresh connect link's open redirects"
            );
            let cookie = opened
                .header_all("set-cookie")
                .into_iter()
                .find(|cookie| cookie.starts_with("dravr_connect_"))
                .and_then(|cookie| cookie.split(';').next())
                .expect("a session cookie")
                .to_owned();
            (opened.header("location").unwrap().to_owned(), cookie)
        }
    };
    let (athlete_page, athlete_cookie) = open(0).await;
    let (attacker_page, attacker_cookie) = open(1).await;
    assert_ne!(
        athlete_cookie.split('=').next(),
        attacker_cookie.split('=').next(),
        "each session has a cookie of its own"
    );
    // The browser now sends both.
    let jar = format!("{athlete_cookie}; {attacker_cookie}");
    let user_of = |page: &str| {
        // The picker's script carries it; the Intervals.icu form, its hidden field.
        let session = if page.contains("token: \"") {
            embedded_page_token(page)
        } else {
            hidden_form_token(page)
        }
        .to_owned();
        verify_connect_session_token(&session, &secret)
            .expect("the page embeds a connect session")
            .sub
    };

    let picker = AxumTestRequest::get(&athlete_page)
        .header("cookie", &jar)
        .send(routes())
        .await
        .text();
    assert_eq!(
        user_of(&picker),
        athletes[0].0.to_string(),
        "the athlete's picker reads the athlete's session"
    );
    let page_id = athlete_page.split("?p=").nth(1).unwrap();
    for path in [
        format!("/providers/connect/intervals_icu?p={page_id}"),
        format!("/providers/connect?p={page_id}&provider=strava&success=false"),
    ] {
        let page = AxumTestRequest::get(&path)
            .header("cookie", &jar)
            .send(routes())
            .await
            .text();
        assert_eq!(
            user_of(&page),
            athletes[0].0.to_string(),
            "{path} reads the athlete's session"
        );
    }

    // The attacker's page id with only the athlete's cookie opens nothing.
    let foreign = AxumTestRequest::get(&attacker_page)
        .header("cookie", &athlete_cookie)
        .send(routes())
        .await
        .text();
    assert!(
        !foreign.contains("token: \"") && !foreign.contains("name=\"token\""),
        "a page id whose cookie this browser lacks opens no session: {foreign}"
    );
    // ...and a cookie renamed to the athlete's page reads nothing either.
    let attacker_value = attacker_cookie.split_once('=').unwrap().1;
    let renamed = format!(
        "{}={attacker_value}",
        athlete_cookie.split('=').next().unwrap()
    );
    let swapped = AxumTestRequest::get(&athlete_page)
        .header("cookie", &renamed)
        .send(routes())
        .await
        .text();
    assert!(
        !swapped.contains("token: \""),
        "a session under another page's cookie name is not that page's: {swapped}"
    );
}
