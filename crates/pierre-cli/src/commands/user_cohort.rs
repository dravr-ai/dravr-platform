// ABOUTME: `pierre-cli user cohort` — put an account in a cohort with an end date, take it out, list a cohort, over the admin API
// ABOUTME: Remote like `user code`: --server/--token or the cached device login, so it reaches a deployed instance (carnet#2026)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Cohort membership from the command line.
//!
//! `set` puts an account in a cohort, or moves the end of the membership it
//! holds; with no `--until` the server takes the cohort's default end date
//! from admin configuration (`cohort.alpha.default_until`), and `--until none`
//! gives the membership no end. `unset` takes the account out; `list` shows a
//! cohort's members, ended ones included. `backfill` puts every Active
//! account last active since a day (`users.last_active`: logins,
//! authenticated requests, messaging turns and any write on the account row),
//! optionally created before another, in the cohort at once;
//! `--include-pending` adds the Pending accounts (never Suspended ones) and
//! needs `--created-before`, which the server checks. An account already in
//! the cohort is left as it stands, and `--dry-run` only counts.

use std::io;

use clap::Subcommand;
use pierre_core::errors::AppResult;
use pierre_core::models::UserCohort;
use secrecy::SecretString;
use serde_json::{json, Value};

use pierre_cli::remote::RemoteClient;

use super::auth::admin_client;
use super::user_admin::{
    csv_cell, field, message_or_json, resolve_user_id, stdout_written, OutputFormat,
};

/// Verbs for `user cohort`.
#[derive(Subcommand)]
pub(crate) enum CohortCommand {
    /// Put an account in a cohort, or move the end of its membership
    Set {
        /// Email (or user id) of the account
        selector: String,
        /// The cohort, e.g. alpha
        #[arg(value_parser = UserCohort::parse_label)]
        cohort: UserCohort,
        /// Last day the membership holds, YYYY-MM-DD read in Montreal, or
        /// none for no end (default: the cohort's configured end date)
        #[arg(long)]
        until: Option<String>,
        /// Why, or which list the account came from
        #[arg(long)]
        note: Option<String>,
        /// Server base URL (defaults to the cached login)
        #[arg(long, env = "PIERRE_SERVER")]
        server: Option<String>,
        /// Admin token (defaults to the cached login)
        #[arg(long, env = "PIERRE_TOKEN", hide_env_values = true)]
        token: Option<SecretString>,
    },
    /// Take an account out of a cohort
    Unset {
        /// Email (or user id) of the account
        selector: String,
        /// The cohort, e.g. alpha
        #[arg(value_parser = UserCohort::parse_label)]
        cohort: UserCohort,
        /// Server base URL (defaults to the cached login)
        #[arg(long, env = "PIERRE_SERVER")]
        server: Option<String>,
        /// Admin token (defaults to the cached login)
        #[arg(long, env = "PIERRE_TOKEN", hide_env_values = true)]
        token: Option<SecretString>,
    },
    /// Put every account active since a day in a cohort at once
    Backfill {
        /// The cohort, e.g. alpha
        #[arg(long, value_parser = UserCohort::parse_label)]
        cohort: UserCohort,
        /// Last day every new membership holds, YYYY-MM-DD read in Montreal,
        /// or none for no end
        #[arg(long)]
        until: String,
        /// Select the accounts last active (a login, an authenticated request,
        /// a messaging turn or a write on the account) on or after this day,
        /// YYYY-MM-DD read in Montreal
        #[arg(long)]
        active_since: String,
        /// Keep only the accounts created before this day, YYYY-MM-DD read
        /// in Montreal
        #[arg(long)]
        created_before: Option<String>,
        /// Also select Pending accounts (signed up, never let in; never
        /// suspended ones); needs --created-before
        #[arg(long)]
        include_pending: bool,
        /// Count what would be written and write nothing
        #[arg(long)]
        dry_run: bool,
        /// Server base URL (defaults to the cached login)
        #[arg(long, env = "PIERRE_SERVER")]
        server: Option<String>,
        /// Admin token (defaults to the cached login)
        #[arg(long, env = "PIERRE_TOKEN", hide_env_values = true)]
        token: Option<SecretString>,
    },
    /// List a cohort's members, ended memberships included
    List {
        /// The cohort, e.g. alpha
        #[arg(value_parser = UserCohort::parse_label)]
        cohort: UserCohort,
        /// Output format: table | json | csv
        #[arg(long, default_value = "table")]
        format: String,
        /// Server base URL (defaults to the cached login)
        #[arg(long, env = "PIERRE_SERVER")]
        server: Option<String>,
        /// Admin token (defaults to the cached login)
        #[arg(long, env = "PIERRE_TOKEN", hide_env_values = true)]
        token: Option<SecretString>,
    },
}

/// Fields printed per member in the CSV listing, in order.
const MEMBER_COLUMNS: [&str; 6] = [
    "email",
    "user_id",
    "until",
    "granted_at",
    "granted_by",
    "note",
];

/// The admin API path of one account's membership of `cohort`.
fn membership_path(user_id: &str, cohort: UserCohort) -> String {
    format!("/admin/users/{user_id}/cohorts/{}", cohort.label())
}

