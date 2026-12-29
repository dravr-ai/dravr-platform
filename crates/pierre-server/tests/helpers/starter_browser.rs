// ABOUTME: The browser a connect goes on in: its web session cookie, and the sign-in the hosted pages ask of one that has none
// ABOUTME: For the suites that land a provider callback or open a hosted page as its account's holder does (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Each suite uses its own part of it.
#![allow(dead_code)]

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method};
use axum::middleware::{from_fn, Next};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use dravr_tronc::dates::Timestamp;
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_COMMON_CONNECTS_TO, KEY_HOSTED_CONNECT_OWNER_BODY, KEY_HOSTED_CONNECT_OWNER_CANCEL,
    KEY_HOSTED_CONNECT_OWNER_LAPSED_BODY, KEY_HOSTED_CONNECT_OWNER_LAPSED_TITLE,
    KEY_HOSTED_CONNECT_OWNER_OTHER_ACCOUNT, KEY_HOSTED_CONNECT_OWNER_PASSWORD_HINT,
    KEY_HOSTED_CONNECT_OWNER_SET_PASSWORD, KEY_HOSTED_CONNECT_OWNER_SIGN_IN,
    KEY_HOSTED_CONNECT_OWNER_TITLE,
};
use pierre_core::models::{JwtUsage, SUPPORTED_LOCALES};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_auth::{AuthRoutes, AuthRoutesContext};
use pierre_services::admin_ops::set_user_rate_limit_override;
use serde_json::Value;
use url::Url;
use uuid::Uuid;

use super::axum_test::{AxumTestRequest, AxumTestResponse};
use super::first_party_sign_in::{
    first_party_router, is_redirect, location, session_cookie as authorization_session,
    submit_login, DEFAULT_PEER,
};
use crate::common::generate_test_token;

/// What [`word_the_sign_in`] titles the sign-in page with.
pub(crate) const SIGN_IN_TITLE: &str = "Fixture: sign in to go on";
/// What [`word_the_sign_in`] says to a browser signed in as someone else.
pub(crate) const OTHER_ACCOUNT: &str = "Fixture: started from another account";
/// What [`word_the_sign_in`] titles the page of a sign-in that is over with.
pub(crate) const LAPSED_TITLE: &str = "Fixture: this sign-in is over";

/// What [`word_the_sign_in`] has a hosted page name its account with.
pub(crate) const CONNECTS_TO: &str = "Fixture: connects to";

/// The password every account of `common` is created with.
pub(crate) const PASSWORD: &str = "password123";

/// The `Cookie` header of a browser signed in to Dravr as `user_id`.
pub(crate) async fn session_cookie(resources: &Arc<ServerContext>, user_id: Uuid) -> String {
    // SECURITY: Global lookup — a test fixture reading the user it signs in
    let user = resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await
        .unwrap()
        .expect("the browser's account");
    let token = generate_test_token(resources, &user).await;
    format!("{}={token}", auth_cookie_name())
}

/// Leave `user_id` over its monthly request budget: its sessions are real, and
/// every one is refused as over budget until the override is cleared.
pub(crate) async fn spend_request_budget(resources: &ServerContext, user_id: Uuid) {
    let repos = &resources.common.repos;
    set_user_rate_limit_override(repos, user_id, Some(1), None, None)
        .await
        .unwrap();
    repos
        .usage
        .record_jwt_usage(&JwtUsage {
            id: None,
            user_id,
            timestamp: Timestamp::now(),
            endpoint: "http:jwt".to_owned(),
            method: "AUTH".to_owned(),
            status_code: 200,
            response_time_ms: None,
            request_size_bytes: None,
            response_size_bytes: None,
            ip_address: None,
            user_agent: None,
            client_grant_id: None,
        })
        .await
        .unwrap();
}

