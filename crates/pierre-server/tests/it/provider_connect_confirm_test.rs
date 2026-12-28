// ABOUTME: A provider callback stores its grant only in the starter's signed-in browser, or once the reader confirms the account
// ABOUTME: Red if a callback elsewhere exchanges its code, spends its state or stores a token before that (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "provider-intervals-icu")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::http::StatusCode;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_core::models::{OAuthClientState, TenantId};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_auth::AuthRoutes;
use pierre_services::oauth_flow::{AuthUrlOptions, OAuthService};
use uuid::Uuid;

use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::impersonation::impersonation_of;
use crate::helpers::starter_browser::{
    session_cookie, word_the_confirmation, CONFIRM_TITLE, OTHER_ACCOUNT,
};
use crate::intervals_icu_oauth_test::{
    context_pointed_at, linked_user, mock_intervals, stored_token, MockIntervals, PROVIDER,
};

/// Where the iPhone app asks a connect to return.
const APP_RETURN: &str = "dravr://oauth-callback";

/// The code the provider sends back.
const CODE: &str = "icu-code-1";

/// One athlete's connect, started from the iPhone app and approved at the
/// provider, about to land on the callback.
struct Started {
    resources: Arc<ServerContext>,
    provider: Arc<MockIntervals>,
    user_id: Uuid,
    tenant: TenantId,
    state: String,
}

async fn started() -> Started {
    let (base, provider) = mock_intervals().await;
    let resources = context_pointed_at(&base).await;
    word_the_confirmation(&resources);
    let (user_id, tenant) = linked_user(&resources, "starter@example.com").await;
    let state = OAuthService::new(resources.data(), resources.common.config.clone())
        .get_auth_url(
            user_id,
            tenant,
            PROVIDER,
            AuthUrlOptions {
                return_redirect: Some(APP_RETURN),
            },
        )
        .await
        .expect("the connect starts")
        .state;
    Started {
        resources,
        provider,
        user_id,
        tenant,
        state,
    }
}

impl Started {
    async fn send(&self, request: AxumTestRequest, cookie: Option<&str>) -> AxumTestResponse {
        let request = match cookie {
            Some(cookie) => request.header("cookie", cookie),
            None => request,
        };
        request
            .send(AuthRoutes::routes(self.resources.auth_routes_context()))
            .await
    }

    /// The provider sends a browser holding `cookie` back.
    async fn land(&self, cookie: Option<&str>) -> AxumTestResponse {
        let uri = format!(
            "/api/oauth/callback/{PROVIDER}?code={CODE}&state={}",
            self.state
        );
        self.send(AxumTestRequest::get(&uri), cookie).await
    }

    /// The reader answers the confirmation page with `decision`.
    async fn answer(&self, decision: &str, cookie: Option<&str>) -> AxumTestResponse {
        let form = [
            ("provider", PROVIDER),
            ("state", self.state.as_str()),
            ("code", CODE),
            ("decision", decision),
        ];
        let request = AxumTestRequest::post("/api/oauth/connect/confirm").form(&form);
        self.send(request, cookie).await
    }

    async fn other_browser(&self) -> String {
        let (other, _) = linked_user(&self.resources, "someone-else@example.com").await;
        session_cookie(&self.resources, other).await
    }

    async fn assert_nothing_stored(&self, when: &str) {
        assert!(
            stored_token(&self.resources, self.user_id, self.tenant)
                .await
                .is_none(),
            "bug: a grant is stored {when}"
        );
        assert!(
            self.provider.exchanges.lock().unwrap().is_empty(),
            "bug: the code is exchanged {when}"
        );
    }

    async fn state_is_live(&self) -> bool {
        self.resources
            .common
            .repos
            .oauth_client_state
            .find_live_oauth_client_state(&self.state, PROVIDER, Timestamp::now())
            .await
            .unwrap()
            .is_some()
    }

    /// The browser went back to the app with `outcome`.
    fn assert_returned(response: &AxumTestResponse, outcome: &str) {
        assert_eq!(
            response.status_code(),
            StatusCode::FOUND,
            "bug: the browser is not sent back to the app"
        );
        let location = response.header("location").expect("a redirect");
        assert!(
            location.starts_with(APP_RETURN) && location.contains(outcome),
            "bug: the app is not told {outcome}: {location}"
        );
    }
}

#[tokio::test]
async fn the_starters_own_browser_completes_without_being_asked() {
    let s = started().await;
    let cookie = session_cookie(&s.resources, s.user_id).await;

    let response = s.land(Some(&cookie)).await;

    Started::assert_returned(&response, "success=true");
    assert!(
        stored_token(&s.resources, s.user_id, s.tenant)
            .await
            .is_some(),
        "bug: the starter's own browser stored no connection"
    );
}

