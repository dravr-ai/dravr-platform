// ABOUTME: One outage of one LLM account: why it ran out, when, and when the vendor said it returns
// ABOUTME: The account is a digest of its credential, so a row never holds the key
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use sha2::{Digest, Sha256};

/// The key an account's outages are kept under: a digest of its credential,
/// so the same key is the same account wherever it sits in the chain and no
/// row holds a secret.
#[must_use]
pub fn llm_account_key(credential: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"pierre-llm-account-v1:");
    hasher.update(credential.trim().as_bytes());
    format!("{:x}", hasher.finalize())
}

/// An LLM account that refuses every call because it is out: its prepaid
/// credit is spent, its spend limit is reached or its usage window is used up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmAccountOutage {
    /// Digest of the account's credential, the key outages are kept under.
    pub account: String,
    /// The chain tier the account served when it ran out (`anthropic#2`).
    pub provider: String,
    /// Why it refuses: `spent_credit`, `spend_limit` or `usage_window`.
    pub reason: String,
    /// Unix milliseconds of the first refusal.
    pub emptied_at_ms: i64,
    /// Unix milliseconds of the latest refusal: only an answer to a call that
    /// began after it says the account is back.
    pub last_refused_at_ms: i64,
    /// Unix milliseconds of the reset the vendor stated; `None` when it
    /// stated none.
    pub resets_at_ms: Option<i64>,
    /// Unix milliseconds before which an instance that knows of the outage
    /// does not ask the account again.
    pub next_check_at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::llm_account_key;

    #[test]
    fn an_account_key_follows_the_credential_and_never_shows_it() {
        let key = llm_account_key("sk-ant-one");
        assert_eq!(
            key,
            llm_account_key(" sk-ant-one\n"),
            "whitespace around a key does not make another account"
        );
        assert_ne!(
            key,
            llm_account_key("sk-ant-two"),
            "two keys are two accounts"
        );
        assert!(!key.contains("sk-ant"), "the key is never shown");
        assert_eq!(key.len(), 64, "a whole SHA-256 in hex");
    }
}
