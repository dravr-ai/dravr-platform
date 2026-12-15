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
//!
//! Owing is not yet blocking: an acceptance of the versions the current ones
//! replaced stays in force until the requirement's `effective_at`, the notice
//! a bump gives ([`crate::constants::legal`]), and an account that existed
//! before the gate ([`AccountOrigin::Existing`]) is asked but never refused.
//! [`LegalStatus::blocking`] is what the gate refuses on.

use dravr_tronc::dates::{CivilDate, Timestamp};
use serde::{Deserialize, Serialize};

use crate::constants::legal::{
    LegalVersions, EXISTING_ACCOUNTS_CREATED_BEFORE, LEGAL_EFFECTIVE_AT, MIN_AGE,
    PREVIOUS_ACCEPTANCE_VERSIONS, PRIVACY_ACCEPTANCE_VERSION, PRIVACY_URL,
    TERMS_ACCEPTANCE_VERSION, TERMS_URL,
};

/// `details.action` on a refusal that an acceptance answers.
///
/// A stale version on a form, an unconfirmed age, or a credential refused
/// because its account has no acceptance in force. A client matches it to
/// show the accept screen again with the current versions.
pub const LEGAL_ACCEPTANCE_ACTION: &str = "accept_legal_terms";

/// The reason a third-party client is given when its account has no acceptance in force.
///
/// The `reason` `/oauth2/validate-and-refresh` answers. Frozen: the SDK
/// bridge matches it to tell the person to accept the Terms.
pub const TERMS_NOT_ACCEPTED_REASON: &str = "terms_not_accepted";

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
    /// The hosted accept page a messaging chat's card links an owing
    /// athlete to (carnet#1081).
    MessagingPage,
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
            Self::MessagingPage => "messaging_page",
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

/// What every account must have accepted, as the clients render it, and
/// from which day.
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
    /// [`LEGAL_EFFECTIVE_AT`]: the day, `YYYY-MM-DD` in UTC, from which these
    /// versions block. Frozen on the wire as `required.effective_at`.
    pub effective_at: &'static str,
    /// [`PREVIOUS_ACCEPTANCE_VERSIONS`]: the versions still in force until
    /// [`Self::effective_at`]. Server-side policy, never sent.
    #[serde(skip)]
    pub previous: Option<LegalVersions>,
}

impl LegalRequirement {
    /// The requirement in force.
    pub const CURRENT: Self = Self {
        terms_version: TERMS_ACCEPTANCE_VERSION,
        privacy_version: PRIVACY_ACCEPTANCE_VERSION,
        min_age: MIN_AGE,
        terms_url: TERMS_URL,
        privacy_url: PRIVACY_URL,
        effective_at: LEGAL_EFFECTIVE_AT,
        previous: PREVIOUS_ACCEPTANCE_VERSIONS,
    };

    /// Whether `acceptance` names the required versions, or later ones.
    ///
    /// A later version is one a newer build requires: a replica still on
    /// the older build during a rolling deploy, or the build a rollback
    /// returns to, must neither block nor re-ask an account that accepted
    /// it, or every acceptance given since the bump would be refused with no
    /// notice, and re-asking would record the older text over the newer.
    #[must_use]
    pub fn is_met_by(&self, acceptance: &LegalAcceptance) -> bool {
        covers(&acceptance.terms_version, self.terms_version)
            && covers(&acceptance.privacy_version, self.privacy_version)
    }

    /// Whether `acceptance` is in force on `today` (UTC): it names the
    /// required versions, or the previous ones while `today` is before
    /// [`Self::effective_at`].
    ///
    /// An `effective_at` that is no `YYYY-MM-DD` date honours no previous
    /// acceptance: the gate fails closed.
    #[must_use]
    pub fn in_force(&self, acceptance: &LegalAcceptance, today: CivilDate) -> bool {
        if self.is_met_by(acceptance) {
            return true;
        }
        let names_previous = self.previous.is_some_and(|previous| {
            acceptance.terms_version == previous.terms_version
                && acceptance.privacy_version == previous.privacy_version
        });
        names_previous
            && CivilDate::parse_from_str(self.effective_at, "%Y-%m-%d")
                .is_ok_and(|effective| today < effective)
    }
}

/// Whether an `accepted` legal version is the `required` one or a later one.
///
/// Versions are the `YYYY-MM-DD` dates of their pages, compared as dates;
/// a version that is no such date counts only when it is the required one.
fn covers(accepted: &str, required: &str) -> bool {
    if accepted == required {
        return true;
    }
    let date = |version: &str| CivilDate::parse_from_str(version, "%Y-%m-%d");
    matches!((date(accepted), date(required)), (Ok(accepted), Ok(required)) if accepted > required)
}

