// ABOUTME: The legal gate on Dravr's own sessions: an owing account's cookie or Bearer session is refused 403 and kept
// ABOUTME: The routes an owing account must still reach pass, a support session passes, pending and suspended keep their codes (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The legal gate on first-party sessions
//!
//! An account with no acceptance of the Terms of Service and the Privacy
//! Policy in force is refused on its own session, the web app's cookie or the
//! iOS app's Bearer, with `403 LegalAcceptanceRequired` naming the action and
//! where to accept. The session is kept: a 401 would sign the app out, and
//! the app answers the 403 with its accept screen.
//!
//! An owing account still reaches its session (which carries `legal`), its
//! data rights, its language and analytics consent, its applications and the
//! revocation of their access, its channels and their unlink, the withdrawal
//! of a provider consent, a provider disconnect and sign-out. Giving a consent
//! or connecting a provider stays gated, and so does a Pending account
//! joining a group from the waiting screen. An admin's support session is not
//! gated, and a pending or suspended account is named for its state first.

use crate::common;
use crate::helpers::impersonation::impersonation_of;
use crate::legal_gate::{
    accept_url, accepting_athlete, active_just_now, backdate_last_active, owing_athlete,
    server_with_web_app, Athlete, NOTICE_OPEN, NOTICE_OVER,
};

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE};
use axum::http::{HeaderMap, HeaderValue, Method, Request};
use pierre_auth::oauth2_server::first_party::MOBILE_CLIENT_ID;
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_core::constants::legal::{PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION};
use pierre_core::constants::oauth_providers::{SCIOTTE_GARMIN, STRAVA};
use pierre_core::errors::ErrorCode;
use pierre_core::models::{LegalRequirement, UserStatus, LEGAL_ACCEPTANCE_ACTION};
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::auth::McpAuthMiddleware;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

/// A gated chat route behind the `AuthenticatedUser` extractor, and a gated
/// route that authenticates its headers itself (cookie first).
const GATED: [&str; 2] = ["/api/chat/conversations", "/api/user/stats"];

/// How a request presents the session.
#[derive(Clone, Copy, Debug)]
enum Presented {
    /// `Authorization: Bearer`, as the iOS app sends it.
    Bearer,
    /// The web app's httpOnly cookie alone, no `Authorization` header.
    Cookie,
}

/// What a request was answered with.
struct Answer {
    status: u16,
    body: Value,
}

