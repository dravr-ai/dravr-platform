// ABOUTME: Integration tests for pierre-cli binary
// ABOUTME: Tests CLI commands for user and token management
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Integration tests for the pierre-cli binary.
//!
//! These tests verify CLI command structure, help output, and error handling.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::{env, process::Command};

/// Get the path to the `pierre-cli` binary
fn cli_binary() -> String {
    // Use runtime env var for nextest archive compatibility (env! bakes absolute path at compile time)
    env::var("CARGO_BIN_EXE_pierre-cli")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_pierre-cli").to_owned())
}

/// Helper to run CLI command and capture output
fn run_cli(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(cli_binary()).args(args).output().unwrap();

    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    (exit_code, stdout, stderr)
}

#[test]
fn test_cli_help_shows_commands() {
    let (exit_code, stdout, _stderr) = run_cli(&["--help"]);

    assert_eq!(exit_code, 0, "CLI help should exit with 0");
    assert!(
        stdout.contains("user"),
        "Help should mention 'user' command"
    );
    assert!(
        stdout.contains("token"),
        "Help should mention 'token' command"
    );
    assert!(
        stdout.contains("Pierre MCP Server"),
        "Help should mention Pierre MCP Server"
    );
}

#[test]
fn test_cli_user_help() {
    let (exit_code, stdout, _stderr) = run_cli(&["user", "--help"]);

    assert_eq!(exit_code, 0, "User help should exit with 0");
    assert!(
        stdout.contains("create"),
        "User help should mention 'create' command"
    );
    assert!(
        stdout.contains("User management"),
        "User help should describe user management"
    );
}

#[test]
fn test_cli_user_create_help() {
    let (exit_code, stdout, _stderr) = run_cli(&["user", "create", "--help"]);

    assert_eq!(exit_code, 0, "User create help should exit with 0");
    assert!(stdout.contains("--email"), "Should show --email option");
    assert!(
        stdout.contains("--password"),
        "Should show --password option"
    );
    // There is one admin role (carnet#1567): `user create` makes an admin and
    // offers no tier above it. The `--super-admin` flag left on the CLI is
    // `token generate`'s, a scope on a service token.
    assert!(
        !stdout.contains("--super-admin"),
        "user create must not offer a super-admin role: {stdout}"
    );
    assert!(stdout.contains("--force"), "Should show --force option");
    // The dev-setup script creates jf_test / phil_test / the admin through this
    // command and passes `--locale en`; a dropped flag would silently seed them French.
    assert!(stdout.contains("--locale"), "Should show --locale option");
}

/// The retired flag is refused rather than accepted and ignored: a script
/// still passing it must fail loudly, not create an account it believes
/// differs from a plain admin.
#[test]
fn test_cli_user_create_refuses_the_retired_super_admin_flag() {
    let (exit_code, _stdout, stderr) = run_cli(&[
        "user",
        "create",
        "--email",
        "admin@example.com",
        "--password",
        "irrelevant",
        "--super-admin",
    ]);

    assert_ne!(exit_code, 0, "the retired flag must be an error");
    assert!(
        stderr.contains("--super-admin"),
        "the error names the flag it refused: {stderr}"
    );
}

#[test]
fn test_cli_token_help() {
    let (exit_code, stdout, _stderr) = run_cli(&["token", "--help"]);

    assert_eq!(exit_code, 0, "Token help should exit with 0");
    assert!(
        stdout.contains("generate"),
        "Token help should mention 'generate' command"
    );
    assert!(
        stdout.contains("list"),
        "Token help should mention 'list' command"
    );
    assert!(
        stdout.contains("revoke"),
        "Token help should mention 'revoke' command"
    );
    assert!(
        stdout.contains("rotate"),
        "Token help should mention 'rotate' command"
    );
    assert!(
        stdout.contains("stats"),
        "Token help should mention 'stats' command"
    );
}

