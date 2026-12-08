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
//! The values are persisted: every acceptance row and receipt carries the
//! versions it was given under.

/// The version of the Terms of Service (<https://dravr.ai/terms>) an account
/// must have accepted: the page's "Updated" date.
pub const TERMS_ACCEPTANCE_VERSION: &str = "2026-11-06";

/// The version of the Privacy Policy (<https://dravr.ai/privacy>) an account
/// must have accepted: the page's "Updated" date.
pub const PRIVACY_ACCEPTANCE_VERSION: &str = "2026-11-23";

/// The minimum age to use Dravr, which both legal pages state and every
/// acceptance confirms.
pub const MIN_AGE: u8 = 16;

/// Where the Terms of Service are published.
pub const TERMS_URL: &str = "https://dravr.ai/terms";

/// Where the Privacy Policy is published.
pub const PRIVACY_URL: &str = "https://dravr.ai/privacy";
