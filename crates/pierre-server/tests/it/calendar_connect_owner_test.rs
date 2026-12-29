// ABOUTME: A calendar callback stores the account only in a browser whose holder signed in to the account that started the connect
// ABOUTME: Red if one landing elsewhere stores a source before that, or the starter's own browser is held back (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::OAuthClientState;
use pierre_database::repositories::CalendarSourceKind;
use pierre_mcp_server::routes::calendar_sources::CalendarSourceRoutes;
use pierre_services::calendar_sources::state_provider;
use tokio::time::sleep;

use crate::calendar_sources_test::{setup, Setup};
use crate::common::create_test_user_with_email;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::starter_browser::{
    session_cookie, sign_in_from, word_the_sign_in, Browser, LAPSED_TITLE, SIGN_IN_TITLE,
};

/// Where a held calendar callback goes on, or is given up.
const RESUME: &str = "/api/calendar-sources/connect/resume";

/// The account [`setup`] starts the connect from.
const STARTER: &str = "test@example.com";

async fn send(s: &Setup, browser: &mut Browser, request: AxumTestRequest) -> AxumTestResponse {
    browser
        .send(
            CalendarSourceRoutes::routes(Arc::clone(&s.resources)),
            request,
        )
        .await
}

/// Google sends a browser back with `state`.
fn landing(state: &str) -> AxumTestRequest {
    AxumTestRequest::get(&format!(
        "/api/calendar-sources/callback/google?code=code-1&state={state}"
    ))
}

async fn stored(s: &Setup) -> usize {
    s.resources
        .common
        .repos
        .calendar_sources
        .list_calendar_sources(s.tenant, s.user_id)
        .await
        .unwrap()
        .len()
}

#[tokio::test]
async fn the_athletes_own_browser_connects_without_being_asked() {
    let s = setup().await;
    let state = s.start().await;
    let mut own = Browser::holding(&session_cookie(&s.resources, s.user_id).await);

    send(&s, &mut own, landing(&state)).await;

    assert_eq!(
        stored(&s).await,
        1,
        "bug: the starter's browser is held back"
    );
}

#[tokio::test]
async fn a_browser_with_no_session_connects_once_it_signs_in_as_the_athlete() {
    let s = setup().await;
    word_the_sign_in(&s.resources);
    let state = s.start().await;
    let mut browser = Browser::default();

    let page = send(&s, &mut browser, landing(&state)).await.text();
    assert!(page.contains(SIGN_IN_TITLE), "{page}");
    assert_eq!(
        stored(&s).await,
        0,
        "bug: a calendar is stored before its account signs in"
    );

    let signed_in = sign_in_from(&s.resources, &mut browser, &page, STARTER).await;
    assert_eq!(
        signed_in.header("location"),
        Some(RESUME),
        "bug: the sign-in does not go on to the calendar's callback"
    );
    send(&s, &mut browser, AxumTestRequest::get(RESUME)).await;
    assert_eq!(
        stored(&s).await,
        1,
        "bug: a connect whose account signed in stores none"
    );
}

/// The sign-in may take longer than the connect it was asked for lives.
#[tokio::test]
async fn a_connect_that_lapsed_during_the_sign_in_says_to_start_again() {
    let s = setup().await;
    word_the_sign_in(&s.resources);
    let provider = state_provider(CalendarSourceKind::Google);
    let states = &s.resources.common.repos.oauth_client_state;
    let state = "lapses-soon";
    let now = Timestamp::now();
    states
        .store_oauth_client_state(&OAuthClientState {
            state: state.to_owned(),
            provider: provider.to_owned(),
            user_id: Some(s.user_id),
            tenant_id: Some(s.tenant.to_string()),
            redirect_uri: "https://app.test/api/calendar-sources/callback/google".to_owned(),
            scope: None,
            pkce_code_verifier: None,
            oauth_app_client_id: None,
            return_redirect: None,
            created_at: now,
            expires_at: now + Elapsed::seconds(3),
            used: false,
        })
        .await
        .unwrap();
    let mut browser = Browser::default();
    let page = send(&s, &mut browser, landing(state)).await.text();
    sign_in_from(&s.resources, &mut browser, &page, STARTER).await;
    while states
        .find_live_oauth_client_state(state, provider, Timestamp::now())
        .await
        .unwrap()
        .is_some()
    {
        sleep(Duration::from_millis(100)).await;
    }

    let lapsed = send(&s, &mut browser, AxumTestRequest::get(RESUME)).await;

    assert!(
        lapsed.body_text().contains(LAPSED_TITLE),
        "bug: the reader is not told to start again: {} {:?}",
        lapsed.body_text(),
        lapsed.header("location")
    );
    assert_eq!(stored(&s).await, 0, "bug: a lapsed connect is stored");
}

#[tokio::test]
async fn a_cancelled_connect_is_over() {
    let s = setup().await;
    word_the_sign_in(&s.resources);
    let state = s.start().await;
    let mut browser = Browser::default();
    send(&s, &mut browser, landing(&state)).await;

    send(&s, &mut browser, AxumTestRequest::post(RESUME)).await;

    let mut own = Browser::holding(&session_cookie(&s.resources, s.user_id).await);
    send(&s, &mut own, landing(&state)).await;
    assert_eq!(stored(&s).await, 0, "bug: a cancelled connect is stored");
}

#[tokio::test]
async fn another_accounts_browser_is_refused() {
    let s = setup().await;
    word_the_sign_in(&s.resources);
    let state = s.start().await;
    let (other, _) =
        create_test_user_with_email(&s.resources.agent.database, "someone-else@example.com")
            .await
            .unwrap();
    let mut browser = Browser::holding(&session_cookie(&s.resources, other).await);

    let refused = send(&s, &mut browser, landing(&state)).await;
    assert_eq!(
        refused.status_code(),
        StatusCode::FORBIDDEN,
        "bug: another account's browser is not refused"
    );
    send(&s, &mut browser, AxumTestRequest::get(RESUME)).await;
    assert_eq!(
        stored(&s).await,
        0,
        "bug: another account's browser stored a calendar connection"
    );
}