#[test]
fn test_cli_token_generate_help() {
    let (exit_code, stdout, _stderr) = run_cli(&["token", "generate", "--help"]);

    assert_eq!(exit_code, 0, "Token generate help should exit with 0");
    assert!(stdout.contains("--service"), "Should show --service option");
    assert!(
        stdout.contains("--expires-days"),
        "Should show --expires-days option"
    );
    assert!(
        stdout.contains("--super-admin"),
        "Should show --super-admin option"
    );
    assert!(
        stdout.contains("--permissions"),
        "Should show --permissions option"
    );
}

#[test]
fn test_cli_token_list_help() {
    let (exit_code, stdout, _stderr) = run_cli(&["token", "list", "--help"]);

    assert_eq!(exit_code, 0, "Token list help should exit with 0");
    assert!(
        stdout.contains("--include-inactive"),
        "Should show --include-inactive option"
    );
    assert!(
        stdout.contains("--detailed"),
        "Should show --detailed option"
    );
}

#[test]
fn test_cli_token_revoke_help() {
    let (exit_code, stdout, _stderr) = run_cli(&["token", "revoke", "--help"]);

    assert_eq!(exit_code, 0, "Token revoke help should exit with 0");
    assert!(
        stdout.contains("token_id") || stdout.contains("TOKEN_ID"),
        "Should show token_id argument"
    );
}

#[test]
fn test_cli_token_rotate_help() {
    let (exit_code, stdout, _stderr) = run_cli(&["token", "rotate", "--help"]);

    assert_eq!(exit_code, 0, "Token rotate help should exit with 0");
    assert!(
        stdout.contains("token_id") || stdout.contains("TOKEN_ID"),
        "Should show token_id argument"
    );
    assert!(
        stdout.contains("--expires-days"),
        "Should show --expires-days option"
    );
}

#[test]
fn test_cli_token_stats_help() {
    let (exit_code, stdout, _stderr) = run_cli(&["token", "stats", "--help"]);

    assert_eq!(exit_code, 0, "Token stats help should exit with 0");
    assert!(stdout.contains("--days"), "Should show --days option");
}

#[test]
fn test_cli_verbose_flag() {
    let (exit_code, stdout, _stderr) = run_cli(&["-v", "--help"]);

    assert_eq!(exit_code, 0, "Verbose flag with help should exit with 0");
    assert!(
        stdout.contains("user"),
        "Help should still work with -v flag"
    );
}

#[test]
fn test_cli_invalid_command() {
    let (exit_code, _stdout, stderr) = run_cli(&["invalid-command"]);

    assert_ne!(exit_code, 0, "Invalid command should exit with non-zero");
    assert!(
        stderr.contains("error") || stderr.contains("invalid"),
        "Should show error for invalid command"
    );
}

#[test]
fn test_cli_user_create_missing_required_args() {
    let (exit_code, _stdout, stderr) = run_cli(&["user", "create"]);

    assert_ne!(
        exit_code, 0,
        "User create without args should exit with non-zero"
    );
    assert!(
        stderr.contains("--email") || stderr.contains("required"),
        "Should indicate missing required args"
    );
}

#[test]
fn test_cli_token_generate_missing_required_args() {
    let (exit_code, _stdout, stderr) = run_cli(&["token", "generate"]);

    assert_ne!(
        exit_code, 0,
        "Token generate without args should exit with non-zero"
    );
    assert!(
        stderr.contains("--service") || stderr.contains("required"),
        "Should indicate missing required args"
    );
}

#[test]
fn test_cli_token_revoke_missing_token_id() {
    let (exit_code, _stdout, stderr) = run_cli(&["token", "revoke"]);

    assert_ne!(
        exit_code, 0,
        "Token revoke without token_id should exit with non-zero"
    );
    assert!(
        stderr.contains("token_id") || stderr.contains("required") || stderr.contains("TOKEN_ID"),
        "Should indicate missing token_id"
    );
}

