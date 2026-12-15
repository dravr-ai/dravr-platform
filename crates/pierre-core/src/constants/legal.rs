// ABOUTME: The versions of the Terms of Service and the Privacy Policy every account must have accepted, and the minimum age
// ABOUTME: One source the server hands every client: the session payload, the accept screens and the refusals read it (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What an account must have accepted to use Dravr.
//!
//! Each version is the date of the legal page it names, as the page's own
//! "Updated" line shows it. An account whose stored acceptance names other
//! versions is asked again, so **bumping a version re-asks every account**.
//! Bump one only for a change that needs new acceptance, and only once the
//! accept screen is on every surface: the web app, the hosted sign-in pages
//! iOS and the MCP clients use, and the messaging link page.
//!
//! **A bump gives notice before it blocks.** Asking is not refusing: an
//! account that owes the new versions is shown the accept screen at once,
//! but the gate refuses its credentials only from [`LEGAL_EFFECTIVE_AT`].
//! Until that day an acceptance of the versions the bump replaced
//! ([`PREVIOUS_ACCEPTANCE_VERSIONS`]) stays in force. A bump therefore moves
//! three constants together: the two versions, the previous pair (set to the
//! versions being replaced), and [`LEGAL_EFFECTIVE_AT`], at least 30 days
//! after the bump ships (`ChefFamille`, carnet#1081). An account that never accepted
//! any version has no acceptance in force and is refused from the start.
//!
//! **An account that existed before the gate is asked, never refused**
//! (`ChefFamille`, 2026-12-14). One created before
//! [`EXISTING_ACCOUNTS_CREATED_BEFORE`] owes the acceptance like any other
//! and is asked for it, but no credential of it is ever refused
//! for the Terms: not before it accepts, and not after a later bump's notice
//! runs out.
//!
//! The values are persisted: every acceptance row and receipt carries the
//! versions it was given under.

/// The version of the Terms of Service (<https://dravr.ai/terms>) an account
/// must have accepted: the page's "Updated" date.
pub const TERMS_ACCEPTANCE_VERSION: &str = "2026-11-06";

/// The version of the Privacy Policy (<https://dravr.ai/privacy>) an account
/// must have accepted: the page's "Updated" date.
pub const PRIVACY_ACCEPTANCE_VERSION: &str = "2026-11-23";

/// The day, `YYYY-MM-DD` in UTC, from which the current versions are required.
///
/// From it an account must have accepted [`TERMS_ACCEPTANCE_VERSION`] and
/// [`PRIVACY_ACCEPTANCE_VERSION`] to be served: before it, an acceptance of
/// [`PREVIOUS_ACCEPTANCE_VERSIONS`] is still in force. The day the current
/// versions were first required (carnet#1081 slice 1), since no earlier
/// versions were ever accepted.
pub const LEGAL_EFFECTIVE_AT: &str = "2026-12-08";

/// The instant, RFC 3339 in UTC, before which an account counts as existing:
/// asked for the acceptance, never refused for it (`ChefFamille`, 2026-12-14).
///
/// Fixed for good, unlike [`LEGAL_EFFECTIVE_AT`], which moves with every
/// bump. The start of the day after signup began recording the acceptance:
/// that landed on main on 2026-12-08 at 06:35 UTC (carnet#1081 slice 1), so
/// an account made earlier that day was never asked at signup. One made on
/// that day after the deploy accepted at signup and also counts as existing:
/// it is asked again on a later bump but never refused for it.
pub const EXISTING_ACCOUNTS_CREATED_BEFORE: &str = "2026-12-09T00:00:00Z";

/// A pair of legal versions an account may have accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegalVersions {
    /// The Terms of Service version.
    pub terms_version: &'static str,
    /// The Privacy Policy version.
    pub privacy_version: &'static str,
}

/// The versions the current ones replaced, whose acceptance stays in force
/// until [`LEGAL_EFFECTIVE_AT`]; `None` while the current versions are the
/// first ever required.
pub const PREVIOUS_ACCEPTANCE_VERSIONS: Option<LegalVersions> = None;

/// The minimum age to use Dravr, which both legal pages state and every
/// acceptance confirms.
pub const MIN_AGE: u8 = 16;

/// Where the Terms of Service are published.
pub const TERMS_URL: &str = "https://dravr.ai/terms";

/// Where the Privacy Policy is published.
pub const PRIVACY_URL: &str = "https://dravr.ai/privacy";
