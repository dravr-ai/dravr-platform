// ABOUTME: PostgreSQL-specific tests for Tool Selection and Chat database methods
// ABOUTME: Tests PostgreSQL implementation of DatabaseProvider trait for new features
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `PostgreSQL` tool-selection and chat database tests.
//
// This `//!` must precede the crate-level `#![cfg]`: when the feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so without
// a surviving crate doc the command-line `-D warnings` trips `missing_docs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "postgresql")]

use dravr_tronc::dates::Timestamp;
use pierre_core::models::CoachingPersona;
use pierre_core::models::{Tenant, TenantId, TenantPlan, ToolCategory, User, UserStatus, UserTier};
use pierre_core::permissions::UserRole;
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::SubjectThreads;
use pierre_database::{backends::factory::Database, database::AddMessageParams};
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

// ============================================================================
// PostgreSQL Tool Selection Tests
// ============================================================================

#[tokio::test]
async fn test_pg_get_tool_catalog() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let catalog = repos
        .tool_selection
        .get_tool_catalog()
        .await
        .expect("Failed to get catalog");

    // Catalog should be populated from migrations
    assert!(!catalog.is_empty(), "Tool catalog should not be empty");

    // Check that entries have required fields
    for entry in &catalog {
        assert!(!entry.id.is_empty(), "Tool ID should not be empty");
        assert!(!entry.tool_name.is_empty(), "Tool name should not be empty");
        assert!(
            !entry.display_name.is_empty(),
            "Display name should not be empty"
        );
    }
}

#[tokio::test]
async fn test_pg_get_tool_catalog_entry() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    // Test getting an existing tool
    let entry = repos
        .tool_selection
        .get_tool_catalog_entry("get_activities")
        .await
        .expect("Failed to get tool entry");

    assert!(entry.is_some(), "get_activities should exist in catalog");
    let entry = entry.unwrap();
    assert_eq!(entry.tool_name, "get_activities");
    assert_eq!(entry.category, ToolCategory::Fitness);

    // Test getting a non-existent tool
    let missing = repos
        .tool_selection
        .get_tool_catalog_entry("nonexistent_tool")
        .await
        .expect("Query should not fail");
    assert!(missing.is_none(), "Non-existent tool should return None");
}

#[tokio::test]
async fn test_pg_get_tools_by_min_plan() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    // Starter plan should get starter tools
    let starter_tools = repos
        .tool_selection
        .get_tools_by_min_plan(TenantPlan::Starter)
        .await
        .expect("Failed to get starter tools");

    assert!(!starter_tools.is_empty(), "Should have starter tools");

    // Enterprise plan should get all tools
    let enterprise_tools = repos
        .tool_selection
        .get_tools_by_min_plan(TenantPlan::Enterprise)
        .await
        .expect("Failed to get enterprise tools");

    assert!(
        enterprise_tools.len() >= starter_tools.len(),
        "Enterprise should have at least as many tools as Starter"
    );
}

#[tokio::test]
async fn test_pg_tenant_tool_overrides() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    // Create a test tenant
    let tenant_id = TenantId::generate();
    let user_id = create_pg_test_user(&db).await;
    create_pg_test_tenant(&db, tenant_id, user_id).await;

    // Initially no overrides
    let overrides = repos
        .tool_selection
        .get_overrides(tenant_id)
        .await
        .expect("Failed to get overrides");
    assert!(overrides.is_empty(), "New tenant should have no overrides");

    // Create an override
    let created = repos
        .tool_selection
        .upsert_override(
            tenant_id,
            "get_activities",
            false,
            Some(user_id),
            Some("Disabled for testing".to_owned()),
        )
        .await
        .expect("Failed to create override");

    assert_eq!(created.tool_name, "get_activities");
    assert!(!created.is_enabled);

    // Get the single override
    let single = repos
        .tool_selection
        .get_override(tenant_id, "get_activities")
        .await
        .expect("Failed to get single override");
    assert!(single.is_some(), "Should find the override");

    // Update the override
    let updated = repos
        .tool_selection
        .upsert_override(tenant_id, "get_activities", true, Some(user_id), None)
        .await
        .expect("Failed to update override");
    assert!(updated.is_enabled, "Override should now be enabled");

    // Delete the override
    let deleted = repos
        .tool_selection
        .delete_override(tenant_id, "get_activities")
        .await
        .expect("Failed to delete override");
    assert!(deleted, "Delete should return true");

    // Verify deletion
    let after_delete = repos
        .tool_selection
        .get_override(tenant_id, "get_activities")
        .await
        .expect("Query should not fail");
    assert!(after_delete.is_none(), "Override should be deleted");
}

// ============================================================================
// PostgreSQL Chat Tests
// ============================================================================

#[tokio::test]
async fn test_pg_chat_create_conversation() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let user_id = create_pg_test_user(&db).await;
    let user_id_str = user_id.to_string();
    let tenant_id = TenantId::from_uuid(Uuid::new_v4());

    let conv = repos
        .chat
        .create_conversation(&user_id_str, tenant_id, "Test Chat", "gpt-4", None, None)
        .await
        .expect("Failed to create conversation");

    assert!(!conv.id.is_empty(), "Conversation ID should be set");
    assert_eq!(conv.title, "Test Chat");
    assert_eq!(conv.model, "gpt-4");
    assert!(conv.agent_id.is_none());
}

