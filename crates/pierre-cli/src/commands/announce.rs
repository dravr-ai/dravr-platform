// ABOUTME: `pierre-cli announce` — remote one-time announcements over the /admin/announcements endpoints
// ABOUTME: Uses the cached super-admin token from `auth login`; prints the server's counts and whether to run it again

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Remote one-time announcements (carnet#2019, carnet#1081).
//!
//! Each subcommand asks the deployed server to run one announcement sweep,
//! authenticated with the cached super-admin token from `pierre-cli auth
//! login`. The server tells each person at most once, so running a command
//! again reaches only whoever the last run deferred, failed or did not reach.

use std::time::Duration;

use clap::Subcommand;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use serde_json::{json, Value};

use pierre_cli::remote::{CachedCredentials, RemoteClient};

const WORKOUT_CREDIT_PATH: &str = "/admin/announcements/workout-credit";
const LEGAL_TERMS_PATH: &str = "/admin/announcements/legal-terms";

/// How long to wait for a sweep's answer. The server stops starting new
/// people after 240 seconds and answers once the one in hand is done.
const SWEEP_TIMEOUT: Duration = Duration::from_secs(300);

/// The messages the workout credit sweep counts as sent.
const WORKOUT_CREDIT_SENT: &[&str] = &["athletes_sent", "coaches_sent"];

/// The messages the Terms sweep counts as sent.
const LEGAL_TERMS_SENT: &[&str] = &["accounts_sent"];

/// The counts every sweep answers with, printed after what it sent.
const COUNTS: [&str; 4] = ["already_sent", "skipped", "deferred", "failed"];

/// `pierre-cli announce <announcement>`.
#[non_exhaustive]
#[derive(Subcommand)]
pub(crate) enum AnnounceCommand {
    /// Tell each athlete with intervals.icu connected, and each coach, that
    /// Dravr ends the workout names it writes with " · Dravr". Run it again
    /// to reach athletes who connected intervals.icu since the last run.
    WorkoutCredit,
    /// Ask each account created before the Terms were required, and that has
    /// not accepted them, to read and accept them. Nobody is blocked by it.
    LegalTerms,
}

/// Run an announcement command.
///
/// # Errors
///
/// Returns an error when no super-admin login is cached, or when the server
/// refuses the sweep or cannot be reached.
pub(crate) async fn dispatch(action: AnnounceCommand) -> AppResult<()> {
    match action {
        AnnounceCommand::WorkoutCredit => sweep(WORKOUT_CREDIT_PATH, WORKOUT_CREDIT_SENT).await,
        AnnounceCommand::LegalTerms => sweep(LEGAL_TERMS_PATH, LEGAL_TERMS_SENT).await,
    }
}

/// Run the sweep at `path` and print its report, `sent` naming the messages
/// it counts.
async fn sweep(path: &str, sent: &[&str]) -> AppResult<()> {
    let creds = CachedCredentials::require(Timestamp::now().epoch_seconds())?;
    let report = RemoteClient::from_cached(&creds)?
        .post_json_within(path, &json!({}), SWEEP_TIMEOUT)
        .await?;
    for line in report_lines(sent, &report) {
        println!("  {line}");
    }
    Ok(())
}

/// The lines a sweep's report prints: one per count, then whether the sweep
/// reached everyone or should be run again.
fn report_lines(sent: &[&str], report: &Value) -> Vec<String> {
    let mut lines: Vec<String> = sent
        .iter()
        .chain(&COUNTS)
        .map(|count| {
            let value = report.get(*count).and_then(Value::as_u64).unwrap_or(0);
            format!("{count}: {value}")
        })
        .collect();
    let completed = report
        .get("completed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let deferred = report.get("deferred").and_then(Value::as_u64).unwrap_or(0);
    let failed = report.get("failed").and_then(Value::as_u64).unwrap_or(0);
    lines.push(if completed && deferred == 0 && failed == 0 {
        "everyone it concerns has been told".to_owned()
    } else {
        "run it again later to reach the rest; nobody is told twice".to_owned()
    });
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terms_sweep_prints_the_accounts_it_told() {
        let lines = report_lines(
            LEGAL_TERMS_SENT,
            &json!({
                "accounts_sent": 4, "already_sent": 2, "skipped": 5,
                "deferred": 0, "failed": 0, "completed": true,
            }),
        );
        assert_eq!(
            lines[..2],
            ["accounts_sent: 4", "already_sent: 2"],
            "bug: the accounts told are not printed first"
        );
    }

    #[test]
    fn a_complete_sweep_says_everyone_was_told() {
        let lines = report_lines(
            WORKOUT_CREDIT_SENT,
            &json!({
                "athletes_sent": 3, "coaches_sent": 1, "already_sent": 0,
                "skipped": 5, "deferred": 0, "failed": 0, "completed": true,
            }),
        );
        assert_eq!(
            lines[0], "athletes_sent: 3",
            "bug: the counts print in order"
        );
        assert_eq!(
            lines.last().map(String::as_str),
            Some("everyone it concerns has been told"),
            "bug: a complete sweep with nothing held back reads as done"
        );
    }

    #[test]
    fn a_partial_sweep_asks_to_be_run_again() {
        for report in [
            json!({ "deferred": 2, "completed": true }),
            json!({ "failed": 1, "completed": true }),
            json!({ "completed": false }),
        ] {
            assert_eq!(
                report_lines(LEGAL_TERMS_SENT, &report)
                    .last()
                    .map(String::as_str),
                Some("run it again later to reach the rest; nobody is told twice"),
                "bug: a sweep that left someone out must say so: {report}"
            );
        }
    }
}
