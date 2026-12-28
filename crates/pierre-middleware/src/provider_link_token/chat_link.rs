// ABOUTME: The signed proof a chat link page's confirmation carries: who just signed in, and for which link code
// ABOUTME: Its own audience and a ten-minute life; the link code it names is what makes it single-use (carnet#2197)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The chat link page's confirmation token.
//!
//! Signing in on the page a chat's link opens does not link the chat: the
//! page first names the chat account and the Dravr account, and links on the
//! reader's yes. That yes is a second request, and this token is how it says
//! who signed in, so the account is never read from a form field. It names one
//! link code, which is spent by the link it makes, and its own audience keeps
//! it apart from every other link-token, both ways.

use dravr_tronc::dates::{Elapsed, Timestamp};
use jsonwebtoken::{Algorithm, Header, Validation};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use pierre_core::errors::{AppError, AppResult};

use super::{decoding_key, encoding_key, PROVIDER_LINK_TOKEN_ISSUER};

/// How long the confirmation may be answered: as long as a link code lives.
const CHAT_LINK_CONFIRM_LIFETIME: Elapsed = Elapsed::minutes(10);

/// Audience of a chat link confirmation token.
const CHAT_LINK_CONFIRM_AUDIENCE: &str = "pierre-chat-link-confirm";

/// What a confirmation token says.
#[derive(Serialize, Deserialize)]
struct ChatLinkConfirmClaims {
    /// The Dravr account that signed in on the page
    sub: String,
    /// The link code it signed in for
    code: String,
    /// Issuer
    iss: String,
    /// Audience
    aud: String,
    /// Issued-at (unix seconds)
    iat: i64,
    /// Expiry (unix seconds)
    exp: i64,
}

/// Mint the proof that `user_id` signed in on the page of link code `code`.
///
/// # Errors
///
/// An internal error when JWT encoding fails.
pub fn mint_chat_link_confirm_token(
    user_id: Uuid,
    code: &str,
    admin_jwt_secret: &str,
) -> AppResult<String> {
    let now = Timestamp::now();
    let claims = ChatLinkConfirmClaims {
        sub: user_id.to_string(),
        code: code.to_owned(),
        iss: PROVIDER_LINK_TOKEN_ISSUER.to_owned(),
        aud: CHAT_LINK_CONFIRM_AUDIENCE.to_owned(),
        iat: now.epoch_seconds(),
        exp: (now + CHAT_LINK_CONFIRM_LIFETIME).epoch_seconds(),
    };
    let key = encoding_key(admin_jwt_secret)?;
    jsonwebtoken::encode(&Header::new(Algorithm::HS256), &claims, &key)
        .map_err(|e| AppError::internal(format!("Failed to encode chat link token: {e}")))
}

/// The account and the link code a confirmation token names.
///
/// # Errors
///
/// [`AppError::auth_invalid`] when the token is malformed, expired, signed
/// with another key, or any other link-token.
pub fn verify_chat_link_confirm_token(
    token: &str,
    admin_jwt_secret: &str,
) -> AppResult<(Uuid, String)> {
    let key = decoding_key(admin_jwt_secret)?;
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    validation.set_issuer(&[PROVIDER_LINK_TOKEN_ISSUER]);
    validation.set_audience(&[CHAT_LINK_CONFIRM_AUDIENCE]);
    let claims = jsonwebtoken::decode::<ChatLinkConfirmClaims>(token, &key, &validation)
        .map_err(|e| AppError::auth_invalid(format!("Invalid chat link token: {e}")))?
        .claims;
    let user_id = Uuid::parse_str(&claims.sub)
        .map_err(|e| AppError::auth_invalid(format!("Chat link token names no account: {e}")))?;
    Ok((user_id, claims.code))
}

#[cfg(test)]
mod tests {
    use super::super::mint_connect_link_token;
    use super::*;

    const SECRET: &str = "chat-link-test-secret";

    #[test]
    fn a_token_names_the_account_and_code_it_was_minted_for() {
        let user = Uuid::new_v4();
        let token = mint_chat_link_confirm_token(user, "code-1", SECRET).unwrap();
        assert_eq!(
            verify_chat_link_confirm_token(&token, SECRET).unwrap(),
            (user, "code-1".to_owned()),
            "bug: the token names another account or code than it was minted for"
        );
        assert!(
            verify_chat_link_confirm_token(&token, "another-secret").is_err(),
            "bug: a token verified under another key"
        );
    }

    #[test]
    fn no_other_link_token_confirms_a_chat_link() {
        let connect =
            mint_connect_link_token(Uuid::new_v4(), Uuid::new_v4(), "telegram", None, SECRET)
                .unwrap();
        assert!(
            verify_chat_link_confirm_token(&connect, SECRET).is_err(),
            "bug: a connect token confirmed a chat link"
        );
    }
}
