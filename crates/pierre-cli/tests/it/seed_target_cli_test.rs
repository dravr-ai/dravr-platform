// ABOUTME: On Cloud Run `pierre-cli seed` creates no account whose password this repository prints, and still bootstraps with one given to it
// ABOUTME: Runs the real binary on a scratch SQLite database with a job's environment and reads the stored accounts back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::env;
use std::fs;
use std::process::{Command, Output};

use uuid::Uuid;

use crate::scratch_db::open;

const ADMIN: &str = "seed-target-admin@example.com";

/// A password no file of the repository tells anyone to sign in with.
const OWN_PASSWORD: &str = "correct-horse-battery-staple";

fn cli_binary() -> String {
    env::var("CARGO_BIN_EXE_pierre-cli")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_pierre-cli").to_owned())
}

/// Run `seed` with `args` the way a Cloud Run job does.
fn seed_in_a_job(url: &str, args: &[&str]) -> Output {
    Command::new(cli_binary())
        .env("DATABASE_URL", url)
        .env("CLOUD_RUN_JOB", "seed-job")
        .env_remove("BOOTSTRAP_DEMO_PASSWORD")
        .arg("seed")
        .args(args)
        .output()
        .unwrap()
}

fn printed(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[tokio::test]
async fn a_cloud_run_job_creates_no_account_with_a_password_of_this_repository() {
    let path = env::temp_dir().join(format!("pierre-cli-seed-target-{}.db", Uuid::new_v4()));
    let url = format!("sqlite:{}?mode=rwc", path.display());
    let admin = ["--admin-email", ADMIN, "--admin-password"];

    // Refused before the database is opened: none is created.
    for (args, named) in [
        (vec!["demo-data", "--days", "1"], "seed demo-data"),
        (
            vec!["coach-home", "--model", "test-model"],
            "seed coach-home",
        ),
        (
            [&["bootstrap"][..], &admin[..], &["AdminPassword123"]].concat(),
            "ADMIN_PASSWORD",
        ),
        (
            [
                &["bootstrap"][..],
                &admin[..],
                &[OWN_PASSWORD, "--demo-password", "DemoUser123!"],
            ]
            .concat(),
            "BOOTSTRAP_DEMO_PASSWORD",
        ),
        (
            vec!["directory-reviewer", "--password", "DravrLocalTest123!"],
            "DIRECTORY_REVIEWER_PASSWORD",
        ),
    ] {
        let refused = seed_in_a_job(&url, &args);
        let said = printed(&refused);
        assert!(!refused.status.success(), "{args:?} ran: {said}");
        assert!(said.contains(named), "{args:?} named no reason: {said}");
        assert!(
            !path.exists(),
            "{args:?} opened the database before refusing"
        );
    }

    // A password from outside the source bootstraps the admin, and nobody else.
    let bootstrapped = seed_in_a_job(
        &url,
        &[&["bootstrap"][..], &admin[..], &[OWN_PASSWORD]].concat(),
    );
    assert!(
        bootstrapped.status.success(),
        "bootstrap failed: {}",
        printed(&bootstrapped)
    );
    let database = open(&url).await;
    let users = &database.repositories().users;
    assert!(users.get_by_email(ADMIN).await.unwrap().is_some());
    assert_eq!(users.count().await.unwrap(), 1);

    drop(database);
    // Best-effort cleanup of the temp file.
    drop(fs::remove_file(&path));
}