#[tokio::test]
async fn a_browser_with_no_session_stores_nothing_until_it_confirms() {
    let s = started().await;

    let page = s.land(None).await;
    assert_eq!(
        page.status_code(),
        StatusCode::OK,
        "bug: a browser with no session is not shown the page"
    );
    assert_eq!(
        page.header("cache-control"),
        Some("no-store"),
        "bug: the confirmation page may be cached"
    );
    let body = page.text();
    assert!(body.contains(CONFIRM_TITLE), "{body}");
    assert!(
        body.contains("s***@example.com") && !body.contains("starter@example.com"),
        "bug: the page does not name the starter by a masked address: {body}"
    );
    s.assert_nothing_stored("before the reader confirms").await;
    assert!(
        s.state_is_live().await,
        "bug: asking spends the state the answer needs"
    );

    let response = s.answer("connect", None).await;
    Started::assert_returned(&response, "success=true");
    assert!(
        stored_token(&s.resources, s.user_id, s.tenant)
            .await
            .is_some(),
        "bug: a confirmed connect stored no connection"
    );
    assert_eq!(
        s.provider.exchanges.lock().unwrap().len(),
        1,
        "bug: the code was not exchanged exactly once"
    );
}

#[tokio::test]
async fn a_declined_confirmation_stores_nothing_and_ends_the_connect() {
    let s = started().await;
    s.land(None).await;

    let response = s.answer("cancel", None).await;

    Started::assert_returned(&response, "success=false");
    s.assert_nothing_stored("after the reader cancels").await;
    assert!(!s.state_is_live().await, "bug: a cancelled state is live");
    s.answer("connect", None).await;
    s.assert_nothing_stored("by an answer after a cancel").await;
}

#[tokio::test]
async fn another_accounts_browser_is_refused_even_when_it_confirms() {
    let s = started().await;
    let other = s.other_browser().await;

    for response in [
        s.land(Some(&other)).await,
        s.answer("connect", Some(&other)).await,
    ] {
        assert_eq!(
            response.status_code(),
            StatusCode::FORBIDDEN,
            "bug: another account's browser is not refused"
        );
        let body = response.text();
        assert!(body.contains(OTHER_ACCOUNT), "{body}");
    }
    s.assert_nothing_stored("in another account's browser")
        .await;

    // Signed out of that account, the same callback asks, and can go on.
    assert!(
        s.land(None).await.text().contains(CONFIRM_TITLE),
        "bug: a browser signed out of the other account is not asked"
    );
    Started::assert_returned(&s.answer("connect", None).await, "success=true");
}

#[tokio::test]
async fn a_support_session_on_the_starter_completes_nothing() {
    let s = started().await;
    let own = session_cookie(&s.resources, s.user_id).await;
    let bearer = own.replacen(&format!("{}=", auth_cookie_name()), "Bearer ", 1);
    let support = impersonation_of(&s.resources, &bearer).await.replacen(
        "Bearer ",
        &format!("{}=", auth_cookie_name()),
        1,
    );

    s.land(Some(&support)).await;
    s.answer("connect", Some(&support)).await;

    s.assert_nothing_stored("under a support session").await;
}

#[tokio::test]
async fn a_confirmation_naming_no_live_state_stores_nothing() {
    let mut s = started().await;
    "never-minted".clone_into(&mut s.state);

    let response = s.answer("connect", None).await;

    assert_ne!(
        response.status_code(),
        StatusCode::OK,
        "bug: a confirmation naming no live state is answered as a success"
    );
    s.assert_nothing_stored("for a state nobody started").await;
}

/// A state row that names no account has nobody to ask about, so neither the
/// callback nor a confirmation exchanges its code.
#[tokio::test]
async fn a_state_that_names_no_account_stores_nothing() {
    let mut s = started().await;
    "names-nobody".clone_into(&mut s.state);
    let now = Timestamp::now();
    let nameless = OAuthClientState {
        state: s.state.clone(),
        provider: PROVIDER.to_owned(),
        user_id: None,
        tenant_id: Some(s.tenant.to_string()),
        redirect_uri: "http://localhost:8081/api/oauth/callback/intervals_icu".to_owned(),
        scope: None,
        pkce_code_verifier: None,
        oauth_app_client_id: None,
        return_redirect: None,
        created_at: now,
        expires_at: now + Elapsed::minutes(10),
        used: false,
    };
    s.resources
        .common
        .repos
        .oauth_client_state
        .store_oauth_client_state(&nameless)
        .await
        .unwrap();

    s.land(None).await;
    s.answer("connect", None).await;

    s.assert_nothing_stored("for a state that names no account")
        .await;
}
