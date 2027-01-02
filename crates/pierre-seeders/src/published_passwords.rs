// ABOUTME: The passwords this public repository prints for local development, and the one question asked of a password: is it one of them
// ABOUTME: pierre-cli asks it before a seed run reaches a database that is not a local one
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The passwords the dev fixtures sign in with, which anyone can read here.
//!
//! They are the seeders' own constants, and the examples in `.envrc.example`,
//! the setup script, the READMEs, the test harnesses and the CI workflows, for
//! a database on the developer's machine. A seed run against any other database
//! takes a password from outside the source, and [`is_published`] tells it from
//! one of these.

use crate::coach_home::COACH_PASSWORD;
use crate::demo_data::{DEMO_USER_PASSWORD, MOBILE_TEST_PASSWORD, WEB_TEST_PASSWORD};

/// Every password the repository prints for an account a developer signs in
/// with locally.
const PUBLISHED: &[&str] = &[
    DEMO_USER_PASSWORD,
    WEB_TEST_PASSWORD,
    MOBILE_TEST_PASSWORD,
    COACH_PASSWORD,
    "AdminPass123!",
    "AdminPassword123",
    "DravrLocalTest123!",
    "E2eTest123!",
    "PlanTest1234",
    "SdkTestPassword123!",
    "SdkTypesCi123!",
    "SecurePass123",
    "SecurePass123!",
    "SecurePassword123",
    "TenantTestPassword123!",
    "TestPassword123!",
    "VerdictTest1234",
    "YourSecurePassword",
    "YourSecurePassword123!",
    "adminpass123",
    "password",
    "secret",
    "userpass123",
];

/// Whether `password` is one this repository prints, so anyone can sign in
/// with it.
#[must_use]
pub fn is_published(password: &str) -> bool {
    PUBLISHED.contains(&password)
}

#[cfg(test)]
mod tests {
    use super::is_published;

    // The two files are the data under test: nothing at runtime joins the
    // passwords they print to the list a seed run is refused by.
    const ENV_EXAMPLE: &str = include_str!("../../../.envrc.example");
    const SETUP_SCRIPT: &str =
        include_str!("../../../bin/setup-db-with-seeds-and-oauth-and-start-servers.sh");

    /// The value a line assigns to a variable whose name ends in `PASSWORD`;
    /// `${NAME:-default}` counts as its default.
    fn assigned(line: &str) -> Option<&str> {
        let (name, value) = line.trim().trim_start_matches("export ").split_once('=')?;
        if !name.ends_with("PASSWORD") || name.contains([' ', '#']) {
            return None;
        }
        let value = value.trim();
        Some(
            value
                .split_once(":-")
                .map_or(value, |(_, default)| default.trim_end_matches(['}', '"'])),
        )
    }

    /// The value a command line gives `--password`.
    fn passed(line: &str) -> Option<&str> {
        let (_, rest) = line.split_once("--password ")?;
        rest.split_whitespace().next()
    }

    /// Every literal password `text` assigns or passes.
    fn printed_passwords(text: &str) -> Vec<&str> {
        text.lines()
            .flat_map(|line| [assigned(line), passed(line)])
            .flatten()
            .map(|value| value.trim_matches(['"', '\'']))
            .filter(|value| !value.is_empty() && !value.starts_with('$'))
            .collect()
    }

    #[test]
    fn every_password_the_examples_and_the_setup_script_print_is_listed() {
        for (source, text, at_least) in [
            (".envrc.example", ENV_EXAMPLE, 2),
            ("the setup script", SETUP_SCRIPT, 8),
        ] {
            let printed = printed_passwords(text);
            assert!(
                printed.len() >= at_least,
                "{source}: found only {printed:?}; the scan no longer reads its passwords"
            );
            for password in printed {
                assert!(
                    is_published(password),
                    "{source} prints {password}, which PUBLISHED does not list"
                );
            }
        }
    }

    #[test]
    fn a_password_from_outside_the_source_is_not_listed() {
        for password in ["", "correct-horse-battery-staple", "demouser123!"] {
            assert!(
                !is_published(password),
                "bug: {password:?} is read as one this repository prints"
            );
        }
    }
}
