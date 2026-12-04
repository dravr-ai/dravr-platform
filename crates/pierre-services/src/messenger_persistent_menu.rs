// ABOUTME: Publishes the slash-command catalogue as Messenger's persistent menu at startup
// ABOUTME: Messenger's hamburger menu is the one always-on menu surface a bot can actually set

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Messenger persistent menu.
//!
//! Of the channels Dravr speaks, Messenger is the only one offering a bot a
//! genuine *always-on* menu it can set itself: a hamburger beside the
//! composer, populated through the Messenger Profile API and shown until the
//! page changes it. Telegram's equivalent is read-only to us (its menu button
//! is a private-chat surface with no API to aim at a group, and in a direct
//! message it already opens the command list), Slack's is the workspace's
//! slash-command registry, and `WhatsApp`'s is a `/` list shown only while
//! the user types a command.
//!
//! The menu is built from the same `commands/*.md` catalogue the `/` menu and
//! `/help` are built from, so there is one vocabulary and no second list to
//! keep in step.
//!
//! No personal marker is applied here. The Messenger Platform addresses a
//! `recipient.id` that is a page-scoped id for one person and has no group
//! thread at all, so every command in this menu is inherently the reader's
//! own — the same reason `/help` leaves a direct message unmarked.
//!
//! Best-effort, like the Telegram publisher: a Meta outage at boot must not
//! fail startup. The page access token rides in the query string, so the URL
//! never reaches a log line; of a refusal's body only Meta's `error.message`
//! does, with the token masked out of it.

use pierre_core::http_client::api_client;
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{json, Value};
use tracing::{info, warn};

/// The Graph API's own host.
const GRAPH_API: &str = "https://graph.facebook.com";

/// The Messenger page a persistent menu is published to: its access token,
/// and the Graph API host the call goes to.
#[derive(Debug, Clone)]
pub struct MessengerPage {
    /// Scheme and host of the Graph API, with no trailing slash.
    graph_base: String,
    /// The page access token, which rides in the query string.
    token: SecretString,
}

impl MessengerPage {
    /// The page `token` names, on Meta's own Graph API.
    #[must_use]
    pub fn new(token: SecretString) -> Self {
        Self::at(GRAPH_API, token)
    }

    /// The page `token` names, on the Graph API served at `graph_base`: the
    /// stand-in a test listens on.
    #[must_use]
    pub fn at(graph_base: &str, token: SecretString) -> Self {
        Self {
            graph_base: graph_base.trim_end_matches('/').to_owned(),
            token,
        }
    }

    /// The URL the page's profile is written at. It carries the token in its
    /// query string, so it never reaches a log line.
    fn profile_url(&self) -> String {
        format!(
            "{}/{GRAPH_API_VERSION}/me/messenger_profile?access_token={}",
            self.graph_base,
            self.token.expose_secret()
        )
    }
}

/// Graph API version the payload shape below was verified against.
const GRAPH_API_VERSION: &str = "v25.0";
/// Meta's cap on top-level menu entries.
const MAX_MENU_ITEMS: usize = 20;
/// Meta's cap on a menu entry's title.
const MAX_TITLE_LEN: usize = 30;
/// Meta's cap on a postback payload.
const MAX_PAYLOAD_LEN: usize = 1000;
/// What a tap on the Get Started button sends. A linked athlete gets the
/// command list; someone not linked yet is answered with the sign-in prompt
/// any first message gets, and the command runs once they are linked.
const GET_STARTED_PAYLOAD: &str = "/help";

