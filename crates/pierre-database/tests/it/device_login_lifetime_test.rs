// ABOUTME: carnet#2223 — the one-time migration giving the device logins minted without an expiry 30 days
// ABOUTME: Runs the shipped SQL on whichever backend DATABASE_URL names: service tokens and dated logins keep their lifetime

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Migration `20270101100001` dates the admin tokens the device grant minted
//! before its tokens had a lifetime, and adds the two columns naming who
//! started a pending login.

use dravr_tronc::dates::Timestamp;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;

use crate::admin_tokens_test::mint;

// Read as files on purpose: the test runs the shipped migration SQL itself
// (the data under test), since the test database is already past it.
const SQLITE_MIGRATION: &str =
    include_str!("../../../../migrations/20270101100001_device_login_lifetime.sql");
#[cfg(feature = "postgresql")]
const POSTGRES_MIGRATION: &str =
    include_str!("../../../../migrations_pg/20270101100001_device_login_lifetime.sql");

/// Takes the schema back to before the migration, which then runs whole.
const BEFORE: &str = "ALTER TABLE device_authorization DROP COLUMN client_address; \
                      ALTER TABLE device_authorization DROP COLUMN client_agent;";

/// Run the shipped migration, whole, over a schema without its columns.
async fn migrate(db: &Database) {
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            for sql in [BEFORE, SQLITE_MIGRATION] {
                sqlx::raw_sql(sql).execute(sqlite.pool()).await.unwrap();
            }
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(postgres) => {
            for sql in [BEFORE, POSTGRES_MIGRATION] {
                sqlx::raw_sql(sql).execute(postgres.pool()).await.unwrap();
            }
        }
    }
}

/// The expiry stored on the token `id`.
async fn expiry(repos: &RepositoryRegistry, id: &str) -> Option<Timestamp> {
    repos
        .admin
        .get_token_by_id(id)
        .await
        .unwrap()
        .expect("the token's row")
        .expires_at
}

/// A device login with no expiry gets 30 days, which the repository reads
/// back; one that has an expiry keeps it; a token under any other name, one
/// that merely mentions the prefix included, still never expires.
#[tokio::test]
async fn only_undated_device_logins_are_given_thirty_days() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let login = mint(repos, "device-cli:service", None).await;
    let service = mint(repos, "nightly-job", None).await;
    let lookalike = mint(repos, "my device-cli: script", None).await;

    migrate(&db).await;
    let dated = expiry(repos, &login).await.expect("the login is dated");
    let lifetime = dated - Timestamp::now();
    assert!(
        (29..=30).contains(&lifetime.num_days()),
        "30 days from the deploy: {lifetime}"
    );
    for token in [&service, &lookalike] {
        assert_eq!(
            expiry(repos, token).await,
            None,
            "a service token keeps its lifetime"
        );
    }

    migrate(&db).await;
    assert_eq!(
        expiry(repos, &login).await,
        Some(dated),
        "a login that has an expiry keeps it"
    );
}
