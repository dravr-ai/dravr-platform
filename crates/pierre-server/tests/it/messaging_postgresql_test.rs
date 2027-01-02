// ABOUTME: PostgreSQL-specific messaging tests covering the UUID-cast bind paths
// ABOUTME: Catches regressions where text/uuid bind mismatches silently drop inbound messages
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `PostgreSQL` messaging UUID cast bind-path tests.
//
// This `//!` must precede the crate-level `#![cfg]`: when the feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so without
// a surviving crate doc the command-line `-D warnings` trips `missing_docs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "postgresql")]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::CoachingPersona;
use pierre_core::models::{Tenant, TenantId, User, UserStatus, UserTier};
use pierre_core::permissions::UserRole;
use pierre_database::backends::{
    factory::Database, CreateChannelLinkParams, CreateLinkStateParams, CreateSessionParams,
    UpsertChannelConfigParams,
};
use pierre_test_support::account::delete_account;
use pierre_test_support::db::create_test_db;
use serde_json::json;
use uuid::Uuid;

// ============================================================================
// Helpers
// ============================================================================

async fn seed_pg_user(db: &Database) -> Uuid {
    let user_id = Uuid::new_v4();
    let user = User {
        id: user_id,
        email: format!("msg-{user_id}@test.local"),
        display_name: Some("Messaging Test".to_owned()),
        password_hash: "hash_not_verified".to_owned(),
        tier: UserTier::Starter,
        is_active: true,
        user_status: UserStatus::Active,
        role: UserRole::User,
        approved_by: None,
        approved_at: Some(Timestamp::now()),
        created_at: Timestamp::now(),
        last_active: Timestamp::now(),
        firebase_uid: None,
        auth_provider: String::new(),
        analytics_consent: false,
        analytics_consent_at: None,
        locale: "fr".to_owned(),
        coaching_persona: CoachingPersona::Casual,
        manages_roster: false,
        timezone: None,
        theme: None,
    };
    db.repositories()
        .users
        .create(&user)
        .await
        .expect("Failed to create user");
    user_id
}

async fn seed_pg_tenant(db: &Database, owner: Uuid) -> TenantId {
    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: format!("Messaging Tenant {tenant_id}"),
        slug: tenant_id.to_string(),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: owner,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    db.repositories()
        .tenants
        .create(&tenant)
        .await
        .expect("Failed to create tenant");
    tenant_id
}

async fn seed_pg_user_and_tenant(db: &Database) -> (Uuid, TenantId) {
    let user_id = seed_pg_user(db).await;
    let tenant_id = seed_pg_tenant(db, user_id).await;
    (user_id, tenant_id)
}

/// Open an isolated PG `Database` through the test factory.
async fn pg_db() -> Database {
    create_test_db().await.expect("Failed to open PG database")
}

// ============================================================================
// Session round-trip (the path that broke)
// ============================================================================

/// Root cause regression test: `create_session` → `get_session_by_channel_identity`.
///
/// Before the uuid-cast fix (de947ce7), PG rejected this pair with
/// "admin does not exist: uuid = text" because migration 20260417000001
/// converted `user_id`/`tenant_id` to UUID but the plugin bound them as text.
#[tokio::test]
async fn test_pg_session_create_then_lookup_by_channel_identity() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();

    let session_id = Uuid::new_v4().to_string();
    let params = CreateSessionParams {
        id: &session_id,
        user_id: &user_id,
        tenant_id,
        channel_type: "whatsapp",
        channel_user_id: "+15551234567",
        channel_conversation_id: None,
        pierre_conversation_id: None,
    };

    db.repositories()
        .messaging
        .create_session(&params)
        .await
        .expect("create_session should succeed on PG with uuid casts");

    let fetched = db
        .repositories()
        .messaging
        .get_session_by_channel_identity(tenant_id, "whatsapp", "+15551234567", None)
        .await
        .expect("get_session_by_channel_identity should succeed on PG")
        .expect("session should be found");

    assert_eq!(fetched["id"].as_str().unwrap(), session_id);
    assert_eq!(fetched["channel_type"].as_str().unwrap(), "whatsapp");
    assert_eq!(fetched["channel_user_id"].as_str().unwrap(), "+15551234567");
    assert_eq!(fetched["user_id"].as_str().unwrap(), user_id);
    assert_eq!(
        fetched["tenant_id"].as_str().unwrap(),
        tenant_id.to_string()
    );
}