/// Give the sign-in page words of this suite's own, so what it pins is what
/// the page does and never how the catalogue puts it.
pub(crate) fn word_the_sign_in(resources: &ServerContext) {
    for locale in SUPPORTED_LOCALES {
        for (key, text) in [
            (KEY_HOSTED_CONNECT_OWNER_TITLE, SIGN_IN_TITLE),
            (KEY_HOSTED_CONNECT_OWNER_BODY, "Fixture: goes to {0}"),
            (KEY_HOSTED_CONNECT_OWNER_SIGN_IN, "Fixture: sign in"),
            (KEY_HOSTED_CONNECT_OWNER_CANCEL, "Fixture: cancel"),
            (
                KEY_HOSTED_CONNECT_OWNER_PASSWORD_HINT,
                "Fixture: no password?",
            ),
            (KEY_HOSTED_CONNECT_OWNER_SET_PASSWORD, "Fixture: set one"),
            (KEY_HOSTED_CONNECT_OWNER_OTHER_ACCOUNT, OTHER_ACCOUNT),
            (KEY_HOSTED_CONNECT_OWNER_LAPSED_TITLE, LAPSED_TITLE),
            (KEY_HOSTED_CONNECT_OWNER_LAPSED_BODY, "Fixture: start again"),
            (KEY_HOSTED_COMMON_CONNECTS_TO, "Fixture: connects to {0}"),
        ] {
            resources.mcp.messaging_strings_registry.update(
                key,
                locale,
                text.to_owned(),
                "fixture".to_owned(),
            );
        }
    }
}

/// A browser's cookies, kept from one answer to the next as a browser does.
#[derive(Clone, Default)]
pub(crate) struct Browser {
    cookies: Vec<(String, String)>,
}

impl Browser {
    /// A browser already holding `cookies`, a `Cookie` header's value.
    pub(crate) fn holding(cookies: &str) -> Self {
        let mut browser = Self::default();
        for pair in cookies.split("; ") {
            browser.keep(pair);
        }
        browser
    }

