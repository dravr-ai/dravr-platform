// ABOUTME: Recognizes the browser an account was registered in when it confirms the address, through a secret cookie
// ABOUTME: The server keeps the secret's hash only; confirming from that browser keeps the password chosen there

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The register form leaves every browser the same kind of cookie, whether or
//! not an account came of it, so its presence says nothing about an address.
//! A browser that has one already keeps it: it may be waiting on another
//! address too.

use axum::http::{header, HeaderMap, HeaderValue};
use pierre_auth::security::cookies::{
    get_cookie_value, registering_browser_cookie_name, SecureCookieConfig,
};
use pierre_services::link_token::{generate_link_token, split_link_token};
use secrecy::{ExposeSecret, SecretString};
use tracing::error;

/// How long a browser is recognized: past the life of any confirmation link,
/// and of the ones re-sent after it.
const REMEMBERED_SECS: i64 = 30 * 24 * 60 * 60;

/// A browser that holds the register form's secret.
pub(crate) struct RegisteringBrowser {
    secret: SecretString,
    hash: String,
}

impl RegisteringBrowser {
    /// The browser `headers` come from, when it holds a secret.
    pub(crate) fn recognize(headers: &HeaderMap) -> Option<Self> {
        let secret = get_cookie_value(headers, &registering_browser_cookie_name())?;
        let (_, hash) = split_link_token(&secret)?;
        Some(Self {
            secret: SecretString::from(secret),
            hash,
        })
    }

    /// The browser `headers` come from, given a secret when it holds none.
    pub(crate) fn recognize_or_mint(headers: &HeaderMap) -> Self {
        Self::recognize(headers).unwrap_or_else(|| {
            let minted = generate_link_token();
            Self {
                secret: SecretString::from(minted.token),
                hash: minted.verifier_hash,
            }
        })
    }

    /// What the server records of the secret.
    pub(crate) fn hash(&self) -> &str {
        &self.hash
    }

    /// Have the browser keep its secret.
    pub(crate) fn remember(&self, headers: &mut HeaderMap) {
        let cookie = SecureCookieConfig::new(
            registering_browser_cookie_name(),
            self.secret.expose_secret().to_owned(),
            REMEMBERED_SECS,
        );
        match HeaderValue::from_str(&cookie.build()) {
            Ok(value) => {
                headers.append(header::SET_COOKIE, value);
            }
            Err(e) => error!(error = %e, "The registering browser's cookie could not be set"),
        }
    }
}
