// ABOUTME: The consent screen's passkey confirmation of a step-up or agent-write approval, bound to the grant's review digest
// ABOUTME: The screen says up front whether the athlete can confirm; the options POST starts the assertion, the submission finishes it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Passkey approval (carnet#1849, plan version 3 §1)
//!
//! A step-up (a one-off T2 question) and an agent-write grant record
//! `acr = owner_verified`, which owl PDPP §7.6 reserves for a device-bound
//! authenticator. The athlete signs in to the hosted page by any method,
//! then confirms the approval itself with a passkey on the consent screen:
//!
//! 1. The screen is rendered knowing whether the athlete holds a passkey
//!    past its hold ([`PasskeyGate`]). Without one it says what to do (add
//!    one in Settings, or wait until the hold ends) and offers no Allow.
//! 2. Allow runs `/oauth2/assets/passkey.js`, which posts
//!    `POST /oauth2/passkey/approval/options` with the screen's synchronizer
//!    token in `X-CSRF-Token` and the review digest the screen carries. The
//!    ceremony is bound to that digest, prefixed by its kind
//!    ([`approval_binding`]), so no other ceremony's binding (a removal's
//!    `remove:<id>`) can ever equal it.
//! 3. The script runs `navigator.credentials.get()` and submits the form
//!    with the ceremony id and the browser's response. The submission
//!    recomputes the digest from the request ([`OAuth2Routes::confirm_passkey`])
//!    and finishes the ceremony under it before any grant is written: a
//!    proof made for another screen does not verify.
//!
//! Every refusal goes back to the client as `access_denied`, its
//! `error_description` starting `passkey_required:` and saying what to do.
//! Neither challenges nor browser responses are logged.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_auth::oauth2_server::endpoints::CheckedAuthorization;
use pierre_auth::oauth2_server::models::OAuth2Error;
use pierre_auth::passkeys::{PasskeyError, PasskeyService};
use pierre_contremaitre::passkey_strings::{
    KEY_PASSKEY_APPROVAL_ADD_LINK, KEY_PASSKEY_APPROVAL_FAILED, KEY_PASSKEY_APPROVAL_HELD,
    KEY_PASSKEY_APPROVAL_NONE, KEY_PASSKEY_APPROVAL_PROMPT, KEY_PASSKEY_APPROVAL_UNAVAILABLE,
    KEY_PASSKEY_APPROVAL_UNSUPPORTED, KEY_PASSKEY_APPROVAL_WORKING,
};
use pierre_core::html::escape_html_attribute;
use serde::Deserialize;
use serde_json::json;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::consent::{
    ACCOUNT_UNAVAILABLE, CONSENT_EXPIRED, CONSENT_NOT_RECORDED, CONSENT_UNAVAILABLE,
};
use super::consent_text::ConsentText;
use super::federated_login::no_store;
use super::picker::GrantChoice;
use super::step_up::asks_passkey_approval;
use super::{OAuth2Context, OAuth2Routes};
use crate::oauth2_rate_limited::page_refusal;
use crate::passkey_enrol::CSRF_HEADER;

/// The consent form's field carrying the ceremony id the options answered.
pub(super) const FIELD_PASSKEY_CEREMONY: &str = "passkey_ceremony_id";

/// The consent form's field carrying the browser's `PublicKeyCredential`,
/// as JSON.
pub(super) const FIELD_PASSKEY_RESPONSE: &str = "passkey_response";

/// What an approval ceremony's binding starts with, before the screen's
/// review digest.
const BINDING_PREFIX: &str = "approve:";

/// What the binding of a ceremony approving an ask in the Dravr app starts
/// with (carnet#1833), before the review's digest and the ask's id.
const APP_BINDING_PREFIX: &str = "approve-app:";

/// The longest review digest the options POST takes: a SHA-256 in hex is 64.
const MAX_DIGEST_CHARS: usize = 128;

/// The longest client id the options POST takes.
const MAX_CLIENT_ID_CHARS: usize = 256;