    /// The names of the cookies it holds.
    pub(crate) fn cookie_names(&self) -> Vec<&str> {
        self.cookies.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// Hold the cookie `pair`, its name and value, over any of that name.
    pub(crate) fn keep(&mut self, pair: &str) {
        let (name, value) = pair.split_once('=').expect("a cookie names its value");
        self.cookies.retain(|(held, _)| held != name);
        if !value.is_empty() {
            self.cookies.push((name.to_owned(), value.to_owned()));
        }
    }

    /// The `Cookie` header it sends.
    pub(crate) fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// Send `request` with the cookies held, and keep those the answer sets.
    pub(crate) async fn send(
        &mut self,
        router: Router,
        request: AxumTestRequest,
    ) -> AxumTestResponse {
        let header = self.cookie_header();
        let request = if header.is_empty() {
            request
        } else {
            request.header("cookie", &header)
        };
        let response = request.send(router).await;
        for cookie in response.header_all("set-cookie") {
            self.keep(cookie.split(';').next().expect("a cookie"));
        }
        response
    }
}

/// Where the sign-in button of `page` leads.
fn sign_in_url(page: &str) -> Url {
    let start = page
        .find("/oauth2/authorize?")
        .unwrap_or_else(|| panic!("the page has no sign-in button: {page}"));
    let link = page[start..]
        .split('"')
        .next()
        .unwrap()
        .replace("&amp;", "&");
    Url::parse(&format!("http://login.invalid{link}")).expect("the button's link")
}

/// Press the sign-in button of `page` and sign in on the hosted login page
/// with `email` and [`PASSWORD`], in a browser holding `login_session` there.
/// Answers with the path the login page sends the browser back to, its code
/// included.
pub(crate) async fn sign_in_on_login_page(
    resources: &ServerContext,
    page: &str,
    email: &str,
    login_session: Option<&str>,
) -> String {
    let router = first_party_router(resources, DEFAULT_PEER);
    let url = sign_in_url(page);
    let param = |name: &str| {
        url.query_pairs().find(|(key, _)| key == name).map_or_else(
            || panic!("the sign-in names no {name}: {url}"),
            |(_, value)| value.into_owned(),
        )
    };

    let pressed = AxumTestRequest::get(&format!("{}?{}", url.path(), url.query().unwrap()));
    let pressed = match login_session {
        Some(session) => pressed.header("cookie", session),
        None => pressed,
    }
    .send(router.clone())
    .await;
    assert!(
        is_redirect(&pressed) && location(&pressed).starts_with("/oauth2/login?"),
        "bug: the sign-in button does not ask for a sign-in: {} {:?}",
        pressed.status(),
        pressed.header("location")
    );

    let login = submit_login(
        router.clone(),
        &param("client_id"),
        &param("redirect_uri"),
        &param("code_challenge"),
        &param("state"),
        email,
        PASSWORD,
    )
    .await;
    assert!(is_redirect(&login), "{}", login.body_text());
    let authorized = AxumTestRequest::get(&location(&login))
        .header("cookie", &authorization_session(&login))
        .send(router)
        .await;
    let back = location(&authorized);
    assert!(
        back.starts_with(&param("redirect_uri")),
        "bug: the sign-in returns somewhere else: {back}"
    );
    let back = Url::parse(&back).unwrap();
    format!("{}?{}", back.path(), back.query().unwrap())
}

/// Sign `browser` in as `email` from `page`, the sign-in page it was shown,
/// and answer with what the sign-in's return says.
pub(crate) async fn sign_in_from(
    resources: &ServerContext,
    browser: &mut Browser,
    page: &str,
    email: &str,
) -> AxumTestResponse {
    let back = sign_in_on_login_page(resources, page, email, None).await;
    browser
        .send(
            first_party_router(resources, DEFAULT_PEER),
            AxumTestRequest::get(&back),
        )
        .await
}

/// The auth routes over `context`, reached as a hosted page's rightful reader
/// reaches them: each request for a hosted page carries the web session of the
/// account its link, page or form names. For the suites whose subject is what
/// the pages do for that reader.
pub(crate) fn owners_routes(context: AuthRoutesContext) -> Router {
    let routes = AuthRoutes::routes(context.clone());
    routes.layer(from_fn(move |request: Request, next: Next| {
        let context = context.clone();
        async move {
            next.run(in_the_owners_browser(&context, request).await)
                .await
        }
    }))
}

/// `request` with the web session of the account the hosted page it asks for
/// belongs to; as it came when it asks for no such page, or names no account.
async fn in_the_owners_browser(context: &AuthRoutesContext, request: Request) -> Request {
    let path = request.uri().path();
    if !path.starts_with("/providers/") && !path.starts_with("/api/providers/connect/oauth-init/") {
        return request;
    }
    let (mut parts, body) = request.into_parts();
    let cookies = parts
        .headers
        .get(header::COOKIE)
        .and_then(|cookies| cookies.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = if parts.method == Method::POST {
        to_bytes(body, usize::MAX).await.expect("the form")
    } else {
        Vec::new().into()
    };
    let form = String::from_utf8_lossy(&body).into_owned();
    let query = parts.uri.query().unwrap_or_default();
    // Which of several connect sessions the page reads, by its page id.
    let page_id = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("p="))
        .unwrap_or_default();
    let named = query
        .split('&')
        .chain(form.split('&'))
        .filter_map(|pair| pair.strip_prefix("token="))
        .chain(
            cookies
                .split("; ")
                .filter(|cookie| cookie.contains("dravr_connect_") && cookie.contains(page_id))
                .filter_map(|cookie| cookie.split_once('=').map(|(_, token)| token)),
        )
        .find_map(account_named_by);
    let session = match named {
        Some(account) => web_session(context, account).await,
        None => None,
    };
    if let Some(session) = session {
        let jar = if cookies.is_empty() {
            session
        } else {
            format!("{cookies}; {session}")
        };
        parts
            .headers
            .insert(header::COOKIE, HeaderValue::from_str(&jar).unwrap());
    }
    Request::from_parts(parts, Body::from(body))
}

/// The account a page's signed token names, read without checking it: the
/// routes do.
fn account_named_by(token: &str) -> Option<Uuid> {
    let claims = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    let claims: Value = serde_json::from_slice(&claims).ok()?;
    Uuid::parse_str(claims.get("sub")?.as_str()?).ok()
}

/// The session cookie of `account`, `None` for one the store does not hold.
async fn web_session(context: &AuthRoutesContext, account: Uuid) -> Option<String> {
    // SECURITY: Global lookup — a test fixture reading the user it signs in
    let user = context.repos.users.get_global(account).await.unwrap()?;
    let tenants = context.repos.tenants.list_for_user(account).await.unwrap();
    let token = context
        .auth_manager
        .generate_token_with_tenant(
            &user,
            &context.jwks_manager,
            tenants.first().map(|tenant| tenant.id.to_string()),
        )
        .unwrap();
    Some(format!("{}={token}", auth_cookie_name()))
}
