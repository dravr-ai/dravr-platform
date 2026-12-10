// ABOUTME: The bearer a hosted sign-in or connect page's calls carry, for suites that drive those routes in-process
// ABOUTME: A link-token is exchanged at the open that burns it; the routes refuse the link itself (carnet#1874, carnet#1881)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Only the suites that drive the hosted sign-in routes call it.
#![allow(dead_code)]

use pierre_middleware::provider_link_token::{
    mint_connect_session_token, mint_link_token, mint_signin_session_token,
    verify_connect_session_token, verify_link_token, MintProviderLinkTokenArgs, CONNECT_PROVIDER,
};

/// The sign-in session token the hosted page embeds for the link `args` mints.
///
/// It is what the page's login, 2FA, OTP and cancel calls send as their bearer.
pub(crate) fn hosted_signin_session(
    args: &MintProviderLinkTokenArgs<'_>,
    admin_jwt_secret: &str,
) -> String {
    let link = mint_link_token(args, admin_jwt_secret).expect("mint hosted-login token");
    let claims = verify_link_token(&link, admin_jwt_secret, args.provider).expect("verify link");
    mint_signin_session_token(&claims, admin_jwt_secret).expect("mint sign-in session")
}

/// The bearer a rendered hosted page embeds in its script's config.
pub(crate) fn embedded_page_token(page: &str) -> &str {
    let start = page.find("token: \"").map_or_else(
        || panic!("the page embeds a token: {page}"),
        |at| at + "token: \"".len(),
    );
    let end = page[start..].find('"').expect("the token string closes");
    &page[start..start + end]
}

/// The connect session the hosted connect picker exchanges the connect
/// link-token `link` for: the bearer of the picker's calls and the value of
/// its cookie.
pub(crate) fn connect_session(link: &str, admin_jwt_secret: &str) -> String {
    let claims =
        verify_link_token(link, admin_jwt_secret, CONNECT_PROVIDER).expect("verify connect link");
    mint_connect_session_token(&claims, admin_jwt_secret).expect("mint connect session")
}

/// The picker page id the connect session `session` belongs to: what page
/// URLs carry as `?p=`.
pub(crate) fn connect_page_id(session: &str, admin_jwt_secret: &str) -> String {
    verify_connect_session_token(session, admin_jwt_secret)
        .expect("verify connect session")
        .jti
}

/// The `Cookie` header of a browser holding the connect session `session`,
/// over the plain-HTTP origin the test servers run on: one cookie per picker
/// page, named by its page id.
pub(crate) fn connect_session_cookie(session: &str, admin_jwt_secret: &str) -> String {
    format!(
        "dravr_connect_{}={session}",
        connect_page_id(session, admin_jwt_secret)
    )
}

/// The value of the hidden `token` field a hosted connect form posts.
pub(crate) fn hidden_form_token(page: &str) -> &str {
    const FIELD: &str = r#"name="token" value=""#;
    let start = page.find(FIELD).map_or_else(
        || panic!("the page carries a hidden token field: {page}"),
        |at| at + FIELD.len(),
    );
    let end = page[start..].find('"').expect("the field value closes");
    &page[start..start + end]
}

/// The hosted connect page `path` as the browser that opened the connect
/// link `link` reaches it: its URL, naming the picker page by `?p=`, and the
/// `Cookie` header holding that page's session.
pub(crate) fn opened_connect_page(
    path: &str,
    link: &str,
    admin_jwt_secret: &str,
) -> (String, String) {
    let session = connect_session(link, admin_jwt_secret);
    let separator = if path.contains('?') { '&' } else { '?' };
    (
        format!(
            "{path}{separator}p={}",
            connect_page_id(&session, admin_jwt_secret)
        ),
        connect_session_cookie(&session, admin_jwt_secret),
    )
}

/// The signature a success URL carries beside `tenant` for its way back to
/// `channel` (carnet#2061), as `pierre_routes_auth::chat_return` signs it:
/// hex HMAC-SHA256 under the admin JWT secret over the length-prefixed
/// domain, tenant and channel. Pinned here so a URL a suite compares whole
/// fails when the server signs anything else.
pub(crate) fn chat_return_signature(admin_jwt_secret: &str, tenant: &str, channel: &str) -> String {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(admin_jwt_secret.as_bytes())
        .expect("any secret keys an HMAC");
    for part in [
        b"dravr.chat-return.v1".as_slice(),
        tenant.as_bytes(),
        channel.as_bytes(),
    ] {
        mac.update(&part.len().to_be_bytes());
        mac.update(part);
    }
    hex::encode(mac.finalize().into_bytes())
}
