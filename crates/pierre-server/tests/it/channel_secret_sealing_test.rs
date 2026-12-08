// ABOUTME: A messaging channel config's secrets are stored sealed and read back opened (carnet#1371)
// ABOUTME: Pins legacy plaintext rows still reading, and the bot token found across tenants by its keyed digest
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::db_fixtures;
use db_fixtures::create_test_db;

use pierre_core::models::TenantId;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::backends::UpsertChannelConfigParams;
use serde_json::Value;
use uuid::Uuid;

/// A Telegram bot token: its own `:` must not read as a version tag.
const BOT_TOKEN: &str = "1600:never-in-a-log-line";
const API_KEY: &str = "xoxb-channel-api-key";
const API_SECRET: &str = "meta-app-secret";
const WEBHOOK_SECRET: &str = "signing-secret";
const VERIFY_TOKEN: &str = "verify-me";

fn params<'a>(
    id: &'a str,
    tenant_id: TenantId,
    bot_token: &'a str,
) -> UpsertChannelConfigParams<'a> {
    UpsertChannelConfigParams {
        id,
        tenant_id,
        channel_type: "telegram",
        api_key: Some(API_KEY),
        api_secret: Some(API_SECRET),
        webhook_secret: Some(WEBHOOK_SECRET),
        verify_token: Some(VERIFY_TOKEN),
        account_id: None,
        phone_number: None,
        bot_token: Some(bot_token),
        is_active: true,
    }
}

/// One text column of the config row `id`, as stored.
async fn stored(db: &Database, column: &str, id: &str) -> Option<String> {
    use sqlx::Row;
    let sql = format!("SELECT {column} AS v FROM messaging_channel_configs WHERE id = $1");
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(id)
            .fetch_one(sqlite.pool())
            .await
            .unwrap()
            .get("v"),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(id)
            .fetch_one(pg.pool())
            .await
            .unwrap()
            .get("v"),
    }
}

/// Write `value` (or NULL) to `column` of config `id`, as a row written
/// before the column was sealed would hold it.
async fn store_raw(db: &Database, column: &str, value: Option<&str>, id: &str) {
    let sql = format!("UPDATE messaging_channel_configs SET {column} = $1 WHERE id = $2");
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(value)
                .bind(id)
                .execute(sqlite.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(value)
                .bind(id)
                .execute(pg.pool())
                .await
                .unwrap();
        }
    }
}

async fn config(db: &Database, tenant_id: TenantId) -> Value {
    db.repositories()
        .messaging
        .get_channel_config(tenant_id, "telegram")
        .await
        .unwrap()
        .expect("the config is stored")
}

async fn claimed_elsewhere(db: &Database, tenant_id: TenantId, token: &str) -> bool {
    db.repositories()
        .messaging
        .channel_identity_claimed_by_other_tenant(tenant_id, "telegram", None, None, Some(token))
        .await
        .unwrap()
}

#[tokio::test]
async fn every_channel_secret_is_stored_sealed_and_read_back_opened() {
    let db = create_test_db().await;
    let tenant_id = TenantId::generate();
    let id = Uuid::new_v4().to_string();
    db.repositories()
        .messaging
        .upsert_channel_config(&params(&id, tenant_id, BOT_TOKEN))
        .await
        .unwrap();

    for (column, secret) in [
        ("api_key", API_KEY),
        ("api_secret", API_SECRET),
        ("webhook_secret", WEBHOOK_SECRET),
        ("verify_token", VERIFY_TOKEN),
        ("bot_token", BOT_TOKEN),
    ] {
        let at_rest = stored(&db, column, &id)
            .await
            .expect("the secret is stored");
        assert!(
            at_rest.starts_with("v1:") && !at_rest.contains(secret),
            "{column} is stored sealed, never as the secret: {at_rest}"
        );
        assert_eq!(
            config(&db, tenant_id).await[column],
            secret,
            "{column} reads back as the secret"
        );
    }
    let index = stored(&db, "bot_token_index", &id).await.expect("a digest");
    assert!(
        !index.contains(BOT_TOKEN),
        "the bot token's digest is not the token: {index}"
    );

    let resolved = db
        .repositories()
        .messaging
        .resolve_channel_config(tenant_id, "telegram")
        .await
        .unwrap()
        .expect("the config resolves");
    assert_eq!(
        resolved["bot_token"], BOT_TOKEN,
        "a resolved config opens too"
    );
    let listed = db
        .repositories()
        .messaging
        .get_configs_by_channel_type("telegram")
        .await
        .unwrap();
    assert!(
        listed.iter().any(|c| c["webhook_secret"] == WEBHOOK_SECRET),
        "the inbound webhook's candidates carry their signing secret opened"
    );
}