/// Build the `persistent_menu` body from `commands`.
///
/// Each entry is a `postback` whose payload is the command text, so tapping
/// the menu is exactly typing the command — the same contract the card
/// buttons and the `WhatsApp` list rows use, which is what lets one inbound
/// path serve all three.
///
/// Only the `postback` and `web_url` types appear in Meta's current
/// documentation; the `nested` submenu type does not, so this stays one flat
/// level rather than shipping a shape that cannot be checked against the
/// reference.
///
/// The array must carry an entry whose locale is `default` — Meta rejects a
/// menu without one. Command titles are the command text itself and are not
/// localized (the catalogue carries one description per command), so
/// `default` is the only locale published.
///
/// The body also sets the page's Get Started button. Meta refuses a
/// persistent menu on a page without one ("You must set a Get Started button
/// if you also wish to use persistent menu", error 100), and one write
/// carrying both cannot leave the page with a menu and no button. A tap on
/// it sends [`GET_STARTED_PAYLOAD`]; one that arrives through an `m.me` link
/// carries that link's referral, which dravr-canot reads before the payload.
#[must_use]
pub fn persistent_menu_payload(commands: &[(String, String)]) -> Value {
    let actions: Vec<Value> = commands
        .iter()
        .filter(|(name, _)| !name.trim().is_empty())
        .take(MAX_MENU_ITEMS)
        .map(|(name, _)| {
            let command = format!("/{name}");
            let title: String = command.chars().take(MAX_TITLE_LEN).collect();
            let payload: String = command.chars().take(MAX_PAYLOAD_LEN).collect();
            json!({ "type": "postback", "title": title, "payload": payload })
        })
        .collect();

    json!({
        "get_started": { "payload": GET_STARTED_PAYLOAD },
        "persistent_menu": [{
            "locale": "default",
            "composer_input_disabled": false,
            "call_to_actions": actions,
        }]
    })
}

/// Publish `commands` as `page`'s persistent menu.
///
/// The environment is not read here: the server binary builds `page` from the
/// configuration it read at startup, and a caller that holds no page cannot
/// publish (carnet#1600).
pub async fn publish_messenger_menu(page: &MessengerPage, commands: &[(String, String)]) {
    let token = page.token.expose_secret();

    let body = persistent_menu_payload(commands);
    let count = body
        .pointer("/persistent_menu/0/call_to_actions")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if count == 0 {
        warn!("No commands available for the Messenger persistent menu; not published");
        return;
    }
    // A silent cap reads as "published everything" when it did not.
    if commands.len() > MAX_MENU_ITEMS {
        warn!(
            published = count,
            available = commands.len(),
            "Messenger caps the persistent menu at 20 entries; the rest are reachable by typing"
        );
    }

    // The token sits in the query string and a reqwest error carries that URL,
    // so it is masked out here, before anything reaches a log line.
    let outcome = api_client()
        .post(page.profile_url())
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string().replace(token, "***"));
    let outcome = match outcome {
        Ok(res) => {
            let status = res.status();
            // Meta says why in `error.message`; the bare status hid the
            // missing Get Started button for every boot that hit it.
            let reason = if status.is_success() {
                None
            } else {
                res.json::<Value>()
                    .await
                    .ok()
                    .and_then(|body| meta_error_message(&body, token))
            };
            Ok((status, reason))
        }
        Err(error) => Err(error),
    };

    log_publish_result(&outcome, count);
}

/// The `error.message` of a Graph API error body: Meta's own sentence on why
/// it refused the write, with `token` masked out of it, as it is from a
/// transport error, since the sentence reaches a log line.
fn meta_error_message(body: &Value, token: &str) -> Option<String> {
    body.pointer("/error/message")
        .and_then(Value::as_str)
        .map(|message| message.replace(token, "***"))
}

