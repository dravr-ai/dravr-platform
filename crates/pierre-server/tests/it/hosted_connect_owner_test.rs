// ABOUTME: A hosted connect page opens only in a browser whose holder signed in to the account it connects to, and names that account
// ABOUTME: Red if a page shows its form or token, spends its link or starts a connect before that (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(all(feature = "provider-sciotte", feature = "provider-intervals-icu"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::http::StatusCode;
use pierre_core::constants::oauth_providers::STRAVA_ARCHIVE;
use pierre_core::models::TenantId;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::provider_link_token::{
    mint_connect_link_token, mint_link_token, MintProviderLinkTokenArgs, HOSTED_SIGNIN_PATH,
};
use pierre_routes_auth::AuthRoutes;
use pierre_services::admin_ops::clear_user_rate_limit_override;
use uuid::Uuid;

use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::hosted_signin::{connect_session, opened_connect_page};
use crate::helpers::starter_browser::{
    session_cookie, sign_in_from, spend_request_budget, word_the_sign_in, Browser, CONNECTS_TO,
    OTHER_ACCOUNT, SIGN_IN_TITLE,
};
use crate::intervals_icu_oauth_test::{
    config_pointed_at, context_over, linked_user, mock_intervals, stored_token, PROVIDER,
};

/// The account the links were sent to.
const OWNER: &str = "owner@example.com";

/// [`OWNER`] as a page may show it.
const OWNER_MASKED: &str = "o***@example.com";

/// Another account, held by whoever a link reached.
const SOMEONE_ELSE: &str = "someone-else@example.com";

const PICKER: &str = "/providers/connect";
const INTERVALS_FORM: &str = "/providers/connect/intervals_icu";
const IMPORT: &str = "/providers/connect/import";

/// A server, and the athlete its links were sent to.
struct Sent {
    resources: Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
}

async fn sent() -> Sent {
    let (base, _) = mock_intervals().await;
    let mut config = config_pointed_at(&base);
    // Where the sign-in returns: an origin the web app signs in on.
    config
        .base_url
        .clone_from(&config.oauth2_server.first_party_redirects.web_origins[0]);
    let resources = context_over(config).await;
    word_the_sign_in(&resources);
    let (user_id, tenant) = linked_user(&resources, OWNER).await;
    Sent {
        resources,
        user_id,
        tenant,
    }
}

impl Sent {
    fn secret(&self) -> &str {
        &self.resources.auth.admin_jwt_secret
    }

    /// The connect link a chat sends the athlete.
    fn connect_link(&self) -> String {
        mint_connect_link_token(
            self.user_id,
            self.tenant.as_uuid(),
            "telegram",
            None,
            self.secret(),
        )
        .expect("a connect link")
    }

    /// The page a chat's reconnect link opens.
    fn sign_in_page(&self) -> String {
        let link = mint_link_token(
            &MintProviderLinkTokenArgs {
                user_id: self.user_id,
                tenant_id: self.tenant.as_uuid(),
                provider: "sciotte",
                target: "strava",
                channel: "telegram",
                channel_thread: None,
            },
            self.secret(),
        )
        .expect("a sign-in link");
        format!("{HOSTED_SIGNIN_PATH}?token={link}")
    }

    /// Every page that asks for something to connect, and the browser that
    /// opened its link: the picker's own pages render from its cookie.
    fn pages(&self) -> Vec<(String, Browser)> {
        let mut pages = vec![(self.sign_in_page(), Browser::default())];
        for page in [PICKER, INTERVALS_FORM, IMPORT] {
            let (url, cookie) = opened_connect_page(page, &self.connect_link(), self.secret());
            pages.push((url, Browser::holding(&cookie)));
        }
        pages
    }

    async fn send(&self, browser: &mut Browser, request: AxumTestRequest) -> AxumTestResponse {
        let mut context = self.resources.auth_routes_context();
        context.offered_archive_sources = vec![STRAVA_ARCHIVE];
        browser.send(AuthRoutes::routes(context), request).await
    }