#[test]
fn test_cli_database_url_option() {
    let (exit_code, stdout, _stderr) = run_cli(&["--database-url", "sqlite::memory:", "--help"]);

    assert_eq!(
        exit_code, 0,
        "Database URL option with help should exit with 0"
    );
    assert!(
        stdout.contains("user"),
        "Help should work with database-url option"
    );
}

#[test]
fn test_settings_help_shows_both_surfaces() {
    let (exit_code, stdout, _stderr) = run_cli(&["settings", "--help"]);

    assert_eq!(exit_code, 0, "Settings help should exit with 0");
    assert!(
        stdout.contains("guardian"),
        "Settings help should mention 'guardian'"
    );
    assert!(
        stdout.contains("harness"),
        "Settings help should mention 'harness'"
    );
}

#[test]
fn test_settings_guardian_help_shows_verbs() {
    let (exit_code, stdout, _stderr) = run_cli(&["settings", "guardian", "--help"]);

    assert_eq!(exit_code, 0, "Guardian settings help should exit with 0");
    assert!(stdout.contains("show"), "should list the 'show' verb");
    assert!(stdout.contains("set"), "should list the 'set' verb");
    assert!(stdout.contains("history"), "should list the 'history' verb");
    assert!(
        !stdout.contains("pending"),
        "the parked-call verbs are gone"
    );
}

#[test]
fn test_settings_guardian_show_help_offers_json_and_describes_what_it_prints() {
    let (exit_code, stdout, _stderr) = run_cli(&["settings", "guardian", "show", "--help"]);

    assert_eq!(exit_code, 0, "Guardian show help should exit with 0");
    assert!(stdout.contains("--json"), "show help should list --json");
    assert!(
        stdout.contains("persisted"),
        "show help should say it prints the persisted value"
    );
}

#[test]
fn test_settings_guardian_history_help_lists_the_limit() {
    let (exit_code, stdout, _stderr) = run_cli(&["settings", "guardian", "history", "--help"]);

    assert_eq!(exit_code, 0, "Guardian history help should exit with 0");
    assert!(
        stdout.contains("--limit"),
        "history help should list --limit"
    );
}

#[test]
fn test_settings_guardian_set_help_lists_every_policy_flag() {
    let (exit_code, stdout, _stderr) = run_cli(&["settings", "guardian", "set", "--help"]);

    assert_eq!(exit_code, 0, "Guardian set help should exit with 0");
    for flag in [
        "--max-destructive-per-turn",
        "--max-writes-per-turn",
        "--clear",
        "--dry-run",
    ] {
        assert!(stdout.contains(flag), "set help should list {flag}");
    }
    for removed in [
        "--mode",
        "--acknowledge-impact",
        "--tainted-destructive",
        "--plan-mode",
        "--external-send",
    ] {
        assert!(!stdout.contains(removed), "{removed} went with its rule");
    }
}

#[test]
fn test_settings_harness_set_requires_the_json_argument() {
    let (exit_code, _stdout, stderr) = run_cli(&["settings", "harness", "set"]);

    assert_ne!(exit_code, 0, "harness set without JSON must fail");
    assert!(
        stderr.contains("JSON") || stderr.contains("json") || stderr.contains("required"),
        "error should point at the missing document argument, got: {stderr}"
    );
}

// ===========================================================================
// Pre-approval verbs — remote, like `user get` / `user set`
//
// `user allow / disallow / list-allowed` used to hold a repository handle, so
// they opened DATABASE_URL and could only ever write the local database: an
// admin with a valid device login could not pre-approve an address on a
// deployed environment at all (registre#110). These pin the two things a
// regression would break — the `--server` / `--token` arguments clap must
// accept, and dispatch happening *before* the KeyManager/database bootstrap.
// ===========================================================================

#[test]
fn test_cli_user_allow_help_offers_remote_arguments() {
    let (exit_code, stdout, _stderr) = run_cli(&["user", "allow", "--help"]);

    assert_eq!(exit_code, 0, "User allow help should exit with 0");
    assert!(stdout.contains("--email"), "Should show --email option");
    assert!(stdout.contains("--note"), "Should show --note option");
    assert!(
        stdout.contains("--server"),
        "allow must take --server, or it cannot reach a deployed environment"
    );
    assert!(
        stdout.contains("--token"),
        "allow must take --token for a headless/CI admin"
    );
}