/// The refusal of an approval submitted without a passkey confirmation.
const PASSKEY_PROOF_MISSING: &str = "passkey_required: approving this needs a passkey confirmation on the consent screen; choose Allow again and confirm with your passkey";

/// The refusal of a passkey confirmation that does not verify for this
/// approval: made for another screen, expired, already used, or refused by
/// the authenticator.
const PASSKEY_PROOF_REFUSED: &str = "passkey_required: the passkey confirmation did not verify for this approval; choose Allow again and confirm with your passkey";

/// The refusal on a server where passkeys are off.
const PASSKEYS_UNAVAILABLE: &str = "passkey_required: passkeys are not available on this server, so health records and agent-write access cannot be approved here";

/// Passkey approval as the consent routes hold it: the ceremonies, and the
/// web app's Settings section an athlete with no passkey is sent to.
#[derive(Debug, Clone)]
pub struct PasskeyApprovals {
    /// The ceremonies, under the configured relying party; shared by every
    /// clone of the routes' context across Tokio tasks
    pub service: Arc<PasskeyService>,
    /// Where passkeys are added: the web app's security settings
    pub settings_url: String,
}

/// `at` as a reader in `zone` reads it.
pub(super) fn local_time(at: Timestamp, zone: &Zone) -> String {
    zone.format(at, "%Y-%m-%d %H:%M %Z")
        .unwrap_or_else(|_| at.to_rfc3339())
}

/// The refusal of an approval posted with no passkey confirmation: the
/// athlete's passkeys say whether one was simply missing or none can confirm.
async fn missing_proof_refusal(
    approvals: &PasskeyApprovals,
    user_id: Uuid,
    now: Timestamp,
) -> OAuth2Error {
    warn!(user_id = %user_id, "Approval refused: no passkey confirmation");
    match approvals.service.approval_ready(user_id, now).await {
        Ok(()) => OAuth2Error::access_denied(PASSKEY_PROOF_MISSING),
        Err(e) => not_ready_refusal(&e, approvals),
    }
}

/// Finish the approval ceremony `ceremony_id` of `user_id` under `binding`
/// with the browser's `response`: the consent screen's confirmation, an
/// ask's approval in the Dravr app (carnet#1833) and a CLI login's alike. Answers the instant
/// it verified, which the approval records as its `auth_time`.
///
/// # Errors
/// As [`PasskeyService::finish_approval`] refuses the proof; a refusal is
/// logged by the check that failed, never with the proof.
pub(super) async fn confirm_passkey_proof(
    approvals: &PasskeyApprovals,
    binding: &str,
    ceremony_id: &str,
    response: &str,
    user_id: Uuid,
) -> Result<Timestamp, PasskeyError> {
    let now = Timestamp::now();
    match approvals
        .service
        .finish_approval(user_id, ceremony_id, binding, response, now)
        .await
    {
        Ok(()) => {
            info!(user_id = %user_id, "Approval confirmed with a passkey");
            Ok(now)
        }
        Err(PasskeyError::Store(e)) => {
            error!(user_id = %user_id, error = %e, "The passkey confirmation could not be checked");
            Err(PasskeyError::Store(e))
        }
        Err(e) => {
            // The reason names the check that failed, never the proof.
            warn!(user_id = %user_id, reason = %e, "Approval refused: the passkey confirmation did not verify");
            Err(e)
        }
    }
}

/// What the consent screen answers a passkey confirmation that did not
/// verify, `error` as [`confirm_passkey_proof`] refused it.
fn proof_refusal(error: &PasskeyError) -> OAuth2Error {
    match error {
        PasskeyError::Store(_) => OAuth2Error::server_error(CONSENT_NOT_RECORDED),
        _ => OAuth2Error::access_denied(PASSKEY_PROOF_REFUSED),
    }
}

/// The binding a ceremony approving client `client_id`'s screen with
/// review digest `digest` is started and finished under. Two clients asking
/// for the same access render the same digest, so the client is part of it:
/// a proof made on one client's screen never approves another's. The digest
/// is fixed-length hex and comes first, so no client id can be read as part
/// of it.
fn approval_binding(digest: &str, client_id: &str) -> String {
    format!("{BINDING_PREFIX}{digest}:{client_id}")
}

