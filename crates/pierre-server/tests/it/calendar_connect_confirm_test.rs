// ABOUTME: A calendar callback stores the account only in the starter's signed-in browser, or once the reader confirms it
// ABOUTME: Red if one landing elsewhere stores a source before that, or the starter's own browser is held back (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::http::StatusCode;
use pierre_mcp_server::routes::calendar_sources::CalendarSourceRoutes;

use crate::calendar_sources_test::{setup, Setup};
use crate::common::create_test_user_with_email;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::starter_browser::{session_cookie, word_the_confirmation, CONFIRM_TITLE};

async fn send(s: &Setup, request: AxumTestRequest) -> AxumTestResponse {
    request
        .send(CalendarSourceRoutes::routes(Arc::clone(&s.resources)))
        .await
}

/// Google sends a browser back with `state`.
fn landing(state: &str) -> AxumTestRequest {
    AxumTestRequest::get(&format!(
        "/api/calendar-sources/callback/google?code=code-1&state={state}"
    ))
}

/// The reader answers the confirmation page with `decision`.
fn answer(state: &str, decision: &str) -> AxumTestRequest {
    AxumTestRequest::post("/api/calendar-sources/connect/confirm").form(&[
        ("provider", "calendar_google"),
        ("state", state),
        ("code", "code-1"),
        ("decision", decision),
    ])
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
    let cookie = session_cookie(&s.resources, s.user_id).await;

    send(&s, landing(&state).header("cookie", &cookie)).await;

    assert_eq!(
        stored(&s).await,
        1,
        "bug: the starter's browser is held back"
    );
}

#[tokio::test]
async fn a_browser_with_no_session_stores_nothing_until_it_confirms() {
    let s = setup().await;
    word_the_confirmation(&s.resources);
    let state = s.start().await;

    let page = send(&s, landing(&state)).await.text();
    assert!(page.contains(CONFIRM_TITLE), "{page}");
    assert_eq!(stored(&s).await, 0, "bug: a calendar is stored unconfirmed");

    send(&s, answer(&state, "connect")).await;
    assert_eq!(stored(&s).await, 1, "bug: a confirmed connect stores none");
}

#[tokio::test]
async fn a_cancelled_confirmation_ends_the_connect() {
    let s = setup().await;
    let state = s.start().await;

    send(&s, answer(&state, "cancel")).await;
    send(&s, answer(&state, "connect")).await;

    assert_eq!(stored(&s).await, 0, "bug: a cancelled connect is stored");
}

#[tokio::test]
async fn another_accounts_browser_is_refused() {
    let s = setup().await;
    word_the_confirmation(&s.resources);
    let state = s.start().await;
    let (other, _) =
        create_test_user_with_email(&s.resources.agent.database, "someone-else@example.com")
            .await
            .unwrap();
    let cookie = session_cookie(&s.resources, other).await;

    for request in [landing(&state), answer(&state, "connect")] {
        let refused = send(&s, request.header("cookie", &cookie)).await;
        assert_eq!(
            refused.status_code(),
            StatusCode::FORBIDDEN,
            "bug: another account's browser is not refused"
        );
    }
    assert_eq!(
        stored(&s).await,
        0,
        "bug: another account's browser stored a calendar connection"
    );
}