/// Report the outcome of one `messenger_profile` write.
fn log_publish_result(outcome: &Result<(StatusCode, Option<String>), String>, count: usize) {
    match outcome {
        Ok((status, _)) if status.is_success() => {
            info!(entries = count, "Published the Messenger persistent menu");
        }
        Ok((status, reason)) => {
            warn!(
                %status,
                reason = reason.as_deref().unwrap_or("none given"),
                "Meta rejected the persistent menu; it keeps its previous contents"
            );
        }
        Err(error) => {
            warn!(
                %error,
                "messenger_profile request failed; the menu keeps its previous contents"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Result as IoResult, Write};
    use std::sync::{Arc, Mutex, PoisonError};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tracing::subscriber::set_default;

    use super::*;

    /// A page built on a stand-in sends there and nowhere else: a test that
    /// hands `at` its local listener relies on this to stay off Meta.
    ///
    /// The literals are wire values: the Graph API's host, its version
    /// segment and the Messenger profile path are Meta's, not this codebase's.
    #[test]
    fn a_page_built_at_a_base_calls_that_base_and_new_calls_meta() {
        let token = || SecretString::from("test-page-token".to_owned());
        assert_eq!(
            MessengerPage::at("http://127.0.0.1:4010/", token()).profile_url(),
            "http://127.0.0.1:4010/v25.0/me/messenger_profile?access_token=test-page-token",
            "bug: a page built at a base must call that base, or a test's stand-in is bypassed"
        );
        assert_eq!(
            MessengerPage::new(token()).profile_url(),
            "https://graph.facebook.com/v25.0/me/messenger_profile?access_token=test-page-token",
            "bug: a page built with `new` must call Meta's own Graph API"
        );
    }

    /// A refusal is logged with Meta's own reason, and the token never rides
    /// along with it. The body is the one Meta returned to a menu written to a
    /// page with no Get Started button.
    #[test]
    fn a_refusal_yields_metas_message_with_the_token_masked() {
        let body = json!({
            "error": {
                "message": "(#100) You must set a Get Started button if you also wish to use persistent menu. token=test-page-token",
                "type": "OAuthException",
                "code": 100,
                "error_subcode": 2_018_145
            }
        });
        assert_eq!(
            meta_error_message(&body, "test-page-token").as_deref(),
            Some(
                "(#100) You must set a Get Started button if you also wish to use persistent menu. token=***"
            ),
            "bug: a refusal must log Meta's reason with the page token masked out"
        );
        assert_eq!(
            meta_error_message(&json!({ "result": "success" }), "test-page-token"),
            None,
            "bug: a body with no `error.message` has no reason to report"
        );
    }

    /// A writer into one shared buffer, for the subscriber the refusal test
    /// installs on its own thread.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> IoResult<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> IoResult<()> {
            Ok(())
        }
    }

    /// A publish Meta refuses reads the refusal's body and logs its reason,
    /// token masked: the bare status alone hid the missing Get Started
    /// button through every boot that hit it.
    #[tokio::test]
    async fn a_refused_publish_logs_metas_reason_without_the_token() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind a stand-in for the Graph API: {e}"));
        let origin = format!(
            "http://{}",
            listener
                .local_addr()
                .unwrap_or_else(|e| panic!("stand-in address: {e}"))
        );
        let refusal = json!({ "error": { "message": "(#100) You must set a Get Started button if you also wish to use persistent menu.", "code": 100 } }).to_string();
        tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut request = vec![0_u8; 64 * 1024];
            if socket.read(&mut request).await.is_err() {
                return;
            }
            let response = format!(
                "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{refusal}",
                refusal.len()
            );
            // A failed write leaves the client with no answer, which the
            // assertions below then report.
            drop(socket.write_all(response.as_bytes()).await);
        });

        let captured = Captured::default();
        let sink = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || sink.clone())
            .with_ansi(false)
            .finish();
        let _guard = set_default(subscriber);

        let page = MessengerPage::at(&origin, SecretString::from("test-page-token".to_owned()));
        publish_messenger_menu(&page, &[("help".to_owned(), "Show commands".to_owned())]).await;

        let log =
            String::from_utf8_lossy(&captured.0.lock().unwrap_or_else(PoisonError::into_inner))
                .into_owned();
        assert!(
            log.contains("Meta rejected the persistent menu")
                && log.contains("You must set a Get Started button"),
            "bug: a refusal must be logged with Meta's own reason: {log}"
        );
        assert!(
            !log.contains("test-page-token"),
            "bug: the page token never reaches a log line: {log}"
        );
    }
}