#[test]
fn test_cli_user_disallow_and_list_allowed_help_offer_remote_arguments() {
    let (exit_code, stdout, _stderr) = run_cli(&["user", "disallow", "--help"]);
    assert_eq!(exit_code, 0, "User disallow help should exit with 0");
    assert!(stdout.contains("--email"), "Should show --email option");
    assert!(stdout.contains("--server"), "disallow must take --server");
    assert!(stdout.contains("--token"), "disallow must take --token");

    let (exit_code, stdout, _stderr) = run_cli(&["user", "list-allowed", "--help"]);
    assert_eq!(exit_code, 0, "User list-allowed help should exit with 0");
    assert!(
        stdout.contains("--server"),
        "list-allowed must take --server"
    );
    assert!(stdout.contains("--token"), "list-allowed must take --token");
    assert!(
        stdout.contains("--format"),
        "list-allowed must take --format, like the other remote listing"
    );
}

/// `user cohort set|unset|list` (carnet#2026) are remote like `user code`:
/// each takes `--server` / `--token`, so an admin designates alpha testers on
/// a deployed environment, and the listing takes `--format`.
#[test]
fn test_cli_user_cohort_verbs_offer_remote_arguments() {
    for verb in ["set", "unset", "list", "backfill"] {
        let (exit_code, stdout, _stderr) = run_cli(&["user", "cohort", verb, "--help"]);
        assert_eq!(exit_code, 0, "user cohort {verb} help should exit with 0");
        assert!(
            stdout.contains("--server"),
            "cohort {verb} must take --server, or it cannot reach a deployed environment"
        );
        assert!(
            stdout.contains("--token"),
            "cohort {verb} must take --token for a headless/CI admin"
        );
    }

    let (_, stdout, _) = run_cli(&["user", "cohort", "set", "--help"]);
    assert!(
        stdout.contains("--until"),
        "set must take --until: {stdout}"
    );
    assert!(stdout.contains("--note"), "set must take --note: {stdout}");

    let (_, stdout, _) = run_cli(&["user", "cohort", "list", "--help"]);
    assert!(
        stdout.contains("--format"),
        "list must take --format, like the other remote listings: {stdout}"
    );

    let (_, stdout, _) = run_cli(&["user", "cohort", "backfill", "--help"]);
    for flag in [
        "--cohort",
        "--until",
        "--active-since",
        "--created-before",
        "--dry-run",
    ] {
        assert!(stdout.contains(flag), "backfill must take {flag}: {stdout}");
    }
}

/// A cohort no build knows is refused by the command line itself, naming the
/// known ones, before any request is sent.
#[test]
fn test_cli_user_cohort_refuses_an_unknown_cohort() {
    let (exit_code, _stdout, stderr) = run_cli(&[
        "user",
        "cohort",
        "list",
        "beta",
        "--server",
        "http://127.0.0.1:9",
        "--token",
        "unused",
    ]);
    assert_ne!(exit_code, 0, "an unknown cohort must be refused");
    assert!(stderr.contains("invalid value"), "{stderr}");
    assert!(
        stderr.contains("alpha"),
        "the refusal names the known cohorts: {stderr}"
    );
}