    async fn open(&self, browser: &mut Browser, url: &str) -> AxumTestResponse {
        self.send(browser, AxumTestRequest::get(url)).await
    }

    /// Add the web session of `user_id` to `browser`.
    async fn sign_in_to_the_web_app(&self, browser: &mut Browser, user_id: Uuid) {
        browser.keep(&session_cookie(&self.resources, user_id).await);
    }
}

/// `page` asks for a sign-in to the owner's account, and holds nothing a
/// connect could go on with.
fn assert_asks_to_sign_in(page: &AxumTestResponse, url: &str) {
    assert_eq!(
        page.status_code(),
        StatusCode::OK,
        "bug: {url} does not show the sign-in page"
    );
    let body = page.body_text();
    assert!(
        body.contains(SIGN_IN_TITLE) && body.contains(OWNER_MASKED),
        "bug: {url} does not ask for a sign-in to the account it names: {body}"
    );
    assert!(
        !body.contains(OWNER),
        "bug: {url} shows the whole address: {body}"
    );
    for part in ["token: \"", "name=\"token\"", "<input"] {
        assert!(
            !body.contains(part),
            "bug: {url} hands {part} to a browser that is not the owner's: {body}"
        );
    }
}

/// `page` is the page at `url`, naming the owner's account before its first
/// field.
fn assert_names_its_account(page: &AxumTestResponse, url: &str) {
    assert_eq!(page.status_code(), StatusCode::OK, "bug: {url}");
    let body = page.body_text();
    let named = body
        .find(&format!("{CONNECTS_TO} {OWNER_MASKED}"))
        .unwrap_or_else(|| panic!("bug: {url} does not name its account: {body}"));
    let field = body
        .find("<input")
        .unwrap_or_else(|| panic!("{url} asks for something: {body}"));
    assert!(
        named < field,
        "bug: {url} asks for something before it names the account"
    );
    assert!(
        !body.contains(OWNER),
        "bug: {url} shows the whole address: {body}"
    );
}

/// The sign-in's return sent the browser back to `url`.
fn assert_sent_back(response: &AxumTestResponse, url: &str) {
    assert_eq!(
        (response.status_code(), response.header("location")),
        (StatusCode::SEE_OTHER, Some(url)),
        "bug: a sign-in to the page's account does not return to it"
    );
}

#[tokio::test]
async fn every_hosted_page_names_the_account_it_connects_to() {
    let s = sent().await;
    for (url, mut browser) in s.pages() {
        s.sign_in_to_the_web_app(&mut browser, s.user_id).await;
        assert_names_its_account(&s.open(&mut browser, &url).await, &url);
    }
}

#[tokio::test]
async fn a_browser_with_no_session_signs_in_and_goes_on_to_the_same_page() {
    let s = sent().await;
    for (url, mut browser) in s.pages() {
        let page = s.open(&mut browser, &url).await;
        assert_asks_to_sign_in(&page, &url);

        let signed_in = sign_in_from(&s.resources, &mut browser, &page.text(), OWNER).await;

        assert_sent_back(&signed_in, &url);
        assert_names_its_account(&s.open(&mut browser, &url).await, &url);
    }
}

#[tokio::test]
async fn a_browser_signed_in_as_someone_else_gets_no_page() {
    let s = sent().await;
    let (other, _) = linked_user(&s.resources, SOMEONE_ELSE).await;
    for (url, mut browser) in s.pages() {
        s.sign_in_to_the_web_app(&mut browser, other).await;
        let page = s.open(&mut browser, &url).await;
        assert_asks_to_sign_in(&page, &url);

        let refused = sign_in_from(&s.resources, &mut browser, &page.text(), SOMEONE_ELSE).await;

        assert_eq!(
            refused.status_code(),
            StatusCode::FORBIDDEN,
            "bug: {url} goes on for another account's sign-in"
        );
        assert!(
            refused.body_text().contains(OTHER_ACCOUNT),
            "{}",
            refused.body_text()
        );
        assert_asks_to_sign_in(&s.open(&mut browser, &url).await, &url);
    }
}

