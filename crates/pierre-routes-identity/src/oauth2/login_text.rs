// ABOUTME: The hosted login page's text in the athlete's language, from the apps' own string catalogue
// ABOUTME: The locale is the app's own (ui_locales), else the browser's Accept-Language

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::http::{header, HeaderMap, StatusCode};
use pierre_auth::oauth2_server::first_party::is_first_party;
use pierre_auth::oauth2_server::models::OAuth2Error;
use pierre_auth::oauth2_server::rate_limiting::{outlasts_a_minute, KEY_TOO_MANY_ATTEMPTS_TODAY};
use pierre_contremaitre::consent_strings::{KEY_CONSENT_PRIVACY_POLICY, KEY_CONSENT_TERMS};
use pierre_contremaitre::hosted_strings::KEY_HOSTED_COMMON_SIGN_IN_UNAVAILABLE;
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_core::models::{page_locale, supported_ui_locale};

use super::consent_text::reader_locale;

/// "Sign in": the page title, its heading and the submit button
const KEY_SIGN_IN: &str = "auth.signInButton";
/// The email field's label
const KEY_EMAIL: &str = "auth.emailFieldLabel";
/// The password field's label
const KEY_PASSWORD: &str = "auth.passwordLabel";
/// The divider above "Continue with Google"
const KEY_OR: &str = "auth.orDivider";
/// "Continue with Google"
const KEY_GOOGLE: &str = "auth.googleContinueButton";
/// "Continue with Apple", worded as Apple's own button is in each language
/// (Human Interface Guidelines). A locale whose line is blank draws no
/// button.
const KEY_APPLE: &str = "auth.appleContinueButton";
/// "Sign-in failed": the failure page's title and heading
const KEY_FAILED: &str = "auth.loginFailed";
/// A refused email or password
const KEY_INVALID_CREDENTIALS: &str = "auth.invalidCredentials";
/// The failure page's way back to the form
const KEY_BACK: &str = "auth.backToSignIn";
/// A suspended account, once its password verified
const KEY_SUSPENDED: &str = "shell.accountSuspendedBody";
/// A full window of refused passwords that a minute empties (carnet#804)
const KEY_TOO_MANY: &str = "accountDeletion.tooManyAttempts";

/// The login form's text in one locale, owned so the page renders off the
/// request's thread.
#[derive(Debug, Clone)]
pub struct LoginPageLabels {
    /// The page's `lang` attribute
    pub lang: String,
    /// "Sign in": title, heading and submit button
    pub sign_in: String,
    /// The email field's label
    pub email: String,
    /// The password field's label
    pub password_label: String,
    /// The divider above "Continue with Google"
    pub or: String,
    /// "Continue with Google"
    pub google: String,
    /// "Continue with Apple"; empty when the catalogue has no such line,
    /// which hides the button
    pub apple: String,
    /// The privacy policy link at the foot of the page, worded as the
    /// consent screen words it
    pub privacy_policy: String,
    /// The terms link beside it
    pub terms: String,
}

impl LoginPageLabels {
    /// The labels the catalogue holds for `locale` (the default locale's
    /// for one it does not hold).
    #[must_use]
    pub fn new(strings: &MessagingStringsRegistry, locale: &str) -> Self {
        Self {
            lang: locale.to_owned(),
            sign_in: strings.get(KEY_SIGN_IN, locale),
            email: strings.get(KEY_EMAIL, locale),
            password_label: strings.get(KEY_PASSWORD, locale),
            or: strings.get(KEY_OR, locale),
            google: strings.get(KEY_GOOGLE, locale),
            apple: strings.get(KEY_APPLE, locale),
            privacy_policy: strings.get(KEY_CONSENT_PRIVACY_POLICY, locale),
            terms: strings.get(KEY_CONSENT_TERMS, locale),
        }
    }
}

/// What the hosted login and its failure page say, in one locale.
///
/// Dravr's web and mobile apps sign in on this page (carnet#787), so it
/// speaks their words from their catalogue — the same "Sign in" the button
/// that opened it said — in the language the browser asks for.
pub(super) struct LoginText<'a> {
    strings: &'a MessagingStringsRegistry,
    locale: &'static str,
}