async fn send(resources: &Arc<ServerContext>, request: Request<Body>) -> Answer {
    let response = ProviderToolRouter::build_http_app(resources)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Answer {
        status,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

/// `method uri` with `body`, the session `token` presented as `presented`.
async fn call(
    resources: &Arc<ServerContext>,
    method: Method,
    uri: &str,
    body: Option<Value>,
    token: &str,
    presented: Presented,
) -> Answer {
    let mut request = Request::builder().method(method).uri(uri);
    request = match presented {
        Presented::Bearer => request.header(AUTHORIZATION, format!("Bearer {token}")),
        Presented::Cookie => request.header(COOKIE, format!("{}={token}", auth_cookie_name())),
    };
    let request = match body {
        Some(body) => request
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    send(resources, request).await
}

/// The athlete's first-party session token.
async fn session(resources: &Arc<ServerContext>, athlete: &Athlete) -> String {
    common::generate_test_token(resources, &athlete.user).await
}

/// Assert `answer` is the legal refusal: 403, its code, the action, the
/// requirement and where to accept.
fn assert_legal_refusal(resources: &ServerContext, answer: &Answer, what: &str) {
    assert_eq!(
        answer.status, 403,
        "bug: {what}: an owing account's session is refused with 403, never a 401 that signs the app out: {}",
        answer.body
    );
    assert_eq!(
        answer.body["code"], "LegalAcceptanceRequired",
        "bug: {what}: the refusal names what the account owes: {}",
        answer.body
    );
    let details = &answer.body["details"];
    assert_eq!(
        details["action"], LEGAL_ACCEPTANCE_ACTION,
        "bug: {what}: the refusal names the action the app answers: {}",
        answer.body
    );
    assert_eq!(
        details["required"]["terms_version"],
        LegalRequirement::CURRENT.terms_version,
        "bug: {what}: the refusal names the versions to accept: {}",
        answer.body
    );
    assert_eq!(
        details["accept_url"],
        accept_url(resources),
        "bug: {what}: the refusal names where to accept: {}",
        answer.body
    );
    // The web app builds its accept screen from `details.required` alone when
    // the session re-read fails, and takes it only whole: five strings and a
    // numeric `min_age` (packages/api-client `asLegalRequirement`).
    let required = &details["required"];
    for key in [
        "terms_version",
        "privacy_version",
        "terms_url",
        "privacy_url",
        "effective_at",
    ] {
        assert!(
            required[key].is_string(),
            "bug: {what}: `details.required.{key}` is the string the web app reads: {}",
            answer.body
        );
    }
    assert!(
        required["min_age"].is_u64(),
        "bug: {what}: `details.required.min_age` is the number the web app reads: {}",
        answer.body
    );
}

#[tokio::test]
async fn an_owing_session_is_refused_with_where_to_accept_and_kept() {
    let resources = server_with_web_app().await;
    let athlete = owing_athlete(&resources, "session-refused").await;
    let token = session(&resources, &athlete).await;

    for presented in [Presented::Bearer, Presented::Cookie] {
        for uri in GATED {
            let answer = call(&resources, Method::GET, uri, None, &token, presented).await;
            assert_legal_refusal(&resources, &answer, &format!("GET {uri} by {presented:?}"));
        }

        // The session is kept: it still reads itself, carrying what it owes.
        let restored = call(
            &resources,
            Method::GET,
            "/api/auth/session",
            None,
            &token,
            presented,
        )
        .await;
        assert_eq!(
            restored.status, 200,
            "bug: an owing account restores its session by {presented:?}: {}",
            restored.body
        );
        assert_eq!(
            restored.body["user"]["legal"]["blocking"], true,
            "bug: the session says the account is held, which the accept screen reads: {}",
            restored.body
        );
    }

    // The refused session accepts through the app's own accept route, and
    // the same session is served from then on.
    let accepted = call(
        &resources,
        Method::POST,
        "/api/user/legal-acceptance",
        Some(json!({
            "terms_version": TERMS_ACCEPTANCE_VERSION,
            "privacy_version": PRIVACY_ACCEPTANCE_VERSION,
            "age_16_plus": true,
            "surface": "ios",
        })),
        &token,
        Presented::Bearer,
    )
    .await;
    assert_eq!(
        accepted.status, 200,
        "bug: a session refused for the terms cannot accept them: {}",
        accepted.body
    );
    assert_eq!(
        accepted.body["blocking"], false,
        "bug: the acceptance answers a status that no longer holds the account: {}",
        accepted.body
    );
    for presented in [Presented::Bearer, Presented::Cookie] {
        for uri in GATED {
            let answer = call(&resources, Method::GET, uri, None, &token, presented).await;
            assert_eq!(
                answer.status, 200,
                "bug: GET {uri} by {presented:?} is served once the account accepted: {}",
                answer.body
            );
        }
    }
}

#[tokio::test]
async fn a_refused_session_still_counts_as_activity() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "session-activity").await;
    let token = session(&resources, &athlete).await;

    backdate_last_active(&resources, athlete.user.id).await;
    assert!(
        !active_just_now(&resources, athlete.user.id).await,
        "test setup: last_active is a month old"
    );
    let answer = call(
        &resources,
        Method::GET,
        GATED[0],
        None,
        &token,
        Presented::Bearer,
    )
    .await;
    assert_eq!(answer.status, 403, "test setup: {}", answer.body);
    assert!(
        active_just_now(&resources, athlete.user.id).await,
        "bug: a session refused for the terms is a person at the accept screen, not an idle seat"
    );
}

#[tokio::test]
async fn a_cookie_alone_answers_the_accounts_state_never_a_401() {
    // The web app sends the cookie alone. A refusal of it that fell through
    // to the missing Authorization header answered 401, which signs the
    // athlete out of a good session (carnet#1081 critique #1): true for a
    // pending or suspended account before the legal gate, too.
    let resources = server_with_web_app().await;
    let cases = [
        (None, "LegalAcceptanceRequired"),
        (Some(UserStatus::Pending), "AccountPending"),
        (Some(UserStatus::Suspended), "AccountSuspended"),
    ];
    for (status, code) in cases {
        let athlete = owing_athlete(&resources, "cookie-alone").await;
        if let Some(status) = status {
            resources
                .common
                .repos
                .users
                .update_status(athlete.user.id, status, None)
                .await
                .unwrap();
        }
        let token = session(&resources, &athlete).await;
        for uri in GATED {
            let answer = call(
                &resources,
                Method::GET,
                uri,
                None,
                &token,
                Presented::Cookie,
            )
            .await;
            assert_eq!(
                answer.status, 403,
                "bug: GET {uri} by cookie alone for {status:?}: the account's state is the answer, not a 401: {}",
                answer.body
            );
            assert_eq!(
                answer.body["code"], code,
                "bug: GET {uri} by cookie alone for {status:?}: named as itself: {}",
                answer.body
            );
        }
    }
}

#[tokio::test]
async fn every_route_an_owing_account_must_reach_passes() {
    let resources = server_with_web_app().await;
    let athlete = owing_athlete(&resources, "session-exempt").await;
    let token = session(&resources, &athlete).await;
    let grant = Uuid::new_v4();

    // Each route's own answer: a 404 is its handler's (a `ResourceNotFound`
    // body), the grant and the link being absent, never the router's.
    let routes: Vec<(Method, String, Option<Value>, u16)> = vec![
        (Method::GET, "/api/auth/session".to_owned(), None, 200),
        (
            Method::PUT,
            "/api/user/locale".to_owned(),
            Some(json!({"locale": "fr"})),
            200,
        ),
        (
            Method::PUT,
            "/api/user/analytics-consent".to_owned(),
            Some(json!({"enabled": false})),
            200,
        ),
        (
            Method::GET,
            "/api/user/account-deletion".to_owned(),
            None,
            200,
        ),
        (Method::GET, "/api/user/export".to_owned(), None, 200),
        (
            Method::GET,
            "/api/user/export/originals".to_owned(),
            None,
            200,
        ),
        (
            Method::GET,
            "/api/user/data-access-requests".to_owned(),
            None,
            200,
        ),
        (
            Method::DELETE,
            format!("/api/me/oauth-grants/{grant}"),
            None,
            404,
        ),
        (
            Method::DELETE,
            "/api/messaging/links/telegram".to_owned(),
            None,
            404,
        ),
        (
            Method::DELETE,
            format!("/api/providers/{SCIOTTE_GARMIN}/ai-consent"),
            None,
            200,
        ),
        (
            Method::DELETE,
            format!("/api/providers/{SCIOTTE_GARMIN}/transfer-consent"),
            None,
            200,
        ),
        (
            Method::DELETE,
            format!("/api/oauth/providers/{STRAVA}/disconnect"),
            None,
            204,
        ),
        (Method::POST, "/api/auth/logout".to_owned(), None, 200),
    ];
    for (method, uri, body, expected) in routes {
        let answer = call(
            &resources,
            method.clone(),
            &uri,
            body,
            &token,
            Presented::Bearer,
        )
        .await;
        assert_eq!(
            answer.status, expected,
            "bug: {method} {uri} is reached by an owing account's session and answered by its handler: {}",
            answer.body
        );
        if expected == 404 {
            assert_eq!(
                answer.body["code"], "ResourceNotFound",
                "bug: {method} {uri}: the handler, not the router, answers the absent row: {}",
                answer.body
            );
        }
    }

    // Read-only exempt routes by the web app's cookie alone (a cookie write
    // also needs its CSRF token, which is not what this pins).
    for uri in [
        "/api/auth/session",
        "/api/user/account-deletion",
        "/api/user/data-access-requests",
    ] {
        let answer = call(
            &resources,
            Method::GET,
            uri,
            None,
            &token,
            Presented::Cookie,
        )
        .await;
        assert!(
            answer.status != 401 && answer.status != 403,
            "bug: GET {uri} by cookie is reached by an owing account: {} {}",
            answer.status,
            answer.body
        );
    }
}

#[tokio::test]
async fn an_owing_session_lists_what_its_revoke_and_unlink_take() {
    // `DELETE /api/me/oauth-grants/{id}` and `DELETE /api/messaging/links/{channel}`
    // are open to an owing session, so the lists naming the grant ids and
    // the linked channels are too: the revoke is no use to a client that
    // cannot learn the id.
    let resources = server_with_web_app().await;
    let athlete = owing_athlete(&resources, "session-lists").await;
    let token = session(&resources, &athlete).await;
    for (uri, list) in [
        ("/api/me/oauth-grants", "grants"),
        ("/api/messaging/links", "links"),
    ] {
        let answer = call(
            &resources,
            Method::GET,
            uri,
            None,
            &token,
            Presented::Bearer,
        )
        .await;
        assert_eq!(
            answer.status, 200,
            "bug: GET {uri}: the list an exempt revoke/unlink needs is refused to an owing session: {}",
            answer.body
        );
        assert!(
            answer.body[list].is_array(),
            "bug: GET {uri}: the handler answers with its list: {}",
            answer.body
        );
    }
}

#[tokio::test]
async fn giving_a_consent_or_connecting_stays_gated() {
    // Withdrawal is the athlete's at any time; giving a consent again or
    // connecting a provider waits for the acceptance.
    let resources = server_with_web_app().await;
    let athlete = owing_athlete(&resources, "session-give").await;
    let token = session(&resources, &athlete).await;
    for (method, uri) in [
        (
            Method::PUT,
            format!("/api/providers/{SCIOTTE_GARMIN}/ai-consent"),
        ),
        (
            Method::PUT,
            format!("/api/providers/{SCIOTTE_GARMIN}/transfer-consent"),
        ),
        (Method::GET, format!("/api/oauth/authorize/{STRAVA}")),
        (Method::GET, format!("/api/oauth/mobile/init/{STRAVA}")),
    ] {
        let answer = call(
            &resources,
            method.clone(),
            &uri,
            None,
            &token,
            Presented::Bearer,
        )
        .await;
        assert_legal_refusal(&resources, &answer, &format!("{method} {uri}"));
    }
}

#[tokio::test]
async fn an_api_key_is_refused_on_a_route_an_owing_session_reaches() {
    // Only a first-party session is exempt: the person behind a key accepts
    // in the web app, and the key works again.
    let resources = server_with_web_app().await;
    let athlete = owing_athlete(&resources, "exempt-api-key").await;
    let key = common::issue_test_api_key(&resources.agent.database, athlete.user.id, "legal-gate")
        .await
        .unwrap();
    for (method, uri, body) in [
        (
            Method::PUT,
            "/api/user/locale",
            Some(json!({"locale": "fr"})),
        ),
        (Method::GET, "/api/user/data-access-requests", None),
    ] {
        let request = Request::builder()
            .method(method.clone())
            .uri(uri)
            .header(AUTHORIZATION, key.as_str());
        let request = match body {
            Some(body) => request
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        let answer = send(&resources, request).await;
        assert_legal_refusal(
            &resources,
            &answer,
            &format!("{method} {uri} by an API key"),
        );
    }
}

#[tokio::test]
async fn an_exempt_route_still_names_a_pending_or_suspended_account() {
    for (status, code) in [
        (UserStatus::Pending, "AccountPending"),
        (UserStatus::Suspended, "AccountSuspended"),
    ] {
        let resources = common::create_test_server_resources().await.unwrap();
        let athlete = owing_athlete(&resources, "exempt-status").await;
        resources
            .common
            .repos
            .users
            .update_status(athlete.user.id, status, None)
            .await
            .unwrap();
        let token = session(&resources, &athlete).await;
        for uri in ["/api/auth/session", "/api/user/data-access-requests"] {
            let answer = call(
                &resources,
                Method::GET,
                uri,
                None,
                &token,
                Presented::Bearer,
            )
            .await;
            assert_eq!(
                answer.status, 403,
                "bug: GET {uri}: the exemption lifts the legal gate, never the status: {}",
                answer.body
            );
            assert_eq!(
                answer.body["code"], code,
                "bug: GET {uri}: the account is named for its state: {}",
                answer.body
            );
        }
    }
}

#[tokio::test]
async fn an_admins_support_session_is_not_gated() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "support-session").await;
    let own = format!("Bearer {}", session(&resources, &athlete).await);
    let support = impersonation_of(&resources, &own).await;
    let token = support.trim_start_matches("Bearer ");

    let answer = call(
        &resources,
        Method::GET,
        GATED[0],
        None,
        token,
        Presented::Bearer,
    )
    .await;
    assert_eq!(
        answer.status, 200,
        "bug: an admin cannot accept for the athlete, so a support session is not gated: {}",
        answer.body
    );
    let answer = call(
        &resources,
        Method::GET,
        GATED[0],
        None,
        &own["Bearer ".len()..],
        Presented::Bearer,
    )
    .await;
    assert_eq!(
        answer.status, 403,
        "test setup: the athlete's own session is gated: {}",
        answer.body
    );
}

