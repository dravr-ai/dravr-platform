// ABOUTME: `user create --accept-terms` records the current Terms and Privacy acceptance on a fixture; without it the account still owes it
// ABOUTME: Runs the real binary on a scratch SQLite database and reads the stored acceptance back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::env;
use std::fs;
use std::process::{Command, Output};

use pierre_core::constants::legal::{PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION};
use uuid::Uuid;

use crate::scratch_db::open;

/// Base64 of 32 fixed bytes — the local KEK the binary bootstraps with.
const MASTER_KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";

/// The password every account of this file is created with.
const PASSWORD: &str = "correct-horse-battery-staple";

fn cli_binary() -> String {
    env::var("CARGO_BIN_EXE_pierre-cli")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_pierre-cli").to_owned())
}

/// Everything the binary printed, stdout then stderr.
fn printed(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A fixture created with `--accept-terms` holds the current acceptance, so
/// the hosted sign-in does not stop it on the accept page (carnet#1081). An
/// account created without the flag (a person) holds none and accepts at its
/// first sign-in. Re-running the fixture's command with `--force` leaves its
/// acceptance current.
#[tokio::test]
async fn accept_terms_records_the_current_acceptance_only_when_asked() {
    let path = env::temp_dir().join(format!("pierre-cli-accept-terms-{}.db", Uuid::new_v4()));
    let url = format!("sqlite:{}?mode=rwc", path.display());
    let create = |email: &str, extra: &[&str]| {
        let mut args = vec!["user", "create", "--email", email, "--password", PASSWORD];
        args.extend_from_slice(extra);
        Command::new(cli_binary())
            .env("DATABASE_URL", &url)
            .env("PIERRE_MASTER_ENCRYPTION_KEY", MASTER_KEY)
            .args(&args)
            .output()
            .unwrap()
    };
    let (fixture, person) = ("fixture@example.com", "person@example.com");

    let fixture_created = create(fixture, &["--accept-terms"]);
    let fixture_reasserted = create(fixture, &["--accept-terms", "--force"]);
    let person_created = create(person, &[]);

    assert!(
        fixture_created.status.success(),
        "{}",
        printed(&fixture_created)
    );
    assert!(
        fixture_reasserted.status.success(),
        "{}",
        printed(&fixture_reasserted)
    );
    assert!(
        person_created.status.success(),
        "{}",
        printed(&person_created)
    );

    let database = open(&url).await;
    let repos = database.repositories();
    let fixture_id = repos.users.get_by_email(fixture).await.unwrap().unwrap().id;
    let person_id = repos.users.get_by_email(person).await.unwrap().unwrap().id;
    let fixture_acceptance = repos
        .legal_acceptances
        .get_legal_standing(fixture_id)
        .await
        .unwrap()
        .accepted;
    let person_acceptance = repos
        .legal_acceptances
        .get_legal_standing(person_id)
        .await
        .unwrap()
        .accepted;
    drop(database);
    // Best-effort cleanup of the temp file.
    drop(fs::remove_file(&path));

    let fixture_acceptance =
        fixture_acceptance.expect("--accept-terms records the fixture's acceptance");
    assert_eq!(fixture_acceptance.terms_version, TERMS_ACCEPTANCE_VERSION);
    assert_eq!(
        fixture_acceptance.privacy_version,
        PRIVACY_ACCEPTANCE_VERSION
    );
    assert!(
        person_acceptance.is_none(),
        "without the flag the account owes the acceptance"
    );
}