/// `user set` grants the group coach permission (carnet#643) and sets the
/// admin role (carnet#1575) beside the tier, and refuses to run with no field
/// or with a value that is not a bool.
#[test]
fn test_cli_user_set_takes_manages_roster_and_requires_a_field() {
    let (exit_code, stdout, _stderr) = run_cli(&["user", "set", "--help"]);
    assert_eq!(exit_code, 0, "User set help should exit with 0");
    assert!(stdout.contains("--manages-roster"), "{stdout}");
    assert!(stdout.contains("--tier"), "{stdout}");
    assert!(stdout.contains("--role"), "{stdout}");

    let (exit_code, _stdout, stderr) = run_cli(&["user", "set", "someone@example.com"]);
    assert_ne!(exit_code, 0, "user set with no field must fail");
    assert!(
        stderr.contains("--tier")
            && stderr.contains("--manages-roster")
            && stderr.contains("--role"),
        "the refusal names every field, got: {stderr}"
    );

    let (exit_code, _stdout, stderr) = run_cli(&[
        "user",
        "set",
        "someone@example.com",
        "--manages-roster",
        "maybe",
    ]);
    assert_ne!(exit_code, 0, "a non-bool grant must fail");
    assert!(stderr.contains("maybe"), "got: {stderr}");
}

/// Every remote user verb must dispatch before the KeyManager/DB bootstrap, so
/// one binary serves a laptop and a deployed environment alike.
///
/// A closed port is the probe: the command must fail trying to *reach the
/// server*. If a verb ever regresses to the database path it announces
/// "Connecting to database" and fails on the local `SQLite` file instead, which
/// is exactly the bug that made `user allow` useless against dev.
#[test]
fn test_remote_user_verbs_never_open_the_local_database() {
    const CLOSED_PORT: &str = "http://127.0.0.1:1";
    let invocations: [&[&str]; 8] = [
        &[
            "user",
            "set",
            "someone@example.com",
            "--manages-roster",
            "true",
            "--server",
            CLOSED_PORT,
            "--token",
            "not-a-real-token",
        ],
        &[
            "user",
            "set",
            "someone@example.com",
            "--role",
            "admin",
            "--server",
            CLOSED_PORT,
            "--token",
            "not-a-real-token",
        ],
        &[
            "user",
            "allow",
            "--email",
            "someone@example.com",
            "--server",
            CLOSED_PORT,
            "--token",
            "not-a-real-token",
        ],
        &[
            "user",
            "disallow",
            "--email",
            "someone@example.com",
            "--server",
            CLOSED_PORT,
            "--token",
            "not-a-real-token",
        ],
        &[
            "user",
            "get",
            "--server",
            CLOSED_PORT,
            "--token",
            "not-a-real-token",
        ],
        &[
            "user",
            "list-allowed",
            "--server",
            CLOSED_PORT,
            "--token",
            "not-a-real-token",
        ],
        &[
            "user",
            "disconnect",
            "--email",
            "someone@example.com",
            "--provider",
            "strava",
            "--server",
            CLOSED_PORT,
            "--token",
            "not-a-real-token",
        ],
        &[
            "user",
            "delete",
            "--email",
            "someone@example.com",
            "--yes",
            "--server",
            CLOSED_PORT,
            "--token",
            "not-a-real-token",
        ],
    ];

    for args in invocations {
        let (exit_code, stdout, stderr) = run_cli(args);

        assert_ne!(
            exit_code,
            0,
            "an unreachable server must fail `{}`",
            args.join(" ")
        );
        let output = format!("{stdout}{stderr}");
        assert!(
            !output.contains("Connecting to database"),
            "`{}` must not open a database: {output}",
            args.join(" ")
        );
        assert!(
            !output.contains("key management"),
            "`{}` must dispatch before the KeyManager bootstrap: {output}",
            args.join(" ")
        );
    }
}

/// A typo'd `--format` must name the formats that exist rather than silently
/// printing a table, and must be rejected before the command spends a round
/// trip on the server.
#[test]
fn test_unknown_format_is_rejected_by_name() {
    for verb in ["get", "list-allowed"] {
        let (exit_code, stdout, stderr) = run_cli(&[
            "user",
            verb,
            "--server",
            "http://127.0.0.1:1",
            "--token",
            "not-a-real-token",
            "--format",
            "jsonl",
        ]);

        assert_ne!(exit_code, 0, "`user {verb} --format jsonl` must fail");
        let output = format!("{stdout}{stderr}");
        assert!(
            output.contains("jsonl"),
            "the error must quote the rejected format: {output}"
        );
        for known in ["table", "json", "csv"] {
            assert!(
                output.contains(known),
                "the error must name `{known}` as a valid format: {output}"
            );
        }
        assert!(
            !output.contains("error sending request"),
            "the format must be validated before the server is called: {output}"
        );
    }
}