/// The binding a ceremony approving ask `ask_id` in the Dravr app, whose
/// review has digest `digest`, is started and finished under (carnet#1833).
/// The ask names it, so a proof made for one ask approves no other, even of
/// the same client and terms, nor any hosted screen: its prefix is its own.
pub(super) fn app_approval_binding(digest: &str, ask_id: &str) -> String {
    format!("{APP_BINDING_PREFIX}{digest}:{ask_id}")
}

/// The refusal of a passkey-confirmed approval for an athlete who cannot
/// confirm one: `error` as [`PasskeyService::approval_ready`] answered it.
fn not_ready_refusal(error: &PasskeyError, approvals: &PasskeyApprovals) -> OAuth2Error {
    match error {
        PasskeyError::NoPasskey => OAuth2Error::access_denied(&format!(
            "passkey_required: your account has no passkey; add one in Settings ({}), then connect this app again",
            approvals.settings_url
        )),
        PasskeyError::OnlyHeldPasskeys { approves_after } => {
            OAuth2Error::access_denied(&format!(
                "passkey_required: your new passkey can approve this from {}; connect this app again then",
                approves_after.to_rfc3339()
            ))
        }
        _ => OAuth2Error::server_error(CONSENT_NOT_RECORDED),
    }
}

/// What the consent screen says about the passkey confirmation an approval
/// needs, and whether it offers Allow.
#[derive(Debug, Clone)]
pub(super) enum PasskeyGate {
    /// The athlete can confirm: the screen carries the review digest the
    /// script asks the ceremony for
    Ready {
        /// The review digest of what Allow approves
        digest: String,
    },
    /// The athlete holds no passkey: the screen links to Settings
    NoPasskey {
        /// The web app's security settings
        settings_url: String,
    },
    /// Every passkey the athlete holds is on hold until `until`, read in
    /// their zone
    Held {
        /// When the first hold ends, as the athlete reads it
        until: String,
    },
    /// Passkeys are off on this server
    Unavailable,
}