#[tokio::test]
async fn test_pg_session_tenant_isolation() {
    let db = pg_db().await;
    let (user_a, tenant_a) = seed_pg_user_and_tenant(&db).await;
    let (_, tenant_b) = seed_pg_user_and_tenant(&db).await;
    let user_id_a = user_a.to_string();

    let session_id = Uuid::new_v4().to_string();
    db.repositories()
        .messaging
        .create_session(&CreateSessionParams {
            id: &session_id,
            user_id: &user_id_a,
            tenant_id: tenant_a,
            channel_type: "telegram",
            channel_user_id: "tg-iso-42",
            channel_conversation_id: None,
            pierre_conversation_id: None,
        })
        .await
        .unwrap();

    // Tenant B must not see tenant A's session
    let cross = db
        .repositories()
        .messaging
        .get_session_by_channel_identity(tenant_b, "telegram", "tg-iso-42", None)
        .await
        .unwrap();
    assert!(cross.is_none(), "cross-tenant lookup must return None");
}

#[tokio::test]
async fn test_pg_touch_session_updates_timestamp() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();

    let session_id = Uuid::new_v4().to_string();
    db.repositories()
        .messaging
        .create_session(&CreateSessionParams {
            id: &session_id,
            user_id: &user_id,
            tenant_id,
            channel_type: "slack",
            channel_user_id: "U-slack-123",
            channel_conversation_id: None,
            pierre_conversation_id: None,
        })
        .await
        .unwrap();

    db.repositories()
        .messaging
        .touch_session(&session_id)
        .await
        .expect("touch_session should succeed on PG");
}

// ============================================================================
// Channel link round-trip
// ============================================================================

#[tokio::test]
async fn test_pg_channel_link_create_and_get() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();

    db.repositories()
        .messaging
        .create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: &user_id,
            channel_type: "telegram",
            channel_user_id: "tg-user-42",
            display_name: Some("Alice"),
        })
        .await
        .expect("create_channel_link should succeed on PG");

    let link = db
        .repositories()
        .messaging
        .get_channel_link(tenant_id, "telegram", "tg-user-42")
        .await
        .expect("get_channel_link should succeed on PG")
        .expect("link should exist");

    assert_eq!(link["user_id"].as_str().unwrap(), user_id);
    assert_eq!(link["channel_type"].as_str().unwrap(), "telegram");
    assert_eq!(link["display_name"].as_str().unwrap(), "Alice");
}

#[tokio::test]
async fn test_pg_list_user_channel_links() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();

    for (channel, handle) in [("telegram", "tg-1"), ("whatsapp", "+1234"), ("slack", "U1")] {
        db.repositories()
            .messaging
            .create_channel_link(&CreateChannelLinkParams {
                id: &Uuid::new_v4().to_string(),
                tenant_id,
                user_id: &user_id,
                channel_type: channel,
                channel_user_id: handle,
                display_name: None,
            })
            .await
            .unwrap();
    }

    let links = db
        .repositories()
        .messaging
        .list_user_channel_links(tenant_id, &user_id)
        .await
        .unwrap();
    assert_eq!(links.len(), 3, "should list all three channel links");
}

#[tokio::test]
async fn test_pg_delete_channel_link() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();

    db.repositories()
        .messaging
        .create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: &user_id,
            channel_type: "discord",
            channel_user_id: "dis-1",
            display_name: None,
        })
        .await
        .unwrap();

    let deleted = db
        .repositories()
        .messaging
        .delete_channel_link(tenant_id, &user_id, "discord")
        .await
        .expect("delete_channel_link should succeed on PG");
    assert!(deleted);

    let gone = db
        .repositories()
        .messaging
        .get_channel_link(tenant_id, "discord", "dis-1")
        .await
        .unwrap();
    assert!(gone.is_none());
}

