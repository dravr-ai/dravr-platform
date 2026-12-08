// ABOUTME: Terms and privacy acceptance with the 16+ confirmation: what an account accepted, where, and what it still owes
// ABOUTME: The stored spellings of each receipt's source and surface, and the legal status every session payload carries (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Acceptance of the Terms of Service and the Privacy Policy (carnet#1081).
//!
//! An account accepts both documents and confirms it is 16 or older in one
//! act. The standing answer names the versions accepted; an account whose
//! answer names other versions than [`TERMS_ACCEPTANCE_VERSION`] and
//! [`PRIVACY_ACCEPTANCE_VERSION`], or that has none, owes an acceptance.

use dravr_tronc::dates::Timestamp;
use serde::{Deserialize, Serialize};

use crate::constants::legal::{
    MIN_AGE, PRIVACY_ACCEPTANCE_VERSION, PRIVACY_URL, TERMS_ACCEPTANCE_VERSION, TERMS_URL,
};

/// `details.action` on a refusal that an acceptance answers: a stale version
/// on a form, or an unconfirmed age. A client matches it to show the accept
/// screen again with the current versions.
pub const LEGAL_ACCEPTANCE_ACTION: &str = "accept_legal_terms";

/// Where an acceptance was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegalAcceptanceSource {
    /// The web sign-up form's box.
    Signup,
    /// The box on the form that accepts an invitation.
    Invitation,
    /// The sign-up form of the messaging link page.
    LinkPage,
    /// The accept screen an app shows an account that owes an acceptance.
    Gate,
    /// The hosted page of the OAuth sign-in, before the code is issued.
    HostedGate,
    /// An account the server seeded, which no person signed up for.
    Seed,
}

impl LegalAcceptanceSource {
    /// The stored spelling. Persisted: receipts carry it, and the table's
    /// CHECK names every one.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Signup => "signup",
            Self::Invitation => "invitation",
            Self::LinkPage => "link_page",
            Self::Gate => "gate",
            Self::HostedGate => "hosted_gate",
            Self::Seed => "seed",
        }
    }
}

/// Which client an acceptance was given in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegalAcceptanceSurface {
    /// The web app.
    Web,
    /// The iPhone app, or its hosted sign-in page.
    Ios,
    /// A messaging app's link page.
    Messaging,
    /// An MCP or A2A client's hosted sign-in page.
    McpClient,
    /// No person: the server, for a seeded account.
    Server,
}

impl LegalAcceptanceSurface {
    /// The stored spelling. Persisted on every receipt, and named by the
    /// table's CHECK.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Ios => "ios",
            Self::Messaging => "messaging",
            Self::McpClient => "mcp_client",
            Self::Server => "server",
        }
    }
}

/// What a form or an accept screen sends: the versions it showed and the age
/// confirmation.
///
/// The versions must be the current ones, so a form loaded before a version
/// moved cannot record an acceptance of the old text.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LegalAcceptanceInput {
    /// The Terms of Service version the form showed.
    pub terms_version: String,
    /// The Privacy Policy version the form showed.
    pub privacy_version: String,
    /// The person confirmed they are 16 or older.
    pub age_16_plus: bool,
    /// The language the words were shown in, as a language tag; kept only
    /// when it names a language Dravr speaks.
    #[serde(default)]
    pub locale: Option<String>,
}

impl LegalAcceptanceInput {
    /// The input that accepts the current versions with the age confirmed:
    /// what a server-rendered page sends after its required box was ticked.
    #[must_use]
    pub fn current(locale: Option<String>) -> Self {
        Self {
            terms_version: TERMS_ACCEPTANCE_VERSION.to_owned(),
            privacy_version: PRIVACY_ACCEPTANCE_VERSION.to_owned(),
            age_16_plus: true,
            locale,
        }
    }

    /// Whether both versions are the current ones.
    #[must_use]
    pub fn names_current_versions(&self) -> bool {
        self.terms_version == TERMS_ACCEPTANCE_VERSION
            && self.privacy_version == PRIVACY_ACCEPTANCE_VERSION
    }
}

/// An account's standing acceptance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegalAcceptance {
    /// The Terms of Service version accepted.
    pub terms_version: String,
    /// The Privacy Policy version accepted.
    pub privacy_version: String,
    /// When it was accepted.
    pub accepted_at: Timestamp,
}