/// `--format` is matched case-insensitively, so an uppercase value reaches the
/// network rather than being rejected as unknown.
#[test]
fn test_format_flag_is_case_insensitive() {
    let (exit_code, stdout, stderr) = run_cli(&[
        "user",
        "get",
        "--server",
        "http://127.0.0.1:1",
        "--token",
        "not-a-real-token",
        "--format",
        "JSON",
    ]);

    assert_ne!(exit_code, 0, "the closed port must still fail the command");
    let output = format!("{stdout}{stderr}");
    assert!(
        !output.contains("Unknown format"),
        "`JSON` must be accepted as `json`: {output}"
    );
}

/// The tracing preamble must never reach stdout: `--format json` / `csv` put a
/// machine-readable payload there, and a log line ahead of it makes the payload
/// unparseable for any caller that pipes the command.
///
/// `auth status` is the probe because it dispatches before the KeyManager/DB
/// bootstrap, so it needs neither a database nor a reachable server.
#[test]
fn test_logs_go_to_stderr_not_stdout() {
    let (_exit_code, stdout, stderr) = run_cli(&["auth", "status"]);

    assert!(
        !stdout.contains("Pierre MCP Server CLI"),
        "the startup log must not contaminate stdout: {stdout}"
    );
    assert!(
        stderr.contains("Pierre MCP Server CLI"),
        "the startup log must still be emitted, on stderr: {stderr}"
    );
}

/// `--verbose` raises the filter to debug, which must not reopen the stdout
/// contamination that `test_logs_go_to_stderr_not_stdout` closes: stdout still
/// carries the payload alone.
#[test]
fn test_verbose_logs_stay_off_stdout() {
    let (_exit_code, stdout, stderr) = run_cli(&["--verbose", "auth", "status"]);

    assert!(
        !stdout.contains("Pierre MCP Server CLI"),
        "debug logging must not contaminate stdout: {stdout}"
    );
    assert!(
        stderr.contains("Pierre MCP Server CLI"),
        "the startup log must still be emitted, on stderr: {stderr}"
    );
}

/// `--send-invite` is the flag that turns a silent allow into a mailed
/// invitation, so it must be discoverable from the verb's own help.
#[test]
fn test_user_allow_help_offers_send_invite() {
    let (exit_code, stdout, _stderr) = run_cli(&["user", "allow", "--help"]);

    assert_eq!(exit_code, 0, "User allow help should exit with 0");
    assert!(
        stdout.contains("--send-invite"),
        "allow must offer --send-invite: {stdout}"
    );
    assert!(
        stdout.contains("--email"),
        "allow must still take --email: {stdout}"
    );
}

/// A per-user override sets the monthly request limit only: the verb offers
/// `--monthly` and refuses `--daily` before it opens any database, so an
/// admin cannot set a cap nothing enforces.
#[test]
fn test_set_rate_limit_takes_a_monthly_cap_and_refuses_a_daily_one() {
    let (exit_code, stdout, _stderr) = run_cli(&["user", "set-rate-limit", "--help"]);
    assert_eq!(exit_code, 0, "set-rate-limit help should exit with 0");
    assert!(stdout.contains("--monthly"), "{stdout}");
    assert!(!stdout.contains("--daily"), "{stdout}");

    let (exit_code, stdout, stderr) = run_cli(&[
        "user",
        "set-rate-limit",
        "--email",
        "someone@example.com",
        "--daily",
        "100",
    ]);
    assert_eq!(exit_code, 2, "clap's usage error: {stdout}{stderr}");
    assert!(stderr.contains("unexpected argument '--daily'"), "{stderr}");
    assert!(!format!("{stdout}{stderr}").contains("Connecting to database"));
}