#[tokio::test]
async fn the_first_party_refresh_keeps_the_session_and_carries_legal() {
    let resources = common::create_test_server_resources().await.unwrap();
    let athlete = owing_athlete(&resources, "session-refresh").await;
    let presented = resources
        .account_service()
        .issue_refresh_token(
            athlete.user.id,
            Some(athlete.tenant_id.to_string()),
            MOBILE_CLIENT_ID.to_owned(),
            Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();

    let request = Request::post("/oauth/token")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "grant_type=refresh_token&refresh_token={presented}"
        )))
        .unwrap();
    let answer = send(&resources, request).await;
    assert_eq!(
        answer.status, 200,
        "bug: Dravr's own app renews its session while the account owes, never signed out: {}",
        answer.body
    );
    assert_eq!(
        answer.body["user"]["legal"]["blocking"], true,
        "bug: the renewed session says the account is held, which the app's accept screen reads: {}",
        answer.body
    );
}

/// The web app's cookie alone, as headers.
fn cookie_headers(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&format!("{}={token}", auth_cookie_name())).unwrap(),
    );
    headers
}

/// The middleware the server builds, holding accounts to `required`.
fn gate_under(resources: &ServerContext, required: LegalRequirement) -> McpAuthMiddleware {
    McpAuthMiddleware::new(
        (*resources.auth.auth_manager).clone(),
        Arc::clone(&resources.common.repos),
        Arc::clone(&resources.auth.jwks_manager),
        accept_url(resources),
    )
    .with_legal_requirement(required)
}

