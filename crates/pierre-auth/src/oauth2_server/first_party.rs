// ABOUTME: Dravr's own web and mobile apps as OAuth clients of this authorization server
// ABOUTME: Their identifiers and the redirect URIs this deployment lets them receive a code at
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The first-party clients (carnet#787).
//!
//! Dravr's web and mobile apps sign in the way RFC 9700 §2.4 and RFC 8252
//! require of any client: the athlete types the password on this server's
//! hosted login page, never into the app, and the app receives an
//! authorization code it redeems with its PKCE verifier. Two things set them
//! apart from an integration:
//!
//! - **No consent screen.** The athlete is signing in to Dravr itself, so
//!   there is nothing to consent to, and the code is redeemed for a
//!   first-party session rather than a delegated grant.
//! - **Redirect URIs fixed by the deployment, not registered.** The web
//!   callback is `/auth/callback` on this deployment's own origins, and
//!   [`OWNER_CALLBACK_PATH`] on them where this server itself reads the code
//!   to learn whose browser a connect is in, and [`DEVICE_APPROVAL_PATH`],
//!   where an admin approves a CLI login; the mobile callback is the app's
//!   `dravr://auth/callback`. Because consent is
//!   skipped, a code must never reach any other place: anyone who started the
//!   flow holds the PKCE verifier, so a redirect they control would hand them
//!   the athlete's session.
//!
//! Both identifiers are public, as every browser and native client's is (RFC
//! 8252 §8.4). They are public clients: no secret, PKCE mandatory. Their
//! registration rows are written by a migration
//! (`20261006150000_first_party_oauth2_clients`), because the codes they are
//! issued reference one.

use pierre_core::permissions::scopes::OFFLINE_ACCESS;
use pierre_core::redaction;
use serde::{Deserialize, Serialize};
use std::iter;
use tracing::warn;
use url::Url;

/// The `client_id` Dravr's web app signs in as.
pub const WEB_CLIENT_ID: &str = "dravr-web";

/// The `client_id` Dravr's mobile app signs in as.
pub const MOBILE_CLIENT_ID: &str = "dravr-mobile";

/// The scope a first-party client requests to receive a refresh token beside its JWT.
///
/// `OpenID` Connect Core §11's name for "I will need to act while the user is
/// away", which is exactly what a phone closed for a week is. The mobile app
/// asks for it on every sign-in; the web app never does.
pub const OFFLINE_ACCESS_SCOPE: &str = OFFLINE_ACCESS;

/// The literal behind [`MOBILE_TEAM_ID`], a macro so `concat!` can compose it.
macro_rules! mobile_team_id {
    () => {
        "RGDD7MLAK7"
    };
}

/// The literal behind [`MOBILE_BUNDLE_ID`], a macro so `concat!` can compose it.
macro_rules! mobile_bundle_id {
    () => {
        "ai.dravr.app"
    };
}

/// The Apple Developer Team ID dravr-ios signs Dravr's iOS app with.
pub const MOBILE_TEAM_ID: &str = mobile_team_id!();

/// The bundle id of Dravr's iOS app, the APNs topic its pushes are sent to.
pub const MOBILE_BUNDLE_ID: &str = mobile_bundle_id!();

/// The App Attest app id of Dravr's iOS app: its Apple Team ID and bundle
/// id, which every attestation and assertion it signs names (carnet#810).
pub const MOBILE_APP_ATTEST_APP_ID: &str = concat!(mobile_team_id!(), ".", mobile_bundle_id!());

/// The path both apps receive their authorization code on.
pub const CALLBACK_PATH: &str = "/auth/callback";

/// The path a sign-in that proves whose browser goes on with a connect
/// returns to (carnet#2197): this server redeems its code, and gives the
/// browser no session for it.
pub const OWNER_CALLBACK_PATH: &str = "/api/oauth/owner/callback";

/// The page an admin approves a `pierre-cli auth login` on, and where the
/// sign-in it asks for returns. Its code is never redeemed: the page reads
/// the session the sign-in leaves on the authorization server.
pub const DEVICE_APPROVAL_PATH: &str = "/admin/device";

/// The mobile app's callback: its registered `dravr` scheme.
pub const MOBILE_CALLBACK_URI: &str = "dravr://auth/callback";

/// Whether `client_id` names one of Dravr's own apps.
#[must_use]
pub fn is_first_party(client_id: &str) -> bool {
    client_id == WEB_CLIENT_ID || client_id == MOBILE_CLIENT_ID
}

/// Whether a token naming `client_id` is a third party's: it names a client,
/// and not one of Dravr's own apps.
///
/// This is what makes a token a delegation, before the width of its grant.
/// Every token the authorization server mints for an application names that
/// application; a session names the Dravr app that signed in, or no client.
#[must_use]
pub fn names_third_party(client_id: Option<&str>) -> bool {
    client_id.is_some_and(|client_id| !is_first_party(client_id))
}

/// Where this deployment lets the first-party clients receive a code.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirstPartyRedirects {
    /// The origins the web app is served from (`scheme://host[:port]`); its
    /// callback is [`CALLBACK_PATH`] on each, a connect's sign-in returns to
    /// [`OWNER_CALLBACK_PATH`], and a device approval's to
    /// [`DEVICE_APPROVAL_PATH`].
    pub web_origins: Vec<String>,
}

