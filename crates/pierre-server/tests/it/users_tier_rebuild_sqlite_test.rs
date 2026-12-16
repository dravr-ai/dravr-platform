// ABOUTME: The SQLite rebuild that lets users.tier hold the athlete tiers loses no row, no child row and no constraint
// ABOUTME: Runs it through sqlx's own migrator as a server boot does, then crashes it midway, reruns it and fails it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `SQLite` cannot alter a CHECK, so letting `users.tier` hold a new tier
//! rebuilds the table. Over a hundred foreign keys point at `users`, most of
//! them deleting their rows with the user's, and dropping a table deletes its
//! rows first, so the rebuild runs outside sqlx's transaction with foreign
//! keys off (registre#1062). These tests drive it on a pool whose connections
//! have foreign keys on, as production's do.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_core::models::UserTier;
use pierre_database::database::Database as SqliteDatabase;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{AssertSqlSafe, SqlitePool};
use tempfile::TempDir;

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

/// The `users` rebuild.
const USERS_MIGRATION: i64 = 20_261_215_210_000;

/// The `subscriptions` rebuild that follows it.
const SUBSCRIPTIONS_MIGRATION: i64 = 20_261_215_210_100;

/// Two accounts with every column the rebuild could lose set to something
/// other than its default, rows of three tables that go with their user, and
/// a subscription.
const FIXTURE: &str = "
INSERT INTO users (id, email, display_name, password_hash, tier, tenant_id, is_active, user_status,
        role, is_admin, approved_by, approved_at, created_at, last_active, firebase_uid,
        auth_provider, analytics_consent, analytics_consent_at, locale, coaching_persona,
        manages_roster, timezone, email_verified_at, theme, manages_roster_granted_at,
        manages_roster_granted_by, coaches_others)
    VALUES ('u-coach', 'coach@rebuild.test', 'Coach', 'h1', 'professional', 't-1', 0, 'suspended',
            'admin', 1, 'u-coach', 'a1', 'c1', 'l1', 'fb-1', 'google', 1, 'ac1', 'de', 'coach',
            1, 'America/Montreal', 'ev1', 'dark', 'g1', 'u-coach', 1);
INSERT INTO users (id, email, password_hash, created_at, last_active)
    VALUES ('u-athlete', 'athlete@rebuild.test', 'h2', 'c2', 'l2');
INSERT INTO user_mcp_tokens (id, user_id, name, token_hash, token_prefix, created_at)
    VALUES ('token-1', 'u-coach', 'n', 'hash', 'p', 'c');
INSERT INTO user_tier_overrides (user_id, tier, set_at, updated_at)
    VALUES ('u-athlete', 'starter', 's', 'u');
INSERT INTO api_keys (id, user_id, name, key_hash, key_prefix, tier, created_at)
    VALUES ('key-1', 'u-athlete', 'k', 'hash-1', 'prefix-1', 'starter', 'c');
INSERT INTO subscriptions (id, tenant_id, user_id, provider, provider_customer_id,
        provider_subscription_id, status, plan_tier, cancel_at_period_end, created_at, updated_at)
    VALUES ('s-1', 't-1', 'u-coach', 'stripe', 'cus-1', 'sub-1', 'active', 'professional', 1,
            'c', 'u');
";

