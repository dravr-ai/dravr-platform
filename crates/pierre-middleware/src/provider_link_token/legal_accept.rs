// ABOUTME: The link-token of the hosted accept page a messaging athlete reaches from the Terms card, minted for one athlete
// ABOUTME: Its own audience and scope, a life its card decides; opening the page only verifies it, the agreement burns it (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The Terms card's link-token (carnet#1081, stage 2).
//!
//! An athlete who reaches Dravr only from a chat may have no password and no
//! web session, so the card links to a hosted page that a token alone opens.
//! The token is minted in-process, for the athlete the channel link names,
//! and posted in a direct message only.
//!
//! Opening the page burns nothing: chat apps fetch a link to preview it
//! before the athlete taps it, and a burn on that fetch would spend the link.
//! The agreement the page posts back burns the token's `jti` (see
//! [`super::NonceStore`]), so it is recorded once. The token's own audience
//! keeps it apart from every other link-token, both ways: no provider login,
//! connect picker or import page accepts it, and it accepts none of theirs.
//!
//! The card decides how long its link lives. A refusal's lives
//! [`LEGAL_REFUSAL_LINK_LIFETIME`], since every refused message brings a new
//! one; the ask an account is sent once a week must outlive the wait for the
//! next. That is longer than the `jti` is remembered, so the page itself
//! records nothing for an account that owes nothing.

use dravr_tronc::dates::{Elapsed, Timestamp};
use jsonwebtoken::{Algorithm, Header, Validation};
use uuid::Uuid;

use pierre_core::errors::{AppError, AppResult};

use super::{decoding_key, encoding_key, ProviderLinkTokenClaims, PROVIDER_LINK_TOKEN_ISSUER};

/// How long the link on a refusal's card lives (1 hour), as a connect link's.
pub const LEGAL_REFUSAL_LINK_LIFETIME: Elapsed = Elapsed::minutes(60);

/// Audience of a Terms link-token.
const LEGAL_ACCEPT_LINK_TOKEN_AUDIENCE: &str = "pierre-hosted-legal";

/// Scope of a Terms link-token, the one thing it does.
const LEGAL_ACCEPT_SCOPE: &str = "legal:accept";

/// The hosted accept page's path.
pub const LEGAL_ACCEPT_PATH: &str = "/messaging/legal-accept";

/// Mint the Terms card's link-token for `user_id`, from `channel`.
///
/// `tenant_id` is the athlete's own tenant, `channel_thread` the
/// conversation the card was posted in, `lifetime` how long the link opens
/// the page.
///
/// # Errors
///
/// An internal error when JWT encoding fails.
pub fn mint_legal_accept_link_token(
    user_id: Uuid,
    tenant_id: Uuid,
    channel: &str,
    channel_thread: Option<&str>,
    lifetime: Elapsed,
    admin_jwt_secret: &str,
) -> AppResult<String> {
    let now = Timestamp::now();
    let claims = ProviderLinkTokenClaims {
        sub: user_id.to_string(),
        tid: tenant_id.to_string(),
        tgt: LEGAL_ACCEPT_SCOPE.to_owned(),
        channel: channel.to_owned(),
        channel_thread: channel_thread.map(str::to_owned),
        scope: LEGAL_ACCEPT_SCOPE.to_owned(),
        jti: Uuid::new_v4().to_string(),
        iss: PROVIDER_LINK_TOKEN_ISSUER.to_owned(),
        aud: LEGAL_ACCEPT_LINK_TOKEN_AUDIENCE.to_owned(),
        iat: now.epoch_seconds(),
        exp: (now + lifetime).epoch_seconds(),
    };
    let key = encoding_key(admin_jwt_secret)?;
    jsonwebtoken::encode(&Header::new(Algorithm::HS256), &claims, &key)
        .map_err(|e| AppError::internal(format!("Failed to encode Terms link-token: {e}")))
}

/// Verify a Terms link-token: signed by this server, unexpired, of this
/// audience and scope. It does not burn the `jti`: the page's agreement does.
///
/// # Errors
///
/// [`AppError::auth_invalid`] when the token is malformed, expired, signed
/// with another key, or any other link-token.
pub fn verify_legal_accept_link_token(
    token: &str,
    admin_jwt_secret: &str,
) -> AppResult<ProviderLinkTokenClaims> {
    let key = decoding_key(admin_jwt_secret)?;
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    validation.set_issuer(&[PROVIDER_LINK_TOKEN_ISSUER]);
    validation.set_audience(&[LEGAL_ACCEPT_LINK_TOKEN_AUDIENCE]);
    let data = jsonwebtoken::decode::<ProviderLinkTokenClaims>(token, &key, &validation)
        .map_err(|e| AppError::auth_invalid(format!("Invalid Terms link-token: {e}")))?;
    if data.claims.scope != LEGAL_ACCEPT_SCOPE {
        return Err(AppError::auth_invalid(
            "The link-token is not a Terms link-token",
        ));
    }
    Ok(data.claims)
}

#[cfg(test)]
mod tests {
    use super::super::{mint_connect_link_token, verify_link_token, CONNECT_PROVIDER};
    use super::*;

    const SECRET: &str = "legal-accept-test-secret";

    fn minted(user: Uuid, lifetime: Elapsed) -> String {
        mint_legal_accept_link_token(user, Uuid::new_v4(), "telegram", None, lifetime, SECRET)
            .unwrap()
    }

    #[test]
    fn a_terms_token_lives_as_long_as_its_card_says() {
        let week = Elapsed::days(7);
        let claims = verify_legal_accept_link_token(&minted(Uuid::new_v4(), week), SECRET).unwrap();
        assert_eq!(
            claims.exp - claims.iat,
            week.num_seconds(),
            "bug: the link does not live as long as its card says"
        );
        assert!(
            verify_legal_accept_link_token(&minted(Uuid::new_v4(), Elapsed::minutes(-10)), SECRET)
                .is_err(),
            "bug: a link past its life opened the page"
        );
    }

    #[test]
    fn a_terms_token_opens_only_its_own_page() {
        let user = Uuid::new_v4();
        let token = minted(user, LEGAL_REFUSAL_LINK_LIFETIME);
        let claims = verify_legal_accept_link_token(&token, SECRET).unwrap();
        assert_eq!(
            claims.sub,
            user.to_string(),
            "bug: a Terms token names another athlete"
        );
        assert!(
            verify_link_token(&token, SECRET, CONNECT_PROVIDER).is_err(),
            "bug: a Terms token opened the connect picker"
        );
        assert!(
            verify_legal_accept_link_token(&token, "another-secret").is_err(),
            "bug: a Terms token verified under another key"
        );
    }

    #[test]
    fn no_other_link_token_opens_the_terms_page() {
        let connect =
            mint_connect_link_token(Uuid::new_v4(), Uuid::new_v4(), "telegram", None, SECRET)
                .unwrap();
        assert!(
            verify_legal_accept_link_token(&connect, SECRET).is_err(),
            "bug: a connect token opened the Terms page"
        );
    }
}