/// A session that could not be checked is no answer to whose it is: the page
/// asks for no sign-in, and its link is still good.
#[tokio::test]
async fn an_owner_over_their_budget_is_not_asked_to_sign_in() {
    let s = sent().await;
    spend_request_budget(&s.resources, s.user_id).await;
    let url = s.sign_in_page();
    let mut own = Browser::default();
    s.sign_in_to_the_web_app(&mut own, s.user_id).await;

    let refused = s.open(&mut own, &url).await;
    assert!(
        !refused.body_text().contains(SIGN_IN_TITLE) && !refused.body_text().contains("<input"),
        "bug: a session over its budget is read as nobody signed in: {}",
        refused.body_text()
    );

    clear_user_rate_limit_override(&s.resources.common.repos, s.user_id)
        .await
        .unwrap();
    assert_names_its_account(&s.open(&mut own, &url).await, &url);
}

/// A link that reached somebody else still opens for the athlete.
#[tokio::test]
async fn a_link_is_not_spent_by_a_browser_that_is_not_its_athletes() {
    let s = sent().await;
    let picker = format!("{PICKER}?token={}", s.connect_link());
    let start = format!(
        "/api/providers/connect/oauth-init/{PROVIDER}?token={}",
        s.connect_link()
    );
    for (url, opens) in [
        (s.sign_in_page(), StatusCode::OK),
        (picker, StatusCode::SEE_OTHER),
        (start, StatusCode::FOUND),
    ] {
        let page = s.open(&mut Browser::default(), &url).await;
        assert_asks_to_sign_in(&page, &url);
        assert!(
            !page
                .header_all("set-cookie")
                .iter()
                .any(|cookie| cookie.contains("dravr_connect_")),
            "bug: {url} opens a connect session in somebody else's browser"
        );

        let mut own = Browser::default();
        s.sign_in_to_the_web_app(&mut own, s.user_id).await;
        assert_eq!(
            s.open(&mut own, &url).await.status_code(),
            opens,
            "bug: {url} was spent by a browser that is not the athlete's"
        );
    }
}

/// The link of a reconnect notice, which starts the provider's authorization
/// itself.
#[tokio::test]
async fn an_oauth_start_goes_on_after_the_sign_in() {
    let s = sent().await;
    let url = format!(
        "/api/providers/connect/oauth-init/{PROVIDER}?token={}",
        s.connect_link()
    );
    let mut browser = Browser::default();
    let page = s.open(&mut browser, &url).await;
    assert_asks_to_sign_in(&page, &url);

    let signed_in = sign_in_from(&s.resources, &mut browser, &page.text(), OWNER).await;
    assert_sent_back(&signed_in, &url);
    let started = s.open(&mut browser, &url).await;

    assert_eq!(
        started.status_code(),
        StatusCode::FOUND,
        "bug: the start does not reach the provider: {}",
        started.body_text()
    );
    assert!(
        started
            .header("location")
            .is_some_and(|to| to.contains("client_id=")),
        "bug: the start leads somewhere else: {:?}",
        started.header("location")
    );
}

#[tokio::test]
async fn a_key_posted_from_another_browser_is_not_stored() {
    let s = sent().await;
    let session = connect_session(&s.connect_link(), s.secret());
    let form = [
        ("token", session.as_str()),
        ("athlete_id", "i123456"),
        ("api_key", "fixture-key"),
    ];
    let mut browser = Browser::default();

    let refused = s
        .send(
            &mut browser,
            AxumTestRequest::post(INTERVALS_FORM).form(&form),
        )
        .await;

    assert_asks_to_sign_in(&refused, INTERVALS_FORM);
    assert!(
        stored_token(&s.resources, s.user_id, s.tenant)
            .await
            .is_none(),
        "bug: a key is stored from a browser that is not the owner's"
    );
}