/// A database file with a pool of two connections, foreign keys on as a
/// server opens it.
async fn file_pool(dir: &TempDir) -> SqlitePool {
    SqlitePoolOptions::new()
        .min_connections(2)
        .max_connections(2)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(dir.path().join("rebuild.sqlite"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap()
}

/// [`file_pool`] migrated up to the `users` rebuild, holding [`FIXTURE`].
async fn before_the_rebuild(dir: &TempDir) -> SqlitePool {
    let pool = file_pool(dir).await;
    MIGRATOR.run_to(USERS_MIGRATION - 1, &pool).await.unwrap();
    sqlx::raw_sql(FIXTURE).execute(&pool).await.unwrap();
    pool
}

async fn texts(pool: &SqlitePool, sql: &str) -> Vec<String> {
    sqlx::query_scalar(AssertSqlSafe(sql))
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Every row of `table`, each as one JSON array in column order.
async fn rows(pool: &SqlitePool, table: &str) -> Vec<String> {
    let columns = texts(
        pool,
        &format!("SELECT name FROM pragma_table_info('{table}') ORDER BY cid"),
    )
    .await
    .join(", ");
    texts(
        pool,
        &format!("SELECT json_array({columns}) FROM {table} ORDER BY 1"),
    )
    .await
}

/// The rows both rebuilds must carry: the accounts, what hangs off them and
/// the subscriptions.
async fn all_rows(pool: &SqlitePool) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    for table in [
        "users",
        "user_mcp_tokens",
        "user_tier_overrides",
        "api_keys",
        "subscriptions",
    ] {
        all.push(rows(pool, table).await);
    }
    all
}

/// Everything the schema declares except the text of the two rebuilt
/// tables, whose columns are listed one by one instead.
async fn schema(pool: &SqlitePool) -> Vec<String> {
    let mut schema = texts(
        pool,
        "SELECT type || ' ' || name || ' ' || COALESCE(sql, '') FROM sqlite_master
         WHERE NOT (type = 'table' AND name IN ('users', 'subscriptions'))
         ORDER BY 1",
    )
    .await;
    for table in ["users", "subscriptions"] {
        schema.extend(
            texts(
                pool,
                &format!(
                    "SELECT '{table} ' || json_array(cid, name, type, \"notnull\", dflt_value, pk)
                     FROM pragma_table_info('{table}') ORDER BY cid"
                ),
            )
            .await,
        );
    }
    schema
}

/// Assert `pool` writes as a healthy server's: foreign keys on and no
/// transaction left open, on both of its connections.
async fn assert_connections_healthy(pool: &SqlitePool) {
    let mut first = pool.acquire().await.unwrap();
    let mut second = pool.acquire().await.unwrap();
    for conn in [&mut first, &mut second] {
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&mut **conn)
            .await
            .unwrap();
        assert_eq!(foreign_keys, 1, "bug: a connection lost its foreign keys");
        sqlx::raw_sql("BEGIN; ROLLBACK;")
            .execute(&mut **conn)
            .await
            .expect("bug: a connection is still inside the migration's transaction");
    }
}

#[tokio::test]
async fn the_users_rebuild_keeps_every_row_and_everything_but_the_tier_check() {
    let dir = TempDir::new().unwrap();
    let pool = before_the_rebuild(&dir).await;
    let (rows_before, schema_before) = (all_rows(&pool).await, schema(&pool).await);
    assert_eq!(
        rows_before.iter().map(Vec::len).collect::<Vec<_>>(),
        [2, 1, 1, 1, 1],
        "fixture bug: the rows to keep are not there"
    );

    // Held across the migration: another connection of the same pool.
    let held = pool.acquire().await.unwrap();
    MIGRATOR
        .run_to(SUBSCRIPTIONS_MIGRATION, &pool)
        .await
        .unwrap();
    drop(held);

    assert_eq!(
        all_rows(&pool).await,
        rows_before,
        "bug: the rebuild lost or changed a row"
    );
    assert_eq!(
        schema(&pool).await,
        schema_before,
        "bug: the rebuild changed more than the tier CHECKs"
    );
    assert!(
        texts(&pool, "SELECT \"table\" FROM pragma_foreign_key_check")
            .await
            .is_empty(),
        "bug: the rebuild left a row pointing at no user"
    );
    assert_connections_healthy(&pool).await;

    for tier in UserTier::ALL {
        sqlx::query("UPDATE users SET tier = $1 WHERE id = 'u-athlete'")
            .bind(tier.as_str())
            .execute(&pool)
            .await
            .unwrap_or_else(|e| panic!("bug: users refuses {}: {e}", tier.as_str()));
    }
    for (column, value) in [
        ("tier", "gold"),
        ("user_status", "gone"),
        ("role", "owner"),
        ("theme", "sepia"),
        ("email", "coach@rebuild.test"),
    ] {
        let write = format!("UPDATE users SET {column} = '{value}' WHERE id = 'u-athlete'");
        assert!(
            sqlx::query(AssertSqlSafe(write.as_str()))
                .execute(&pool)
                .await
                .is_err(),
            "bug: the rebuilt table accepts {column} = {value}"
        );
    }

    sqlx::query("DELETE FROM users WHERE id = 'u-athlete'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        rows(&pool, "api_keys").await.is_empty(),
        "bug: deleting an account no longer deletes its rows"
    );
}

#[tokio::test]
async fn a_crash_midway_leaves_the_old_table_and_the_next_boot_finishes() {
    let dir = TempDir::new().unwrap();
    let pool = before_the_rebuild(&dir).await;
    let rows_before = all_rows(&pool).await;

    // The process dies after the old table is gone and before COMMIT.
    let sql = MIGRATOR
        .iter()
        .find(|migration| migration.version == USERS_MIGRATION)
        .map(|migration| migration.sql.as_str().to_owned())
        .expect("the users rebuild is in migrations/");
    let (interrupted, _) = sql
        .split_once("ALTER TABLE users_new")
        .expect("the rebuild renames its new table");
    let mut dying = pool.acquire().await.unwrap().detach();
    sqlx::raw_sql(AssertSqlSafe(interrupted))
        .execute(&mut dying)
        .await
        .unwrap();
    drop(dying);

    assert_eq!(
        all_rows(&pool).await,
        rows_before,
        "bug: a crash midway lost rows"
    );
    MIGRATOR
        .run_to(SUBSCRIPTIONS_MIGRATION, &pool)
        .await
        .expect("bug: the boot after a crash cannot finish the rebuild");
    assert_eq!(
        all_rows(&pool).await,
        rows_before,
        "bug: the rebuild after a crash lost rows"
    );
    assert_connections_healthy(&pool).await;
}

#[tokio::test]
async fn a_crash_before_the_migration_is_recorded_runs_it_again_harmlessly() {
    let dir = TempDir::new().unwrap();
    let pool = before_the_rebuild(&dir).await;
    MIGRATOR
        .run_to(SUBSCRIPTIONS_MIGRATION, &pool)
        .await
        .unwrap();
    let (rows_before, schema_before) = (all_rows(&pool).await, schema(&pool).await);

    // sqlx records the migration after running it, so a crash between the
    // two leaves the new table and no record.
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version >= $1")
        .bind(USERS_MIGRATION)
        .execute(&pool)
        .await
        .unwrap();
    MIGRATOR
        .run_to(SUBSCRIPTIONS_MIGRATION, &pool)
        .await
        .expect("bug: the rebuild cannot run on the table it built");

    assert_eq!(
        all_rows(&pool).await,
        rows_before,
        "bug: the second run lost rows"
    );
    assert_eq!(
        schema(&pool).await,
        schema_before,
        "bug: the second run changed the schema"
    );
    assert_connections_healthy(&pool).await;
}

#[tokio::test]
async fn a_rebuild_that_fails_leaves_no_broken_connection_in_the_pool() {
    let dir = TempDir::new().unwrap();
    let url = format!("sqlite:{}", dir.path().join("failing.sqlite").display());
    let db = SqliteDatabase::new(&url, vec![7; 32]).await.unwrap();
    // A view under the name the rebuild drops as a table fails it after its
    // BEGIN, with foreign keys already off.
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DELETE FROM _sqlx_migrations WHERE version = {USERS_MIGRATION};
         CREATE VIEW users_new AS SELECT 1 AS x;"
    )))
    .execute(db.pool())
    .await
    .unwrap();

    db.migrate()
        .await
        .expect_err("fixture bug: the blocked rebuild went through");

    assert_connections_healthy(db.pool()).await;
}
