// ABOUTME: Which database a `seed` run writes to, a developer's own or any other, decided before the database is opened
// ABOUTME: The dev-fixture seeders, and any password this repository prints, stay on a local database

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Which database a seed run may put an account on.
//!
//! Two seeders, `demo-data` and `coach-home`, create accounts whose passwords
//! are constants of this public repository, and two, `bootstrap` and
//! `directory-reviewer`, take the password the caller gives.
//! [`refuse_dev_accounts_off_local`] keeps the constants on a developer's own
//! database: it allows a local target rather than listing deployed ones, so a
//! target nobody thought of is refused.

use std::net::IpAddr;

use pierre_config::database::DatabaseUrl;
use pierre_core::deployment::on_cloud_run;
use pierre_core::errors::{AppError, AppResult};
use pierre_seeders::published_passwords::is_published;
use reqwest::Url;
use secrecy::ExposeSecret;

use crate::commands::seed::SeedCommand;

/// The query parameters of a `PostgreSQL` URL that name a host, each of
/// which overrides the one in the authority: how a Cloud SQL socket is named.
const HOST_PARAMETERS: [&str; 2] = ["host", "hostaddr"];

/// Refuse `action` when it would put an account anyone can sign in to on a
/// database that is not a local one.
///
/// # Errors
///
/// Returns a configuration error when the run is not local and `action` is a
/// dev-fixture seeder, or is given a password this repository prints. The
/// message names the argument, never the password.
pub(crate) fn refuse_dev_accounts_off_local(
    action: &SeedCommand,
    database_url: &str,
) -> AppResult<()> {
    if is_local(on_cloud_run(), database_url)? {
        return Ok(());
    }
    let passwords: Vec<(&str, &str)> = match action {
        SeedCommand::DemoData(_) => return Err(dev_fixture("demo-data")),
        SeedCommand::CoachHome(_) => return Err(dev_fixture("coach-home")),
        SeedCommand::Bootstrap(args) => vec![
            ("ADMIN_PASSWORD", args.admin_password.as_str()),
            (
                "BOOTSTRAP_DEMO_PASSWORD",
                args.demo_password.as_deref().unwrap_or_default(),
            ),
        ],
        SeedCommand::DirectoryReviewer(args) => {
            vec![("DIRECTORY_REVIEWER_PASSWORD", args.password.expose_secret())]
        }
        SeedCommand::Agents(_)
        | SeedCommand::LlmUsage(_)
        | SeedCommand::Mobility
        | SeedCommand::SyntheticActivities(_)
        | SeedCommand::TrainingpeaksDelegation(_)
        | SeedCommand::VerdictConversation(_)
        | SeedCommand::CoachPlanThread(_) => Vec::new(),
    };
    match passwords
        .iter()
        .find(|(_, password)| is_published(password))
    {
        Some((name, _)) => Err(AppError::config(format!(
            "{name} is a password the dravr-platform repository prints for local development. \
             Seed this database with one generated for it; nothing was written"
        ))),
        None => Ok(()),
    }
}

/// The refusal of a seeder whose accounts sign in with constants of the source.
fn dev_fixture(seeder: &str) -> AppError {
    AppError::config(format!(
        "`seed {seeder}` creates dev-fixture accounts and runs only against a local database: \
         SQLite, or PostgreSQL on this machine's loopback address, outside Cloud Run. Nothing \
         was written"
    ))
}

/// Whether `database_url` is a developer's own database: the process does not
/// run on Cloud Run, and the URL is `SQLite`, or `PostgreSQL` whose every
/// named host is a loopback address. A URL with no host is not local: the
/// driver would take it from the environment.
fn is_local(on_cloud_run: bool, database_url: &str) -> AppResult<bool> {
    if on_cloud_run {
        return Ok(false);
    }
    if DatabaseUrl::parse_url(database_url)?.is_sqlite() {
        return Ok(true);
    }
    let Ok(url) = Url::parse(database_url) else {
        return Ok(false);
    };
    Ok(url.host_str().is_some_and(is_loopback)
        && url
            .query_pairs()
            .filter(|(name, _)| HOST_PARAMETERS.contains(&name.as_ref()))
            .all(|(_, host)| is_loopback(&host)))
}

/// Whether `host` is this machine: `localhost` or a loopback address.
fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::is_local;

    #[test]
    fn only_a_database_on_this_machine_outside_cloud_run_is_local() {
        for (url, expected) in [
            ("sqlite:./data/users.db", true),
            ("sqlite::memory:", true),
            ("./data/users.db", true),
            ("postgresql://pierre:pw@localhost:5432/pierre", true),
            ("postgres://pierre@127.0.0.1/pierre", true),
            ("postgresql://pierre:pw@[::1]:5432/pierre", true),
            (
                "postgresql://pierre:pw@localhost/pierre?sslmode=disable",
                true,
            ),
            (
                "postgresql://pierre:pw@localhost/pierre?host=127.0.0.1",
                true,
            ),
            ("postgresql://pierre:pw@10.0.0.5/pierre", false),
            ("postgresql://pierre:pw@db.example.com/pierre", false),
            ("postgresql://pierre:pw@localhost.example.com/pierre", false),
            (
                "postgresql://pierre:pw@localhost/pierre?host=/cloudsql/project:region:instance",
                false,
            ),
            (
                "postgresql://pierre:pw@localhost/pierre?hostaddr=10.0.0.5",
                false,
            ),
            ("postgresql:///pierre", false),
            ("postgresql://", false),
        ] {
            assert_eq!(is_local(false, url).unwrap(), expected, "{url}");
            assert!(!is_local(true, url).unwrap(), "{url} on Cloud Run");
        }
    }
}