impl PasskeyGate {
    /// Whether the screen offers Allow: only when the athlete can confirm.
    pub(super) const fn offers_approve(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// The gate's markup, in `text`'s language. Ready: the prompt, the two
    /// fields the script fills, and the script; otherwise what to do.
    pub(super) fn render(&self, text: &ConsentText<'_>) -> String {
        match self {
            Self::Ready { digest } => format!(
                concat!(
                    r#"<div id="passkey-approval" class="passkey-approval" data-binding="{binding}" data-working="{working}" data-failed="{failed}" data-unsupported="{unsupported}">"#,
                    r#"<p class="disclosure">{prompt}</p>"#,
                    r#"<input type="hidden" name="{ceremony}" value="">"#,
                    r#"<input type="hidden" name="{response}" value="">"#,
                    r#"<p id="passkey-status" role="status" hidden></p>"#,
                    r#"<script src="/oauth2/assets/passkey.js" defer></script></div>"#,
                ),
                binding = escape_html_attribute(digest),
                working = text.html(KEY_PASSKEY_APPROVAL_WORKING, &[]),
                failed = text.html(KEY_PASSKEY_APPROVAL_FAILED, &[]),
                unsupported = text.html(KEY_PASSKEY_APPROVAL_UNSUPPORTED, &[]),
                prompt = text.html(KEY_PASSKEY_APPROVAL_PROMPT, &[]),
                ceremony = FIELD_PASSKEY_CEREMONY,
                response = FIELD_PASSKEY_RESPONSE,
            ),
            Self::NoPasskey { settings_url } => format!(
                r#"<div class="passkey-approval passkey-missing"><p class="alert alert-error" role="alert">{}</p><a class="btn btn-secondary btn-block" href="{}">{}</a></div>"#,
                text.html(KEY_PASSKEY_APPROVAL_NONE, &[]),
                escape_html_attribute(settings_url),
                text.html(KEY_PASSKEY_APPROVAL_ADD_LINK, &[]),
            ),
            Self::Held { until } => format!(
                r#"<div class="passkey-approval passkey-held"><p class="alert alert-error" role="alert">{}</p></div>"#,
                text.html(KEY_PASSKEY_APPROVAL_HELD, &[&escape_html_attribute(until)]),
            ),
            Self::Unavailable => format!(
                r#"<div class="passkey-approval passkey-unavailable"><p class="alert alert-error" role="alert">{}</p></div>"#,
                text.html(KEY_PASSKEY_APPROVAL_UNAVAILABLE, &[]),
            ),
        }
    }
}

/// Body of `POST /oauth2/passkey/approval/options`.
#[derive(Debug, Deserialize)]
pub(super) struct ApprovalOptionsRequest {
    /// The review digest of the screen the athlete is approving
    digest: String,
    /// The client whose screen it is
    client_id: String,
}

/// A JSON refusal of the options POST.
fn options_refusal(status: StatusCode, error: &str, description: &str) -> Response {
    no_store(
        (
            status,
            Json(json!({ "error": error, "error_description": description })),
        )
            .into_response(),
    )
}

impl OAuth2Routes {
    /// `choice`, with the passkey confirmation its approval needs, for
    /// `user_id` approving `checked`, a hold's end read in `zone`; unchanged for a request that
    /// needs none (neither a step-up nor an agent-write grant).
    ///
    /// # Errors
    /// `server_error` when the athlete's passkeys cannot be read.
    pub(super) async fn with_passkey_gate(
        context: &OAuth2Context,
        choice: GrantChoice,
        checked: &CheckedAuthorization,
        user_id: Uuid,
        zone: &Zone,
    ) -> Result<GrantChoice, OAuth2Error> {
        if !asks_passkey_approval(checked) {
            return Ok(choice);
        }
        let Some(approvals) = context.passkeys.as_ref() else {
            return Ok(choice.with_passkey_gate(PasskeyGate::Unavailable));
        };
        let Some(digest) = choice.approval_digest().map(str::to_owned) else {
            // Every screen a step-up or agent-write is shown on carries a
            // digest; one that does not cannot be confirmed.
            error!(user_id = %user_id, "A passkey-confirmed screen carries no review digest");
            return Err(OAuth2Error::server_error(CONSENT_UNAVAILABLE));
        };
        let now = Timestamp::now();
        let gate = match approvals.service.approval_ready(user_id, now).await {
            Ok(()) => PasskeyGate::Ready { digest },
            Err(PasskeyError::NoPasskey) => PasskeyGate::NoPasskey {
                settings_url: approvals.settings_url.clone(),
            },
            Err(PasskeyError::OnlyHeldPasskeys { approves_after }) => PasskeyGate::Held {
                until: local_time(approves_after, zone),
            },
            Err(e) => {
                error!(user_id = %user_id, error = %e, "The athlete's passkeys could not be read for the consent screen");
                return Err(OAuth2Error::server_error(CONSENT_UNAVAILABLE));
            }
        };
        Ok(choice.with_passkey_gate(gate))
    }