#[tokio::test]
async fn test_pg_chat_create_conversation_without_agent_defaults_to_none() {
    // With agent_id reified as an FK, plain conversations default to None and
    // the runtime resolves the default Pierre prompt. Full agent-attached
    // flows are exercised in the orchestration integration tests which seed
    // an agents row first.
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let user_id = create_pg_test_user(&db).await;
    let user_id_str = user_id.to_string();
    let tenant_id = TenantId::from_uuid(Uuid::new_v4());

    let conv = repos
        .chat
        .create_conversation(
            &user_id_str,
            tenant_id,
            "Test with Prompt",
            "gpt-4",
            None,
            None,
        )
        .await
        .expect("Failed to create conversation");

    assert!(conv.agent_id.is_none());
    assert_eq!(conv.title, "Test with Prompt");
}

#[tokio::test]
async fn test_pg_chat_get_conversation() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let user_id = create_pg_test_user(&db).await;
    let user_id_str = user_id.to_string();
    let tenant_id = TenantId::from_uuid(Uuid::new_v4());

    // Create a conversation first
    let created = repos
        .chat
        .create_conversation(
            &user_id_str,
            tenant_id,
            "Retrieve Test",
            "gpt-4",
            None,
            None,
        )
        .await
        .expect("Failed to create conversation");

    // Retrieve it
    let retrieved = repos
        .chat
        .get_conversation(&created.id, &user_id_str, tenant_id)
        .await
        .expect("Failed to get conversation");

    assert!(retrieved.is_some(), "Should find the conversation");
    let retrieved = retrieved.unwrap();
    assert_eq!(retrieved.id, created.id);
    assert_eq!(retrieved.title, "Retrieve Test");

    // Try to get non-existent
    let missing = repos
        .chat
        .get_conversation("nonexistent", &user_id_str, tenant_id)
        .await
        .expect("Query should not fail");
    assert!(
        missing.is_none(),
        "Non-existent conversation should be None"
    );
}

#[tokio::test]
async fn test_pg_chat_list_conversations() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let user_id = create_pg_test_user(&db).await;
    let user_id_str = user_id.to_string();
    let tenant_id = TenantId::from_uuid(Uuid::new_v4());

    // Create multiple conversations
    for i in 1..=5 {
        repos
            .chat
            .create_conversation(
                &user_id_str,
                tenant_id,
                &format!("Chat {i}"),
                "gpt-4",
                None,
                None,
            )
            .await
            .expect("Failed to create conversation");
    }

    // List with pagination
    let list = repos
        .chat
        .list_conversations(
            &user_id_str,
            tenant_id,
            3,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .expect("Failed to list conversations")
        .items;

    assert_eq!(list.len(), 3, "Should return 3 conversations with limit");

    // List second page
    let page2 = repos
        .chat
        .list_conversations(
            &user_id_str,
            tenant_id,
            3,
            3,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .expect("Failed to list page 2")
        .items;

    assert_eq!(page2.len(), 2, "Should return remaining 2 conversations");
}

#[tokio::test]
async fn test_pg_chat_update_conversation_title() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let user_id = create_pg_test_user(&db).await;
    let user_id_str = user_id.to_string();
    let tenant_id = TenantId::from_uuid(Uuid::new_v4());

    let conv = repos
        .chat
        .create_conversation(
            &user_id_str,
            tenant_id,
            "Original Title",
            "gpt-4",
            None,
            None,
        )
        .await
        .expect("Failed to create conversation");

    let updated = repos
        .chat
        .update_conversation_title(&conv.id, &user_id_str, tenant_id, "Updated Title")
        .await
        .expect("Failed to update title");

    assert!(updated, "Update should succeed");

    let retrieved = repos
        .chat
        .get_conversation(&conv.id, &user_id_str, tenant_id)
        .await
        .expect("Failed to get conversation")
        .unwrap();

    assert_eq!(retrieved.title, "Updated Title");
}

#[tokio::test]
async fn test_pg_chat_delete_conversation() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let user_id = create_pg_test_user(&db).await;
    let user_id_str = user_id.to_string();
    let tenant_id = TenantId::from_uuid(Uuid::new_v4());

    let conv = repos
        .chat
        .create_conversation(&user_id_str, tenant_id, "To Delete", "gpt-4", None, None)
        .await
        .expect("Failed to create conversation");

    let deleted = repos
        .chat
        .delete_conversation(&conv.id, &user_id_str, tenant_id)
        .await
        .expect("Failed to delete conversation");

    assert!(deleted, "Delete should succeed");

    let retrieved = repos
        .chat
        .get_conversation(&conv.id, &user_id_str, tenant_id)
        .await
        .expect("Query should not fail");

    assert!(retrieved.is_none(), "Deleted conversation should not exist");
}

