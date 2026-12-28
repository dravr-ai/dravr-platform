// ABOUTME: Drives the chat link page past its sign-in: reads the confirmation it answers with and posts the reader's yes
// ABOUTME: For the suites that need a chat account linked through the page, in-process
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Only the suites that link through the page call it.
#![allow(dead_code)]

use axum::Router;
use serde::Serialize;

use super::axum_test::{AxumTestRequest, AxumTestResponse};

/// The confirmation token `page` carries, `None` when it asks for none.
pub(crate) fn confirmation_token(page: &str) -> Option<String> {
    page.split(r#"name="token" value=""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .map(str::to_owned)
}

/// Confirm the link `page` asks about.
pub(crate) async fn confirm(app: Router, page: &str) -> AxumTestResponse {
    let token = confirmation_token(page)
        .unwrap_or_else(|| panic!("bug: the page asks for no confirmation: {page}"));
    AxumTestRequest::post("/messaging/link/confirm")
        .form(&[("token", token.as_str())])
        .send(app)
        .await
}

/// Sign in or register with `form` on the link page, then confirm the link.
pub(crate) async fn sign_in_and_confirm<T: Serialize + Sync>(
    app: Router,
    form: &T,
) -> AxumTestResponse {
    let page = AxumTestRequest::post("/messaging/link/auth")
        .form(form)
        .send(app.clone())
        .await
        .text();
    confirm(app, &page).await
}
