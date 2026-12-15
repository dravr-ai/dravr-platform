// ABOUTME: Shared test DB fixtures — factory-opened database + user/tenant seeding for FK-satisfying tests, the Terms accepted
// ABOUTME: Included via `#[path] mod db_fixtures;` so the messaging/backfill/coverage tests reuse one copy
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs, dead_code)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::similar_names,
    clippy::uninlined_format_args
)]

use dravr_tronc::dates::Timestamp;
use pierre_core::models::{Tenant, TenantId, User};
use pierre_database::backends::factory::Database;
use pierre_test_support::account::accept_current_terms;
use pierre_test_support::db::create_test_db_with_key;
use uuid::Uuid;

/// Create a migrated test database on whichever backend `DATABASE_URL`
/// selects — the factory's private `PostgreSQL` clone, or in-memory `SQLite`.
///
/// The key is a real 32-byte AES-256 key: the channel config's secrets are
/// sealed on every write (carnet#1371), and a key of any other length cannot
/// seal.
pub(crate) async fn create_test_db() -> Database {
    let encryption_key = b"test-encryption-key-of-32-bytes!".to_vec();
    create_test_db_with_key(encryption_key)
        .await
        .expect("Failed to create test database")
}

/// Seed a real user and tenant so FK constraints on `messaging_*` tables are
/// satisfied. Returns `(user_uuid, tenant_id)`.
///
/// The user has accepted the current Terms and Privacy Policy: an account
/// created now that never did is held from every proactive post and every
/// coach read (carnet#1081), which the suites seeding here do not test.
pub(crate) async fn seed_user(db: &Database) -> (Uuid, TenantId) {
    let email = format!("user-{}@test.local", Uuid::new_v4());
    let user = User::new(
        email,
        "hash_not_verified_in_tests".to_owned(),
        Some("Test User".to_owned()),
    );
    let user_id = user.id;
    db.repositories().users.create(&user).await.unwrap();

    let tenant_id = TenantId::generate();
    let now = Timestamp::now();
    let tenant = Tenant {
        id: tenant_id,
        name: format!("Test Tenant {tenant_id}"),
        slug: tenant_id.to_string(),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: user_id,
        created_at: now,
        updated_at: now,
    };
    db.repositories().tenants.create(&tenant).await.unwrap();
    accept_current_terms(db.repositories(), user_id)
        .await
        .unwrap();

    (user_id, tenant_id)
}

/// Seed only a tenant (with a throwaway owner user). Returns the `tenant_id`.
/// Use when a test needs only a valid `tenant_id` (e.g. negative-path tests
/// that never touch `user_id`).
pub(crate) async fn seed_tenant(db: &Database) -> TenantId {
    let (_, tenant_id) = seed_user(db).await;
    tenant_id
}