    /// Confirm the passkey proof `form` carries for `user_id`, bound to the
    /// screen's review `digest` as the submission recomputed it and to
    /// `client_id`, the checked request's client. Answers the
    /// instant the proof verified, which the approval records as its
    /// `auth_time`.
    ///
    /// # Errors
    /// `access_denied` (`passkey_required: …`) when passkeys are off, the
    /// form carries no proof, the athlete holds no passkey past its hold,
    /// or the proof does not verify for this screen; `server_error` when
    /// the passkeys cannot be read or written.
    pub(super) async fn confirm_passkey(
        context: &OAuth2Context,
        form: &HashMap<String, String>,
        user_id: Uuid,
        client_id: &str,
        digest: &str,
    ) -> Result<Timestamp, OAuth2Error> {
        let Some(approvals) = context.passkeys.as_ref() else {
            warn!(user_id = %user_id, "Approval refused: passkeys are off on this server");
            return Err(OAuth2Error::access_denied(PASSKEYS_UNAVAILABLE));
        };
        let now = Timestamp::now();
        let field = |name: &str| form.get(name).map(String::as_str).filter(|v| !v.is_empty());
        let (Some(ceremony_id), Some(response)) =
            (field(FIELD_PASSKEY_CEREMONY), field(FIELD_PASSKEY_RESPONSE))
        else {
            return Err(missing_proof_refusal(approvals, user_id, now).await);
        };
        confirm_passkey_proof(
            approvals,
            &approval_binding(digest, client_id),
            ceremony_id,
            response,
            user_id,
        )
        .await
        .map_err(|e| proof_refusal(&e))
    }

