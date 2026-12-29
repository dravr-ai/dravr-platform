// ABOUTME: Constant-time equality for secrets, tokens and signatures, and the one unset-secret rule
// ABOUTME: The one comparison and the one configured-secret reader every webhook and OAuth verifier goes through
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::env;
use std::str;

use subtle::ConstantTimeEq;

/// The value the deployment's infrastructure stores in a secret until its real
/// value is added
///
/// The environment hands it through as an ordinary value, so every reader of
/// a configured secret reads it as unset ([`is_unset_secret`]).
pub const UNSET_SECRET_PLACEHOLDER: &str = "PLACEHOLDER_FILL_MANUALLY";

/// Whether a configured secret is unset: empty, nothing but whitespace, or
/// still the infrastructure's placeholder ([`UNSET_SECRET_PLACEHOLDER`])
///
/// A variable set to nothing, a secret-manager version holding a lone
/// newline, or one nobody has filled in yet, configures no secret. Keyed into
/// an HMAC or compared against a request, such a value is one anyone can
/// reproduce, so every reader of a configured secret answers it exactly as an
/// absent one. This is that one rule; [`configured_secret`] and
/// [`matches_configured_secret`] apply it, and a verifier holding a secret
/// handed to it by a caller checks it here.
///
/// # Examples
///
/// ```
/// use pierre_core::constant_time::{is_unset_secret, UNSET_SECRET_PLACEHOLDER};
///
/// assert!(is_unset_secret(b""));
/// assert!(is_unset_secret(b" \n\t"));
/// assert!(is_unset_secret(UNSET_SECRET_PLACEHOLDER.as_bytes()));
/// assert!(!is_unset_secret(b"whsec_abc"));
/// ```
#[must_use]
pub fn is_unset_secret(secret: &[u8]) -> bool {
    // Blank bytes and the placeholder are valid UTF-8, so a value that is not
    // UTF-8 is never unset.
    str::from_utf8(secret).is_ok_and(|text| {
        let text = text.trim();
        text.is_empty() || text == UNSET_SECRET_PLACEHOLDER
    })
}

/// The secret environment variable `var` configures, or `None` when it is
/// unset, blank or the infrastructure's placeholder ([`is_unset_secret`])
///
/// The value is returned as configured, untrimmed: surrounding whitespace in a
/// real secret is part of the key the other side signs with.
#[must_use]
pub fn configured_secret(var: &str) -> Option<String> {
    configured_value(env::var(var).ok())
}

/// The secret `raw` configures, or `None` when it is absent, blank or the
/// infrastructure's placeholder ([`is_unset_secret`]): [`configured_secret`]'s
/// rule over a value already read.
///
/// # Examples
///
/// ```
/// use pierre_core::constant_time::configured_value;
///
/// assert_eq!(configured_value(Some(" \n".to_owned())), None);
/// assert_eq!(configured_value(Some("whsec_abc".to_owned())).as_deref(), Some("whsec_abc"));
/// ```
#[must_use]
pub fn configured_value(raw: Option<String>) -> Option<String> {
    raw.filter(|secret| !is_unset_secret(secret.as_bytes()))
}

