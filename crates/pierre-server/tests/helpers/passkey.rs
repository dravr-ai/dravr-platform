// ABOUTME: A test athlete's passkey, played by webauthn-rs's software authenticator, past its hold or still on it
// ABOUTME: And the consent screen's passkey confirmation: the options POST, the assertion, the two fields the form carries

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Every binary that loads `helpers` compiles this; only the passkey suites call it.
#![allow(dead_code)]

//! A step-up or agent-write approval is confirmed with a passkey on the
//! consent screen (carnet#1849). A suite that approves one runs a server
//! with passkeys on ([`passkeys_on`]), enrols a passkey for its athlete
//! ([`enrol_passkey`]), and posts the screen's confirmation
//! ([`passkey_proof`]) with the approval.

use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::config::PasskeyConfig;
use pierre_auth::passkeys::RequestChallengeResponse;
use pierre_config::environment::ServerConfig;
use pierre_contremaitre::passkey_strings::{
    KEY_PASSKEY_APPROVAL_ADD_LINK, KEY_PASSKEY_APPROVAL_FAILED, KEY_PASSKEY_APPROVAL_HELD,
    KEY_PASSKEY_APPROVAL_NONE, KEY_PASSKEY_APPROVAL_PROMPT, KEY_PASSKEY_APPROVAL_UNAVAILABLE,
    KEY_PASSKEY_APPROVAL_UNSUPPORTED,
};
use pierre_core::models::User;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_authenticator_rs::WebauthnAuthenticator;

use super::axum_test::AxumTestRequest;

/// Where the soft passkey runs its ceremonies: the web app's port under the
/// localhost issuer, which allows any port.
pub(crate) const PASSKEY_ORIGIN: &str = "http://localhost:3000";

/// The consent form's field carrying the ceremony id.
pub(crate) const FIELD_CEREMONY: &str = "passkey_ceremony_id";

/// The consent form's field carrying the browser's credential.
pub(crate) const FIELD_RESPONSE: &str = "passkey_response";

/// The consent screen's passkey lines, as a test words them: the pinned
/// catalogue may not hold them yet.
pub(crate) const PASSKEY_LINES: [(&str, &str); 7] = [
    (
        KEY_PASSKEY_APPROVAL_PROMPT,
        "Approving this needs your passkey (test wording).",
    ),
    (
        KEY_PASSKEY_APPROVAL_FAILED,
        "Your passkey did not confirm this.",
    ),
    (
        KEY_PASSKEY_APPROVAL_UNSUPPORTED,
        "This browser cannot use passkeys.",
    ),
    (
        KEY_PASSKEY_APPROVAL_NONE,
        "Approving this needs a passkey, and your account has none yet.",
    ),
    (KEY_PASSKEY_APPROVAL_ADD_LINK, "Add a passkey in Settings"),
    (
        KEY_PASSKEY_APPROVAL_HELD,
        "Your new passkey can approve this from {0}.",
    ),
    (
        KEY_PASSKEY_APPROVAL_UNAVAILABLE,
        "Approving this needs a passkey, and passkeys are not available on this server.",
    ),
];

/// `config` with passkeys on under its issuer, as a server on an HTTPS or
/// localhost issuer runs.
pub(crate) fn passkeys_on(mut config: ServerConfig) -> ServerConfig {
    config.oauth2_server.passkeys =
        PasskeyConfig::from_values(None, None, &config.oauth2_server.issuer_url)
            .unwrap()
            .map(Box::new);
    assert!(
        config.oauth2_server.passkeys.is_some(),
        "passkeys are on for issuer {}",
        config.oauth2_server.issuer_url
    );
    config
}

/// Word the consent screen's passkey lines in `locales`.
pub(crate) fn word_passkey_lines(resources: &ServerContext, locales: &[&str]) {
    let strings = &resources.mcp.messaging_strings_registry;
    for (key, line) in PASSKEY_LINES {
        let sha = format!("{:x}", Sha256::digest(line.as_bytes()));
        for locale in locales {
            strings.update(key, locale, line.to_owned(), sha.clone());
        }
    }
}

/// Register a soft passkey for `user`, approving from `approves_after`.
pub(crate) async fn enrol_passkey_held_until(
    resources: &ServerContext,
    user: &User,
    approves_after: Timestamp,
) -> SoftPasskey {
    let service = resources
        .auth
        .passkeys
        .as_ref()
        .expect("the server runs with passkeys on");
    let now = Timestamp::now();
    let challenge = service
        .start_registration(user.id, &user.email, &user.email, now)
        .await
        .unwrap();
    let mut authenticator = SoftPasskey::new(true);
    let response = authenticator
        .do_registration(Url::parse(PASSKEY_ORIGIN).unwrap(), challenge.options)
        .expect("the soft passkey answers the registration");
    service
        .finish_registration(
            user.id,
            &challenge.ceremony_id,
            &serde_json::to_string(&response).unwrap(),
            "Soft passkey",
            approves_after,
            now,
        )
        .await
        .unwrap();
    authenticator
}

/// Register a soft passkey for `user` whose 24 h hold has ended: it
/// approves now.
pub(crate) async fn enrol_passkey(resources: &ServerContext, user: &User) -> SoftPasskey {
    enrol_passkey_held_until(resources, user, Timestamp::now() - Elapsed::minutes(1)).await
}

/// A passkey confirmation of one consent screen, as its form posts it.
#[derive(Debug, Clone)]
pub(crate) struct PasskeyProof {
    pub(crate) ceremony_id: String,
    pub(crate) response: String,
}

impl PasskeyProof {
    /// The two form fields the screen's script fills.
    pub(crate) fn fields(&self) -> [(&'static str, String); 2] {
        [
            (FIELD_CEREMONY, self.ceremony_id.clone()),
            (FIELD_RESPONSE, self.response.clone()),
        ]
    }
}

/// What the consent screen's script does on Allow: ask `app` for a
/// challenge bound to the screen's review `digest` and its client, under the athlete's
/// `cookie` and the screen's synchronizer token for `user`, and have
/// `authenticator` answer it.
pub(crate) async fn passkey_proof(
    resources: &ServerContext,
    app: Router,
    (cookie, user): (&str, &User),
    (digest, client_id): (&str, &str),
    authenticator: &mut SoftPasskey,
) -> PasskeyProof {
    let csrf = resources.auth.csrf_manager.generate_token(user.id).unwrap();
    let options = AxumTestRequest::post("/oauth2/passkey/approval/options")
        .header("cookie", cookie)
        .header("x-csrf-token", &csrf)
        .json(&json!({ "digest": digest, "client_id": client_id }))
        .send(app)
        .await;
    assert_eq!(
        options.status(),
        200,
        "the approval options answer: {}",
        options.body_text()
    );
    assert_eq!(
        options.header("cache-control"),
        Some("no-store"),
        "bug: the approval challenge may be cached"
    );
    let challenge: Value = options.json();
    let request: RequestChallengeResponse =
        serde_json::from_value(challenge["options"].clone()).unwrap();
    let response = authenticator
        .do_authentication(Url::parse(PASSKEY_ORIGIN).unwrap(), request)
        .expect("the soft passkey answers the assertion");
    PasskeyProof {
        ceremony_id: challenge["ceremony_id"].as_str().unwrap().to_owned(),
        response: serde_json::to_string(&response).unwrap(),
    }
}