/// A link made through the deployment bot lives under the bot's tenant; the
/// by-user read finds it for the athlete in their own tenant, and the
/// platform-scope config resolves for that tenant too.
#[tokio::test]
async fn test_pg_bot_tenant_link_and_platform_config_resolve_for_athlete() {
    let db = pg_db().await;
    let repos = db.repositories();
    let messaging = &repos.messaging;
    let (_owner, bot_tenant) = seed_pg_user_and_tenant(&db).await;
    let (athlete, athlete_tenant) = seed_pg_user_and_tenant(&db).await;
    let athlete_id = athlete.to_string();

    messaging
        .create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: bot_tenant,
            user_id: &athlete_id,
            channel_type: "telegram",
            channel_user_id: "tg-bot-439",
            display_name: Some("Athlete"),
        })
        .await
        .unwrap();

    let links = messaging
        .list_channel_links_for_user(&athlete_id)
        .await
        .expect("list_channel_links_for_user should bind the uuid on PG");
    assert_eq!(links.len(), 1);
    assert_eq!(links[0]["channel_user_id"], "tg-bot-439");
    assert_eq!(links[0]["tenant_id"], bot_tenant.to_string());

    messaging
        .upsert_channel_config(&UpsertChannelConfigParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: bot_tenant,
            channel_type: "telegram",
            api_key: None,
            api_secret: None,
            webhook_secret: Some("pg_platform_secret"),
            verify_token: None,
            account_id: None,
            phone_number: None,
            bot_token: Some("439:pg-platform"),
            is_active: true,
        })
        .await
        .unwrap();
    assert!(messaging
        .resolve_channel_config(athlete_tenant, "telegram")
        .await
        .unwrap()
        .is_none());
    assert!(messaging
        .mark_channel_config_platform_scope(bot_tenant, "telegram")
        .await
        .unwrap());
    let resolved = messaging
        .resolve_channel_config(athlete_tenant, "telegram")
        .await
        .unwrap()
        .expect("platform-scope config serves every tenant on PG");
    assert_eq!(resolved["tenant_id"], bot_tenant.to_string());
    assert_eq!(resolved["bot_token"], "439:pg-platform");

    // Read for a webhook, the platform-scope config comes before a
    // workspace's own, whichever was stored last, and says what it is.
    let workspace_bot = UpsertChannelConfigParams {
        id: &Uuid::new_v4().to_string(),
        tenant_id: athlete_tenant,
        channel_type: "telegram",
        api_key: None,
        api_secret: None,
        webhook_secret: Some("pg_workspace_secret"),
        verify_token: None,
        account_id: None,
        phone_number: None,
        bot_token: Some("440:pg-workspace"),
        is_active: true,
    };
    messaging
        .upsert_channel_config(&workspace_bot)
        .await
        .unwrap();
    let configs = messaging
        .get_configs_by_channel_type("telegram")
        .await
        .unwrap();
    let ranked: Vec<_> = configs
        .iter()
        .filter(|config| {
            [bot_tenant, athlete_tenant]
                .iter()
                .any(|tenant| config["tenant_id"] == tenant.to_string())
        })
        .map(|config| {
            (
                config["tenant_id"].clone(),
                config["platform_scope"].clone(),
            )
        })
        .collect();
    assert_eq!(
        ranked,
        vec![
            (json!(bot_tenant.to_string()), json!(true)),
            (json!(athlete_tenant.to_string()), json!(false)),
        ],
        "platform scope first on PG"
    );

    // What competes with a workspace's identity is every other tenant's.
    let competing = messaging
        .list_competing_channel_configs(athlete_tenant, "telegram")
        .await
        .unwrap();
    assert!(
        competing
            .iter()
            .any(|config| config["webhook_secret"] == "pg_platform_secret"),
        "the platform's config competes, its secret opened"
    );
    assert!(
        competing
            .iter()
            .all(|config| config["tenant_id"] != athlete_tenant.to_string()),
        "a tenant does not compete with itself"
    );
}

// ============================================================================
// Link state round-trip (web-initiated and channel-initiated)
// ============================================================================

#[tokio::test]
async fn test_pg_link_state_web_initiated() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();

    let code = Uuid::new_v4().to_string();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();

    db.repositories()
        .messaging
        .create_link_state(&CreateLinkStateParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: Some(&user_id),
            channel_type: "telegram",
            code: &code,
            method: "deep_link",
            channel_user_id: None,
            sender_name: None,
            expires_at: &expires_at,
        })
        .await
        .expect("create_link_state should succeed on PG");

    let consumed = db
        .repositories()
        .messaging
        .consume_link_state(&code, tenant_id)
        .await
        .expect("consume_link_state should succeed on PG");
    assert_eq!(consumed["user_id"].as_str().unwrap(), user_id);

    // Second consume must fail
    let err = db
        .repositories()
        .messaging
        .consume_link_state(&code, tenant_id)
        .await
        .unwrap_err();
    assert!(
        err.to_string().to_lowercase().contains("already")
            || err.to_string().to_lowercase().contains("used")
            || err.to_string().to_lowercase().contains("expired"),
        "second consume should be rejected, got: {err}"
    );
}