impl FirstPartyRedirects {
    /// Whether `client_id`, a first-party client, may receive its code at
    /// `redirect_uri`. Exact matches only.
    #[must_use]
    pub fn accepts(&self, client_id: &str, redirect_uri: &str) -> bool {
        match client_id {
            WEB_CLIENT_ID => self.web_origins.iter().any(|origin| {
                redirect_uri
                    .strip_prefix(origin.trim_end_matches('/'))
                    .is_some_and(|path| {
                        [CALLBACK_PATH, OWNER_CALLBACK_PATH, DEVICE_APPROVAL_PATH].contains(&path)
                    })
            }),
            MOBILE_CLIENT_ID => redirect_uri == MOBILE_CALLBACK_URI,
            _ => false,
        }
    }
}

/// The origins Dravr's web app is served from: the frontend's own URL when
/// it is set, then the issuer, which serves the app wherever the frontend
/// and the API share one origin, then every other origin: `BASE_URL`'s, where a
/// connect's sign-in returns, and each that serves the web
/// app (`ALLOWED_MOBILE_REDIRECT_ORIGINS`, infra's
/// `local.frontend_extra_origins`: the previous frontend origins, the other
/// public hostnames and the frontend's run.app URLs). Athletes open the app on
/// each, and refusing one broke web sign-in (carnet#1145, carnet#1152).
/// Each reduced to `scheme://host[:port]`; one that does not parse is left out.
pub(crate) fn first_party_web_origins(
    frontend_url: Option<&str>,
    issuer_url: &str,
    other_origins: &[String],
) -> Vec<String> {
    let mut origins: Vec<String> = Vec::new();
    let candidates = frontend_url
        .into_iter()
        .chain(iter::once(issuer_url))
        .chain(other_origins.iter().map(String::as_str));
    for candidate in candidates {
        let Ok(url) = Url::parse(candidate.trim()) else {
            warn!(
                url = %redaction::redact_url(candidate),
                "Ignoring a first-party web origin that does not parse"
            );
            continue;
        };
        let origin = url.origin().ascii_serialization();
        if url.origin().is_tuple() && !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    origins
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redirects() -> FirstPartyRedirects {
        FirstPartyRedirects {
            web_origins: vec![
                "https://app.dravr.ai".to_owned(),
                "http://localhost:5173/".to_owned(),
            ],
        }
    }

    #[test]
    fn web_callback_is_the_callback_path_on_a_configured_origin() {
        let policy = redirects();
        assert!(policy.accepts(WEB_CLIENT_ID, "https://app.dravr.ai/auth/callback"));
        assert!(policy.accepts(WEB_CLIENT_ID, "http://localhost:5173/auth/callback"));
        assert!(
            policy.accepts(
                WEB_CLIENT_ID,
                "https://app.dravr.ai/api/oauth/owner/callback"
            ),
            "bug: a connect's sign-in has nowhere to return its code"
        );
        assert!(
            !policy.accepts(
                WEB_CLIENT_ID,
                "https://app.dravr.ai/api/oauth/owner/callback/x"
            ) && !policy.accepts(WEB_CLIENT_ID, "https://evil.io/api/oauth/owner/callback"),
            "bug: the connect's sign-in returns its code somewhere else"
        );
        assert!(
            policy.accepts(WEB_CLIENT_ID, "https://app.dravr.ai/admin/device"),
            "a device approval's sign-in returns to its page"
        );
        for elsewhere in [
            "https://app.dravr.ai/admin/device?user_code=WDJB-MJHT",
            "https://app.dravr.ai/admin/device/approve-web",
            "https://evil.io/admin/device",
        ] {
            assert!(
                !policy.accepts(WEB_CLIENT_ID, elsewhere),
                "and nowhere else: {elsewhere}"
            );
        }
        assert!(!policy.accepts(WEB_CLIENT_ID, "https://app.dravr.ai/auth/callback?x=1"));
        assert!(!policy.accepts(WEB_CLIENT_ID, "https://app.dravr.ai.evil.io/auth/callback"));
        assert!(!policy.accepts(WEB_CLIENT_ID, "https://evil.io/auth/callback"));
        assert!(!policy.accepts(WEB_CLIENT_ID, MOBILE_CALLBACK_URI));
    }

    #[test]
    fn mobile_callback_is_the_app_scheme() {
        let policy = redirects();
        assert!(policy.accepts(MOBILE_CLIENT_ID, MOBILE_CALLBACK_URI));
        assert!(!policy.accepts(MOBILE_CLIENT_ID, "https://app.dravr.ai/auth/callback"));
        assert!(!policy.accepts(MOBILE_CLIENT_ID, "dravr://auth/callback/x"));
        assert!(!policy.accepts(MOBILE_CLIENT_ID, "dravr://auth/callback?x=1"));
        assert!(
            !policy.accepts(MOBILE_CLIENT_ID, "exp://192.168.1.20:8082/--/auth/callback"),
            "bug: an Expo Go callback is accepted; dravr:// is the only app scheme"
        );
    }

    #[test]
    fn other_clients_are_never_first_party() {
        assert!(!is_first_party("mcp_client_123"));
        assert!(!redirects().accepts("mcp_client_123", MOBILE_CALLBACK_URI));
    }

    #[test]
    fn only_a_token_naming_another_client_is_a_third_partys() {
        assert!(
            names_third_party(Some("mcp_client_123")),
            "a registered client is a third party"
        );
        assert!(names_third_party(Some("")), "an empty name is no Dravr app");
        assert!(
            !names_third_party(Some(WEB_CLIENT_ID)),
            "the web app is Dravr's own"
        );
        assert!(
            !names_third_party(Some(MOBILE_CLIENT_ID)),
            "the mobile app is Dravr's own"
        );
        assert!(!names_third_party(None), "a session no client signed in to");
    }

    #[test]
    fn first_party_web_origins_are_the_frontend_then_the_issuer_reduced_to_origins() {
        assert_eq!(
            first_party_web_origins(
                Some(" https://app.dravr.ai/some/path?x=1 "),
                "https://api.dravr.ai/",
                &[]
            ),
            vec!["https://app.dravr.ai", "https://api.dravr.ai"]
        );
    }

    #[test]
    fn first_party_web_origins_drop_duplicates_and_what_names_no_origin() {
        // One origin serving both the app and the API is listed once.
        assert_eq!(
            first_party_web_origins(Some("http://localhost:8081/"), "http://localhost:8081", &[]),
            vec!["http://localhost:8081"]
        );
        // An unparsable FRONTEND_URL, or an opaque-origin one, adds nothing.
        assert_eq!(
            first_party_web_origins(Some("not a url"), "https://api.dravr.ai", &[]),
            vec!["https://api.dravr.ai"]
        );
        assert_eq!(
            first_party_web_origins(Some("dravr://auth/callback"), "https://api.dravr.ai", &[]),
            vec!["https://api.dravr.ai"]
        );
    }

    /// The run.app origin the frontend was served from before app.dravr.ai is
    /// still where athletes open the app; its callback must be accepted, or
    /// web sign-in dies with "Invalid `redirect_uri`" (carnet#1145).
    #[test]
    fn first_party_web_origins_keep_the_previous_frontend_origins() {
        let run_app = "https://web-frontend-abc123.a.run.app";
        let origins = first_party_web_origins(
            Some("https://app.dravr.ai"),
            "https://app.dravr.ai",
            &[format!("{run_app}/"), "*".to_owned()],
        );
        assert_eq!(
            origins,
            vec!["https://app.dravr.ai", run_app],
            "bug: a previous frontend origin is missing, or a `*` entry was kept"
        );

        let policy = FirstPartyRedirects {
            web_origins: origins,
        };
        assert!(
            policy.accepts(WEB_CLIENT_ID, &format!("{run_app}/auth/callback")),
            "bug: the web app is refused on its previous frontend origin"
        );
        assert!(
            policy.accepts(WEB_CLIENT_ID, "https://app.dravr.ai/auth/callback"),
            "bug: the web app is refused on its current frontend origin"
        );
        assert!(
            !policy.accepts(WEB_CLIENT_ID, "https://evil.run.app/auth/callback"),
            "bug: an origin nobody configured is accepted for the web app"
        );
    }

    #[test]
    fn the_app_attest_app_id_is_the_team_id_and_the_bundle_id() {
        // Wire value: Apple names this app id in every attestation and
        // assertion the signed iOS app makes, so it is pinned literally.
        assert_eq!(
            MOBILE_APP_ATTEST_APP_ID, "RGDD7MLAK7.ai.dravr.app",
            "bug: the App Attest app id no longer matches the one the iOS app is signed with"
        );
    }
}
