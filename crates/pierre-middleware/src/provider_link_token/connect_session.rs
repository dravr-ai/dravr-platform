// ABOUTME: The hosted connect picker's session token, exchanged for the connect link-token the picker burned
// ABOUTME: It never appears in a URL: the page body, its HttpOnly cookie and its form bodies carry it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The connect picker's session token (carnet#1881).
//!
//! A connect link-token travels in a URL (a chat message, a browser history,
//! a forwarded link), so the picker burns it on the first open and exchanges
//! it for this session token. The session never appears in a URL: the
//! picker's page body, its `HttpOnly` cookie and its form bodies carry it.
//! Its own audience keeps it apart from every other token, both ways.

use dravr_tronc::dates::Timestamp;
use jsonwebtoken::{Algorithm, Header, Validation};

use pierre_core::errors::{AppError, AppResult};

use super::{
    decoding_key, encoding_key, provider_scope, ProviderLinkTokenClaims, CONNECT_PROVIDER,
    PROVIDER_LINK_TOKEN_ISSUER,
};

/// Audience of a connect session token.
///
/// It differs from the hosted-login audience, so [`super::verify_link_token`]
/// refuses a session (it opens no page) and [`verify_connect_session_token`]
/// refuses a link-token of any scope.
const CONNECT_SESSION_TOKEN_AUDIENCE: &str = "pierre-hosted-connect-session";

/// Exchange a burned connect link-token for the picker's session.
///
/// The session keeps the link-token's user, tenant, channel, connect scope
/// and `jti`, and expires with the link-token, so the exchange never extends
/// a link's life. The `jti` names the picker page the session belongs to: the
/// burned link's, which the pages put in their URLs as a page id, never a
/// credential, so the browser's cookie for that page is told apart from any
/// other connect session it holds.
///
/// # Errors
///
/// [`AppError::auth_invalid`] when `connect` is not a connect token's
/// claims; an internal error when JWT encoding fails.
pub fn mint_connect_session_token(
    connect: &ProviderLinkTokenClaims,
    admin_jwt_secret: &str,
) -> AppResult<String> {
    if connect.scope != provider_scope(CONNECT_PROVIDER) {
        return Err(AppError::auth_invalid(
            "Only a connect link-token is exchanged for a connect session",
        ));
    }
    let claims = ProviderLinkTokenClaims {
        aud: CONNECT_SESSION_TOKEN_AUDIENCE.to_owned(),
        iat: Timestamp::now().epoch_seconds(),
        ..connect.clone()
    };
    let key = encoding_key(admin_jwt_secret)?;
    jsonwebtoken::encode(&Header::new(Algorithm::HS256), &claims, &key)
        .map_err(|e| AppError::internal(format!("Failed to encode connect session token: {e}")))
}

/// Verify a connect session token.
///
/// Only a token [`mint_connect_session_token`] minted passes: a link-token,
/// a sign-in session, an import or a takeover token is refused by its
/// audience, before its scope is read.
///
/// # Errors
///
/// [`AppError::auth_invalid`] if the token is malformed, expired,
/// signature-invalid, or not a connect session token.
pub fn verify_connect_session_token(
    token: &str,
    admin_jwt_secret: &str,
) -> AppResult<ProviderLinkTokenClaims> {
    let key = decoding_key(admin_jwt_secret)?;
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    validation.set_issuer(&[PROVIDER_LINK_TOKEN_ISSUER]);
    validation.set_audience(&[CONNECT_SESSION_TOKEN_AUDIENCE]);
    let data = jsonwebtoken::decode::<ProviderLinkTokenClaims>(token, &key, &validation)
        .map_err(|e| AppError::auth_invalid(format!("Invalid connect session token: {e}")))?;
    if data.claims.scope != provider_scope(CONNECT_PROVIDER) {
        return Err(AppError::auth_invalid(format!(
            "Connect session token scope '{}' is not the connect scope",
            data.claims.scope
        )));
    }
    Ok(data.claims)
}