#[tokio::test]
async fn a_session_is_served_inside_the_notice_window_and_refused_after() {
    let resources = common::create_test_server_resources().await.unwrap();
    // Accepted the versions in force today, which a bump makes the previous pair.
    let athlete = accepting_athlete(&resources, "session-window").await;
    let token = session(&resources, &athlete).await;
    let headers = cookie_headers(&token);
    let bearer = format!("Bearer {token}");

    let open = gate_under(&resources, NOTICE_OPEN);
    open.authenticate_request_with_headers(&headers)
        .await
        .expect("inside the notice the web app's session is served");
    open.authenticate_request(Some(&bearer))
        .await
        .expect("inside the notice the iOS app's session is served");

    let over = gate_under(&resources, NOTICE_OVER);
    for refused in [
        over.authenticate_request_with_headers(&headers)
            .await
            .expect_err("past effective_at the cookie session is refused"),
        over.authenticate_request(Some(&bearer))
            .await
            .expect_err("past effective_at the Bearer session is refused"),
    ] {
        assert_eq!(
            refused.code,
            ErrorCode::LegalAcceptanceRequired,
            "bug: a session with no acceptance in force is refused for the Terms: {refused}"
        );
    }
    over.authenticate_request_owing_terms(&headers)
        .await
        .expect("past effective_at the session still reaches an exempt route");
}