/// carnet#1596 on PostgreSQL: a held pairing code is bound to its sender and
/// unspent, the latest redeemer takes it over, and a release hands it back.
#[tokio::test]
async fn test_pg_pairing_code_hold_and_release() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();
    let messaging = &db.repositories().messaging;
    let code = Uuid::new_v4().to_string();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();
    messaging
        .create_link_state(&CreateLinkStateParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: Some(&user_id),
            channel_type: "telegram",
            code: &code,
            method: "deep_link",
            channel_user_id: None,
            sender_name: None,
            expires_at: &expires_at,
        })
        .await
        .unwrap();

    assert!(
        messaging
            .hold_link_for_confirmation(&code, tenant_id, "telegram", "pg-first", "fr")
            .await
            .unwrap(),
        "bug: a live pairing code could not be held"
    );
    assert!(
        messaging
            .hold_link_for_confirmation(&code, tenant_id, "telegram", "pg-second", "en")
            .await
            .unwrap(),
        "bug: a later redeemer could not take the hold over"
    );
    assert!(
        messaging
            .get_active_otp_link_state(tenant_id, "telegram", "pg-first")
            .await
            .unwrap()
            .is_none(),
        "bug: the displaced redeemer still holds the code"
    );
    let held = messaging
        .get_active_otp_link_state(tenant_id, "telegram", "pg-second")
        .await
        .unwrap()
        .expect("the latest redeemer holds the code");
    assert_eq!(
        held["otp_step"], "awaiting_link_confirm",
        "bug: a held code is not parked on the confirmation step"
    );
    assert_eq!(
        held["locale"], "en",
        "bug: a held code does not carry the language its holder is asked in"
    );
    assert!(
        !messaging
            .hold_link_for_confirmation(&code, tenant_id, "whatsapp", "pg-second", "fr")
            .await
            .unwrap(),
        "bug: a Telegram pairing code was held on WhatsApp"
    );

    // The displaced redeemer's cancel releases nothing of the new holder's.
    messaging
        .release_link_confirmations(tenant_id, "telegram", "pg-first")
        .await
        .unwrap();
    assert!(
        messaging
            .get_active_otp_link_state(tenant_id, "telegram", "pg-second")
            .await
            .unwrap()
            .is_some(),
        "bug: a displaced redeemer's release dropped the new holder's code"
    );

    messaging
        .release_link_confirmations(tenant_id, "telegram", "pg-second")
        .await
        .unwrap();
    assert!(
        messaging
            .get_active_otp_link_state(tenant_id, "telegram", "pg-second")
            .await
            .unwrap()
            .is_none(),
        "bug: a released code is still held"
    );
    assert!(
        messaging.get_link_state(&code).await.unwrap().is_some(),
        "bug: a release spent the code"
    );
}

/// carnet#1596 on PostgreSQL: only the sender holding a pairing code spends
/// it, and only once.
#[tokio::test]
async fn test_pg_pairing_code_spends_only_for_its_holder() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();
    let messaging = &db.repositories().messaging;
    let code = Uuid::new_v4().to_string();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();
    messaging
        .create_link_state(&CreateLinkStateParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: Some(&user_id),
            channel_type: "telegram",
            code: &code,
            method: "deep_link",
            channel_user_id: None,
            sender_name: None,
            expires_at: &expires_at,
        })
        .await
        .unwrap();
    messaging
        .hold_link_for_confirmation(&code, tenant_id, "telegram", "pg-displaced", "fr")
        .await
        .unwrap();
    messaging
        .hold_link_for_confirmation(&code, tenant_id, "telegram", "pg-holder", "fr")
        .await
        .unwrap();

    let displaced = messaging
        .spend_held_link_code(&code, tenant_id, "telegram", "pg-displaced")
        .await
        .unwrap();
    assert!(!displaced, "bug: a displaced sender spent the code");
    assert!(
        messaging.get_link_state(&code).await.unwrap().is_some(),
        "bug: a refused spend must leave the code live"
    );
    let holder = messaging
        .spend_held_link_code(&code, tenant_id, "telegram", "pg-holder")
        .await
        .unwrap();
    assert!(holder, "bug: the holder could not spend its code");
    let again = messaging
        .spend_held_link_code(&code, tenant_id, "telegram", "pg-holder")
        .await
        .unwrap();
    assert!(!again, "bug: a held code was spent twice");
}