#[cfg(test)]
mod tests {
    use super::super::{
        mint_connect_link_token, mint_import_link_token, mint_link_token,
        mint_signin_session_token, verify_import_link_token, verify_link_token,
        verify_signin_session_token, MintProviderLinkTokenArgs,
    };
    use super::*;
    use uuid::Uuid;

    const SECRET: &str = "connect-session-test-secret";

    fn connect_claims() -> ProviderLinkTokenClaims {
        let token = mint_connect_link_token(
            Uuid::new_v4(),
            Uuid::new_v4(),
            "telegram",
            Some("t"),
            SECRET,
        )
        .expect("mint connect token");
        verify_link_token(&token, SECRET, CONNECT_PROVIDER).expect("verify connect token")
    }

    #[test]
    fn a_connect_session_keeps_the_link_and_expires_with_it() {
        let link = connect_claims();
        let token = mint_connect_session_token(&link, SECRET).expect("mint session");
        let session = verify_connect_session_token(&token, SECRET).expect("verify session");

        assert_eq!(
            (
                &session.sub,
                &session.tid,
                &session.tgt,
                &session.channel,
                &session.channel_thread,
                &session.scope
            ),
            (
                &link.sub,
                &link.tid,
                &link.tgt,
                &link.channel,
                &link.channel_thread,
                &link.scope
            ),
            "the session names the athlete, tenant, channel and scope its link did",
        );
        assert_eq!(session.jti, link.jti, "the session names its link's page");
        assert_eq!(session.exp, link.exp, "the session expires with its link");
    }

    #[test]
    fn link_and_connect_session_never_stand_in_for_each_other() {
        let link_token =
            mint_connect_link_token(Uuid::new_v4(), Uuid::new_v4(), "slack", None, SECRET)
                .expect("mint connect token");
        let link = verify_link_token(&link_token, SECRET, CONNECT_PROVIDER).expect("verify");
        let session = mint_connect_session_token(&link, SECRET).expect("mint session");

        assert!(
            verify_connect_session_token(&link_token, SECRET).is_err(),
            "a connect link-token passed as a connect session"
        );
        for provider in [CONNECT_PROVIDER, "sciotte"] {
            assert!(
                verify_link_token(&session, SECRET, provider).is_err(),
                "a connect session passed verify_link_token for {provider}"
            );
            assert!(
                verify_signin_session_token(&session, SECRET, provider).is_err(),
                "a connect session passed as a sign-in session for {provider}"
            );
        }
    }

    #[test]
    fn only_a_connect_token_is_exchanged_for_a_connect_session() {
        let sciotte = mint_link_token(
            &MintProviderLinkTokenArgs {
                user_id: Uuid::new_v4(),
                tenant_id: Uuid::new_v4(),
                provider: "sciotte",
                target: "garmin",
                channel: "telegram",
                channel_thread: None,
            },
            SECRET,
        )
        .expect("mint sciotte link token");
        let sciotte = verify_link_token(&sciotte, SECRET, "sciotte").expect("verify");
        assert!(
            mint_connect_session_token(&sciotte, SECRET).is_err(),
            "a sciotte link-token was exchanged for a connect session"
        );

        let signin = mint_signin_session_token(&sciotte, SECRET).expect("mint sign-in session");
        let signin = verify_signin_session_token(&signin, SECRET, "sciotte").expect("verify");
        assert!(
            mint_connect_session_token(&signin, SECRET).is_err(),
            "a sign-in session was exchanged for a connect session"
        );
    }

    #[test]
    fn a_connect_session_opens_the_import_page_as_its_link_did() {
        let link = connect_claims();
        let session = mint_connect_session_token(&link, SECRET).expect("mint session");
        let session = verify_connect_session_token(&session, SECRET).expect("verify");
        let import = mint_import_link_token(&session, "strava_archive", SECRET)
            .expect("a connect session narrows into an import token");
        let import = verify_import_link_token(&import, SECRET, "strava_archive")
            .expect("verify the import token");
        assert_eq!(
            (&import.sub, &import.tid),
            (&link.sub, &link.tid),
            "the import token names the athlete and tenant of the link the session came from"
        );
    }
}