impl LegalAcceptance {
    /// Whether it accepts the current versions of both documents.
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.terms_version == TERMS_ACCEPTANCE_VERSION
            && self.privacy_version == PRIVACY_ACCEPTANCE_VERSION
    }
}

/// What every account must have accepted, as the clients render it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LegalRequirement {
    /// [`TERMS_ACCEPTANCE_VERSION`]
    pub terms_version: &'static str,
    /// [`PRIVACY_ACCEPTANCE_VERSION`]
    pub privacy_version: &'static str,
    /// [`MIN_AGE`]
    pub min_age: u8,
    /// [`TERMS_URL`]
    pub terms_url: &'static str,
    /// [`PRIVACY_URL`]
    pub privacy_url: &'static str,
}

impl LegalRequirement {
    /// The requirement in force.
    pub const CURRENT: Self = Self {
        terms_version: TERMS_ACCEPTANCE_VERSION,
        privacy_version: PRIVACY_ACCEPTANCE_VERSION,
        min_age: MIN_AGE,
        terms_url: TERMS_URL,
        privacy_url: PRIVACY_URL,
    };
}

/// The versions an account accepted, as the clients read them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LegalAcceptedVersions {
    /// The Terms of Service version accepted.
    pub terms_version: String,
    /// The Privacy Policy version accepted.
    pub privacy_version: String,
    /// When, RFC 3339.
    pub accepted_at: String,
}

/// An account's legal status, carried by the session and sign-in responses
/// so a client knows, without a second call, whether to show the accept
/// screen and with which versions and links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LegalStatus {
    /// What must be accepted.
    pub required: LegalRequirement,
    /// What the account accepted last; `None` when it never accepted.
    pub accepted: Option<LegalAcceptedVersions>,
    /// Whether the account owes an acceptance: none recorded, or one of
    /// other versions.
    pub outstanding: bool,
}

impl LegalStatus {
    /// The status of an account whose standing acceptance is `accepted`.
    #[must_use]
    pub fn of(accepted: Option<&LegalAcceptance>) -> Self {
        Self {
            required: LegalRequirement::CURRENT,
            accepted: accepted.map(|acceptance| LegalAcceptedVersions {
                terms_version: acceptance.terms_version.clone(),
                privacy_version: acceptance.privacy_version.clone(),
                accepted_at: acceptance.accepted_at.to_rfc3339(),
            }),
            outstanding: !accepted.is_some_and(LegalAcceptance::is_current),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepted(terms: &str, privacy: &str) -> LegalAcceptance {
        LegalAcceptance {
            terms_version: terms.to_owned(),
            privacy_version: privacy.to_owned(),
            accepted_at: Timestamp::now(),
        }
    }

    #[test]
    fn an_account_that_never_accepted_owes_it() {
        let status = LegalStatus::of(None);
        assert!(status.outstanding, "bug: no acceptance must be outstanding");
        assert!(status.accepted.is_none(), "bug: nothing was accepted");
    }

    #[test]
    fn the_current_versions_settle_it() {
        let current = accepted(TERMS_ACCEPTANCE_VERSION, PRIVACY_ACCEPTANCE_VERSION);
        let status = LegalStatus::of(Some(&current));
        assert!(
            !status.outstanding,
            "bug: the current versions were accepted"
        );
        assert_eq!(
            status.accepted.map(|a| a.terms_version).as_deref(),
            Some(TERMS_ACCEPTANCE_VERSION),
            "bug: the status names what was accepted"
        );
    }

    #[test]
    fn either_stale_version_reasks() {
        for stale in [
            accepted("2000-01-01", PRIVACY_ACCEPTANCE_VERSION),
            accepted(TERMS_ACCEPTANCE_VERSION, "2000-01-01"),
        ] {
            assert!(
                LegalStatus::of(Some(&stale)).outstanding,
                "bug: a stale version must be asked again: {stale:?}"
            );
        }
    }

    #[test]
    fn the_current_input_names_the_current_versions() {
        let input = LegalAcceptanceInput::current(None);
        assert!(
            input.names_current_versions(),
            "bug: current() must be current"
        );
        assert!(input.age_16_plus, "bug: current() confirms the age");
        let stale = LegalAcceptanceInput {
            terms_version: "2000-01-01".to_owned(),
            ..input
        };
        assert!(
            !stale.names_current_versions(),
            "bug: a stale terms version passed"
        );
    }
}