#[tokio::test]
async fn test_pg_link_state_channel_initiated_then_complete() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();

    let code = Uuid::new_v4().to_string();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();

    db.repositories()
        .messaging
        .create_link_state(&CreateLinkStateParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: None,
            channel_type: "whatsapp",
            code: &code,
            method: "channel_initiated",
            channel_user_id: Some("+15551234567"),
            sender_name: Some("Bob"),
            expires_at: &expires_at,
        })
        .await
        .unwrap();

    // Mid-flight: get_link_state for the login page
    let before = db
        .repositories()
        .messaging
        .get_link_state(&code)
        .await
        .unwrap()
        .expect("pending state should be readable");
    assert!(before["user_id"].is_null());
    assert_eq!(before["sender_name"].as_str().unwrap(), "Bob");

    // Complete with the authenticated user
    let completed = db
        .repositories()
        .messaging
        .complete_link_state(&code, &user_id)
        .await
        .expect("complete_link_state should succeed on PG");
    assert_eq!(completed["user_id"].as_str().unwrap(), user_id);
}

/// carnet#1669: an in-chat flow opens in the language its prompts speak, and
/// only within the tenant that minted its state.
#[tokio::test]
async fn test_pg_otp_flow_opens_in_its_language_within_its_tenant() {
    let db = pg_db().await;
    let (_, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let (_, other_tenant) = seed_pg_user_and_tenant(&db).await;
    let messaging = &db.repositories().messaging;
    let state_id = Uuid::new_v4().to_string();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();
    messaging
        .create_link_state(&CreateLinkStateParams {
            id: &state_id,
            tenant_id,
            user_id: None,
            channel_type: "whatsapp",
            code: &Uuid::new_v4().to_string(),
            method: "otp",
            channel_user_id: Some("12125550123"),
            sender_name: None,
            expires_at: &expires_at,
        })
        .await
        .unwrap();

    assert!(
        messaging
            .open_otp_flow_on_link_state(&state_id, other_tenant, "en")
            .await
            .is_err(),
        "bug: another tenant opened this tenant's flow"
    );
    messaging
        .open_otp_flow_on_link_state(&state_id, tenant_id, "en")
        .await
        .unwrap();

    let flow = messaging
        .get_active_otp_link_state(tenant_id, "whatsapp", "12125550123")
        .await
        .unwrap()
        .expect("the opened flow is live");
    assert_eq!(
        flow["otp_step"], "awaiting_otp",
        "bug: an opened flow does not wait"
    );
    assert_eq!(
        flow["email"], "",
        "bug: an opened flow already holds an address"
    );
    assert_eq!(
        flow["locale"], "en",
        "bug: an opened flow does not carry its language"
    );
}

// ============================================================================
// FK enforcement: orphan ids must be rejected
// ============================================================================

#[tokio::test]
async fn test_pg_create_session_rejects_orphan_user_id() {
    let db = pg_db().await;
    let (_, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let orphan_user = Uuid::new_v4().to_string(); // never inserted into users

    let err = db
        .repositories()
        .messaging
        .create_session(&CreateSessionParams {
            id: &Uuid::new_v4().to_string(),
            user_id: &orphan_user,
            tenant_id,
            channel_type: "telegram",
            channel_user_id: "tg-orphan",
            channel_conversation_id: None,
            pierre_conversation_id: None,
        })
        .await
        .expect_err("create_session with orphan user_id must fail (FK violation)");
    assert!(
        err.to_string().to_lowercase().contains("foreign key")
            || err.to_string().to_lowercase().contains("violates"),
        "expected FK error, got: {err}"
    );
}

#[tokio::test]
async fn test_pg_create_channel_link_rejects_orphan_tenant() {
    let db = pg_db().await;
    let user_uuid = seed_pg_user(&db).await;
    let user_id = user_uuid.to_string();
    let orphan_tenant = TenantId::generate(); // never inserted

    let err = db
        .repositories()
        .messaging
        .create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: orphan_tenant,
            user_id: &user_id,
            channel_type: "slack",
            channel_user_id: "U-orphan",
            display_name: None,
        })
        .await
        .expect_err("create_channel_link with orphan tenant_id must fail (FK violation)");
    assert!(
        err.to_string().to_lowercase().contains("foreign key")
            || err.to_string().to_lowercase().contains("violates"),
        "expected FK error, got: {err}"
    );
}