/// A row written before the secrets were sealed reads as it is, until the
/// rotation sweep seals it.
#[tokio::test]
async fn a_secret_stored_before_sealing_reads_as_it_is() {
    let db = create_test_db().await;
    let tenant_id = TenantId::generate();
    let id = Uuid::new_v4().to_string();
    db.repositories()
        .messaging
        .upsert_channel_config(&params(&id, tenant_id, BOT_TOKEN))
        .await
        .unwrap();
    store_raw(&db, "bot_token", Some(BOT_TOKEN), &id).await;
    store_raw(&db, "api_key", Some(API_KEY), &id).await;

    let read = config(&db, tenant_id).await;
    assert_eq!(
        read["bot_token"], BOT_TOKEN,
        "a raw bot token reads as it is"
    );
    assert_eq!(read["api_key"], API_KEY, "a raw api key reads as it is");
    assert_eq!(
        read["api_secret"], API_SECRET,
        "the sealed secrets beside it still open"
    );
}

/// A token one tenant's bot uses cannot be registered by another: found by
/// its keyed digest now that the token itself is sealed.
#[tokio::test]
async fn a_bot_token_another_tenant_uses_is_found_by_its_digest() {
    let db = create_test_db().await;
    let owner = TenantId::generate();
    let other = TenantId::generate();
    let id = Uuid::new_v4().to_string();
    db.repositories()
        .messaging
        .upsert_channel_config(&params(&id, owner, BOT_TOKEN))
        .await
        .unwrap();

    assert!(
        claimed_elsewhere(&db, other, BOT_TOKEN).await,
        "another tenant's token is claimed"
    );
    assert!(
        !claimed_elsewhere(&db, owner, BOT_TOKEN).await,
        "a tenant may update its own config"
    );
    assert!(
        !claimed_elsewhere(&db, other, "1600:another-bot").await,
        "a different token is free"
    );
}

/// A config written before the digest existed is still found by its raw
/// token, then given its digest at startup, so a later seal keeps it found.
#[tokio::test]
async fn a_bot_token_stored_before_its_digest_is_found_then_keyed() {
    let db = create_test_db().await;
    let owner = TenantId::generate();
    let other = TenantId::generate();
    let id = Uuid::new_v4().to_string();
    db.repositories()
        .messaging
        .upsert_channel_config(&params(&id, owner, BOT_TOKEN))
        .await
        .unwrap();
    store_raw(&db, "bot_token", Some(BOT_TOKEN), &id).await;
    store_raw(&db, "bot_token_index", None, &id).await;

    assert!(
        claimed_elsewhere(&db, other, BOT_TOKEN).await,
        "a raw token with no digest is matched as it is"
    );
    assert_eq!(
        db.repositories()
            .messaging
            .key_unindexed_bot_tokens()
            .await
            .unwrap(),
        1,
        "the unkeyed config gets its digest"
    );
    assert!(
        stored(&db, "bot_token_index", &id).await.is_some(),
        "the digest is stored"
    );
    db.repositories()
        .messaging
        .upsert_channel_config(&params(&id, owner, BOT_TOKEN))
        .await
        .unwrap();
    assert!(
        stored(&db, "bot_token", &id)
            .await
            .is_some_and(|token| token.starts_with("v1:")),
        "test setup: the token is sealed now"
    );
    assert!(
        claimed_elsewhere(&db, other, BOT_TOKEN).await,
        "the sealed token is still found, by its digest"
    );
    assert_eq!(
        db.repositories()
            .messaging
            .key_unindexed_bot_tokens()
            .await
            .unwrap(),
        0,
        "nothing is left to key"
    );
}