/// `method uri` with `body` by the web app's cookie and, when given, its CSRF token.
async fn cookie_write(
    resources: &Arc<ServerContext>,
    method: Method,
    uri: &str,
    body: &Value,
    token: &str,
    csrf: Option<&str>,
) -> Answer {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(COOKIE, format!("{}={token}", auth_cookie_name()))
        .header(CONTENT_TYPE, "application/json");
    if let Some(csrf) = csrf {
        request = request.header("X-CSRF-Token", csrf);
    }
    send(
        resources,
        request.body(Body::from(body.to_string())).unwrap(),
    )
    .await
}

#[tokio::test]
async fn the_accept_screens_way_out_works_for_an_owing_account_by_cookie() {
    // The web accept screen offers "Download my data" and "Delete my
    // account" (carnet#1081 decision 3). Both are the web app's cookie, a
    // delete carries its CSRF token: driven here as the browser sends them.
    let resources = server_with_web_app().await;
    let athlete = owing_athlete(&resources, "session-way-out").await;
    let token = session(&resources, &athlete).await;

    let export = call(
        &resources,
        Method::GET,
        "/api/user/export",
        None,
        &token,
        Presented::Cookie,
    )
    .await;
    assert_eq!(
        export.status, 200,
        "bug: an owing account downloads its data by cookie: {}",
        export.body
    );
    assert!(
        export.body.is_object() && export.body != Value::Null,
        "bug: the export is the account's document, not an empty answer: {}",
        export.body
    );

    let confirm = json!({
        "confirm_email": athlete.user.email,
        "password": "password123",
    });
    // A cookie write without its CSRF token is refused for that, never as
    // the account's legal state.
    let unguarded = cookie_write(
        &resources,
        Method::POST,
        "/api/user/account-deletion",
        &confirm,
        &token,
        None,
    )
    .await;
    assert_ne!(
        unguarded.status, 200,
        "bug: a cookie delete without its CSRF token is refused: {}",
        unguarded.body
    );
    assert_ne!(
        unguarded.body["code"], "LegalAcceptanceRequired",
        "bug: the missing CSRF token is the refusal, not the Terms: {}",
        unguarded.body
    );

    let csrf = resources
        .auth
        .csrf_manager
        .generate_token(athlete.user.id)
        .unwrap();
    let deleted = cookie_write(
        &resources,
        Method::POST,
        "/api/user/account-deletion",
        &confirm,
        &token,
        Some(&csrf),
    )
    .await;
    assert_eq!(
        deleted.status, 200,
        "bug: an owing account deletes itself from the accept screen: {}",
        deleted.body
    );
    assert!(
        resources
            .common
            .repos
            .users
            .get_global(athlete.user.id)
            .await
            .unwrap()
            .is_none(),
        "bug: the account an owing person deleted is gone"
    );
}