/// Whether two secrets are byte-for-byte equal, compared in constant time
///
/// `==` on strings or slices returns at the first differing byte, so the time
/// it takes tells a caller how long a prefix of their guess was right. This
/// reads every byte of equal-length inputs whatever their content.
///
/// Inputs of different lengths are unequal, and that answer comes without
/// looking at either one's content: the length of a secret is not hidden,
/// only its bytes.
///
/// Two empty inputs are equal. That is right only where both sides are derived
/// by the caller for this one exchange: a PKCE challenge against its verifier,
/// an ID-token nonce or an OAuth `state` against the one this server issued. A
/// verifier holding a secret from configuration calls
/// [`matches_configured_secret`] instead, which an unset secret cannot pass.
///
/// # Examples
///
/// ```
/// use pierre_core::constant_time::secrets_equal;
///
/// assert!(secrets_equal(b"whsec_abc", b"whsec_abc"));
/// assert!(!secrets_equal(b"whsec_abc", b"whsec_abd"));
/// assert!(!secrets_equal(b"whsec_abc", b"whsec_ab"));
/// ```
#[must_use]
pub fn secrets_equal(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

/// Whether what a caller `presented` is the secret this deployment was
/// configured with, compared in constant time
///
/// `expected` is this side's value: a verify token or signing secret read from
/// the environment or a stored channel config, or a signature computed under
/// one. An unset `expected` ([`is_unset_secret`]: blank, or the
/// infrastructure's placeholder) matches nothing, the same value presented back
/// included: an unset secret would otherwise be satisfied by a request that
/// carries none, or carries the value it was left at. This is the one
/// difference from [`secrets_equal`], and the reason every verifier checking
/// against configuration goes through here instead of testing for emptiness
/// itself.
///
/// A signature computed under an empty key is not empty, so a signature
/// verifier refuses its empty key before it signs; this function cannot see
/// the key.
///
/// # Examples
///
/// ```
/// use pierre_core::constant_time::matches_configured_secret;
///
/// assert!(matches_configured_secret(b"verify-me", b"verify-me"));
/// assert!(!matches_configured_secret(b"verify-me", b"forged"));
/// // Nothing was configured: nothing matches.
/// assert!(!matches_configured_secret(b"", b""));
/// // Set to a blank: still nothing configured.
/// assert!(!matches_configured_secret(b"\n", b"\n"));
/// ```
#[must_use]
pub fn matches_configured_secret(expected: &[u8], presented: &[u8]) -> bool {
    !is_unset_secret(expected) && secrets_equal(expected, presented)
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::{
        configured_secret, is_unset_secret, matches_configured_secret, secrets_equal,
        UNSET_SECRET_PLACEHOLDER,
    };

    #[test]
    fn equal_secrets_match() {
        assert!(secrets_equal(b"verify-me", b"verify-me"));
    }

    #[test]
    fn same_length_secrets_differing_anywhere_do_not_match() {
        assert!(!secrets_equal(b"verify-me", b"Xerify-me"));
        assert!(!secrets_equal(b"verify-me", b"veriXy-me"));
        assert!(!secrets_equal(b"verify-me", b"verify-mX"));
    }

    #[test]
    fn secrets_of_different_lengths_do_not_match() {
        assert!(!secrets_equal(b"verify-me", b"verify-me-too"));
        assert!(!secrets_equal(b"verify-me-too", b"verify-me"));
        // A shared prefix is not a match, in either direction.
        assert!(!secrets_equal(b"verify", b"verify-me"));
    }

    #[test]
    fn empty_matches_only_empty() {
        assert!(secrets_equal(b"", b""));
        assert!(!secrets_equal(b"", b"verify-me"));
        assert!(!secrets_equal(b"verify-me", b""));
    }

    #[test]
    fn a_configured_secret_matches_only_itself() {
        assert!(matches_configured_secret(b"verify-me", b"verify-me"));
        assert!(!matches_configured_secret(b"verify-me", b"verify-mX"));
        assert!(!matches_configured_secret(b"verify-me", b"verify"));
        assert!(!matches_configured_secret(b"verify-me", b""));
    }

    #[test]
    fn an_unset_secret_matches_nothing() {
        assert!(!matches_configured_secret(b"", b""));
        assert!(!matches_configured_secret(b"", b"verify-me"));
    }

    #[test]
    fn a_blank_secret_matches_nothing() {
        for blank in [&b" "[..], b"\n", b"\r\n", b" \t \n"] {
            assert!(!matches_configured_secret(blank, blank));
            assert!(!matches_configured_secret(blank, b""));
            assert!(!matches_configured_secret(blank, b"verify-me"));
        }
    }

    #[test]
    fn the_infrastructures_placeholder_is_unset_and_matches_nothing() {
        for unfilled in [
            UNSET_SECRET_PLACEHOLDER.to_owned(),
            // A version added from a file keeps the file's trailing newline.
            format!("{UNSET_SECRET_PLACEHOLDER}\n"),
        ] {
            assert!(
                is_unset_secret(unfilled.as_bytes()),
                "bug: {unfilled:?} was read as a configured secret"
            );
            assert!(
                !matches_configured_secret(unfilled.as_bytes(), unfilled.as_bytes()),
                "bug: {unfilled:?} presented back was accepted"
            );
        }
        let real = format!("{UNSET_SECRET_PLACEHOLDER}-and-more");
        assert!(
            matches_configured_secret(real.as_bytes(), real.as_bytes()),
            "bug: a secret that only starts like the placeholder was refused"
        );
    }

    #[test]
    fn only_a_blank_or_the_placeholder_is_unset() {
        assert!(is_unset_secret(b""));
        assert!(is_unset_secret(b" \t\r\n"));
        assert!(!is_unset_secret(b"verify-me"));
        // Surrounding whitespace does not make a real secret unset.
        assert!(!is_unset_secret(b" verify-me\n"));
        // Bytes that are not text are a value, never a blank.
        assert!(!is_unset_secret(&[0xff, 0x20]));
    }

    #[test]
    fn an_unfilled_variable_configures_no_secret() {
        // A name no other test reads, so setting it races nothing.
        const VAR: &str = "PIERRE_CORE_CONSTANT_TIME_TEST_SECRET";
        env::remove_var(VAR);
        assert_eq!(configured_secret(VAR), None);
        for unfilled in ["", " ", "\n", " \t\r\n", UNSET_SECRET_PLACEHOLDER] {
            env::set_var(VAR, unfilled);
            assert_eq!(configured_secret(VAR), None, "{unfilled:?} is unset");
        }
        env::set_var(VAR, " real-secret\n");
        assert_eq!(
            configured_secret(VAR).as_deref(),
            Some(" real-secret\n"),
            "a real secret comes back as configured, untrimmed"
        );
        env::remove_var(VAR);
    }
}