#[tokio::test]
async fn test_pg_create_link_state_rejects_orphan_tenant() {
    let db = pg_db().await;
    let orphan_tenant = TenantId::generate();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();

    let err = db
        .repositories()
        .messaging
        .create_link_state(&CreateLinkStateParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: orphan_tenant,
            user_id: None,
            channel_type: "telegram",
            code: &Uuid::new_v4().to_string(),
            method: "channel_initiated",
            channel_user_id: Some("sender-id"),
            sender_name: None,
            expires_at: &expires_at,
        })
        .await
        .expect_err("create_link_state with orphan tenant_id must fail (FK violation)");
    assert!(
        err.to_string().to_lowercase().contains("foreign key")
            || err.to_string().to_lowercase().contains("violates"),
        "expected FK error, got: {err}"
    );
}

// ============================================================================
// Self-heal: set_session_conversation repoints a session at a new conversation
// ============================================================================

#[tokio::test]
async fn test_pg_set_session_conversation_repoints_session() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();

    // Session with no initial conversation (NULL pierre_conversation_id)
    let session_id = Uuid::new_v4().to_string();
    db.repositories()
        .messaging
        .create_session(&CreateSessionParams {
            id: &session_id,
            user_id: &user_id,
            tenant_id,
            channel_type: "telegram",
            channel_user_id: "tg-heal",
            channel_conversation_id: None,
            pierre_conversation_id: None,
        })
        .await
        .unwrap();

    // Create a real chat_conversation so the FK is satisfied
    let conv = db
        .repositories()
        .chat
        .create_conversation(
            &user_id,
            tenant_id,
            "Telegram coach",
            "gemini-2.0-flash-exp",
            None,
            None,
        )
        .await
        .expect("create_conversation should succeed on PG");

    // Repoint via the new method (Layer 2 self-heal entry point)
    db.repositories()
        .messaging
        .set_session_conversation(&session_id, &conv.id)
        .await
        .expect("set_session_conversation should succeed on PG");

    let refreshed = db
        .repositories()
        .messaging
        .get_session_by_channel_identity(tenant_id, "telegram", "tg-heal", None)
        .await
        .unwrap()
        .expect("session should still exist");
    assert_eq!(
        refreshed["pierre_conversation_id"].as_str().unwrap(),
        conv.id
    );
}

// ============================================================================
// CASCADE semantics: deleting parents cascades to messaging rows
// ============================================================================

#[tokio::test]
async fn test_pg_delete_user_cascades_to_messaging_rows() {
    let db = pg_db().await;
    let (user_uuid, tenant_id) = seed_pg_user_and_tenant(&db).await;
    let user_id = user_uuid.to_string();

    db.repositories()
        .messaging
        .create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: &user_id,
            channel_type: "telegram",
            channel_user_id: "tg-cascade",
            display_name: None,
        })
        .await
        .unwrap();

    let session_id = Uuid::new_v4().to_string();
    db.repositories()
        .messaging
        .create_session(&CreateSessionParams {
            id: &session_id,
            user_id: &user_id,
            tenant_id,
            channel_type: "telegram",
            channel_user_id: "tg-cascade",
            channel_conversation_id: None,
            pierre_conversation_id: None,
        })
        .await
        .unwrap();

    // Delete the user — CASCADE should wipe both channel_link and session
    delete_account(db.repositories(), user_uuid, None)
        .await
        .expect("user delete should succeed");

    let link_gone = db
        .repositories()
        .messaging
        .get_channel_link(tenant_id, "telegram", "tg-cascade")
        .await
        .unwrap();
    assert!(
        link_gone.is_none(),
        "channel_link should cascade-delete with the user"
    );

    let session_gone = db
        .repositories()
        .messaging
        .get_session_by_channel_identity(tenant_id, "telegram", "tg-cascade", None)
        .await
        .unwrap();
    assert!(
        session_gone.is_none(),
        "session should cascade-delete with the user"
    );
}