/// Run one `user cohort` verb.
///
/// # Errors
///
/// Returns the client's error when the request fails or the server refuses
/// it, and not-found when no account carries the email given.
pub(crate) async fn run(action: CohortCommand) -> AppResult<()> {
    match action {
        CohortCommand::Set {
            selector,
            cohort,
            until,
            note,
            server,
            token,
        } => {
            let client = admin_client(server, token)?;
            let user_id = resolve_user_id(&client, &selector).await?;
            let payload = json!({ "until": until, "note": note });
            let body: Value = client
                .post_json(&membership_path(&user_id, cohort), &payload)
                .await?;
            println!("{}", message_or_json(&body));
            Ok(())
        }
        CohortCommand::Unset {
            selector,
            cohort,
            server,
            token,
        } => {
            let client = admin_client(server, token)?;
            let user_id = resolve_user_id(&client, &selector).await?;
            let body: Value = client
                .delete_json(&membership_path(&user_id, cohort))
                .await?;
            println!("{}", message_or_json(&body));
            Ok(())
        }
        CohortCommand::Backfill {
            cohort,
            until,
            active_since,
            created_before,
            include_pending,
            dry_run,
            server,
            token,
        } => {
            let client = admin_client(server, token)?;
            let payload = json!({
                "until": until,
                "active_since": active_since,
                "created_before": created_before,
                "include_pending": include_pending,
                "dry_run": dry_run,
            });
            let body: Value = client
                .post_json(
                    &format!("/admin/cohorts/{}/backfill", cohort.label()),
                    &payload,
                )
                .await?;
            println!("{}", message_or_json(&body));
            Ok(())
        }
        CohortCommand::List {
            cohort,
            format,
            server,
            token,
        } => {
            let client = admin_client(server, token)?;
            list(&client, cohort, OutputFormat::parse(&format)?).await
        }
    }
}

/// Print the members of `cohort` in `format`.
async fn list(client: &RemoteClient, cohort: UserCohort, format: OutputFormat) -> AppResult<()> {
    let body: Value = client
        .get_json(&format!("/admin/cohorts/{}", cohort.label()))
        .await?;
    let members = body
        .pointer("/data/members")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    stdout_written(write_members(
        &mut io::stdout().lock(),
        cohort,
        &members,
        format,
    ))
}

/// Write the listing to `out`; see [`list`].
fn write_members(
    out: &mut impl io::Write,
    cohort: UserCohort,
    members: &[Value],
    format: OutputFormat,
) -> io::Result<()> {
    match format {
        OutputFormat::Table => {
            if members.is_empty() {
                writeln!(out, "No members in the {} cohort", cohort.label())?;
                return out.flush();
            }
            writeln!(
                out,
                "{} cohort ({} members):",
                cohort.label(),
                members.len()
            )?;
            writeln!(
                out,
                "{:<36}  {:<36}  {:<10}  {:<6}  NOTE",
                "EMAIL", "USER ID", "UNTIL", "ACTIVE"
            )?;
            for member in members {
                writeln!(
                    out,
                    "{:<36}  {:<36}  {:<10}  {:<6}  {}",
                    field(member, "email"),
                    field(member, "user_id"),
                    until_label(member),
                    active_label(member),
                    field(member, "note"),
                )?;
            }
        }
        OutputFormat::Json => {
            for member in members {
                writeln!(out, "{member}")?;
            }
        }
        OutputFormat::Csv => {
            writeln!(out, "{},active", MEMBER_COLUMNS.join(","))?;
            for member in members {
                let mut row: Vec<String> = MEMBER_COLUMNS
                    .iter()
                    .map(|column| csv_cell(&field(member, column)))
                    .collect();
                row.push(active_label(member).to_owned());
                writeln!(out, "{}", row.join(","))?;
            }
        }
    }
    out.flush()
}

/// The last day a member's membership holds, `no end` when it has none.
fn until_label(member: &Value) -> String {
    let until = field(member, "until");
    if until.is_empty() {
        "no end".to_owned()
    } else {
        until
    }
}

/// Whether the membership holds now, as the listing prints it.
fn active_label(member: &Value) -> &'static str {
    if member.get("active").and_then(Value::as_bool) == Some(true) {
        "yes"
    } else {
        "no"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(members: &[Value], format: OutputFormat) -> String {
        let mut out = Vec::new();
        write_members(&mut out, UserCohort::Alpha, members, format).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_table_names_the_end_or_no_end_and_whether_each_holds() {
        let members = [
            json!({ "email": "a@example.com", "user_id": "u1", "until": "2027-01-31",
                    "active": true, "note": "beta list" }),
            json!({ "email": "b@example.com", "user_id": "u2", "until": null,
                    "active": false, "note": null }),
        ];
        let table = written(&members, OutputFormat::Table);
        assert!(table.contains("alpha cohort (2 members)"), "{table}");
        assert!(table.contains("2027-01-31"), "{table}");
        assert!(table.contains("no end"), "{table}");
        assert!(table.contains("beta list"), "{table}");
    }

    #[test]
    fn an_empty_cohort_says_so() {
        assert_eq!(
            written(&[], OutputFormat::Table),
            "No members in the alpha cohort\n"
        );
    }

    #[test]
    fn the_csv_quotes_a_note_with_a_comma_and_ends_with_active() {
        let members = [json!({ "email": "a@example.com", "user_id": "u1",
                               "until": "2027-01-31", "active": true,
                               "note": "talk, Montreal" })];
        let csv = written(&members, OutputFormat::Csv);
        let mut lines = csv.lines();
        assert_eq!(
            lines.next(),
            Some("email,user_id,until,granted_at,granted_by,note,active")
        );
        assert_eq!(
            lines.next(),
            Some("a@example.com,u1,2027-01-31,,,\"talk, Montreal\",yes")
        );
    }
}
