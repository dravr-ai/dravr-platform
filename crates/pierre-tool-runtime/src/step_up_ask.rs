// ABOUTME: How a curable step-up refusal tells the app the athlete can approve: re-authorize, or in the Dravr app
// ABOUTME: Records the in-app ask where that path can finish, and words the link the same at /mcp's 403 and in band (carnet#1833)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The two ways an athlete approves what a refused call asks (carnet#1833).
//!
//! A one-off T2 read or an agent write the athlete could allow is refused
//! with what to ask for. The app can always re-authorize through Dravr's
//! hosted consent screen ([`Approval::Reauthorize`]). Where the in-app path
//! can finish, the refusal also leaves an ask the athlete approves in the
//! Dravr app with a passkey ([`Approval::InApp`]), and the refusal links the
//! Account pane it is waiting on.
//!
//! [`record_in_app`] is the one place that decides between them, for the
//! auth hook and the dispatch chokepoint alike; each caller first applies
//! the gates only it can read (a client id and a parent claim, the
//! catalogue's wording of the screen, no admin's support session).

use dravr_tronc::dates::Timestamp;
use pierre_auth::oauth2_server::pending_step_up::{record_ask, PendingAsk};
use pierre_config::environment::ServerConfig;
use pierre_core::models::STEP_UP_MAX_AGE_SECS;
use pierre_database::RepositoryRegistry;
use pierre_services::passkey_enrolment::{account_settings_url, app_url};
use serde_json::{json, Value};

/// The `step_up.approval` value of a refusal the app cures by connecting
/// again.
const APPROVAL_REAUTHORIZE: &str = "reauthorize";

/// The `step_up.approval` value of a refusal the athlete can approve in the
/// Dravr app.
const APPROVAL_DRAVR_APP: &str = "dravr_app";

/// How the athlete can approve what a refused call asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    /// The app connects again asking for it, and the athlete approves it on
    /// Dravr's hosted consent screen.
    Reauthorize,
    /// An ask is waiting for the athlete in the Dravr app, at `url`; the
    /// app can still connect again instead.
    InApp {
        /// The web app's Account pane, whose Connected apps section lists
        /// the ask
        url: String,
    },
}

impl Approval {
    /// The `step_up.approval` value this approval states.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Reauthorize => APPROVAL_REAUTHORIZE,
            Self::InApp { .. } => APPROVAL_DRAVR_APP,
        }
    }

    /// `step_up`, a refusal's `step_up` block, completed with how the
    /// athlete approves it: re-authorizing within a fresh sign-in's
    /// `max_age`, or in the Dravr app at its `approval_url`, where a passkey
    /// approves it and no sign-in age applies.
    pub(crate) fn complete(&self, step_up: &mut Value) {
        match self {
            Self::Reauthorize => step_up["max_age"] = json!(STEP_UP_MAX_AGE_SECS),
            Self::InApp { url } => step_up["approval_url"] = json!(url),
        }
    }

    /// The in-app link, when an ask is waiting there.
    #[must_use]
    pub fn into_url(self) -> Option<String> {
        match self {
            Self::Reauthorize => None,
            Self::InApp { url } => Some(url),
        }
    }
}

/// The sentence a refusal with an ask waiting at `url` ends with: approve
/// it in the Dravr app, or connect again asking for `ask_for`.
#[must_use]
pub fn approve_in_app(url: &str, ask_for: &str) -> String {
    format!(
        "The athlete can approve it in the Dravr app (Settings → Account → Connected apps: \
         {url}), or connect again asking for {ask_for}."
    )
}

/// Whether this server can finish an in-app approval: it confirms one with
/// a passkey, so a server with passkeys off records no ask.
#[must_use]
fn in_app_offered(config: &ServerConfig) -> bool {
    config.oauth2_server.passkeys.is_some()
}

/// Record `ask`, refused at `now`, where an in-app approval can finish, and
/// say how the athlete approves it: [`Approval::InApp`] when the ask is
/// stored, else [`Approval::Reauthorize`], the refusal it had before.
///
/// The caller has already checked the gates only it can read: the client
/// and the token's own parent grant are named in `ask`, the catalogue words
/// the screen, and no admin's support session is bound.
pub async fn record_in_app(
    repos: &RepositoryRegistry,
    config: &ServerConfig,
    ask: &PendingAsk<'_>,
    now: Timestamp,
) -> Approval {
    if !in_app_offered(config) {
        return Approval::Reauthorize;
    }
    match record_ask(repos.pending_step_ups.as_ref(), ask, now).await {
        Some(_) => Approval::InApp {
            url: account_settings_url(&app_url(config)),
        },
        None => Approval::Reauthorize,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_states_its_way_and_its_link() {
        assert_eq!(
            Approval::Reauthorize.as_str(),
            "reauthorize",
            "bug: the wire value of a re-authorization changed"
        );
        assert_eq!(
            Approval::Reauthorize.into_url(),
            None,
            "bug: a re-authorization linked an ask that does not exist"
        );
        let in_app = Approval::InApp {
            url: "https://app.dravr.test/#settings/account".to_owned(),
        };
        assert_eq!(
            in_app.as_str(),
            "dravr_app",
            "bug: the wire value of an in-app approval is not the issue's"
        );
        assert_eq!(
            in_app.into_url().as_deref(),
            Some("https://app.dravr.test/#settings/account"),
            "bug: an in-app approval lost its link"
        );
    }

    #[test]
    fn the_in_app_sentence_names_the_pane_and_the_way_back() {
        let sentence = approve_in_app(
            "https://app.dravr.test/#settings/account",
            "a one_off_question",
        );
        assert!(
            sentence.contains("Connected apps: https://app.dravr.test/#settings/account"),
            "bug: {sentence}"
        );
        assert!(
            sentence.ends_with("connect again asking for a one_off_question."),
            "bug: {sentence}"
        );
    }

    #[test]
    fn a_server_with_passkeys_off_offers_no_in_app_approval() {
        assert!(
            !in_app_offered(&ServerConfig::default()),
            "bug: an approval no passkey can confirm was offered"
        );
    }
}