    /// `POST /oauth2/passkey/approval/options`: start the assertion that
    /// confirms the consent screen the signed-in athlete is approving,
    /// bound to its review digest. The screen's synchronizer token rides in
    /// `X-CSRF-Token`.
    pub(super) async fn handle_passkey_approval_options(
        State(context): State<OAuth2Context>,
        ConnectInfo(addr): ConnectInfo<SocketAddr>,
        headers: HeaderMap,
        Json(request): Json<ApprovalOptionsRequest>,
    ) -> Response {
        let browser = ConsentText::for_browser(&context.strings, &headers);
        let render = |error: &OAuth2Error| Self::render_oauth_error_response(error, &browser);
        if let Some(refused) = page_refusal(&context.rate_limiter, addr, &headers, render).await {
            return no_store(refused);
        }
        let Some(approvals) = context.passkeys.as_ref() else {
            return options_refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "passkeys_unavailable",
                PASSKEYS_UNAVAILABLE,
            );
        };
        let Ok((session, _)) = Self::extract_authenticated_user(&headers, &context).await else {
            return options_refusal(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                ACCOUNT_UNAVAILABLE,
            );
        };
        let Some(user_id) = session else {
            return options_refusal(
                StatusCode::UNAUTHORIZED,
                "login_required",
                "sign in to approve this",
            );
        };
        let csrf_token = headers
            .get(CSRF_HEADER)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if context
            .csrf_manager
            .validate_token(csrf_token, user_id)
            .is_err()
        {
            warn!(user_id = %user_id, "Passkey approval options refused: not the consent screen's token");
            return options_refusal(StatusCode::FORBIDDEN, "access_denied", CONSENT_EXPIRED);
        }
        let digest = request.digest.trim();
        let client_id = request.client_id.trim();
        if digest.is_empty()
            || digest.len() > MAX_DIGEST_CHARS
            || !digest.chars().all(|c| c.is_ascii_alphanumeric())
            || client_id.is_empty()
            || client_id.len() > MAX_CLIENT_ID_CHARS
            || !client_id.chars().all(|c| c.is_ascii_graphic())
        {
            return options_refusal(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "the screen's review digest is malformed",
            );
        }
        match approvals
            .service
            .start_approval(
                user_id,
                &approval_binding(digest, client_id),
                Timestamp::now(),
            )
            .await
        {
            Ok(challenge) => no_store(Json(challenge).into_response()),
            Err(PasskeyError::Store(e)) => {
                error!(user_id = %user_id, error = %e, "A passkey approval could not start");
                options_refusal(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    CONSENT_NOT_RECORDED,
                )
            }
            Err(e) => {
                let refusal = not_ready_refusal(&e, approvals);
                options_refusal(
                    StatusCode::FORBIDDEN,
                    "access_denied",
                    refusal
                        .error_description
                        .as_deref()
                        .unwrap_or(PASSKEY_PROOF_MISSING),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_contremaitre::MessagingStringsRegistry;

    #[test]
    fn an_approval_binding_never_spells_another_ceremony_kind() {
        assert_eq!(
            approval_binding("abc", "client-1"),
            "approve:abc:client-1",
            "bug: an approval binding is not its kind, digest and client"
        );
        assert!(
            !approval_binding("remove:x", "c").starts_with("remove:"),
            "bug: an approval binding spelled a removal's"
        );
        assert_ne!(
            approval_binding("abc", "client-1"),
            approval_binding("abc", "client-2"),
            "bug: two clients' screens with one digest share a binding"
        );
        assert_eq!(
            app_approval_binding("abc", "ask-1"),
            "approve-app:abc:ask-1",
            "bug: an in-app binding is not its kind, digest and ask"
        );
        for (digest, other) in [("abc", "client-1"), ("abc", "ask-1"), ("approve:abc", "x")] {
            assert_ne!(
                app_approval_binding(digest, other),
                approval_binding(digest, other),
                "bug: an in-app binding equals a hosted one"
            );
            assert!(
                !app_approval_binding(digest, other).starts_with(BINDING_PREFIX)
                    && !app_approval_binding(digest, other).starts_with("remove:"),
                "bug: an in-app binding spelled another ceremony kind"
            );
        }
        assert!(
            !approval_binding("-app:abc", "ask-1").starts_with(APP_BINDING_PREFIX),
            "bug: a hosted binding spelled an in-app one"
        );
        assert_ne!(
            app_approval_binding("abc", "ask-1"),
            app_approval_binding("abc", "ask-2"),
            "bug: two asks with one digest share a binding"
        );
    }

    #[test]
    fn the_script_confirms_allow_with_the_screens_fields_and_token() {
        // A parity check between two artefacts nothing in a Rust build joins:
        // the names this module and the routes define (the form fields, the
        // options path, the token header) and the browser script that posts
        // them. Running the script itself takes a browser.
        let script = include_str!("../../assets/passkey.js");
        assert!(
            script
                .to_ascii_lowercase()
                .contains(&format!("'{CSRF_HEADER}'")),
            "bug: passkey.js sends the token in another header than {CSRF_HEADER}"
        );
        for needle in [
            "/oauth2/passkey/approval/options",
            FIELD_PASSKEY_CEREMONY,
            FIELD_PASSKEY_RESPONSE,
            "navigator.credentials.get",
            "'X-CSRF-Token'",
            "csrf_token",
            "data.binding",
            "submitter.value !== 'approve'",
        ] {
            assert!(script.contains(needle), "bug: passkey.js lacks {needle}");
        }
    }

    #[test]
    fn only_a_ready_gate_offers_allow_and_carries_the_digest() {
        let strings = MessagingStringsRegistry::new();
        let text = ConsentText::new(&strings, "en");
        let ready = PasskeyGate::Ready {
            digest: "d1g\"est".to_owned(),
        };
        assert!(ready.offers_approve(), "bug: a ready gate offers no Allow");
        let html = ready.render(&text);
        assert!(
            html.contains(r#"data-binding="d1g&quot;est""#),
            "bug: the digest is not carried escaped: {html}"
        );
        assert!(
            html.contains(FIELD_PASSKEY_CEREMONY) && html.contains(FIELD_PASSKEY_RESPONSE),
            "bug: a ready gate lacks the fields the script fills: {html}"
        );
        assert!(
            html.contains("/oauth2/assets/passkey.js"),
            "bug: a ready gate loads no script: {html}"
        );
        for gate in [
            PasskeyGate::NoPasskey {
                settings_url: "https://app.example/#settings/account\"><x>".to_owned(),
            },
            PasskeyGate::Held {
                until: "2026-12-09 10:00 EST".to_owned(),
            },
            PasskeyGate::Unavailable,
        ] {
            assert!(
                !gate.offers_approve(),
                "bug: a gate that cannot confirm offers Allow: {gate:?}"
            );
            let html = gate.render(&text);
            assert!(
                !html.contains("passkey.js"),
                "bug: a gate that cannot confirm loads the script: {html}"
            );
            assert!(
                !html.contains("\"><x>"),
                "bug: the settings link is not escaped: {html}"
            );
        }
    }
}