#[tokio::test]
async fn turning_analytics_on_waits_for_the_acceptance_turning_it_off_does_not() {
    // carnet#1081 decision 2: withdrawing a consent is always possible;
    // granting one stays gated.
    let resources = server_with_web_app().await;
    let athlete = owing_athlete(&resources, "session-analytics").await;
    let token = session(&resources, &athlete).await;

    let off = call(
        &resources,
        Method::PUT,
        "/api/user/analytics-consent",
        Some(json!({"enabled": false})),
        &token,
        Presented::Bearer,
    )
    .await;
    assert_eq!(
        off.status, 200,
        "bug: an owing account withdraws its analytics consent: {}",
        off.body
    );

    let on = call(
        &resources,
        Method::PUT,
        "/api/user/analytics-consent",
        Some(json!({"enabled": true})),
        &token,
        Presented::Bearer,
    )
    .await;
    assert_legal_refusal(&resources, &on, "PUT /api/user/analytics-consent enabled");
}

#[tokio::test]
async fn a_pending_account_joins_no_group_until_it_accepts() {
    // A Pending account reaches the waiting screen's routes without the
    // status gate; redeeming a code or holding a group invite ties it to a
    // coach's group, so both wait for the acceptance in force. The code is
    // checked only after the gate: any code shows which side of it a request
    // lands on.
    let resources = server_with_web_app().await;
    let routes = [
        (Method::POST, "/api/user/signup-code/redeem"),
        (Method::PUT, "/api/user/group-invite"),
    ];
    for (owes, label) in [(true, "pending-owing"), (false, "pending-accepted")] {
        let athlete = if owes {
            owing_athlete(&resources, label).await
        } else {
            accepting_athlete(&resources, label).await
        };
        resources
            .common
            .repos
            .users
            .update_status(athlete.user.id, UserStatus::Pending, None)
            .await
            .unwrap();
        let token = session(&resources, &athlete).await;
        for (method, uri) in routes.clone() {
            let answer = call(
                &resources,
                method.clone(),
                uri,
                Some(json!({"code": "NOT-A-REAL-CODE"})),
                &token,
                Presented::Bearer,
            )
            .await;
            if owes {
                assert_legal_refusal(&resources, &answer, &format!("{method} {uri}"));
            } else {
                assert_ne!(
                    answer.body["code"], "LegalAcceptanceRequired",
                    "bug: {method} {uri}: a Pending account that ticked the box at sign-up reaches the code check: {}",
                    answer.body
                );
                assert!(
                    answer.status != 401,
                    "bug: {method} {uri}: the session stays valid: {}",
                    answer.body
                );
            }
        }
    }
}