impl<'a> LoginText<'a> {
    /// The text for a request: in the language the app that opened the page
    /// asked for (`ui_locales`, which Dravr's apps send as the language they
    /// are showing), else the browser's.
    pub(super) fn for_request(
        strings: &'a MessagingStringsRegistry,
        headers: &HeaderMap,
        ui_locales: Option<&str>,
    ) -> Self {
        let accept_language = headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|value| value.to_str().ok());
        Self {
            strings,
            locale: page_locale(ui_locales, accept_language),
        }
    }

    /// The text of the login form on the way to `client_id`.
    ///
    /// A third party's consent screen follows this page, so the two fall back
    /// alike: the first language the browser lists that the platform speaks,
    /// else English. Dravr's own apps show no consent and say which language
    /// they are in, so theirs stays [`Self::for_request`]'s.
    pub(super) fn for_client(
        strings: &'a MessagingStringsRegistry,
        headers: &HeaderMap,
        ui_locales: Option<&str>,
        client_id: Option<&str>,
    ) -> Self {
        if client_id.is_none_or(|client_id| client_id.is_empty() || is_first_party(client_id)) {
            return Self::for_request(strings, headers, ui_locales);
        }
        let accept_language = headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|value| value.to_str().ok());
        Self {
            strings,
            locale: supported_ui_locale(ui_locales)
                .unwrap_or_else(|| reader_locale(None, accept_language)),
        }
    }

    /// The login form's labels.
    pub(super) fn labels(&self) -> LoginPageLabels {
        LoginPageLabels::new(self.strings, self.locale)
    }

    fn get(&self, key: &str) -> String {
        self.strings.get(key, self.locale)
    }

    pub(super) fn failed(&self) -> String {
        self.get(KEY_FAILED)
    }

    pub(super) fn back(&self) -> String {
        self.get(KEY_BACK)
    }

    pub(super) fn invalid_credentials(&self) -> String {
        self.get(KEY_INVALID_CREDENTIALS)
    }

    pub(super) fn suspended(&self) -> String {
        self.get(KEY_SUSPENDED)
    }

    pub(super) fn unavailable(&self) -> String {
        self.strings.render(
            KEY_HOSTED_COMMON_SIGN_IN_UNAVAILABLE,
            self.locale,
            &["Dravr"],
        )
    }

    /// What a refusal the form met before any password was checked says:
    /// a full window of refused passwords (carnet#804), worded for how long
    /// it lasts, or a limiter that could not tell.
    pub(super) fn refusal(&self, error: &OAuth2Error) -> String {
        if error.http_status() == StatusCode::TOO_MANY_REQUESTS {
            self.get(if error.retry_after.is_some_and(outlasts_a_minute) {
                KEY_TOO_MANY_ATTEMPTS_TODAY
            } else {
                KEY_TOO_MANY
            })
        } else {
            self.unavailable()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_auth::oauth2_server::first_party::MOBILE_CLIENT_ID;
    use pierre_core::models::SUPPORTED_LOCALES;

    fn text_for(registry: &MessagingStringsRegistry, accept_language: &str) -> String {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, accept_language.parse().unwrap());
        LoginText::for_request(registry, &headers, None)
            .labels()
            .sign_in
    }

    #[test]
    fn every_key_has_text_in_every_locale() {
        let registry = MessagingStringsRegistry::new();
        for locale in SUPPORTED_LOCALES {
            for key in [
                KEY_SIGN_IN,
                KEY_EMAIL,
                KEY_PASSWORD,
                KEY_OR,
                KEY_GOOGLE,
                KEY_APPLE,
                KEY_CONSENT_PRIVACY_POLICY,
                KEY_CONSENT_TERMS,
                KEY_FAILED,
                KEY_INVALID_CREDENTIALS,
                KEY_BACK,
                KEY_SUSPENDED,
                KEY_TOO_MANY,
                KEY_TOO_MANY_ATTEMPTS_TODAY,
                KEY_HOSTED_COMMON_SIGN_IN_UNAVAILABLE,
            ] {
                assert!(!registry.get(key, locale).is_empty(), "{key} in {locale}");
            }
        }
    }

    #[test]
    fn the_browser_language_picks_the_text() {
        let registry = MessagingStringsRegistry::new();
        assert_eq!(text_for(&registry, "en-US,en;q=0.9"), "Sign in");
        assert_eq!(text_for(&registry, "fr-CA"), "Se connecter");
        assert_eq!(text_for(&registry, "de"), "Anmelden");
        // French, the default, for a language the product does not speak
        assert_eq!(text_for(&registry, "ja-JP"), "Se connecter");
    }

    #[test]
    fn a_refusal_says_to_wait_a_minute_only_when_a_minute_is_enough() {
        let registry = MessagingStringsRegistry::new();
        let text = LoginText {
            strings: &registry,
            locale: "en",
        };
        let refused = |retry_after: Option<u32>| {
            let mut error = OAuth2Error::too_many_requests("full");
            error.retry_after = retry_after;
            text.refusal(&error)
        };
        let a_minute = "Too many password attempts. Wait a minute, then try again.";
        assert_eq!(refused(None), a_minute, "no wait named");
        assert_eq!(refused(Some(60)), a_minute, "a minute is enough");
        assert_eq!(
            refused(Some(61)),
            "Too many password attempts today. Try again later, or reset your password to sign in now.",
            "a minute is not"
        );
    }

    #[test]
    fn a_third_partys_login_falls_back_as_its_consent_does() {
        let registry = MessagingStringsRegistry::new();
        let lang = |accept: &str, client: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT_LANGUAGE, accept.parse().unwrap());
            LoginText::for_client(&registry, &headers, None, client)
                .labels()
                .lang
        };
        for accept in ["ja-JP", "ja-JP,de;q=0.5", "en-US", "fr-CA"] {
            assert_eq!(
                lang(accept, Some("mcp_client_abc")),
                reader_locale(None, Some(accept)),
                "{accept}"
            );
        }
        assert_eq!(lang("ja-JP", Some("mcp_client_abc")), "en");
        assert_eq!(lang("ja-JP,de;q=0.5", Some("mcp_client_abc")), "de");
        // Dravr's own apps and a page naming no client keep the app fallback.
        assert_eq!(lang("ja-JP", Some(MOBILE_CLIENT_ID)), "fr");
        assert_eq!(lang("ja-JP", None), "fr");
    }

    #[test]
    fn the_app_language_wins_over_the_browser() {
        let registry = MessagingStringsRegistry::new();
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, "en-US".parse().unwrap());
        let text = |ui: Option<&str>| LoginText::for_request(&registry, &headers, ui).labels();
        assert_eq!(text(Some("fr")).sign_in, "Se connecter");
        assert_eq!(text(Some("ja de-CH")).lang, "de");
        // Nothing the product speaks: the browser decides
        assert_eq!(text(Some("ja")).lang, "en");
        assert_eq!(text(None).lang, "en");
    }
}