#[tokio::test]
async fn test_pg_chat_messages() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let user_id = create_pg_test_user(&db).await;
    let user_id_str = user_id.to_string();
    let tenant_id = TenantId::from_uuid(Uuid::new_v4());

    let conv = repos
        .chat
        .create_conversation(&user_id_str, tenant_id, "Message Test", "gpt-4", None, None)
        .await
        .expect("Failed to create conversation");

    // Add messages (user_id required for ownership verification)
    let msg1_params = AddMessageParams {
        tenant_id,
        conversation_id: &conv.id,
        user_id: &user_id_str,
        role: "user",
        content: "Hello!",
        token_count: None,
        finish_reason: None,
        prompt_tokens: None,
        model: None,
        content_blocks: None,
        transport_policy: TransportPolicy::AnyTransport,
        channel_type: None,
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &[],
    };
    let msg1 = repos
        .chat
        .add_message(&msg1_params)
        .await
        .expect("Failed to add user message");

    assert_eq!(msg1.role, "user");
    assert_eq!(msg1.content, "Hello!");

    let msg2_params = AddMessageParams {
        tenant_id,
        conversation_id: &conv.id,
        user_id: &user_id_str,
        role: "assistant",
        content: "Hi there!",
        token_count: Some(10),
        finish_reason: Some("stop"),
        prompt_tokens: None,
        model: None,
        content_blocks: None,
        transport_policy: TransportPolicy::AnyTransport,
        channel_type: None,
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &[],
    };
    let msg2 = repos
        .chat
        .add_message(&msg2_params)
        .await
        .expect("Failed to add assistant message");

    assert_eq!(msg2.role, "assistant");
    assert_eq!(msg2.token_count, Some(10));
    assert_eq!(msg2.finish_reason, Some("stop".to_owned()));

    // Get all messages (user_id required for ownership verification)
    let messages = repos
        .chat
        .get_messages(&conv.id, &user_id_str, tenant_id)
        .await
        .expect("Failed to get messages");

    assert_eq!(messages.len(), 2, "Should have 2 messages");

    // Get recent messages (user_id required for ownership verification)
    let recent = repos
        .chat
        .get_recent_messages(
            &conv.id,
            &user_id_str,
            tenant_id,
            1,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .expect("Failed to get recent messages");

    assert_eq!(recent.len(), 1, "Should return only 1 recent message");

    // Get message count (user_id required for ownership verification)
    let count = repos
        .chat
        .get_messages(&conv.id, &user_id_str, tenant_id)
        .await
        .expect("Failed to get message count")
        .len();

    assert_eq!(count, 2, "Should have 2 messages");
}

/// The withholding predicate (`first_party_only = FALSE OR $n`) is SQL shared
/// by both backends; this runs its withholding branch against `PostgreSQL`,
/// where the column is a real BOOLEAN rather than SQLite's integer (carnet#769).
#[tokio::test]
async fn test_pg_chat_recent_messages_withhold_stamped_rows() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();

    let user_id = create_pg_test_user(&db).await;
    let user_id_str = user_id.to_string();
    let tenant_id = TenantId::from_uuid(Uuid::new_v4());

    let conv = repos
        .chat
        .create_conversation(&user_id_str, tenant_id, "Stamp Test", "gpt-4", None, None)
        .await
        .expect("Failed to create conversation");

    for (role, content, transport_policy) in [
        ("user", "unstamped question", TransportPolicy::AnyTransport),
        (
            "assistant",
            "stamped answer",
            TransportPolicy::FirstPartyOnly,
        ),
    ] {
        repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: &conv.id,
                user_id: &user_id_str,
                role,
                content,
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .expect("Failed to add message");
    }

    let external = repos
        .chat
        .get_recent_messages(
            &conv.id,
            &user_id_str,
            tenant_id,
            10,
            TransportPolicy::AnyTransport,
        )
        .await
        .expect("Failed to read as an external caller");
    let external_contents: Vec<&str> = external.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(external_contents, vec!["unstamped question"]);

    let first_party = repos
        .chat
        .get_recent_messages(
            &conv.id,
            &user_id_str,
            tenant_id,
            10,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .expect("Failed to read first-party");
    assert_eq!(first_party.len(), 2, "a first-party reader sees both rows");
    assert!(first_party
        .iter()
        .any(|m| m.content == "stamped answer" && m.transport_policy.is_first_party_only()));
}

// ============================================================================
// Helper Functions
// ============================================================================

async fn create_pg_test_user(db: &Database) -> Uuid {
    let user_id = Uuid::new_v4();
    let user = User {
        id: user_id,
        email: format!("test-{user_id}@example.com"),
        display_name: Some("Test User".to_owned()),
        password_hash: "test_hash".to_owned(),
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

async fn create_pg_test_tenant(db: &Database, tenant_id: TenantId, owner_id: Uuid) {
    let tenant = Tenant {
        id: tenant_id,
        name: "Test Tenant".to_owned(),
        slug: format!("test-tenant-{tenant_id}"),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: owner_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };

    db.repositories()
        .tenants
        .create(&tenant)
        .await
        .expect("Failed to create tenant");
}