/// Whether an account existed before the legal gate, which decides whether
/// owing the acceptance can ever refuse it (`ChefFamille`, 2026-12-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountOrigin {
    /// Created before [`EXISTING_ACCOUNTS_CREATED_BEFORE`]: asked for the
    /// acceptance, never refused for it.
    Existing,
    /// Created since, or not known to exist: refused while it has no
    /// acceptance in force.
    New,
}

impl AccountOrigin {
    /// The origin of an account created at `created_at`.
    ///
    /// No creation date counts as existing: every path that creates an
    /// account writes one, so only a row older than that rule lacks it. A
    /// cutoff that is no RFC 3339 instant counts every account as new: the
    /// gate fails closed.
    #[must_use]
    pub fn of(created_at: Option<Timestamp>) -> Self {
        let Some(created_at) = created_at else {
            return Self::Existing;
        };
        match Timestamp::parse_from_rfc3339(EXISTING_ACCOUNTS_CREATED_BEFORE) {
            Ok(cutoff) if created_at < cutoff => Self::Existing,
            _ => Self::New,
        }
    }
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
#[serde(into = "LegalStatusWire")]
pub struct LegalStatus {
    /// What must be accepted.
    pub required: LegalRequirement,
    /// What the account accepted last; `None` when it never accepted.
    pub accepted: Option<LegalAcceptedVersions>,
    /// Whether the account owes an acceptance: none recorded, or one of
    /// other versions. The accept screen is shown while it is.
    pub outstanding: bool,
    /// Whether the account's credentials are refused for it: it owes an
    /// acceptance and has none in force, the notice period of a bump being
    /// over or the account never having accepted anything, and it is not an
    /// [`AccountOrigin::Existing`] one. Frozen on the wire as
    /// `legal.blocking`.
    pub blocking: bool,
    /// Whether the account is asked with no deadline: it owes an
    /// acceptance and is an [`AccountOrigin::Existing`] one, which is never
    /// refused for it (`ChefFamille`, 2026-12-14). Its `required.effective_at`
    /// is sent as null, since no day changes anything for it. Frozen on the
    /// wire as `legal.ask_only`.
    pub ask_only: bool,
    /// Whether the account existed before the gate. Server-side, never
    /// sent: an accept step that would otherwise hold a sign-in lets an
    /// [`AccountOrigin::Existing`] account through.
    pub origin: AccountOrigin,
}

/// [`LegalStatus`] as the clients read it.
#[derive(Serialize)]
struct LegalStatusWire {
    required: LegalRequirementWire,
    accepted: Option<LegalAcceptedVersions>,
    outstanding: bool,
    blocking: bool,
    ask_only: bool,
}

/// [`LegalRequirement`] inside a [`LegalStatus`]: its `effective_at` is null
/// when the status is ask-only.
#[derive(Serialize)]
struct LegalRequirementWire {
    terms_version: &'static str,
    privacy_version: &'static str,
    min_age: u8,
    terms_url: &'static str,
    privacy_url: &'static str,
    effective_at: Option<&'static str>,
}

impl From<LegalStatus> for LegalStatusWire {
    fn from(status: LegalStatus) -> Self {
        // Every field is named, so a field added to the requirement fails
        // to compile here rather than going missing from the status.
        let LegalRequirement {
            terms_version,
            privacy_version,
            min_age,
            terms_url,
            privacy_url,
            effective_at,
            previous: _,
        } = status.required;
        Self {
            required: LegalRequirementWire {
                terms_version,
                privacy_version,
                min_age,
                terms_url,
                privacy_url,
                effective_at: (!status.ask_only).then_some(effective_at),
            },
            accepted: status.accepted,
            outstanding: status.outstanding,
            blocking: status.blocking,
            ask_only: status.ask_only,
        }
    }
}

impl LegalStatus {
    /// The status at `now`, under `required`, of an account of `origin`
    /// whose standing acceptance is `accepted`.
    #[must_use]
    pub fn under(
        required: LegalRequirement,
        accepted: Option<&LegalAcceptance>,
        origin: AccountOrigin,
        now: Timestamp,
    ) -> Self {
        let outstanding = !accepted.is_some_and(|acceptance| required.is_met_by(acceptance));
        let in_force =
            accepted.is_some_and(|acceptance| required.in_force(acceptance, now.utc_date()));
        Self {
            required,
            accepted: accepted.map(|acceptance| LegalAcceptedVersions {
                terms_version: acceptance.terms_version.clone(),
                privacy_version: acceptance.privacy_version.clone(),
                accepted_at: acceptance.accepted_at.to_rfc3339(),
            }),
            outstanding,
            blocking: outstanding && !in_force && origin == AccountOrigin::New,
            ask_only: outstanding && origin == AccountOrigin::Existing,
            origin,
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

    /// A bumped requirement whose previous versions are the current
    /// constants, blocking from `effective_at`.
    const fn bumped(effective_at: &'static str) -> LegalRequirement {
        LegalRequirement {
            terms_version: "2099-01-01",
            privacy_version: "2099-01-02",
            effective_at,
            previous: Some(LegalVersions {
                terms_version: TERMS_ACCEPTANCE_VERSION,
                privacy_version: PRIVACY_ACCEPTANCE_VERSION,
            }),
            ..LegalRequirement::CURRENT
        }
    }

    fn at(day: &str) -> Timestamp {
        Timestamp::parse_from_rfc3339(&format!("{day}T12:00:00Z")).expect("a test instant")
    }

    #[test]
    fn a_new_account_that_never_accepted_owes_it() {
        let status = LegalStatus::under(
            LegalRequirement::CURRENT,
            None,
            AccountOrigin::New,
            Timestamp::now(),
        );
        assert!(status.outstanding, "bug: no acceptance must be outstanding");
        assert!(status.accepted.is_none(), "bug: nothing was accepted");
        assert!(status.blocking, "bug: no acceptance is in force");
    }

    #[test]
    fn a_new_account_that_never_accepted_blocks_even_inside_a_notice_window() {
        let status = LegalStatus::under(
            bumped("2099-02-01"),
            None,
            AccountOrigin::New,
            at("2099-01-15"),
        );
        assert!(status.outstanding, "bug: nothing was accepted");
        assert!(
            status.blocking,
            "bug: the notice honours an earlier acceptance, not none"
        );
    }

    #[test]
    fn the_previous_versions_stay_in_force_until_effective_at() {
        let previous = accepted(TERMS_ACCEPTANCE_VERSION, PRIVACY_ACCEPTANCE_VERSION);
        let required = bumped("2099-02-01");
        let before = LegalStatus::under(
            required,
            Some(&previous),
            AccountOrigin::New,
            at("2099-01-31"),
        );
        assert!(before.outstanding, "bug: the new versions are owed");
        assert!(
            !before.blocking,
            "bug: the previous versions are in force before effective_at"
        );
        for day in ["2099-02-01", "2099-03-01"] {
            let after = LegalStatus::under(required, Some(&previous), AccountOrigin::New, at(day));
            assert!(
                after.blocking,
                "bug: the previous versions lapse on effective_at: {day}"
            );
        }
    }

    #[test]
    fn versions_older_than_the_previous_pair_block_inside_the_window() {
        let older = accepted("2000-01-01", "2000-01-01");
        let status = LegalStatus::under(
            bumped("2099-02-01"),
            Some(&older),
            AccountOrigin::New,
            at("2099-01-15"),
        );
        assert!(
            status.blocking,
            "bug: only the previous pair is honoured during the notice"
        );
    }

    #[test]
    fn the_required_versions_never_block() {
        let current = accepted("2099-01-01", "2099-01-02");
        let status = LegalStatus::under(
            bumped("2000-01-01"),
            Some(&current),
            AccountOrigin::New,
            at("2099-06-01"),
        );
        assert!(
            !status.outstanding,
            "bug: the required versions were accepted"
        );
        assert!(!status.blocking, "bug: the required versions block nothing");
    }

    #[test]
    fn an_unparseable_effective_at_honours_no_previous_acceptance() {
        let previous = accepted(TERMS_ACCEPTANCE_VERSION, PRIVACY_ACCEPTANCE_VERSION);
        let status = LegalStatus::under(
            bumped("soon"),
            Some(&previous),
            AccountOrigin::New,
            at("2000-01-01"),
        );
        assert!(
            status.blocking,
            "bug: a broken effective_at must fail closed"
        );
    }

    #[test]
    fn versions_newer_than_the_required_ones_are_in_force() {
        // A rollback, or an older replica mid-deploy, requires versions an
        // account has already moved past.
        let newer = accepted("2099-01-01", "2099-01-02");
        let status = LegalStatus::under(
            LegalRequirement::CURRENT,
            Some(&newer),
            AccountOrigin::New,
            Timestamp::now(),
        );
        assert!(
            !status.blocking,
            "bug: an acceptance of newer versions must stay in force after a rollback"
        );
        assert!(
            !status.outstanding,
            "bug: re-asking would record the older text over the newer one"
        );
    }

    #[test]
    fn a_newer_version_counts_only_with_its_pair_at_least_required() {
        for (terms, privacy) in [("2099-01-01", "2000-01-01"), ("2000-01-01", "2099-01-02")] {
            let mixed = accepted(terms, privacy);
            let status = LegalStatus::under(
                LegalRequirement::CURRENT,
                Some(&mixed),
                AccountOrigin::New,
                Timestamp::now(),
            );
            assert!(
                status.blocking && status.outstanding,
                "bug: each document is compared on its own; an older one still blocks: {terms} / {privacy}"
            );
        }
    }

    #[test]
    fn a_version_that_is_no_date_is_never_newer() {
        for (terms, privacy) in [
            ("zzzz", PRIVACY_ACCEPTANCE_VERSION),
            (TERMS_ACCEPTANCE_VERSION, "9999-99-99"),
        ] {
            let malformed = accepted(terms, privacy);
            let status = LegalStatus::under(
                LegalRequirement::CURRENT,
                Some(&malformed),
                AccountOrigin::New,
                Timestamp::now(),
            );
            assert!(
                status.blocking,
                "bug: a version that is no date must not read as newer: {terms} / {privacy}"
            );
        }
    }

    #[test]
    fn the_current_effective_at_is_a_date() {
        assert!(
            CivilDate::parse_from_str(LegalRequirement::CURRENT.effective_at, "%Y-%m-%d").is_ok(),
            "bug: LEGAL_EFFECTIVE_AT must be YYYY-MM-DD"
        );
    }

    #[test]
    fn the_wire_names_effective_at_and_blocking_but_not_the_previous_pair() {
        let status = serde_json::to_value(LegalStatus::under(
            bumped("2099-02-01"),
            None,
            AccountOrigin::New,
            at("2099-01-15"),
        ))
        .expect("serializes");
        assert_eq!(
            status["required"]["effective_at"], "2099-02-01",
            "bug: the wire names the day the versions block: {status}"
        );
        assert_eq!(
            status["blocking"], true,
            "bug: the wire names whether the account is refused: {status}"
        );
        assert!(
            status["required"].get("previous").is_none(),
            "bug: the previous pair is server-side policy: {status}"
        );
    }

    #[test]
    fn the_current_versions_settle_it() {
        let current = accepted(TERMS_ACCEPTANCE_VERSION, PRIVACY_ACCEPTANCE_VERSION);
        let status = LegalStatus::under(
            LegalRequirement::CURRENT,
            Some(&current),
            AccountOrigin::New,
            Timestamp::now(),
        );
        assert!(
            !status.outstanding,
            "bug: the current versions were accepted"
        );
        assert!(!status.blocking, "bug: the current versions block nothing");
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
            let status = LegalStatus::under(
                LegalRequirement::CURRENT,
                Some(&stale),
                AccountOrigin::New,
                Timestamp::now(),
            );
            assert!(
                status.outstanding,
                "bug: a stale version must be asked again: {stale:?}"
            );
            assert!(
                status.blocking,
                "bug: with no previous pair a stale version is in force nowhere: {stale:?}"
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

    fn created(instant: &str) -> AccountOrigin {
        AccountOrigin::of(Some(
            Timestamp::parse_from_rfc3339(instant).expect("a test instant"),
        ))
    }

    #[test]
    fn the_existing_account_cutoff_is_an_instant() {
        assert!(
            Timestamp::parse_from_rfc3339(EXISTING_ACCOUNTS_CREATED_BEFORE).is_ok(),
            "bug: an unparseable cutoff counts every account as new"
        );
    }

    #[test]
    fn an_account_is_existing_only_when_created_before_the_cutoff() {
        for (instant, origin) in [
            ("2026-11-01T12:00:00Z", AccountOrigin::Existing),
            ("2026-12-08T23:59:59Z", AccountOrigin::Existing),
            ("2026-12-09T00:00:00Z", AccountOrigin::New),
            ("2027-01-01T00:00:00Z", AccountOrigin::New),
        ] {
            assert_eq!(
                created(instant),
                origin,
                "bug: an account created at {instant} is {origin:?}"
            );
        }
    }

    #[test]
    fn an_account_with_no_creation_date_is_existing() {
        assert_eq!(
            AccountOrigin::of(None),
            AccountOrigin::Existing,
            "bug: only a row older than the creation date's rule lacks one"
        );
    }

    #[test]
    fn the_wire_never_names_the_origin() {
        let status = serde_json::to_value(LegalStatus::under(
            LegalRequirement::CURRENT,
            None,
            AccountOrigin::Existing,
            Timestamp::now(),
        ))
        .expect("serializes");
        assert!(
            status.get("origin").is_none(),
            "bug: the origin is server-side policy: {status}"
        );
    }

    #[test]
    fn an_existing_account_owing_is_asked_with_no_day_on_the_wire() {
        let status = LegalStatus::under(
            bumped("2099-02-01"),
            None,
            AccountOrigin::Existing,
            at("2099-01-15"),
        );
        assert!(
            status.ask_only,
            "bug: an existing account owing is ask-only"
        );
        let wire = serde_json::to_value(status).expect("serializes");
        assert_eq!(wire["ask_only"], true, "bug: the wire names it: {wire}");
        assert!(
            wire["required"]["effective_at"].is_null(),
            "bug: no day changes anything for an existing account: {wire}"
        );
        assert_eq!(
            wire["required"]["terms_version"], "2099-01-01",
            "bug: the versions to accept are still named: {wire}"
        );
    }

    #[test]
    fn only_an_existing_account_owing_is_ask_only() {
        let current = accepted(TERMS_ACCEPTANCE_VERSION, PRIVACY_ACCEPTANCE_VERSION);
        for (origin, acceptance, ask_only) in [
            (AccountOrigin::Existing, None, true),
            (AccountOrigin::Existing, Some(&current), false),
            (AccountOrigin::New, None, false),
            (AccountOrigin::New, Some(&current), false),
        ] {
            let status = LegalStatus::under(
                LegalRequirement::CURRENT,
                acceptance,
                origin,
                Timestamp::now(),
            );
            assert_eq!(
                status.ask_only, ask_only,
                "bug: {origin:?} with {acceptance:?} has ask_only {}",
                status.ask_only
            );
            let wire = serde_json::to_value(status).expect("serializes");
            assert_eq!(
                wire["required"]["effective_at"].is_null(),
                ask_only,
                "bug: effective_at is null exactly when ask-only: {wire}"
            );
        }
    }

    #[test]
    fn a_new_account_in_a_bump_notice_window_keeps_its_day() {
        let previous = accepted(TERMS_ACCEPTANCE_VERSION, PRIVACY_ACCEPTANCE_VERSION);
        let status = LegalStatus::under(
            bumped("2099-02-01"),
            Some(&previous),
            AccountOrigin::New,
            at("2099-01-15"),
        );
        assert!(
            status.outstanding && !status.blocking && !status.ask_only,
            "bug: a new account in the notice window is asked by a day: {status:?}"
        );
        let wire = serde_json::to_value(status).expect("serializes");
        assert_eq!(
            wire["required"]["effective_at"], "2099-02-01",
            "bug: its day is still on the wire: {wire}"
        );
    }

    #[test]
    fn an_existing_account_that_never_accepted_is_asked_but_not_refused() {
        let status = LegalStatus::under(
            LegalRequirement::CURRENT,
            None,
            AccountOrigin::Existing,
            Timestamp::now(),
        );
        assert!(
            status.outstanding,
            "bug: an existing account is still asked"
        );
        assert!(
            !status.blocking,
            "bug: an existing account is never refused for the Terms"
        );
    }

    #[test]
    fn an_existing_account_is_not_refused_after_a_bump_notice_runs_out() {
        let previous = accepted(TERMS_ACCEPTANCE_VERSION, PRIVACY_ACCEPTANCE_VERSION);
        let status = LegalStatus::under(
            bumped("2099-02-01"),
            Some(&previous),
            AccountOrigin::Existing,
            at("2099-06-01"),
        );
        assert!(status.outstanding, "bug: the bumped versions are asked");
        assert!(
            !status.blocking,
            "bug: accepting once must not make an existing account refusable later"
        );
        let new = LegalStatus::under(
            bumped("2099-02-01"),
            Some(&previous),
            AccountOrigin::New,
            at("2099-06-01"),
        );
        assert!(
            new.blocking,
            "bug: a new account's lapsed acceptance blocks"
        );
    }
}
