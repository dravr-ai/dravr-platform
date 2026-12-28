// ABOUTME: The browser a connect was started from: the web app's session cookie of one athlete
// ABOUTME: For the suites that land a provider callback as the starter's own browser does (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Only the suites that land a callback call it.
#![allow(dead_code)]

use std::sync::Arc;

use pierre_auth::security::cookies::auth_cookie_name;
use pierre_contremaitre::hosted_strings::{
    KEY_HOSTED_CONNECT_CONFIRM_BODY, KEY_HOSTED_CONNECT_CONFIRM_CANCEL,
    KEY_HOSTED_CONNECT_CONFIRM_CONNECT, KEY_HOSTED_CONNECT_CONFIRM_OTHER_ACCOUNT,
    KEY_HOSTED_CONNECT_CONFIRM_TITLE,
};
use pierre_core::models::SUPPORTED_LOCALES;
use pierre_mcp_server::mcp::resources::ServerContext;
use uuid::Uuid;

use crate::common::generate_test_token;

/// What [`word_the_confirmation`] titles the confirmation page with.
pub(crate) const CONFIRM_TITLE: &str = "Fixture: connect this account?";
/// What [`word_the_confirmation`] says to a browser signed in as someone else.
pub(crate) const OTHER_ACCOUNT: &str = "Fixture: started from another account";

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

/// Give the confirmation page words of this suite's own, so what it pins is
/// what the page does and never how the catalogue puts it.
pub(crate) fn word_the_confirmation(resources: &ServerContext) {
    for locale in SUPPORTED_LOCALES {
        for (key, text) in [
            (KEY_HOSTED_CONNECT_CONFIRM_TITLE, CONFIRM_TITLE),
            (KEY_HOSTED_CONNECT_CONFIRM_BODY, "Fixture: {0} goes to {1}"),
            (KEY_HOSTED_CONNECT_CONFIRM_CONNECT, "Fixture: connect"),
            (KEY_HOSTED_CONNECT_CONFIRM_CANCEL, "Fixture: cancel"),
            (KEY_HOSTED_CONNECT_CONFIRM_OTHER_ACCOUNT, OTHER_ACCOUNT),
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
